import Foundation
import os
import Testing

@testable import Jottery

/// A sync of version 1 that is still waiting for an answer while its device joins a sealed account,
/// or leaves the account that it is for.
@Suite(.lettingGo, .serialized) struct SyncAndAccountTests {
    typealias Reply = FakeSealedServer.Reply

    enum Entry: CaseIterable, Sendable {
        case sync, everything, settingUp

        func run(_ service: SyncService) async throws {
            switch self {
            case .sync: try await service.sync()
            case .everything: try await service.forceFullSync()
            case .settingUp: try await service.syncAfterSetUp { _ in }
            }
        }
    }

    enum Request: String, CaseIterable, Sendable {
        case key = "v1/auth", push = "v1/sync/push", pull = "v1/sync/pull"
    }

    private static let page = """
        "attachments": [], "versions": [], "syncedAt": "2026-12-31T10:00:00Z", "hasMore": false, "nextCursor": "theirs"
        """

    /// A device with version 1's sync and notes, whose server takes all, and says that `gone` was deleted.
    /// `act` runs as `request` waits for its answer.
    private func device(
        gone: String = UUID().uuidString.lowercased(), at request: Request, _ act: @escaping @Sendable (SealedDevice) -> Void
    ) throws -> SealedDevice {
        let registered = try SealedDevice(joined: false)
        try registered.sync.beginAccount(userId: "me")
        // With a service for that account
        let device = registered.reopened()
        let hasActed = OSAllocatedUnfairLock(initialState: false)
        device.server.change { $0.before = { asked in
            guard let version1 = Request(rawValue: asked.name) else { return nil }
            if version1 == request, !hasActed.withLock({ was in defer { was = true }; return was }) { act(device) }
            switch version1 {
            case .key: return .status(200, "{}")
            case .push:
                let ids = (try? device.notes.listNeedingSync().map(\.id)) ?? []
                let accepted = ids.map { #"{"id": "\#($0)", "serverVersion": 1}"# }.joined(separator: ",")
                return .status(200, #"{"accepted": [\#(accepted)], "rejected": []}"#)
            case .pull:
                let deleted = #"{"id": "\#(gone)", "deletedAt": "2026-12-31T09:00:00Z"}"#
                return .status(200, #"{"notes": [], "deletions": [\#(deleted)], \#(Self.page)}"#)
            }
        } }
        return device
    }

    // MARK: - Joining

    /// What an older server says of a note would count for the sealed account.
    @Test(arguments: Entry.allCases, [Request.push, .pull])
    func aDeviceCannotJoinWhileASyncOfVersion1Waits(_ entry: Entry, _ request: Request) async throws {
        let refused = OSAllocatedUnfairLock<Bool?>(initialState: nil)
        let device = try device(at: request) { device in
            let isRefused = (try? device.join()) == nil
            refused.withLock { $0 = isRefused }
        }
        let id = try device.note("mine")
        try await entry.run(device.service)
        #expect(refused.withLock { $0 } == true)
        #expect(try !device.sync.isJoined() && device.stored(id)?.needsSync == false)

        // Asked again, it can
        try device.join()
        #expect(try device.sync.isJoined())
    }

    /// It does without a sync as the notes password changes, and at each unlock.
    @Test func norWhileTheKeyOfVersion1GoesUp() async throws {
        let refused = OSAllocatedUnfairLock<Bool?>(initialState: nil)
        let device = try device(at: .key) { device in
            let isRefused = (try? device.join()) == nil
            refused.withLock { $0 = isRefused }
        }
        try device.sync.savePendingWrappedKey("waiting")
        let client = SyncClient(
            endpoint: device.account.endpoint, apiKey: device.account.apiKey, configuration: device.server.configuration
        )
        try await EnvelopeService.flushPendingWrappedKey(syncClient: client, syncRepo: device.sync)
        #expect(refused.withLock { $0 } == true)
        try device.join()
    }

    /// A file that was asked for can be stored all the same. No server is known to have it then.
    @Test func aFileFromVersion1CountsAsUnsentOnceTheDeviceHasJoined() throws {
        let device = try SealedDevice(joined: false)
        let file = UUID().uuidString.lowercased()
        try device.join()
        try device.files.storeFetchedBlob(id: file, mimeType: "text/plain", size: 1, data: Data("a".utf8), from: nil)
        #expect(try device.files.getBlobToUpload(id: file) != nil)
    }

    @Test func aSyncThatFailedKeepsNobodyFromJoining() async throws {
        let device = try SealedDevice(joined: false)
        try device.note("mine")
        device.server.change { $0.before = { _ in .failure(.notConnectedToInternet) } }
        await #expect(throws: (any Error).self) { try await device.service.sync() }
        try device.join()
    }

    // MARK: - Leaving

    enum Leaving: CaseIterable, Sendable {
        case forGood, forAnother, toComeBack
        /// Registered again without disconnecting first.
        case atOnce

        func act(_ sync: SyncRepository) throws {
            if self != .atOnce { try sync.clearAccount() }
            switch self {
            case .forGood: break
            case .forAnother, .atOnce: try sync.beginAccount(userId: "another")
            case .toComeBack: try sync.beginAccount(userId: "me")
            }
        }
    }

    /// The next account would go on from there, and never hear of its older changes.
    @Test(arguments: [(Entry.sync, Request.key)] + Entry.allCases.flatMap { [($0, .push), ($0, .pull)] }, Leaving.allCases)
    func aSyncStoresNothingOfAnAccountThatWasLeft(_ at: (entry: Entry, request: Request), _ leaving: Leaving) async throws {
        let device = try device(at: at.request) { try? leaving.act($0.sync) }
        try device.note("mine")
        if at.request == .key { try device.sync.savePendingWrappedKey("waiting") }
        try? await at.entry.run(device.service)

        let left = try #require(try device.sync.getMetadata())
        #expect([left.lastSyncAt, left.lastPushAt, left.lastPullAt, left.pullCursor].allSatisfy { $0 == nil })
        #expect(!left.serverKeyOpened && left.pendingWrappedKey == nil)
    }

    @Test(arguments: Entry.allCases) func aSyncKeepsItsPlaceInTheAccount(_ entry: Entry) async throws {
        let device = try device(at: .push) { _ in }
        try device.note("mine")
        try await entry.run(device.service)
        let left = try #require(try device.sync.getMetadata())
        #expect([left.lastSyncAt, left.lastPushAt, left.lastPullAt].allSatisfy { $0 != nil } && left.pullCursor == "theirs")
    }

    @Test(arguments: Leaving.allCases) func aSealedSyncStoresNothingOfItEither(_ leaving: Leaving) async throws {
        let device = try SealedDevice()
        try device.note("mine")
        device.server.change { $0.after = { request, _ in
            if request.name == "v2/sync/pull" {
                try? leaving.act(device.sync)
                if leaving != .forGood { try? device.join() }
            }
            return nil
        } }
        #expect(try await device.syncing().stop == .left)
        #expect(try device.sync.sealedState()?.cursor == nil && device.sync.sealedState()?.lastFullPull == nil)
        #expect(try device.sync.getMetadata()?.lastSyncAt == nil)
        #expect(await device.service.lastSyncAt == nil)
    }
}
