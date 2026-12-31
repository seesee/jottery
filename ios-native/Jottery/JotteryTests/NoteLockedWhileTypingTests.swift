import CryptoKit
import Foundation
import GRDB
import Testing

@testable import Jottery

/// Another device locks or archives a note while someone types in it here. It can't be edited any
/// more and stays as it arrived, and what was typed before anybody could see that goes into a new
/// note, whether or not this device has joined a sealed account.
@MainActor
struct NoteLockedWhileTypingTests {
    enum Way: String, CaseIterable { case locked, archived }

    private let key = SealedDevice.key

    /// What a sync stores, before the list has been told.
    private func arrives(_ way: Way, _ id: String, with text: String? = nil, _ state: AppState) throws {
        try TestVaults.execute(state, """
            UPDATE notes SET \(way.rawValue) = 1, \(way.rawValue)_at = '2026-06-01T12:00:00.000Z', content_hash = 'theirs',
                sync_hash = 'theirs', hash_chain = '["theirs"]', needs_sync = 0, content = ifnull(?, content) WHERE id = ?
            """, [try text.map { try ChangeVault.sealed($0) }, id])
    }

    private func stored(_ id: String, _ state: AppState) throws -> DecryptedNote {
        try #require(try state.noteRepo?.get(id: id, key: key))
    }

    private func history(_ id: String, _ state: AppState) throws -> [String] {
        try #require(state.versionRepo).getVersions(noteId: id).map(\.versionKey)
    }

