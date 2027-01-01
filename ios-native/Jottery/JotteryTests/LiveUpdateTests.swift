import Foundation
import os
import Testing

@testable import Jottery

/// The server tells once of what another device has changed, and nothing else syncs by itself while it can. So what it
/// says in the middle of a sync, whose pull may be over by then, has to lead to another.
@Suite(.lettingGo)
struct LiveUpdateTests {
    enum Work: CaseIterable, Sendable { case sync, fullSync, joining, move }

    private static func device(for work: Work) throws -> SealedDevice {
        switch work {
        case .sync, .fullSync: return try SealedDevice()
        case .joining:
            let device = try SealedDevice.before(vaultsPassword: MadeUp.Quick.password)
            try device.accountOpens(with: MadeUp.Quick.password)
            return device
        case .move: return try .toReplace()
        }
    }

    private static func run(_ work: Work, on device: SealedDevice) async throws {
        switch work {
        case .sync: try await device.service.sync()
        case .fullSync: try await device.service.forceFullSync()
        case .joining: _ = await device.service.join(password: MadeUp.Quick.password)
        case .move: _ = await device.service.runMove(MoveOptions(purpose: .replaceKey(newPassword: nil), password: MadeUp.Quick.password))
        }
    }

    /// Runs `act` once, after the pull and before the sync is over.
    private static func inTheMiddle(of device: SealedDevice, _ act: @escaping @Sendable () async -> Void) async {
        let isOver = OSAllocatedUnfairLock(initialState: false)
        await device.service.setPostSyncHandler { changes in
            guard !changes.isFromFailedSync, !isOver.withLock({ let was = $0; $0 = true; return was }) else { return }
            await act()
        }
    }

    @Test("A note that another device sends in the middle of a sync arrives with the next, which follows at once", arguments: Work.allCases)
    func whatCameInTheMiddle(work: Work) async throws {
        func pulls(isTold: Bool) async throws -> Int {
            let device = try Self.device(for: work)
            if isTold {
                await Self.inTheMiddle(of: device) { [service = device.service] in
                    // However many it tells of, one sync is enough
                    for _ in 1...3 { await service.hearOfChange() }
                }
            }
            try await Self.run(work, on: device)
            await device.service.followUp?.value
            #expect(await !device.service.isSyncing)
            return device.server.requests.count { $0.step == "POST v2/sync/pull" }
        }
        let alone = try await pulls(isTold: false)
        #expect(alone > 0)
        #expect(try await pulls(isTold: true) == alone + 1)
    }

    @Test("The note of another device is here after that sync") func theNoteIsHere() async throws {
        let device = try SealedDevice()
        await Self.inTheMiddle(of: device) { [service = device.service] in
            do { try device.plant(ID(7), "from elsewhere", chain: [SealedDevice.hash("one")]) } catch { Issue.record(error) }
            await service.hearOfChange()
        }
        try await device.service.sync()
        await device.service.followUp?.value
        #expect(try device.text(ID(7)) == "from elsewhere")
    }

    enum End: CaseIterable, Sendable { case lock, background }

    @Test("After a lock, a disconnection or a stop of the live updates, nothing syncs on account of them", arguments: End.allCases)
    func nothingFollows(end: End) async throws {
        let device = try SealedDevice()
        await Self.inTheMiddle(of: device) { [service = device.service] in
            await service.hearOfChange()
            switch end {
            case .lock: await service.stop() // as `AppState.teardownSync` does for both
            case .background: await service.stopSSE()
            }
        }
        _ = try? await device.service.sync()
        #expect(await device.service.followUp == nil)
        #expect(device.server.requests.count { $0.step == "POST v2/sync/pull" } == 1)
    }

    @Test("Nothing syncs twice if nothing was told") func noNews() async throws {
        let device = try SealedDevice()
        try await device.service.sync()
        #expect(await device.service.followUp == nil)
    }
}
