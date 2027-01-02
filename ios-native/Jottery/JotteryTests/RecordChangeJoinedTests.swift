import CryptoKit
import Foundation
import GRDB
import Testing

@testable import Jottery

private let key = ChangeVault.key
private let noteId = ChangeVault.noteId

/// What a change to a note or a saved search stores once the device has joined a sealed
/// account: a new token on the item's chain, or nothing if nothing in its body changed.
struct JoinedChangeTests {

    /// The note's token and its chain before a change, repaired, and what the server has.
    private func revision(of start: ChangeVault.Start) -> (own: String, chain: String, accepted: String) {
        switch start {
        case .clean: ("own", "own,parent,older", "own")
        case .unsent: ("own", "own,accepted,parent,older", "accepted")
        case .unhashed: ("legacy", "legacy", "legacy")
        }
    }

    private func changed(_ note: [String: String], from start: ChangeVault.Start) -> [String: String] {
        let (own, chain, accepted) = revision(of: start)
        return note.merging([
            "modified_at": "new", "needs_sync": "1", "content_hash": "token", "parent_hash": own,
            "hash_chain": "token,\(chain)", "sync_hash": accepted,
        ]) { $1 }
    }

    /// A version of the note as it was.
    private func kept(_ reason: String, from start: ChangeVault.Start, number: Int = 3) -> String {
        let state = start == .unhashed ? "legacy<-" : "own<parent"
        return "uuid \(number) \(ChangeVault.modifiedAt) \(reason) \(state): before"
    }

