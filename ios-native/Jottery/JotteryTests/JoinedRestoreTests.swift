import CryptoKit
import Foundation
import GRDB
import Testing

@testable import Jottery

/// A backup restored on a device that has joined a sealed account. The backup's word that a
/// server had an item is no proof, and what is here, or was deleted here, has a chain of its own.
struct JoinedRestoreTests {
    private let key = SealedDevice.key

    /// `note` as a backup of another time could have it.
    private func backup(
        _ id: String, _ text: String, chain: [String], at date: String = "2030-01-01T00:00:00.000Z",
        on device: SealedDevice, _ change: (inout NoteRecord) -> Void = { _ in }
    ) throws -> NoteRecord {
        var note = try device.record(id, text, chain: chain)
        note.modifiedAt = date
        change(&note)
        return note
    }

    private func token(_ id: String, _ device: SealedDevice) throws -> String {
        try #require(try device.stored(id)?.contentHash)
    }

    // MARK: - Over a deletion

    @Test(arguments: [true, false])
    func aNoteThatWasDeletedHereComesBackEverywhere(isSent: Bool) async throws {
        let device = try SealedDevice()
        let id = try device.note("text")
        try await device.synced()
        let other = try device.another()
        try await other.synced()
        let backup = try #require(try device.stored(id))
        try device.notes.permanentlyDelete(id: id, key: key)
        if isSent { try await device.synced() }

        #expect(try device.notes.restore([backup], key: key).restored == 1)
        #expect(try device.deletion(id) == nil && token(id, device) != backup.contentHash)
        try await device.synced()
        try await other.synced()
        #expect(try device.textOnServer(id) == "text" && device.stored(id)?.needsSync == false && other.text(id) == "text")
    }

    /// Another device has deleted it since the backup, and this one had held it in the bin then.
    @Test func whatWasHeldInTheBinIsNotSent() async throws {
        let device = try SealedDevice()
        let id = try device.note("text")
        try await device.synced()
        try device.plantDeletion(id, chain: [SyncKeys.newToken(), token(id, device)])
        try await device.synced()
        let backup = try #require(try device.stored(id))
        #expect(backup.deletedElsewhere)
        let fresh = try device.another()
        #expect(try fresh.notes.restore([backup], key: key).restored == 1)
        try await fresh.synced()
        #expect(try fresh.text(id) == "bin: text" && fresh.stored(id)?.deletedElsewhere == true)
        #expect(try fresh.textOnServer(id) == "deleted")
    }

    // MARK: - Over a note

    /// What it replaces goes into history, and no conflict comes of it.
    @Test func anOlderNoteIsReplaced() async throws {
        let device = try SealedDevice()
        let id = try device.note("here")
        try await device.synced()
        try device.edit(id, "unsent")
        let backup = try backup(id, "from the backup", chain: [SyncKeys.newToken()], on: device)
        #expect(try device.notes.restore([backup], key: key).restored == 1)
        #expect(try device.historyTexts(id).contains("unsent"))
        #expect(try await device.synced().conflictNoteIds.isEmpty)
        #expect(try device.textOnServer(id) == "from the backup" && device.stored(id)?.needsSync == false)
    }

    @Test func aNewerNoteStays() async throws {
        let device = try SealedDevice()
        let id = try device.note("here")
        try await device.synced()
        let backup = try backup(id, "old", chain: [SyncKeys.newToken()], at: "2020-01-01T00:00:00.000Z", on: device)
        #expect(try device.notes.restore([backup], key: key).keptNewer == 1)
        #expect(try device.text(id) == "here" && device.stored(id)?.needsSync == false)
        #expect(try await device.pushed { try await device.synced() } == [])
    }

