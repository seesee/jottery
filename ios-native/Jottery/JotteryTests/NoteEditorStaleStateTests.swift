import CryptoKit
import Foundation
import SwiftUI
import Testing
import UIKit
import WebKit

@testable import Jottery

/// The editor keeps its own copy of a note. These run the real view, hosted in a
/// window, to check that copy can't overwrite something newer.
@Observable
final class EditorPresence {
    var isShown = true
    /// Set once SwiftUI has taken the editor away, which is what saves it.
    var didDisappear = false
}

/// Lets SwiftUI catch up. Several short sleeps rather than one long one: each
/// needs the main actor back, so a stalled actor can't use up the whole wait
/// before the run loop has turned.
private func settle() async {
    for _ in 0..<6 {
        try? await Task.sleep(for: .milliseconds(50))
    }
}

@MainActor
struct NoteEditorStaleStateTests {

    private struct Host: View {
        let appState: AppState
        let noteId: String
        let presence: EditorPresence

        var body: some View {
            Group {
                if presence.isShown, let note = appState.displayedNote(id: noteId) {
                    NoteEditorView(note: note)
                        .onDisappear { presence.didDisappear = true }
                }
            }
            .environment(appState)
        }
    }

    @MainActor
    private struct OpenEditor {
        let window: UIWindow
        let presence: EditorPresence

        /// Types into the real text view, as the keyboard would, once the editor
        /// has the note's text and takes input, which is when a person could.
        func typeText(_ text: String) async throws {
            await waitUntil { editorView(in: window)?.isEditable == true }
            try await typeTextAtOnce(text)
        }

        /// Types without waiting for the note's text to reach the text view.
        func typeTextAtOnce(_ text: String) async throws {
            // Layout can take a moment while other tests share the main thread.
            await waitUntil { firstTextInput(in: window) != nil }
            let textView = try #require(firstTextInput(in: window))
            textView.becomeFirstResponder()
            await waitUntil { textView.isFirstResponder }
            let before = shownText
            (textView as? UIKeyInput)?.insertText(text)
            await waitUntil { shownText != before }
            await settle()
        }

        /// Puts `text` in place of all there is, as Select All and Paste would.
        func replaceAll(with text: String) throws {
            let input = try #require(firstTextInput(in: window) as? UITextInput)
            let all = try #require(input.textRange(from: input.beginningOfDocument, to: input.endOfDocument))
            input.replace(all, withText: text)
        }

        /// What the text view holds.
        var shownText: String? {
            guard let input = firstTextInput(in: window) as? UITextInput,
                  let all = input.textRange(from: input.beginningOfDocument, to: input.endOfDocument) else {
                return nil
            }
            return input.text(in: all)
        }

        /// The page of a calc or outliner note.
        var webView: WKWebView? { webView(in: window) }

        func pageShows(_ text: String) async -> Bool {
            guard let webView else { return false }
            return await withCheckedContinuation { continuation in
                webView.evaluateJavaScript("document.body.innerText") { shown, _ in
                    continuation.resume(returning: (shown as? String)?.contains(text) == true)
                }
            }
        }

        private func webView(in view: UIView) -> WKWebView? {
            if let webView = view as? WKWebView { return webView }
            return view.subviews.lazy.compactMap { webView(in: $0) }.first
        }

        /// Waits for a change from outside to reach the text view.
        func waitToShow(_ text: String) async {
            await waitUntil { shownText == text }
        }

        private func editorView(in view: UIView) -> EditorTextView? {
            if let editor = view as? EditorTextView { return editor }
            return view.subviews.lazy.compactMap { editorView(in: $0) }.first
        }

        private func firstTextInput(in view: UIView) -> UIView? {
            if view is UITextInput, !(view is UITextField) { return view }
            return view.subviews.lazy.compactMap { firstTextInput(in: $0) }.first
        }

        /// Leaving the note is what saves anything the editor thinks has changed.
        func leave() async {
            presence.isShown = false
            await waitUntil { presence.didDisappear }
            window.isHidden = true
        }
    }

