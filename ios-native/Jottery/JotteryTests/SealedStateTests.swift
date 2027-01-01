import CryptoKit
import Foundation
import GRDB
import Testing

@testable import Jottery

/// What a device keeps for sealed sync: the key and its generation, what a server
/// holds, and what it couldn't make sense of. Nothing uses it yet.
@MainActor
struct SealedStateTests {

    private let password = MadeUp.password
    private let syncKey = Data((0..<32).map { UInt8($0 ^ 0xA5) })
    private var keyId: String { get throws { try SyncKeys(syncKey: syncKey).keyId } }

    private func makeVault() async throws -> AppState {
        let state = try TestVaults.makeState()
        try await state.createVault(password: password)
        return state
    }

    private func key(_ state: AppState) throws -> SymmetricKey { try #require(state.keyManager.masterKey) }

    private func join(_ state: AppState, generation: Int = 3) throws {
        if try state.syncRepo?.getMetadata()?.userId == nil { try state.syncRepo?.beginAccount(userId: MadeUp.userId) }
        try #require(state.syncRepo).join(
            syncKey: syncKey, generation: generation, keyId: keyId, keyUpdatedAt: nil, key: key(state)
        )
    }

    /// Synchronous, so GRDB's blocking `write` is used rather than its async overload.
    private func write(_ state: AppState, _ change: (Database) throws -> Void) throws {
        try #require(state.db).dbPool.write(change)
    }

    /// One of everything that goes when a device leaves.
    private func fillSealedState(_ state: AppState, noteId: String) throws {
        try write(state) { db in
            try SyncRepository.setSealedCursor("cursor-2", in: db)
            try SyncRepository.setLastFullPull("2026-12-01T10:00:00Z", in: db)
            try SyncRepository.recordUnverified(kind: "note", id: "n", rev: "rev", reason: "unreadable", in: db)
            try SyncRepository.recordHeldBack(
                kind: "file", id: "f", token: "f", reason: "too large", heldAt: "2026-12-01T10:00:00Z", in: db
            )
            try DeletionRecord(
                kind: "note", id: "gone", deletedAt: "2026-12-01T10:00:00Z", token: "t", chain: #"["t"]"#, sent: true
            ).insert(db)
            try db.execute(sql: "UPDATE note_versions SET sent = 1")
            try db.execute(sql: "UPDATE notes SET hash_chain = '[\"a\"]', sync_hash = 'a' WHERE id = ?", arguments: [noteId])
        }
    }

    // MARK: - What can't be verified

    /// A server can make up as much of it as it likes.
    @Test func onlySoManyRecordsAreKeptAndTheRestIsCounted() async throws {
        let state = try await makeVault()
        let repo = try #require(state.syncRepo)
        try join(state)
        func record(_ id: Int, rev: String = "rev") throws -> Bool {
            var isKept = false
            try write(state) {
                isKept = try SyncRepository.recordUnverified(kind: "note", id: "\(id)", rev: rev, reason: "sealed", in: $0)
            }
            return isKept
        }
        for id in 1...1_000 { #expect(try record(id)) }
        for id in 1_001...1_005 { #expect(try !record(id)) }
        // One that is there already is brought up to date
        #expect(try record(7, rev: "later"))
        #expect(try repo.unverifiedItems().count == 1_000)
        #expect(try repo.unverifiedItems().first { $0.id == "7" }?.rev == "later")
        try write(state) { try SyncRepository.countUnrecorded(5, in: $0) }
        #expect(try repo.sealedState()?.unrecorded == 5)

        // Everything comes again
        try write(state) { try SyncRepository.beginFullPull(in: $0) }
        #expect(try repo.unverifiedItems().isEmpty && repo.sealedState()?.unrecorded == 0)
        #expect(try record(1_001))
    }

    // MARK: - Joining and leaving

    @Test func joiningStoresTheKeyAndLeavingRemovesIt() async throws {
        let state = try await makeVault()
        let repo = try #require(state.syncRepo)
        #expect(try !repo.isJoined())
        #expect(try repo.sealedState() == nil)
        #expect(try repo.syncKey(key: key(state)) == nil)

        try join(state)

        #expect(try repo.isJoined())
        #expect(try repo.sealedState() == SealedSyncState(generation: 3, keyId: keyId, cursor: nil, lastFullPull: nil))
        #expect(try repo.syncKey(key: key(state)) == syncKey)

        try repo.leave()

        #expect(try !repo.isJoined())
        #expect(try repo.syncKey(key: key(state)) == nil)
    }

    @Test func aKeyThatIsNotTheOneNamedIsRefused() async throws {
        let state = try await makeVault()
        let repo = try #require(state.syncRepo)

        #expect(throws: SealedDataError.unsupportedKey) {
            try repo.join(syncKey: Data(repeating: 1, count: 16), generation: 1, keyId: "x", keyUpdatedAt: nil, key: key(state))
        }
        #expect(throws: SealedDataError.unsupportedKey) {
            try repo.join(syncKey: syncKey, generation: 1, keyId: "another", keyUpdatedAt: nil, key: key(state))
        }
        #expect(try !repo.isJoined())
    }

    /// A key for a new generation starts over: the cursor was the old one's.
    @Test func joiningAgainStartsAfresh() async throws {
        let state = try await makeVault()
        let note = try #require(try state.createNote(content: "kept"))
        try join(state)
        try fillSealedState(state, noteId: note.id)

        try join(state, generation: 4)

        let repo = try #require(state.syncRepo)
        #expect(try repo.sealedState() == SealedSyncState(generation: 4, keyId: keyId, cursor: nil, lastFullPull: nil))
        #expect(try repo.unverifiedItems().isEmpty)
        #expect(try repo.heldBackItems().isEmpty)
    }

