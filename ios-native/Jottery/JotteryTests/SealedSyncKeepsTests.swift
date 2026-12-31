import CryptoKit
import Foundation
import GRDB
import os
import Testing

@testable import Jottery

/// What a sync keeps, whatever the server says: a state that a server accepted and then lost, the
/// notes beside a file that doesn't fit, and no record of what is settled.
struct SealedSyncKeepsTests {
    private let key = SealedDevice.key
    private typealias Reply = FakeSealedServer.Reply

    /// A note that the server accepted, and then forgot: it has the state before again.
    private func forgotten() async throws -> (device: SealedDevice, id: String, before: String) {
        let device = try SealedDevice()
        let id = try device.note("first")
        try await device.synced()
        let before = try #require(try device.stored(id)?.contentHash)
        let old = try #require(device.server.held("note", id, in: device.account))
        try device.edit(id, "an hour of work")
        try await device.synced()
        device.server.vault(of: device.account) { vault in
            vault.items = vault.items.filter { !$0.value.item.isVersion }
            vault.store(old)
        }
        return (device, id, before)
    }

    // MARK: - What a server accepted and lost

    @Test func aStateThatTheServerLostGoesIntoHistory() async throws {
        let (device, id, before) = try await forgotten()
        try device.plant(id, "theirs", chain: [SyncKeys.newToken(), before])
        let outcome = try await device.synced()
        #expect(try device.text(id) == "theirs" && outcome.conflictNoteIds.isEmpty)
        #expect(try device.historyTexts(id).contains("an hour of work") && outcome.lostByServer == [id])
        // And goes up, so that the other devices have it too
        let other = try device.another()
        try await other.synced()
        #expect(try other.historyTexts(id).contains("an hour of work"))
    }

    @Test func aNoteThatIsDeletedWithoutItIsHeld() async throws {
        let (device, id, before) = try await forgotten()
        try device.plantDeletion(id, chain: [SyncKeys.newToken(), before])
        #expect(try await device.synced().lostByServer == [id])
        #expect(try device.text(id) == "bin: an hour of work" && device.stored(id)?.deletedElsewhere == true)
    }

    /// Chains keep 50 tokens, and every autosave makes one, so what a device that was away has can be
    /// further back than that. The server has lost nothing.
    @Test(arguments: [true, false], [true, false])
    func aDeviceThatWasAwayMissesNothing(isDeleted: Bool, hasHistory: Bool) async throws {
        let device = try SealedDevice()
        let id = try device.note("first")
        try await device.synced()
        let away = try device.another()
        try await away.synced()
        if !hasHistory { try away.write { try $0.execute(sql: "DELETE FROM note_versions") } }
        for sitting in 1...3 {
            for save in 1...20 { try device.edit(id, "\(sitting).\(save)") }
            try await device.synced()
        }
        try device.edit(id, "last")
        if isDeleted { try device.notes.permanentlyDelete(id: id, key: key) }
        try await device.synced()

        var outcome: SealedSyncOutcome?
        #expect(try await away.pushed { outcome = try await away.synced() } == [])
        #expect(outcome?.lostByServer == [])
        #expect(try away.text(id) == (isDeleted ? "bin: first" : "last"))
        #expect(outcome?.changes.removedByServerIds == (isDeleted ? [id] : []))
        // The state that it had is in history once, under a name of this device's if nobody else had it there
        guard !isDeleted else { return }
        #expect(try away.history(id).filter { try ChangeVault.opened($0.content) == "first" }.map(\.isDeviceLocal) == [!hasHistory])
        #expect(try await away.pushed { try await away.synced() } == [])
    }

    /// A chain that is cut still keeps, as its last, the token that a device had accepted when it settled
    /// a conflict. One that was away can know that one too, and nothing is lost all the same.
    @Test func aDeviceThatWasAwayDuringAConflictMissesNothing() async throws {
        let device = try SealedDevice()
        let id = try device.note("first")
        try await device.synced()
        let (other, away) = (try device.another(), try device.another())
        try await other.synced()
        try other.edit(id, "second")
        try await other.synced()
        try await away.synced()
        for save in 1...60 { try other.edit(id, "\(save)") }
        try await other.synced()
        // On top of the first state, which it still has
        try device.edit(id, "mine")
        #expect(try await device.synced().conflictNoteIds == [id])
        _ = try await device.service.resolveConflict(noteId: id, strategy: .keepLocal)
        try await device.synced()

        var outcome: SealedSyncOutcome?
        #expect(try await away.pushed { outcome = try await away.synced() } == [])
        #expect(try outcome?.lostByServer == [] && away.text(id) == "mine")
    }

