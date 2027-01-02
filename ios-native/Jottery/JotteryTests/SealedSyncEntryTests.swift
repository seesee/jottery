import Foundation
import GRDB
import os
import Testing

@testable import Jottery

/// Which sync a device runs, and why one of a sealed account ends before it has begun.
@Suite(.lettingGo) struct SealedSyncEntryTests {

    struct Refusal: Sendable, CustomTestStringConvertible {
        let testDescription: String
        let stop: SealedSyncStop
        let arrange: @Sendable (SealedDevice) throws -> Void

        init(_ name: String, _ stop: SealedSyncStop, _ arrange: @escaping @Sendable (SealedDevice) throws -> Void) {
            (testDescription, self.stop, self.arrange) = (name, stop, arrange)
        }

        private static func answering(_ reply: FakeSealedServer.Reply) -> @Sendable (SealedDevice) throws -> Void {
            { device in device.server.change { $0.before = { $0.name == "v2/vault" ? reply : nil } } }
        }

        static let all: [Refusal] = [
            Refusal("the server is behind", .lowerGeneration) { try $0.join(generation: 2) },
            Refusal("the server is behind, and has another state too", .lowerGeneration) { device in
                try device.join(generation: 2)
                device.server.vault(of: device.account) { $0.state = "legacy" }
            },
            Refusal("the server is ahead", .needsKey) { device in
                device.server.vault(of: device.account) { $0.generation = 2 }
            },
            Refusal("another key", .needsKey) { device in
                device.server.vault(of: device.account) { $0.keyId = String(repeating: "A", count: 22) }
            },
            Refusal("only notes from before", .needsUpgrade) { device in
                device.server.vault(of: device.account) { $0.state = "legacy" }
            },
            Refusal("nothing there", .serverEmpty) { device in
                device.server.vault(of: device.account) { $0.state = "empty" }
            },
            Refusal("an older server", .oldServer) { $0.server.change { $0.isOld = true } },
            Refusal("a revoked key", .revoked) { $0.server.revoke($0.account) },
            Refusal("a deactivated account", .disabled) { $0.server.change { $0.isDisabled = true } },
            Refusal("sealed sync switched off", .switchedOff, answering(FakeSealedServer.refuse(403, "sealed_sync_off"))),
            Refusal("busy", .busy(retryAfter: 7), answering(.status(503, "", headers: ["Retry-After": "7"]))),
            Refusal("no connection", .offline, answering(.failure(.notConnectedToInternet))),
            Refusal("a lost connection", .connectionLost, answering(.failure(.networkConnectionLost))),
            Refusal("a time-out", .timedOut(retryAfter: nil), answering(.failure(.timedOut))),
            Refusal("a fault of the server's", .serverFault, answering(.status(500))),
            Refusal("a page of some proxy's", .unreadableReply, answering(.status(200, "<html>"))),
        ]
    }

    /// The first request of a sync says why, and nothing is pushed or pulled after it.
    @Test(arguments: Refusal.all) func endsWithTheReason(_ refusal: Refusal) async throws {
        let device = try SealedDevice()
        let id = try device.note("mine")
        try refusal.arrange(device)
        var outcome: SealedSyncOutcome?
        let requests = try await device.requests { outcome = try await device.syncing() }

        #expect(outcome?.stop == refusal.stop && outcome?.failure == nil)
        #expect(requests.filter { $0 != "v1/sync/status" } == ["v2/vault"])
        #expect(outcome?.pushed == 0 && outcome?.pulled == 0)
        #expect(try device.stored(id)?.needsSync == true)
        #expect(await device.service.lastError == refusal.stop.localizedDescription)
        #expect(await device.service.isSyncing == false)
    }

    @Test func anotherDevicesMoveDoesNotStopIt() async throws {
        let device = try SealedDevice()
        device.server.vault(of: device.account) { $0.isMoving = true }
        try await device.synced()
    }

