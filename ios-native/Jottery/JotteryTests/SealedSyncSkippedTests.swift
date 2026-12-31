import Foundation
import GRDB
import os
import Testing

@testable import Jottery

/// A server passes over a version if it doesn't have the note, or has deleted it. The note is here
/// and in step, so it is asked which.
@Suite(.lettingGo) struct SealedSyncSkippedTests {
    /// It isn't named for a note that another device deletes meanwhile: versions of a held note aren't
    /// sent, so nobody waits for them.
    @Test func aSkippedVersionOfAHeldNoteIsNotTold() async throws {
        let (device, id) = try await withUnsentVersion()
        device.server.change { $0.isSkipped = { _ in true } }
        #expect(try await device.synced().unverified.count == 1)
        // As settling a conflict with a deletion leaves it
        try device.write { try $0.execute(sql: "UPDATE notes SET deleted = 1, deleted_elsewhere = 1") }
        #expect(try await device.synced().unverified.isEmpty)
        // One that is brought back tells again
        try device.write { try $0.execute(sql: "UPDATE notes SET deleted = 0, deleted_elsewhere = 0 WHERE id = ?", arguments: [id]) }
        #expect(try await device.synced().unverified.count == 1)
    }

    /// The note changed after the server was asked about it, so its answer was about another state.
    @Test func aSkippedVersionOfANoteThatHasChangedIsNotTold() async throws {
        let (device, id) = try await withUnsentVersion()
        let (db, token, hasAnswered) = (device.db, SyncKeys.newToken(), OSAllocatedUnfairLock(initialState: false))
        device.server.change { state in
            state.isSkipped = { _ in true }
            state.after = { request, _ in
                if request.name == "v2/items" { hasAnswered.withLock { $0 = true } }
                if !request.pushed.isEmpty, hasAnswered.withLock({ $0 }) {
                    // Another state, that the server has taken as well, by the time the versions go again
                    try? db.dbPool.write {
                        try $0.execute(sql: "UPDATE notes SET content_hash = ?, sync_hash = ? WHERE id = ?", arguments: [token, token, id])
                    }
                }
                return nil
            }
        }
        #expect(try await device.synced().unverified.isEmpty)
    }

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

    /// Another device's deletion says nothing about it, while an edit here is still to bring the note back.
    @Test func aSkippedVersionIsStillToldAfterADeletionElsewhere() async throws {
        let (device, id) = try await withUnsentVersion()
        device.server.change { $0.isSkipped = { _ in true } }
        let told = try await device.synced().unverified
        #expect(told.map(\.reason) == ["noHead"])
        let token = try #require(try device.stored(id)?.contentHash)
        try device.edit(id, "mine")
        try device.plantDeletion(id, chain: [SyncKeys.newToken(), token])
        device.server.change { $0.before = { $0.name == "v2/sync/push" ? .status(500) : nil } }
        #expect(try await device.syncing().unverified == told)
        #expect(try device.text(id) == "mine")
        // Until it goes up after all
        device.server.change { ($0.before, $0.isSkipped) = ({ _ in nil }, { _ in false }) }
        #expect(try await device.synced().unverified.isEmpty)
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
}