    @Test(arguments: Change.edits + Change.fileChanges + Change.flags + Change.binnings, ChangeVault.Start.allCases)
    func aChangeMakesANewTokenOnTheChain(change: Change, start: ChangeVault.Start) async throws {
        guard change.starts.contains(start) else { return }
        let vault = try ChangeVault(start, joined: true)
        try await change.setUp(vault)
        var expected = changed(try #require(try vault.note(asStored: noteId)), from: start)

        try await change.run(vault)

        expected.merge(change.joinedFields ?? change.fields) { $1 }
        // Being in the bin is all that's unsent only if nothing else was
        if change.unjoined == .binned, start != .unsent { expected["only_binned"] = "1" }
        #expect(try vault.note(asStored: noteId) == expected)

        let number = expected["version"] == "1" ? 0 : 3
        #expect(try vault.storedVersions() == change.versions.map {
            kept($0.replacingOccurrences(of: "OWN ", with: ""), from: start, number: number)
        })
        for version in try vault.versions.getVersions(noteId: noteId) {
            #expect(!version.sent)
            #expect(try ChangeVault.opened(#require(version.extra)) == ChangeVault.extra)
        }
        #expect(try vault.sync.deletions().isEmpty)
    }

    @Test(arguments: Change.nonChanges, ChangeVault.Start.allCases)
    func whatChangesNothingStoresNothing(change: Change, start: ChangeVault.Start) async throws {
        guard change.starts.contains(start) else { return }
        let vault = try ChangeVault(start, joined: true)
        try await change.setUp(vault)
        let before = try #require(try vault.notes.getRaw(id: noteId))

        try await change.run(vault)

        #expect(try JSONEncoder.sorted.encode(vault.notes.getRaw(id: noteId)) == JSONEncoder.sorted.encode(before))
        #expect(try vault.storedVersions().isEmpty)
    }

    /// It isn't in a sealed body: every device has its own.
    @Test(arguments: Change.previews, ChangeVault.Start.allCases)
    func thePreviewAloneIsStoredAndNothingElse(change: Change, start: ChangeVault.Start) async throws {
        let vault = try ChangeVault(start, joined: true)
        try await change.setUp(vault)
        let before = try #require(try vault.note(asStored: noteId))

        try await change.run(vault)

        #expect(try vault.note(asStored: noteId) == before.merging(change.fields) { $1 })
        #expect(try vault.storedVersions().isEmpty)
    }

    @Test func archivingWhatIsArchivedSaysWhenThatWas() throws {
        let vault = try ChangeVault(.clean, joined: true)
        try vault.set("archived = 1, archived_at = '2026-01-04T00:00:00Z'")
        #expect(try vault.notes.archive(id: noteId, key: key) == Date(iso8601: "2026-01-04T00:00:00Z"))
    }

    @Test func aFullChainKeepsWhatTheServerHas() throws {
        let vault = try ChangeVault(.unsent, joined: true)
        let chain = ["own"] + (1..<49).map { "h\($0)" } + ["accepted"]
        try vault.set("parent_hash = 'h1', hash_chain = ?", [NoteRecord.encoded(chain)])

        try vault.edit { $0.content = "after" }

        let stored = try #require(try vault.notes.getRaw(id: noteId))
        #expect(stored.hashChain == (try NoteRecord.encoded([#require(stored.contentHash)] + chain.prefix(48) + ["accepted"])))
    }

    /// In the bin it's more than binned if anything else came with it, or came before.
    @Test func onlyBinnedSaysThatNothingElseIsUnsent() throws {
        let vault = try ChangeVault(.clean, joined: true)
        func onlyBinned() throws -> Bool? { try vault.notes.getRaw(id: noteId)?.onlyBinned }

        try vault.notes.softDelete(id: noteId, key: key)
        #expect(try onlyBinned() == true)
        try vault.notes.togglePin(id: noteId, key: key)
        #expect(try onlyBinned() == false)
        try vault.notes.restore(id: noteId, key: key)
        try vault.notes.softDelete(id: noteId, key: key)
        #expect(try onlyBinned() == false)

        let waiting = try ChangeVault(.clean, joined: true)
        try waiting.edit { $0.deleted = true; $0.content = "after" }
        #expect(try waiting.notes.getRaw(id: noteId)?.onlyBinned == false)
    }

    /// Every device makes one token for a note from before hashes, but only with the key.
    @Test func aNoteWithoutAHashCannotChangeWithoutTheKey() throws {
        let vault = try ChangeVault(.unhashed, joined: true)
        let before = try vault.note(asStored: noteId)

        #expect(throws: RecordChangeError.keyNeeded) { try vault.notes.togglePin(id: noteId) }
        #expect(throws: RecordChangeError.keyNeeded) { try vault.notes.permanentlyDelete(id: noteId) }

        #expect(try vault.note(asStored: noteId) == before)
        #expect(try vault.sync.deletions().isEmpty)
    }

    // MARK: - History

    @Test func aWaitingEditThatMayBeOutOfDateGoesIntoHistoryWithATokenOfItsOwn() throws {
        for (base, only) in [("another", false), ("own", true)] {
            let vault = try ChangeVault(.clean, joined: true)
            let before = try vault.note(asStored: noteId)
            var edit = NoteEditorFields(note: try vault.note())
            #expect(try vault.notes.saveWaitingEdit(
                edit, baseHash: base, heldAt: "2026-01-04T00:00:00.000Z", historyOnly: only, key: key) == .inNote)
            #expect(try vault.storedVersions().isEmpty, "it says what the note says")
            edit.content = "waited"

            #expect(try vault.notes.saveWaitingEdit(
                edit, baseHash: base, heldAt: "2026-01-04T00:00:00.000Z", historyOnly: only, key: key) == .inHistory)

            #expect(try vault.note(asStored: noteId) == before)
            #expect(try vault.storedVersions() == ["uuid 3 2026-01-04T00:00:00.000Z pre-overwrite token<own: waited"])
        }
    }

    /// Two versions of one number, neither of them lost.
    @Test func aStateIsKeptOnceWhateverItsNumber() throws {
        let vault = try ChangeVault(.clean, joined: true)
        for text in ["one", "two"] {
            let record = try #require(try vault.notes.getRaw(id: noteId))
            try vault.versions.createVersion(from: record, reason: "pre-overwrite", key: key)
            try vault.versions.createVersion(from: record, reason: "sync", key: key)
            try vault.edit { $0.content = text }
        }
        #expect(try vault.versions.getVersions(noteId: noteId).map(\.version) == [3, 3])
        #expect(try Set(vault.storedVersions().map { $0.components(separatedBy: ": ")[1] }) == ["before", "one"])
    }

    /// The other tests look at the text, the hashes and the date.
    @Test(arguments: [true, false]) func aVersionHasAllThatTheNoteHad(joined: Bool) throws {
        let vault = try ChangeVault(.clean, joined: joined)
        try vault.addFile()
        try vault.set("tags = ?, syntax_language = 'swift', word_wrap = 0, show_preview = 1, color = 'red'", [
            CryptoService.serializeEncryptedJSON(CryptoService.encryptStringArray(["one", "Two"], key: ChangeVault.key)),
        ])
        let record = try #require(try vault.notes.getRaw(id: noteId))
        try vault.versions.createVersion(from: record, reason: "pre-overwrite", key: ChangeVault.key)
        var row = try #require(try vault.storedVersionRows().first)
        let key = row.removeValue(forKey: "version_key") ?? ""
        #expect(joined ? SyncValidation.isId(key) : key == "\(noteId):3")
        #expect(row == [
            "note_id": noteId, "version": "3", "content": "before", "tags": "one,Two", "attachments": "file:plan.txt",
            "syntax_language": "swift", "word_wrap": "0", "show_preview": "1", "color": "red",
            "content_hash": "own", "parent_hash": "parent", "created_at": ChangeVault.modifiedAt, "synced_at": "new",
            "reason": "pre-overwrite", "sent": "0", "extra": joined ? ChangeVault.extra : "-",
        ])
    }

    @Test func aNoteWithoutAHashIsKeptOnceTooUnderItsToken() throws {
        let vault = try ChangeVault(.unhashed, joined: true)
        let record = try #require(try vault.notes.getRaw(id: noteId))
        try vault.versions.createVersion(from: record, reason: "pre-overwrite", key: key)
        try vault.versions.createVersion(from: record, reason: "pre-overwrite", key: key)
        #expect(try vault.storedVersions() == [kept("pre-overwrite", from: .unhashed)])
    }

    /// What this device alone had before it joined goes on being its own: it gets no number. The note has a new
    /// token since, as its hash may not have moved with its last change, so its next version is another state.
    @Test func aVersionOnlyThisDeviceHasStaysSo() throws {
        let vault = try ChangeVault(.unsent)
        let record = try #require(try vault.notes.getRaw(id: noteId))
        try vault.versions.createVersion(from: record, reason: "pre-overwrite")
        try vault.join()
        let held = try vault.versions.getVersions(noteId: noteId).map(\.versionKey)
        #expect(held.count == 1 && held[0].contains(":local:"))

        try vault.notes.markSynced(id: noteId, syncedAt: "2026-01-06T00:00:00.000Z", serverVersion: 4)
        let accepted = try #require(try vault.notes.getRaw(id: noteId))
        #expect(accepted.contentHash != record.contentHash)
        for _ in 0..<2 { try vault.versions.createVersion(from: accepted, reason: "sync", key: key) }

        let keys = try vault.versions.getVersions(noteId: noteId).map(\.versionKey)
        #expect(keys.count == 2 && keys.contains(held[0]))
        #expect(keys.filter { $0.contains(":local:") } == held)
    }

    /// As when it was made before its note had one.
    @Test func aVersionWithoutAHashIsTheSameStateAsItsNote() throws {
        let vault = try ChangeVault(.unhashed)
        let record = try #require(try vault.notes.getRaw(id: noteId))
        try vault.versions.createVersion(from: record, reason: "sync")
        try vault.join()
        try vault.versions.createVersion(from: record, reason: "pre-overwrite", key: key)
        #expect(try vault.versions.getVersions(noteId: noteId).map(\.versionKey) == ["\(noteId):3"])
    }

    // MARK: - New notes

    private func newNote(_ fields: [String: String]) -> [String: String] {
        [
            "created_at": "new", "modified_at": "new", "synced_at": "-", "content": "text", "tags": "", "attachments": "",
            "pinned": "0", "archived": "0", "archived_at": "-", "locked": "0", "locked_at": "-", "deleted": "0",
            "deleted_at": "-", "version": "0", "word_wrap": "1", "syntax_language": "markdown", "show_preview": "0",
            "color": "-", "content_hash": "token", "parent_hash": "-", "hash_chain": "token", "needs_sync": "1",
            "sync_hash": "-", "local_deleted_at": "-", "from_inbox": "0", "only_binned": "0", "deleted_elsewhere": "0",
            "extra": "-", "is_brought": "0", "lacked_token": "-", "lost_token": "-", "twofold_token": "-",
        ].merging(fields) { $1 }
    }

    private func expectNote(_ fields: [String: String] = [:], id: String? = nil, in vault: ChangeVault) throws {
        let id = try id ?? #require(try vault.otherNoteIds.first)
        var stored = try #require(try vault.note(asStored: id))
        stored["id"] = nil
        #expect(stored == newNote(fields))
    }

    @Test func aNewNoteHasAToken() throws {
        let vault = try ChangeVault(.clean, joined: true)
        let made = try vault.notes.create(content: "text", tags: ["one"], key: key)
        try expectNote(["tags": "one"], id: made.id, in: vault)
        #expect(made.contentHash == (try vault.notes.getRaw(id: made.id)?.contentHash))

        _ = try vault.notes.create(id: ChangeVault.otherId, content: "text", fromInbox: true, key: key)
        try expectNote(["from_inbox": "1"], id: ChangeVault.otherId, in: vault)
    }

    @Test func aDuplicateHasTheFieldsThatThisClientDoesNotKnow() throws {
        let vault = try ChangeVault(.clean, joined: true)
        let id = try vault.notes.create(content: "text", copying: vault.note(), key: key).id
        try expectNote(["extra": ChangeVault.extra], id: id, in: vault)
    }

    @Test func aCombinedNoteHasNoneButItsFilesKeepTheirs() throws {
        let vault = try ChangeVault(.clean, joined: true)
        try vault.addFile()
        var ref = try #require(try vault.note().attachments.first)
        ref.filename = try AttachmentFilename.encrypted(ref.filename, key: key)
        ref.extra = try ChangeVault.sealed(ChangeVault.extra)
        try vault.set("attachments = ?", [String(decoding: try JSONEncoder().encode([ref]), as: UTF8.self)])

        let id = try vault.notes.combine([vault.note()], mergeTags: true, key: key)

        try expectNote(["content": "before", "attachments": "new:plan.txt"], id: id, in: vault)
        #expect(try vault.note(id).attachments.first?.extra == ref.extra)
    }

    private func exported(
        id: String, content: String = "text", locked: Bool = true, language: String = "swift"
    ) -> ExportService.ExportNote {
        ExportService.ExportNote(
            id: id, createdAt: "2026-01-01T00:00:00Z", modifiedAt: "2026-01-05T00:00:00.000Z", content: content,
            tags: [], attachments: [], pinned: false, archived: false, locked: locked, wordWrap: true,
            syntaxLanguage: language, showPreview: false, color: nil
        )
    }

    private func importing(
        _ note: ExportService.ExportNote, _ strategy: ImportService.Strategy, into vault: ChangeVault
    ) throws {
        let result = try ImportService.importNotes(
            ExportService.ExportData(version: "1.0", exportDate: "2026-01-05T00:00:00.000Z", notes: [note]),
            strategy: strategy, noteRepo: vault.notes, attachmentRepo: vault.files, key: key
        )
        #expect(result.imported == 1 && result.errors.isEmpty)
    }

    private let importedFields = [
        "created_at": "2026-01-01T00:00:00Z", "modified_at": "2026-01-05T00:00:00.000Z", "content": "text",
        "locked": "1", "locked_at": "new", "syntax_language": "swift",
    ]

    @Test(arguments: ImportService.Strategy.allCases)
    func anImportedNoteHasAToken(strategy: ImportService.Strategy) throws {
        let vault = try ChangeVault(.clean, joined: true)
        try importing(exported(id: ChangeVault.otherId), strategy, into: vault)
        try expectNote(importedFields, in: vault)
        #expect(try vault.storedVersions().isEmpty)
    }

    @Test(arguments: ChangeVault.Start.allCases)
    func anImportThatReplacesANoteGoesOnFromIt(start: ChangeVault.Start) throws {
        let vault = try ChangeVault(start, joined: true)
        try vault.set("deleted_elsewhere = 1, deleted = 1, deleted_at = '2026-01-05T00:00:00.000Z'")

        try importing(exported(id: noteId), .replace, into: vault)

        let (own, chain, accepted) = revision(of: start)
        try expectNote(importedFields.merging([
            "version": "3", "parent_hash": own, "hash_chain": "token,\(chain)", "sync_hash": accepted,
            "extra": ChangeVault.extra, "deleted_elsewhere": "1", "synced_at": "2026-01-03T00:00:00.000Z",
        ]) { $1 }, id: noteId, in: vault)
        #expect(try vault.storedVersions() == [kept("pre-overwrite", from: start)])
    }

    @Test func anImportOfWhatIsThereStoresNothing() throws {
        let vault = try ChangeVault(.clean, joined: true)
        let before = try vault.note(asStored: noteId)
        try importing(exported(id: noteId, content: "before", locked: false, language: "markdown"), .replace, into: vault)
        #expect(try vault.note(asStored: noteId) == before)
        #expect(try vault.storedVersions().isEmpty)
    }

    /// They look alike, and Swift calls them equal, but a body holds the text as it's written.
    @Test func anImportOfTheSameLettersWrittenAnotherWayIsStored() throws {
        let vault = try ChangeVault(.clean, joined: true)
        try vault.set("content = ?", [try ChangeVault.sealed("cafe\u{301}")])
        try importing(exported(id: noteId, content: "caf\u{E9}", locked: false, language: "markdown"), .replace, into: vault)
        #expect(try Array(vault.note().content.utf8) == Array("caf\u{E9}".utf8))
        #expect(try vault.note(asStored: noteId)?["content_hash"] == "token")
        #expect(try vault.versions.getVersions(noteId: noteId).count == 1)
    }

    /// The server has the deletion by now, or is about to.
    @Test(arguments: [false, true])
    func anImportedNoteThatWasDeletedForGoodGoesOnFromTheDeletion(isSent: Bool) throws {
        let vault = try ChangeVault(.clean, joined: true)
        try vault.notes.permanentlyDelete(id: noteId, key: key)
        let deletion = try #require(try vault.sync.deletions().first)
        try vault.set("sent = ?", [isSent], on: "note_deletions")

        try importing(exported(id: noteId), .replace, into: vault)

        let stored = try #require(try vault.notes.getRaw(id: noteId))
        #expect(stored.parentHash == deletion.token)
        #expect(stored.hashChain == (try NoteRecord.encoded([#require(stored.contentHash)] + deletion.decodedChain)))
        #expect(stored.syncHash == (isSent ? deletion.token : "own"))
        #expect(try vault.sync.deletions().isEmpty)
    }

    /// Else the server would find nothing it knows in the chain, and call it a conflict.
    @Test func aFullChainOfADeletedNoteKeepsWhatTheServerHas() throws {
        let vault = try ChangeVault(.unsent, joined: true)
        let chain = ["own"] + (1..<47).map { "h\($0)" } + ["accepted", "older-1", "older-2"]
        try vault.set("parent_hash = 'h1', hash_chain = ?", [NoteRecord.encoded(chain)])
        try vault.notes.permanentlyDelete(id: noteId, key: key)

        try importing(exported(id: noteId), .replace, into: vault)
        try vault.edit { $0.content = "after" }

        let stored = try #require(try vault.notes.getRaw(id: noteId))
        #expect(stored.syncHash == "accepted")
        #expect(try #require(stored.hashChain).contains("\"accepted\""))
    }

    // MARK: - Deleting for good

    @Test(arguments: ChangeVault.Start.allCases, [false, true])
    func deletingForGoodMakesATokenForTheDeletion(start: ChangeVault.Start, elsewhere: Bool) throws {
        let vault = try ChangeVault(start, joined: true)
        try vault.addFile()
        try vault.write { try Change.oldVersion().insert($0) }
        try vault.set("deleted = 1, deleted_at = '2026-01-05T00:00:00.000Z', deleted_elsewhere = ?", [elsewhere])

        try vault.notes.permanentlyDelete(id: noteId, deletedAt: "2026-01-06T00:00:00.000Z", key: key)

        let deletion = try #require(try vault.sync.deletions().first)
        let token = try #require(deletion.token)
        #expect(token.utf8.count == 22)
        let chain = revision(of: start).chain.replacingOccurrences(of: "legacy", with: ChangeVault.legacyToken)
        #expect(deletion == DeletionRecord(
            kind: "note", id: noteId, deletedAt: "2026-01-06T00:00:00.000Z", token: token,
            chain: try NoteRecord.encoded([token] + chain.components(separatedBy: ",")),
            acceptedToken: revision(of: start).accepted.replacingOccurrences(of: "legacy", with: ChangeVault.legacyToken)
        ))
        #expect(try vault.notes.allNoteIds().isEmpty)
        #expect(try vault.storedVersions().isEmpty)
        #expect(try vault.files.listBlobIds().isEmpty)
    }

    private let inBin = "deleted = 1, deleted_at = '2026-01-05T00:00:00.000Z', local_deleted_at = '2026-01-05T00:00:00.000Z'"

    @Test(arguments: ChangeVault.Start.allCases)
    func thePurgeMakesOneToo(start: ChangeVault.Start) throws {
        let vault = try ChangeVault(start, joined: true)
        try vault.set("\(inBin), deleted_elsewhere = 1")
        #expect(try vault.notes.purgeOldDeletedNotes(olderThan: 0, key: key) == (start == .unsent ? 0 : 1))
        #expect(try vault.sync.deletions().map { $0.token?.utf8.count } == (start == .unsent ? [] : [22]))
    }

    /// Until a server has taken a note, or its conflict is settled, it's all there is of it.
    @Test func thePurgeLeavesWhatNoServerHas() throws {
        let never = try ChangeVault(.clean, joined: true)
        try never.set("\(inBin), sync_hash = NULL, synced_at = NULL")
        #expect(try never.notes.purgeOldDeletedNotes(olderThan: 0, key: key) == 0)

        let inConflict = try ChangeVault(.clean, joined: true)
        try inConflict.set(inBin)
        try ConflictRepository(db: inConflict.db).save(ChangeVault.conflict(), key: key)
        #expect(try inConflict.notes.purgeOldDeletedNotes(olderThan: 0, key: key) == 0)
    }

    // MARK: - Settling a conflict

    private let theirExtra: BodyExtra = ["theirs": .string("new field")]

    private func theirs(_ change: (inout ConflictInfo) -> Void = { _ in }) throws -> ConflictInfo {
        var conflict = try ChangeVault.conflict()
        conflict.serverExtra = theirExtra
        conflict.serverCreatedAt = "2026-01-01T12:00:00.000Z"
        conflict.serverKeyId = try SyncKeys(syncKey: ChangeVault.syncKey).keyId
        conflict.serverGeneration = 1
        change(&conflict)
        return conflict
    }

    private func settle(
        _ conflict: ConflictInfo, _ strategy: ConflictResolutionStrategy, in vault: ChangeVault,
        unsavedEdit: NoteEditorFields? = nil
    ) async throws {
        await vault.service.addPendingConflictForTesting(conflict)
        #expect(try await vault.service.resolveConflict(noteId: noteId, strategy: strategy, unsavedEdit: unsavedEdit))
        #expect(try ConflictRepository(db: vault.db).stored(noteId: noteId, key: key) == nil)
    }

    private var theirsStored: [String: String] {
        get throws {
            [
                "created_at": "2026-01-01T12:00:00.000Z", "modified_at": "2026-01-06T00:00:00.000Z", "synced_at": "new",
                "content": "theirs", "version": "7", "pinned": "1", "archived": "1",
                "archived_at": "2026-01-05T00:00:00.000Z", "locked": "1", "locked_at": "2026-01-04T00:00:00.000Z",
                "syntax_language": "plaintext", "word_wrap": "0", "show_preview": "1", "color": "red",
                "content_hash": "server", "parent_hash": "server-parent", "hash_chain": "server,server-parent",
                "sync_hash": "server", "needs_sync": "0",
                "extra": String(decoding: try JSONEncoder().encode(theirExtra), as: UTF8.self),
            ]
        }
    }

    /// What the server accepted last stays in the chain: another device may hold it.
    private func onServersChain(_ start: ChangeVault.Start) -> [String: String] {
        let accepted = switch start {
        case .clean: ",own"
        case .unsent: ",accepted"
        case .unhashed: ",legacy"
        }
        return [
            "modified_at": "new", "needs_sync": "1", "content_hash": "token", "parent_hash": "server",
            "hash_chain": "token,server,server-parent\(accepted)", "sync_hash": "server",
        ]
    }

    @Test(arguments: ChangeVault.Start.allCases, [ConflictResolutionStrategy.keepLocal, .keepBothDrawings])
    func keepingMineMakesATokenOnTheServersChain(start: ChangeVault.Start, strategy: ConflictResolutionStrategy) async throws {
        let vault = try ChangeVault(start, joined: true)
        let before = try #require(try vault.note(asStored: noteId))

        try await settle(theirs(), strategy, in: vault)

        #expect(try vault.note(asStored: noteId) == before
            .merging(onServersChain(start)) { $1 }.merging(["version": "8"]) { $1 })
        #expect(try vault.storedVersions() == [
            "uuid 7 2026-01-06T00:00:00.000Z pre-overwrite server<server-parent: theirs",
        ])
        let version = try #require(try vault.versions.getVersions(noteId: noteId).first)
        #expect(try ExtraFields.open(version.extra, key: key) == theirExtra)
    }

    /// Two devices that both choose it then have the same note, and nothing to settle.
    @Test(arguments: ChangeVault.Start.allCases)
    func keepingTheServersTakesItWithItsToken(start: ChangeVault.Start) async throws {
        let vault = try ChangeVault(start, joined: true)
        let before = try #require(try vault.note(asStored: noteId))

        try await settle(theirs(), .keepServer, in: vault)

        #expect(try vault.note(asStored: noteId) == before.merging(theirsStored) { $1 })
        #expect(try vault.storedVersions() == [
            kept("pre-overwrite", from: start),
            "uuid 7 2026-01-06T00:00:00.000Z sync-conflict-resolved server<server-parent: theirs",
        ])
    }

    /// What it's sure of is then not enough to say that a server has the note so: the
    /// conflict is from before joining, from another account, or lacks a part.
    @Test(arguments: ["before joining", "another account", "no hash", "no flags", "no date"], [false, true])
    func keepingAServersSideThatIsNotWholeMakesAToken(what: String, isDeleted: Bool) async throws {
        let vault = try ChangeVault(.unsent, joined: true)
        var conflict = try what == "before joining" ? ChangeVault.conflict() : theirs {
            if what == "another account" { $0.serverKeyId = "another" }
            if what == "no flags" { $0.serverLocked = nil }
            if what == "no date" { $0.serverCreatedAt = "yesterday" }
        }
        if what == "no hash" {
            conflict = try withoutHash()
            conflict.serverKeyId = try theirs().serverKeyId
            conflict.serverGeneration = 1
        }
        if isDeleted { conflict.serverDeletedForGoodAt = "2026-01-06T01:00:00.000Z" }

        try await settle(conflict, .keepServer, in: vault)

        let stored = try #require(try vault.note(asStored: noteId))
        // A deletion has no text, so the note goes into the bin with its own
        #expect(stored["content"] == (isDeleted ? "before" : "theirs"))
        #expect(stored["content_hash"] == "token")
        #expect(stored["hash_chain"] == (what == "no hash" ? "token,accepted" : "token,server,server-parent,accepted"))
        #expect(stored["needs_sync"] == "1")
        #expect(stored["deleted"] == (isDeleted ? "1" : "0") && stored["deleted_elsewhere"] == "0")
        #expect(stored["modified_at"] == "new")
    }

    @Test(arguments: ChangeVault.Start.allCases)
    func keepingBothMakesATokenForEach(start: ChangeVault.Start) async throws {
        let vault = try ChangeVault(start, joined: true)
        let before = try #require(try vault.note(asStored: noteId))

        try await settle(theirs(), .keepBoth, in: vault)

        #expect(try vault.note(asStored: noteId) == before
            .merging(theirsStored) { $1 }.merging(onServersChain(start)) { $1 })
        try expectNote(["content": "before", "extra": ChangeVault.extra], in: vault)
        #expect(try vault.storedVersions().isEmpty)
    }

    /// The server's side is then a deletion. It's carried out as any other is, so that the
    /// note can still be got back.
    @Test(arguments: [false, true])
    func keepingADeletionPutsTheNoteInTheBin(goneHere: Bool) async throws {
        let vault = try ChangeVault(.unsent, joined: true)
        await vault.service.addPendingConflictForTesting(try theirs {
            $0.serverDeletedForGoodAt = "2026-01-06T01:00:00.000Z"
        })
        if goneHere { try vault.notes.permanentlyDelete(id: noteId, key: key) }

        #expect(try await vault.service.resolveConflict(noteId: noteId, strategy: .keepServer))

        let stored = try #require(try vault.note(asStored: noteId))
        #expect(stored.filter { ["deleted", "deleted_at", "local_deleted_at", "deleted_elsewhere"].contains($0.key) } == [
            "deleted": "1", "deleted_at": "new", "local_deleted_at": "new", "deleted_elsewhere": "1",
        ])
        #expect(stored["needs_sync"] == "0")
        #expect(stored["content_hash"] == "server")
        #expect(stored["sync_hash"] == "server")
        #expect(try vault.sync.deletions().isEmpty)
    }

    /// Any other choice outlives it.
    @Test(arguments: [ConflictResolutionStrategy.keepLocal, .keepBoth])
    func keepingMineOutlivesADeletion(strategy: ConflictResolutionStrategy) async throws {
        let vault = try ChangeVault(.unsent, joined: true)
        try await settle(theirs { $0.serverDeletedForGoodAt = "2026-01-06T01:00:00.000Z" }, strategy, in: vault)
        let stored = try #require(try vault.notes.getRaw(id: noteId))
        #expect(!stored.deleted && stored.needsSync)
    }

    /// The note was deleted for good on this device while its conflict waited. The server
    /// may have heard of that, and then only something built on the deletion brings it back.
    @Test(arguments: [ConflictResolutionStrategy.keepLocal, .keepServer, .keepBoth], [false, true])
    func settlingBringsBackANoteDeletedHere(strategy: ConflictResolutionStrategy, isSent: Bool) async throws {
        let vault = try ChangeVault(.clean, joined: true)
        await vault.service.addPendingConflictForTesting(try theirs())
        try vault.notes.permanentlyDelete(id: noteId, key: key)
        try vault.set("sent = ?", [isSent], on: "note_deletions")
        let deletion = try #require(try vault.sync.deletions().first?.token)

        #expect(try await vault.service.resolveConflict(noteId: noteId, strategy: strategy))

        let stored = try #require(try vault.notes.getRaw(id: noteId))
        #expect(!stored.deleted)
        #expect(try vault.sync.deletions().isEmpty)
        #expect(stored.needsSync && stored.parentHash == "server")
        #expect(stored.hashChain == (try NoteRecord.encoded([
            #require(stored.contentHash), "server", "server-parent", deletion,
        ])))
        #expect(stored.syncHash == (isSent ? deletion : "server"))
    }

    /// Of the edit that the editor couldn't save, and what it replaces.
    @Test func anUnsavedEditIsPartOfTheLocalSide() async throws {
        let vault = try ChangeVault(.clean, joined: true)
        var edit = NoteEditorFields(note: try vault.note())
        edit.content = "not saved"
        try await settle(theirs(), .keepServer, in: vault, unsavedEdit: edit)
        #expect(try Set(vault.storedVersions().filter { !$0.contains("theirs") }.map { $0.components(separatedBy: " ").suffix(3) }) == [
            ["pre-overwrite", "own<parent:", "before"], ["token<own:", "not", "saved"],
        ])

        let mine = try ChangeVault(.clean, joined: true)
        try await settle(theirs(), .keepLocal, in: mine, unsavedEdit: edit)
        #expect(try mine.note().content == "not saved")
        #expect(try mine.note(asStored: noteId)?["hash_chain"] == "token,server,server-parent,own")
    }

    /// Nor is one that differs from the note only in how its letters are written.
    @Test func anUnsavedEditOfTheSameLettersGoesIntoHistory() async throws {
        let vault = try ChangeVault(.clean, joined: true)
        try vault.set("content = ?", [try ChangeVault.sealed("cafe\u{301}")])
        var edit = NoteEditorFields(note: try vault.note())
        edit.content = "caf\u{E9}"
        try await settle(theirs(), .keepServer, in: vault, unsavedEdit: edit)
        #expect(try vault.versions.getVersions(noteId: noteId).count == 3)
    }

    /// A body leaves out what it has nothing for. The note's own value under the server's
    /// token would be a state that no other device has.
    @Test(arguments: [false, true])
    func whatTheServersSideLeavesOutIsNotTakenFromTheNote(isBinned: Bool) async throws {
        let vault = try ChangeVault(.clean, joined: true)
        try vault.addFile()
        try vault.set("""
            syntax_language = 'swift', word_wrap = 0, color = 'blue', show_preview = 1, pinned = 1,
            archived = 1, archived_at = '2026-01-01T00:00:00.000Z', locked = 1, locked_at = '2026-01-01T00:00:00.000Z',
            deleted = 1, deleted_at = '2026-01-01T00:00:00.000Z', local_deleted_at = '2026-01-01T00:00:00.000Z'
            """)
        var conflict = try saidLess(contentHash: "server")
        conflict.serverKeyId = try theirs().serverKeyId
        conflict.serverGeneration = 1
        conflict.serverCreatedAt = "2026-01-01T12:00:00.000Z"
        conflict.serverArchived = false
        conflict.serverLocked = false
        conflict.serverDeleted = isBinned

        try await settle(conflict, .keepServer, in: vault)

        let stored = try #require(try vault.note(asStored: noteId))
        let expected = [
            // As a pull stores them
            "syntax_language": "markdown", "word_wrap": "1", "color": "-", "extra": "-", "attachments": "",
            "pinned": "0", "archived": "0", "archived_at": "-", "locked": "0", "locked_at": "-",
            "deleted": isBinned ? "1" : "0", "deleted_at": "-",
            "local_deleted_at": isBinned ? "2026-01-01T00:00:00.000Z" : "-",
            "content_hash": "server", "parent_hash": "-", "hash_chain": "server", "sync_hash": "server", "needs_sync": "0",
            // Every device has its own
            "show_preview": "1",
        ]
        for (column, value) in expected { #expect(stored[column] == value, "\(column)") }
        let version = try #require(try vault.versions.getVersions(noteId: noteId).first { $0.contentHash == "server" })
        #expect(version.syntaxLanguage == "markdown" && version.wordWrap == true && version.color == nil && version.extra == nil)
    }

    /// The server's notes were deleted, or its key replaced, while the conflict waited.
    @Test(arguments: [false, true], [false, true])
    func aConflictFromAnotherGenerationMakesAToken(hasNewKey: Bool, leavesFirst: Bool) async throws {
        let vault = try ChangeVault(.unsent, joined: true)
        await vault.service.addPendingConflictForTesting(try theirs())

        if leavesFirst { try vault.sync.leave() }
        let syncKey = hasNewKey ? Data(repeating: 10, count: 32) : ChangeVault.syncKey
        try vault.sync.join(syncKey: syncKey, generation: 2, keyId: SyncKeys(syncKey: syncKey).keyId, keyUpdatedAt: nil, key: key)
        #expect(try await vault.service.resolveConflict(noteId: noteId, strategy: .keepServer))

        let stored = try #require(try vault.note(asStored: noteId))
        #expect(stored["content"] == "theirs")
        // What the other account had accepted is no token, so joining left it out
        #expect(stored["hash_chain"] == "token,server,server-parent")
        #expect(stored["needs_sync"] == "1")
    }

    /// Found by an older server, which said less.
    private func withoutHash() throws -> ConflictInfo { try saidLess(contentHash: nil) }

    private func saidLess(contentHash: String?) throws -> ConflictInfo {
        let full = try theirs()
        return ConflictInfo(
            id: noteId, localContent: "before", localTags: [], localModifiedAt: full.localModifiedAt, localAttachments: [],
            serverContent: "theirs", serverTags: [], serverModifiedAt: full.serverModifiedAt,
            serverEncryptedContent: full.serverEncryptedContent, serverEncryptedTags: [], serverVersion: 7,
            serverAttachments: [], serverPinned: false, serverSyntaxLanguage: nil, serverWordWrap: nil,
            serverShowPreview: nil, serverContentHash: contentHash, serverParentHash: nil,
            serverHashChain: contentHash.map { [$0] }
        )
    }

    @Test func aConflictWithoutTheServersHashStillGetsAToken() async throws {
        let vault = try ChangeVault(.unsent, joined: true)
        try await settle(withoutHash(), .keepLocal, in: vault)
        let stored = try #require(try vault.note(asStored: noteId))
        #expect(stored["hash_chain"] == "token,accepted")
        #expect(stored["sync_hash"] == "accepted")
        #expect(stored["parent_hash"] == "-")
    }

    // MARK: - Saved searches

    @Test(arguments: SearchChange.everyOne, [ChangeVault.Start.clean, .unsent])
    func aChangeToASearchMakesAToken(change: SearchChange, start: ChangeVault.Start) throws {
        let vault = try ChangeVault(start, joined: true)
        let before = try #require(try vault.storedSearch())
        try change.run(vault)
        let expected = before.merging([
            "modified_at": "new", "needs_sync": "1", "version": "4", "content_hash": "token", "parent_hash": "legacy",
            "hash_chain": "token,legacy", "sync_hash": start == .clean ? "legacy" : "-",
        ]) { $1 }.merging(change.fields) { $1 }
        #expect(try vault.storedSearch() == expected)

        try vault.set("name = name, query = ?", [try ChangeVault.sealed("another")], on: "saved_searches")
        try vault.searches.update(id: ChangeVault.searchId, name: "again", query: "#three", key: key)
        #expect(try vault.storedSearch()?["hash_chain"] == "token,token,legacy")
    }

    @Test func aSearchSavedAsItWasStoresNothing() throws {
        let vault = try ChangeVault(.clean, joined: true)
        let before = try vault.searches.getRaw(id: ChangeVault.searchId)
        try vault.searches.update(id: ChangeVault.searchId, name: "search 0", query: "#one", key: key)
        #expect(try vault.searches.getRaw(id: ChangeVault.searchId)?.name == before?.name)
        #expect(try vault.searches.getRaw(id: ChangeVault.searchId)?.needsSync == false)
    }

    @Test func aSearchRenamedToTheSameLettersWrittenAnotherWayIsStored() throws {
        let vault = try ChangeVault(.clean, joined: true)
        try vault.set("name = ?", [try ChangeVault.sealed("cafe\u{301}")], on: "saved_searches")
        try vault.searches.update(id: ChangeVault.searchId, name: "caf\u{E9}", query: "#one", key: key)
        #expect(try vault.storedSearch()?["content_hash"] == "token")
    }

    @Test func aNewSearchHasAToken() throws {
        let vault = try ChangeVault(.clean, joined: true)
        let id = try vault.searches.create(name: "new one", query: "dog", key: key).id
        let stored = try #require(try vault.storedSearch(id))
        #expect([stored["content_hash"], stored["hash_chain"], stored["parent_hash"], stored["sync_hash"]]
            == ["token", "token", "-", "-"])
    }

    // MARK: - What isn't a change

    /// What the server has is noted, as it's only known from there once a note is marked.
    @Test(arguments: ChangeVault.Start.allCases)
    func whatOnlySendsAgainMakesNoToken(start: ChangeVault.Start) throws {
        let vault = try ChangeVault(start, joined: true)
        let sentAgain = ["needs_sync": "1", "sync_hash": revision(of: start).accepted]
        let marked = try ChangeVault(start, joined: true)
        let asItWas = try #require(try marked.note(asStored: noteId))
        try marked.notes.markNeedingSync(ids: [noteId], key: key)
        #expect(try marked.note(asStored: noteId) == asItWas.merging(sentAgain) { $1 })

        let ref = AttachmentRef(
            id: ChangeVault.fileId, filename: "plan.txt", mimeType: "text/plain", size: 4, data: ChangeVault.fileId)
        try vault.set("attachments = ?", [String(decoding: try JSONEncoder().encode([ref]), as: UTF8.self)])
        let before = try #require(try vault.note(asStored: noteId))
        #expect(try vault.notes.encryptPlaintextAttachmentFilenames(key: key) == 1)
        #expect(try vault.note(asStored: noteId) == before.merging(sentAgain) { $1 })
    }

    @Test(arguments: ChangeVault.Start.allCases)
    func anotherVaultKeyKeepsWhatTheServerHas(start: ChangeVault.Start) throws {
        let vault = try ChangeVault(start, joined: true)
        let newKey = SymmetricKey(data: Data(repeating: 8, count: 32))
        try VaultReKeyService.reKey(
            database: vault.db, from: key, to: newKey,
            newMetadata: EncryptionMetadata(salt: "", iterations: 1, createdAt: "", algorithm: "")
        )
        let note = try #require(try vault.notes.getRaw(id: noteId))
        #expect(note.needsSync)
        #expect(note.syncHash == (start == .unhashed ? ChangeVault.legacyToken : revision(of: start).accepted))
        let search = try #require(try vault.searches.getRaw(id: ChangeVault.searchId))
        #expect(search.syncHash == (start == .unsent ? nil : ChangeVault.legacySearchToken))
    }

    /// A conflict makes the note unsent, but its hash is still what the server had.
    @Test func aChangeDuringAConflictKeepsWhatTheServerHas() throws {
        let vault = try ChangeVault(.clean, joined: true)
        try ConflictRepository(db: vault.db).save(ChangeVault.conflict(), key: key)
        try vault.edit { $0.content = "after" }
        #expect(try vault.note(asStored: noteId)?["sync_hash"] == "own")
    }

    // MARK: - Leaving

    /// A stale `onlyBinned` would let a deletion made elsewhere take the change.
    @Test func afterLeavingAChangeIsAsBeforeJoining() throws {
        let vault = try ChangeVault(.clean, joined: true)
        try vault.notes.softDelete(id: noteId, key: key)
        try vault.sync.leave()

        try vault.notes.restore(id: noteId)
        let restored = try #require(try vault.note(asStored: noteId))
        #expect(restored["only_binned"] == "0")
        #expect(restored["content_hash"] == "token")
        try vault.edit { $0.content = "after" }
        #expect(try vault.note(asStored: noteId)?["content_hash"] == "new")
    }

    // MARK: - Every way in

    /// The interface always gives the key, which an item without a hash needs.
    @Test @MainActor func everyActionOfTheAppRecordsItsChange() async throws {
        let state = try TestVaults.makeState()
        try await state.createVault(password: "notes-password-correct-horse")
        let key = try #require(state.keyManager.masterKey)
        let repo = try #require(state.noteRepo)
        let database = try #require(state.db).dbPool
        let id = try #require(try state.createNote(content: "text")).id
        try state.saveSearch(name: "one", query: "#one")
        try state.saveSearch(name: "two", query: "#two")
        try #require(state.syncRepo).join(syncKey: ChangeVault.syncKey, generation: 1,
                                          keyId: SyncKeys(syncKey: ChangeVault.syncKey).keyId, keyUpdatedAt: nil, key: key)

        func expectToken(after name: String, _ action: () async throws -> Void) async throws {
            try await database.write {
                try $0.execute(sql: "UPDATE notes SET content_hash = NULL, hash_chain = NULL, parent_hash = NULL")
                try $0.execute(sql: "UPDATE saved_searches SET content_hash = NULL, hash_chain = NULL, parent_hash = NULL")
            }
            try await action()
            #expect(try repo.getRaw(id: id)?.contentHash?.utf8.count == 22, "\(name)")
        }
        try await expectToken(after: "pin") { try state.togglePin(id: id) }
        try await expectToken(after: "lock") { try state.toggleLock(id: id) }
        try await expectToken(after: "archive") { try state.archiveNote(id: id) }
        try await expectToken(after: "unarchive") { try await state.unarchiveNote(id: id) }
        try await expectToken(after: "archive many") { try await state.archiveNotes(ids: [id]) }
        try await expectToken(after: "delete") { try state.deleteNote(id: id) }
        try await expectToken(after: "restore") { try await state.restoreNote(id: id) }
        try await expectToken(after: "delete many") { try await state.deleteNotes(ids: [id]) }
        try await expectToken(after: "restore what a sync removed") {
            state.notesRemovedByServer = [id]
            await state.restoreNotesRemovedByServer()
        }
        try await expectToken(after: "many changes") {
            let failures = try await state.updateNotes(ids: [id]) { $0.color = "red"; return true }
            #expect(failures == 0)
        }
        try await expectToken(after: "searches") {
            try state.moveSavedSearches(fromOffsets: IndexSet(integer: 0), toOffset: 2)
            let searches = try #require(state.savedSearchRepo).listNeedingSync()
            #expect(searches.allSatisfy { $0.contentHash?.utf8.count == 22 })
            try state.deleteSavedSearch(id: #require(state.savedSearches.first).id)
            try state.togglePin(id: id)
        }
        try await database.write { try $0.execute(sql: "UPDATE notes SET content_hash = NULL") }
        try state.permanentlyDeleteNote(id: id)
        let deletions = try #require(state.syncRepo).deletions()
        #expect(deletions.first?.token?.utf8.count == 22)
    }
}

