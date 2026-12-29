import CryptoKit
import QuickLook
import SwiftUI
import Testing
import UIKit
import WebKit

@testable import Jottery

/// The version browser, by what VoiceOver finds there.
@MainActor
@Suite(.serialized)
struct VersionHistoryViewTests {

    // MARK: - Set up

    @MainActor
    private struct Shown {
        let state: AppState
        let window: UIWindow

        func close() {
            window.isHidden = true
            window.rootViewController = nil
        }

        var labels: [String] {
            Accessibility.elements(in: window).compactMap(\.accessibilityLabel)
        }

        func element(_ label: String) -> NSObject? {
            Accessibility.elements(in: window).first { $0.accessibilityLabel == label }
        }

        /// The entries of the list, the newest first.
        var entries: [NSObject] {
            Accessibility.elements(in: window).filter {
                $0.accessibilityTraits.contains(.button)
                    && [L.versionHistoryDeviceOnly, "\(L.versionHistoryVersion(1).dropLast())"]
                        .contains(where: ($0.accessibilityLabel ?? "").hasPrefix)
            }
        }

        /// Opens an entry, counted from the newest, and waits for its screen.
        func open(_ index: Int = 0) async throws {
            await waitUntil { entries.count > index }
            try #require(entries.count > index)
            #expect(entries[index].accessibilityActivate())
            #expect(await waitUntil { element(L.versionHistoryRestore) != nil }, "it opened")
        }

        /// Goes back to the list.
        func leave() async {
            window.rootViewController?.presentedViewController?.dismiss(animated: false)
            #expect(await waitUntil { element(L.versionHistoryRestore) == nil })
        }

        func value(_ label: String) -> String? { element(label)?.accessibilityValue }

        private func views<View: UIView>(_ type: View.Type, in view: UIView) -> [View] {
            ((view as? View).map { [$0] } ?? []) + view.subviews.flatMap { views(type, in: $0) }
        }

        /// Preview and Text, if they are offered.
        var forms: UISegmentedControl? { views(UISegmentedControl.self, in: window).first }

        func showPreview() async throws { try await choose(0) }
        func showText() async throws { try await choose(1) }

        private func choose(_ index: Int) async throws {
            await waitUntil { forms != nil }
            let forms = try #require(forms)
            forms.selectedSegmentIndex = index
            forms.sendActions(for: .valueChanged)
        }

        /// Of the page of the Markdown preview.
        func run(_ script: String) async -> String? {
            guard let page = DrawingPageHost.findWebView(in: window) else { return nil }
            return try? await page.evaluateJavaScript("String(\(script))") as? String
        }
    }

    private func makeState() throws -> AppState {
        Accessibility.turnOn()
        let state = try TestVaults.makeState()
        state.keyManager.unlockWithKeyData(Data(repeating: 7, count: 32))
        state.isLocked = false
        return state
    }

    private func show(_ noteId: String, in state: AppState, pictures: VersionPictures? = nil) throws -> Shown {
        let note = try #require(state.displayedNote(id: noteId))
        let window = try DrawingPageHost.window(showing: UIHostingController(
            rootView: VersionHistoryView(note: note, pictures: pictures ?? VersionPictures()).environment(state)
        ))
        return Shown(state: state, window: window)
    }

    /// Give a note this text, and keep that in its history.
    private func keep(_ content: String, in noteId: String, _ state: AppState) throws {
        var note = try #require(try state.storedNote(id: noteId))
        note.content = content
        try state.saveNote(note)
        try state.keepCurrentVersion(ofNote: noteId)
    }

    // MARK: - The text of a version

    /// The owner's report: an entry opened to an empty screen.
    @Test func theFirstEntryTappedShowsItsText() async throws {
        let state = try makeState()
        let id = try #require(try state.createNote(content: "the first text", syntaxLanguage: "plain")).id
        try state.keepCurrentVersion(ofNote: id)
        try keep("the second text", in: id, state)
        let shown = try show(id, in: state)
        defer { shown.close() }

        try await shown.open()

        #expect(await waitUntil { shown.element("the second text") != nil })
    }

