import Foundation
import Testing

@testable import Jottery

/// What a device that is being connected finds out about the account, before anything is stored, and that its first sync is
/// the joining.
@MainActor
@Suite(.lettingGo)
struct SealedConnectTests {
    private typealias Quick = MadeUp.Quick

    private func way(_ device: SealedDevice, password: String = Quick.password, userId: String? = nil) async throws -> WayIn {
        let client = SealedClient(endpoint: device.account.endpoint, apiKey: device.account.apiKey, configuration: device.server.configuration)
        return try await WayIn.find(client, userId: userId ?? device.account.userId, notesPassword: password)
    }

    @Test("A device gets into each account by the way that it has, and a wrong password is refused before anything is stored")
    func theWayIn() async throws {
        let sealed = try SealedDevice.before(vaultsPassword: Quick.password)
        try sealed.accountOpens(with: Quick.password)
        #expect(try await way(sealed) == .syncKey)
        #expect(sealed.server.requests.map(\.step) == ["GET v2/vault"])
        await #expect(throws: SealedDataError.self) { try await way(sealed, password: Quick.nextPassword) }
        // Wrapped for somebody else's account
        await #expect(throws: SealedDataError.self) { try await way(sealed, userId: MadeUp.otherUserId) }

        #expect(try await way(.toUpgrade()) == .masterKey)
        let empty = try SealedDevice.before()
        empty.server.vault(of: empty.account) { $0.empty(at: 0) }
        #expect(try await way(empty) == .firstKey)
        // With today's servers, and those that can't be reached, nothing is as it wasn't
        empty.server.change { $0.isSealedSyncOn = false }
        #expect(try await way(empty) == .masterKey)
        empty.server.change { $0.isOld = true }
        #expect(try await way(empty) == .masterKey)
        empty.server.change { $0.before = { _ in .failure(.notConnectedToInternet) } }
        #expect(try await way(empty) == .masterKey)
    }

    @Test("The first sync of a device that was just connected is the joining, and nothing of the old kind goes up before it")
    func theJoiningIsFirst() async throws {
        let device = try SealedDevice.before(vaultsPassword: Quick.password)
        try device.accountOpens(with: Quick.password)
        try device.plant(ID(1), "from the account", chain: [SealedDevice.hash("one")])
        let app = try await AccountApp(device)
        _ = try device.note("mine")
        app.state.seeToAccount(password: Quick.password) { _ in Issue.record("version 1 keeps the key of a sealed account") }
        await app.account.waitUntilSeen()
        await app.state.triggerSync()
        #expect(Set(app.state.notes.map(\.content)) == ["mine", "from the account"])
        #expect(!app.requests.contains { $0.contains("v1/") })
    }

    @Test("With an account that isn't sealed, the key is looked after as ever") func oldAccountsAreKept() async throws {
        let app = try await AccountApp(.toUpgrade())
        app.device.server.change { $0.isSealedSyncOn = false }
        let isKept = AsyncGate()
        app.state.seeToAccount(password: Quick.password) { _ in await isKept.open() }
        await isKept.wait()
        #expect(app.requests == ["GET v2/vault"])
    }
}