private extension JSONEncoder {
    static var sorted: JSONEncoder {
        let encoder = JSONEncoder()
        encoder.outputFormatting = .sortedKeys
        return encoder
    }
}

/// What counts as a change, field by field: those of the bodies in docs/sealed-body-fixture.json.
struct BodyComparisonTests {

    private let record = NoteRecord.new(encryptedContent: "content", encryptedTags: "tags")

    private func difference(key: SymmetricKey? = key, _ change: (inout NoteRecord) throws -> Void) rethrows -> BodyComparison.Difference {
        var changed = record
        try change(&changed)
        return BodyComparison(key: key).difference(from: record, to: changed)
    }

    @Test func everyFieldOfABodyCounts() throws {
        let changes: [String: (inout NoteRecord) throws -> Void] = [
            "createdAt": { $0.createdAt = "2026-01-01T00:00:00Z" },
            "content": { $0.content = try ChangeVault.sealed("other") },
            "tags": { $0.tags = try ChangeVault.sealed("other") },
            "attachments": { $0.attachments = #"[{"id":"a","filename":"f","mimeType":"m","size":1,"data":"a"}]"# },
            "pinned": { $0.pinned.toggle() },
            "archived": { $0.archived.toggle() },
            "archivedAt": { $0.archivedAt = "2026-01-01T00:00:00Z" },
            "locked": { $0.locked.toggle() },
            "lockedAt": { $0.lockedAt = "2026-01-01T00:00:00Z" },
            "deletedAt": { $0.deletedAt = "2026-01-01T00:00:00Z" },
            "wordWrap": { $0.wordWrap.toggle() },
            "syntaxLanguage": { $0.syntaxLanguage = "swift" },
            "color": { $0.color = "red" },
            "extra": { $0.extra = try ChangeVault.sealed("other") },
        ]
        for (name, change) in changes { #expect(try difference(change) == .other, "\(name)") }
        #expect(difference { $0.deleted = true; $0.deletedAt = "2026-01-01T00:00:00Z" } == .binned)
        #expect(difference { $0.deleted = true; $0.pinned = true } == .other)
    }

    @Test func nothingElseDoes() {
        #expect(difference {
            $0.modifiedAt = "2026-01-01T00:00:00Z"
            $0.syncedAt = "2026-01-01T00:00:00Z"
            $0.version = 9
            $0.showPreview = true
            $0.contentHash = "hash"
            $0.parentHash = "hash"
            $0.hashChain = "[]"
            $0.syncHash = "hash"
            $0.needsSync = false
            $0.localDeletedAt = "2026-01-01T00:00:00Z"
            $0.fromInbox = true
            $0.onlyBinned = true
            $0.deletedElsewhere = true
            $0.color = ""
        } == .none)
    }