    /// Another device's backup can hold what that device only sends later. This one knows the state
    /// then, but the user chooses between two sides, and hasn't seen that one. If both are the same by then, there is
    /// nothing to choose.
    @Test(arguments: [false, true])
    func aRestoreOverAConflictDoesNotHideWhatTheServerHasNext(isDeletion: Bool) async throws {
        let device = try SealedDevice()
        let id = try device.note("first")
        try await device.synced()
        let (first, second, third) = (try token(id, device), SyncKeys.newToken(), SyncKeys.newToken())
        try device.edit(id, "mine")
        try device.plant(id, "theirs", chain: [second, first])
        try await device.synced()
        #expect(try device.conflict(id)?.serverContent == "theirs")

        let chain = isDeletion ? [SyncKeys.newToken(), third, second, first] : [third, second, first]
        #expect(try device.notes.restore([backup(id, "theirs next", chain: chain, on: device)], key: key).restored == 1)
        if isDeletion {
            try device.plantDeletion(id, chain: [third, second, first])
        } else {
            try device.plant(id, "theirs next", chain: [third, second, first])
        }
        #expect(try await device.synced().conflictNoteIds == (isDeletion ? [id] : []))
        if isDeletion {
            let shown = try #require(try device.conflict(id))
            #expect(shown.serverContentHash == third && shown.serverDeletedForGoodAt != nil)
            #expect(try await device.service.resolveConflict(noteId: id, strategy: .keepServer, shown: shown))
        }
        #expect(try token(id, device) == third && device.stored(id)?.needsSync == false && device.conflict(id) == nil)
        #expect(try device.historyTexts(id).contains("mine"))
        #expect(try await device.pushed { try await device.synced() }.allSatisfy { $0.hasPrefix("version") })
    }

    /// The backup is of a state after the one here: nobody's work is replaced.
    @Test func aLaterStateOfTheSameNoteKeepsItsToken() async throws {
        let device = try SealedDevice()
        let id = try device.note("first")
        try await device.synced()
        let (own, later, count) = (try token(id, device), SyncKeys.newToken(), try device.history(id).count)
        #expect(try device.notes.restore([backup(id, "later", chain: [later, own], on: device)], key: key).restored == 1)
        #expect(try token(id, device) == later && device.stored(id)?.syncHash == own && device.history(id).count == count)
        try await device.synced()
        #expect(try device.textOnServer(id) == "later")
    }

