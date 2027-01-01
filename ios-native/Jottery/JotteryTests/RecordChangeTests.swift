import CryptoKit
import Foundation
import GRDB
import Testing

@testable import Jottery

private let key = ChangeVault.key
private let noteId = ChangeVault.noteId

/// What a change to a note or a saved search stores, on a device that hasn't joined a
/// sealed account. All of this is what released builds do, oddities included, and none of
/// it may change: today's sync goes by it.
struct UnjoinedChangeTests {

    /// Every column of the note, and its versions.
    @Test(arguments: Change.everyOne, ChangeVault.Start.allCases)
    func aChangeStoresWhatItAlwaysDid(change: Change, start: ChangeVault.Start) async throws {
        guard change.starts.contains(start) else { return }
        let vault = try ChangeVault(start)
        try await change.setUp(vault)
        var expected = try #require(try vault.note(asStored: noteId))

        try await change.run(vault)

        expected["modified_at"] = "new"
        expected["needs_sync"] = "1"
        switch change.unjoined {
        case .marked, .special: break
        case .binned: if start == .clean { expected["sync_hash"] = "own" }
        case .hashed:
            expected["content_hash"] = "new"
            switch start {
            case .clean:
                expected.merge(["parent_hash": "own", "hash_chain": "new,own,parent,older", "sync_hash": "own"]) { $1 }
            case .unsent:
                // What the server has takes the last place if the chain lacks it
                expected.merge(["parent_hash": "own", "hash_chain": "new,own,parent,accepted"]) { $1 }
            case .unhashed:
                expected["hash_chain"] = "new"
            }
        }
        expected.merge(change.fields) { $1 }
        #expect(try vault.note(asStored: noteId) == expected)
        try expectHashIsOfTheContents(of: noteId, in: vault, isNew: change.unjoined == .hashed)

        let number = expected["version"] == "1" ? 0 : 3
        #expect(try vault.storedVersions() == change.versions.map { version in
            let reason = version.replacingOccurrences(of: "OWN ", with: "")
            let state = start == .unhashed ? "-<-" : "own<parent"
            // An unsent state has no number of the server's
            return "\(start == .unsent ? "local" : "numbered") \(number) \(ChangeVault.modifiedAt) \(reason) \(state): before"
        })
        #expect(try vault.sync.deletions().isEmpty)
    }

    /// The hash is random only where tags are encrypted afresh.
    private func expectHashIsOfTheContents(of id: String, in vault: ChangeVault, isNew: Bool = true) throws {
        let note = try #require(try vault.notes.getRaw(id: id))
        guard isNew, try vault.note(id).tags.isEmpty else { return }
        #expect(note.contentHash == HashChainService.computeContentHash(
            encryptedContent: note.content, encryptedTags: [],
            attachmentIds: try JSONDecoder().decode([AttachmentRef].self, from: Data(note.attachments.utf8)).map(\.id).sorted(),
            pinned: note.pinned, archived: note.archived, locked: note.locked, syntaxLanguage: note.syntaxLanguage,
            wordWrap: note.wordWrap, showPreview: note.showPreview, color: note.color
        ))
    }

    /// The server's hash stays in a chain that has to be cut.
    @Test func aFullChainKeepsWhatTheServerHas() throws {
        let vault = try ChangeVault(.unsent)
        let chain = ["own"] + (1..<49).map { "h\($0)" } + ["accepted"]
        try vault.set("hash_chain = ?", [String(decoding: try JSONEncoder().encode(chain), as: UTF8.self)])

        try vault.edit { $0.content = "after" }

        let stored = try #require(try vault.notes.getRaw(id: noteId))
        let after = try JSONDecoder().decode([String].self, from: Data(try #require(stored.hashChain).utf8))
        #expect(after == [try #require(stored.contentHash)] + chain.prefix(48) + ["accepted"])
    }

    @Test func aWaitingEditThatMayBeOutOfDateGoesIntoHistoryOnly() throws {
        for (base, only) in [("another", false), ("own", true)] {
            let vault = try ChangeVault(.clean)
            let before = try vault.note(asStored: noteId)
            var edit = NoteEditorFields(note: try vault.note())
            edit.content = "waited"

            #expect(try vault.notes.saveWaitingEdit(
                edit, baseHash: base, heldAt: "2026-01-04T00:00:00.000Z", historyOnly: only, key: key) == .inHistory)

            #expect(try vault.note(asStored: noteId) == before)
            #expect(try vault.storedVersions() == ["local 3 2026-01-04T00:00:00.000Z pre-overwrite new<own: waited"])
        }
    }

    /// An empty hash is none, on either side: it says nothing about what the note holds.
    @Test(arguments: [false, true]) func aWaitingEditIsNotComparedByAnEmptyHash(joined: Bool) throws {
        for (before, now) in [("", ""), (nil, ""), ("", nil)] as [(String?, String?)] {
            for changed in [false, true] {
                let vault = try ChangeVault(.unhashed, joined: joined)
                try vault.set("content_hash = ?", [before])
                let base = try #require(try vault.notes.getRaw(id: noteId))
                var edit = NoteEditorFields(note: try vault.note())
                edit.content = "waited"
                try vault.set("content_hash = ?", [now])
                if changed { try vault.set("content = ?", [try ChangeVault.sealed("newer")]) }

                #expect(try vault.notes.saveWaitingEdit(
                    edit, baseHash: before, base: base, heldAt: "2026-01-04T00:00:00.000Z", historyOnly: false, key: key) == (changed ? .inHistory : .inNote))

                let what = Comment(rawValue: "\(before ?? "none"), \(now ?? "none"), changed: \(changed)")
                #expect(try vault.note().content == (changed ? "newer" : "waited"), what)
                #expect(try vault.storedVersions().map { $0.components(separatedBy: ": ").last }
                    == [changed ? "waited" : "before"], what)
            }
        }
    }

    // MARK: - New notes

    private func newNote(_ fields: [String: String]) -> [String: String] {
        [
            "created_at": "new", "modified_at": "new", "synced_at": "-", "content": "text", "tags": "", "attachments": "",
            "pinned": "0", "archived": "0", "archived_at": "-", "locked": "0", "locked_at": "-", "deleted": "0",
            "deleted_at": "-", "version": "0", "word_wrap": "1", "syntax_language": "markdown", "show_preview": "0",
            "color": "-", "content_hash": "new", "parent_hash": "-", "hash_chain": "new", "needs_sync": "1", "sync_hash": "-",
            "local_deleted_at": "-", "from_inbox": "0", "only_binned": "0", "deleted_elsewhere": "0", "extra": "-",
            "is_brought": "0", "lacked_token": "-", "lost_token": "-", "twofold_token": "-",
        ].merging(fields) { $1 }
    }

    private func expectNewNote(_ fields: [String: String] = [:], id: String? = nil, in vault: ChangeVault) throws {
        let id = try id ?? #require(try vault.otherNoteIds.first)
        var stored = try #require(try vault.note(asStored: id))
        stored["id"] = nil
        #expect(stored == newNote(fields))
        if fields["content_hash"] == nil { try expectHashIsOfTheContents(of: id, in: vault) }
    }

    @Test func aNewNoteHasAHash() throws {
        let vault = try ChangeVault(.clean)
        let id = try vault.notes.create(content: "text", tags: ["one"], syntaxLanguage: "calc", key: key).id
        try expectNewNote(["tags": "one", "syntax_language": "calc"], id: id, in: vault)
    }

    @Test func aNoteFromTheInboxHasAHash() throws {
        let vault = try ChangeVault(.clean)
        _ = try vault.notes.create(id: ChangeVault.otherId, content: "text", fromInbox: true, key: key)
        try expectNewNote(["from_inbox": "1"], id: ChangeVault.otherId, in: vault)
    }

    @Test func aDuplicateHasAHash() throws {
        let vault = try ChangeVault(.clean)
        try vault.set("color = 'red', word_wrap = 0, show_preview = 1, pinned = 1, syntax_language = 'swift'")
        let original = try vault.note()
        let id = try vault.notes.create(content: "text", copying: original, key: key).id
        try expectNewNote(
            ["color": "red", "word_wrap": "0", "show_preview": "1", "syntax_language": "swift"], id: id, in: vault)
    }

    @Test func aCombinedNoteHasAHash() throws {
        let vault = try ChangeVault(.clean)
        try vault.addFile()
        let id = try vault.notes.combine([try vault.note()], mergeTags: true, key: key)
        try expectNewNote(["content": "before", "attachments": "new:plan.txt"], id: id, in: vault)
    }

    private func exported(id: String, content: String = "text", archived: Bool = true) -> ExportService.ExportNote {
        ExportService.ExportNote(
            id: id, createdAt: "2026-01-04T00:00:00.000Z", modifiedAt: "2026-01-05T00:00:00.000Z", content: content,
            tags: [], attachments: [], pinned: true, archived: archived, locked: true, wordWrap: false,
            syntaxLanguage: "swift", showPreview: true, color: "blue"
        )
    }

    private func importing(
        _ note: ExportService.ExportNote, _ strategy: ImportService.Strategy, into vault: ChangeVault
    ) throws -> ImportService.ImportResult {
        try ImportService.importNotes(
            ExportService.ExportData(version: "1.0", exportDate: "2026-01-05T00:00:00.000Z", notes: [note]),
            strategy: strategy, noteRepo: vault.notes, attachmentRepo: vault.files, key: key
        )
    }

    private let importedFields = [
        "created_at": "2026-01-04T00:00:00.000Z", "modified_at": "2026-01-05T00:00:00.000Z", "content": "text",
        "pinned": "1", "archived": "1", "archived_at": "new", "locked": "1", "locked_at": "new", "word_wrap": "0",
        "syntax_language": "swift", "show_preview": "1", "color": "blue",
    ]

    @Test(arguments: ImportService.Strategy.allCases)
    func anImportedNoteHasAHash(strategy: ImportService.Strategy) throws {
        let vault = try ChangeVault(.clean)
        #expect(try importing(exported(id: ChangeVault.otherId), strategy, into: vault).imported == 1)
        try expectNewNote(importedFields, in: vault)
        #expect(try vault.storedVersions().isEmpty)
    }

    @Test(arguments: ChangeVault.Start.allCases)
    func anImportThatReplacesANoteGoesOnFromIt(start: ChangeVault.Start) throws {
        let vault = try ChangeVault(start)
        try vault.set("deleted_elsewhere = 1, from_inbox = 1")
        #expect(try importing(exported(id: noteId), .replace, into: vault).imported == 1)

        var fields = importedFields.merging(["version": "3"]) { $1 }
        switch start {
        case .clean: fields.merge(["parent_hash": "own", "hash_chain": "new,own,parent,older", "sync_hash": "own"]) { $1 }
        case .unsent: fields.merge(["parent_hash": "own", "hash_chain": "new,own,parent,accepted", "sync_hash": "accepted"]) { $1 }
        case .unhashed: break
        }
        try expectNewNote(fields, id: noteId, in: vault)
        let state = start == .unhashed ? "-<-" : "own<parent"
        let kind = start == .unsent ? "local" : "numbered"
        #expect(try vault.storedVersions() == ["\(kind) 3 \(ChangeVault.modifiedAt) pre-overwrite \(state): before"])
    }

    // MARK: - Deleting for good

    @Test(arguments: ChangeVault.Start.allCases, [false, true])
    func deletingForGoodQueuesADeletion(start: ChangeVault.Start, elsewhere: Bool) throws {
        let vault = try ChangeVault(start)
        try vault.addFile()
        try vault.write { try Change.oldVersion().insert($0) }
        try vault.set("deleted = 1, deleted_at = '2026-01-05T00:00:00.000Z', deleted_elsewhere = ?", [elsewhere])

        try vault.notes.permanentlyDelete(id: noteId, deletedAt: "2026-01-06T00:00:00.000Z", key: key)

        #expect(try vault.sync.deletions() == [
            DeletionRecord(kind: "note", id: noteId, deletedAt: "2026-01-06T00:00:00.000Z"),
        ])
        #expect(try vault.notes.allNoteIds().isEmpty)
        #expect(try vault.storedVersions().isEmpty)
        #expect(try vault.files.listBlobIds().isEmpty)
    }

    @Test(arguments: ChangeVault.Start.allCases)
    func thePurgeQueuesDeletionsAndLeavesWhatIsUnsent(start: ChangeVault.Start) throws {
        let vault = try ChangeVault(start)
        try vault.set("deleted = 1, deleted_at = '2026-01-05T00:00:00.000Z', local_deleted_at = '2026-01-05T00:00:00.000Z'")

        #expect(try vault.notes.purgeOldDeletedNotes(olderThan: 0) == (start == .unsent ? 0 : 1))

        let deletions = try vault.sync.deletions()
        #expect(deletions.map(\.id) == (start == .unsent ? [] : [noteId]))
        // A moment after the note's last change, or the server wouldn't take it
        for deletion in deletions {
            #expect(deletion == DeletionRecord(kind: "note", id: noteId, deletedAt: deletion.deletedAt))
            #expect(deletion.deletedAt > "2026-01-05T00:00:00.000Z" && deletion.deletedAt < "2026-01-05T00:00:00.010Z")
        }
    }

    /// As when a backup is restored: no server had it, and nothing says it's unsent.
    @Test func thePurgeTakesANoteNoServerHas() throws {
        let vault = try ChangeVault(.clean)
        try vault.set("deleted = 1, local_deleted_at = '2026-01-05T00:00:00.000Z', sync_hash = NULL, synced_at = NULL")
        #expect(try vault.notes.purgeOldDeletedNotes(olderThan: 0) == 1)
    }

    // MARK: - Settling a conflict

    @Test(arguments: ChangeVault.Start.allCases, [ConflictResolutionStrategy.keepLocal, .keepServer, .keepBoth, .keepBothDrawings])
    func settlingAConflictStoresWhatItAlwaysDid(start: ChangeVault.Start, strategy: ConflictResolutionStrategy) async throws {
        let vault = try ChangeVault(start)
        var expected = try #require(try vault.note(asStored: noteId))
        await vault.service.addPendingConflictForTesting(try ChangeVault.conflict())

        #expect(try await vault.service.resolveConflict(noteId: noteId, strategy: strategy))

        let isUnhashed = start == .unhashed
        let theirs = "numbered 7 2026-01-06T00:00:00.000Z pre-overwrite server<server-parent: theirs"
        let mine = "\(start == .unsent ? "local" : "numbered") 3 \(ChangeVault.modifiedAt) pre-overwrite "
            + (isUnhashed ? "-<-: before" : "own<parent: before")
        switch strategy {
        case .keepLocal:
            expected.merge([
                "modified_at": "new", "version": "8", "needs_sync": "1", "parent_hash": "server", "sync_hash": "server",
                "hash_chain": isUnhashed ? "server,server-parent" : "own,server,parent,older,server-parent",
            ]) { $1 }
            #expect(try vault.storedVersions() == [theirs])
        case .keepBothDrawings:
            let chain = switch start {
            case .clean: "new,server,own,parent,older,server-parent"
            case .unsent: "new,server,own,parent,accepted,server-parent"
            case .unhashed: "new,server,server-parent"
            }
            expected.merge([
                "modified_at": "new", "version": "8", "needs_sync": "1", "parent_hash": "server", "sync_hash": "server",
                "content_hash": "new",
                "hash_chain": chain,
            ]) { $1 }
            #expect(try vault.storedVersions() == [theirs])
        case .keepServer, .keepBoth:
            expected.merge([
                "synced_at": "new", "content": "theirs", "version": "7", "pinned": "1", "archived": "1",
                "archived_at": "2026-01-05T00:00:00.000Z", "locked": "1", "locked_at": "2026-01-04T00:00:00.000Z",
                "syntax_language": "plaintext", "word_wrap": "0", "show_preview": "1", "color": "red",
                "content_hash": "server", "parent_hash": "server-parent", "hash_chain": "server,server-parent",
                "sync_hash": "server", "needs_sync": "0",
            ]) { $1 }
            #expect(try vault.storedVersions() == (strategy == .keepBoth ? [] : [
                mine, "numbered 7 \(ChangeVault.modifiedAt) sync-conflict-resolved server<server-parent: theirs",
            ]))
        }
        #expect(try vault.note(asStored: noteId) == expected)
        #expect(await vault.service.pendingConflicts.isEmpty)
        #expect(try vault.otherNoteIds.count == (strategy == .keepBoth ? 1 : 0))
        if strategy == .keepBoth {
            // The next push gives it a hash
            try expectNewNote(["content": "before", "content_hash": "-", "hash_chain": "-"], in: vault)
        }
    }

    /// The note was deleted for good on this device while its conflict waited.
    @Test func keepingMineBringsBackANoteDeletedHere() async throws {
        let vault = try ChangeVault(.clean)
        await vault.service.addPendingConflictForTesting(try ChangeVault.conflict())
        try vault.notes.permanentlyDelete(id: noteId)

        #expect(try await vault.service.resolveConflict(noteId: noteId, strategy: .keepLocal))

        #expect(try vault.sync.deletions().isEmpty)
        try expectNewNote([
            "content": "before", "version": "8", "parent_hash": "server", "sync_hash": "server",
            "hash_chain": "new,server,server-parent",
        ], id: noteId, in: vault)
    }

    // MARK: - Saved searches

    @Test(arguments: SearchChange.everyOne, [ChangeVault.Start.clean, .unsent])
    func aChangeToASearchStoresWhatItAlwaysDid(change: SearchChange, start: ChangeVault.Start) throws {
        let vault = try ChangeVault(start)
        let before = try #require(try vault.storedSearch())

        try change.run(vault)

        #expect(try vault.storedSearch() == before.merging([
            "modified_at": "new", "needs_sync": "1", "version": "4",
        ]) { $1 }.merging(change.fields) { $1 })
        #expect(try vault.sync.deletions().isEmpty)
    }

    @Test func aSearchSavedAsItWasIsStoredAgain() throws {
        let vault = try ChangeVault(.clean)
        let before = try #require(try vault.storedSearch())
        try vault.searches.update(id: ChangeVault.searchId, name: "search 0", query: "#one", key: key)
        #expect(try vault.storedSearch() == before.merging(
            ["modified_at": "new", "needs_sync": "1", "version": "4"]) { $1 })
    }

    @Test func aNewSearchHasNoHash() throws {
        let vault = try ChangeVault(.clean)
        let id = try vault.searches.create(name: "new one", query: "dog", key: key).id
        #expect(try vault.storedSearch(id) == [
            "id": id, "name": "new one", "query": "dog", "display_order": "3", "created_at": "new", "modified_at": "new",
            "synced_at": "-", "deleted": "0", "deleted_at": "-", "version": "1", "needs_sync": "1", "content_hash": "-",
            "parent_hash": "-", "hash_chain": "-", "sync_hash": "-", "extra": "-", "is_brought": "0", "lacked_token": "-",
        ])
    }

    // MARK: - What isn't a change

    @Test(arguments: ChangeVault.Start.allCases)
    func markingANoteOnlyMarksIt(start: ChangeVault.Start) throws {
        let vault = try ChangeVault(start)
        let before = try #require(try vault.note(asStored: noteId))
        try vault.notes.markNeedingSync(ids: [noteId], key: key)
        #expect(try vault.note(asStored: noteId) == before.merging(["needs_sync": "1"]) { $1 })
    }

    /// It goes up all the same, as the server's copy has to be replaced.
    @Test func encryptingAPlaintextFilenameMarksTheNote() throws {
        let vault = try ChangeVault(.clean)
        let ref = AttachmentRef(
            id: ChangeVault.fileId, filename: "plan.txt", mimeType: "text/plain", size: 4, data: ChangeVault.fileId)
        try vault.set("attachments = ?", [String(decoding: try JSONEncoder().encode([ref]), as: UTF8.self)])
        let before = try #require(try vault.note(asStored: noteId))

        #expect(try vault.notes.encryptPlaintextAttachmentFilenames(key: key) == 1)

        #expect(try vault.note(asStored: noteId) == before.merging(["needs_sync": "1"]) { $1 })
        #expect(try vault.notes.getRaw(id: noteId)?.attachments.contains("plan.txt") == false)
    }
}