    @Test func aVersionThatCannotBeDecryptedSaysSo() async throws {
        let state = try makeState()
        let id = try note(in: state)
        try add(1, of: id, state, content: "", refs: [])
        try TestVaults.execute(state, "UPDATE note_versions SET content = ?", [try TestVaults.foreignCiphertext()])
        let shown = try show(id, in: state)
        defer { shown.close() }

        try await shown.open()

        #expect(await waitUntil { shown.element(L.versionHistoryCouldntDecrypt) != nil })
        #expect(shown.forms == nil)
        #expect(shown.element(L.versionHistoryRestore)?.accessibilityTraits.contains(.notEnabled) == false)
    }

    @Test(arguments: ["plain", "markdown"])
    func anEmptyVersionSaysThatItIs(language: String) async throws {
        let state = try makeState()
        let id = try note(in: state)
        try add(1, of: id, state, language: language, content: "\n", refs: [])
        let shown = try show(id, in: state)
        defer { shown.close() }

        try await shown.open()

        #expect(await waitUntil { shown.element(L.versionEmpty) != nil })
    }

    @Test func aVersionOfAnotherTypeHasOnlyItsText() async throws {
        let state = try makeState()
        let id = try note(in: state)
        try add(1, of: id, state, language: "swift", content: "let a = 1", refs: [])
        let shown = try show(id, in: state)
        defer { shown.close() }

        try await shown.open()

        #expect(await waitUntil { shown.element("let a = 1") != nil })
        #expect(shown.forms == nil)
    }

    // MARK: - The list

    @Test(arguments: [
        ("sync", "synced"), ("manual-sync", "saved"), ("pre-replace", "beforeDrawingChange"),
        ("pre-overwrite", "beforeOverwrite"), ("pre-restore", "beforeRestore"),
        ("sync-conflict-resolved", "afterConflict"), ("conflict", "afterConflict"),
        ("from a later build", "saved"), ("", "saved"),
    ])
    func everyReasonHasWords(reason: String, key: String) async throws {
        let words = Bundle.main.localizedString(forKey: "versionHistory.reason.\(key)", value: nil, table: nil)
        #expect(words != "versionHistory.reason.\(key)")
        let state = try makeState()
        let id = try note(in: state)
        try add(1, of: id, state, reason: reason, content: "x", refs: [])
        let shown = try show(id, in: state)
        defer { shown.close() }

        #expect(await waitUntil { shown.entries.first?.accessibilityLabel?.contains(words) == true })
    }

    @Test func aNoteWithoutVersionsIsNotToldToSync() async throws {
        let state = try makeState()
        let shown = try show(try note(in: state), in: state)
        defer { shown.close() }

        #expect(await waitUntil { shown.labels.contains { $0.contains(L.versionHistoryNoVersionsDescription) } })
        let path = try #require(Bundle.main.path(forResource: "en-GB", ofType: "lproj"))
        let words = Bundle(path: path)?.localizedString(forKey: "versionHistory.noVersionsDescription", value: nil, table: nil)
        #expect(words?.contains("sync") == false)
    }

    // MARK: - The pages of a drawing

    /// A page as VoiceOver names it.
    private func page(_ number: Int, of count: Int, _ label: String) -> String {
        "\(L.drawingPageOf(number, count)), \(label)"
    }

