import CryptoKit
import Foundation
import GRDB
import Testing

@testable import Jottery

/// The pages of a Drawing note and what becomes of what is drawn on them, with bytes
/// standing in for the page's file. The web's `drawingPages.test.ts`.
@MainActor
struct DrawingPagesTests {

    // MARK: - Set-up

    private func makeState() throws -> AppState {
        let state = try TestVaults.makeState()
        state.keyManager.unlockWithKeyData(Data(repeating: 7, count: 32))
        state.isLocked = false
        let never = AsyncGate()
        state.waitOutErrorMessage = { _ in await never.wait() }
        return state
    }

    private func png(_ n: Int) -> Data { testPNG("drawing \(n)") }

    private static let noon = Date(iso8601: "2026-12-27T12:00:00Z")!

    private func stored(_ id: String, in state: AppState) throws -> DecryptedNote {
        try #require(try state.storedNote(id: id))
    }

    private func lines(of id: String, in state: AppState) throws -> [String] {
        try stored(id, in: state).content.components(separatedBy: "\n")
    }

    private func contents(of ref: AttachmentRef?, in state: AppState) throws -> Data? {
        guard let ref, let blob = try state.attachmentRepo?.getBlob(id: ref.data) else { return nil }
        return try CryptoService.decrypt(
            CryptoService.parseEncryptedJSON(String(decoding: blob, as: UTF8.self)),
            key: #require(state.keyManager.masterKey)
        )
    }

    /// The file of each page, in the order of the note's lines.
    private func inked(_ id: String, in state: AppState) throws -> [Data?] {
        let note = try stored(id, in: state)
        return try DrawingNoteText.read(note.content).pages.map { page in
            try contents(of: DrawingFile.attachment(page.attachmentId, in: note.attachments), in: state)
        }
    }

