import Foundation
import GRDB
import os
import Testing

@testable import Jottery

/// A joining that is stopped, or that somebody goes on typing in, at each of its points.
@Suite(.lettingGo)
struct SealedJoinStopTests {
    private static let ids = (1...12).map { String(format: "%08d-1111-4111-8111-111111111111", $0) }

    /// Something of most kinds, on both sides, in several pages.
    private static func make() throws -> SealedDevice {
        let device = try SealedDevice.before()
        let hash = SealedDevice.hash
        try device.old("sent", id: ids[0])
        try device.old("lacking", id: ids[1], chain: ["lacking"])
        try device.old("base", id: ids[2], SealedDevice.types("edited here"))
        try device.old("base", id: ids[3], SealedDevice.types("edited in both"))
        try device.old("gone there", id: ids[4])
        try device.old("base", id: ids[5], SealedDevice.types("gone there, edited here"))
        try device.old("base", id: ids[6], SealedDevice.types("was asked about"))
        try device.oldConflict(ids[6], with: "the other side")
        try device.old("held for a deletion", id: ids[7]) {
            try SealedDevice.bins()(&$0)
            $0.deletedElsewhere = true
        }
        try device.write { db in
            try SyncRepository.recordDeletion(id: ids[8], deletedAt: "2026-05-20T10:00:00.000Z", in: db)
            try SyncRepository.recordDeletion(id: ids[9], deletedAt: "2026-05-20T10:00:00.000Z", in: db)
        }
        try device.old("with a file", id: ids[10], chain: ["file"]) { [file = try device.file("a file")] in
            $0.attachments = try SealedDevice.named([file])
        }
        try device.searches.create(name: "a search", query: "#q", key: SealedDevice.key)

        try device.plant(ids[0], "sent", chain: [hash("one"), hash("zero")])
        try device.plant(ids[2], "base", chain: [hash("one"), hash("zero")])
        try device.plant(ids[3], "edited there", chain: [hash("three"), hash("one")])
        try device.plantDeletion(ids[4], chain: [hash("gone"), hash("one")])
        try device.plantDeletion(ids[5], chain: [hash("gone"), hash("one")])
        try device.plant(ids[6], "base", chain: [hash("one"), hash("zero")])
        try device.plant(ids[8], "to be deleted", chain: [hash("one")])
        try device.plant(ids[11], "only there", chain: [hash("one")])
        // Two items to a page
        device.server.change { $0.pageLimit = 2 }
        return device
    }

    /// What is in both in the end, without what is random.
    private static func ending(of device: SealedDevice) throws -> [String] {
        try ids.enumerated().map { index, id in
            let held = device.server.held("note", id, in: device.account)
            let conflict = try device.conflict(id)
            return try "\(index) \(device.text(id) ?? "-") | \(held == nil ? "-" : device.textOnServer(id) ?? "-")"
                + " | \(conflict?.serverContent ?? "-") | \(Set(device.historyTexts(id)).sorted())"
        } + [
            "\(device.server.vault(of: device.account).blobs.count) files",
            "\(device.server.vault(of: device.account).items.keys.filter { $0.hasPrefix("search") }.count) searches",
        ]
    }

    private struct Closed: Error {}

    enum Stop: CaseIterable, Sendable { case beforeTheRequest, afterTheRequest, beforeStoring, afterStoring }

    /// Calls `event` at each of these points.
    private static func at(_ stop: Stop?, of device: SealedDevice, _ event: @escaping @Sendable () throws -> Void) {
        device.server.change {
            $0.before = { _ in
                guard stop == nil || stop == .beforeTheRequest else { return nil }
                do { try event() } catch { return .failure(.networkConnectionLost) }
                return nil
            }
            $0.after = { _, _ in
                guard stop == nil || stop == .afterTheRequest else { return nil }
                do { try event() } catch { return .failure(.networkConnectionLost) }
                return nil
            }
        }
        device.around.state.withLock {
            $0.passes = { moment in
                guard stop == nil || stop == (moment == .beforeStoring ? .beforeStoring : .afterStoring) else { return }
                try event()
            }
        }
    }

    private static func letGo(_ device: SealedDevice) {
        device.server.change { ($0.before, $0.after) = ({ _ in nil }, { _, _ in nil }) }
        device.around.state.withLock { $0.passes = { _ in } }
    }

    private static func asItShould() async throws -> [String] {
        let device = try make()
        try await device.joins()
        return try ending(of: device)
    }

    @Test(.timeLimit(.minutes(5)), arguments: Stop.allCases) func aStopAtAnyPointChangesNothing(_ stop: Stop) async throws {
        let wanted = try await Self.asItShould()
        #expect(wanted[3] == "3 edited in both | edited there | edited there | []")
        #expect(wanted[4] == "4 bin: gone there | deleted | - | []" && wanted[1].hasPrefix("1 lacking | lacking"))
        #expect(wanted[8] == "8 - | deleted | - | []" && wanted[9] == "9 - | deleted | - | []")
        for point in 1... {
            let device = try Self.make()
            let (count, pushes) = (OSAllocatedUnfairLock(initialState: 0), OSAllocatedUnfairLock(initialState: 0))
            Self.at(stop, of: device) {
                if count.withLock({ $0 += 1; return $0 }) == point { throw Closed() }
                // Nothing goes up before the whole pull is stored
                if try device.sync.isComparing() { pushes.withLock { $0 = device.server.requests.filter { $0.name == "v2/sync/push" }.count } }
            }
            _ = await device.service.join(password: SealedDevice.password)
            Self.letGo(device)
            #expect(pushes.withLock { $0 } == 0, "point \(point)")
            let wasStopped = count.withLock { $0 } >= point

            // It goes on without the password, if this device is in
            let again = device.reopened()
            if try !again.sync.isJoined() {
                #expect(try again.everything(but: ["sealed_accounts"])["notes"]?.count == 9, "point \(point)")
                try await again.joins()
            }
            for _ in 1...3 { try await again.synced() }
            #expect(try !again.isComparing(), "point \(point)")
            #expect(try Self.ending(of: again) == wanted, "point \(point)")
            if !wasStopped { break }
        }
    }

