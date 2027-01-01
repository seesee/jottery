import CryptoKit
import Foundation
import GRDB
import Testing

@testable import Jottery

/// Another device deletes a note while someone types in it here. A sync stores the deletion before
/// the list hears of it, and until then the editor goes on. What is typed goes into a new note.
/// These run the real editor on the app's state, and some a whole sync with it.
@MainActor
struct NoteGoneWhileTypingTests {
    private let key = SealedDevice.key

    private func app(joined: Bool, _ text: String = "start") async throws -> (state: AppState, id: String) {
        try await TypingApp.app(joined: joined, text)
    }

    private func app(on device: SealedDevice) async throws -> AppState { try await TypingApp.app(on: device) }

    /// What a sync stores for a deletion, before the list has been told.
    private func isDeletedElsewhere(_ id: String, _ state: AppState) throws {
        try TestVaults.execute(state, """
            UPDATE notes SET deleted = 1, deleted_at = '2026-06-01T12:00:00.000Z', deleted_elsewhere = 1, content_hash = 'gone',
                sync_hash = 'gone', hash_chain = '["gone"]', needs_sync = 0 WHERE id = ?
            """, [id])
    }

    private func stored(_ id: String, _ state: AppState) throws -> DecryptedNote {
        try #require(try state.noteRepo?.get(id: id, key: key))
    }