    /// Make the note have this text and these files, as a sync would.
    private func write(_ content: String, _ files: [AttachmentRef], to id: String, in state: AppState) throws {
        let key = try #require(state.keyManager.masterKey)
        try #require(state.noteRepo).rewrite(id: id) { record, _ in
            var record = try #require(record)
            let sealed = try files.map { ref in
                var ref = ref
                ref.filename = try AttachmentFilename.encrypted(ref.filename, key: key)
                return ref
            }
            record.attachments = String(decoding: try JSONEncoder().encode(sealed), as: UTF8.self)
            record.content = try CryptoService.serializeEncryptedJSON(CryptoService.encryptText(content, key: key))
            record.version += 1
            record.modifiedAt = Date().iso8601
            return [record]
        }
        state.refreshNoteFromStore(id: id)
    }

    private func file(_ n: Int, on id: String, in state: AppState) throws -> AttachmentRef {
        var ref = try #require(try state.addAttachment(
            to: id, data: png(n), filename: "Drawing 2026-01-02.ink.png", mimeType: "image/png"
        ))
        ref.filename = "Drawing 2026-01-02.ink.png"
        return ref
    }

    private func line(_ label: String, _ ref: AttachmentRef) -> String {
        DrawingNoteText.pageLine(label: label, attachmentId: ref.id)
    }

    private func emptyDrawing(in state: AppState, tags: [String] = ["garden"]) throws -> String {
        try #require(try state.createNote(tags: tags, syntaxLanguage: NoteType.drawing)).id
    }

    /// A note of three pages, with the drawings 1, 2 and 3.
    private func three(in state: AppState) throws -> (id: String, files: [AttachmentRef]) {
        let id = try emptyDrawing(in: state)
        let files = try [1, 2, 3].map { try file($0, on: id, in: state) }
        try write(zip(["One", "Two", "Three"], files).map(line).joined(separator: "\n"), files, to: id, in: state)
        return (id, files)
    }

    private func open(_ id: String, in state: AppState) -> DrawingPages {
        DrawingPages(appState: state, noteId: id, now: { Self.noon })
    }

    private func follow(_ pages: DrawingPages, in state: AppState) throws {
        pages.follow(try #require(state.displayedNote(id: pages.noteId)))
    }

    /// Counts the writes to notes, whatever makes them.
    private func countWrites(in state: AppState) throws -> () throws -> Int {
        try TestVaults.execute(state, "CREATE TABLE writes (id TEXT)", [])
        try TestVaults.execute(state, """
            CREATE TRIGGER count_writes AFTER UPDATE ON notes BEGIN INSERT INTO writes VALUES (NEW.id); END
        """, [])
        let pool = try #require(state.db).dbPool
        return { try pool.read { try Int.fetchOne($0, sql: "SELECT COUNT(*) FROM writes") ?? 0 } }
    }

    // MARK: - Drawing

    @Test("a new note's first stroke makes page one and names the note")
    func firstStroke() throws {
        let state = try makeState()
        let id = try emptyDrawing(in: state)
        let pages = open(id, in: state)
        #expect(pages.pages.map(\.status) == [.new])
        let key = pages.pages[0].id
        let writes = try countWrites(in: state)

        let target = try #require(pages.target(for: 0))
        #expect(try target.save(png(1)) == .same)

        #expect(try writes() == 1)
        let note = try stored(id, in: state)
        let title = DrawingPages.defaultTitle(on: Self.noon)
        #expect(note.attachments.count == 1)
        #expect(note.attachments.first?.filename == "Drawing 2026-12-27.ink.png")
        #expect(note.content == line(title, note.attachments[0]))
        #expect(note.linkTitle == title)
        #expect(pages.pages.map(\.label) == [title])
        #expect(pages.pages.map(\.status) == [.drawing])
        #expect(pages.pages.map(\.id) == [key], "it's still the same page on the screen")
        #expect(!pages.isReplaced)

        // From then on it is replaced
        #expect(try target.save(png(2)) == .same)
        #expect(try inked(id, in: state) == [png(2)])
        #expect(try stored(id, in: state).attachments.count == 1)
    }

    @Test("a name given before anything is drawn survives a lock", arguments: [false, true])
    func namedBeforeDrawing(isStillTyping: Bool) async throws {
        let state = try makeState()
        let id = try #require(try state.createDrawingNote()).id
        let pages = state.drawingPages(ofNote: id)
        let key = pages.pages[0].id
        pages.typeName("Shopping", forPage: key)
        if !isStillTyping {
            #expect(pages.saveName())
            #expect(pages.pages.map(\.id) == [key], "it's still the same page on the screen")
        }

        await state.requestLock()
        #expect(state.isLocked)
        state.keyManager.unlockWithKeyData(Data(repeating: 7, count: 32))
        state.isLocked = false
        state.refreshNoteFromStore(id: id)

        #expect(try stored(id, in: state).linkTitle == "Shopping")
        let after = state.drawingPages(ofNote: id)
        #expect(after.pages.map(\.label) == ["Shopping"])
        #expect(after.pages.map(\.status) == [.drawing])
        #expect(try stored(id, in: state).attachments.allSatisfy(DrawingFile.isDrawing))
        #expect(try state.createDrawingNote()?.id != id, "it isn't blank any more")

        // An empty drawing to the page, which reads it as web does
        let file = try #require(try inked(id, in: state).first ?? nil)
        let ink = try InkInFile.read(file)
        #expect(ink.strokes.isEmpty && ink.parent == nil && ink.page.paper == "plain")
        let page = try await RawDrawingPage.load()
        defer { page.close() }
        try await page.open("a", bytes: file)
        #expect(await page.next() == [.opened(token: "a", kind: .drawing)])

        // What is drawn takes its place
        _ = try #require(after.target(for: 0)).save(png(1))
        #expect(try inked(id, in: state) == [png(1)])
        #expect(after.pages.map(\.label) == ["Shopping"])
    }

    @Test func aNameThatCannotBeStoredIsNotShownAsIfItWere() throws {
        let state = try makeState()
        let id = try emptyDrawing(in: state)
        let pages = open(id, in: state)
        state.isReKeying = true
        pages.typeName("Shopping", forPage: pages.pages[0].id)
        #expect(!pages.saveName())
        #expect(pages.pages.map(\.label) == [""])
        #expect(pages.name(ofPage: pages.pages[0].id) == "Shopping", "it's still in the field")
        state.isReKeying = false
        #expect(pages.saveName())
        #expect(try stored(id, in: state).linkTitle == "Shopping")
    }

    /// As web words it: `Intl.DateTimeFormat(locale, { dateStyle: 'medium' })`.
    @Test func theFirstPageIsNamedAfterTheDay() {
        #expect(DrawingPages.dayInTitle(Self.noon, locale: Locale(identifier: "en_GB")) == "27 Dec 2026")
        #expect(DrawingPages.dayInTitle(Self.noon, locale: Locale(identifier: "de_DE")) == "27.12.2026")
        #expect(DrawingPages.dayInTitle(Self.noon, locale: Locale(identifier: "en_GB@calendar=buddhist")) == "27 Dec 2026")
    }

    @Test("leaving a page with no change writes nothing")
    func leavingUnchanged() async throws {
        let state = try makeState()
        let (id, _) = try three(in: state)
        let pages = open(id, in: state)
        let before = try TestVaults.snapshot(state)

        await state.draw(on: pages.pages[1].id, of: pages)
        let session = try #require(state.openDrawing)
        let page = FakeDrawingPage(session)
        page.open()
        #expect(page.opened.map(\.bytes) == [png(2)])
        page.answer = { .unchanged(token: $0) }
        await session.done()

        #expect(state.openDrawing == nil)
        #expect(try TestVaults.snapshot(state) == before)

        // Nor does a blank one
        let new = pages.addPage()
        await state.draw(on: pages.pages[new].id, of: pages)
        let blank = try #require(state.openDrawing)
        let blankPage = FakeDrawingPage(blank)
        blankPage.open()
        blankPage.answer = { .unchanged(token: $0) }
        await blank.done()
        #expect(try TestVaults.snapshot(state) == before)
    }

    @Test("saving page two leaves the other lines and their order alone")
    func savingPageTwo() throws {
        let state = try makeState()
        let (id, files) = try three(in: state)
        let pages = open(id, in: state)
        _ = try #require(pages.target(for: 1)).save(png(9))

        let now = try lines(of: id, in: state)
        #expect(now[0] == line("One", files[0]))
        #expect(now[1].hasPrefix("![Two]"))
        #expect(now[2] == line("Three", files[2]))
        #expect(try inked(id, in: state) == [png(1), png(9), png(3)])
        #expect(pages.current == 1)
        #expect(pages.pages.map(\.label) == ["One", "Two", "Three"])
    }

    @Test("a page whose picture has not arrived cannot be opened for drawing")
    func missingPicture() async throws {
        let state = try makeState()
        let (id, files) = try three(in: state)
        try #require(state.attachmentRepo).deleteBlob(id: files[1].data)
        let pages = open(id, in: state)
        let before = try TestVaults.snapshot(state)

        #expect(pages.pages.map(\.status) == [.drawing, .missing, .drawing])
        #expect(pages.target(for: 1) == nil)
        await state.draw(on: pages.pages[1].id, of: pages)
        #expect(state.openDrawing == nil)
        #expect(state.userErrorMessage == L.inkNotSynced)
        #expect(try TestVaults.snapshot(state) == before)

        // The others can still be drawn on, and its line stays
        _ = try #require(pages.target(for: 2)).save(png(8))
        _ = try #require(pages.target(for: 0)).save(png(7))
        #expect(try lines(of: id, in: state)[1] == line("Two", files[1]))

        // It may come later
        let key = try #require(state.keyManager.masterKey)
        let blob = try AttachmentRepository.seal(png(2), filename: "a", mimeType: "image/png", key: key).blob
        try #require(state.attachmentRepo).storeBlob(id: files[1].data, mimeType: "image/png", size: 1, data: blob)
        try follow(pages, in: state)
        #expect(pages.target(for: 1) != nil)
    }

    @Test func aPageTheNoteDoesNotListIsMissingToo() throws {
        let state = try makeState()
        let id = try emptyDrawing(in: state)
        try write("![Gone](attachment:\(CryptoService.generateUUID()))", [], to: id, in: state)
        let pages = open(id, in: state)
        #expect(pages.pages.map(\.status) == [.missing])
        #expect(pages.target(for: 0) == nil)
    }

    /// Only the drawing page can tell. What it said counts for as long as the vault is open.
    @Test(arguments: [DrawingMessage.Kind.newer, .tooDetailed, .plain])
    func aPageThatCannotBeEditedIsShownAndNotEdited(kind: DrawingMessage.Kind) async throws {
        let state = try makeState()
        let (id, _) = try three(in: state)
        let pages = open(id, in: state)
        let before = try TestVaults.snapshot(state)

        await state.draw(on: pages.pages[1].id, of: pages)
        FakeDrawingPage(try #require(state.openDrawing)).open(as: kind)

        #expect(state.openDrawing == nil)
        let status = [.newer: DrawingPages.Page.Status.newer, .tooDetailed: .tooDetailed, .plain: .plain][kind]
        #expect(pages.pages[1].status == status)
        #expect(pages.target(for: 1) == nil)
        #expect(open(id, in: state).pages[1].status == status)
        #expect(try TestVaults.snapshot(state) == before)
    }

    // MARK: - Adding

    @Test("adding a page writes nothing until it has a stroke")
    func adding() throws {
        let state = try makeState()
        let (id, _) = try three(in: state)
        let pages = open(id, in: state)
        let before = try TestVaults.snapshot(state)
        #expect(pages.addPage() == 3)
        #expect(pages.addPage() == 3, "another blank one would be of no use")
        let target = try #require(pages.target(for: 3))
        #expect(try TestVaults.snapshot(state) == before)

        let writes = try countWrites(in: state)
        _ = try target.save(png(4))
        #expect(try writes() == 1)
        let content = try stored(id, in: state).content
        #expect(content.components(separatedBy: "\n").count == 4)
        #expect(content.components(separatedBy: "\n")[3].hasPrefix("![\(L.drawingPageLabel(4))](attachment:"))
        #expect(try inked(id, in: state) == [png(1), png(2), png(3), png(4)])
        #expect(pages.current == 3)
        #expect(pages.addPage() == 4)
    }

    @Test func aNewPageKeepsItsPlaceAmongTheOthers() throws {
        let state = try makeState()
        let (id, _) = try three(in: state)
        let pages = open(id, in: state)
        pages.addPage()
        try pages.movePage(from: 3, to: 1)
        #expect(pages.pages.map(\.status) == [.drawing, .new, .drawing, .drawing])
        _ = try #require(pages.target(for: 1)).save(png(4))
        #expect(try inked(id, in: state) == [png(1), png(4), png(2), png(3)])

        pages.addPage()
        try pages.movePage(from: 4, to: 0)
        _ = try #require(pages.target(for: 0)).save(png(5))
        #expect(try inked(id, in: state) == [png(5), png(1), png(4), png(2), png(3)])
    }

    // MARK: - Removing, moving, naming

    @Test("removing a page removes its line and attachment in one write, and the old version still has it")
    func removing() throws {
        let state = try makeState()
        let (id, files) = try three(in: state)
        let pages = open(id, in: state)
        let writes = try countWrites(in: state)

        try pages.removePage(at: 1)

        #expect(try writes() == 1)
        let note = try stored(id, in: state)
        #expect(note.content == [line("One", files[0]), line("Three", files[2])].joined(separator: "\n"))
        #expect(note.attachments.map(\.id) == [files[0].id, files[2].id])
        #expect(note.attachments.map(\.filename) == [files[0].filename, files[2].filename])
        let versions = try #require(state.versionRepo).getVersions(noteId: id)
        #expect(versions.contains { $0.attachments.contains(files[1].id) })
        #expect(try contents(of: files[1], in: state) == png(2))
        #expect(pages.pages.map(\.label) == ["One", "Three"])
        #expect(state.displayedNote(id: id)?.content == note.content)
    }

    @Test func removingTheOnlyPageLeavesABlankOne() throws {
        let state = try makeState()
        let id = try emptyDrawing(in: state)
        let only = try file(1, on: id, in: state)
        try write(line("Only", only), [only], to: id, in: state)
        let pages = open(id, in: state)
        try pages.removePage(at: 0)
        #expect(try stored(id, in: state).content.isEmpty)
        #expect(try stored(id, in: state).attachments.isEmpty)
        #expect(pages.pages.map(\.status) == [.new])
    }

    @Test func aPageThatIsNotSavedYetIsRemovedWithoutAWrite() throws {
        let state = try makeState()
        let (id, _) = try three(in: state)
        let pages = open(id, in: state)
        let before = try TestVaults.snapshot(state)
        try pages.removePage(at: pages.addPage())
        #expect(pages.pages.count == 3)
        #expect(try TestVaults.snapshot(state) == before)
    }

    /// Its file is still shown by what isn't a page.
    @Test func aFileThatOtherTextNamesStays() throws {
        let state = try makeState()
        let id = try emptyDrawing(in: state)
        let only = try file(1, on: id, in: state)
        try write("\(line("One", only))\nsee [it](attachment:\(only.id))", [only], to: id, in: state)
        try open(id, in: state).removePage(at: 0)
        #expect(try stored(id, in: state).content == "see [it](attachment:\(only.id))")
        #expect(try stored(id, in: state).attachments.map(\.id) == [only.id])
    }

    @Test("moving and renaming a page keep every other line")
    func movingAndRenaming() throws {
        let state = try makeState()
        let (id, files) = try three(in: state)
        let pages = open(id, in: state)
        let first = pages.pages[0].id

        try pages.movePage(from: 0, to: 2)
        #expect(try lines(of: id, in: state) == [line("Two", files[1]), line("Three", files[2]), line("One", files[0])])
        #expect(pages.pages[2].id == first)

        try pages.renamePage(at: 1, label: " Shed [plan] ")
        #expect(try lines(of: id, in: state)[1] == line("Shed [plan]", files[2]))
        #expect(pages.pages[1].label == "Shed [plan]")
        #expect(try stored(id, in: state).attachments.count == 3)

        // Nothing to do
        let before = try TestVaults.snapshot(state)
        try pages.renamePage(at: 1, label: "  ")
        try pages.renamePage(at: 1, label: "Shed [plan]")
        try pages.movePage(from: 1, to: 1)
        #expect(try TestVaults.snapshot(state) == before)
    }

    @Test func aBlankPageThatWasNamedIsDrawnOnLikeAnyOther() throws {
        let state = try makeState()
        let id = try emptyDrawing(in: state)
        let pages = state.drawingPages(ofNote: id)
        try pages.renamePage(at: 0, label: "Shed")
        #expect(pages.pages.map(\.label) == ["Shed"])
        #expect(try stored(id, in: state).attachments.count == 1)

        _ = try #require(pages.target(for: 0)).save(png(1))
        #expect(try stored(id, in: state).linkTitle == "Shed")
        #expect(try inked(id, in: state) == [png(1)])
    }

    /// Nothing offers this, but it mustn't make two pages of one.
    @Test func namingAPageThatIsOnTheCanvasLeavesOnePage() throws {
        let state = try makeState()
        let id = try emptyDrawing(in: state)
        let pages = open(id, in: state)
        let target = try #require(pages.target(for: 0))
        try pages.renamePage(at: 0, label: "Shed")
        #expect(try target.save(png(1)) == .same)
        #expect(try inked(id, in: state) == [png(1)])
        #expect(pages.pages.map(\.label) == ["Shed"])
    }

    @Test func aNameBeingTypedIsSavedByALock() async throws {
        let state = try makeState()
        let (id, files) = try three(in: state)
        let pages = state.drawingPages(ofNote: id)
        pages.typeName("Shed", forPage: pages.pages[0].id)
        #expect(try lines(of: id, in: state)[0] == line("One", files[0]))

        await state.requestLock()

        state.keyManager.unlockWithKeyData(Data(repeating: 7, count: 32))
        #expect(try lines(of: id, in: state)[0] == line("Shed", files[0]))
    }

    @Test("text that is not a page is never deleted")
    func otherText() throws {
        let state = try makeState()
        let id = try emptyDrawing(in: state)
        let files = [try file(1, on: id, in: state), try file(2, on: id, in: state)]
        let fenced = "```\n\(line("Quoted", files[0]))\n```"
        let content = [
            "Title", "", line("One", files[0]), "![x](https://example.org/a.png)", "  ", fenced, line("Two", files[1]), "end",
        ].joined(separator: "\n")
        try write(content, files, to: id, in: state)
        let pages = open(id, in: state)
        #expect(pages.hasOtherText)
        #expect(pages.pages.map(\.label) == ["One", "Two"])
        let texts = ["Title", "![x](https://example.org/a.png)", "```", "```", "end"]
        func isKept() throws -> Bool { try lines(of: id, in: state).filter(texts.contains) == texts }

        _ = try #require(pages.target(for: 0)).save(png(8))
        #expect(try isKept())
        try pages.movePage(from: 0, to: 1)
        #expect(try isKept())
        try pages.renamePage(at: 0, label: "New")
        #expect(try isKept())
        _ = try #require(pages.target(for: pages.addPage())).save(png(9))
        #expect(try isKept())
        try pages.removePage(at: 0)
        #expect(try isKept())
        #expect(try inked(id, in: state) == [png(8), png(9)])
    }

    // MARK: - The note changes elsewhere

    @Test("a page replaced elsewhere while I was drawing on it is kept as an extra page")
    func replacedElsewhere() throws {
        let state = try makeState()
        for hasHeard in [true, false] {
            let (id, files) = try three(in: state)
            let pages = open(id, in: state)
            let target = try #require(pages.target(for: 1))
            let theirs = try file(20, on: id, in: state)
            try write(
                [line("One", files[0]), line("Two", theirs), line("Three", files[2])].joined(separator: "\n"),
                [files[0], theirs, files[2]], to: id, in: state
            )
            if hasHeard {
                try follow(pages, in: state)
                #expect(pages.pages.map(\.attachmentId) == [files[0].id, theirs.id, files[2].id])
                #expect(pages.isReplaced)
            }

            #expect(try target.save(png(9)) == .separate)

            #expect(try inked(id, in: state) == [png(1), png(20), png(9), png(3)])
            #expect(try lines(of: id, in: state)[2].hasPrefix("![Two]"))
            #expect(pages.current == 2)
            #expect(!pages.isReplaced)

            // It is a page of its own from then on
            #expect(try target.save(png(10)) == .same)
            #expect(try inked(id, in: state) == [png(1), png(20), png(10), png(3)])
        }
    }

    @Test func aPageRemovedElsewhereComesBackInItsPlace() throws {
        let state = try makeState()
        let (id, files) = try three(in: state)
        let pages = open(id, in: state)
        let target = try #require(pages.target(for: 1))
        try write([line("One", files[0]), line("Three", files[2])].joined(separator: "\n"), [files[0], files[2]], to: id, in: state)
        try follow(pages, in: state)
        #expect(pages.isReplaced)
        _ = try target.save(png(9))
        #expect(try inked(id, in: state) == [png(1), png(9), png(3)])
        #expect(pages.current == 1)
    }

    @Test("a pull that reorders pages keeps me on the page I was on")
    func reordered() throws {
        let state = try makeState()
        let (id, files) = try three(in: state)
        let pages = open(id, in: state)
        let target = try #require(pages.target(for: 1))
        let key = pages.pages[1].id
        let four = try file(4, on: id, in: state)
        let order = [files[2], four, files[0], files[1]]
        try write(order.map { line("x", $0) }.joined(separator: "\n"), files + [four], to: id, in: state)
        try follow(pages, in: state)

        #expect(pages.current == 3)
        #expect(pages.pages[3].id == key)
        #expect(!pages.isReplaced)
        _ = try target.save(png(9))
        #expect(try inked(id, in: state) == [png(3), png(4), png(1), png(9)])
    }

    @Test func aBlankPageMakesWayForPagesFromElsewhere() throws {
        let state = try makeState()
        let id = try emptyDrawing(in: state)
        let pages = open(id, in: state)
        let target = try #require(pages.target(for: 0))
        let files = [try file(1, on: id, in: state), try file(2, on: id, in: state)]
        try write(files.map { line("x", $0) }.joined(separator: "\n"), files, to: id, in: state)
        try follow(pages, in: state)
        #expect(pages.isReplaced)

        // But not if there's a stroke on it
        _ = try target.save(png(9))
        #expect(try inked(id, in: state) == [png(1), png(2), png(9)])

        // Without one, it goes
        let other = open(try emptyDrawing(in: state), in: state)
        _ = other.target(for: 0)
        try write(files.map { line("x", $0) }.joined(separator: "\n"), files, to: other.noteId, in: state)
        try follow(other, in: state)
        #expect(other.pageToShow() == 0)
        #expect(other.pages.map(\.attachmentId) == files.map(\.id))
    }

    @Test(arguments: ["locked", "archived", "deleted"])
    func whatWasDrawnGetsANoteOfItsOwnIfItsOwnCannotTakeIt(because what: String) throws {
        let state = try makeState()
        let (id, _) = try three(in: state)
        let pages = open(id, in: state)
        let target = try #require(pages.target(for: 1))
        switch what {
        case "locked": try state.toggleLock(id: id)
        case "archived": try state.archiveNote(id: id)
        default: try state.deleteNote(id: id)
        }
        let before = try stored(id, in: state).content

        guard case .newNote(let made) = try target.save(png(9)) else {
            Issue.record("It wasn't put in a new note")
            return
        }
        let note = try stored(made, in: state)
        #expect(note.syntaxLanguage == "drawing")
        #expect(note.tags == ["garden"])
        #expect(note.content == line("Two", note.attachments[0]))
        #expect(try inked(made, in: state) == [png(9)])
        #expect(try stored(id, in: state).content == before)
    }

    @Test func aRenameIsMadeOnTheNoteAsItIsNow() throws {
        let state = try makeState()
        let (id, files) = try three(in: state)
        let pages = open(id, in: state)
        try write(try stored(id, in: state).content + "\nText", files, to: id, in: state)
        try pages.renamePage(at: 0, label: "New")
        #expect(try lines(of: id, in: state) == [line("New", files[0]), line("Two", files[1]), line("Three", files[2]), "Text"])
    }

    /// What one of them does, the other hasn't heard of.
    @Test("two saves at once leave no line lost or doubled")
    func twoAtOnce() async throws {
        let state = try makeState()
        let (id, _) = try three(in: state)
        let (pages, elsewhere) = (open(id, in: state), open(id, in: state))
        let (mine, theirs) = (try #require(pages.target(for: 1)), try #require(elsewhere.target(for: 2)))

        async let one = mine.save(png(8))
        async let two = theirs.save(png(7))
        async let three = mine.save(png(9))
        _ = try await (one, two, three)
        try pages.renamePage(at: 0, label: "First")
        try elsewhere.movePage(from: 0, to: 2)

        // The two saves to one page run in whichever order they are given a turn,
        // so either may be the one that lasts.
        let files = try inked(id, in: state)
        #expect(files == [png(9), png(7), png(1)] || files == [png(8), png(7), png(1)])
        let note = try stored(id, in: state)
        #expect(note.content.contains("![First]"))
        #expect(note.content.components(separatedBy: "\n").count == 3)
        #expect(note.attachments.count == 3)
    }

    @Test("a locked or archived note offers no editing")
    func readOnly() async throws {
        let state = try makeState()
        let (id, _) = try three(in: state)
        for close in [state.toggleLock, state.archiveNote] {
            try close(id)
            let pages = open(id, in: state)
            #expect(pages.isReadOnly)
            #expect(pages.pages.map(\.label) == ["One", "Two", "Three"])
            let before = try TestVaults.snapshot(state)
            #expect(pages.target(for: 0) == nil)
            await state.draw(on: pages.pages[0].id, of: pages)
            #expect(state.openDrawing == nil)
            #expect(throws: (any Error).self) { try pages.removePage(at: 0) }
            #expect(throws: (any Error).self) { try pages.movePage(from: 0, to: 1) }
            #expect(throws: (any Error).self) { try pages.renamePage(at: 0, label: "x") }
            pages.addPage()
            #expect(pages.pages.count == 3)
            #expect(try TestVaults.snapshot(state) == before)
            if try stored(id, in: state).locked { try state.toggleLock(id: id) }
        }
    }

    // MARK: - Odd notes

    @Test func threeHundredPagesAreListedWithoutReadingAFile() throws {
        let state = try makeState()
        let (id, files) = try three(in: state)
        let gone = (0..<297).map { "![Page \($0)](attachment:\(CryptoService.generateUUID()))" }
        let content = (zip(["One", "Two", "Three"], files).map(line) + gone).joined(separator: "\n")
        try write(content, files, to: id, in: state)
        let pages = open(id, in: state)
        #expect(pages.pages.count == 300)
        #expect(pages.pages.filter { $0.status == .missing }.count == 297)
        _ = try #require(pages.target(for: 1)).save(png(9))
        #expect(try lines(of: id, in: state).suffix(297) == gone[...])
    }

    @Test func aPageListedTwiceIsShownTwiceAndBothShowWhatIsDrawn() throws {
        let state = try makeState()
        let id = try emptyDrawing(in: state)
        let only = try file(1, on: id, in: state)
        try write([line("a", only), line("b", only)].joined(separator: "\n"), [only], to: id, in: state)
        let pages = open(id, in: state)
        #expect(Set(pages.pages.map(\.id)).count == 2)
        _ = try #require(pages.target(for: 1)).save(png(9))
        #expect(try inked(id, in: state) == [png(9), png(9)])
        #expect(pages.current == 1)
    }

    @Test func anIdInCapitalsStillNamesItsPageOnceThatIsSaved() throws {
        let state = try makeState()
        let id = try emptyDrawing(in: state)
        let only = try file(1, on: id, in: state)
        try write("![a](attachment:\(only.id.uppercased()))", [only], to: id, in: state)
        let pages = open(id, in: state)
        #expect(pages.pages.map(\.status) == [.drawing])
        _ = try #require(pages.target(for: 0)).save(png(9))
        #expect(try inked(id, in: state) == [png(9)])
        #expect(pages.pages.map(\.status) == [.drawing])
    }

    // MARK: - The type

    @Test("New note does not reuse an empty drawing, and New drawing does")
    func reuse() throws {
        let state = try makeState()
        let drawing = try #require(try state.createDrawingNote())
        #expect(drawing.syntaxLanguage == "drawing")
        #expect(drawing.content.isEmpty)
        #expect(state.selectedNoteId == drawing.id)

        let note = try #require(try state.createNote())
        #expect(note.id != drawing.id)
        #expect(note.syntaxLanguage != "drawing")
        #expect(try state.createDrawingNote()?.id == drawing.id)
        #expect(state.selectedNoteId == drawing.id)

        // Not one that something was put in since the list heard of it
        let key = try #require(state.keyManager.masterKey)
        var changed = try stored(drawing.id, in: state)
        changed.content = "![a](attachment:\(CryptoService.generateUUID()))"
        try #require(state.noteRepo).update(changed, key: key)
        let second = try #require(try state.createDrawingNote())
        #expect(second.id != drawing.id)

        // Nor one that is locked, or has a tag that isn't saved yet
        try state.toggleLock(id: second.id)
        let third = try #require(try state.createDrawingNote())
        #expect(third.id != second.id)
        var tagged = third
        tagged.tags = ["x"]
        state.pendingEditorNote = tagged
        #expect(try state.createDrawingNote()?.id != third.id)
    }

    @Test("a note with text cannot become a drawing")
    func conversion() {
        let page = DrawingNoteText.pageLine(label: "One", attachmentId: CryptoService.generateUUID())
        #expect(NoteType.canChange("", to: "drawing"))
        #expect(NoteType.canChange("\(page)\n\n", to: "drawing"))
        #expect(!NoteType.canChange("Words", to: "drawing"))
        #expect(!NoteType.canChange("\(page)\nWords", to: "drawing"))
        #expect(NoteType.canChange("Words", to: "calc"))
        #expect(NoteType.all.contains("drawing"))
        #expect(!NoteType.forNewNotes.contains("drawing"))
    }

    @Test func theListSaysHowManyPagesThereAre() throws {
        let state = try makeState()
        let (id, files) = try three(in: state)
        #expect(state.displayedNote(id: id)?.preview == L.drawingPageCount(3))
        try write("\(line("One", files[0]))\n some text ", files, to: id, in: state)
        #expect(state.displayedNote(id: id)?.preview == "\(L.drawingPageCount(1)) · some text")
        try write("", [], to: id, in: state)
        #expect(state.displayedNote(id: id)?.preview == L.drawingNoPages)
    }

    /// Whoever edits the tags of a drawing doesn't edit its pages, and what they last saw
    /// of those mustn't be put back.
    @Test func anEditOfTheTagsNeverPutsOldPagesBack() throws {
        let state = try makeState()
        let (id, files) = try three(in: state)
        var fields = NoteEditorFields(note: try #require(state.displayedNote(id: id)))
        fields.tags = ["new"]
        try write(line("One", files[0]), files, to: id, in: state)
        try state.saveEditorFields(fields)
        #expect(try stored(id, in: state).content == line("One", files[0]))
        #expect(try stored(id, in: state).tags == ["new"])
    }
}