    /// A file wrongly thought to be there would be missing on every other device.
    @Test func filesCountAsUnsentToEachNewAccount() async throws {
        let state = try await makeVault()
        let repo = try #require(state.syncRepo)
        let files = try #require(state.attachmentRepo)
        for id in ["there", "owed", "unknown"] {
            try files.storeBlob(id: id, mimeType: "text/plain", size: 1, data: Data("x".utf8))
        }
        func mark() throws {
            try files.markUploaded(ids: ["there"])
            try files.markOwed(ids: ["owed"])
        }
        func uploaded() throws -> [Int] {
            try #require(state.db).dbPool.read { try Int.fetchAll($0, sql: "SELECT uploaded FROM attachments ORDER BY rowid") }
        }

        // An account that hasn't joined goes on as it did
        try mark()
        try repo.beginAccount(userId: "someone")
        try repo.clearAccount()
        try repo.leave()
        #expect(try uploaded() == [1, 2, 0])

        try join(state)
        #expect(try uploaded() == [0, 0, 0])

        try mark()
        try join(state)
        #expect(try uploaded() == [1, 2, 0], "joined already")
        try join(state, generation: 4)
        #expect(try uploaded() == [0, 0, 0], "joining again")

        try mark()
        try repo.leave()
        #expect(try uploaded() == [0, 0, 0])
    }

    enum Ending: CaseIterable { case leaving, anotherAccount, disconnecting }

    /// `beginAccount` is what registering calls, with another server or another account.
    @Test(arguments: Ending.allCases)
    func leavingClearsTheAccountsStateAndKeepsTheNotes(how: Ending) async throws {
        let state = try await makeVault()
        let repo = try #require(state.syncRepo)
        let note = try #require(try state.createNote(content: "kept", tags: ["mine"]))
        try state.saveSearch(name: "kept too", query: "#mine")
        var raw = try #require(try state.noteRepo?.getRaw(id: note.id))
        raw.needsSync = false
        try state.versionRepo?.createVersion(from: raw, reason: "sync")
        try join(state)
        try fillSealedState(state, noteId: note.id)
        #expect(try repo.sealedState()?.cursor == "cursor-2")
        #expect(try repo.sealedState()?.lastFullPull == "2026-12-01T10:00:00Z")
        #expect(try repo.unverifiedItems() == [UnverifiedItem(kind: "note", id: "n", rev: "rev", reason: "unreadable")])
        #expect(try repo.heldBackItems().map(\.id) == ["f"])
        let before = try #require(try state.noteRepo?.getRaw(id: note.id))

        switch how {
        case .leaving: try repo.leave()
        case .anotherAccount: try repo.beginAccount(userId: "someone-else")
        case .disconnecting: try repo.clearAccount()
        }

        #expect(try !repo.isJoined())
        #expect(try repo.sealedState() == nil)
        #expect(try repo.unverifiedItems().isEmpty)
        #expect(try repo.heldBackItems().isEmpty)
        #expect(try repo.deletions().map(\.sent) == (how == .disconnecting ? [] : [false]))
        let after = try #require(try state.noteRepo?.getRaw(id: note.id))
        #expect(after.content == before.content)
        #expect(after.hashChain == #"["a"]"#)
        #expect(after.syncHash == "a")
        #expect(after.needsSync == before.needsSync)
        #expect(try state.versionRepo?.getVersions(noteId: note.id).map(\.sent) == [false])
        #expect(try state.savedSearchRepo?.listAll(key: key(state)).map(\.name) == ["kept too"])
    }

    /// The account's state and the sealed state go together or not at all.
    @Test(arguments: [Ending.anotherAccount, .disconnecting], ["UPDATE OF user_id ON sync_metadata", "DELETE ON sealed_sync"])
    func leavingIsOneTransaction(how: Ending, failingAt step: String) async throws {
        let state = try await makeVault()
        let repo = try #require(state.syncRepo)
        try repo.beginAccount(userId: "me")
        try repo.updatePullCursor("cursor-1")
        try join(state)
        try TestVaults.execute(state, """
            CREATE TRIGGER stop BEFORE \(step) BEGIN SELECT RAISE(ABORT, 'disk full'); END
            """, [])

        #expect(throws: (any Error).self) {
            if how == .disconnecting { try repo.clearAccount() } else { try repo.beginAccount(userId: "someone-else") }
        }