    private func compare(_ field: WritableKeyPath<NoteRecord, String>, _ was: String, _ now: String) -> BodyComparison.Difference {
        var before = record
        var after = record
        before[keyPath: field] = was
        after[keyPath: field] = now
        return BodyComparison(key: key).difference(from: before, to: after)
    }

    @Test func textIsComparedNotCiphertext() throws {
        func sealed(_ text: String) throws -> String { try ChangeVault.sealed(text) }
        #expect(try compare(\.content, sealed("one"), sealed("one")) == .none)
        #expect(try compare(\.tags, sealed(#"["a","b"]"#), sealed(#"["a","b"]"#)) == .none)
        #expect(try compare(\.tags, sealed(#"["a","b"]"#), sealed(#"["b","a"]"#)) == .other)
        #expect(try compare(\.tags, sealed(#"["a"]"#), sealed(#"["A"]"#)) == .other)
        #expect(compare(\.createdAt, "2026-01-01T00:00:00Z", "2026-01-01T00:00:00.000Z") == .none)

        #expect(try compare(\.content, "broken", sealed("one")) == .other, "what can't be read has changed")
        #expect(compare(\.content, "broken", "broken") == .none)

        func file(_ name: String, extra: String?, mimeType: String = "m", size: Int = 1, data: String = "a", thumbnail: String? = nil) throws -> String {
            var ref = AttachmentRef(id: "a", filename: try sealed(name), mimeType: mimeType, size: size, data: data)
            ref.extra = try extra.map(sealed)
            ref.thumbnailData = thumbnail
            return String(decoding: try JSONEncoder().encode([ref]), as: UTF8.self)
        }
        let one = try file("f", extra: "{}")
        #expect(try compare(\.attachments, one, file("f", extra: "{}", data: "b", thumbnail: "t")) == .none)
        for other in [try file("g", extra: "{}"), try file("f", extra: nil), try file("f", extra: "{}", mimeType: "n"),
                      try file("f", extra: "{}", size: 2)] {
            #expect(compare(\.attachments, one, other) == .other)
        }
    }
}

