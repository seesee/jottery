import Foundation
import GRDB
import os
import Testing

@testable import Jottery

/// What goes up only because the account lacks it, or has an older state of it. Nobody here has changed that,
/// so what another device has done comes before it, as with an item that the account has.
@Suite(.lettingGo)
struct SealedLackingTests {
    private static let (zero, one, gone) = (SealedDevice.hash("zero"), SealedDevice.hash("one"), SealedDevice.hash("gone"))
    /// Two notes, and a search.
    private static let (first, second) = ("11111111-1111-4111-8111-111111111111", "22222222-2222-4222-8222-222222222222")

    /// Joined, but for what was to go up.
    private static func lacking(
        _ make: (SealedDevice) throws -> Void = { try $0.old("one", id: first); try $0.old("two", id: second) }
    ) async throws -> (device: SealedDevice, search: String, token: String) {
        let device = try SealedDevice.before()
        try make(device)
        let search = try device.search("search")
        try device.write { try $0.execute(sql: "UPDATE saved_searches SET needs_sync = 0, synced_at = modified_at") }
        try await joinsButForThePush(device)
        return (device, search, try #require(try device.storedSearch(search)?.contentHash))
    }

    private static func joinsButForThePush(_ device: SealedDevice) async throws {
        try await withoutPush(device) {
            guard case .joined(let outcome, _) = await device.service.join(password: SealedDevice.password) else {
                Issue.record("only the upload failed")
                return
            }
            #expect(outcome.stop == .serverFault)
        }
        #expect(try !device.isComparing())
    }

    private static func withoutPush(_ device: SealedDevice, _ work: () async throws -> Void) async rethrows {
        device.server.change { $0.before = { $0.name == "v2/sync/push" ? .status(500) : nil } }
        try await work()
        device.server.change { $0.before = { _ in nil } }
    }

    private static func rename(_ id: String, _ name: String, on device: SealedDevice) throws {
        try device.searches.update(id: id, name: name, query: "#q", key: SealedDevice.key)
    }

    // MARK: - Another device's state

    /// On top of this one's, or of another altogether.
    @Test func anothersStateIsTakenAndNobodyIsAsked() async throws {
        let (device, search, _) = try await Self.lacking()
        try device.plant(Self.first, "their one", chain: [SyncKeys.newToken(), Self.one])
        try device.plant(Self.second, "their two", chain: [SyncKeys.newToken()])
        var theirs = try #require(try device.storedSearch(search))
        let other = SyncKeys.newToken()
        (theirs.name, theirs.contentHash) = (try ChangeVault.sealed("their search"), other)
        // No later than this device's
        theirs.hashChain = try NoteRecord.encoded([other])
        device.server.plant(WireItem(try device.items.outgoing(theirs).item), in: device.account)

        let outcome = try await device.synced()
        #expect(outcome.conflictNoteIds.isEmpty && outcome.lostByServer.isEmpty)
        #expect(try device.text(Self.first) == "their one" && device.text(Self.second) == "their two")
        #expect(try device.searchName(search) == "their search")
        // The first one's is from the upload that failed. Nothing had to be rescued there
        #expect(try device.history(Self.first).map(\.reason) == ["sync"] && device.historyTexts(Self.second) == ["two"])
    }

    /// The pull brings an older state, and then what another device has built on that meanwhile. Nothing has gone up by
    /// then, so the text is nowhere else.
    @Test func whatTheOtherDidNotKnowStaysInTheHistory() async throws {
        let device = try SealedDevice.before()
        try device.old("one", id: Self.first)
        try device.plant(Self.first, "zero", chain: [Self.zero])
        try device.plant(Self.second, "another one", chain: [SyncKeys.newToken()])
        let isOver = OSAllocatedUnfairLock(initialState: false)
        device.server.change {
            $0.pageLimit = 1
            $0.after = { request, _ in
                guard request.name == "v2/sync/pull", !isOver.withLock({ let was = $0; $0 = true; return was }) else { return nil }
                try? device.plant(Self.first, "theirs", chain: [SyncKeys.newToken(), Self.zero])
                return nil
            }
        }
        let outcome = try await device.joins()
        #expect(outcome.conflictNoteIds.isEmpty && outcome.lostByServer.isEmpty)
        #expect(try device.text(Self.first) == "theirs" && device.historyTexts(Self.first) == ["one"])
    }

    @Test func theMarkIsOfOneTokenOnly() throws {
        var note = try SealedDevice.before().record(Self.first, "one", chain: [Self.one])
        #expect(!note.isOnlyLacked)
        note.lackedToken = Self.one
        #expect(note.isOnlyLacked)
        note.contentHash = Self.zero
        #expect(!note.isOnlyLacked)
    }

    /// What was typed since is an edit as any other.
    @Test func whatWasTypedSinceIsAskedAbout() async throws {
        let (device, _, _) = try await Self.lacking()
        try device.edit(Self.second, "typed")
        try device.plant(Self.second, "theirs", chain: [SyncKeys.newToken()])
        #expect(try await device.synced().conflictNoteIds == [Self.second])
    }

    // MARK: - Another device's deletion

    enum Act: String, CaseIterable, Sendable { case pinned, tagged, outOfTheBin, typed }

    @Test(arguments: Act.allCases)
    func anyChangeOutlivesADeletion(_ act: Act) async throws {
        let (device, _, _) = try await Self.lacking {
            try $0.old("one", id: Self.first, act == .outOfTheBin ? SealedDevice.bins() : { _ in })
        }
        switch act {
        case .pinned: try device.notes.togglePin(id: Self.first, key: SealedDevice.key)
        case .tagged:
            var note = try #require(try device.notes.get(id: Self.first, key: SealedDevice.key))
            note.tags = ["new"]
            try device.notes.update(note, key: SealedDevice.key)
        case .outOfTheBin: try device.notes.restore(id: Self.first, key: SealedDevice.key)
        case .typed: try device.edit(Self.first, "typed")
        }
        try device.plantDeletion(Self.first, chain: [Self.gone, Self.one])
        try await device.synced()
        let text = act == .typed ? "typed" : "one"
        #expect(try device.text(Self.first) == text && device.textOnServer(Self.first) == text)
    }

    /// The server took it, but its answer got lost, and by then there was more.
    @Test func whatIsTypedDuringTheUploadOutlivesADeletion() async throws {
        let (device, search, token) = try await Self.lacking()
        device.server.change { state in
            state.after = { request, _ in
                guard request.name == "v2/sync/push", !request.pushed.isEmpty else { return nil }
                try? device.edit(Self.first, "typed")
                try? Self.rename(search, "renamed", on: device)
                return .status(500)
            }
        }
        _ = try await device.syncing()
        device.server.change { $0.after = { _, _ in nil } }
        #expect(try device.text(Self.first) == "typed")
        try device.plantDeletion(Self.first, chain: [Self.gone, Self.one])
        try device.plantDeletion(search, kind: "search", chain: [Self.gone, token])
        try await device.synced()
        #expect(try device.textOnServer(Self.first) == "typed" && device.searchName(search) == "renamed")
    }

    // MARK: - A server that was put back

    /// It has an older state. Once it's deleted there, it's deleted here too, though the deletion knew
    /// another text: what is here stays in the bin.
    @Test(arguments: [false, true])
    func anOlderStateOnTheServerMakesNoEdit(knewIt: Bool) async throws {
        let (device, search, token) = try await Self.lacking { device in
            try device.old("one", id: Self.first)
            try device.plant(Self.first, "zero", chain: [Self.zero])
        }
        #expect(try device.stored(Self.first)?.needsSync == true)
        try device.plantDeletion(Self.first, chain: knewIt ? [Self.gone, Self.one, Self.zero] : [Self.gone, Self.zero])
        try device.plantDeletion(search, kind: "search", chain: [Self.gone, token])
        let outcome = try await device.synced()
        #expect(try outcome.lostByServer.isEmpty && device.text(Self.first) == "bin: one")
        #expect(try device.textOnServer(Self.first) == "deleted" && device.storedSearch(search) == nil)
    }

    /// The same in an account that this device has been in for long, for a search as well.
    @Test func neitherDoesOneInStep() async throws {
        let device = try SealedDevice()
        let (note, search) = (try device.note("first"), try device.search("first"))
        try await device.synced()
        let backup = device.server.vault(of: device.account).items
        let old = try #require(try device.stored(note)?.contentHash)
        let oldSearch = try #require(try device.storedSearch(search)?.contentHash)
        try device.edit(note, "second")
        try Self.rename(search, "second", on: device)
        try await device.synced()
        for item in backup.values where !item.item.isVersion { device.server.plant(item.item, in: device.account) }
        try await Self.withoutPush(device) { _ = try await device.syncing() }
        #expect(try device.stored(note)?.needsSync == true && device.storedSearch(search)?.needsSync == true)
        try device.plantDeletion(note, chain: [Self.gone, old])
        try device.plantDeletion(search, kind: "search", chain: [Self.gone, oldSearch])
        try await device.synced()
        #expect(try device.text(note) == "bin: second" && device.storedSearch(search) == nil)
        #expect(try device.textOnServer(note) == "deleted")
    }

    /// It was deleted here too, or only put in the bin: as with a note in step.
    @Test func aNoteThatIsPutInTheBinIsNoMoreThanThat() async throws {
        let (device, _, _) = try await Self.lacking { device in
            try device.old("one", id: Self.first)
            try device.plant(Self.first, "zero", chain: [Self.zero])
            try device.old("two", id: Self.second)
        }
        for id in [Self.first, Self.second] { try device.notes.softDelete(id: id, key: SealedDevice.key) }
        for id in [Self.first, Self.second] { try device.plantDeletion(id, chain: [Self.gone, Self.zero]) }
        #expect(try await device.synced().lostByServer.isEmpty)
        #expect(try device.text(Self.first) == "bin: one" && device.text(Self.second) == "bin: two")
        #expect(try [Self.first, Self.second].map { try device.textOnServer($0) } == ["deleted", "deleted"])
    }

    /// A server that lost a note, by its own word, and another device's deletion before it has it again.
    @Test func aNoteThatTheServerLostGoesWithADeletion() async throws {
        let device = try SealedDevice()
        let id = try device.note("text")
        try await device.synced()
        try device.edit(id, "more")
        try await device.synced()
        try device.write { try $0.execute(sql: "UPDATE note_versions SET sent = 0") }
        #expect(try !device.history(id).isEmpty)
        device.server.vault(of: device.account) { $0.items = [:] }
        device.server.change { $0.before = { $0.pushed.contains { $0.kind == "note" } ? .status(500) : nil } }
        _ = try await device.syncing()
        device.server.change { $0.before = { _ in nil } }
        #expect(try device.stored(id)?.needsSync == true)
        try device.plantDeletion(id, chain: [Self.gone])
        // The deletion wins, but the server had that text
        #expect(try await device.synced().lostByServer == [id])
        #expect(try device.text(id) == "bin: more" && device.textOnServer(id) == "deleted")
        try device.write(SyncRepository.beginFullPull)
        #expect(try await device.synced().lostByServer.isEmpty)
    }

    /// The same with a server that was put back to what it had before. `binned`: when the note was put in the bin,
    /// if it was: before this device saw the loss, or after.
    @Test(arguments: ["not", "before", "after"]) func aStateThatTheServerLostIsNamedThoughADeletionWins(binned: String) async throws {
        let device = try SealedDevice()
        let id = try device.note("before")
        try await device.synced()
        let before = try #require(device.server.held("note", id, in: device.account))
        let known = try #require(try device.stored(id)?.contentHash)
        try device.edit(id, "after")
        try await device.synced()
        device.server.plant(before, in: device.account)
        if binned == "before" { try device.notes.softDelete(id: id, key: SealedDevice.key) }
        try await Self.withoutPush(device) { _ = try await device.syncing() }
        #expect(try device.stored(id)?.lackedToken != nil)
        if binned == "after" { try device.notes.softDelete(id: id, key: SealedDevice.key) }
        try device.plantDeletion(id, chain: [Self.gone, known])
        #expect(try await device.synced().lostByServer == [id])
        #expect(try device.stored(id).map { try ChangeVault.opened($0.content) } == "after")
    }

    /// Of what this account never had, there's nothing to tell, though an earlier one had lost it.
    @Test func whatTheAccountNeverHadIsNotNamed() async throws {
        let (device, _, _) = try await Self.lacking()
        try device.plantDeletion(Self.first, chain: [Self.gone])
        #expect(try await device.synced().lostByServer.isEmpty)

        let other = try SealedDevice()
        let id = try other.note("before")
        try await other.synced()
        let before = try #require(other.server.held("note", id, in: other.account))
        try other.edit(id, "after")
        try await other.synced()
        other.server.plant(before, in: other.account)
        try await Self.withoutPush(other) { _ = try await other.syncing() }
        #expect(try other.stored(id)?.isOnlyLacked == true)
        try other.accountMoves()
        try await Self.withoutPush(other) { _ = await other.service.join(password: SealedDevice.password) }
        #expect(try other.stored(id)?.isOnlyLacked == true && !other.isComparing())
        let keys = try SyncKeys(syncKey: ChangeVault.otherSyncKey)
        let deletion = DeletionRecord(
            kind: "note", id: id, deletedAt: "2026-05-03T10:00:00.000Z", token: Self.gone, chain: try NoteRecord.encoded([Self.gone])
        )
        let items = SealedItems(key: SealedDevice.key, keys: keys)
        other.server.plant(WireItem(try items.outgoing(deletion).item), in: other.account)
        #expect(try await other.synced().lostByServer.isEmpty)
    }

    // MARK: - Once the server has it

    /// `isHeard`: whether the answer to the upload arrives, or the next sync has to find out.
    @Test(arguments: [false, true]) func theMarkEndsAsTheServerTakesIt(isHeard: Bool) async throws {
        let (device, search, _) = try await Self.lacking()
        if !isHeard {
            device.server.change { $0.after = { request, _ in request.name == "v2/sync/push" ? .failure(.networkConnectionLost) : nil } }
            _ = try await device.syncing()
            device.server.change { $0.after = { _, _ in nil } }
        }
        try await device.synced()
        #expect(try device.stored(Self.first)?.lackedToken == nil && device.storedSearch(search)?.lackedToken == nil)
        #expect(try device.stored(Self.first)?.needsSync == false && device.storedSearch(search)?.needsSync == false)

        // So a loss after that is told, for a note in the bin too
        try device.notes.softDelete(id: Self.first, key: SealedDevice.key)
        try device.plantDeletion(Self.first, chain: [Self.gone])
        #expect(try await device.synced().lostByServer == [Self.first])
    }

    // MARK: - After the account was left

    /// Version 1 moves no hash for a pin, so the hash alone doesn't tell.
    @Test(arguments: [false, true])
    func onlyWhatWasTouchedSinceTheAccountWasLeftOutlivesADeletion(isTouched: Bool) async throws {
        let (device, search, token) = try await Self.lacking()
        try device.sync.leave()
        if isTouched {
            try device.notes.togglePin(id: Self.first, key: SealedDevice.key)
            try Self.rename(search, "renamed", on: device)
        }
        try device.plantDeletion(Self.first, chain: [Self.gone, Self.one])
        try device.plantDeletion(search, kind: "search", chain: [Self.gone, token])
        try await device.joins()
        #expect(try device.textOnServer(Self.first) == (isTouched ? "one" : "deleted"))
        #expect(try device.searchName(search) == (isTouched ? "renamed" : nil))
        #expect(try device.textOnServer(Self.second) == "two")
    }

    /// A conflict that version 1 made of it says that there is something to choose, so it's an edit.
    @Test func whatWaitsInAConflictSinceThenIsAnEdit() async throws {
        let (device, _, _) = try await Self.lacking()
        try device.sync.leave()
        try device.oldConflict(Self.first, with: "theirs")
        try device.plantDeletion(Self.first, chain: [Self.gone, Self.one])
        try await device.joins()
        #expect(try device.text(Self.first) == "one" && device.textOnServer(Self.first) == "one")
    }

    // MARK: - In a backup

    /// A backup says so too, or it would be an edit once it's put back. `joined`: before that, or after.
    @Test(arguments: [false, true], [false, true])
    func aBackupKnowsWhatIsOnlyLacked(isTouched: Bool, joined: Bool) async throws {
        let (device, search, token) = try await Self.lacking()
        if isTouched {
            try device.edit(Self.first, "typed")
            try Self.rename(search, "renamed", on: device)
        }
        let url = FileManager.default.temporaryDirectory.appending(path: "lacking-\(UUID().uuidString)")
        defer { try? FileManager.default.removeItem(at: url) }
        try BackupService.writeBackup(
            to: url, noteRepo: device.notes, attachmentRepo: device.files, savedSearchRepo: device.searches,
            encryptionRepo: EncryptionRepository(db: device.db), key: SealedDevice.key
        )
        let fresh = try device.anotherBefore()
        if joined { try await fresh.joins() }
        let result = try BackupService.restoreBackup(
            from: url, password: SealedDevice.password, noteRepo: fresh.notes, versionRepo: fresh.versions, attachmentRepo: fresh.files,
            savedSearchRepo: fresh.searches, currentKey: SealedDevice.key
        )
        #expect(result.notes == 2 && result.skipped == 0)

        try device.plantDeletion(Self.first, chain: [Self.gone, Self.one])
        try device.plantDeletion(search, kind: "search", chain: [Self.gone, token])
        if joined { try await fresh.synced() } else { try await fresh.joins() }
        #expect(try device.textOnServer(Self.first) == (isTouched ? "typed" : "deleted"))
        #expect(try fresh.searchName(search) == (isTouched ? "renamed" : nil))
        #expect(try device.textOnServer(Self.second) == "two")
    }

    /// A backup of a vault in which nothing is lacked is as it was.
    @Test func aBackupSaysNothingOfWhatIsInStep() async throws {
        let (device, _, _) = try await Self.lacking()
        func fields(_ id: String) throws -> Set<String> {
            let data = try JSONEncoder().encode(BackupService.BackupNote(record: try #require(try device.stored(id))))
            return Set(try #require(JSONSerialization.jsonObject(with: data) as? [String: Any]).keys)
        }
        #expect(try fields(Self.first).contains("lackedToken"))
        try await device.synced()
        #expect(try !fields(Self.first).contains("lackedToken"))
    }

    /// Nor is it so any more with the account's side of a conflict.
    @Test func theOtherSideOfAConflictIsNotLacked() async throws {
        let (device, _, _) = try await Self.lacking()
        try device.sync.leave()
        try device.oldConflict(Self.first, with: "theirs")
        #expect(try device.stored(Self.first)?.lackedToken == Self.one)
        _ = try await device.service.resolveConflict(noteId: Self.first, strategy: .keepServer)
        #expect(try device.text(Self.first) == "theirs" && device.stored(Self.first)?.lackedToken == nil)
    }
}