    private func edit(_ id: String, _ text: String, _ state: AppState) throws -> NoteEditorFields {
        var fields = NoteEditorFields(note: try #require(state.displayedNote(id: id)))
        fields.content = text
        return fields
    }

    /// Everything about the note but its words is in this.
    private func row(_ id: String, _ state: AppState) throws -> Row? {
        try #require(state.db).dbPool.read { try Row.fetchOne($0, sql: "SELECT * FROM notes WHERE id = ?", arguments: [id]) }
    }

    /// There's one new note, which can be edited and has what was typed, and the user knows.
    @discardableResult
    private func expectNewNote(
        _ text: String, tags: [String] = ["one"], besides id: String, in state: AppState,
        at location: SourceLocation = #_sourceLocation
    ) throws -> DecryptedNote {
        let others = (state.notes + state.archivedNotes).filter { $0.id != id }
        #expect(others.map(\.content) == [text] && others.map(\.tags) == [tags], sourceLocation: location)
        #expect(state.displayedNote(id: id) != nil && state.pendingEditorNote == nil, sourceLocation: location)
        #expect(state.userErrorMessage == L.editorReadOnlySavedAsNew, sourceLocation: location)
        let made = try stored(#require(others.first, sourceLocation: location).id, state)
        #expect(!made.locked && !made.archived && !made.pinned && !made.deleted, sourceLocation: location)
        #expect(made.content == text && made.tags == tags, sourceLocation: location)
        return made
    }

    // MARK: - In the editor

    @Test(arguments: [true, false], Way.allCases)
    func whatIsTypedGoesIntoANewNote(joined: Bool, way: Way) async throws {
        let (state, id) = try await TypingApp.app(joined: joined)
        try state.togglePin(id: id)
        state.selectedNoteId = id
        let editor = await openEditor(nil, in: state)
        try arrives(way, id, state)
        let (arrived, versions) = (try row(id, state), try history(id, state))
        try await editor.typeText("typed ")
        await state.applySyncChanges(SyncChanges(updatedIds: [id], fullReloadRequired: way == .archived))

        let text = try #require(state.notes.first { $0.id != id }?.content)
        #expect(text.contains("typed ") && text.contains("start"))
        let made = try expectNewNote(text, besides: id, in: state)
        // The editor goes on there, and saves nothing twice
        #expect(state.selectedNoteId == made.id)
        try await editor.typeText("more ")
        await waitUntil { state.displayedNote(id: made.id)?.content.contains("more ") == true }
        await editor.leave()
        #expect(state.notes.count + state.archivedNotes.count == 2)
        #expect(try row(id, state) == arrived && history(id, state) == versions)
    }

    /// The first key is struck once the list has heard, and before the editor shows it.
    @Test(arguments: [true, false], Way.allCases)
    func aKeyStruckAsTheEditorTurnsReadOnlyMakesANewNote(joined: Bool, way: Way) async throws {
        let (state, id) = try await TypingApp.app(joined: joined)
        state.selectedNoteId = id
        let editor = await openEditor(nil, in: state)
        try arrives(way, id, state)
        let arrived = try row(id, state)
        await state.applySyncChanges(SyncChanges(updatedIds: [id]))
        #expect(state.pendingEditorNote == nil)
        try editor.typeTextInThisTurn("typed ")
        await waitUntil { (state.notes + state.archivedNotes).count == 2 }
        let text = try #require(state.notes.first { $0.id != id }?.content)
        #expect(text.contains("typed ") && text.contains("start"))
        try expectNewNote(text, besides: id, in: state)
        await editor.leave()
        #expect(try state.notes.count + state.archivedNotes.count == 2 && row(id, state) == arrived)
    }

    /// If the editor stays with the note, it shows it as it is.
    @Test func anEditorThatStaysShowsTheNoteAsItArrived() async throws {
        let (state, id) = try await TypingApp.app(joined: true)
        let editor = await openEditor(id, in: state)
        try arrives(.locked, id, with: "theirs", state)
        await state.applySyncChanges(SyncChanges(updatedIds: [id]))
        try editor.typeTextInThisTurn("typed ")
        await waitUntil { state.notes.count == 2 }
        await editor.waitToShow("theirs")
        #expect(editor.shownText == "theirs")
        await editor.leave()
        #expect(try state.notes.count == 2 && stored(id, state).content == "theirs")
    }

    // MARK: - However it is saved

    private enum Save: CaseIterable { case byTheEditor, afterTheListHasHeard, asTheAppLocks, beforeAnAction }

    @Test(arguments: [true, false], Save.allCases)
    private func everySaveMakesANewNote(joined: Bool, save: Save) async throws {
        for way in Way.allCases {
            let (state, id) = try await TypingApp.app(joined: joined)
            let (base, typed) = (NoteEditorFields(note: try #require(state.displayedNote(id: id))), try edit(id, "typed", state))
            // Another text came with it, which the new note leaves alone
            try arrives(way, id, with: "theirs", state)
            let (arrived, versions) = (try row(id, state), try history(id, state))
            if save != .byTheEditor {
                state.pendingEditorNote = typed.applied(to: try #require(state.displayedNote(id: id)))
                state.pendingEditorBase = base
            }
            switch save {
            case .byTheEditor:
                #expect(state.saveEditorEdit(typed, loaded: base) && state.saveEditorEdit(typed, loaded: base))
            case .afterTheListHasHeard: break
            case .asTheAppLocks:
                state.lock()
                #expect(state.waitingEdits.isEmpty && state.userErrorMessage == nil)
                state.keyManager.unlockWithKeyData(key.withUnsafeBytes { Data($0) })
                state.isLocked = false
                try await state.loadNotes()
            case .beforeAnAction: #expect(state.saveEditorEdits(toNotes: [id]))
            }
            await state.applySyncChanges(SyncChanges(updatedIds: [id]))
            try expectNewNote("typed", besides: id, in: state)
            #expect(try row(id, state) == arrived && history(id, state) == versions)
        }
    }

    /// The app locks before the new note could be made.
    @Test(arguments: [true, false])
    func anEditThatHadToWaitMakesANewNoteToo(joined: Bool) async throws {
        let (state, id) = try await TypingApp.app(joined: joined)
        state.pendingEditorNote = try edit(id, "typed", state).applied(to: #require(state.displayedNote(id: id)))
        try arrives(.locked, id, state)
        let arrived = try row(id, state)
        try TestVaults.execute(state, "CREATE TRIGGER no_notes BEFORE INSERT ON notes BEGIN SELECT RAISE(ABORT, 'disk full'); END", [])
        state.lock()
        #expect(state.waitingEdits.count == 1)
        try TestVaults.execute(state, "DROP TRIGGER no_notes", [])
        state.keyManager.unlockWithKeyData(key.withUnsafeBytes { Data($0) })
        state.isLocked = false
        #expect(state.flushPendingEditorNote())
        try await state.loadNotes()
        try expectNewNote("typed", besides: id, in: state)
        #expect(try row(id, state) == arrived)
    }

    // MARK: - What counts as typed

    @Test(arguments: [true, false]) func aTagAloneCounts(joined: Bool) async throws {
        let (state, id) = try await TypingApp.app(joined: joined)
        var typed = try edit(id, "start", state)
        typed.tags = ["one", "two"]
        try arrives(.archived, id, state)
        #expect(state.saveEditorEdit(typed))
        await state.applySyncChanges(SyncChanges(updatedIds: [id]))
        try expectNewNote("start", tags: ["one", "two"], besides: id, in: state)
    }

    /// A colour or word wrap isn't text, and is saved in the note as it arrived, with whatever text came with the lock.
    @Test(arguments: [true, false], [nil, "theirs"]) func aSettingAloneIsSavedInTheOldNote(joined: Bool, theirs: String?) async throws {
        let (state, id) = try await TypingApp.app(joined: joined)
        let base = NoteEditorFields(note: try #require(state.displayedNote(id: id)))
        var typed = base
        (typed.color, typed.wordWrap) = ("red", !base.wordWrap)
        try arrives(.locked, id, with: theirs, state)
        // Changed there as well, and not in the editor
        try TestVaults.execute(state, "UPDATE notes SET syntax_language = 'swift' WHERE id = ?", [id])
        let versions = try history(id, state)
        #expect(state.saveEditorEdit(typed, loaded: base))
        // At most the note as it arrived
        for version in try #require(state.versionRepo).getVersions(noteId: id) where !versions.contains(version.versionKey) {
            #expect(try ChangeVault.opened(version.content) == theirs ?? "start")
        }
        await state.applySyncChanges(SyncChanges(updatedIds: [id]))
        #expect(state.notes.map(\.id) == [id] && state.userErrorMessage == nil && state.pendingEditorNote == nil)
        for note in [try stored(id, state), try #require(state.displayedNote(id: id))] {
            #expect(note.content == theirs ?? "start" && note.tags == ["one"] && note.locked && note.syntaxLanguage == "swift")
            #expect(note.color == "red" && note.wordWrap == typed.wordWrap && note.needsSync)
        }
    }

    private enum Waits: CaseIterable { case afterItCame, beforeItCame, unknownBase }

    /// The same if the app locked before it could be saved.
    @Test(arguments: [true, false], Waits.allCases)
    private func aSettingThatHadToWaitIsSavedInTheOldNote(joined: Bool, waits: Waits) async throws {
        for theirs in waits == .unknownBase ? [nil] : [nil, "theirs"] {
            let (state, id) = try await TypingApp.app(joined: joined)
            let base = NoteEditorFields(note: try #require(state.displayedNote(id: id)))
            var typed = base
            (typed.color, typed.wordWrap) = ("red", !base.wordWrap)
            state.pendingEditorNote = typed.applied(to: try #require(state.displayedNote(id: id)))
            if waits != .unknownBase { state.pendingEditorBase = base }
            if waits != .beforeItCame { try arrives(.locked, id, with: theirs, state) }
            try TestVaults.execute(state, "CREATE TRIGGER no_edits BEFORE UPDATE ON notes BEGIN SELECT RAISE(ABORT, 'disk full'); END", [])
            state.lock()
            #expect(state.waitingEdits.count == 1)
            try TestVaults.execute(state, "DROP TRIGGER no_edits", [])
            if waits == .beforeItCame { try arrives(.locked, id, with: theirs, state) }

            state.keyManager.unlockWithKeyData(key.withUnsafeBytes { Data($0) })
            state.isLocked = false
            #expect(state.flushPendingEditorNote() && state.waitingEdits.isEmpty)
            try await state.loadNotes()
            #expect(state.notes.map(\.id) == [id] && state.userErrorMessage == nil)
            let note = try stored(id, state)
            #expect(note.content == theirs ?? "start" && note.tags == ["one"] && note.locked && note.needsSync)
            #expect(note.color == "red" && note.wordWrap == typed.wordWrap)
        }
    }

    @Test func filesComeAlong() async throws {
        let (state, id) = try await TypingApp.app(joined: true)
        _ = await state.addAttachments([IncomingAttachment(filename: "a.txt", mimeType: "text/plain", contents: .data(Data("file".utf8)))], to: id)
        let old = try #require(state.displayedNote(id: id)?.attachments.first)
        let typed = try edit(id, "see [a](attachment:\(old.id))", state)
        try arrives(.locked, id, state)
        #expect(state.saveEditorEdit(typed))
        let made = try #require(state.notes.first { $0.id != id })
        let copy = try #require(made.attachments.first)
        #expect(copy.id != old.id && copy.filename == "a.txt" && made.content == "see [a](attachment:\(copy.id))")
        #expect(try state.attachmentRepo?.hasBlob(id: copy.data) == true && stored(id, state).attachments.map(\.id) == [old.id])
    }

    /// Every attempt copies the note's files again.
    @Test func aNewNoteThatCannotBeMadeLeavesNoFiles() async throws {
        let (state, id) = try await TypingApp.app(joined: true)
        for name in ["a.txt", "b.txt"] {
            _ = await state.addAttachments([IncomingAttachment(filename: name, mimeType: "text/plain", contents: .data(Data(name.utf8)))], to: id)
        }
        func blobs() throws -> [String] { try #require(state.attachmentRepo).listBlobIds().sorted() }
        let before = try blobs()
        let typed = try edit(id, "typed", state)
        try TestVaults.execute(state, "CREATE TRIGGER no_notes BEFORE INSERT ON notes BEGIN SELECT RAISE(ABORT, 'disk full'); END", [])
        #expect(throws: (any Error).self) { try state.duplicateNote(id: id) }
        #expect(try blobs() == before)
        try arrives(.locked, id, state)
        #expect(!state.saveEditorEdit(typed) && !state.saveEditorEdit(typed))
        #expect(try blobs() == before)
        // Nor if one of them can't be copied
        try TestVaults.execute(state, "DROP TRIGGER no_notes", [])
        try TestVaults.execute(state, """
            CREATE TRIGGER one_file BEFORE INSERT ON attachments WHEN (SELECT count(*) FROM attachments) > 2
            BEGIN SELECT RAISE(ABORT, 'disk full'); END
            """, [])
        #expect(!state.saveEditorEdit(typed))
        #expect(try blobs() == before)
        try TestVaults.execute(state, "DROP TRIGGER one_file", [])
        #expect(state.saveEditorEdit(typed))
        #expect(try blobs().count == 4 && state.notes.first { $0.id != id }?.attachments.map(\.filename) == ["a.txt", "b.txt"])
    }

    // MARK: - This device's own lock

    /// Someone who locks the note that they type in has locked what they typed.
    @Test(arguments: [true, false]) func lockingItHereSavesWhatIsTyped(joined: Bool) async throws {
        let (state, id) = try await TypingApp.app(joined: joined)
        state.selectedNoteId = id
        let editor = await openEditor(nil, in: state)
        try await editor.typeText("typed ")
        try state.toggleLock(id: id)
        await editor.leave()
        let note = try stored(id, state)
        #expect(note.locked && note.content == "typed start" && state.notes.count == 1 && state.userErrorMessage == nil)
    }

    enum OwnAct: CaseIterable, Sendable { case archivesIt, deletesIt, archivesMany, deletesMany, binsArchived }

    /// So has someone who archives or deletes it, in the list beside the editor.
    @Test(arguments: [true, false], OwnAct.allCases)
    func whatIsTypedIsSavedBeforeTheNoteGoes(joined: Bool, act: OwnAct) async throws {
        let (state, id) = try await TypingApp.app(joined: joined)
        let other = try #require(try state.createNote(content: "other"))
        state.selectedNoteId = id
        let editor = await openEditor(nil, in: state)
        try await editor.typeText("typed ")
        switch act {
        case .archivesIt: try state.archiveNote(id: id)
        case .deletesIt: try state.deleteNote(id: id)
        case .archivesMany: try await state.archiveNotes(ids: [id, other.id])
        case .deletesMany: try await state.deleteNotes(ids: [id, other.id])
        case .binsArchived:
            try state.archiveNote(id: id)
            await NoteActions(appState: state).moveToBin(try #require(state.displayedNote(id: id)))
        }
        await editor.leave()
        let note = try stored(id, state)
        #expect(note.content == "typed start")
        #expect(act == .deletesIt || act == .deletesMany || act == .binsArchived ? note.deleted : note.archived)
        #expect(state.pendingEditorNote == nil && state.selectedNoteId == nil && state.userErrorMessage == nil)
        let all = try await #require(state.db).dbPool.read { try Int.fetchOne($0, sql: "SELECT count(*) FROM notes") }
        #expect(all == 2)
    }

    /// One that can't be saved keeps the notes from going.
    @Test(arguments: [true, false]) func notesStayIfWhatIsTypedCannotBeSaved(deletes: Bool) async throws {
        let (state, id) = try await TypingApp.app(joined: false)
        state.selectedNoteId = id
        state.pendingEditorNote = try edit(id, "typed", state).applied(to: #require(state.displayedNote(id: id)))
        try TestVaults.execute(state, "CREATE TRIGGER full BEFORE UPDATE OF content ON notes BEGIN SELECT RAISE(ABORT, 'disk full'); END", [])
        if deletes { try await state.deleteNotes(ids: [id]) } else { try await state.archiveNotes(ids: [id]) }
        let note = try stored(id, state)
        #expect(!note.deleted && !note.archived && state.selectedNoteId == id)
        #expect(state.pendingEditorNote?.content == "typed" && state.userErrorMessage == L.errorCouldntSaveNote)
    }

    // MARK: - A whole sync

    @Test(arguments: Way.allCases) func aSyncLosesNothing(way: Way) async throws {
        let device = try SealedDevice()
        let id = try device.note("start", tags: ["one"])
        try device.write { try $0.execute(sql: "UPDATE notes SET show_preview = 0") }
        try await device.synced()
        let other = try device.another()
        try await other.synced()
        switch way {
        case .locked: try other.notes.toggleLock(id: id, key: key)
        case .archived: _ = try other.notes.archive(id: id, key: key)
        }
        try await other.synced()

        let state = try await TypingApp.app(on: device)
        state.selectedNoteId = id
        let editor = await openEditor(nil, in: state)
        await state.follow(device.service)
        // Typed once the sync has had the editor save, and before it stores the page
        await device.service.setUnsavedTextHandler {
            await state.flushPendingEditorNote()
            guard await state.pendingEditorNote == nil, await state.notes.first?.id == id,
                  await state.notes.count == 1, await state.displayedNote(id: id)?.locked == false else { return }
            try? await editor.typeText("typed ")
        }
        try await device.synced()
        let text = try #require(state.notes.first { $0.id != id }?.content)
        #expect(text.contains("typed ") && text.contains("start"))
        let made = try expectNewNote(text, besides: id, in: state)
        await editor.leave()

        // The note is as the other device has it, and the new one goes up like any other
        try await device.synced()
        try await other.synced()
        #expect(try device.stored(id)?.contentHash == other.stored(id)?.contentHash && device.conflict(id) == nil)
        #expect(try other.text(made.id) == text && other.text(id) == "start")
        let requests = device.server.requests.count
        try await device.synced()
        #expect(device.server.requests.dropFirst(requests).flatMap(\.pushed) == [])
    }
}