    private func open(_ noteId: String, in state: AppState) async -> OpenEditor {
        let presence = EditorPresence()
        // Attached to the app's scene: without one, nothing lays out.
        let scene = UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }.first
        let window = scene.map { UIWindow(windowScene: $0) } ?? UIWindow(frame: UIScreen.main.bounds)
        window.rootViewController = UIHostingController(
            rootView: Host(appState: state, noteId: noteId, presence: presence)
        )
        window.makeKeyAndVisible()
        let editor = OpenEditor(window: window, presence: presence)
        await waitUntil { editor.shownText != nil || editor.webView != nil }
        return editor
    }

    private func makeVault() async throws -> AppState {
        let state = try TestVaults.makeState()
        try await state.createVault(password: "correct-horse-battery-staple")
        return state
    }

    /// A note showing its text editor rather than the preview.
    private func editableNote(in state: AppState) throws -> DecryptedNote {
        var note = try #require(try state.createNote(content: "start"))
        note.showPreview = false
        try state.saveNote(note)
        return try #require(state.displayedNote(id: note.id))
    }

    private func storedContent(of noteId: String, in state: AppState) throws -> String? {
        try #require(state.noteRepo).get(id: noteId, key: #require(state.keyManager.masterKey))?.content
    }

    @Test func aRestoredVersionSurvivesLeavingTheNote() async throws {
        let state = try await makeVault()
        var note = try #require(try state.createNote(content: "the earlier text"))
        let noteRepo = try #require(state.noteRepo)
        let versionRepo = try #require(state.versionRepo)
        try versionRepo.createVersion(from: #require(try noteRepo.getRaw(id: note.id)), reason: "sync")
        note.content = "the later text"
        try state.saveNote(note)
        let version = try #require(try versionRepo.getVersions(noteId: note.id).first)

        let editor = await open(note.id, in: state)
        try await state.restoreVersion(noteId: note.id, version: version)
        await editor.waitToShow("the earlier text")
        await editor.leave()

        #expect(try storedContent(of: note.id, in: state) == "the earlier text")
    }

    @Test func typedTextIsSavedOnLeaving() async throws {
        let state = try await makeVault()
        let note = try editableNote(in: state)

        let editor = await open(note.id, in: state)
        try await editor.typeText("typed ")
        await editor.leave()

        let stored = try #require(try storedContent(of: note.id, in: state))
        #expect(stored.contains("typed"))
        #expect(stored.contains("start"))
    }

    /// The lock takes the editor away, which mustn't take the only copy with it.
    @Test func typedTextThatALockCouldNotSaveWaitsForTheUnlock() async throws {
        let state = try await makeVault()
        let note = try editableNote(in: state)

        let editor = await open(note.id, in: state)
        try await editor.typeText("typed ")
        try TestVaults.execute(state, "CREATE TRIGGER no_writes BEFORE UPDATE ON notes BEGIN SELECT RAISE(ABORT, 'disk full'); END", [])
        var edited = note
        edited.content = "typed start"
        state.pendingEditorNote = edited
        state.lock()
        await editor.leave()
        #expect(state.waitingEdits.map(\.note.content) == ["typed start"])

        try TestVaults.execute(state, "DROP TRIGGER no_writes", [])
        try await state.unlock(password: "correct-horse-battery-staple")
        #expect(try storedContent(of: note.id, in: state) == "typed start")
    }

    /// With the vault locked there's no key, and no note on show either.
    @Test func anEditThatComesAfterALockWaitsForTheUnlock() async throws {
        let password = "correct-horse-battery-staple"
        let state = try await makeVault()
        let note = try #require(try state.createNote(content: "before"))
        var fields = NoteEditorFields(note: note)
        fields.content = "the edit"
        state.lock()
        state.pendingEditorNote = fields.applied(to: note)

        #expect(throws: AppStateError.self) { try state.saveNote(note) }
        #expect(!state.saveEditorEdits(toNotes: [note.id]))
        fields.content = "the later edit"
        #expect(!state.saveEditorEdit(fields))
        #expect(state.waitingEdits.last?.note.content == "the later edit")
        #expect(state.pendingEditorNote == nil)
        #expect(state.userErrorMessage == L.errorCouldntSaveNote)

        try await state.unlock(password: password)
        let key = try #require(state.keyManager.masterKey)
        #expect(try state.noteRepo?.get(id: note.id, key: key)?.content == "the later edit")
        #expect(state.pendingEditorNote == nil)
    }

    /// The text view exists, and can be typed into, a moment before the note's text
    /// is put into it. What is typed then must not become the whole note.
    @Test func typingBeforeTheTextHasLoadedDoesNotReplaceTheNote() async throws {
        let state = try await makeVault()
        let note = try editableNote(in: state)

        let editor = await open(note.id, in: state)
        try await editor.typeTextAtOnce("typed ")
        await editor.leave()

        let stored = try #require(try storedContent(of: note.id, in: state))
        #expect(stored.contains("start"))
    }

    @Test func typedTextWinsOverAnArrivingChangeWhichGoesToHistory() async throws {
        let state = try await makeVault()
        var note = try editableNote(in: state)
        let versionRepo = try #require(state.versionRepo)

        let editor = await open(note.id, in: state)
        try await editor.typeText("typed ")
        note.content = "arrived from elsewhere"
        try state.saveNote(note)
        // The editor keeps the typing, and puts what arrived in history.
        try await waitUntil {
            try versionRepo.getVersions(noteId: note.id).contains { $0.reason == "pre-overwrite" }
        }
        await editor.leave()

        let stored = try #require(try storedContent(of: note.id, in: state))
        #expect(stored.contains("typed"))
        let versions = try versionRepo.getVersions(noteId: note.id)
        #expect(versions.contains { $0.reason == "pre-overwrite" })
    }

    // MARK: - Replacing an attachment while the note is open

    /// A note showing its text editor, with an attachment its text names if
    /// `isNamed`.
    private func noteWithDrawing(isNamed: Bool = true, in state: AppState) throws -> (id: String, drawing: AttachmentRef) {
        var note = try editableNote(in: state)
        let drawing = try #require(try state.addAttachment(
            to: note.id, data: Data("one".utf8), filename: "one.png", mimeType: "image/png"
        ))
        if isNamed {
            note.content = "start ![a](attachment:\(drawing.id))"
            try state.saveNote(note)
        }
        return (note.id, drawing)
    }

    private func replace(_ drawing: AttachmentRef, on id: String, in state: AppState) throws -> AttachmentRef {
        try state.replaceAttachment(
            in: id, attachmentId: drawing.id, data: Data("two".utf8), filename: "two.png", mimeType: "image/png"
        )
    }

    /// With `savesFirst`, the editor sees only the note as it is after both.
    @Test(arguments: [false, true])
    func typingSurvivesAReplaceAndNamesTheNewAttachment(savesFirst: Bool) async throws {
        let state = try await makeVault()
        let (id, old) = try noteWithDrawing(in: state)
        let editor = await open(id, in: state)
        try await editor.typeText("typed ")

        if savesFirst { #expect(state.saveEditorEdits(toNotes: [id])) }
        let new = try replace(old, on: id, in: state)
        await waitUntil { editor.shownText?.contains(new.id) == true }
        let shown = try #require(editor.shownText)
        #expect(shown.contains("typed "))
        #expect(!shown.contains(old.id))
        await editor.leave()

        #expect(try storedContent(of: id, in: state) == shown)
        // The replace isn't a change from elsewhere for the editor to set aside.
        let versions = try #require(state.versionRepo).getVersions(noteId: id)
        #expect(!versions.contains { $0.reason == "pre-overwrite" })
    }

    /// The stored text doesn't change then, only the attachment.
    @Test func aReferenceNotYetSavedFollowsAReplace() async throws {
        let state = try await makeVault()
        let (id, old) = try noteWithDrawing(isNamed: false, in: state)
        let editor = await open(id, in: state)
        try await editor.typeText("![a](attachment:\(old.id))")

        let new = try replace(old, on: id, in: state)
        await waitUntil { editor.shownText?.contains(new.id) == true }
        await editor.leave()

        let stored = try #require(try storedContent(of: id, in: state))
        #expect(stored.contains("![a](attachment:\(new.id))"))
        #expect(!stored.contains(old.id))
    }

    /// Leaving at once, before the editor has been told of the change.
    @Test func leavingStraightAfterAReplaceSavesTheNewId() async throws {
        let state = try await makeVault()
        let (id, old) = try noteWithDrawing(in: state)
        let editor = await open(id, in: state)
        try await editor.typeText("typed ")

        let new = try replace(old, on: id, in: state)
        await editor.leave()

        let stored = try #require(try storedContent(of: id, in: state))
        #expect(stored.contains("typed "))
        #expect(stored.contains(new.id))
        #expect(!stored.contains(old.id))
    }

    /// The editor hears of both at once, with the id in between already gone.
    @Test func typingSurvivesTwoReplacesInOneTurn() async throws {
        let state = try await makeVault()
        let (id, first) = try noteWithDrawing(in: state)
        let editor = await open(id, in: state)
        try await editor.typeText("typed ")

        let second = try replace(first, on: id, in: state)
        let third = try replace(second, on: id, in: state)
        await waitUntil { editor.shownText?.contains(third.id) == true }
        let shown = try #require(editor.shownText)
        #expect(shown.contains("typed "))
        #expect(!shown.contains(first.id))
        #expect(!shown.contains(second.id))
        await editor.leave()

        #expect(try storedContent(of: id, in: state) == shown)
        let versions = try #require(state.versionRepo).getVersions(noteId: id)
        #expect(!versions.contains { $0.reason == "pre-overwrite" })
    }

    /// Their editors are web pages, which hand over the whole text at each change.
    @Test(arguments: [("calc", "40 + 2\n# "), ("outliner", "- first\n- ")])
    func typingInAWebEditorSurvivesAReplace(language: String, start: String) async throws {
        let state = try await makeVault()
        let (id, old) = try noteWithDrawing(in: state)
        var note = try #require(state.displayedNote(id: id))
        note.syntaxLanguage = language
        note.content = "\(start)![a](attachment:\(old.id))"
        try state.saveNote(note)
        let editor = await open(id, in: state)
        await waitUntil { await editor.pageShows(old.id) }
        let page = try #require(editor.webView)
        let coordinator = try #require(page.navigationDelegate as? WebEditorView.Coordinator)
        let typed = note.content.replacingOccurrences(of: start, with: "\(start)typed ")
        coordinator.receive(["type": "contentChanged", "content": typed], fromMainFrame: true)
        await waitUntil { state.pendingEditorNote?.content == typed }

        let new = try replace(old, on: id, in: state)
        await waitUntil { await editor.pageShows(new.id) }
        #expect(await editor.pageShows("typed "))
        #expect(await !editor.pageShows(old.id))
        await editor.leave()

        #expect(try storedContent(of: id, in: state) == typed.replacingOccurrences(of: old.id, with: new.id))
        let versions = try #require(state.versionRepo).getVersions(noteId: id)
        #expect(!versions.contains { $0.reason == "pre-overwrite" })
    }

    /// A lock saves what is typed and adds the drawing in one turn, so the editor hears
    /// of both at once. Taken for a change from elsewhere, its own text would win, and
    /// the drawing's line would be gone.
    @Test func aDrawingAddedWithTypingUnsavedShowsInTheEditor() async throws {
        let state = try await makeVault()
        let note = try editableNote(in: state)
        let editor = await open(note.id, in: state)
        try await editor.typeText("typed ")
        await waitUntil { state.pendingEditorNote != nil }
        let drawing = OpenDrawing(appState: state, noteId: note.id, opened: nil, insertAt: nil)

        #expect(try drawing.save(testPNG("one")) == .same)
        let line = AttachmentMarkdown.reference(to: try #require(drawing.attachment))
        let saved = try #require(try storedContent(of: note.id, in: state))
        await editor.waitToShow(saved)
        #expect(editor.shownText == saved)
        await editor.leave()

        let stored = try #require(try storedContent(of: note.id, in: state))
        #expect(stored.contains("typed"))
        #expect(stored.contains(line))
    }

    /// Going back to the text from before a drawing is an edit like any other later on.
    @Test func textGoneBackToAfterADrawingIsKeptOverAnArrivingChange() async throws {
        let state = try await makeVault()
        let note = try editableNote(in: state)
        let versionRepo = try #require(state.versionRepo)
        let editor = await open(note.id, in: state)
        try await editor.typeText("typed ")
        await waitUntil { state.pendingEditorNote != nil }
        let before = try #require(editor.shownText)
        let drawing = OpenDrawing(appState: state, noteId: note.id, opened: nil, insertAt: nil)
        _ = try drawing.save(testPNG("one"))
        let saved = try #require(try storedContent(of: note.id, in: state))
        await editor.waitToShow(saved)

        try editor.replaceAll(with: before)
        await waitUntil { state.pendingEditorNote?.content == before }
        var arriving = try #require(state.displayedNote(id: note.id))
        arriving.content = "arrived from elsewhere"
        try state.saveNote(arriving)
        try await waitUntil {
            try versionRepo.getVersions(noteId: note.id).contains { $0.reason == "pre-overwrite" }
        }
        await editor.leave()

        #expect(try storedContent(of: note.id, in: state) == before)
    }

    @Test func aPinMadeAfterTheEditorLoadedIsKeptWhenItSaves() async throws {
        let state = try await makeVault()
        var note = try #require(try state.createNote(content: "first"))
        let opened = NoteEditorFields(note: note)

        try state.togglePin(id: note.id)
        var edited = opened
        edited.content = "second"
        try state.saveEditorFields(edited)

        note = try #require(state.displayedNote(id: note.id))
        #expect(note.content == "second")
        #expect(note.pinned)
    }

    @Test func keepingTheCurrentVersionAddsItToHistory() async throws {
        let state = try await makeVault()
        let note = try #require(try state.createNote(content: "arrived from elsewhere"))
        let versionRepo = try #require(state.versionRepo)
        let before = try versionRepo.getVersions(noteId: note.id).count

        try state.keepCurrentVersion(ofNote: note.id)

        #expect(try versionRepo.getVersions(noteId: note.id).count == before + 1)
    }

    @Test func reconcilingWithTheEditorsOwnSaveDoesNothing() throws {
        var note = NoteEditorFields(note: try sampleNote())
        note.content = "saved"
        #expect(NoteEditorFields.reconcile(editor: note, baseline: note, incoming: note) == .nothing)
    }

    @Test func reconcilingWithNoEditsAdoptsWhatArrived() throws {
        let loaded = NoteEditorFields(note: try sampleNote())
        var incoming = loaded
        incoming.content = "from elsewhere"
        #expect(NoteEditorFields.reconcile(editor: loaded, baseline: loaded, incoming: incoming) == .adopt)
    }

    @Test func reconcilingWithEditsKeepsThem() throws {
        let loaded = NoteEditorFields(note: try sampleNote())
        var editor = loaded
        editor.content = "being typed"
        var incoming = loaded
        incoming.content = "from elsewhere"
        #expect(NoteEditorFields.reconcile(editor: editor, baseline: loaded, incoming: incoming) == .keepEdits)
    }

    @Test func reconcilingWhenTheSameTextArrivedDoesNothing() throws {
        let loaded = NoteEditorFields(note: try sampleNote())
        var editor = loaded
        editor.content = "same on both"
        #expect(NoteEditorFields.reconcile(editor: editor, baseline: loaded, incoming: editor) == .nothing)
    }

    @Test func aReplacedAttachmentIsFollowedWithoutLosingEdits() throws {
        let old = UUID().uuidString.lowercased()
        let new = UUID().uuidString.lowercased()
        var loaded = NoteEditorFields(note: try sampleNote())
        loaded.content = "![a](attachment:\(old))"
        var editor = loaded
        editor.content += " being typed"
        var incoming = loaded
        incoming.content = "![a](attachment:\(new))"

        let baseline = loaded.following([old: new])

        #expect(baseline == incoming)
        #expect(editor.following([old: new]).content == "![a](attachment:\(new)) being typed")
        #expect(NoteEditorFields.reconcile(
            editor: editor.following([old: new]), baseline: baseline, incoming: incoming
        ) == .nothing)
    }

    /// The editor asks at every key press for the rest of the session, and going
    /// through a long note for its references is slow.
    @Test func textThatNamesNoReplacedAttachmentIsNotRewritten() throws {
        let old = UUID().uuidString.lowercased()
        let new = UUID().uuidString.lowercased()
        var fields = NoteEditorFields(note: try sampleNote())
        for text in ["", "no references", "![a](attachment:\(new)) and ![é](attachment:report.pdf)"] {
            fields.content = text
            let followed = fields.following([old: new], rewriting: { text, _ in
                Issue.record("went through \(text)")
                return text
            })
            #expect(followed == fields)
        }
    }

    /// A combining mark straight after an id joins its last character.
    @Test(arguments: ["ID", "BARE.png", "BARE\u{301}"])
    func everyFormOfAReplacedIdIsStillFollowed(form: String) throws {
        let old = UUID().uuidString.lowercased()
        let new = UUID().uuidString.lowercased()
        func text(_ id: String) -> String {
            let reference = form.replacingOccurrences(of: "ID", with: id)
                .replacingOccurrences(of: "BARE", with: id.replacingOccurrences(of: "-", with: ""))
            return "é ![a](attachment:\(reference))"
        }
        var fields = NoteEditorFields(note: try sampleNote())
        fields.content = text(old)

        #expect(fields.following([UUID().uuidString: UUID().uuidString, old: new]).content == text(new))
    }

    @Test func onlyAnAttachmentTheNoteNoLongerListsIsFollowed() async throws {
        let state = try await makeVault()
        let (id, first) = try noteWithDrawing(in: state)
        #expect(state.replacedAttachments(ofNote: id).isEmpty)

        let second = try replace(first, on: id, in: state)
        let third = try replace(second, on: id, in: state)
        #expect(state.replacedAttachments(ofNote: id) == [first.id: third.id, second.id: third.id])

        let version = try #require(try state.versionRepo?.getVersions(noteId: id).first {
            $0.attachments.contains(first.id)
        })
        try await state.restoreVersion(noteId: id, version: version)
        #expect(state.replacedAttachments(ofNote: id).isEmpty)

        let fourth = try replace(first, on: id, in: state)
        #expect(state.replacedAttachments(ofNote: id) == [first.id: fourth.id])
    }

    private func sampleNote() throws -> DecryptedNote {
        let state = try TestVaults.makeState()
        state.keyManager.unlockWithKeyData(Data(repeating: 7, count: 32))
        return try #require(try state.createNote(content: "loaded"))
    }

    @Test func aChangeFromElsewhereSurvivesLeavingTheNote() async throws {
        let state = try await makeVault()
        var note = try #require(try state.createNote(content: "what the editor loaded"))

        let editor = await open(note.id, in: state)
        note.content = "edited on another device"
        try state.saveNote(note)
        await editor.waitToShow("edited on another device")
        await editor.leave()

        #expect(try storedContent(of: note.id, in: state) == "edited on another device")
    }
}