    /// An export or another client's backup can have the same note under a token of its own. As a
    /// change it would only go up again, on every device that restores it.
    @Test(arguments: [false, true])
    func aRestoreOfTheSameContentsChangesNothing(isLater: Bool) async throws {
        let device = try SealedDevice()
        let (id, search) = (try device.note("text", tags: ["one"]), try device.search("search"))
        try await device.synced()
        let chain = try [SyncKeys.newToken()] + (isLater ? [token(id, device)] : [])
        var (backup, own) = (try #require(try device.stored(id)), try #require(try device.storedSearch(search)))
        (backup.contentHash, backup.hashChain) = (chain[0], try NoteRecord.encoded(chain))
        (backup.content, backup.modifiedAt) = (try ChangeVault.sealed("text"), "2030-01-01T00:00:00.000Z")
        (own.name, own.modifiedAt) = (try ChangeVault.sealed("search"), "2030-01-01T00:00:00.000Z")
        (own.contentHash, own.hashChain) = (SyncKeys.newToken(), nil)

        let before = try device.everything()
        #expect(try device.notes.restore([backup], key: key).restored == 0)
        try device.searches.restore(own, key: key)
        #expect(try device.everything() == before)
        #expect(try await device.pushed { try await device.synced() } == [])
    }

    /// Before sealed sync a pin changed no hash. Two bodies can't go under one token.
    @Test func theSameTokenWithAnotherPin() async throws {
        let device = try SealedDevice()
        let id = try device.note("text")
        try await device.synced()
        let own = try token(id, device)
        #expect(try device.notes.restore([backup(id, "text", chain: [own], on: device) { $0.pinned = true }], key: key).restored == 1)
        #expect(try token(id, device) != own)
        try await device.synced()
        guard case .note(let body) = try device.onServer("note", id) else { Issue.record("no note"); return }
        #expect(body.pinned)
        #expect(try device.notes.restore([try #require(try device.stored(id))], key: key).restored == 0)
    }

    // MARK: - On a new device

    /// The backup says of each that a server had it.
    @Test func whatTheServerHasDecides() async throws {
        let device = try SealedDevice()
        let names = ["lacking", "edited", "deleted", "same"]
        let ids = try names.map { try device.note($0) }
        try await device.synced()
        let backups = try ids.map { try #require(try device.stored($0)) }
        #expect(backups.allSatisfy { !$0.needsSync && $0.syncHash == $0.contentHash })
        device.server.vault(of: device.account) { vault in
            vault.items = vault.items.filter { $0.value.item.id != ids[0] && $0.value.item.noteId != ids[0] }
        }
        try device.plant(ids[1], "newer", chain: [SyncKeys.newToken(), backups[1].contentHash!])
        try device.plantDeletion(ids[2], chain: [SyncKeys.newToken(), backups[2].contentHash!])

        let fresh = try device.another()
        #expect(try fresh.notes.restore(backups, key: key).restored == 4)
        // Which server had them, the backup can't say
        #expect(try ids.allSatisfy { try fresh.stored($0).map { $0.syncHash == nil && $0.needsSync } == true })
        let outcome = try await fresh.synced()
        #expect(outcome.conflictNoteIds.isEmpty)
        #expect(try ids.map { try fresh.text($0) } == ["lacking", "newer", "bin: deleted", "same"])
        #expect(try ids.map { try fresh.textOnServer($0) } == ["lacking", "newer", "deleted", "same"])
        #expect(try await fresh.pushed { try await fresh.synced() } == [])
    }

    /// The backup calls it settled, but this account's server never had it, so it hasn't lost it either.
    @Test(arguments: [false, true])
    func aRestoredStateNoServerIsKnownToHaveHadIsNotCalledLost(isDeletion: Bool) async throws {
        let device = try SealedDevice()
        let id = UUID().uuidString.lowercased()
        let backup = try backup(id, "never sent", chain: [SyncKeys.newToken()], on: device)
        if isDeletion {
            try device.plantDeletion(id, chain: [SyncKeys.newToken()])
        } else {
            try device.plant(id, "theirs", chain: [SyncKeys.newToken()])
        }
        #expect(try device.notes.restore([backup], key: key).restored == 1)
        let outcome = try await device.synced()
        #expect(outcome.lostByServer.isEmpty && (isDeletion || outcome.conflictNoteIds == [id]))
        #expect(try device.text(id) == (isDeletion ? "bin: never sent" : "never sent"))
    }

    /// The same of one that was held in the bin for another device's deletion, which nobody sends. The backup brings the
    /// time of a sync with it, and that was with another server.
    @Test("The server is blamed for a note that only a backup knew", arguments: [false, true])
    func aRestoredNoteThatWasHeldIsNotCalledLost(isDeletion: Bool) async throws {
        let device = try SealedDevice()
        let id = UUID().uuidString.lowercased()
        let backup = try backup(id, "held", chain: [SyncKeys.newToken()], on: device) { note in
            (note.deleted, note.deletedAt, note.deletedElsewhere) = (true, note.modifiedAt, true)
            (note.needsSync, note.syncHash, note.syncedAt) = (false, note.contentHash, note.modifiedAt)
        }
        #expect(try device.notes.restore([backup], key: key).restored == 1)
        if isDeletion {
            try device.plantDeletion(id, chain: [SyncKeys.newToken()])
        } else {
            try device.plant(id, "theirs", chain: [SyncKeys.newToken()])
        }
        let outcome = try await device.synced()
        #expect(outcome.lostByServer.isEmpty && outcome.conflictNoteIds.isEmpty)
        #expect(try device.text(id) == (isDeletion ? "bin: held" : "theirs"))
    }

    /// The backup is from between two changes, as if the device had never been away: a note with
    /// one unsent that another device has changed too.
    @Test func whatWasUnsentIsAskedAbout() async throws {
        let device = try SealedDevice()
        let id = try device.note("text")
        try await device.synced()
        try device.notes.softDelete(id: id, key: key)
        var backup = try #require(try device.stored(id))
        #expect(backup.onlyBinned && backup.needsSync)
        backup.localDeletedAt = nil
        try device.plant(id, "theirs", chain: [SyncKeys.newToken(), try #require(backup.syncHash)])
        let fresh = try device.another()
        _ = try fresh.notes.restore([backup], unsent: [id], key: key)
        #expect(try await fresh.synced().conflictNoteIds == [id])
        #expect(try fresh.text(id) == "bin: text" && fresh.conflict(id)?.serverContent == "theirs")
    }

    // MARK: - Versions and searches

    /// The note went on being one that a server has had, so its change is still an edit in a vault
    /// that joins later, and the server isn't said to have lost it.
    @Test func whatAnImportPutOverANoteWasUnsentToo() async throws {
        let device = try SealedDevice()
        let id = try device.note("text")
        try await device.synced()
        let other = try device.another()
        try await other.synced()
        var imported = try device.record(id, "imported", chain: [SyncKeys.newToken()])
        (imported.contentHash, imported.parentHash, imported.hashChain, imported.syncHash) = (nil, nil, nil, nil)
        (imported.needsSync, imported.syncedAt) = (true, nil)
        try device.notes.recordImport(imported, key: key)
        try other.edit(id, "theirs")
        try await other.synced()

        let backup = try #require(try device.stored(id))
        #expect(backup.needsSync)
        let fresh = try SealedDevice(on: device.server, as: device.account, joined: false)
        _ = try fresh.notes.restore([backup], unsent: [id], key: key)
        try fresh.join()
        let outcome = try await fresh.synced()
        #expect(outcome.lostByServer.isEmpty)
        #expect(try fresh.text(id) == "imported" && fresh.conflict(id)?.serverContent == "theirs")
    }

    /// A backup gives each version of a note a number that no other has. The account's own for it comes
    /// back with it, or the two would differ for good.
    @Test func aRestoredVersionGetsTheAccountsNumber() async throws {
        let device = try SealedDevice()
        let id = try device.note("text")
        try await device.synced()
        let keys = [UUID().uuidString.lowercased(), UUID().uuidString.lowercased()]
        for key in keys { try device.plant(version: key, key: key, of: id) }
        try await device.synced()
        func numbers(_ device: SealedDevice) throws -> [String: Int] {
            Dictionary(uniqueKeysWithValues: try device.history(id).map { ($0.versionKey, $0.version) })
        }
        let fresh = try device.another()
        #expect(try fresh.notes.restore([#require(try device.stored(id))], key: key).restored == 1)
        for (index, version) in try device.history(id).enumerated() {
            var renumbered = version
            (renumbered.version, renumbered.sent) = (40 + index, false)
            try fresh.versions.restore(renumbered, key: key)
        }
        #expect(try numbers(fresh) != numbers(device))
        try await fresh.synced()
        #expect(try numbers(fresh) == numbers(device) && fresh.history(id).allSatisfy(\.sent))
        #expect(try await fresh.pushed { try await fresh.synced() } == [])
    }

    @Test func aVersionWhoseIdIsTakenIsStoredUnderAnother() async throws {
        let device = try SealedDevice()
        let id = try device.note("text")
        try await device.synced()
        let held = try #require(try device.history(id).first)
        var backedUp = held
        (backedUp.content, backedUp.contentHash, backedUp.createdAt) =
            (try ChangeVault.sealed("another state"), SyncKeys.newToken(), "2026-01-01T00:00:00.000Z")
        for _ in 0..<2 { try device.versions.insertIfAbsent(backedUp) }
        try device.versions.insertIfAbsent(held)
        #expect(try device.historyTexts(id).sorted() == ["another state", "text"])
        try await device.synced()
        #expect(try device.history(id).allSatisfy(\.sent))
    }

    @Test func searchesFollowTheSameRules() async throws {
        let device = try SealedDevice()
        let (binned, gone) = (try device.search("binned"), try device.search("gone"))
        let (older, newer) = (try device.search("older"), try device.search("newer"))
        try await device.synced()
        var backups = try [binned, gone, older, newer].map { try #require(try device.storedSearch($0)) }
        for (index, name) in ["binned", "gone", "restored", "stale"].enumerated() {
            backups[index].name = try ChangeVault.sealed(name)
        }
        (backups[2].modifiedAt, backups[3].modifiedAt) = ("2030-01-01T00:00:00.000Z", "2020-01-01T00:00:00.000Z")
        (backups[2].contentHash, backups[2].hashChain) = (SyncKeys.newToken(), nil)
        // Here a search is deleted by a change like any other. Another client can delete one for good
        _ = try device.searches.delete(id: binned, key: key)
        try device.plantDeletion(gone, kind: "search", chain: [SyncKeys.newToken(), try #require(backups[1].contentHash)])
        try await device.synced()
        #expect(try device.storedSearch(gone) == nil && device.deletion(gone, kind: "search") != nil)

        for backup in backups { try device.searches.restore(backup, key: key) }
        try await device.synced()
        let other = try device.another()
        try await other.synced()
        #expect(try [gone, older, newer].map { try other.searchName($0) } == ["gone", "restored", "newer"])
        // The deletion is the later change
        #expect(try other.storedSearch(binned)?.deleted == true)
        #expect(try device.deletion(gone, kind: "search") == nil)
    }

    // MARK: - Files

    /// A note that is newer here stays, and the backup's files with it that it no longer has aren't kept.
    @Test func onlyTheFilesThatSomethingStillHasAreRestored() async throws {
        let device = try SealedDevice()
        let (outdated, wanted) = (try device.file("outdated"), try device.file("wanted"))
        let (changed, deleted) = (try device.note("changed", files: [outdated]), try device.note("deleted", files: [wanted]))
        let backup = FileManager.default.temporaryDirectory.appendingPathComponent("jottery-joined-restore-\(UUID().uuidString)")
        defer { try? FileManager.default.removeItem(at: backup) }
        // Names no key, so the vault's own is used
        let vault = EncryptionRepository(db: device.db)
        try vault.store(EncryptionMetadata(salt: "", iterations: 0, createdAt: "2026-01-01T00:00:00.000Z", algorithm: "AES-256-GCM"))
        try BackupService.writeBackup(
            to: backup, noteRepo: device.notes, attachmentRepo: device.files, savedSearchRepo: device.searches,
            encryptionRepo: vault, key: key
        )
        try device.notes.removeAttachment(noteId: changed, attachmentId: outdated.id, key: key)
        try device.write { try $0.execute(sql: "UPDATE notes SET modified_at = '2030-01-01T00:00:00.000Z' WHERE id = ?", arguments: [changed]) }
        try device.notes.permanentlyDelete(id: deleted)
        #expect(try device.fileText(outdated) == nil && device.fileText(wanted) == nil)

        let result = try BackupService.restoreBackup(
            from: backup, password: "", noteRepo: device.notes, versionRepo: device.versions, attachmentRepo: device.files,
            savedSearchRepo: device.searches, currentKey: key
        )
        #expect(result.keptNewer == 1 && result.notes == 1 && result.skipped == 0)
        #expect(try device.fileText(wanted) == "wanted")
        #expect(try device.fileText(outdated) == nil)
    }

    // MARK: - Not joined

    @Test func aDeviceThatHasNotJoinedRestoresAsBefore() throws {
        let device = try SealedDevice(joined: false)
        let id = UUID().uuidString.lowercased()
        let backup = try backup(id, "text", chain: ["hash", "before"], on: device)
        #expect(try device.notes.restore([backup], key: key).restored == 1)
        let stored = try #require(try device.stored(id))
        #expect(stored.contentHash == "hash" && stored.syncHash == "hash" && !stored.needsSync)
    }

    /// Two devices can go on from the same number, each by itself. The backup's version is no less a
    /// text of this note for it.
    @Test func aVersionWhoseNumberIsTakenIsStoredBeforeJoiningToo() throws {
        let device = try SealedDevice(joined: false)
        let id = try device.note("here")
        try device.notes.markSynced(id: id, syncedAt: "2026-05-01T10:00:00.000Z", serverVersion: 3)
        try device.versions.createVersion(from: #require(try device.stored(id)), reason: "sync")
        let held = try #require(try device.history(id).first)
        #expect(held.versionKey == "\(id):3")
        var backedUp = held
        (backedUp.content, backedUp.contentHash, backedUp.createdAt) =
            (try ChangeVault.sealed("another state"), "another", "2026-01-01T00:00:00.000Z")
        for _ in 0..<2 { try device.versions.restore(backedUp, key: key) }
        try device.versions.restore(held, key: key)
        #expect(try device.historyTexts(id) == ["another state", "here"])
        // Today's sync knows a version by its number, so this one waits
        #expect(try device.versions.getVersionsToPush(noteId: id).map(\.versionKey) == [held.versionKey])
        #expect(try device.history(id).allSatisfy { !$0.isDeviceLocal })
    }

    /// An edit made here that no server has seen is nowhere else.
    @Test func aRestoreKeepsTheUnsentTextThatItReplaces() throws {
        let device = try SealedDevice(joined: false)
        let id = try device.note("here")
        try device.notes.markSynced(id: id, syncedAt: "2026-05-01T10:00:00.000Z")
        try device.edit(id, "unsent")
        let backup = try backup(id, "from the backup", chain: ["hash"], on: device)
        #expect(try device.notes.restore([backup], key: key).restored == 1)
        #expect(try device.text(id) == "from the backup")
        #expect(try device.historyTexts(id) == ["here", "unsent"])
        #expect(try device.history(id).last.map { $0.isDeviceLocal && $0.reason == "pre-overwrite" } == true)
        #expect(try device.notes.restore([backup], key: key).keptNewer == 1)
        #expect(try device.history(id).count == 2)
    }

    @Test(arguments: [true, false])
    func whatIsInHistoryAlreadyIsNotKeptTwice(isLocal: Bool) throws {
        let device = try SealedDevice(joined: false)
        let id = try device.note("here")
        if !isLocal { try device.notes.markSynced(id: id, syncedAt: "2026-05-01T10:00:00.000Z") }
        try device.versions.createVersion(from: #require(try device.stored(id)), reason: "sync")
        #expect(try device.history(id).map(\.isDeviceLocal) == [isLocal])
        #expect(try device.notes.restore([backup(id, "from the backup", chain: ["hash"], on: device)], key: key).restored == 1)
        #expect(try device.text(id) == "from the backup" && device.historyTexts(id) == ["here"])
    }

    /// Web clients of old put a version back without moving the hash on, and the server stored that.
    @Test func anotherTextUnderAHashThatIsInHistoryIsKeptToo() throws {
        let device = try SealedDevice(joined: false)
        let id = try device.note("first")
        try device.notes.markSynced(id: id, syncedAt: "2026-05-01T10:00:00.000Z")
        var note = try #require(try device.stored(id))
        try device.versions.createVersion(from: note, reason: "sync")
        note.content = try ChangeVault.sealed("put back")
        try device.notes.insertOrReplace(note)
        #expect(try device.notes.restore([backup(id, "from the backup", chain: ["hash"], on: device)], key: key).restored == 1)
        #expect(try device.historyTexts(id).sorted() == ["first", "put back"])
    }

    /// So is another colour, which history shows.
    @Test func anotherColourOfTheSameTextIsKept() throws {
        let device = try SealedDevice(joined: false)
        let id = try device.note("here")
        var note = try #require(try device.stored(id))
        try device.versions.createVersion(from: note, reason: "sync")
        note.color = "red"
        try device.notes.insertOrReplace(note)
        #expect(try device.notes.restore([backup(id, "from the backup", chain: ["hash"], on: device)], key: key).restored == 1)
        #expect(Set(try device.history(id).map(\.color)) == [nil, "red"])
    }

    @Test func aNoteThatStaysGetsNoVersion() throws {
        let device = try SealedDevice(joined: false)
        let id = try device.note("here")
        let old = try backup(id, "old", chain: ["hash"], at: "2020-01-01T00:00:00.000Z", on: device)
        #expect(try device.notes.restore([old], key: key).keptNewer == 1)
        #expect(try device.text(id) == "here" && device.history(id).isEmpty)
    }

    /// It has nothing to keep, and a version that can't be read would stop a change of the key.
    @Test func aDamagedNoteIsReplacedWithNoVersion() throws {
        let device = try SealedDevice(joined: false)
        let id = try device.note("here")
        var note = try #require(try device.stored(id))
        note.content = "damaged"
        try device.notes.insertOrReplace(note)
        #expect(try device.notes.restore([backup(id, "from the backup", chain: ["hash"], on: device)], key: key).restored == 1)
        #expect(try device.text(id) == "from the backup" && device.history(id).isEmpty)
    }

    enum Damage: CaseIterable { case none, filename, attachmentExtra, extra, list }

    /// The text can still be read, and is kept, but with no part that no key opens: the change of
    /// key would stop at the version, long after the damaged note itself was replaced.
    @Test(arguments: Damage.allCases)
    func whatARestoreKeepsNeverStopsAChangeOfTheKey(damage: Damage) throws {
        let device = try SealedDevice(joined: false)
        let foreign = try TestCiphertext.foreign()
        let known = try ExtraFields.seal(["reminder": .string("tomorrow")], key: key)
        func file(_ name: String) throws -> AttachmentRef {
            let id = UUID().uuidString.lowercased()
            let filename = try CryptoService.serializeEncryptedJSON(CryptoService.encryptText(name, key: key))
            return AttachmentRef(id: id, filename: filename, mimeType: "text/plain", size: 1, data: id, thumbnailData: nil, extra: known)
        }
        let whole = try file("whole.txt")
        var damaged = try file("damaged.txt")
        if damage == .filename { damaged.filename = foreign }
        if damage == .attachmentExtra { damaged.extra = foreign }

        let id = try device.note("here")
        var note = try #require(try device.stored(id))
        note.attachments = damage == .list ? "damaged" : String(decoding: try JSONEncoder().encode([whole, damaged]), as: UTF8.self)
        note.extra = damage == .extra ? foreign : known
        try device.notes.insertOrReplace(note)

        #expect(try device.notes.restore([backup(id, "from the backup", chain: ["hash"], on: device)], key: key).restored == 1)

        #expect(try device.historyTexts(id) == ["here"])
        let kept = try #require(try device.history(id).first)
        #expect(kept.extra == (damage == .extra ? nil : known))
        let files = SyncService.decodeAttachments(kept.attachments)
        let expected: [String: String?] = switch damage {
        case .none, .extra: [whole.id: known, damaged.id: known]
        case .attachmentExtra: [whole.id: known, damaged.id: nil]
        case .filename: [whole.id: known]
        case .list: [:]
        }
        #expect(Dictionary(uniqueKeysWithValues: files.map { ($0.id, $0.extra) }) == expected)

        try VaultReKeyService.reKey(
            database: device.db, from: key, to: SymmetricKey(size: .bits256),
            newMetadata: EncryptionMetadata(salt: "", iterations: 0, createdAt: "2026-01-01T00:00:00.000Z", algorithm: "AES-256-GCM")
        )
    }

    /// Clients of old left out what they didn't know. That mustn't take the place of what says it.
    @Test(arguments: [true, false], [true, false])
    func aVersionThatSaysLessTakesNoPlace(lacksType: Bool, isInBackup: Bool) throws {
        let device = try SealedDevice(joined: false)
        let id = try device.note("here")
        try device.notes.markSynced(id: id, syncedAt: "2026-05-01T10:00:00.000Z")
        var note = try #require(try device.stored(id))
        (note.syntaxLanguage, note.wordWrap) = ("python", false)
        try device.notes.insertOrReplace(note)
        var poorer = NoteVersionRecord.from(note, reason: "sync")
        if lacksType { poorer.syntaxLanguage = nil } else { poorer.wordWrap = nil }

        if !isInBackup { try device.write { try poorer.insert($0) } }
        #expect(try device.notes.restore([backup(id, "from the backup", chain: ["hash"], on: device)], key: key).restored == 1)
        if isInBackup { try device.versions.restore(poorer, key: key) }

        let history = try device.history(id)
        #expect(history.contains { $0.syntaxLanguage == "python" && $0.wordWrap == false })
        #expect(history.contains { $0.versionKey == poorer.versionKey })
    }
}