    /// The key and what makes the items ready for it, and the end of the pull and what follows from it, are in one
    /// transaction each. One that fails halfway leaves nothing behind.
    @Test(arguments: ["UPDATE OF content_hash ON notes", "UPDATE OF joining ON sealed_sync"])
    func aTransactionThatFailsLeavesNothing(_ change: String) async throws {
        let device = try Self.make()
        device.server.change { $0.pageLimit = 500 }
        let before = try device.everything(but: ["sealed_accounts"])
        try device.write { try $0.execute(sql: "CREATE TRIGGER fails BEFORE \(change) BEGIN SELECT RAISE(ABORT, 'no'); END") }
        let isOfTheKey = change.hasSuffix("notes")

        guard case .stopped(.failed, let isIn, _) = await device.service.join(password: SealedDevice.password) else {
            Issue.record("it isn't stopped")
            return
        }
        #expect(try isIn == !isOfTheKey && isIn == device.sync.isJoined())
        #expect(!device.server.requests.contains { $0.name == "v2/sync/push" })
        if isOfTheKey {
            #expect(try device.everything(but: ["sealed_accounts"]) == before)
        } else {
            // As the key left it: nothing of the page is stored
            #expect(try device.isComparing() && device.stored(Self.ids[11]) == nil && device.conflict(Self.ids[6]) != nil)
            let marks = try device.read { try Int.fetchOne($0, sql: "SELECT SUM(is_brought) FROM notes") }
            let cursor = try device.read { try String.fetchOne($0, sql: "SELECT cursor FROM sealed_sync") }
            #expect(marks == 0 && cursor == nil)
        }

        try device.write { try $0.execute(sql: "DROP TRIGGER fails") }
        try await device.joins()
        #expect(try await Self.ending(of: device) == Self.asItShould())
    }

    enum Act: CaseIterable, Sendable { case edits, bins, deletes, makes, renames }

    /// Somebody does one thing at one point, for each of both. What they typed is there in the end, and what they
    /// deleted isn't.
    @Test(.timeLimit(.minutes(5)), arguments: Act.allCases) func whatIsDoneMeanwhileCounts(_ act: Act) async throws {
        for point in 1... {
            let device = try Self.make()
            let count = OSAllocatedUnfairLock(initialState: 0)
            let targets = [0, 1, 2, 3, 4, 6].map { Self.ids[$0] }
            Self.at(nil, of: device) {
                guard count.withLock({ $0 += 1; return $0 }) == point else { return }
                switch act {
                case .edits:
                    for id in targets { try device.edit(id, "typed in \(id)") }
                case .bins:
                    for id in targets { try device.notes.softDelete(id: id, key: SealedDevice.key) }
                case .deletes:
                    for id in targets {
                        try device.notes.softDelete(id: id, key: SealedDevice.key)
                        try device.notes.permanentlyDelete(id: id, key: SealedDevice.key)
                    }
                    // The app's clock isn't the one of the tests
                    try device.write { try $0.execute(sql: "UPDATE note_deletions SET deleted_at = '2026-05-30T10:00:00.000Z' WHERE token IS NULL") }
                case .makes: try device.note("a new one")
                case .renames:
                    let search = try #require(try device.searches.listAll(key: SealedDevice.key).first)
                    try device.searches.update(id: search.id, name: "typed", query: "#q", key: SealedDevice.key)
                }
            }
            _ = await device.service.join(password: SealedDevice.password)
            Self.letGo(device)
            // There were no more points
            if count.withLock({ $0 }) < point { break }
            for _ in 1...3 { try await device.synced() }
            #expect(try !device.isComparing(), "point \(point)")

            let other = try device.another()
            try await other.synced()
            for id in act == .makes || act == .renames ? [] : targets {
                let (here, there) = (try device.text(id), try device.textOnServer(id))
                let conflict = try device.conflict(id)
                switch act {
                case .edits:
                    // Typed into a note that the deletion had put in the bin already
                    #expect(here == "typed in \(id)" || id == Self.ids[4] && here == "bin: typed in \(id)", "point \(point)")
                    #expect(there == here || conflict != nil, "point \(point), \(id)")
                case .bins: #expect(here?.hasPrefix("bin: ") == true, "point \(point)")
                // The other side can have changed it since
                default: #expect(here == nil && there == "deleted" || id == Self.ids[3] && here == "edited there", "point \(point), \(id)")
                }
                if conflict == nil {
                    let elsewhere = try other.text(id)
                    #expect(there == "deleted" || elsewhere == here, "point \(point), \(id)")
                }
            }
            if act == .makes { #expect(try other.notes.listActive(key: SealedDevice.key).contains { $0.content == "a new one" }, "point \(point)") }
            if act == .renames { #expect(try other.searches.listAll(key: SealedDevice.key).map(\.name) == ["typed"], "point \(point)") }
        }
    }
}
