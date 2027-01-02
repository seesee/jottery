import CryptoKit
import Foundation
import GRDB
import Testing

@testable import Jottery

/// The app writes notes that it read a while ago. Once joined, a sync may have stored something
/// newer since, and that would be overwritten on its own chain: no server would see a conflict.
@MainActor
struct JoinedWritesTests {
    private let key = SymmetricKey(data: Data(repeating: 7, count: 32))
    private let syncKey = Data(repeating: 9, count: 32)

    /// An unlocked, joined app with a note on show that is in step with the server.
    private func app(notes: Int = 1, joined: Bool = true) async throws -> (state: AppState, ids: [String]) {
        let state = try TestVaults.makeState()
        state.keyManager.unlockWithKeyData(Data(repeating: 7, count: 32))
        state.isLocked = false
        let sync = SyncRepository(db: try #require(state.db))
        if joined { try sync.join(syncKey: syncKey, generation: 1, keyId: SyncKeys(syncKey: syncKey).keyId, keyUpdatedAt: nil, key: key) }
        let ids = try (0..<notes).map { try #require(try state.createNote(content: "first \($0)")).id }
        try TestVaults.execute(state, "UPDATE notes SET needs_sync = 0, sync_hash = content_hash, version = 1", [])
        try await state.loadNotes()
        return (state, ids)
    }

    /// What a page of a sync does, before the list has been told.
    private func arrives(_ text: String, tags: [String] = ["theirs"], colour: String? = "red", at id: String, _ state: AppState) throws {
        try TestVaults.execute(state, """
            UPDATE notes SET content = ?, tags = ?, color = ?, pinned = 1, content_hash = 'theirs', sync_hash = 'theirs',
                hash_chain = '["theirs"]', needs_sync = 0 WHERE id = ?
            """, [
                try CryptoService.serializeEncryptedJSON(CryptoService.encryptText(text, key: key)),
                try CryptoService.serializeEncryptedJSON(CryptoService.encryptStringArray(tags, key: key)), colour, id,
            ])
    }

    private func note(_ id: String, _ state: AppState) throws -> DecryptedNote {
        try #require(try state.noteRepo?.get(id: id, key: key))
    }

    private func history(_ id: String, _ state: AppState) throws -> [String] {
        try #require(state.versionRepo).getVersions(noteId: id).map {
            try CryptoService.decryptText(CryptoService.parseEncryptedJSON($0.content), key: key)
        }
    }

    // MARK: - The editor

    @Test func anEditOfTheTextKeepsWhatElseHasArrived() async throws {
        let (state, ids) = try await app()
        var fields = NoteEditorFields(note: try #require(state.displayedNote(id: ids[0])))
        fields.content = "typed"
        try arrives("theirs", at: ids[0], state)
        try state.saveEditorFields(fields)

        let stored = try note(ids[0], state)
        #expect(stored.content == "typed" && stored.tags == ["theirs"] && stored.color == "red" && stored.pinned)
        #expect(try history(ids[0], state).contains("theirs"))
        #expect(try state.noteRepo?.getRaw(id: ids[0])?.needsSync == true)
    }

    @Test func aChangeOfTheTypeKeepsTheTextThatHasArrived() async throws {
        let (state, ids) = try await app()
        var fields = NoteEditorFields(note: try #require(state.displayedNote(id: ids[0])))
        fields.syntaxLanguage = "swift"
        try arrives("theirs", at: ids[0], state)
        try state.saveEditorFields(fields)

        let stored = try note(ids[0], state)
        #expect(stored.content == "theirs" && stored.syntaxLanguage == "swift")
        // Nothing of it was replaced
        #expect(try history(ids[0], state).isEmpty)
    }

    /// The same for one that a lock saves.
    @Test func aStagedEditKeepsWhatHasArrived() async throws {
        let (state, ids) = try await app()
        var staged = try #require(state.displayedNote(id: ids[0]))
        staged.content = "typed"
        state.pendingEditorNote = staged
        try arrives("theirs", at: ids[0], state)
        #expect(state.flushPendingEditorNote())
        let stored = try note(ids[0], state)
        #expect(stored.content == "typed" && stored.tags == ["theirs"] && stored.pinned)
        #expect(try history(ids[0], state).contains("theirs"))
    }

    /// The list has it already, but the editor doesn't show it yet, and is made to save.
    @Test(arguments: [true, false])
    func anEditThatIsSavedBeforeTheEditorHasHeardKeepsWhatHasArrived(joined: Bool) async throws {
        let (state, ids) = try await app(joined: joined)
        try TestVaults.execute(state, "UPDATE notes SET show_preview = 0", [])
        try await state.loadNotes()
        let editor = await openEditor(ids[0], in: state)
        try arrives("theirs", at: ids[0], state)
        try await editor.typeText("typed ")
        await state.applySyncChanges(SyncChanges(updatedIds: [ids[0]]))
        #expect(state.displayedNote(id: ids[0])?.content == "theirs")
        #expect(state.saveEditorEdits(toNotes: [ids[0]]))

        #expect(try note(ids[0], state).content == "typed first 0" && history(ids[0], state).contains("theirs"))
        // Joined, only what was changed is written, and the list shows the outcome
        if joined { #expect(try note(ids[0], state).tags == ["theirs"] && note(ids[0], state).color == "red") }
        let shown = try #require(state.displayedNote(id: ids[0]))
        #expect(try NoteEditorFields(note: shown) == NoteEditorFields(note: note(ids[0], state)))
        await editor.leave()
        #expect(try note(ids[0], state).content == "typed first 0")
    }

    /// The same for one that a lock saves.
    @Test func aStagedEditFromBeforeTheListHeardKeepsWhatHasArrived() async throws {
        let (state, ids) = try await app()
        try TestVaults.execute(state, "UPDATE notes SET show_preview = 0", [])
        try await state.loadNotes()
        let editor = await openEditor(ids[0], in: state)
        try arrives("theirs", at: ids[0], state)
        try await editor.typeText("typed ")
        await state.applySyncChanges(SyncChanges(updatedIds: [ids[0]]))
        #expect(state.flushPendingEditorNote())
        let stored = try note(ids[0], state)
        #expect(stored.content == "typed first 0" && stored.tags == ["theirs"] && stored.color == "red")
        #expect(try history(ids[0], state).contains("theirs"))
        await editor.leave()
    }

    /// With nothing in between, an edit leaves nothing in history that wasn't there before.
    @Test func anOrdinaryEditIsAsItWas() async throws {
        let (state, ids) = try await app()
        var fields = NoteEditorFields(note: try #require(state.displayedNote(id: ids[0])))
        (fields.content, fields.tags) = ("typed", ["mine"])
        try state.saveEditorFields(fields)
        #expect(try note(ids[0], state).content == "typed" && note(ids[0], state).tags == ["mine"])
        #expect(try history(ids[0], state).isEmpty)
    }

    // MARK: - Many at once

    @Test func aBulkChangeIsMadeToTheNotesAsTheyAreStored() async throws {
        let (state, ids) = try await app(notes: 2)
        try arrives("theirs", at: ids[0], state)
        let failures = try await state.updateNotes(ids: Set(ids)) { note in
            note.tags = TagList.adding(["bulk"], to: note.tags)
            return true
        }
        #expect(failures == 0)
        let stored = try note(ids[0], state)
        #expect(stored.content == "theirs" && stored.tags == ["theirs", "bulk"] && stored.color == "red" && stored.pinned)
        #expect(try note(ids[1], state).tags == ["bulk"])
    }

    /// Another device has deleted it: it isn't brought back for a tag.
    @Test func aBulkChangeLeavesWhatHasGone() async throws {
        let (state, ids) = try await app(notes: 2)
        try TestVaults.execute(state, "UPDATE notes SET deleted = 1, deleted_elsewhere = 1 WHERE id = ?", [ids[0]])
        #expect(try await state.updateNotes(ids: Set(ids)) { $0.color = "red"; return true } == 1)
        #expect(try state.noteRepo?.getRaw(id: ids[0])?.needsSync == false)
        #expect(try state.noteRepo?.getRaw(id: ids[1])?.needsSync == true)
    }

    @Test func combiningTakesTheTextsAsTheyAreStored() async throws {
        let (state, ids) = try await app(notes: 2)
        try arrives("theirs", at: ids[0], state)
        let combined = try #require(try await state.combineNotes(ids: Set(ids), mergeTags: true))
        let made = try note(combined, state)
        #expect(made.content.contains("theirs") && made.content.contains("first 1") && !made.content.contains("first 0"))
        #expect(made.tags == ["theirs"])
    }

    @Test func combiningTooFewThatAreLeftDoesNothing() async throws {
        let (state, ids) = try await app(notes: 2)
        try TestVaults.execute(state, "UPDATE notes SET deleted = 1, deleted_elsewhere = 1 WHERE id = ?", [ids[0]])
        await #expect(throws: NoteCombining.Failure.tooFewNotes) { try await state.combineNotes(ids: Set(ids), mergeTags: true) }
        #expect(try !note(ids[1], state).deleted)
    }

    // MARK: - Not joined

    /// Whole, as today's sync has it, but what it replaces unseen is in history.
    @Test func aDeviceThatHasNotJoinedWritesTheNoteWhole() async throws {
        let (state, ids) = try await app(joined: false)
        var fields = NoteEditorFields(note: try #require(state.displayedNote(id: ids[0])))
        fields.content = "typed"
        try arrives("theirs", at: ids[0], state)
        try state.saveEditorFields(fields)
        let stored = try note(ids[0], state)
        #expect(stored.content == "typed" && stored.tags.isEmpty && stored.color == nil && !stored.pinned)
        #expect(try history(ids[0], state) == ["theirs"])
    }
}