    /// One from before there were hashes, which the server had taken under the token made for it.
    @Test func aNoteWithoutAHashIsKeptToo() async throws {
        let device = try SealedDevice()
        let id = try device.note("an hour of work")
        try await device.synced()
        try device.write { db in
            try db.execute(sql: "UPDATE notes SET content_hash = NULL, parent_hash = NULL, hash_chain = NULL, sync_hash = NULL")
            try db.execute(sql: "DELETE FROM note_versions")
        }
        try device.plant(id, "theirs", chain: [SyncKeys.newToken()])
        let outcome = try await device.synced()
        #expect(try device.text(id) == "theirs" && device.historyTexts(id).contains("an hour of work"))
        #expect(outcome.lostByServer == [id])
    }

    /// The server drops the versions of a note that is deleted.
    @Test(arguments: [true, false]) func theRecordOfABadVersionGoesWithItsNote(isDeletedHere: Bool) async throws {
        let device = try SealedDevice()
        let id = try device.note("text")
        try await device.synced()
        var bad = try #require(device.server.vault(of: device.account).items.values.map(\.item).first { $0.isVersion })
        (bad.id, bad.rev, bad.data) = (UUID().uuidString.lowercased(), try device.items.keys.revisionId(.note, id: "x", token: "bad"), WireItem.bytes(100))
        device.server.plant(bad, in: device.account)
        #expect(try await device.synced().unverified.map(\.id) == [bad.id])
        #expect(try await device.synced().unverified.map(\.id) == [bad.id])
        if isDeletedHere {
            try device.notes.permanentlyDelete(id: id, key: key)
        } else {
            try device.plantDeletion(id, chain: [SyncKeys.newToken(), try #require(try device.stored(id)?.contentHash)])
        }
        #expect(try await device.synced().unverified.isEmpty)
    }

    /// A bad copy stays on the server whatever this device has. But if the user has put this
    /// device's in its place, the record goes with that.
    @Test func aRecordOfABadCopyStays() async throws {
        let device = try SealedDevice()
        let ids = [try device.note("one"), try device.note("two")]
        try await device.synced()
        try device.write { db in
            for (id, isReplaced) in zip(ids, [false, true]) {
                try UnverifiedItem(kind: "note", id: id, rev: "bad", reason: "sealed", isReplaced: isReplaced).save(db)
            }
        }
        #expect(try await device.synced().unverified.map(\.id) == [ids[0]])
    }

    /// A note in the bin for another device's deletion has the deletion's token, but the text is this
    /// device's. Brought back elsewhere, what comes was made knowing the deletion, and not the text.
    @Test(arguments: [true, false])
    func aHeldNoteThatIsBroughtBackElsewhereLeavesItsText(isSettled: Bool) async throws {
        let device: SealedDevice, id: String, deletion: [String]
        if isSettled {
            // Not sent, and in the bin already when the user kept the deletion
            device = try SealedDevice()
            id = try device.note("first")
            try await device.synced()
            let first = try #require(try device.stored(id)?.contentHash)
            deletion = [SyncKeys.newToken(), SyncKeys.newToken(), first]
            try device.edit(id, "an hour of work")
            try device.plant(id, "theirs", chain: Array(deletion.dropFirst()))
            try await device.synced()
            try device.notes.softDelete(id: id, key: key)
            try device.plantDeletion(id, chain: deletion)
            try await device.synced()
            _ = try await device.service.resolveConflict(noteId: id, strategy: .keepServer)
        } else {
            // Accepted, and lost by the server
            let before: String
            (device, id, before) = try await forgotten()
            deletion = [SyncKeys.newToken(), before]
            try device.plantDeletion(id, chain: deletion)
            try await device.synced()
            try device.write { try $0.execute(sql: "DELETE FROM note_versions") }
        }
        #expect(try device.stored(id)?.deletedElsewhere == true && device.text(id) == "bin: an hour of work")

        try device.plant(id, "back", chain: [SyncKeys.newToken()] + deletion)
        try await device.synced()
        #expect(try device.text(id) == "back" && device.historyTexts(id).contains("an hour of work"))
        #expect(try device.history(id).allSatisfy(\.sent))
    }

    /// Put this device's state of a note on the server again, changed, under the token that it has.
    private func plantSameToken(
        _ id: String, from device: SealedDevice, _ change: (inout NoteRecord) throws -> Void
    ) throws {
        var note = try #require(try device.stored(id))
        try change(&note)
        device.server.plant(WireItem(try device.items.outgoing(note).item), in: device.account)
    }

    /// Two devices that have other contents under one token would differ for ever, if both left it at that.
    /// The history has the other contents under the token as well, which mustn't hide these.
    @Test func otherContentsUnderTheSameTokenAreTaken() async throws {
        let device = try SealedDevice()
        let id = try device.note("mine")
        try await device.synced()
        let (token, count) = (try #require(try device.stored(id)?.contentHash), try device.history(id).count)
        let theirs = try ChangeVault.sealed("theirs")
        try device.write { try $0.execute(sql: "UPDATE note_versions SET content = ?", arguments: [theirs]) }
        #expect(try device.history(id).map(\.contentHash) == [token])
        try plantSameToken(id, from: device) { $0.content = try ChangeVault.sealed("theirs") }

        let outcome = try await device.synced()
        #expect(try device.text(id) == "theirs" && outcome.changes.updatedIds == [id] && outcome.lostByServer.isEmpty)
        #expect(try device.stored(id)?.contentHash == token && device.stored(id)?.needsSync == false)
        // Under a token of its own, as a version under the same one would hide it
        let kept = try #require(try device.history(id).first { try ChangeVault.opened($0.content) == "mine" && $0.contentHash != token })
        #expect(try device.history(id).count == count + 1 && !kept.isDeviceLocal && kept.sent)

        let other = try device.another()
        try await other.synced()
        #expect(try other.text(id) == "theirs" && other.historyTexts(id).contains("mine"))
        // And that's the end of it
        #expect(try await device.synced().pulled == 0)
        #expect(try device.history(id).count == count + 1)
    }

    @Test func whatHistoryHasIsNotKeptAgain() async throws {
        let device = try SealedDevice()
        let id = try device.note("mine")
        try await device.synced()
        try plantSameToken(id, from: device) { $0.content = try ChangeVault.sealed("theirs") }
        try await device.synced()
        #expect(try device.text(id) == "theirs" && device.historyTexts(id) == ["mine"])
    }

    /// History shows no flags.
    @Test func otherFlagsUnderTheSameTokenAreTakenWithoutACopy() async throws {
        let device = try SealedDevice()
        let id = try device.note("mine")
        try await device.synced()
        let count = try device.history(id).count
        try plantSameToken(id, from: device) { $0.pinned = true }
        try await device.synced()
        #expect(try device.stored(id)?.pinned == true && device.history(id).count == count)
    }

    /// Every push comes back with the next pull.
    @Test func theSameUnderTheSameTokenStoresNothing() async throws {
        let device = try SealedDevice()
        let file = try device.file("a file")
        let id = try device.note("mine", tags: ["One"], files: [file])
        let extra = try ExtraFields.seal(["later": .string("field")], key: key)
        try device.write { try $0.execute(sql: "UPDATE notes SET extra = ?, color = 'red' WHERE id = ?", arguments: [extra, id]) }
        let search = try device.search("mine")
        try await device.synced()
        let (note, held) = (try device.row(id), try device.storedSearch(search)?.name)
        for name in [("note", id), ("search", search)] {
            device.server.plant(try #require(device.server.held(name.0, name.1, in: device.account)), in: device.account)
        }
        let outcome = try await device.synced()
        #expect(outcome.pulled == 0 && outcome.changes.isEmpty)
        #expect(try device.row(id) == note && device.storedSearch(search)?.name == held)
    }

    /// An edit that hasn't gone up yet is no copy of anything.
    @Test func anUnsentItemKeepsWhatItHasUnderTheSameToken() async throws {
        let device = try SealedDevice()
        let (id, search) = (try device.note("mine"), try device.search("mine"))
        try plantSameToken(id, from: device) { $0.content = try ChangeVault.sealed("theirs") }
        var theirs = try #require(try device.storedSearch(search))
        theirs.name = try ChangeVault.sealed("theirs")
        device.server.plant(WireItem(try device.items.outgoing(theirs).item), in: device.account)
        // Only the pull, as a push would settle it
        for (kind, name) in [("note", id), ("search", search)] {
            let body = try #require(try device.onServer(kind, name))
            try device.write { db in
                var arrivals = SealedArrivals(
                    items: device.items, joining: try #require(try SyncRepository.joining(in: db)),
                    now: "2026-06-01T12:00:00.000Z", db: db
                )
                try arrivals.apply(kind: kind, id: name, body)
            }
        }
        #expect(try device.text(id) == "mine" && device.searchName(search) == "mine")
    }

    @Test func aSearchWithOtherContentsUnderTheSameTokenIsTaken() async throws {
        let device = try SealedDevice()
        let id = try device.search("mine")
        try await device.synced()
        var theirs = try #require(try device.storedSearch(id))
        theirs.name = try ChangeVault.sealed("theirs")
        device.server.plant(WireItem(try device.items.outgoing(theirs).item), in: device.account)
        try await device.synced()
        #expect(try device.searchName(id) == "theirs" && device.storedSearch(id)?.needsSync == false)
        #expect(try await device.synced().pulled == 0)
    }

    /// Compared as a body gives it: one drops what no client could show.
    @Test func whatABodyDropsNeedsNoCopy() async throws {
        let (device, id, before) = try await forgotten()
        let colour = String(repeating: "x", count: 5000)
        try device.write { db in
            try db.execute(sql: "UPDATE notes SET color = ?", arguments: [colour])
            try db.execute(sql: "DELETE FROM note_versions")
        }
        try device.plant(id, "an hour of work", chain: [SyncKeys.newToken(), before])
        try await device.synced()
        #expect(try device.stored(id)?.color == nil && device.history(id).isEmpty)
    }

    @Test func equalContentsNeedNoCopy() async throws {
        let device = try SealedDevice()
        let id = try device.note("text")
        try await device.synced()
        let count = try device.history(id).count
        try device.plant(id, "text", chain: [SyncKeys.newToken()])
        try await device.synced()
        #expect(try device.history(id).count == count)
    }

    /// What the server's copy was built on is in its history already.
    @Test func whatTheOtherSideKnewNeedsNoCopy() async throws {
        let device = try SealedDevice()
        let id = try device.note("first")
        try await device.synced()
        let (count, token) = (try device.history(id).count, try #require(try device.stored(id)?.contentHash))
        try device.plant(id, "theirs", chain: [SyncKeys.newToken(), token])
        try await device.synced()
        #expect(try device.text(id) == "theirs" && device.history(id).count == count)
    }

    // MARK: - A skipped version

    /// The server says that it lacks the note. It isn't believed before the pull.
    @Test func aSkippedVersionRepairsAServerThatLostTheNote() async throws {
        let (device, id) = try await withUnsentVersion()
        let token = try device.stored(id)?.contentHash
        device.server.vault(of: device.account) { $0.items = [:] }
        let requests = try await device.requests { try await device.synced() }
        #expect(try device.textOnServer(id) == "text" && device.stored(id)?.contentHash == token)
        #expect(try device.history(id).allSatisfy(\.sent) && device.stored(id)?.needsSync == false)
        #expect(device.server.vault(of: device.account).items.values.count { $0.item.isVersion } == (try device.history(id).count))
        let pull = try #require(requests.firstIndex(of: "v2/sync/pull")), ask = try #require(requests.firstIndex(of: "v2/items"))
        #expect(pull < ask && requests.count { $0 == "v2/items" } == 1)
        #expect(try await device.requests { try await device.synced() } == ["v2/vault", "v2/sync/pull"])
    }

    /// It has been deleted, and this device was never told: the note doesn't come back.
    @Test func aSkippedVersionOfADeletedNoteBringsNothingBack() async throws {
        let (device, id) = try await withUnsentVersion()
        let token = try #require(try device.stored(id)?.contentHash)
        try device.plantDeletion(id, chain: [SyncKeys.newToken(), token])
        // As if it had been in an earlier page
        let seq = device.server.vault(of: device.account).seq
        try device.write { try $0.execute(sql: "UPDATE sealed_sync SET cursor = ?", arguments: ["v2.1.\(seq)"]) }
        try await device.synced()
        #expect(try device.text(id) == "bin: text" && device.textOnServer(id) == "deleted")
    }

    @Test func aDeletionThatIsPulledAnswersForASkippedVersion() async throws {
        let (device, id) = try await withUnsentVersion()
        let token = try #require(try device.stored(id)?.contentHash)
        try device.plantDeletion(id, chain: [SyncKeys.newToken(), token])
        #expect(try await device.requests { try await device.synced() }.contains("v2/items") == false)
        #expect(try device.text(id) == "bin: text" && device.textOnServer(id) == "deleted")
    }

    /// The server has the note, and still passes over the version. The note is asked about once.
    @Test func aVersionThatIsAlwaysSkippedIsTold() async throws {
        let (device, id) = try await withUnsentVersion()
        let version = try #require(try device.history(id).first { !$0.sent }).versionKey
        device.server.change { $0.isSkipped = { $0.id == version } }
        for _ in 0..<2 {
            var outcome: SealedSyncOutcome?
            let requests = try await device.requests { outcome = try await device.synced() }
            #expect(outcome?.unverified.map(\.id) == [version] && outcome?.unverified.first?.reason == "noHead")
            #expect(outcome?.unverified.first?.noteId == id && requests.count { $0 == "v2/items" } == 1)
            #expect(try device.history(id).first { $0.versionKey == version }?.sent == false)
        }
        // Tried again each time, so it goes once the server takes it
        device.server.change { $0.isSkipped = { _ in false } }
        #expect(try await device.synced().unverified.isEmpty)
        #expect(try device.history(id).allSatisfy(\.sent))
    }

    /// The note may have come after the version was passed over, and then nothing is wrong.
    @Test func aVersionThatIsSkippedOnceGoesInTheSameSync() async throws {
        let (device, id) = try await withUnsentVersion()
        let isFirst = OSAllocatedUnfairLock(initialState: true)
        device.server.change { $0.isSkipped = { _ in isFirst.withLock { isFirst in
            defer { isFirst = false }
            return isFirst
        } } }
        #expect(try await device.synced().unverified.isEmpty)
        #expect(try device.history(id).allSatisfy(\.sent))
    }

    /// The server says that it has taken nothing of the note, so no token of it counts as accepted.
    @Test func aNoteThatTheServerLacksHasNoAcceptedToken() async throws {
        let (device, id) = try await withUnsentVersion()
        device.server.vault(of: device.account) { $0.items = [:] }
        let hasAnswered = OSAllocatedUnfairLock(initialState: false)
        device.server.change { $0.before = { request in
            if request.name == "v2/items" { hasAnswered.withLock { $0 = true } }
            return request.name == "v2/sync/push" && hasAnswered.withLock { $0 } ? .status(500) : nil
        } }
        #expect(try await device.syncing().stop == .serverFault)
        let note = try #require(try device.stored(id))
        #expect(note.needsSync && note.syncHash == nil)
        #expect(try device.history(id).allSatisfy { !$0.sent })
    }

    private func withUnsentVersion() async throws -> (SealedDevice, String) {
        let device = try SealedDevice()
        let id = try device.note("text")
        try await device.synced()
        var version = NoteVersionRecord.from(try #require(try device.stored(id)), reason: "sync")
        (version.versionKey, version.content, version.contentHash) =
            (UUID().uuidString.lowercased(), try ChangeVault.sealed("before"), SyncKeys.newToken())
        try device.write { [version] in try version.insert($0) }
        return (device, id)
    }

    // MARK: - No room

    /// One that doesn't fit says nothing about a note, which is small.
    @Test func aFileThatDoesNotFitStopsNoNote() async throws {
        let device = try SealedDevice()
        let files = try (0..<2).map { try device.file("file \($0)") }
        let id = try device.note("text", files: files), search = try device.search("q")
        let gone = try device.note("gone")
        try device.notes.permanentlyDelete(id: gone, key: key)
        device.server.change { $0.before = { $0.method == "PUT" ? FakeSealedServer.refuse(507, "storage_quota_exceeded") : nil } }
        var outcome: SealedSyncOutcome?
        let requests = try await device.requests { outcome = try await device.syncing() }
        #expect(outcome?.stop == .overQuota && outcome?.heldBack.map(\.reason) == ["overQuota"])
        #expect(try device.textOnServer(id) == "text" && device.onServer("search", search) != nil)
        #expect(requests.count { $0 == "v2/blobs" } == 1)
        // What makes room goes first
        #expect(requests.filter { $0 != "v2/vault" }.first == "v2/sync/push" && requests.dropFirst(2).first == "v2/blobs")

        device.server.change { $0.before = { _ in nil } }
        try await device.synced()
        #expect(device.server.vault(of: device.account).blobs.count == 1)
        device.clock.pass(days: 1.1)
        #expect(try await device.synced().heldBack.isEmpty)
        #expect(device.server.vault(of: device.account).blobs.count == 2)
    }

    // MARK: - Lost uploads

    /// If nothing gets through any more, it wasn't the file.
    @Test func aLineThatIsGoneIsNotCountedAgainstAFile() async throws {
        let device = try SealedDevice()
        try device.note("text", files: [try device.file("a file")])
        let isGone = OSAllocatedUnfairLock(initialState: false)
        device.server.change { $0.before = { request in
            let isGone = isGone.withLock { isGone in
                isGone = isGone || request.method == "PUT"
                return isGone
            }
            return isGone ? .failure(.networkConnectionLost) : nil
        } }
        for _ in 0..<4 {
            isGone.withLock { $0 = false }
            #expect(try await device.reopened().syncing().heldBack.isEmpty)
        }
        #expect(device.server.requests.count { $0.method == "PUT" } == 4)
    }

    /// One that can't be fetched keeps neither the next round nor anything in it from going.
    @Test func aFileThatCannotBeFetchedEndsNoRound() async throws {
        let device = try SealedDevice()
        let (withFile, other) = (try device.note("file", files: [try device.file("a file")]), try device.note("first"))
        try await device.synced()
        try device.write { try $0.execute(sql: "DELETE FROM attachments") }
        let token = try #require(try device.stored(other)?.contentHash)
        try device.edit(other, "mine")
        device.server.change { $0.before = { $0.method == "GET" && $0.path.contains("blobs") ? .status(502) : nil } }
        // The answer to the push has a deletion, over which the edit goes up in the next round
        try device.plantDeletion(other, chain: [SyncKeys.newToken(), token])
        #expect(try await device.syncing().stop == .serverFault)
        #expect(try device.textOnServer(other) == "mine" && device.text(withFile) == "file")
    }

    // MARK: - Records of what is settled

    @Test func aFileOfANoteThatIsGoneIsNoLongerHeldBack() async throws {
        let device = try SealedDevice()
        let id = try device.note("text", files: [try device.file("large")])
        device.server.change { $0.before = { $0.method == "PUT" ? .status(413) : nil } }
        #expect(try await device.synced().heldBack.count == 1)
        try device.notes.permanentlyDelete(id: id, key: key)
        #expect(try await device.synced().heldBack.isEmpty)
    }

    /// It's sent by the vault's health check, for one.
    @Test func aFileThatWasSentAnotherWayIsNoLongerHeldBack() async throws {
        let device = try SealedDevice()
        let file = try device.file("large")
        try device.note("text", files: [file])
        device.server.change { $0.before = { $0.method == "PUT" ? .status(413) : nil } }
        #expect(try await device.synced().heldBack.count == 1)
        try device.files.markUploaded(ids: [file.data])
        #expect(try await device.synced().heldBack.isEmpty)
    }

    /// The outcome of the very sync that settles it says nothing of it.
    @Test func whatThePullSettlesIsNoLongerHeldBack() async throws {
        let device = try SealedDevice()
        let id = try device.note("refused")
        try device.search("taken")
        device.server.change { $0.isBad = { $0.id == id } }
        #expect(try await device.synced().heldBack.map(\.id) == [id])
        let token = try #require(try device.stored(id)?.contentHash)
        try device.plant(id, "built on it", chain: [SyncKeys.newToken(), token])
        let outcome = try await device.synced()
        #expect(try device.text(id) == "built on it" && outcome.heldBack.isEmpty)
    }

    @Test func aNoteThatTakesTheServersSideIsNoLongerHeldBack() async throws {
        let device = try SealedDevice()
        let id = try device.note("first")
        try await device.synced()
        let token = try #require(try device.stored(id)?.contentHash)
        try device.edit(id, "refused")
        try device.search("taken")
        device.server.change { $0.isBad = { $0.kind == "note" && !$0.gone } }
        #expect(try await device.synced().heldBack.map(\.id) == [id])
        try device.plant(id, "theirs", chain: [SyncKeys.newToken(), token])
        #expect(try await device.synced().conflictNoteIds == [id])
        _ = try await device.service.resolveConflict(noteId: id, strategy: .keepServer)
        let outcome = try await device.synced()
        #expect(try device.text(id) == "theirs" && outcome.heldBack.isEmpty)
    }

    /// The count of a file that nobody can send any more.
    @Test func whatWasCountedOfAFileThatIsGoneIsDropped() async throws {
        let device = try SealedDevice()
        let id = try device.note("text", files: [try device.file("a file")])
        device.server.change { $0.before = { $0.method == "PUT" ? .status(500) : nil } }
        try await device.syncing()
        func counted() throws -> Int? { try device.read { try Int.fetchOne($0, sql: "SELECT COUNT(*) FROM sealed_lost_uploads") } }
        #expect(try counted() == 1)
        try device.notes.permanentlyDelete(id: id, key: key)
        try await device.synced()
        #expect(try counted() == 0)
    }

    // MARK: - A pull without an end

    /// Each page has another cursor and an item, and there's always more.
    @Test func aPullThatNeverEndsIsLeft() async throws {
        let device = try SealedDevice()
        let id = try device.note("text")
        try await device.synced()
        let held = try #require(device.server.held("note", id, in: device.account))
        let pages = OSAllocatedCounter()
        device.server.change { $0.before = { request in
            guard request.name == "v2/sync/pull" else { return nil }
            let number = pages.next()
            guard number < 400 else { return .failure(.networkConnectionLost) }
            return FakeSealedServer.json(Page(
                items: (0..<100).map { _ in held }, nextCursor: "c\(number)", hasMore: true, remaining: 1
            ))
        } }
        #expect(try await device.syncing().stop == .unreadableReply)
        #expect(pages.next() == 101)
    }

    @Test func aPullOfMoreThanAnyAccountHasIsLeft() async throws {
        let device = try SealedDevice()
        device.server.change { $0.before = { request in
            request.name != "v2/sync/pull" ? nil
                : FakeSealedServer.json(Page(items: [], nextCursor: "c", hasMore: false, remaining: 10_000_001))
        } }
        #expect(try await device.syncing().stop == .unreadableReply)
    }

    private struct Page: Encodable {
        let items: [WireItem], nextCursor: String, hasMore: Bool, remaining: Int, inboxCount = 0
    }

    // MARK: - Beside the user's work

    /// Reading what is to go up waits for nobody who writes, and so nobody waits for it.
    @Test func readingWhatIsSentTakesNoTurnAmongTheWriters() async throws {
        let device = try SealedDevice()
        try device.search("one")
        try device.search("two")
        let (isWriting, isPushed, isDone) = (DispatchSemaphore(value: 0), DispatchSemaphore(value: 0), OSAllocatedUnfairLock(initialState: false))
        device.server.change { $0.before = { request in
            if request.name == "v2/vault" {
                Thread.detachNewThread {
                    try? device.write { _ in
                        isWriting.signal()
                        // Ends by itself only if the push waits for it
                        let didPush = isPushed.wait(timeout: .now() + 10) == .success
                        isDone.withLock { $0 = didPush }
                    }
                }
                isWriting.wait()
            }
            if request.name == "v2/sync/push" { isPushed.signal() }
            return nil
        } }
        try await device.synced()
        #expect(isDone.withLock { $0 })
    }
}