    /// The account can become another while a sync runs. Then that's the reason, if it lasts.
    @Test func aVaultThatChangesMeanwhile() async throws {
        let device = try SealedDevice()
        device.server.change { $0.before = { $0.name == "v2/sync/pull" ? FakeSealedServer.refuse(409, "vault_changed") : nil } }
        #expect(try await device.syncing().stop == .moving)

        device.server.change { [account = device.account] state in
            state.before = { [server = device.server] request in
                if request.name == "v2/sync/pull" { server.vault(of: account) { $0.generation = 2 } }
                return nil
            }
        }
        #expect(try await device.syncing().stop == .needsKey)
    }

    /// Not once it has joined: by any way in, today's sync is never run, nor its parts.
    @Test func aDeviceThatHasJoinedAsksNothingOfVersion1() async throws {
        let device = try SealedDevice()
        try device.note("mine")
        try device.search("mine")
        let gone = try device.note("gone")
        try device.notes.permanentlyDelete(id: gone, key: SealedDevice.key)
        try device.sync.savePendingWrappedKey("waiting")

        let requests = try await device.requests {
            try await device.service.sync()
            try await device.service.forceFullSync()
            try await device.service.syncAfterSetUp { _ in }
            _ = try await device.service.push()
            _ = try await device.service.pull()
        }
        #expect(!requests.isEmpty && requests.allSatisfy { $0.hasPrefix("v2/") })
        #expect(try device.sync.getMetadata()?.lastSyncAt == nil)
        #expect(try device.sync.getMetadata()?.pendingWrappedKey == "waiting")
    }

    /// And one that hasn't asks nothing of version 2, whichever way it goes.
    @Test func aDeviceThatHasNotJoinedAsksNothingOfVersion2() async throws {
        let device = try SealedDevice(joined: false)
        try device.note("mine")
        let requests = await device.requests {
            _ = try? await device.service.sync()
            try? await device.service.forceFullSync()
            try? await device.service.syncAfterSetUp { _ in }
        }
        #expect(!requests.isEmpty && requests.allSatisfy { $0.hasPrefix("v1/") })
        #expect(await device.service.sealedOutcome == nil)
    }

    /// When the server gets to a push that the app gave up waiting for.
    enum Arrival: CaseIterable, Sendable { case never, beforeTheNext, afterTheNext }

    /// Nobody waits for the question about the vault, and the sync of version 1 goes on as ever.
    @MainActor
    @Test("While sealed sync is off, a server too slow to answer costs no text and leaves nothing behind", arguments: Arrival.allCases)
    func aSlowServerWithSealedSyncOff(_ arrival: Arrival) async throws {
        let app = try await AccountApp(.toUpgrade { _ in })
        let (device, late) = (app.device, OSAllocatedUnfairLock(initialState: FakeSealedServer.Request?.none))
        device.server.change { $0.isSealedSyncOn = false }
        func syncs() async throws {
            try? await device.service.sync()
            #expect(await !app.account.followUp(password: MadeUp.Quick.password))
            #expect(app.account.need == .nothing && app.account.topCard == nil && app.account.settingsCards.isEmpty)
        }
        func sealedRows() throws -> [String: [Row]] {
            try TestVaults.everyRow(device.db).filter { $0.key.contains("sealed") || $0.key.contains("pending") || $0.key.contains("move") }
        }
        let rows = try sealedRows()
        let id = try device.note("first")
        try await syncs()

        try device.edit(id, "second")
        device.server.change { $0.before = { request in
            if request.name == "v1/sync/push" { late.withLock { $0 = request } }
            return .failure(.timedOut)
        } }
        try await syncs()
        device.server.change { $0.before = { _ in nil } }
        let held = try #require(late.withLock { $0 })

        try device.edit(id, "third")
        if arrival == .beforeTheNext { device.server.carryOut(held) }
        try await syncs()
        if arrival == .afterTheNext { device.server.carryOut(held) }
        try await syncs()

        #expect(try device.text(id) == "third")
        let other = try device.anotherBefore()
        try await other.service.sync()
        #expect(try other.text(id) == "third")
        #expect(try rows.isEmpty == false && sealedRows() == rows)
        #expect(app.requests.filter { $0.contains(" v2/") }.allSatisfy { $0 == "GET v2/vault" })
    }

