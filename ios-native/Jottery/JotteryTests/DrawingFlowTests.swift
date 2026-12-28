import CryptoKit
import Foundation
import GRDB
import Testing

@testable import Jottery

/// Where a drawing on the canvas is saved, with bytes standing in for the page's
/// file. The rules are the web's (`drawingFlow.ts`): whatever became of the note or
/// of the attachment meanwhile, the drawing is kept somewhere, once.
@MainActor
struct DrawingFlowTests {

    // MARK: - Set-up

    private func makeState() throws -> AppState {
        let state = try TestVaults.makeState()
        state.keyManager.unlockWithKeyData(Data(repeating: 7, count: 32))
        state.isLocked = false
        return state
    }

    private func png(_ text: String) -> Data { testPNG(text) }

    private func stored(_ id: String, in state: AppState) throws -> DecryptedNote {
        let key = try #require(state.keyManager.masterKey)
        return try #require(try state.noteRepo?.get(id: id, key: key))
    }

    private func contents(of ref: AttachmentRef, in state: AppState) throws -> Data {
        let blob = try #require(try state.attachmentRepo?.getBlob(id: ref.data))
        let sealed = try CryptoService.parseEncryptedJSON(String(decoding: blob, as: UTF8.self))
        return try CryptoService.decrypt(sealed, key: #require(state.keyManager.masterKey))
    }

    /// The text of each version kept of a note, oldest first.
    private func history(of id: String, in state: AppState) throws -> [String] {
        let key = try #require(state.keyManager.masterKey)
        return try #require(state.versionRepo).getVersions(noteId: id).map {
            try CryptoService.decryptText(CryptoService.parseEncryptedJSON($0.content), key: key)
        }
    }