        #expect(try repo.isJoined())
        #expect(try repo.getMetadata()?.pullCursor == "cursor-1")
        #expect(try repo.getMetadata()?.userId == "me")
    }

    /// Today's sync sends deletions of notes that no server has yet, and no others.
    @Test func onlyUnsentDeletionsOfNotesAreSentToday() async throws {
        let state = try await makeVault()
        let repo = try #require(state.syncRepo)
        let time = "2026-12-01T10:00:00Z"
        try write(state) { db in
            try DeletionRecord(kind: "note", id: "sent", deletedAt: time, token: "t", chain: nil, sent: true).insert(db)
            try DeletionRecord(kind: "search", id: "both", deletedAt: time).insert(db)
            try SyncRepository.recordDeletion(id: "both", deletedAt: time, in: db)
        }

        #expect(try repo.getPendingDeletions().map(\.id) == ["both"])

        try repo.clearDeletions(ids: ["both"])
        #expect(try repo.deletions().map { "\($0.kind) \($0.id)" } == ["note sent", "search both"])
        try write(state) { try SyncRepository.cancelDeletion(id: "both", in: $0) }
        #expect(try repo.deletions().count == 2)
    }

    @Test func anItemSetAsideIsReplacedAndCleared() async throws {
        let state = try await makeVault()
        let repo = try #require(state.syncRepo)
        try write(state) { db in
            for reason in ["unreadable", "field"] {
                try SyncRepository.recordUnverified(kind: "note", id: "a", rev: "r", reason: reason, in: db)
                try SyncRepository.recordHeldBack(kind: "note", id: "a", token: "t", reason: reason, heldAt: "then", in: db)
            }
            try SyncRepository.recordUnverified(kind: "search", id: "a", rev: "r", reason: "field", in: db)
        }
        #expect(try repo.unverifiedItems().map(\.reason) == ["field", "field"])
        #expect(try repo.heldBackItems() == [HeldBackItem(kind: "note", id: "a", token: "t", reason: "field", heldAt: "then")])

        try write(state) { db in
            try SyncRepository.clearUnverified(kind: "note", id: "a", in: db)
            try SyncRepository.clearHeldBack(kind: "note", id: "a", in: db)
        }

        #expect(try repo.unverifiedItems().map(\.kind) == ["search"])
        #expect(try repo.heldBackItems().isEmpty)
    }

    /// The database can refuse just then, and what's left would include the sync key.
    @Test func whatDisconnectingCouldNotClearGoesAtTheNextUnlock() async throws {
        let state = try await makeVault()
        state.defaults = try #require(UserDefaults(suiteName: "sealed-state-tests-\(UUID().uuidString)"))
        let repo = try #require(state.syncRepo)
        try repo.beginAccount(userId: "me")
        try join(state)
        try TestVaults.execute(state, "CREATE TRIGGER stop BEFORE DELETE ON sealed_sync BEGIN SELECT RAISE(ABORT, 'disk full'); END", [])

        state.disconnectSyncLocally()
        #expect(try repo.isJoined())
        #expect(!state.settings.syncEnabled)

        state.lock()
        try await state.unlock(password: password)
        #expect(try repo.isJoined(), "still refused, and still to be done")

        try TestVaults.execute(state, "DROP TRIGGER stop", [])
        state.lock()
        try await state.unlock(password: password)
        #expect(try !repo.isJoined())
        #expect(try repo.getMetadata()?.userId == nil)

        // Done with, so it doesn't end the next account
        try repo.beginAccount(userId: "me again")
        state.lock()
        try await state.unlock(password: password)
        #expect(try repo.getMetadata()?.userId == "me again")
    }

    @Test func anAccountBegunAfterAFailedDisconnectionStays() async throws {
        let state = try await makeVault()
        state.defaults = try #require(UserDefaults(suiteName: "sealed-state-tests-\(UUID().uuidString)"))
        let repo = try #require(state.syncRepo)
        try repo.beginAccount(userId: "me")
        try join(state)
        try TestVaults.execute(state, "CREATE TRIGGER stop BEFORE DELETE ON sealed_sync BEGIN SELECT RAISE(ABORT, 'disk full'); END", [])
        state.disconnectSyncLocally()
        #expect(throws: (any Error).self) { try state.beginSyncAccount(userId: "someone-else") }
        try TestVaults.execute(state, "DROP TRIGGER stop", [])

        try state.beginSyncAccount(userId: "someone-else")
        state.lock()
        try await state.unlock(password: password)

        #expect(try !repo.isJoined())
        #expect(try repo.getMetadata()?.userId == "someone-else")
    }

    // MARK: - The key at rest

    @Test func whetherItJoinedIsKnownWhileLockedAndTheKeyIsNot() async throws {
        let state = try await makeVault()
        try join(state)
        let repo = try #require(state.syncRepo)

        state.lock()

        #expect(state.keyManager.masterKey == nil)
        #expect(try repo.isJoined())
        #expect(try repo.sealedState()?.generation == 3)
        #expect(throws: (any Error).self) { try repo.syncKey(key: SymmetricKey(size: .bits256)) }

        try await state.unlock(password: password)
        #expect(try repo.syncKey(key: key(state)) == syncKey)
    }

    /// The forms a leak could take in a file or a log.
    private func forms(of secret: Data) -> [Data] {
        let hex = secret.map { String(format: "%02x", $0) }.joined()
        return [
            secret, Data(secret.base64EncodedString().utf8), Data(hex.utf8), Data(hex.uppercased().utf8),
            Data(secret.map { String($0) }.joined(separator: ",").utf8),
        ]
    }

    @Test func theDatabaseFilesHoldOnlyTheEncryptedKey() async throws {
        let state = try await makeVault()
        try join(state)
        let path = try #require(state.db).dbPool.path

        for file in [path, path + "-wal"] where FileManager.default.fileExists(atPath: file) {
            let bytes = try Data(contentsOf: URL(fileURLWithPath: file))
            for form in forms(of: syncKey) { #expect(bytes.range(of: form) == nil) }
        }
    }

    @Test func theKeySurvivesAChangeOfPassword() async throws {
        let state = try await makeVault()
        try join(state)

        try await state.changePassword(currentPassword: password, newPassword: MadeUp.nextPassword)
        state.lock()
        try await state.unlock(password: MadeUp.nextPassword)

        #expect(try state.syncRepo?.syncKey(key: key(state)) == syncKey)
    }

    // MARK: - A new master key

    private let unknown: BodyExtra = ["reminder": .string("tomorrow"), "count": .integer(3), "none": .null]

    private func addExtras(_ state: AppState, noteId: String) throws {
        let sealed = try #require(try ExtraFields.seal(unknown, key: key(state)))
        #expect(!sealed.contains("tomorrow"))
        try TestVaults.execute(state, "UPDATE notes SET extra = ?, only_binned = 1, deleted_elsewhere = 1 WHERE id = ?", [sealed, noteId])
        try TestVaults.execute(state, "UPDATE note_versions SET extra = ?", [sealed])
        try TestVaults.execute(state, "UPDATE saved_searches SET extra = ?", [sealed])
    }

    /// A note, a version of it under a server's number and a saved search, each
    /// with fields this client doesn't know.
    private func populate(_ state: AppState) throws -> String {
        let note = try #require(try state.createNote(content: "secret", tags: ["alpha"]))
        var raw = try #require(try state.noteRepo?.getRaw(id: note.id))
        raw.needsSync = false
        try state.versionRepo?.createVersion(from: raw, reason: "sync")
        try state.saveSearch(name: "Work", query: "#work")
        try addExtras(state, noteId: note.id)
        return note.id
    }

    private func extras(_ state: AppState) throws -> [BodyExtra] {
        let stored = try #require(state.db).dbPool.read { db in
            try String?.fetchAll(db, sql: """
                SELECT extra FROM notes UNION ALL SELECT extra FROM note_versions UNION ALL SELECT extra FROM saved_searches
                """)
        }
        return try stored.map { try ExtraFields.open($0, key: key(state)) }
    }

    @Test func aNewMasterKeyTakesTheSealedStateWithIt() async throws {
        let state = try await makeVault()
        _ = try populate(state)
        try join(state)
        let oldKey = try key(state)

        try await state.switchVaultToMasterKey(CryptoService.generateMasterKey(), notesPassword: password)

        #expect(try key(state) != oldKey)
        #expect(try state.syncRepo?.syncKey(key: key(state)) == syncKey)
        #expect(try state.syncRepo?.sealedState()?.generation == 3)
        #expect(try extras(state) == [unknown, unknown, unknown])
    }

    // MARK: - The unknown fields of an attachment

    /// A note with a file that has fields this client doesn't know, and a version that
    /// lists it.
    private func populateWithFile(_ state: AppState, content: String = "with a file") throws -> (id: String, ref: AttachmentRef) {
        let note = try #require(try state.createNote(content: content))
        try state.addAttachment(to: note.id, data: Data("x".utf8), filename: "file.txt", mimeType: "text/plain")
        let sealed = try #require(try ExtraFields.seal(unknown, key: key(state)))
        let raw = try #require(try state.noteRepo?.getRaw(id: note.id))
        var ref = try #require(try refs(raw.attachments).first)
        ref.extra = sealed
        try TestVaults.execute(
            state, "UPDATE notes SET attachments = ? WHERE id = ?",
            [String(decoding: try JSONEncoder().encode([ref]), as: UTF8.self), note.id]
        )
        var stored = try #require(try state.noteRepo?.getRaw(id: note.id))
        stored.needsSync = false
        try state.versionRepo?.createVersion(from: stored, reason: "sync")
        state.notes = try #require(state.noteRepo).listActive(key: key(state))
        return (note.id, ref)
    }

    private func refs(_ json: String) throws -> [AttachmentRef] {
        try JSONDecoder().decode([AttachmentRef].self, from: Data(json.utf8))
    }

    /// Those of every file listed in `table`, opened with the vault's key.
    private func fileExtras(_ state: AppState, in table: String) throws -> [BodyExtra] {
        let lists = try #require(state.db).dbPool.read { try String.fetchAll($0, sql: "SELECT attachments FROM \(table) ORDER BY rowid") }
        return try lists.flatMap { try refs($0) }.map { try ExtraFields.open($0.extra, key: key(state)) }
    }

    @Test func anEditKeepsAnAttachmentsUnknownFields() async throws {
        let state = try await makeVault()
        let (id, _) = try populateWithFile(state)

        var note = try #require(try state.noteRepo?.get(id: id, key: key(state)))
        note.content = "edited"
        try state.noteRepo?.update(note, key: key(state))
        try state.addAttachment(to: id, data: Data("y".utf8), filename: "another.txt", mimeType: "text/plain")

        #expect(try fileExtras(state, in: "notes") == [unknown, [:]])
    }

    @Test func aNewMasterKeyTakesAnAttachmentsUnknownFieldsWithIt() async throws {
        let state = try await makeVault()
        let (_, ref) = try populateWithFile(state)
        // A name in plaintext, from an old build, is no reason to leave them behind
        var plain = ref
        plain.filename = "plain.txt"
        let other = try #require(try state.createNote(content: "another"))
        try TestVaults.execute(
            state, "UPDATE notes SET attachments = ? WHERE id = ?",
            [String(decoding: try JSONEncoder().encode([plain]), as: UTF8.self), other.id]
        )

        try await state.switchVaultToMasterKey(CryptoService.generateMasterKey(), notesPassword: password)

        #expect(try fileExtras(state, in: "notes") == [unknown, unknown])
        #expect(try fileExtras(state, in: "note_versions") == [unknown])
    }

    @Test func aNewMasterKeyIsRefusedIfAnAttachmentsUnknownFieldsCantFollow() async throws {
        let state = try await makeVault()
        var (id, ref) = try populateWithFile(state)
        ref.extra = try TestVaults.foreignCiphertext()
        try TestVaults.execute(
            state, "UPDATE notes SET attachments = ? WHERE id = ?",
            [String(decoding: try JSONEncoder().encode([ref]), as: UTF8.self), id]
        )
        let before = try TestVaults.snapshot(state)

        await #expect(throws: VaultReKeyService.ReKeyError.self) {
            try await state.switchVaultToMasterKey(CryptoService.generateMasterKey(), notesPassword: password)
        }

        #expect(try TestVaults.snapshot(state) == before)
    }

    @Test func aBackupCarriesAnAttachmentsUnknownFields() async throws {
        let source = try await makeVault()
        _ = try populateWithFile(source)

        let other = try await makeVault()
        #expect(try restore(backup(source), into: other).skipped == 0)

        #expect(try key(other) != key(source))
        #expect(try fileExtras(other, in: "notes") == [unknown])
        #expect(try fileExtras(other, in: "note_versions") == [unknown])
    }

    @Test func anAttachmentsUnknownFieldsThatCantBeReadAreLeftOutOfARestore() async throws {
        let source = try await makeVault()
        var (id, ref) = try populateWithFile(source)
        ref.extra = try TestVaults.foreignCiphertext()
        try TestVaults.execute(
            source, "UPDATE notes SET attachments = ? WHERE id = ?",
            [String(decoding: try JSONEncoder().encode([ref]), as: UTF8.self), id]
        )

        let other = try await makeVault()
        let result = try restore(backup(source), into: other)

        #expect(result.notes == 1)
        #expect(result.skipped == 0)
        let restored = try refs(#require(try other.noteRepo?.getRaw(id: id)).attachments)
        #expect(restored.map(\.id) == [ref.id])
        #expect(restored.map(\.extra) == [nil])
        #expect(try fileExtras(other, in: "note_versions") == [unknown])
    }

    /// Another client may come to write it another way.
    @Test func anAttachmentWithOddUnknownFieldsIsStillAnAttachment() throws {
        let json = #"[{"id":"a","filename":"f","mimeType":"m","size":1,"data":"a","extra":{"reminder":1}}]"#
        #expect(try refs(json).map(\.id) == ["a"])
        #expect(try refs(json).map(\.extra) == [nil])
        #expect(!String(decoding: try JSONEncoder().encode(refs(json)), as: UTF8.self).contains("extra"))
    }

    @Test func combiningAndDuplicatingTakeAnAttachmentsUnknownFieldsAlong() async throws {
        let state = try await makeVault()
        let (first, _) = try populateWithFile(state, content: "first")
        let (second, _) = try populateWithFile(state, content: "second")

        try state.duplicateNote(id: first)
        #expect(try fileExtras(state, in: "notes") == [unknown, unknown, unknown])

        _ = try await state.combineNotes(ids: [first, second], mergeTags: true)
        #expect(try fileExtras(state, in: "notes") == [unknown, unknown, unknown, unknown, unknown])
    }

    // MARK: - More about a new master key

    @Test(arguments: ["notes SET extra", "note_versions SET extra", "saved_searches SET extra", "sealed_sync SET sync_key"])
    func aNewMasterKeyIsRefusedIfSomethingCantFollow(value: String) async throws {
        let state = try await makeVault()
        _ = try populate(state)
        try join(state)
        try TestVaults.execute(state, "UPDATE \(value) = ?", [try TestVaults.foreignCiphertext()])
        let before = try TestVaults.snapshot(state)

        await #expect(throws: VaultReKeyService.ReKeyError.self) {
            try await state.switchVaultToMasterKey(CryptoService.generateMasterKey(), notesPassword: password)
        }

        #expect(try TestVaults.snapshot(state) == before)
    }

    @Test func noUnknownFieldsAreStoredAsNone() throws {
        let key = SymmetricKey(size: .bits256)
        #expect(try ExtraFields.seal([:], key: key) == nil)
        #expect(try ExtraFields.open(nil, key: key).isEmpty)
        #expect(try ExtraFields.open(ExtraFields.seal(unknown, key: key), key: key) == unknown)
    }

    // MARK: - Unsent

    @Test func aNoteIsUnsentForAnyOfThreeReasons() async throws {
        let state = try await makeVault()
        let repo = try #require(state.noteRepo)
        let note = try #require(try state.createNote(content: "note"))
        func isUnsent(needsSync: Bool, syncHash: String?, syncedAt: String?, conflict: String?) throws -> Bool {
            try TestVaults.execute(
                state, "UPDATE notes SET needs_sync = ?, sync_hash = ?, synced_at = ? WHERE id = ?",
                [needsSync, syncHash, syncedAt, note.id]
            )
            try TestVaults.execute(state, """
                INSERT OR REPLACE INTO note_sync_metadata (note_id, synced_at, sync_hash, server_version, conflict_data)
                VALUES (?, '', '', 1, ?)
                """, [note.id, conflict])
            return try repo.isUnsent(#require(try repo.getRaw(id: note.id)))
        }
        let time = "2026-12-01T10:00:00Z"

        #expect(try !isUnsent(needsSync: false, syncHash: "a", syncedAt: time, conflict: nil))
        #expect(try isUnsent(needsSync: true, syncHash: "a", syncedAt: time, conflict: nil), "marked as changed")
        #expect(try isUnsent(needsSync: false, syncHash: "a", syncedAt: time, conflict: "{}"), "in a conflict")
        #expect(try isUnsent(needsSync: false, syncHash: nil, syncedAt: nil, conflict: nil), "never accepted")
        // Taken by a server through a build, or on a device, that kept no hash of it
        #expect(try !isUnsent(needsSync: false, syncHash: nil, syncedAt: time, conflict: nil))
        #expect(try !isUnsent(needsSync: false, syncHash: "a", syncedAt: nil, conflict: nil))
    }

    // MARK: - A deletion made elsewhere

    @Test func aNoteDeletedElsewhereSaysSoUntilTheServerTakesIt() async throws {
        let state = try await makeVault()
        let repo = try #require(state.noteRepo)
        let note = try #require(try state.createNote(content: "note"))
        let other = try #require(try state.createNote(content: "in the bin already"))
        try repo.markSynced(id: other.id, syncedAt: "2026-12-01T10:00:00Z", pushedHash: try repo.getRaw(id: other.id)?.contentHash)
        try repo.softDelete(id: other.id)
        try TestVaults.execute(state, "UPDATE notes SET only_binned = 1 WHERE id = ?", [other.id])
        try repo.markSynced(id: note.id, syncedAt: "2026-12-01T10:00:00Z")

        #expect(try repo.applyServerDeletion(id: note.id) == .movedToBin)
        #expect(try repo.applyServerDeletion(id: other.id) == .nothingToDo)

        #expect(try repo.getRaw(id: note.id)?.deletedElsewhere == true)
        #expect(try repo.getRaw(id: other.id)?.deletedElsewhere == true)
        #expect(try repo.getRaw(id: other.id)?.needsSync == false)
        #expect(try repo.getRaw(id: other.id)?.onlyBinned == false, "nothing is unsent any more")

        try repo.restore(id: note.id)
        #expect(try repo.getRaw(id: note.id)?.deletedElsewhere == true, "until a server has accepted it")
        let modifiedAt = try #require(try repo.getRaw(id: note.id)).modifiedAt
        try repo.markSynced(id: note.id, syncedAt: "2026-12-02T10:00:00Z", ifModifiedAt: "an older state")
        #expect(try repo.getRaw(id: note.id)?.deletedElsewhere == true, "changed since that was sent")
        try repo.markSynced(id: note.id, syncedAt: "2026-12-02T10:00:00Z", ifModifiedAt: modifiedAt)
        #expect(try repo.getRaw(id: note.id)?.deletedElsewhere == false)
    }

    // MARK: - Backups and exports

    private func backup(_ state: AppState) throws -> URL {
        let url = FileManager.default.temporaryDirectory
            .appendingPathComponent("jottery-sealed-\(UUID().uuidString).jottery-backup")
        try BackupService.writeBackup(
            to: url, noteRepo: #require(state.noteRepo), attachmentRepo: #require(state.attachmentRepo),
            savedSearchRepo: #require(state.savedSearchRepo), encryptionRepo: #require(state.encryptionRepo), key: key(state)
        )
        return url
    }

    private func restore(_ url: URL, into state: AppState) throws -> BackupService.RestoreResult {
        try BackupService.restoreBackup(
            from: url, password: password, noteRepo: #require(state.noteRepo), versionRepo: #require(state.versionRepo),
            attachmentRepo: #require(state.attachmentRepo), savedSearchRepo: #require(state.savedSearchRepo),
            currentKey: key(state)
        )
    }

    /// Every batch as JSON, which is all that anyone with the password can read.
    private func batches(of url: URL, key: SymmetricKey) throws -> [String: [[String: Any]]] {
        let file = try #require(try JSONSerialization.jsonObject(with: Data(contentsOf: url)) as? [String: Any])
        var items: [String: [[String: Any]]] = [:]
        for batch in try #require(file["batches"] as? [[String: Any]]) {
            let data = try BackupService.decryptBatchRaw(#require(batch["data"] as? String), key: key)
            items[try #require(batch["type"] as? String), default: []] +=
                try #require(try JSONSerialization.jsonObject(with: data) as? [[String: Any]])
        }
        return items
    }

    /// Put `items` in place of the file's only batch of `type`.
    private func rewrite<T: Encodable>(_ type: String, in url: URL, with items: [T], key: SymmetricKey) throws {
        let batch = BackupService.BatchRecord(
            type: type, index: 0, count: items.count, data: try BackupService.encryptBatch(items, key: key)
        )
        // Each batch has a line of its own
        let lines = try String(contentsOf: url, encoding: .utf8).components(separatedBy: "\n").map { line in
            guard line.contains(#""type":"\#(type)""#) else { return line }
            return String(decoding: try JSONEncoder().encode(batch), as: UTF8.self) + (line.hasSuffix(",") ? "," : "")
        }
        try Data(lines.joined(separator: "\n").utf8).write(to: url)
    }

    @Test func theKeyIsInNoBackupAndNoExport() async throws {
        let state = try await makeVault()
        let noteId = try populate(state)
        try join(state)
        try fillSealedState(state, noteId: noteId)
        let stored = try #require(try TestVaults.snapshot(state)["sealed_sync"]?.first?["sync_key"] as String?)
        let secrets = forms(of: syncKey) + [Data(stored.utf8), Data(try CryptoService.parseEncryptedJSON(stored).ciphertext.utf8)]

        let backupURL = try backup(state)
        // Not the app's own temporary file, which another test's lock removes
        let exportURL = backupURL.appendingPathExtension("json")
        try Data().write(to: exportURL)
        try ExportService.writeExport(
            notes: state.notes, to: exportURL, attachmentRepo: state.attachmentRepo, key: key(state)
        )

        var readable = [try Data(contentsOf: backupURL), try Data(contentsOf: exportURL)]
        let items = try batches(of: backupURL, key: key(state))
        #expect(Set(items.keys) == ["notes", "versions", "saved_searches"])
        for list in items.values {
            // With slashes as base64 has them
            readable.append(try JSONSerialization.data(withJSONObject: list, options: .withoutEscapingSlashes))
        }
        for bytes in readable {
            for secret in secrets { #expect(bytes.range(of: secret) == nil) }
        }
        #expect(!String(decoding: readable[1], as: UTF8.self).contains("tomorrow"))
        let noteItem = try #require(items["notes"]?.first)
        #expect(!(try #require(noteItem["extra"] as? String)).contains("tomorrow"), "encrypted like the content")
    }

    @Test func aBackupMadeWhileJoinedRestoresAsNotJoined() async throws {
        let source = try await makeVault()
        let noteId = try populate(source)
        try join(source)
        try fillSealedState(source, noteId: noteId)
        let url = try backup(source)

        // Not possible today, but what's there would be under a key that's gone
        let fresh = try TestVaults.makeState()
        try fresh.syncRepo?.join(syncKey: syncKey, generation: 1, keyId: keyId, keyUpdatedAt: nil, key: SymmetricKey(size: .bits256))
        try TestVaults.execute(fresh, "DELETE FROM encryption_metadata", [])
        let outcome = try VaultFromBackup.restore(from: url, password: password, into: #require(fresh.db))
        #expect(outcome.result.notes == 1)
        #expect(try fresh.syncRepo?.isJoined() == false)
        #expect(try fresh.syncRepo?.deletions().isEmpty == true)
        #expect(try fresh.syncRepo?.unverifiedItems().isEmpty == true)
        #expect(try fresh.syncRepo?.heldBackItems().isEmpty == true)

        let other = try await makeVault()
        _ = try restore(url, into: other)
        #expect(try other.syncRepo?.isJoined() == false)
    }

    @Test func aBackupCarriesTheNewFields() async throws {
        let source = try await makeVault()
        let noteId = try populate(source)
        try TestVaults.execute(source, """
            UPDATE notes SET deleted = 1, deleted_at = modified_at, synced_at = modified_at, sync_hash = 'accepted'
            WHERE id = ?
            """, [noteId])
        try TestVaults.execute(source, """
            UPDATE saved_searches SET content_hash = 'c', parent_hash = 'p', hash_chain = ?, sync_hash = 'p'
            """, [#"["c","p"]"#])
        let url = try backup(source)
        let written = try batches(of: url, key: key(source))
        #expect(written["notes"]?.first?["deletionHeld"] as? Bool == true, "web's name for it")
        #expect(written["notes"]?.first?["deletedElsewhere"] == nil)
        #expect(written["notes"]?.first?["serverHash"] as? String == "accepted")
        #expect(written["saved_searches"]?.first?["serverHash"] as? String == "p")

        let other = try await makeVault()
        let result = try restore(url, into: other)

        #expect(result.skipped == 0)
        #expect(try key(other) != key(source))
        #expect(try extras(other) == [unknown, unknown, unknown])
        let note = try #require(try other.noteRepo?.getRaw(id: noteId))
        #expect(note.onlyBinned)
        #expect(note.deletedElsewhere)
        #expect(note.syncHash == "accepted")
        let searchId = try #require(try TestVaults.snapshot(other)["saved_searches"]?.first?["id"] as String?)
        let search = try #require(try other.savedSearchRepo?.getRaw(id: searchId))
        #expect(search.contentHash == "c")
        #expect(search.parentHash == "p")
        #expect(search.hashChain == #"["c","p"]"#)
        #expect(search.syncHash == "p")
        #expect(try other.versionRepo?.getVersions(noteId: noteId).map(\.sent) == [false])
    }

    /// Released web gives up a whole restore over two versions with one number, and
    /// the TUI leaves one out.
    @Test func versionsHaveANumberOfTheirOwnInABackup() async throws {
        let source = try await makeVault()
        let note = try #require(try source.createNote(content: "note"))
        let other = try #require(try source.createNote(content: "another"))
        try TestVaults.execute(source, "UPDATE notes SET version = 4", [])
        let raw = try #require(try source.noteRepo?.getRaw(id: note.id))
        let uuids = (0..<3).map { _ in UUID().uuidString.lowercased() }
        func insert(_ key: String, _ number: Int, noteId: String? = nil) throws {
            var version = NoteVersionRecord.from(raw, reason: "sync")
            (version.versionKey, version.noteId, version.version) = (key, noteId ?? note.id, number)
            version.createdAt = "2026-12-01T10:00:00Z"
            version.contentHash = "hash of \(key)"
            try source.versionRepo?.insertIfAbsent(version)
        }
        // One time for all, so that only where they are stored gives their order
        try insert(uuids[2], 2)
        try insert(uuids[0], 3)
        try insert("\(note.id):3", 3)
        try insert(uuids[1], 3)
        try insert(NoteVersionRecord.deviceLocalKey(noteId: note.id), 3)
        try insert("\(other.id):3", 3, noteId: other.id)
        try insert(uuids[0].uppercased(), 4, noteId: other.id)
        let before = try #require(try source.versionRepo?.getVersions(noteId: note.id))
        #expect(before.count == 5)

        let url = try backup(source)

        let items = try #require(try batches(of: url, key: key(source))["versions"])
        func written(_ id: String) -> [String] {
            items.filter { $0["noteId"] as? String == id }.map {
                "\($0["version"] ?? "") \($0["versionKey"] == nil ? "" : $0["versionId"] ?? "-")"
            }
        }
        // 4 is the note's own, so nothing is moved there. What has it keeps it
        #expect(written(note.id) == ["2 \(uuids[2])", "5 \(uuids[0])", "3 -", "6 \(uuids[1])"])
        #expect(written(other.id) == ["3 -", "4 \(uuids[0].uppercased())"])
        #expect(items.allSatisfy { $0["versionKey"] as? String == "\($0["noteId"] ?? ""):\($0["version"] ?? "")" })
        #expect(try source.versionRepo?.getVersions(noteId: note.id).map(\.version) == before.map(\.version))

        let restored = try await makeVault()
        #expect(try restore(url, into: restored).skipped == 0)
        let after = try #require(try restored.versionRepo?.getVersions(noteId: note.id))
        let kept = before.filter { !$0.isDeviceLocal }
        #expect(after.map(\.versionKey) == kept.map(\.versionKey))
        #expect(after.map(\.contentHash) == kept.map(\.contentHash))
    }

    /// The real id is only taken if it can be this version's.
    @Test func aVersionIdThatCantBeRightIsIgnored() async throws {
        let source = try await makeVault()
        let noteId = try populate(source)
        let url = try backup(source)
        var item = try #require(try batches(of: url, key: key(source))["versions"]?.first)
        let uuid = UUID().uuidString
        let local = NoteVersionRecord.deviceLocalKey(noteId: noteId)
        let tooLong = "\(noteId):".padding(toLength: 201, withPad: "x", startingAt: 0)
        let ids: [Any?] = [
            nil, uuid, uuid, "not an id", "\(UUID().uuidString):1", 7, "\(noteId):old", local, tooLong,
            "\(noteId):a\nb", "\(noteId):\u{7F}", "\(noteId):\u{85}", "\(noteId):\u{0}",
        ]
        let versions = try ids.enumerated().map { index, id in
            item["versionKey"] = "\(noteId):\(index)"
            item["version"] = index
            item["versionId"] = id
            return try JSONDecoder().decode(
                BackupService.BackupVersion.self, from: JSONSerialization.data(withJSONObject: item)
            )
        }
        try rewrite("versions", in: url, with: versions, key: key(source))

        let other = try await makeVault()
        #expect(try restore(url, into: other).skipped == 0)

        #expect(Set(try #require(try other.versionRepo?.getVersions(noteId: noteId)).map(\.versionKey)) == [
            "\(noteId):0", uuid, "\(noteId):2", "\(noteId):3", "\(noteId):4", "\(noteId):5", "\(noteId):old",
            local, "\(noteId):8", "\(noteId):9", "\(noteId):10", "\(noteId):11", "\(noteId):12",
        ])
    }

    /// Nothing changes in the backup of an account that isn't joined.
    @Test func aBackupWithoutNewStateHasNoNewFields() async throws {
        let state = try await makeVault()
        let note = try #require(try state.createNote(content: "plain"))
        var raw = try #require(try state.noteRepo?.getRaw(id: note.id))
        raw.needsSync = false
        try state.versionRepo?.createVersion(from: raw, reason: "sync")
        try state.saveSearch(name: "Work", query: "#work")

        let items = try batches(of: backup(state), key: key(state))

        #expect(Set(items.keys) == ["notes", "versions", "saved_searches"])
        let new: Set = ["extra", "onlyBinned", "deletedElsewhere", "deletionHeld", "serverHash", "sent", "lackedToken"]
        for item in items.values.joined() { #expect(new.isDisjoint(with: item.keys)) }
        let search = try #require(items["saved_searches"]?.first)
        #expect(Set(["contentHash", "parentHash", "hashChain"]).isDisjoint(with: search.keys))
    }

    /// The device that made the backup may be gone, and the edit with it.
    @Test func restoringHonoursTheUnsentMark() async throws {
        let source = try await makeVault()
        let sent = try #require(try source.createNote(content: "sent"))
        let edited = try #require(try source.createNote(content: "edited since"))
        for id in [sent.id, edited.id] {
            try source.noteRepo?.markSynced(id: id, syncedAt: "2026-12-01T10:00:00Z")
        }
        try source.noteRepo?.archive(id: edited.id)
        let url = try backup(source)

        for hasSynced in [false, true] {
            let other = try await makeVault()
            if hasSynced { try other.syncRepo?.updateLastSync(at: "2026-12-02T10:00:00Z") }
            _ = try restore(url, into: other)

            let repo = try #require(other.noteRepo)
            // A device that has synced queues everything it restores, as it always has
            #expect(try repo.getRaw(id: sent.id)?.needsSync == hasSynced)
            #expect(try repo.getRaw(id: edited.id)?.needsSync == true)
            #expect(try repo.isUnsent(#require(try repo.getRaw(id: sent.id))) == hasSynced)
            #expect(try repo.isUnsent(#require(try repo.getRaw(id: edited.id))))
        }
    }

    /// What no server had when the backup was made may have been sent since, changed or
    /// deleted. Marking all of it would bring back the one and put the other in a conflict.
    @Test func aNoteNoServerHadIsNotMarked() async throws {
        let source = try await makeVault()
        let note = try #require(try source.createNote(content: "never sent"))
        try TestVaults.execute(source, "UPDATE notes SET only_binned = 1", [])
        let url = try backup(source)

        for hasSynced in [false, true] {
            let other = try await makeVault()
            if hasSynced { try other.syncRepo?.updateLastSync(at: "2026-12-02T10:00:00Z") }
            _ = try restore(url, into: other)

            let restored = try #require(try other.noteRepo?.getRaw(id: note.id))
            #expect(restored.needsSync == hasSynced, "as before")
            #expect(!restored.onlyBinned)
            #expect(try other.noteRepo?.isUnsent(restored) == true)
        }
    }

    /// Web keeps `serverHash` only while something is unsent, and it's out of date after.
    @Test(arguments: [(true, "server"), (false, "own"), (nil, "server")] as [(Bool?, String)])
    func theAcceptedHashOfAWebBackup(needsSync: Bool?, expected: String) async throws {
        let source = try await makeVault()
        let note = try #require(try source.createNote(content: "note"))
        try source.saveSearch(name: "Work", query: "#work")
        let url = try backup(source)
        func asWebHasIt<T: Codable>(_ type: String, _ item: T.Type) throws -> [T] {
            var json = try #require(try batches(of: url, key: key(source))[type]?.first)
            json["needsSync"] = needsSync
            json["contentHash"] = "own"
            json["serverHash"] = "server"
            return [try JSONDecoder().decode(T.self, from: JSONSerialization.data(withJSONObject: json))]
        }
        let notes = try asWebHasIt("notes", BackupService.BackupNote.self)
        let searches = try asWebHasIt("saved_searches", BackupService.BackupSavedSearch.self)
        try rewrite("notes", in: url, with: notes, key: key(source))
        try rewrite("saved_searches", in: url, with: searches, key: key(source))

        let other = try await makeVault()
        #expect(try restore(url, into: other).skipped == 0)

        #expect(try other.noteRepo?.getRaw(id: note.id)?.syncHash == expected)
        let search = try #require(try TestVaults.snapshot(other)["saved_searches"]?.first)
        #expect(search["sync_hash"] as String? == expected)
    }

    /// Builds before 1.5.0 wrote no mark.
    @Test func aBackupWithoutTheMarkRestoresAsBefore() async throws {
        let source = try await makeVault()
        let note = try #require(try source.createNote(content: "from an older build"))
        let url = try backup(source)
        let items = try #require(try batches(of: url, key: key(source))["notes"])
        let withoutMark = items.map { item in item.filter { $0.key != "needsSync" } }
        #expect(withoutMark.first?.count == (items.first?.count ?? 0) - 1)
        let decoded = try JSONDecoder().decode(
            [BackupService.BackupNote].self, from: JSONSerialization.data(withJSONObject: withoutMark)
        )
        #expect(decoded.first?.needsSync == nil)
        try rewrite("notes", in: url, with: decoded, key: key(source))

        let other = try await makeVault()
        #expect(try restore(url, into: other).notes == 1)

        #expect(try other.noteRepo?.getRaw(id: note.id)?.needsSync == false)
    }

    /// Other clients may come to write these another way. A note matters more.
    @Test func aNewFieldThatCantBeReadDoesntCostTheItem() async throws {
        let source = try await makeVault()
        let noteId = try populate(source)
        try TestVaults.execute(source, "UPDATE notes SET extra = ? WHERE id = ?", [try TestVaults.foreignCiphertext(), noteId])
        let url = try backup(source)

        let other = try await makeVault()
        let result = try restore(url, into: other)

        #expect(result.notes == 1)
        #expect(result.skipped == 0)
        #expect(try other.noteRepo?.getRaw(id: noteId)?.extra == nil)

        var item = try #require(try batches(of: url, key: key(source))["notes"]?.first)
        item["deletionHeld"] = "yes"
        item["serverHash"] = 7
        let note = try JSONDecoder().decode(BackupService.BackupNote.self, from: JSONSerialization.data(withJSONObject: item))
        #expect(note.id == noteId)

        let odd = Data(#"""
            [{"id":"s","name":"n","query":"q","order":1,"createdAt":"c","modifiedAt":"m","deleted":false,"version":1,
              "extra":{"a":1},"hashChain":"x","contentHash":7,"serverHash":7}]
            """#.utf8)
        let search = try #require(try JSONDecoder().decode([BackupService.BackupSavedSearch].self, from: odd).first)
        #expect(search.extra == nil)
        #expect(search.hashChain == nil)
        #expect(search.contentHash == nil)
    }
}