    /// A sync that waits in the middle of a page until the gate opens.
    private func midway(_ device: SealedDevice) async throws -> (gate: AsyncGate, sync: Task<Void, Never>) {
        try device.plant(UUID().uuidString.lowercased(), "theirs", chain: [SyncKeys.newToken()])
        let (gate, isWaiting) = (AsyncGate(), OSAllocatedUnfairLock(initialState: false))
        device.around.state.withLock { $0.typing = {
            isWaiting.withLock { $0 = true }
            await gate.wait()
        } }
        let sync = Task { _ = try? await device.syncing() }
        await waitUntil { isWaiting.withLock { $0 } }
        return (gate, sync)
    }

    /// Setting up says what it's at also while it waits for a sync that runs.
    @Test func settingUpSaysSoWhileItWaits() async throws {
        let device = try SealedDevice()
        let (gate, running) = try await midway(device)
        let steps = OSAllocatedUnfairLock(initialState: [SyncService.SetUpStep]())
        let setUp = Task { try await device.service.syncAfterSetUp { step in steps.withLock { $0.append(step) } } }
        await waitUntil { !steps.withLock { $0 }.isEmpty }
        #expect(steps.withLock { $0 } == [.push])
        await gate.open()
        try await setUp.value
        await running.value
        #expect(steps.withLock { $0 } == [.push, .finish])
    }

    /// A lock ends it, and that's no success.
    @Test func settingUpThatIsStoppedIsNotDone() async throws {
        let device = try SealedDevice()
        let (gate, running) = try await midway(device)
        let setUp = Task { try await device.service.syncAfterSetUp { _ in } }
        await device.service.stop()
        await gate.open()
        await #expect(throws: CancellationError.self) { try await setUp.value }
        await running.value

        let old = try SealedDevice(joined: false)
        await old.service.stop()
        await #expect(throws: CancellationError.self) { try await old.service.syncAfterSetUp { _ in } }
    }