    /// A note with a drawing and another picture after it.
    private func noteWithDrawing(
        in state: AppState, tags: [String] = []
    ) throws -> (id: String, drawing: AttachmentRef, other: AttachmentRef) {
        var note = try #require(try state.createNote(content: "x", tags: tags))
        let drawing = try #require(try state.addAttachment(
            to: note.id, data: png("one"), filename: "Drawing 2026-01-02.ink.png", mimeType: "image/png"
        ))
        let other = try #require(try state.addAttachment(
            to: note.id, data: png("other"), filename: "other.png", mimeType: "image/png"
        ))
        note = try stored(note.id, in: state)
        note.content = "above\n![d](attachment:\(drawing.id))\n![o](attachment:\(other.id))"
        try state.saveNote(note)
        return (note.id, drawing, other)
    }

    private func day(_ text: String) throws -> Date { try #require(Date(iso8601: text)) }

    // MARK: - The file

    @Test func aDrawingIsNamedAfterTheUsersOwnDay() throws {
        var calendar = Calendar(identifier: .buddhist)
        calendar.timeZone = try #require(TimeZone(identifier: "Pacific/Auckland"))

        #expect(DrawingFile.newName(on: try day("2026-12-26T20:00:00Z"), calendar: calendar) == "Drawing 2026-12-27.ink.png")
        calendar.timeZone = try #require(TimeZone(identifier: "America/New_York"))
        #expect(DrawingFile.newName(on: try day("2026-01-02T03:00:00Z"), calendar: calendar) == "Drawing 2026-01-01.ink.png")
    }

    @Test(arguments: [
        ("Drawing 2026-12-26.ink.png", true), ("a.INK.PNG", true), ("a.png", false),
        ("ink.png", false), ("a.ink.png.txt", false), ("", false),
    ])
    func aDrawingIsKnownByItsName(name: String, isDrawing: Bool) {
        let ref = AttachmentRef(id: "a", filename: name, mimeType: "image/png", size: 1, data: "a")
        #expect(DrawingFile.isDrawing(ref) == isDrawing)
    }

    @Test func aDrawingsReferenceHasItsWholeName() {
        let drawing = AttachmentRef(id: "a", filename: "Drawing [1].ink.png", mimeType: "image/png", size: 1, data: "a")
        let photo = AttachmentRef(id: "b", filename: "photo.png", mimeType: "image/png", size: 1, data: "b")

        #expect(AttachmentMarkdown.reference(to: drawing) == "![Drawing \\[1\\].ink.png](attachment:a)")
        #expect(AttachmentMarkdown.reference(to: photo) == "![photo](attachment:b)")
    }

    // MARK: - A new drawing

    @Test("the first Done adds the drawing and its line in one write")
    func firstDone() throws {
        let state = try makeState()
        let note = try #require(try state.createNote(content: "before after"))
        // Counts the writes to the note, whatever makes them.
        try TestVaults.execute(state, "CREATE TABLE writes (content TEXT, attachments TEXT)", [])
        try TestVaults.execute(state, """
            CREATE TRIGGER count_writes AFTER UPDATE ON notes
            BEGIN INSERT INTO writes VALUES (NEW.content, NEW.attachments); END
        """, [])
        let made = try day("2026-05-06T12:00:00Z")
        let drawing = OpenDrawing(appState: state, noteId: note.id, opened: nil, insertAt: 7, now: { made })

        #expect(try drawing.save(png("one")) == .same)

        let ref = try #require(drawing.attachment)
        let saved = try stored(note.id, in: state)
        #expect(saved.content == "before ![Drawing 2026-05-06.ink.png](attachment:\(ref.id))after")
        #expect(saved.attachments == [ref])
        #expect(ref.filename == "Drawing 2026-05-06.ink.png")
        #expect(ref.mimeType == "image/png")
        #expect(try contents(of: ref, in: state) == png("one"))
        #expect(state.displayedNote(id: note.id)?.content == saved.content)
        #expect(saved.needsSync)
        let writes = try #require(state.db).dbPool.read { try Int.fetchOne($0, sql: "SELECT COUNT(*) FROM writes") }
        #expect(writes == 1)
        #expect(try history(of: note.id, in: state) == ["before after"])
    }

    /// The canvas is what knows whether anything was drawn: with nothing to save,
    /// the page says so, and `save` isn't called (`DrawingSession`).
    @Test("closing with no change writes nothing")
    func closingWithoutAChange() async throws {
        let state = try makeState()
        let (id, ref, _) = try noteWithDrawing(in: state)
        let before = try TestVaults.snapshot(state)

        for opened in [nil, ref] {
            let session = DrawingSession(
                appState: state, noteId: id, attachment: opened, bytes: opened == nil ? nil : png("one"), insertAt: nil
            )
            let page = FakeDrawingPage(session)
            state.openDrawing = session
            page.open()
            page.answer = { .unchanged(token: $0) }
            await session.done()

            #expect(state.openDrawing == nil)
            #expect(session.isClosed)
        }
        #expect(try TestVaults.snapshot(state) == before)
    }

    @Test(arguments: [
        // Text as it was; changed after the cursor; before it; on both sides; no cursor.
        ("a b", 2, "a b", "a Xb"), ("a b", 2, "a b more", "a Xb more"), ("a b", 2, "new a b", "new a Xb"),
        ("a b", 1, "c", "c\n\nX"), ("a b", nil, "a b", "a b\n\nX"), ("", nil, "", "X"), (" \n", nil, " \n", "X"),
        // Never past the end, nor inside a character.
        ("a", 9, "a", "a\n\nX"), ("😀", 1, "😀", "😀\n\nX"), ("😀b", 2, "😀b", "😀Xb"),
    ] as [(String, Int?, String, String)])
    func aDrawingGoesWhereTheCursorWas(opened: String, offset: Int?, now: String, expected: String) {
        #expect(DrawingText.inserting("X", at: offset, of: opened, in: now) == expected)
    }

    @Test("typed text waiting to be saved is flushed before the drawing is inserted")
    func typedTextIsFlushed() throws {
        let state = try makeState()
        let note = try #require(try state.createNote(content: "old"))
        var typed = note
        typed.content = "old and typed"
        state.pendingEditorNote = typed
        let drawing = OpenDrawing(appState: state, noteId: note.id, opened: nil, insertAt: 13)

        #expect(try drawing.save(png("one")) == .same)

        let ref = try #require(drawing.attachment)
        #expect(try stored(note.id, in: state).content == "old and typed\(AttachmentMarkdown.reference(to: ref))")
        #expect(state.pendingEditorNote == nil)
        // The open editor still shows the text as typed, and must take the drawing in.
        #expect(state.textBeforeDrawing[note.id] == NoteEditorFields(note: typed))
    }

    @Test func aFlushThatFailsStopsTheSave() throws {
        let state = try makeState()
        let note = try #require(try state.createNote(content: "old"))
        var typed = note
        typed.content = "typed"
        state.pendingEditorNote = typed
        try TestVaults.execute(state, """
            CREATE TRIGGER refuse BEFORE UPDATE ON notes BEGIN SELECT RAISE(ABORT, 'refused'); END
        """, [])
        let drawing = OpenDrawing(appState: state, noteId: note.id, opened: nil, insertAt: nil)

        #expect(throws: (any Error).self) { try drawing.save(png("one")) }

        #expect(state.pendingEditorNote?.content == "typed")
        #expect(drawing.attachment == nil)
    }

    // MARK: - An edited one

    @Test("editing swaps the attachment and keeps the old one in history")
    func editingSwaps() throws {
        let state = try makeState()
        let (id, old, other) = try noteWithDrawing(in: state)
        let before = try stored(id, in: state).content
        let drawing = OpenDrawing(appState: state, noteId: id, opened: old, insertAt: nil)

        #expect(try drawing.save(png("two")) == .same)

        let new = try #require(drawing.attachment)
        let note = try stored(id, in: state)
        #expect(new.id != old.id)
        #expect(new.filename == old.filename)
        #expect(note.attachments.map(\.id) == [new.id, other.id])
        #expect(note.content == before.replacingOccurrences(of: old.id, with: new.id))
        #expect(try contents(of: new, in: state) == png("two"))
        #expect(try history(of: id, in: state).contains(before))
        #expect(try contents(of: old, in: state) == png("one"))

        // And goes on from there
        #expect(try drawing.save(png("three")) == .same)
        #expect(try stored(id, in: state).attachments.map(\.id) == [try #require(drawing.attachment).id, other.id])
    }

    @Test("ids in another case still find the attachment")
    func idsInAnotherCase() throws {
        let state = try makeState()
        let (id, old, other) = try noteWithDrawing(in: state)
        let asked = AttachmentRef(
            id: old.id.uppercased(), filename: old.filename, mimeType: old.mimeType, size: old.size, data: old.data
        )
        let drawing = OpenDrawing(appState: state, noteId: id, opened: asked, insertAt: nil)

        #expect(try drawing.save(png("two")) == .same)

        let new = try #require(drawing.attachment)
        #expect(try stored(id, in: state).attachments.map(\.id) == [new.id, other.id])
    }

    // MARK: - Changed meanwhile

    @Test("a drawing replaced elsewhere is kept as a separate drawing beside it")
    func replacedElsewhere() throws {
        let state = try makeState()
        let (id, old, other) = try noteWithDrawing(in: state)
        let drawing = OpenDrawing(appState: state, noteId: id, opened: old, insertAt: nil)
        let theirs = try state.replaceAttachment(
            in: id, attachmentId: old.id, data: png("theirs"), filename: old.filename, mimeType: "image/png"
        )

        #expect(try drawing.save(png("mine")) == .separate)

        let mine = try #require(drawing.attachment)
        let note = try stored(id, in: state)
        #expect(note.attachments.map(\.id) == [theirs.id, other.id, mine.id])
        #expect(note.content == """
        above
        ![d](attachment:\(theirs.id))
        \(AttachmentMarkdown.reference(to: mine))
        ![o](attachment:\(other.id))
        """)
        #expect(try contents(of: theirs, in: state) == png("theirs"))
        #expect(try contents(of: mine, in: state) == png("mine"))
        // It has a place of its own now
        #expect(try drawing.save(png("mine again")) == .same)
        #expect(try contents(of: theirs, in: state) == png("theirs"))
    }

    @Test func aDrawingRemovedElsewhereGoesAtTheEnd() throws {
        let state = try makeState()
        let (id, old, other) = try noteWithDrawing(in: state)
        let drawing = OpenDrawing(appState: state, noteId: id, opened: old, insertAt: nil)
        var note = try stored(id, in: state)
        note.content = "above\n![o](attachment:\(other.id))"
        try state.saveNote(note)
        try state.removeAttachment(from: id, attachmentId: old.id)

        #expect(try drawing.save(png("mine")) == .separate)

        let mine = try #require(drawing.attachment)
        #expect(try stored(id, in: state).content == "\(note.content)\n\(AttachmentMarkdown.reference(to: mine))")
    }

    enum Meanwhile: CaseIterable { case deleted, locked, archived, purged }

    @Test("a note deleted, locked or archived meanwhile gets the drawing in a new note with its tags",
          arguments: Meanwhile.allCases, [true, false])
    func readOnlyMeanwhile(change: Meanwhile, isNew: Bool) throws {
        let state = try makeState()
        let (id, old, _) = try noteWithDrawing(in: state, tags: ["Work", "b"])
        let drawing = OpenDrawing(appState: state, noteId: id, opened: isNew ? nil : old, insertAt: nil)
        // As a sync does it: in the database, before any list has heard.
        switch change {
        case .deleted: try TestVaults.execute(state, "UPDATE notes SET deleted = 1 WHERE id = ?", [id])
        case .locked: try TestVaults.execute(state, "UPDATE notes SET locked = 1 WHERE id = ?", [id])
        case .archived: try TestVaults.execute(state, "UPDATE notes SET archived = 1 WHERE id = ?", [id])
        case .purged: try TestVaults.execute(state, "DELETE FROM notes WHERE id = ?", [id])
        }
        let before = try state.noteRepo?.getRaw(id: id)?.content
        state.selectedNoteId = nil

        let how = try drawing.save(png("mine"))

        guard case .newNote(let newId) = how else {
            Issue.record("saved as \(how)")
            return
        }
        let ref = try #require(drawing.attachment)
        let made = try stored(newId, in: state)
        #expect(newId != id)
        #expect(made.content == AttachmentMarkdown.reference(to: ref))
        #expect(made.tags == ["Work", "b"])
        #expect(made.attachments == [ref])
        #expect(made.syntaxLanguage == "markdown")
        #expect(try contents(of: ref, in: state) == png("mine"))
        #expect(state.displayedNote(id: newId) != nil)
        #expect(state.selectedNoteId == nil, "it isn't opened over what the user was doing")
        #expect(try state.noteRepo?.getRaw(id: id)?.content == before)

        // The next save goes to that note, not to a third
        #expect(try drawing.save(png("again")) == .same)
        #expect(try stored(newId, in: state).attachments.map(\.id) == [try #require(drawing.attachment).id])
    }

    // MARK: - Failures

    @Test("a blob stored for a save that then fails is removed", arguments: ["insert", "swap", "new note"])
    func failedSaveLeavesNoBlob(way: String) throws {
        let state = try makeState()
        let (id, old, _) = try noteWithDrawing(in: state)
        if way == "new note" { try TestVaults.execute(state, "UPDATE notes SET locked = 1 WHERE id = ?", [id]) }
        let before = try TestVaults.snapshot(state)
        let blobs = try #require(before["attachments"]?.count)
        // Refuses only once the blob is there, so this can't pass by failing early.
        try TestVaults.execute(state, """
            CREATE TRIGGER refuse BEFORE \(way == "new note" ? "INSERT" : "UPDATE") ON notes
            WHEN (SELECT COUNT(*) FROM attachments) > \(blobs)
            BEGIN SELECT RAISE(ABORT, 'refused'); END
        """, [])
        let drawing = OpenDrawing(appState: state, noteId: id, opened: way == "insert" ? nil : old, insertAt: nil)

        #expect(throws: DatabaseError.self) { try drawing.save(png("mine")) }

        #expect(try TestVaults.snapshot(state) == before)
        #expect(drawing.attachment?.id == (way == "insert" ? nil : old.id))

        // Nothing stands in the way of another try
        try TestVaults.execute(state, "DROP TRIGGER refuse", [])
        _ = try drawing.save(png("mine"))
        #expect(try contents(of: #require(drawing.attachment), in: state) == png("mine"))
    }

    @Test("bytes over 2.5 MB or not a PNG are refused")
    func refusedBytes() throws {
        let state = try makeState()
        let (id, old, _) = try noteWithDrawing(in: state)
        let before = try TestVaults.snapshot(state)
        let drawing = OpenDrawing(appState: state, noteId: id, opened: old, insertAt: nil)

        #expect(throws: DrawingFile.Refusal.tooLarge) {
            try drawing.save(png("") + Data(count: DrawingFile.maxBytes))
        }
        for bytes in [Data(), Data("<html>".utf8), Data(count: 100)] {
            #expect(throws: DrawingFile.Refusal.notAPicture) { try drawing.save(bytes) }
        }
        #expect(throws: DrawingFile.Refusal.tooLarge) {
            try DrawingFile.decode(String(repeating: "A", count: 50_000_000))
        }
        #expect(throws: DrawingFile.Refusal.notAPicture) { try DrawingFile.decode("not base64!") }

        #expect(try TestVaults.snapshot(state) == before)
        let largest = png("") + Data(count: DrawingFile.maxBytes - 8)
        #expect(try DrawingFile.decode(largest.base64EncodedString()) == largest)
    }

    @Test func aVaultThatIsBusyOrLockedTakesNoDrawing() throws {
        let state = try makeState()
        let (id, old, _) = try noteWithDrawing(in: state)
        let before = try TestVaults.snapshot(state)
        let drawing = OpenDrawing(appState: state, noteId: id, opened: old, insertAt: nil)

        state.isReKeying = true
        #expect(throws: AppStateError.vaultBusy) { try drawing.save(png("mine")) }
        state.isReKeying = false
        state.lock()
        #expect(throws: AppStateError.notInitialised) { try drawing.save(png("mine")) }

        #expect(try TestVaults.snapshot(state) == before)
    }

    // MARK: - Taking it back

    @Test func aNewDrawingIsTakenOutAgain() throws {
        let state = try makeState()
        let note = try #require(try state.createNote(content: "a b"))
        let drawing = OpenDrawing(appState: state, noteId: note.id, opened: nil, insertAt: 2)
        _ = try drawing.save(png("one"))
        _ = try drawing.save(png("two"))

        try drawing.takeBack(nil)

        let now = try stored(note.id, in: state)
        #expect(now.content == "a b")
        #expect(now.attachments.isEmpty)
        #expect(drawing.attachment == nil)
    }

    @Test func onlyTheDrawingGoesFromATextChangedSince() throws {
        let state = try makeState()
        let note = try #require(try state.createNote(content: "a"))
        let drawing = OpenDrawing(appState: state, noteId: note.id, opened: nil, insertAt: nil)
        _ = try drawing.save(png("one"))
        var changed = try stored(note.id, in: state)
        changed.content += "\nadded since"
        try state.saveNote(changed)

        try drawing.takeBack(nil)

        #expect(try stored(note.id, in: state).content == "a\n\nadded since")
    }

    @Test func anEditedDrawingGoesBackToWhatItWas() throws {
        let state = try makeState()
        let (id, old, other) = try noteWithDrawing(in: state)
        let drawing = OpenDrawing(appState: state, noteId: id, opened: old, insertAt: nil)
        _ = try drawing.save(png("two"))

        try drawing.takeBack(png("one"))

        let now = try #require(drawing.attachment)
        #expect(try contents(of: now, in: state) == png("one"))
        #expect(try stored(id, in: state).attachments.map(\.id) == [now.id, other.id])
    }

    @Test func aNoteMadeForTheDrawingGoesWithIt() throws {
        let state = try makeState()
        let (id, old, _) = try noteWithDrawing(in: state)
        try TestVaults.execute(state, "UPDATE notes SET locked = 1 WHERE id = ?", [id])
        let drawing = OpenDrawing(appState: state, noteId: id, opened: old, insertAt: nil)
        guard case .newNote(let made) = try drawing.save(png("mine")) else {
            Issue.record("not saved in a new note")
            return
        }

        try drawing.takeBack(png("one"))

        #expect(try stored(made, in: state).deleted)
        #expect(state.displayedNote(id: made) == nil)
    }

    @Test func aLockedNoteCannotBePutBack() throws {
        let state = try makeState()
        let (id, old, _) = try noteWithDrawing(in: state)
        let drawing = OpenDrawing(appState: state, noteId: id, opened: old, insertAt: nil)
        _ = try drawing.save(png("two"))
        try TestVaults.execute(state, "UPDATE notes SET locked = 1 WHERE id = ?", [id])

        #expect(throws: NoteRepository.ReplaceAttachmentError.noteLocked) { try drawing.takeBack(png("one")) }
        #expect(try contents(of: #require(drawing.attachment), in: state) == png("two"))
    }
}