    private func edit(_ id: String, _ text: String, _ state: AppState) throws -> NoteEditorFields {
        var fields = NoteEditorFields(note: try #require(state.displayedNote(id: id)))
        fields.content = text
        return fields
    }

    /// The new note is on show with what was typed, the old one is as it came, and the user knows.
    private func expectNewNote(
        _ text: String, not id: String, was old: String = "start", in state: AppState,
        at location: SourceLocation = #_sourceLocation
    ) throws {
        #expect(state.notes.map(\.content) == [text] && state.notes.map(\.tags) == [["one"]], sourceLocation: location)
        #expect(state.notes.first.map { $0.id != id } == true, sourceLocation: location)
        #expect(state.userErrorMessage == L.editorDeletedSavedAsNew, sourceLocation: location)
        let gone = try stored(id, state)
        #expect(gone.deleted && gone.content == old, sourceLocation: location)
        #expect(state.pendingEditorNote == nil, sourceLocation: location)
    }

    @Test(arguments: [true, false], [true, false])
    func whatIsTypedGoesIntoANewNote(joined: Bool, reloadsAll: Bool) async throws {
        let (state, id) = try await app(joined: joined)
        state.selectedNoteId = id
        let editor = await openEditor(nil, in: state)
        try isDeletedElsewhere(id, state)
        try await editor.typeText("typed ")
        await state.applySyncChanges(SyncChanges(updatedIds: [id], fullReloadRequired: reloadsAll))

        let text = try #require(state.notes.first?.content)
        #expect(text.contains("typed ") && text.contains("start"))
        try expectNewNote(text, not: id, in: state)
        // The editor goes on in it, also with what is typed before it has heard, and saves nothing twice
        #expect(state.selectedNoteId == state.notes.first?.id)
        try await editor.typeText("more ")
        await waitUntil { state.notes.first?.content.contains("more ") == true }
        #expect(state.notes.count == 1)
        try await editor.typeText("yet ")
        await editor.leave()
        #expect(state.notes.count == 1 && state.notes.first?.content.contains("yet ") == true)
        #expect(try #require(state.noteRepo).listActive(key: key).count == 1)
    }

    /// The editor's own save comes first.
    @Test(arguments: [true, false])
    func aSaveBeforeTheListHasHeardMakesANewNote(joined: Bool) async throws {
        let (state, id) = try await app(joined: joined)
        let typed = try edit(id, "typed", state)
        try isDeletedElsewhere(id, state)
        #expect(state.saveEditorEdit(typed))
        await state.applySyncChanges(SyncChanges(updatedIds: [id]))
        try expectNewNote("typed", not: id, in: state)
    }

    /// Or it comes after, as the editor goes.
    @Test(arguments: [true, false])
    func aSaveAfterTheListHasHeardMakesANewNote(joined: Bool) async throws {
        let (state, id) = try await app(joined: joined)
        let typed = try edit(id, "typed", state)
        try isDeletedElsewhere(id, state)
        await state.applySyncChanges(SyncChanges(updatedIds: [id]))
        #expect(state.notes.isEmpty)
        #expect(state.saveEditorEdit(typed) && state.saveEditorEdit(typed))
        try expectNewNote("typed", not: id, in: state)
    }

    /// The first key is struck when the list has heard, and the editor is about to go.
    @Test(arguments: [true, false])
    func whatIsTypedAsTheEditorGoesMakesANewNote(joined: Bool) async throws {
        let (state, id) = try await app(joined: joined)
        state.selectedNoteId = id
        let editor = await openEditor(nil, in: state)
        try isDeletedElsewhere(id, state)
        await state.applySyncChanges(SyncChanges(updatedIds: [id]))
        #expect(state.notes.isEmpty && state.pendingEditorNote == nil)
        try editor.typeTextInThisTurn("typed ")
        await waitUntil { !state.notes.isEmpty }
        let text = try #require(state.notes.first?.content)
        #expect(text.contains("typed ") && text.contains("start"))
        try expectNewNote(text, not: id, in: state)
        await editor.leave()
        #expect(state.notes.count == 1)
    }

    @Test(arguments: [true, false])
    func aLockBeforeTheListHasHeardMakesANewNote(joined: Bool) async throws {
        let (state, id) = try await app(joined: joined)
        var typed = try #require(state.displayedNote(id: id))
        typed.content = "typed"
        state.pendingEditorNote = typed
        try isDeletedElsewhere(id, state)
        state.lock()
        #expect(state.waitingEdits.isEmpty && state.userErrorMessage == nil)

        state.keyManager.unlockWithKeyData(key.withUnsafeBytes { Data($0) })
        state.isLocked = false
        try await state.loadNotes()
        #expect(state.notes.map(\.content) == ["typed"])
        #expect(try stored(id, state).content == "start")
    }

    @Test func filesComeAlong() async throws {
        let (state, id) = try await app(joined: true)
        await state.addAttachments([IncomingAttachment(filename: "a.txt", mimeType: "text/plain", contents: .data(Data("file".utf8)))], to: id)
        let old = try #require(state.displayedNote(id: id)?.attachments.first)
        let typed = try edit(id, "see [a](attachment:\(old.id))", state)
        try isDeletedElsewhere(id, state)
        #expect(state.saveEditorEdit(typed))
        let new = try #require(state.notes.first { $0.id != id })
        let copy = try #require(new.attachments.first)
        #expect(copy.id != old.id && copy.filename == "a.txt" && new.content == "see [a](attachment:\(copy.id))")
        #expect(try state.attachmentRepo?.hasBlob(id: copy.data) == true)
    }

    /// There's no text to lose then.
    @Test(arguments: ["", " \n"])
    func aBlankTextNeedsNoNote(text: String) async throws {
        let (state, id) = try await app(joined: true)
        var typed = try edit(id, text, state)
        typed.tags = []
        try isDeletedElsewhere(id, state)
        #expect(state.saveEditorEdit(typed))
        await state.applySyncChanges(SyncChanges(updatedIds: [id]))
        #expect(state.notes.isEmpty && state.userErrorMessage == nil)
    }

    /// Someone who deletes the note that they type in wants no other.
    @Test(arguments: [true, false])
    func deletingItHereMakesNoNote(joined: Bool) async throws {
        let (state, id) = try await app(joined: joined)
        state.selectedNoteId = id
        let editor = await openEditor(nil, in: state)
        try await editor.typeText("typed ")
        try state.deleteNote(id: id)
        await waitUntil { editor.presence.didDisappear }
        await editor.leave()
        #expect(state.notes.isEmpty && state.userErrorMessage == nil)
        #expect(try stored(id, state).content.contains("typed ") && #require(state.noteRepo).listActive(key: key).isEmpty)
    }

    /// If it can't be made, the text waits, and the user is told of that instead.
    @Test func aNewNoteThatCannotBeMadeIsTriedAgain() async throws {
        let (state, id) = try await app(joined: true)
        var typed = try #require(state.displayedNote(id: id))
        typed.content = "typed"
        state.pendingEditorNote = typed
        try isDeletedElsewhere(id, state)
        try makesNoNotes(true, state)
        await state.applySyncChanges(SyncChanges(updatedIds: [id]))
        #expect(state.notes.isEmpty && state.userErrorMessage == L.errorCouldntSaveNote)
        #expect(state.pendingEditorNote?.content == "typed")

        try makesNoNotes(false, state)
        #expect(state.flushPendingEditorNote())
        try expectNewNote("typed", not: id, in: state)
    }

    /// Nothing of the edit was staged yet, and no list has the note any more.
    @Test(arguments: [true, false], [true, false])
    func aKeyStruckAsTheEditorGoesIsTriedAgainToo(joined: Bool, isRemoved: Bool) async throws {
        let (state, id) = try await app(joined: joined)
        let typed = try edit(id, "typed", state)
        if isRemoved {
            try TestVaults.execute(state, "DELETE FROM notes", [])
        } else {
            try isDeletedElsewhere(id, state)
        }
        await state.applySyncChanges(isRemoved ? SyncChanges(deletedIds: [id]) : SyncChanges(updatedIds: [id]))
        try makesNoNotes(true, state)
        #expect(!state.saveEditorEdit(typed) && state.userErrorMessage == L.errorCouldntSaveNote)
        try makesNoNotes(false, state)
        #expect(state.flushPendingEditorNote())
        #expect(state.notes.map(\.content) == ["typed"] && state.notes.first?.tags == ["one"])
        #expect(state.notes.first?.id != id && state.userErrorMessage == L.editorDeletedSavedAsNew)
        if !isRemoved { #expect(try stored(id, state).content == "start" && stored(id, state).deleted) }
        try await state.loadNotes()
        #expect(state.notes.count == 1)
    }

    /// The app locks before the new note could be made, so it's made at the unlock. Until then the
    /// edit waits, and it isn't written into the note in the bin.
    @Test(arguments: [true, false], [true, false])
    func aLockThatCannotMakeTheNewNoteMakesItAtTheUnlock(joined: Bool, isTypedInTwoGoes: Bool) async throws {
        let (state, id) = try await app(joined: joined)
        var typed = try #require(state.displayedNote(id: id))
        typed.content = "typed"
        state.pendingEditorNote = typed
        try isDeletedElsewhere(id, state)
        try makesNoNotes(true, state)
        state.lock()
        #expect(state.waitingEdits.count == 1)
        if isTypedInTwoGoes {
            // What the editor hands over as it goes, once it has locked
            typed.content = "typed more"
            #expect(!state.saveEditorEdit(NoteEditorFields(note: typed)))
            #expect(state.waitingEdits.count == 2)
        }
        try makesNoNotes(false, state)

        state.keyManager.unlockWithKeyData(key.withUnsafeBytes { Data($0) })
        state.isLocked = false
        #expect(state.flushPendingEditorNote())
        try await state.loadNotes()
        try expectNewNote(typed.content, not: id, in: state)
        #expect(state.waitingEdits.isEmpty)
    }

    /// As if the disk was full.
    private func makesNoNotes(_ isFull: Bool, _ state: AppState) throws {
        try TestVaults.execute(state, isFull
            ? "CREATE TRIGGER no_notes BEFORE INSERT ON notes BEGIN SELECT RAISE(ABORT, 'disk full'); END"
            : "DROP TRIGGER no_notes", [])
    }

    /// The same if it isn't deleted but changed: what arrived is kept beside what was typed.
    @Test func aSyncThatChangesTheNoteLosesNothing() async throws {
        let device = try SealedDevice()
        let id = try device.note("start")
        try device.write { try $0.execute(sql: "UPDATE notes SET show_preview = 0") }
        try await device.synced()
        let other = try device.another()
        try await other.synced()
        try other.edit(id, "theirs")
        try await other.synced()

        let state = try await app(on: device)
        state.selectedNoteId = id
        let editor = await openEditor(nil, in: state)
        await state.follow(device.service)
        await device.service.setUnsavedTextHandler {
            await state.flushPendingEditorNote()
            guard await state.displayedNote(id: id)?.content == "start" else { return }
            try? await editor.typeText("typed ")
        }
        try await device.synced()
        await editor.leave()
        #expect(state.notes.map(\.content) == ["typed start"] && state.userErrorMessage == nil)
        #expect(try device.text(id) == "typed start" && device.historyTexts(id).contains("theirs"))

        try await device.synced()
        try await other.synced()
        #expect(try other.text(id) == "typed start" && other.conflict(id) == nil && other.historyTexts(id).contains("theirs"))
    }

    /// A sync has stored another text, and the staged edit is saved before the list hears of it.
    @Test(arguments: [true, false], ["content", "tags"])
    func aStagedEditOverWhatHasArrivedLeavesItInHistory(joined: Bool, typedIn: String) async throws {
        let (state, id) = try await app(joined: joined)
        var staged = try #require(state.displayedNote(id: id))
        let base = NoteEditorFields(note: staged)
        if typedIn == "tags" { staged.tags = ["one", "two"] } else { staged.content = "typed" }
        (state.pendingEditorNote, state.pendingEditorBase) = (staged, base)
        try TestVaults.execute(state, """
            UPDATE notes SET content = ?, content_hash = 'theirs', sync_hash = 'theirs', hash_chain = '["theirs"]', needs_sync = 0 WHERE id = ?
            """, [try ChangeVault.sealed("theirs"), id])
        #expect(state.flushPendingEditorNote())
        let note = try stored(id, state)
        #expect(note.tags == staged.tags && !note.deleted)
        let history = try #require(state.versionRepo).getVersions(noteId: id).map { try ChangeVault.opened($0.content) }
        // Joined, only what was changed is written
        #expect(note.content == (joined && typedIn == "tags" ? "theirs" : staged.content))
        #expect(note.content == "theirs" || history.count { $0 == "theirs" } == 1)
    }

    /// Most saves find the note as it was, and then history gets nothing.
    @Test(arguments: [true, false]) func anEditOverNothingNewAddsNoHistory(joined: Bool) async throws {
        let (state, id) = try await app(joined: joined)
        for text in ["a", "ab", "abc"] {
            #expect(state.saveEditorEdit(try edit(id, text, state)))
            var staged = try #require(state.displayedNote(id: id))
            staged.content = text + "."
            state.pendingEditorNote = staged
            #expect(state.flushPendingEditorNote())
            try await state.loadNotes()
        }
        #expect(try #require(state.versionRepo).getVersions(noteId: id).allSatisfy { $0.reason != "pre-overwrite" })
    }

    /// The user is asked about all that a sync removed as soon as that is a lot, and then only about more.
    @Test func removedNotesAreAskedAboutOnce() async throws {
        let device = try SealedDevice()
        let ids = try (0..<230).map { try device.note("\($0)") }
        try await device.synced()
        let other = try device.another()
        try await other.synced()
        // Four at the end of the first page, and the rest after it
        try other.write { db in try db.execute(sql: "UPDATE notes SET pinned = 1 WHERE id = ?", arguments: [ids[0]]) }
        for id in ids[..<96] { try other.edit(id, "changed") }
        try await other.synced()
        for id in ids[100..<220] { try other.notes.permanentlyDelete(id: id, key: key) }
        try await other.synced()

        let state = try await app(on: device)
        await state.follow(device.service)
        var asked: [[String]] = []
        await device.service.setUnsavedTextHandler {
            await MainActor.run {
                // Answered at once
                if !state.notesRemovedByServer.isEmpty { asked.append(state.notesRemovedByServer) }
                state.notesRemovedByServer = []
            }
        }
        try await device.synced()
        if !state.notesRemovedByServer.isEmpty { asked.append(state.notesRemovedByServer) }
        #expect(asked.count > 1 && asked.joined().count == 120 && Set(asked.joined()) == Set(ids[100..<220]))
    }

    // MARK: - A note that can't be read

    enum Save: CaseIterable { case editor, lock, unlock }

    /// The list still shows the note as it was, but what is stored of it doesn't open. No list would
    /// ever show the text again if it went in there, or into the history.
    @Test(arguments: Save.allCases) func aTextOverADamagedNoteGoesIntoANewOne(at save: Save) async throws {
        let (state, id) = try await app(joined: true)
        await state.addAttachments([IncomingAttachment(filename: "a.txt", mimeType: "text/plain", contents: .data(Data("file".utf8)))], to: id)
        let old = try #require(state.displayedNote(id: id)?.attachments.first)
        try TestVaults.execute(state, "UPDATE notes SET needs_sync = 0, sync_hash = content_hash", [])
        try TestVaults.execute(state, "UPDATE notes SET content = ? WHERE id = ?", [try TestCiphertext.foreign(), id])
        let before = try #require(try state.noteRepo?.getRaw(id: id))
        let typed = try edit(id, "typed [a](attachment:\(old.id))", state)
        switch save {
        case .editor:
            state.selectedNoteId = id
            #expect(state.saveEditorEdit(typed))
            #expect(state.userErrorMessage == L.editorCannotChangeSavedAsNew && state.selectedNoteId != id)
            // The rest of what is typed goes to the same place
            var more = typed
            more.content += " more"
            #expect(state.saveEditorEdit(more))
        case .lock, .unlock:
            state.pendingEditorNote = typed.applied(to: try #require(state.displayedNote(id: id)))
            if save == .unlock { try makesNoNotes(true, state) }
            state.lock()
            #expect(state.waitingEdits.isEmpty == (save == .lock))
            if save == .unlock { try makesNoNotes(false, state) }
            state.keyManager.unlockWithKeyData(key.withUnsafeBytes { Data($0) })
            state.isLocked = false
            #expect(state.flushPendingEditorNote())
        }
        try await state.loadNotes()
        let new = try #require(state.notes.first)
        #expect(state.notes.count == 1 && new.id != id && new.tags == ["one"])
        let file = try #require(new.attachments.first)
        #expect(new.content == "typed [a](attachment:\(file.id))" + (save == .editor ? " more" : ""))
        #expect(file.id != old.id && file.filename == "a.txt")
        // The damaged one is as it was: the server may still have a copy that opens
        let after = try #require(try state.noteRepo?.getRaw(id: id))
        #expect(after.content == before.content && after.contentHash == before.contentHash && !after.needsSync)
        #expect(try state.versionRepo?.getVersions(noteId: id).isEmpty == true)
    }

    /// A device that hasn't joined writes what it always has: over the damaged note, or into its history
    /// if the text had to wait.
    @Test(arguments: [Save.editor, .unlock]) func notJoinedADamagedNoteTakesTheTextAsBefore(at save: Save) async throws {
        let (state, id) = try await app(joined: false)
        try TestVaults.execute(state, "UPDATE notes SET content = ? WHERE id = ?", [try TestCiphertext.foreign(), id])
        let typed = try edit(id, "typed", state)
        if save == .editor {
            #expect(state.saveEditorEdit(typed))
        } else {
            state.pendingEditorNote = typed.applied(to: try #require(state.displayedNote(id: id)))
            try TestVaults.execute(state, "CREATE TRIGGER stuck BEFORE UPDATE ON notes BEGIN SELECT RAISE(ABORT, 'disk full'); END", [])
            state.lock()
            #expect(state.waitingEdits.count == 1)
            try TestVaults.execute(state, "DROP TRIGGER stuck", [])
            state.keyManager.unlockWithKeyData(key.withUnsafeBytes { Data($0) })
            state.isLocked = false
            #expect(state.flushPendingEditorNote())
        }
        let texts = try #require(state.versionRepo).getVersions(noteId: id).compactMap { try? ChangeVault.opened($0.content) }
        let note = try #require(try state.noteRepo?.getRaw(id: id))
        #expect(((try? ChangeVault.opened(note.content)) == "typed") == (save == .editor))
        #expect(texts.contains("typed") == (save == .unlock))
        #expect(try await #require(state.db).dbPool.read { try Int.fetchOne($0, sql: "SELECT COUNT(*) FROM notes") } == 1)
    }

    // MARK: - Replaced on this device

    /// A backup of another time has the note in the bin, or locked. No other device had a part in that.
    @Test(arguments: [true, false], [true, false])
    func aRestoreOverTheOpenNoteIsNotBlamedOnAnotherDevice(joined: Bool, isBinned: Bool) async throws {
        let (state, id) = try await app(joined: joined)
        let untouched = try #require(state.noteRepo).create(content: "the same in the backup", key: key).id
        let flags = isBinned ? "deleted = 1, deleted_at = '2030-01-01T00:00:00.000Z'" : "locked = 1, locked_at = '2030-01-01T00:00:00.000Z'"
        try TestVaults.execute(state, "UPDATE notes SET \(flags), modified_at = '2030-01-01T00:00:00.000Z' WHERE id = ?", [id])
        let backup = FileManager.default.temporaryDirectory.appendingPathComponent("jottery-open-note-\(UUID().uuidString)")
        defer { try? FileManager.default.removeItem(at: backup) }
        // Names no key, so the vault's own is used
        let vault = try #require(state.encryptionRepo)
        try vault.store(EncryptionMetadata(salt: "", iterations: 0, createdAt: "2026-01-01T00:00:00.000Z", algorithm: "AES-256-GCM"))
        try BackupService.writeBackup(
            to: backup, noteRepo: #require(state.noteRepo), attachmentRepo: #require(state.attachmentRepo),
            savedSearchRepo: #require(state.savedSearchRepo), encryptionRepo: vault, key: key
        )
        try TestVaults.execute(state, """
            UPDATE notes SET deleted = 0, deleted_at = NULL, locked = 0, locked_at = NULL, modified_at = '2026-01-01T00:00:00.000Z'
            WHERE id = ?
            """, [id])
        try await state.loadNotes()
        let typed = try edit(id, "typed", state)
        #expect(try await state.restoreBackup(from: backup, password: "").notes == 1)

        #expect(state.saveEditorEdit(typed))
        let next = try #require(state.notes.first { $0.content == "typed" }?.id)
        #expect(next != id && state.userErrorMessage == L.editorCannotChangeSavedAsNew)
        // Only of what it did itself
        for other in [next, untouched] {
            state.userErrorMessage = nil
            let more = try edit(other, "typed more", state)
            try isDeletedElsewhere(other, state)
            #expect(state.saveEditorEdit(more) && state.userErrorMessage == L.editorDeletedSavedAsNew)
        }
    }

    /// All of it together: a sync stores the deletion while someone types.
    @Test func aSyncThatDeletesTheNoteLosesNothing() async throws {
        let device = try SealedDevice()
        let id = try device.note("start", tags: ["one"])
        try device.write { try $0.execute(sql: "UPDATE notes SET show_preview = 0") }
        try await device.synced()
        let other = try device.another()
        try await other.synced()
        try other.notes.permanentlyDelete(id: id)
        try await other.synced()

        let state = try await app(on: device)
        state.selectedNoteId = id
        let editor = await openEditor(nil, in: state)
        await state.follow(device.service)
        // Typed once the sync has had the editor save, and before it stores the page
        await device.service.setUnsavedTextHandler {
            await state.flushPendingEditorNote()
            guard await state.pendingEditorNote == nil, await state.notes.first?.id == id else { return }
            try? await editor.typeText("typed ")
        }
        try await device.synced()

        let text = try #require(state.notes.first?.content)
        #expect(text.contains("typed ") && text.contains("start"))
        try expectNewNote(text, not: id, in: state)
        await editor.leave()
        #expect(state.notes.count == 1)
        // And it goes up like any other
        try await device.synced()
        try await other.synced()
        #expect(try other.text(#require(state.notes.first?.id)) == text)
    }
}