    /// The key that version 1 has on the server isn't the one that opens a sealed account.
    @MainActor @Test func theWrappedKeyOfVersion1IsLeftAlone() async throws {
        let server = FakeSealedServer()
        let account = server.account()
        let state = try TestVaults.makeState()
        try await state.createVault(password: "notes-password-correct-horse")
        let (syncRepo, key) = (try #require(state.syncRepo), try #require(state.keyManager.masterKey))
        try syncRepo.beginAccount(userId: "someone")
        try syncRepo.join(syncKey: ChangeVault.syncKey, generation: 1, keyId: ChangeVault.syncKeys.keyId, keyUpdatedAt: nil, key: key)
        state.settings.syncEnabled = true
        let client = SyncClient(endpoint: account.endpoint, apiKey: account.apiKey, configuration: server.configuration)
        state.syncClient = client

        #expect(await EnvelopeService.tryEnvelopeSetup(appState: state, password: "notes-password-correct-horse", masterKey: key))
        await state.checkAccountKeyAfterBiometricUnlock()
        #expect(!state.needsNotesPasswordForAccountKey)
        // Still to be done, once there is a way
        #expect(try await EnvelopeService.waitingKey(
            syncRepo: syncRepo, newPassword: MadeUp.nextPassword, masterKeyData: Data(count: 32)
        ) == nil)
        try syncRepo.savePendingWrappedKey("from before")
        try await EnvelopeService.flushPendingWrappedKey(syncClient: client, syncRepo: syncRepo)
        #expect(try syncRepo.getMetadata()?.pendingWrappedKey == "from before")
        #expect(server.requests.isEmpty)
    }

    @Test func aBusyServerIsLeftAloneForAsLongAsItSaid() async throws {
        let device = try SealedDevice()
        device.server.change { $0.before = { _ in .status(503, "", headers: ["Retry-After": "600"]) } }
        try await device.syncing()
        device.server.change { $0.before = { _ in nil } }
        let requests = try await device.requests { () async throws in
            #expect(try await device.service.sync().wasSkipped)
        }
        #expect(requests.isEmpty)

        #expect(SyncRetry.delay(after: SealedSyncStop.busy(retryAfter: 600), attempt: 0) == 600)
        #expect(SyncRetry.delay(after: SealedSyncStop.timedOut(retryAfter: nil), attempt: 1) == 10)
        #expect(SyncRetry.delay(after: SealedSyncStop.needsKey, attempt: 0) == nil)
    }

    // MARK: - Locking and leaving

    /// A request under way ends at once, and nothing is stored after it.
    /// The answer has come, but the app locks before it's stored.
    @Test func nothingIsStoredAfterALock() async throws {
        let other = try SealedDevice()
        let theirs = try other.note("theirs")
        try await other.synced()
        let device = try other.another()
        let running = OSAllocatedUnfairLock<SealedSync?>(initialState: nil)
        let sync = try SealedSync(
            db: device.db, key: SealedDevice.key, endpoint: device.account.endpoint, apiKey: device.account.apiKey,
            surroundings: SealedSurroundings(configuration: device.server.configuration, passes: { moment in
                if case .beforeStoring = moment { running.withLock { $0 }?.stop() }
            }),
            absentFiles: AbsentFiles()
        )
        running.withLock { $0 = sync }
        #expect(await sync.run().stop == .locked)
        #expect(try device.stored(theirs) == nil && device.sync.sealedState()?.cursor == nil)
        running.withLock { $0 = nil }
    }

    @Test func lockingEndsIt() async throws {
        let device = try SealedDevice()
        let id = try device.note("mine")
        device.server.change { $0.before = { [service = device.service] request in
            guard request.name == "v2/sync/push" else { return nil }
            Task { await service.stop() }
            return .never
        } }
        #expect(try await device.syncing().stop == .locked)
        #expect(try device.stored(id)?.needsSync == true)

        // The next service goes on from there
        device.server.change { $0.before = { _ in nil } }
        let next = device.reopened()
        #expect(try await next.synced().pushed > 0)
        #expect(try next.stored(id)?.needsSync == false)
    }

    /// Before the vault's key changes, the service is waited for, however long a file may take.
    @Test func shuttingDownDoesNotWaitForAnAnswer() async throws {
        let device = try SealedDevice()
        try device.note("mine")
        let (arrived, arriving) = AsyncStream<Void>.makeStream()
        device.server.change { $0.before = { request in
            guard request.name == "v2/sync/push" else { return nil }
            arriving.yield()
            return .never
        } }
        let sync = Task {
            defer { arriving.finish() }
            return try? await device.service.sync()
        }
        for await _ in arrived { break }
        #expect(await device.service.shutDown())
        #expect(await sync.value == nil)
    }

    /// What was asked in one joining is no answer in another.
    @Test func leavingEndsIt() async throws {
        for joinsAgain in [false, true] {
            let device = try SealedDevice()
            let id = try device.note("mine")
            device.server.change { $0.after = { request, _ in
                if request.name == "v2/sync/push" {
                    try? device.sync.leave()
                    if joinsAgain { try? device.join() }
                }
                return nil
            } }
            let outcome = try await device.syncing()
            #expect(outcome.stop == .left)
            #expect(try device.stored(id)?.needsSync == true)
            #expect(try device.sync.sealedState()?.cursor == nil)
        }
    }

    @Test func onlyOneRunsAtATime() async throws {
        let device = try SealedDevice()
        let (arrived, arriving) = AsyncStream<Void>.makeStream()
        device.server.change { $0.before = { request in
            if request.name == "v2/vault" { arriving.yield() }
            return nil
        } }
        let first = Task {
            defer { arriving.finish() }
            return try await device.service.sync()
        }
        for await _ in arrived { break }
        let second = try await device.service.sync()
        let skipped = [try await first.value, second].filter(\.wasSkipped).count
        let vaults = device.server.requests.filter { $0.name == "v2/vault" }.count
        #expect(vaults + skipped == 2)
    }
}