    /// Neither the note's list of files nor what it has made pictures of plays a part.
    @Test func aDrawingIsShownFromTheVersionsOwnFiles() async throws {
        let state = try makeState()
        let id = try note(in: state)
        let gone = try file(.blue, in: state)
        let replaced = try file(.blue, in: state)
        try add(1, of: id, state, content: lines(("One", gone), ("Two", replaced)), refs: [gone, replaced])
        // The note has another file under the second's id, and nothing under the first's
        let red = try file(.red, in: state)
        let other = AttachmentRef(id: replaced.id, filename: red.filename, mimeType: red.mimeType, size: red.size, data: red.data)
        try state.editDrawingNote(id) { _, _ in (lines(("Two", other)), [other]) }
        await state.pageThumbnails.prime(other, with: picture(.red))?.value
        let shown = try show(id, in: state)
        defer { shown.close() }

        await waitUntil { shown.entries.count >= 1 }
        try await shown.open(shown.entries.count - 1)

        #expect(await waitUntil {
            state.versionThumbnails.cached(gone.data) != nil && state.versionThumbnails.cached(replaced.data) != nil
        })
        #expect(isBlue(state.versionThumbnails.cached(replaced.data)))
        #expect(!isBlue(state.pageThumbnails.cached(replaced.id)), "and the note keeps its own")
        for label in [page(1, of: 2, "One"), page(2, of: 2, "Two")] {
            #expect(await waitUntil { shown.element(label)?.accessibilityTraits.contains(.button) == true })
        }
    }

    @Test func theChangedPagesAreMarkedAndCounted() async throws {
        let state = try makeState()
        let id = try note(in: state)
        let (one, two, three) = (try file(in: state), try file(in: state), try file(in: state))
        try add(1, of: id, state, content: lines(("One", one), ("Two", two)), refs: [one, two])
        try add(2, of: id, state, content: lines(("One", one), ("Three", three)), refs: [one, three])
        let shown = try show(id, in: state)
        defer { shown.close() }

        try await shown.open()
        #expect(await waitUntil { shown.value(page(2, of: 2, "Three")) == L.versionPageChanged })
        #expect(await waitUntil { shown.element(page(1, of: 2, "One")) != nil })
        #expect(shown.value(page(1, of: 2, "One")) != L.versionPageChanged)
        #expect(await waitUntil { shown.labels.contains(L.versionPagesChanged(1, removed: 1)) })

        // The oldest marks nothing
        await shown.leave()
        try await shown.open(1)
        for label in [page(1, of: 2, "One"), page(2, of: 2, "Two")] {
            #expect(await waitUntil { shown.element(label)?.accessibilityTraits.contains(.button) == true })
            #expect(shown.value(label)?.contains(L.versionPageChanged) != true)
        }
    }

    /// Nobody can say what changed since a version that can't be read.
    @Test func nothingIsMarkedAfterAVersionThatCannotBeDecrypted() async throws {
        let state = try makeState()
        let id = try note(in: state)
        let one = try file(in: state)
        try add(1, of: id, state, content: "", refs: [])
        try TestVaults.execute(state, "UPDATE note_versions SET content = ?", [try TestVaults.foreignCiphertext()])
        try add(2, of: id, state, content: lines(("One", one)), refs: [one])
        let shown = try show(id, in: state)
        defer { shown.close() }

        try await shown.open()

        #expect(await waitUntil { shown.element(page(1, of: 1, "One"))?.accessibilityTraits.contains(.button) == true })
        #expect(shown.value(page(1, of: 1, "One")) != L.versionPageChanged)
        #expect(!shown.labels.contains(L.versionPagesChanged(1)))
    }

    @Test func theCountLineSaysOnlyWhatThereIs() throws {
        let path = try #require(Bundle.main.path(forResource: "en-GB", ofType: "lproj"))
        let english = try #require(Bundle(path: path))
        func words(_ key: String.LocalizationValue) -> String {
            String(localized: key, bundle: english, locale: Locale(identifier: "en-GB"))
        }
        let (one, two) = (1, 2)
        #expect(words("versionHistory.pagesChanged \(one)") == "1 page changed")
        #expect(words("versionHistory.pagesChanged \(two)") + words("versionHistory.pagesAlsoRemoved \(one)") == "2 pages changed, 1 removed")
        #expect(words("versionHistory.pagesRemoved \(two)") == "2 pages removed")
    }

    @Test func aDrawingWithoutPagesSaysSo() async throws {
        let state = try makeState()
        let id = try note(in: state)
        try add(1, of: id, state, content: "only words", refs: [])
        let shown = try show(id, in: state)
        defer { shown.close() }

        try await shown.open()

        #expect(await waitUntil { shown.element(L.versionNoPages) != nil })
        #expect(shown.element("only words") == nil)
        try await shown.showText()
        #expect(await waitUntil { shown.element("only words") != nil })
    }

    /// Lines that are no pages are left out, and a file that is there twice is two pages.
    @Test func textShowsTheLinesAsTheyAre() async throws {
        let state = try makeState()
        let id = try note(in: state)
        let one = try file(in: state)
        let content = lines(("One", one)) + "\nwords\n" + lines(("Again", one))
        try add(1, of: id, state, content: content, refs: [one])
        let shown = try show(id, in: state)
        defer { shown.close() }

        try await shown.open()
        #expect(await waitUntil { shown.element(page(1, of: 2, "One")) != nil })
        #expect(await waitUntil { shown.element(page(2, of: 2, "Again")) != nil })

        try await shown.showText()
        #expect(await waitUntil { shown.element(content) != nil })
        #expect(shown.element(L.versionHistoryRestore) != nil)

        // And back, with nothing left to wait for
        try await shown.showPreview()
        #expect(await waitUntil { shown.element(page(1, of: 2, "One"))?.accessibilityTraits.contains(.button) == true })
    }

    @Test func aFileThatCannotBeShownSaysSoOnItsPageOnly() async throws {
        let state = try makeState()
        let id = try note(in: state)
        let (good, damaged) = (try file(in: state), try file(in: state))
        try state.attachmentRepo?.updateBlobData(id: damaged.data, data: Data("damaged".utf8))
        let document = try file(in: state, mimeType: "application/pdf")
        let content = lines(("Good", good), ("Damaged", damaged), ("Document", document))
        try add(1, of: id, state, content: content, refs: [good, damaged, document])
        let shown = try show(id, in: state)
        defer { shown.close() }

        try await shown.open()

        #expect(await waitUntil { shown.value(page(2, of: 3, "Damaged")) == L.attachmentsDecryptFailed })
        #expect(await waitUntil { shown.value(page(3, of: 3, "Document")) == L.attachmentsDecryptFailed })
        #expect(await waitUntil { shown.element(page(1, of: 3, "Good"))?.accessibilityTraits.contains(.button) == true })
    }

    /// Its name can't be read, and Quick Look goes by the ending of that.
    @Test func aPageOpensInQuickLookWhateverItsName() async throws {
        let state = try makeState()
        state.temporaryFiles = TemporaryFiles(root: FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString))
        let id = try note(in: state)
        var one = try file(in: state)
        one.filename = try TestVaults.foreignCiphertext()
        try add(1, of: id, state, content: lines(("One", one)), refs: [one])
        let before = try history(state)
        let shown = try show(id, in: state)
        defer {
            shown.close()
            state.temporaryFiles.removeAll()
        }

        try await shown.open()
        #expect(await waitUntil { shown.element(page(1, of: 1, "One"))?.accessibilityTraits.contains(.button) == true })
        #expect(shown.element(page(1, of: 1, "One"))?.accessibilityActivate() == true)

        func files() -> [String] {
            (FileManager.default.enumerator(atPath: state.temporaryFiles.root.path)?.allObjects as? [String] ?? [])
                .filter { $0.hasSuffix(".png") }
        }
        #expect(await waitUntil { files().count == 1 })
        #expect(try history(state) == before, "looking changes nothing")
    }

    /// The files written for Quick Look.
    private func written(_ state: AppState) -> [String] {
        (FileManager.default.enumerator(atPath: state.temporaryFiles.root.path)?.allObjects as? [String] ?? [])
            .filter { $0.hasSuffix(".png") }
    }

    /// The view can go with Quick Look still open, as it does when a restore is done.
    @Test(arguments: ["dismissed", "removed"])
    func thePictureForQuickLookGoesWithTheView(how: String) async throws {
        let state = try makeState()
        state.temporaryFiles = TemporaryFiles(root: FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString))
        let id = try note(in: state)
        let one = try file(in: state)
        try add(1, of: id, state, content: lines(("One", one)), refs: [one])
        let shown = try show(id, in: state)
        defer {
            shown.close()
            state.temporaryFiles.removeAll()
        }
        try await shown.open()
        #expect(await waitUntil { shown.element(page(1, of: 1, "One"))?.accessibilityTraits.contains(.button) == true })
        #expect(shown.element(page(1, of: 1, "One"))?.accessibilityActivate() == true)

        func isQuickLookOpen() -> Bool {
            var controller = shown.window.rootViewController
            while let next = controller?.presentedViewController { controller = next }
            return controller.map { String(describing: type(of: $0)).contains("QL") || $0 is QLPreviewController
                || $0.children.contains { $0 is QLPreviewController } } == true && controller?.view.window != nil
        }
        #expect(await waitUntil { isQuickLookOpen() })
        await Frames.pass(60)
        #expect(written(state).count == 1, "it stays for as long as it's looked at")

        if how == "dismissed" {
            shown.window.rootViewController?.dismiss(animated: false)
        } else {
            shown.window.rootViewController = nil
        }
        #expect(await waitUntil { written(state).isEmpty })
    }

    @Test func noPageIsOpenedDuringARestore() async throws {
        let state = try makeState()
        state.temporaryFiles = TemporaryFiles(root: FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString))
        let id = try note(in: state)
        let one = try file(in: state)
        try add(1, of: id, state, content: lines(("One", one)), refs: [one])
        let version = try #require(try state.versionRepo?.getVersions(noteId: id).first)
        let window = try DrawingPageHost.window(showing: UIHostingController(rootView: VersionDetailView(
            version: version, before: nil, pictures: VersionPictures(), isRestoring: .constant(true), onRestore: {}
        ).environment(state)))
        let shown = Shown(state: state, window: window)
        defer {
            shown.close()
            state.temporaryFiles.removeAll()
        }
        let label = page(1, of: 1, "One")
        #expect(await waitUntil { shown.element(label)?.accessibilityTraits.contains(.button) == true })

        _ = shown.element(label)?.accessibilityActivate()
        await Frames.pass(60)

        #expect(shown.element(label)?.accessibilityTraits.contains(.notEnabled) == true)
        #expect(written(state).isEmpty)
    }

    @Test func aDrawingIsRestoredFromItsPreview() async throws {
        let state = try makeState()
        let id = try note(in: state)
        let one = try file(in: state)
        try add(1, of: id, state, content: lines(("One", one)), refs: [one])
        let shown = try show(id, in: state)
        defer { shown.close() }

        try await shown.open()
        #expect(shown.element(L.versionHistoryRestore)?.accessibilityActivate() == true)

        #expect(await waitUntil { (try? state.storedNote(id: id))?.attachments.map(\.id) == [one.id] })
        #expect(try state.storedNote(id: id)?.content == lines(("One", one)))
    }

    // MARK: - Pictures that aren't here

    /// A version with one page whose file isn't here, and an older one with its file.
    private func versionWithMissingPage(in state: AppState) throws -> (noteId: String, missing: AttachmentRef, blob: Data) {
        let id = try note(in: state)
        let (missing, held) = (try file(in: state), try file(in: state))
        let blob = try #require(try state.attachmentRepo?.getBlob(id: missing.data))
        try state.attachmentRepo?.deleteBlob(id: missing.data)
        try add(1, of: id, state, content: lines(("Held", held)), refs: [held])
        try add(2, of: id, state, content: lines(("Gone", missing)), refs: [missing])
        return (id, missing, blob)
    }

    /// Answers once the gate is open. `asked` has what was asked for.
    @MainActor
    private final class Fetches {
        @MainActor
        private final class Record {
            var asked: [String] = []
            var answered = 0
        }

        let gate = AsyncGate()
        let pictures = VersionPictures()
        private let record = Record()
        var asked: [String] { record.asked }
        var answered: Int { record.answered }

        init(_ answer: VersionPictureState, storing blob: Data? = nil) {
            // Not this, which a test can be done with before the answer comes
            pictures.fetch = { [gate, record] state, ref in
                record.asked.append(ref.id)
                await gate.wait()
                if let blob {
                    try? state.attachmentRepo?.storeBlob(id: ref.data, mimeType: ref.mimeType, size: ref.size, data: blob)
                }
                record.answered += 1
                return answer
            }
        }
    }

    /// Counts what the screen draws, so that something late has had its chance to show.
    @MainActor
    private final class Frames: NSObject {
        private var count = 0
        @objc private func drawn() { count += 1 }

        static func pass(_ wanted: Int = 10) async {
            let frames = Frames()
            let link = CADisplayLink(target: frames, selector: #selector(drawn))
            link.add(to: .main, forMode: .common)
            #expect(await waitUntil { frames.count >= wanted })
            link.invalidate()
        }
    }

    /// Before anybody has looked, a page says nothing, and never that it's being fetched.
    @Test func aPageThatIsHereIsNeverSaidToBeFetched() async throws {
        let state = try makeState()
        let id = try note(in: state)
        let one = try file(in: state)
        try add(1, of: id, state, content: lines(("One", one)), refs: [one])
        let pictures = VersionPictures()
        let gate = AsyncGate()
        pictures.willLook = { await gate.wait() }
        let shown = try show(id, in: state, pictures: pictures)
        defer { shown.close() }
        let label = page(1, of: 1, "One")

        try await shown.open()
        #expect(await waitUntil { await gate.waitingCount == 1 })
        #expect(await waitUntil { shown.element(label) != nil })
        #expect(shown.value(label)?.isEmpty != false)
        #expect(!shown.labels.contains(L.versionFetching))

        await gate.open()
        #expect(await waitUntil { shown.element(label)?.accessibilityTraits.contains(.button) == true })
    }

    @Test(arguments: [VersionPictureState.here, .unreachable, .notOnServer])
    func aMissingPictureIsFetched(answer: VersionPictureState) async throws {
        let state = try makeState()
        let (id, missing, blob) = try versionWithMissingPage(in: state)
        let fetches = Fetches(answer, storing: answer == .here ? blob : nil)
        let shown = try show(id, in: state, pictures: fetches.pictures)
        defer { shown.close() }
        let label = page(1, of: 1, "Gone")

        try await shown.open()
        #expect(await waitUntil { shown.value(label) == "\(L.versionPageChanged), \(L.versionFetching)" })
        #expect(shown.element(label)?.accessibilityTraits.contains(.button) == false)
        await waitUntil { fetches.asked.count == 1 }

        await fetches.gate.open()
        switch answer {
        case .here:
            #expect(await waitUntil { shown.element(label)?.accessibilityTraits.contains(.button) == true })
            #expect(await waitUntil { state.versionThumbnails.cached(missing.data) != nil })
        case .unreachable:
            #expect(await waitUntil { shown.value(label)?.hasSuffix(L.versionUnreachable) == true })
        default:
            #expect(await waitUntil { shown.value(label)?.hasSuffix(L.versionNeverUploaded) == true })
        }
        #expect(fetches.asked == [missing.id])
    }

    @Test func anAnswerThatComesLateShowsNothing() async throws {
        let state = try makeState()
        let (id, _, _) = try versionWithMissingPage(in: state)
        let fetches = Fetches(.notOnServer)
        let shown = try show(id, in: state, pictures: fetches.pictures)
        defer { shown.close() }
        try await shown.open()
        await waitUntil { fetches.asked.count == 1 }

        await shown.leave()
        try await shown.open(1)
        #expect(await waitUntil { shown.element(page(1, of: 1, "Held"))?.accessibilityTraits.contains(.button) == true })
        await fetches.gate.open()
        #expect(await waitUntil { fetches.answered == 1 })
        await Frames.pass()
        #expect(!shown.labels.contains(page(1, of: 1, "Gone")))
        #expect(shown.value(page(1, of: 1, "Held"))?.contains(L.versionNeverUploaded) != true)

        // Opened again it has the answer, and nobody is asked twice
        await shown.leave()
        try await shown.open()
        #expect(await waitUntil { shown.value(page(1, of: 1, "Gone"))?.hasSuffix(L.versionNeverUploaded) == true })
        #expect(fetches.asked.count == 1)
    }

    // MARK: - A lock

    @Test func aLockTakesThePicturesWithIt() async throws {
        let state = try makeState()
        let id = try note(in: state)
        let one = try file(in: state)
        try add(1, of: id, state, content: lines(("One", one)), refs: [one])
        let shown = try show(id, in: state)
        defer { shown.close() }
        try await shown.open()
        #expect(await waitUntil { state.versionThumbnails.cached(one.data) != nil })

        state.lock()

        #expect(state.versionThumbnails.cached(one.data) == nil)
        #expect(await waitUntil { shown.element(page(1, of: 1, "One")) == nil })
    }

    @Test func aLockDuringAFetchShowsNothing() async throws {
        let state = try makeState()
        let (id, missing, _) = try versionWithMissingPage(in: state)
        let fetches = Fetches(.here)
        let shown = try show(id, in: state, pictures: fetches.pictures)
        defer { shown.close() }
        try await shown.open()
        await waitUntil { fetches.asked.count == 1 }

        state.lock()
        await fetches.gate.open()

        #expect(await waitUntil { fetches.answered == 1 })
        await Frames.pass()
        #expect(await waitUntil { shown.element(page(1, of: 1, "Gone")) == nil })
        #expect(state.versionThumbnails.cached(missing.data) == nil)
    }

    // MARK: - A Markdown version

    /// The picture's id is written in another case than the version lists it in.
    @Test func aMarkdownVersionShowsItsPreview() async throws {
        let state = try makeState()
        let id = try note(in: state)
        let (one, unused) = (try file(in: state), try file(in: state))
        try state.attachmentRepo?.deleteBlob(id: unused.data)
        let content = "# Heading\n\n![a](attachment:\(one.id.uppercased()))"
        try add(1, of: id, state, language: "markdown", content: content, refs: [one, unused])
        let fetches = Fetches(.notOnServer)
        let shown = try show(id, in: state, pictures: fetches.pictures)
        defer { shown.close() }

        try await shown.open()

        #expect(await waitUntil { await shown.run("document.querySelector('#content h1').textContent") == "Heading" })
        #expect(await waitUntil { await shown.run("document.querySelector('#content img').src.startsWith('data:image/png')") == "true" })
        #expect(await shown.run("document.querySelectorAll('#content button').length") == "0")
        #expect(fetches.asked.isEmpty, "a file that isn't drawn isn't fetched")

        try await shown.showText()
        #expect(await waitUntil { shown.element(content) != nil })
    }

    @Test func aMarkdownPictureIsDrawnWhenItArrives() async throws {
        let state = try makeState()
        let (id, missing, blob) = try versionWithMissingPage(in: state)
        try add(3, of: id, state, language: "markdown", content: "![a](attachment:\(missing.id))", refs: [missing])
        let fetches = Fetches(.here, storing: blob)
        let shown = try show(id, in: state, pictures: fetches.pictures)
        defer { shown.close() }

        try await shown.open()
        #expect(await waitUntil { shown.element(L.versionFetching) != nil })
        #expect(await waitUntil { await shown.run("document.querySelectorAll('#content img').length") == "1" })
        #expect(await shown.run("document.querySelector('#content img').src.startsWith('data:')") == "false")

        await fetches.gate.open()
        #expect(await waitUntil { await shown.run("document.querySelector('#content img').src.startsWith('data:image/png')") == "true" })
        #expect(await waitUntil { shown.element(L.versionFetching) == nil })
    }

    /// Ids are the same whatever their case, and so is the file, which is fetched once.
    @Test func aPictureWrittenInTwoCasesIsDrawnTwiceAndFetchedOnce() async throws {
        let state = try makeState()
        let (id, missing, blob) = try versionWithMissingPage(in: state)
        let (lower, upper) = (missing.id.lowercased(), missing.id.uppercased())
        let bare = upper.replacingOccurrences(of: "-", with: "")
        let content = "![a](attachment:\(lower))\n\n![b](attachment:\(upper))\n\n![c](attachment:\(bare))"
        try add(3, of: id, state, language: "markdown", content: content, refs: [missing])
        let fetches = Fetches(.here, storing: blob)
        let shown = try show(id, in: state, pictures: fetches.pictures)
        defer { shown.close() }

        try await shown.open()
        #expect(await waitUntil { await shown.run("document.querySelectorAll('#content img').length") == "3" })
        await fetches.gate.open()

        #expect(await waitUntil {
            await shown.run("document.querySelectorAll('#content img[src^=\"data:image/png\"]').length") == "3"
        })
        #expect(fetches.asked == [missing.id])
    }

    @Test func aMarkdownVersionSaysWhichPicturesItLacks() async throws {
        let state = try makeState()
        let (id, missing, _) = try versionWithMissingPage(in: state)
        try add(3, of: id, state, language: "markdown", content: "![a](attachment:\(missing.id))", refs: [missing])
        let fetches = Fetches(.unreachable)
        let shown = try show(id, in: state, pictures: fetches.pictures)
        defer { shown.close() }

        try await shown.open()
        await fetches.gate.open()

        let words = "\(L.versionPicturesMissing(1)) \(L.versionUnreachable)"
        #expect(await waitUntil { shown.labels.contains { $0.contains(words) } })
    }

    // MARK: - Making versions

    private func note(in state: AppState) throws -> String {
        try #require(try state.createNote(content: "now", syntaxLanguage: NoteType.drawing)).id
    }

    private func picture(_ colour: UIColor) -> Data {
        UIGraphicsImageRenderer(size: CGSize(width: 20, height: 28)).pngData { context in
            colour.setFill()
            context.fill(CGRect(x: 0, y: 0, width: 20, height: 28))
        }
    }

    private func isBlue(_ image: UIImage?) -> Bool {
        guard let image = image?.cgImage else { return false }
        var pixel = [UInt8](repeating: 0, count: 4)
        let space = CGColorSpaceCreateDeviceRGB()
        guard let context = CGContext(
            data: &pixel, width: 1, height: 1, bitsPerComponent: 8, bytesPerRow: 4, space: space,
            bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue
        ) else { return false }
        context.draw(image, in: CGRect(x: 0, y: 0, width: 1, height: 1))
        return pixel[2] > 200 && pixel[0] < 100
    }

    /// Store a picture that no note lists.
    private func file(
        _ colour: UIColor = .blue, in state: AppState, mimeType: String = "image/png"
    ) throws -> AttachmentRef {
        let key = try #require(state.keyManager.masterKey)
        let sealed = try AttachmentRepository.seal(picture(colour), filename: "a.ink.png", mimeType: mimeType, key: key)
        try state.attachmentRepo?.storeBlob(id: sealed.ref.data, mimeType: mimeType, size: sealed.ref.size, data: sealed.blob)
        return sealed.ref
    }

    private func lines(_ pages: (label: String, file: AttachmentRef)...) -> String {
        pages.map { DrawingNoteText.pageLine(label: $0.label, attachmentId: $0.file.id) }.joined(separator: "\n")
    }

    /// Put a version in a note's history, on the day of its number.
    private func add(
        _ number: Int, of noteId: String, _ state: AppState, reason: String = "sync",
        language: String = NoteType.drawing, content: String, refs: [AttachmentRef]
    ) throws {
        let key = try #require(state.keyManager.masterKey)
        let day = "2026-01-0\(number)T10:00:00.000Z"
        try state.versionRepo?.insertIfAbsent(NoteVersionRecord(
            versionKey: "\(noteId):\(number)", noteId: noteId, version: number, createdAt: day, syncedAt: day,
            content: CryptoService.serializeEncryptedJSON(CryptoService.encryptText(content, key: key)),
            tags: CryptoService.serializeEncryptedJSON(CryptoService.encryptStringArray([], key: key)),
            attachments: String(decoding: JSONEncoder().encode(refs), as: UTF8.self),
            syntaxLanguage: language, reason: reason
        ))
    }

    private func history(_ state: AppState) throws -> [String] {
        let tables = try TestVaults.snapshot(state)
        return ["notes", "note_versions"].flatMap { tables[$0] ?? [] }.map(\.description)
    }
}
