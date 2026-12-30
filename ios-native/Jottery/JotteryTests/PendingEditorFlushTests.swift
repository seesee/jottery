import CryptoKit
import Foundation
import Testing

@testable import Jottery

/// Covers the lock/unlock contract for `pendingEditorNote`:
/// - `lock()` flushes the pending editor note while the key is available.
/// - On flush failure the edit is retained (never silently dropped). A lock moves it to
///   `waitingEdits`, with the hash of the note it was made to.
/// - The next successful unlock retries it.
@MainActor
struct PendingEditorFlushTests {

    private let fixedKey = Data(repeating: 7, count: 32)

    private func makeUnlockedState() throws -> AppState {
        let dir = FileManager.default.temporaryDirectory
            .appendingPathComponent("jottery-pending-flush-tests-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        let state = AppState()
        try state.initialise(database: DatabaseManager(path: dir.appendingPathComponent("test.db").path))
        state.keyManager.unlockWithKeyData(fixedKey)
        state.isLocked = false
        return state
    }

    /// Pins existing behaviour: while the key is still available, lock()
    /// flushes the pending editor note to disk and clears it.
    @Test func lockFlushesPendingEditorNoteWhileKeyIsAvailable() throws {
        let state = try makeUnlockedState()
        var note = try #require(try state.createNote(content: "original title"))
        note.content = "edited before lock"
        state.pendingEditorNote = note

        state.lock()

        #expect(state.pendingEditorNote == nil)

        // Re-supply the key (as the next unlock would) and confirm the
        // edit actually reached the database.
        state.keyManager.unlockWithKeyData(fixedKey)
        let stored = try state.noteRepo?.get(id: note.id, key: state.keyManager.masterKey!)
        #expect(stored?.content == "edited before lock")
    }

    /// Regression test: if the flush cannot succeed (e.g. the key has
    /// already been wiped), the pending edit must be retained rather than
    /// silently discarded.
    @Test func flushPendingEditorNoteRetainsNoteWhenKeyUnavailable() throws {
        let state = try makeUnlockedState()
        var note = try #require(try state.createNote(content: "original title"))
        note.content = "edited but key vanished"
        state.pendingEditorNote = note

        // Simulate the key becoming unavailable before the flush runs.
        state.keyManager.masterKey = nil

        let result = state.flushPendingEditorNote()

        #expect(result == false)
        #expect(state.pendingEditorNote?.content == "edited but key vanished")

        // The database must still hold the original, unedited content.
        state.keyManager.unlockWithKeyData(fixedKey)
        let stored = try state.noteRepo?.get(id: note.id, key: state.keyManager.masterKey!)
        #expect(stored?.content == "original title")
    }

    /// End-to-end regression: a lock-time flush failure must not lose the
    /// edit — the next successful password unlock retries it automatically.
    @Test func unlockRetriesPendingEditorFlushAfterLockTimeFailure() async throws {
        let dir = FileManager.default.temporaryDirectory
            .appendingPathComponent("jottery-pending-flush-unlock-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        let state = AppState()
        try state.initialise(database: DatabaseManager(path: dir.appendingPathComponent("test.db").path))

        let password = "correct horse battery staple"
        try await state.createVault(password: password)

        var note = try #require(try state.createNote(content: "original title"))
        note.content = "edited while key vanished"
        state.pendingEditorNote = note

        // Simulate the lock-time write failing (key unavailable) so the
        // pending edit survives lock() unpersisted.
        state.keyManager.masterKey = nil
        state.lock()

        #expect(state.waitingEdits.map(\.note.content) == ["edited while key vanished"])
        #expect(state.pendingEditorNote == nil)

        // A real, successful unlock should retry the flush before loading notes.
        try await state.unlock(password: password)

        #expect(state.pendingEditorNote == nil)
        #expect(state.notes.first(where: { $0.id == note.id })?.content == "edited while key vanished")
    }

    // MARK: - An edit that a lock couldn't save

    private static let password = "correct horse battery staple"

    /// A locked vault whose lock couldn't save "the edit" to a note that says "as saved".
    /// Writing to a note goes on failing until `allowWrites`.
    private func lockedWithAnEdit(
        of made: (AppState) throws -> DecryptedNote? = { try $0.createNote(content: "as saved") }
    ) async throws -> (AppState, noteId: String) {
        let state = try TestVaults.makeState()
        try await state.createVault(password: Self.password)
        var note = try #require(try made(state))
        note.content = "the edit"
        state.pendingEditorNote = note
        try TestVaults.execute(
            state, "CREATE TRIGGER no_writes BEFORE UPDATE ON notes BEGIN SELECT RAISE(ABORT, 'disk full'); END", []
        )
        state.lock()
        return (state, note.id)
    }

    private func allowWrites(in state: AppState) throws {
        try TestVaults.execute(state, "DROP TRIGGER no_writes", [])
    }

    private func text(of noteId: String, in state: AppState) throws -> String? {
        try #require(state.noteRepo).get(id: noteId, key: #require(state.keyManager.masterKey))?.content
    }

    private func history(of noteId: String, in state: AppState) throws -> [String] {
        let key = try #require(state.keyManager.masterKey)
        return try #require(state.versionRepo).getVersions(noteId: noteId).map {
            try CryptoService.decryptText(CryptoService.parseEncryptedJSON($0.content), key: key)
        }
    }

    @Test func whatALateEditReplacesGoesIntoHistory() async throws {
        // Any save keeps the first state of a note
        let (state, noteId) = try await lockedWithAnEdit {
            var note = try #require(try $0.createNote(content: "at first"))
            note.content = "as saved"
            try $0.saveNote(note)
            return note
        }
        try allowWrites(in: state)

        try await state.unlock(password: Self.password)

        #expect(try text(of: noteId, in: state) == "the edit")
        #expect(try history(of: noteId, in: state).sorted() == ["as saved", "at first"])
        #expect(state.waitingEdits.isEmpty)
    }

    /// As a sync that was still storing a page when the app locked would leave it.
    @Test func aLateEditDoesntReplaceTextItWasntMadeTo() async throws {
        let (state, noteId) = try await lockedWithAnEdit()
        try allowWrites(in: state)
        let repo = try #require(state.noteRepo)
        try TestVaults.execute(state, "UPDATE notes SET content_hash = 'another' WHERE id = ?", [noteId])

        try await state.unlock(password: Self.password)

        #expect(try text(of: noteId, in: state) == "as saved")
        #expect(try history(of: noteId, in: state) == ["the edit"])
        #expect(try repo.getRaw(id: noteId)?.contentHash == "another")
    }

    // Whether a note without a hash has changed since the lock, its fields say.

    private func unhashed(_ state: AppState) throws -> DecryptedNote? {
        let note = try #require(try state.createNote(content: "as saved"))
        var stored = try #require(try state.noteRepo?.getRaw(id: note.id))
        stored.contentHash = nil
        try state.noteRepo?.updateRaw(stored)
        return note
    }

    @Test func aLateEditGoesOnANoteWithoutAHashThatIsAsItWas() async throws {
        let (state, noteId) = try await lockedWithAnEdit(of: unhashed)
        var fields = NoteEditorFields(note: try #require(state.waitingEdits.first).note)
        fields.content = "the edit, and more"
        #expect(!state.saveEditorEdit(fields))
        try allowWrites(in: state)

        try await state.unlock(password: Self.password)

        #expect(try text(of: noteId, in: state) == "the edit, and more")
        #expect(try history(of: noteId, in: state).sorted() == ["as saved", "the edit"])
    }

    @Test(arguments: ["content", "color"])
    func aLateEditStaysOffANoteWithoutAHashThatHasChanged(_ field: String) async throws {
        let (state, noteId) = try await lockedWithAnEdit(of: unhashed)
        try allowWrites(in: state)
        let newer = try CryptoService.serializeEncryptedJSON(CryptoService.encryptText(
            "newer", key: #require(try await key(of: state))
        ))
        try TestVaults.execute(
            state, "UPDATE notes SET \(field) = ? WHERE id = ?", [field == "content" ? newer : "red", noteId]
        )

        try await state.unlock(password: Self.password)

        #expect(try text(of: noteId, in: state) == (field == "content" ? "newer" : "as saved"))
        #expect(try history(of: noteId, in: state) == ["the edit"])
    }

    /// Unlocks the vault from another place, as a sync still storing a page would have its key.
    private func key(of locked: AppState) async throws -> SymmetricKey? {
        let other = AppState()
        try other.initialise(database: #require(locked.db))
        try await other.unlock(password: Self.password)
        return other.keyManager.masterKey
    }

    /// Once joined, an edit that alters nothing leaves the note's hash as it was.
    @Test func anOlderEditIsHistoryOnceTheNewestIsSettled() async throws {
        let state = try makeUnlockedState()
        let note = try #require(try state.createNote(content: "as saved"))
        let key = try #require(state.keyManager.masterKey)
        let syncKey = Data(repeating: 3, count: 32)
        try SyncRepository(db: #require(state.db)).join(
            syncKey: syncKey, generation: 1, keyId: SyncKeys(syncKey: syncKey).keyId, key: key
        )
        let base = try #require(try state.noteRepo?.getRaw(id: note.id)?.contentHash)
        var older = note
        older.content = "older"
        state.waitingEdits = [older, note].map { .init(note: $0, baseHash: base, heldAt: "2026-11-05T09:00:00Z") }
        // The older one can't even go into history yet
        try TestVaults.execute(
            state, "CREATE TRIGGER no_history BEFORE INSERT ON note_versions BEGIN SELECT RAISE(ABORT, 'disk full'); END", []
        )
        #expect(!state.flushPendingEditorNote())
        #expect(try text(of: note.id, in: state) == "as saved")
        #expect(state.waitingEdits.map(\.note.content) == ["older"])
        try TestVaults.execute(state, "DROP TRIGGER no_history", [])

        #expect(state.flushPendingEditorNote())

        #expect(try text(of: note.id, in: state) == "as saved")
        #expect(try state.noteRepo?.getRaw(id: note.id)?.contentHash == base)
        #expect(try history(of: note.id, in: state) == ["older"])
    }

    /// The editor has one place for what is typed, and clears it when a note is left as it was.
    @Test func aLateEditOutlastsWhatIsDoneInTheEditor() async throws {
        let (state, noteId) = try await lockedWithAnEdit()
        try await state.unlock(password: Self.password)
        #expect(try text(of: noteId, in: state) == "as saved")
        try allowWrites(in: state)
        var other = try #require(try state.createNote(content: "another"))
        other.content = "typed in another"

        state.pendingEditorNote = other
        state.lock()

        try await state.unlock(password: Self.password)
        #expect(try text(of: noteId, in: state) == "the edit")
        #expect(try text(of: other.id, in: state) == "typed in another")
    }

    /// The editor is taken away after the lock, and hands over its text once more.
    @Test func theSameEditHandedOverAgainIsHeldOnce() async throws {
        let (state, noteId) = try await lockedWithAnEdit()
        var fields = NoteEditorFields(note: try #require(state.waitingEdits.first).note)

        #expect(!state.saveEditorEdit(fields))
        #expect(state.waitingEdits.count == 1)
        fields.content = "the edit, and more"
        #expect(!state.saveEditorEdit(fields))

        try allowWrites(in: state)
        try await state.unlock(password: Self.password)
        #expect(try text(of: noteId, in: state) == "the edit, and more")
        #expect(try history(of: noteId, in: state).sorted() == ["as saved", "the edit"])
    }

    /// A drawing's pages are saved by themselves, so the editor's text can be behind.
    @Test func aLateEditLeavesThePagesOfADrawingAlone() async throws {
        let (state, noteId) = try await lockedWithAnEdit {
            let note = try $0.createNote(content: "the pages", syntaxLanguage: NoteType.drawing)
            return note.map { note in
                var tagged = note
                tagged.tags = ["tagged"]
                return tagged
            }
        }
        try allowWrites(in: state)

        try await state.unlock(password: Self.password)

        let key = try #require(state.keyManager.masterKey)
        let saved = try #require(try state.noteRepo?.get(id: noteId, key: key))
        #expect(saved.content == "the pages")
        #expect(saved.tags == ["tagged"])
    }
}