extension BodyComparisonTests {

    /// docs/sealed-body-fixture.json: text is never normalised.
    @Test func textIsItsBytes() throws {
        let composed = "caf\u{E9}", combining = "cafe\u{301}"
        #expect(composed == combining, "as Swift has it")
        func sealed(_ text: String) throws -> String { try ChangeVault.sealed(text) }
        func file(_ name: String = "f", id: String = "a", mimeType: String = "m", extra: String = "{}") throws -> String {
            let ref = AttachmentRef(id: id, filename: name, mimeType: mimeType, size: 1, data: "a", extra: try sealed(extra))
            return String(decoding: try JSONEncoder().encode([ref]), as: UTF8.self)
        }
        let name = try sealed("f")
        let fields: [(String, WritableKeyPath<NoteRecord, String>, (String) throws -> String)] = [
            ("content", \.content, sealed),
            ("tags", \.tags, { try sealed(#"["a","\#($0)"]"#) }),
            ("syntaxLanguage", \.syntaxLanguage, { $0 }),
            ("file name", \.attachments, { try file(sealed($0)) }),
            ("plaintext file name", \.attachments, { #"[{"id":"a","filename":"\#($0)","mimeType":"m","size":1,"data":"a"}]"# }),
            ("file id", \.attachments, { try file(name, id: $0) }),
            ("file type", \.attachments, { try file(name, mimeType: $0) }),
            ("file extra", \.attachments, { try file(name, extra: $0) }),
        ]
        for (field, path, make) in fields {
            #expect(try compare(path, make(composed), make(combining)) == .other, "\(field)")
            #expect(try compare(path, make(composed), make(composed)) == .none, "\(field)")
        }
        for path in [\NoteRecord.color, \.extra] {
            var before = record
            var after = record
            before[keyPath: path] = path == \.extra ? try sealed(composed) : composed
            after[keyPath: path] = path == \.extra ? try sealed(combining) : combining
            #expect(BodyComparison(key: key).difference(from: before, to: after) == .other)
        }

        func search(name: String = "n", query: String = "q", extra: String = "{}") throws -> SavedSearchRepository.SavedSearchRecord {
            .init(
                id: "s", name: try sealed(name), query: try sealed(query), displayOrder: 1, createdAt: "", modifiedAt: "",
                syncedAt: nil, deleted: false, deletedAt: nil, version: 1, needsSync: false, extra: try sealed(extra)
            )
        }
        for (was, now) in [
            (try search(name: composed), try search(name: combining)), (try search(query: composed), try search(query: combining)),
            (try search(extra: composed), try search(extra: combining)),
        ] {
            #expect(BodyComparison(key: key).difference(from: was, to: now) == .other)
        }
    }
}

/// That nothing writes a note or a search but `recordChange` and its like, and those listed
/// here, which make no change to one.
struct ChangeSitesTests {

    private static let app = URL(fileURLWithPath: #filePath)
        .deletingLastPathComponent().deletingLastPathComponent().appendingPathComponent("Jottery")

    private func sources() throws -> [(name: String, text: String)] {
        let files = try #require(FileManager.default.enumerator(at: Self.app, includingPropertiesForKeys: nil))
        return try files.compactMap { $0 as? URL }.filter { $0.pathExtension == "swift" }.map {
            ($0.lastPathComponent, try String(contentsOf: $0, encoding: .utf8))
        }
    }

    private func uses(of pattern: String, in text: String) throws -> [String] {
        let regex = try NSRegularExpression(pattern: pattern)
        return regex.matches(in: text, range: NSRange(text.startIndex..., in: text)).compactMap {
            Range($0.range, in: text).map { String(text[$0]) }
        }
    }

    /// Of these files, everything that writes a record of any kind, and why it's no change.
    private static let allowed: [String: [String]] = [
        // `noteAccepted`, which says what the server has
        "ChainedRecord.swift": ["UPDATE \\("],
        // The place itself
        "NoteRepository+Change.swift": [
            ".cancelDeletion(", ".cancelDeletion(", "after.update(db", "made.insert(db", "shown.update(db", "stampEdit(",
            "stampEdit(",
        ],
        "SavedSearchRepository+Change.swift": ["after.update(db", "made.insert(db"],
        // In order: marking for a push, updateRaw, a version of an edit that waited, deleting
        // for good, a server's deletion, that a push was accepted, encrypting file names,
        // a pulled note, settling a conflict, a backup
        "NoteRepository.swift": [
            "DELETE FROM notes", "UPDATE notes", "UPDATE notes", "UPDATE notes", "UPDATE notes", "UPDATE notes",
            "UPDATE notes", "UPDATE notes", "UPDATE notes", "UPDATE notes", "UPDATE notes", "deletion.save(db",
            "record.save(db", "record.save(db", "record.save(db", "record.update(db", "stampEdit(",
        ],
        // That a push was accepted, and a pulled search or one from a backup
        "SavedSearchRepository.swift": ["UPDATE saved_searches", "record.insert(db", "record.update(db"],
        // Upgrading the database
        "DatabaseManager.swift": ["UPDATE notes", "UPDATE notes", "UPDATE notes"],
        // Another key for the same text
        "VaultReKeyService.swift": ["UPDATE notes", "UPDATE saved_searches", "newMetadata.save(db"],
        // Dating the demo notes
        "DemoSeedService.swift": [".updateRaw("],
        // Accepted, refused and pulled items, and the conflicts that `settled` gives a token
        "SyncService.swift": [
            ".cancelDeletion(", ".cancelDeletion(", ".insertOrReplace(", ".insertOrReplace(", ".markNeedingSync(",
            ".markNeedingSync(", ".markSynced(", ".markSynced(", ".rewrite(", ".rewrite(", ".stampEdit(", ".stampEdit(",
        ],
        // A backup, on the chains that are here
        "JoinedRestore.swift": [
            ".save(db", "backedUp.insert(db", "deletion.delete(db", "held.insert(db", "placed.save(db", "version.insert(db",
        ],
        // Joined: what a sync stores of a note or a search, with the tokens that a server has
        "SealedArrivals.swift": [
            ".delete(db", "arrived.save(db", "DeletionRecord.deleteOne(db", "deletion.save(db", "id).save(db", "id).save(db",
            "nil).insert(db", "pushed.update(db", "rebased.update(db",
        ],
        // One notes what the account had and lost
        "SealedArrivals+Notes.swift": [
            ".cancelDeletion(", "UPDATE notes", "arrived.save(db", "held.update(db", "settled.update(db", "waiting.update(db",
        ],
        // Joining: what the account lacks is to go up, and what it has under the same token is settled
        "SealedArrivals+Joining.swift": [
            "UPDATE notes", "deletion.delete(db", "deletion.update(db", "note.update(db", "search.update(db",
        ],
        // Before it, every item gets the token that it goes by, and in it a mark for what the account has. One notes which
        // token of a conflict stood for two states
        "SyncRepository+Joining.swift": [
            "UPDATE \\(", "UPDATE \\(", "UPDATE \\(", "UPDATE notes", "UPDATE notes", "UPDATE notes", "UPDATE saved_searches",
        ],
        // The first marks a note that the server has lost, under the token that it has
        "SealedSync+Push.swift": [
            "UPDATE notes", "changed.update(db", "deletion.update(db", "held.save(db", "item.save(db", "note.update(db", "search.update(db",
        ],
        // What a move brought is forgotten with the account
        "SyncRepository+Sealed.swift": [
            "UPDATE notes", "UPDATE notes", "UPDATE saved_searches", "heldAt).save(db", "noteId).save(db", "own.update(db", "replaced.save(db",
        ],
        // Moving: a copy of a note under a new id, with its versions. Later states of it are changes like any others
        "SealedMove+Copies.swift": ["made.insert(db", "version.insert(db", "version.insert(db"],
        // Other tables
        "SyncRepository+Move.swift": ["item.insert(db"],
        "EncryptionRepository.swift": ["metadata.save(db"],
        "SettingsRepository.swift": ["settings.save(db"],
        "SyncRepository.swift": ["record.save(db"],
        "VaultFromBackup.swift": ["metadata.insert(db"],
        "VersionRepository.swift": [
            "record.insert(db", "record.insert(db", "version.delete(db", "version.insert(db", "version.insert(db", "version.insert(db",
        ],
    ]

    private static let writes: String = {
        // The two tables, or one that's named by a constant. A quote has a backslash before
        // it in an ordinary literal, and the database's name can come first
        let quote = "\\\\?[\"`\\[\\]]?"
        let tables = "\\s+(?:(?:\(quote)main\(quote)\\s*\\.\\s*)?\(quote)(?:notes|saved_searches)\\b|\\\\\\()"
        return [
            "(?i:\\bUPDATE(?:\\s+OR\\s+\\w+)?\(tables)", "\\b(?:INSERT|REPLACE)(?:\\s+OR\\s+\\w+)?\\s+INTO\(tables)",
            "\\bDELETE\\s+FROM\(tables))",
            // Every method of GRDB's that writes, given a database by any usual name
            "[\\w)]*\\.(?:insert|save|update|upsert|delete|perform)\\w*\\(\\s*(?:db|database|\\$0)\\b",
            "\\.(?:rewrite|updateRaw|insertOrReplace|markNeedingSync|markSynced|cancelDeletion)\\(",
            "(?<!func )\\.?\\bstampEdit\\(",
        ].joined(separator: "|")
    }()

    @Test func everyWayToWriteIsSeen() throws {
        for write in [
            "note.insert(db)", "note.insert($0)", "note.save($0)", "note.update($0)", "note.upsert($0)", "note.delete($0)",
            "note.updateChanges(db, from: old)", "note.updateChanges($0) {", "note.saveAndFetch(db)", "note.insertAndFetch($0)",
            "note.upsertAndFetch(db)", "note.updateAndFetch(db)", "note.updateChangesAndFetch(db)", "note.inserted(db)",
            "note.saved($0)", "note.upserted(db)", "NoteRecord.deleteOne(db, key: id)", "NoteRecord.deleteAll($0)",
            "request.updateAll(db, [])", "request.updateAndFetchAll(db)", "request.deleteAndFetchIds(db)",
            "note.insert(\n    db", "note.update(database)", "note.performSave(db)",
            "UPDATE notes SET", "UPDATE OR IGNORE notes", "UPDATE \"notes\"", "UPDATE\n    saved_searches", "update notes set",
            "INSERT INTO notes", "INSERT OR REPLACE INTO saved_searches", "REPLACE INTO notes", "DELETE FROM notes",
            "DELETE FROM `saved_searches`", "UPDATE \\(table) SET", "DELETE FROM \\(Self.databaseTableName)",
            "UPDATE \\\"notes\\\" SET", "INSERT INTO \\\"saved_searches\\\"", "UPDATE main.notes SET", "DELETE FROM main.saved_searches",
            "UPDATE \"main\".\"notes\"", "UPDATE \\\"main\\\".\\\"notes\\\"", "update Main . notes set",
        ] {
            #expect(try uses(of: Self.writes, in: write).count == 1, "\(write)")
        }
    }

    @Test func nothingElseWritesANoteOrASearch() throws {
        let sources = try sources()
        #expect(sources.count > 100)
        var found: [String: [String]] = [:]
        for (name, text) in sources {
            // Every set of what has been seen is named so
            let uses = try uses(of: Self.writes, in: text).filter { $0 != "seen.insert($0" }
            if !uses.isEmpty { found[name, default: []] += uses }
        }

        for name in Set(found.keys).union(Self.allowed.keys).sorted() {
            #expect(found[name, default: []].sorted() == Self.allowed[name, default: []].sorted(), "\(name)")
        }
    }

    /// Without the vault's key, an item from before hashes couldn't change. A backup's
    /// notes, `restore(records…`, come back in the state they had.
    @Test func everyChangeIsGivenTheKey() throws {
        let changes = "softDelete|restore|permanentlyDelete|togglePin|toggleLock|archive|unarchive|delete|reorder"
            + "|purgeOldDeletedNotes|createVersion|markNeedingSync"
        var count = 0
        for (name, text) in try sources() {
            for use in try uses(of: "[rR]epo\\??\\.(?:\(changes))\\((?!records)[^\\n]*", in: text) {
                count += 1
                #expect(use.contains("key:"), "\(name): \(use)")
            }
        }
        #expect(count > 10)
    }
}
