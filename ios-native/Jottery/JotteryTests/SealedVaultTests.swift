import CryptoKit
import Foundation
import GRDB
import os
import Testing

@testable import Jottery

/// The key of a sealed account, and what the account is to this device: how it's read, the first key, and
/// what a change of the notes password owes the server.
@Suite(.lettingGo)
@MainActor
struct SealedVaultTests {
    private typealias Situation = SealedJoinRules.Situation

    private let key = SealedDevice.key

    // MARK: - Situations

    private func situation(_ device: SealedDevice) async throws -> Situation {
        try await device.service.sealedVault().readSituation().situation
    }

    struct Case: Sendable, CustomTestStringConvertible {
        let situation: SealedJoinRules.Situation
        let testDescription: String
        var joined = true
        /// What a sync says of it, if this device has joined.
        var stop: SealedSyncStop?
        let make: @Sendable (SealedDevice) throws -> Void
    }

    nonisolated static func vault(_ change: @escaping @Sendable (inout FakeSealedServer.Vault) -> Void) -> @Sendable (SealedDevice) throws -> Void {
        { device in device.server.vault(of: device.account, change) }
    }

    nonisolated static let cases: [Case] = [
        Case(situation: .oldServer, testDescription: "no version 2", stop: .oldServer) { $0.server.change { $0.isOld = true } },
        Case(situation: .oldServer, testDescription: "no version 2, not joined", joined: false) { $0.server.change { $0.isOld = true } },
        Case(situation: .lowerGeneration, testDescription: "put back", stop: .lowerGeneration, make: { device in
            try device.join(generation: 4)
        }),
        Case(situation: .lowerGeneration, testDescription: "put back to before the upgrade", stop: .lowerGeneration, make: vault {
            ($0.state, $0.generation) = ("legacy", 0)
        }),
        Case(situation: .lowerGeneration, testDescription: "put back to before it was seen, not joined", joined: false) { device in
            try device.write { try SyncRepository.hasSeen(2, in: $0) }
        },
        Case(situation: .committed, testDescription: "a move that went through", stop: .needsKey) { device in
            try device.pend(ChangeVault.otherSyncKey, .replace, generation: 2)
            try vault { ($0.generation, $0.keyId) = (2, ChangeVault.otherKeyId) }(device)
        },
        Case(situation: .current, testDescription: "as it was joined") { _ in },
        // It may never have been committed
        Case(situation: .current, testDescription: "with a move of its own under way") {
            try $0.pend(ChangeVault.otherSyncKey, .replace, generation: 2)
        },
        Case(situation: .needsKey, testDescription: "another key", stop: .needsKey, make: vault {
            ($0.generation, $0.keyId) = (2, ChangeVault.otherKeyId)
        }),
        Case(situation: .needsKey, testDescription: "another generation of the same key", stop: .needsKey, make: vault { $0.generation = 2 }),
        Case(situation: .needsKey, testDescription: "sealed, not joined", joined: false) { _ in },
        Case(situation: .needsUpgrade, testDescription: "from before", joined: false, make: vault { ($0.state, $0.generation) = ("legacy", 0) }),
        Case(situation: .needsUpgrade, testDescription: "from before, at its generation", stop: .needsUpgrade, make: vault { $0.state = "legacy" }),
        Case(situation: .serverEmpty, testDescription: "emptied", stop: .serverEmpty, make: vault { $0.empty(at: 2) }),
        Case(situation: .serverEmpty, testDescription: "emptied, synced as today", joined: false) { device in
            try vault { $0.empty(at: 0) }(device)
            try device.sync.updateLastSync(at: "2026-05-01T10:00:00.000Z")
        },
        Case(situation: .serverEmpty, testDescription: "emptied, joined once") { device in
            try vault { $0.empty(at: 1) }(device)
            try device.sync.clearAccount()
            try device.sync.beginAccount(userId: device.account.userId)
        },
        Case(situation: .newAccount, testDescription: "new", joined: false, make: vault { $0.empty(at: 0) }),
        Case(situation: .newAccount, testDescription: "new, and another was joined once") { device in
            try vault { $0.empty(at: 0) }(device)
            try device.sync.beginAccount(userId: MadeUp.otherUserId)
        },
    ]

    @Test(arguments: cases) func theSituationIsWhatTheServerSays(_ one: Case) async throws {
        let device = try SealedDevice(joined: one.joined)
        try one.make(device)
        #expect(try await situation(device) == one.situation)
        // Nor does having asked change it
        #expect(try await situation(device) == one.situation)
        #expect(Set(device.server.requests.map(\.name)).isSubset(of: ["v2/vault", "v1/sync/status"]))
        guard try device.sync.isJoined() else { return }
        #expect(try await device.syncing().stop == one.stop)
    }

    /// What is asked of an account isn't an answer about the next one.
    @Test func anAnswerForAnAccountThatWasLeftIsNotStored() async throws {
        let device = try SealedDevice(joined: false)
        let service = try await device.service.sealedVault()
        device.server.change { [sync = device.sync] state in
            state.before = { _ in try? sync.beginAccount(userId: MadeUp.otherUserId); return nil }
        }
        await #expect(throws: SealedSyncStop.left) { try await service.readSituation() }
        #expect(try device.sync.seenGeneration(userId: MadeUp.otherUserId) == 0)
        #expect(try device.sync.seenGeneration(userId: device.account.userId) == 0)
    }

    // MARK: - The highest generation

    @Test func theHighestGenerationIsKeptForEachAccount() async throws {
        let device = try SealedDevice(joined: false)
        let (sync, user) = (device.sync, device.account.userId)
        func seen() throws -> [Int] { [try sync.seenGeneration(userId: user), try sync.seenGeneration(userId: MadeUp.otherUserId)] }
        func server(_ state: String, _ generation: Int) { device.server.vault(of: device.account) { ($0.state, $0.generation) = (state, generation) } }

        // Only a sealed copy counts, and a reply alone is no proof of more than that it is one
        for state in ["legacy", "empty"] {
            server(state, 9)
            _ = try await situation(device)
            #expect(try seen() == [0, 0])
        }
        server("ready", 3)
        #expect(try await situation(device) == .needsKey)
        #expect(try seen() == [1, 0])
        try device.join(generation: 5)
        #expect(try seen() == [5, 0])
        server("ready", 4)
        #expect(try await situation(device) == .lowerGeneration)
        try device.join(generation: 4)
        #expect(try seen() == [5, 0])

        try sync.leave()
        try sync.clearAccount()
        #expect(try seen() == [5, 0])
        try sync.beginAccount(userId: MadeUp.otherUserId)
        #expect(try await situation(device) == .needsKey)
        #expect(try seen() == [5, 1])
        try sync.beginAccount(userId: user)
        #expect(try await situation(device) == .lowerGeneration)
        #expect(try device.reopened().sync.seenGeneration(userId: user) == 5)
    }

    /// One reply that names a generation nobody will ever reach doesn't stop this device for good.
    @Test(arguments: [true, false]) func aGenerationThatIsOnlyClaimedIsForgotten(joined: Bool) async throws {
        let device = try SealedDevice(joined: joined)
        if joined { try await device.synced() }
        device.server.vault(of: device.account) { $0.generation = 1 << 40 }
        #expect(try await situation(device) == .needsKey)
        device.server.vault(of: device.account) { $0.generation = 1 }
        #expect(try await situation(device) == (joined ? .current : .needsKey))
        #expect(try device.sync.seenGeneration(userId: device.account.userId) == 1)
        if joined { try await device.synced() }
    }

    /// It was sealed when this device first looked, whoever had it put back since.
    @Test(arguments: [true, false]) func anAccountThatWasSealedIsNotUpgradedAgain(joined: Bool) async throws {
        let device = try SealedDevice(joined: joined)
        #expect(try await situation(device) == (joined ? .current : .needsKey))
        device.server.vault(of: device.account) { ($0.state, $0.generation) = ("legacy", 0) }
        #expect(try await situation(device) == .lowerGeneration)
        try device.sync.clearAccount()
        try device.sync.beginAccount(userId: device.account.userId)
        #expect(try await situation(device) == .lowerGeneration)
    }

    /// A wrapped key says itself which generation it is for, and only who knows the password could write it.
    @Test func aKeyThatOpensProvesItsGeneration() async throws {
        let device = try SealedDevice(joined: false)
        let user = device.account.userId
        let wrapped = try WrappedSyncKey.wrap(ChangeVault.syncKey, password: MadeUp.password, userId: user, generation: 4)
        device.server.vault(of: device.account) { ($0.generation, $0.wrappedKey) = (4, wrapped) }
        let service = try await device.service.sealedVault()
        var vault = try #require(try await service.readSituation().vault)
        await #expect(throws: SealedDataError.wrongPassword) { try await service.openSyncKey(of: vault, password: MadeUp.nextPassword) }
        #expect(try device.sync.seenGeneration(userId: user) == 1)
        #expect(try await service.openSyncKey(of: vault, password: MadeUp.password) == ChangeVault.syncKey)
        #expect(try device.sync.seenGeneration(userId: user) == 4)

        // Another key than the vault names
        device.server.vault(of: device.account) { $0.keyId = ChangeVault.otherKeyId }
        vault = try #require(try await service.readSituation().vault)
        await #expect(throws: SealedDataError.unsupportedKey) { try await service.openSyncKey(of: vault, password: MadeUp.password) }
    }

    // MARK: - When the key was written

    private func keyUpdatedAt(_ device: SealedDevice) throws -> String? { try device.read(SyncRepository.keyUpdatedAt) }

    /// Something else has stored a later time while this waited for its answer.
    @Test(arguments: ["GET", "PUT"]) func aLateAnswerPutsNoOlderTimeBack(method: String) async throws {
        let device = try SealedDevice()
        try await device.synced()
        #expect(try keyUpdatedAt(device) == "write 1")
        device.server.vault(of: device.account) { $0.write("another") }
        if method == "PUT" {
            try device.write { try SyncRepository.owe(OwedKey(wrapped: "owed", over: nil), in: $0) }
        }
        device.server.change { [db = device.db] state in
            state.before = { request in
                if request.method == method {
                    try? db.dbPool.write { try $0.execute(sql: "UPDATE sealed_sync SET key_updated_at = 'write 9'") }
                }
                return nil
            }
        }
        let service = try await device.service.sealedVault()
        if method == "GET" { _ = try await service.readSituation() } else { #expect(try await service.sendOwedKey() == .sent) }
        #expect(try keyUpdatedAt(device) == "write 9")
    }

    // MARK: - Opening

    /// One with fewer iterations could be guessed at, one with more would never end, and one of another
    /// generation or user was put there by the server.
    @Test func onlyTheOneTextOfThisVeryVaultOpens() async throws {
        let (user, password) = (MadeUp.userId, MadeUp.password)
        let wrapped = try WrappedSyncKey.wrap(ChangeVault.syncKey, password: password, userId: user, generation: 3)
        func opening(_ text: String, _ password: String = password, _ user: String = user, _ generation: Int = 3) async -> SealedDataError? {
            do {
                let found = try await SealedVaultService.unwrapSyncKey(text, password: password, userId: user, generation: generation)
                #expect(found == ChangeVault.syncKey)
                return nil
            } catch {
                return error as? SealedDataError
            }
        }
        #expect(await opening(wrapped) == nil)
        for other in [
            wrapped.replacingOccurrences(of: "1000000", with: "99999"), wrapped.replacingOccurrences(of: "1000000", with: "10000001"),
            wrapped.replacingOccurrences(of: ",", with: ", "), wrapped + " ", "opaque",
        ] {
            #expect(await opening(other) == .unsupportedKey)
        }
        #expect(await opening(wrapped, MadeUp.nextPassword) == .wrongPassword)
        #expect(await opening(wrapped, password, MadeUp.otherUserId) == .wrongPassword)
        #expect(await opening(wrapped, password, user, 4) == .wrongPassword)
    }

    // MARK: - The first key

    private func emptyAccount(at generation: Int = 0) throws -> SealedDevice {
        let device = try SealedDevice(joined: false)
        device.server.vault(of: device.account) { $0.empty(at: generation) }
        return device
    }

    private func putFirstKey(_ device: SealedDevice) async throws -> Situation? {
        switch try await device.service.sealedVault().putFirstKey(password: MadeUp.password) {
        case .stored: nil
        case .needsPassword: .committed
        case .notEmpty(let standing): standing.situation
        }
    }

    private func writes(_ device: SealedDevice) -> [FakeSealedServer.KeyBody] {
        device.server.requests.filter { $0.name == "v2/vault" && $0.method == "PUT" }.compactMap(\.keyWrite)
    }

    /// Whether the server has this device's pending key, and it opens with the password.
    private func expectStored(_ device: SealedDevice, generation: Int = 1, at location: SourceLocation = #_sourceLocation) async throws {
        let pending = try #require(try device.sync.pendingKey(key: key), sourceLocation: location)
        let vault = device.server.vault(of: device.account)
        #expect(pending.generation == generation && vault.generation == generation, sourceLocation: location)
        #expect(vault.state == "ready" && vault.keyId == pending.keyId && pending.purpose == .first, sourceLocation: location)
        #expect(try await SealedVaultService.unwrapSyncKey(
            vault.wrappedKey, password: MadeUp.password, userId: device.account.userId, generation: generation
        ) == pending.syncKey, sourceLocation: location)
        #expect(try await situation(device) == .committed, sourceLocation: location)
    }

    @Test func aNewAccountGetsAKeyOfItsOwn() async throws {
        let device = try emptyAccount()
        let isPendingFirst = OSAllocatedUnfairLock(initialState: false)
        device.server.change { [device] state in
            state.before = { request in
                if request.method == "PUT" {
                    let pending = try? device.sync.pendingKey(key: SealedDevice.key)
                    isPendingFirst.withLock { $0 = pending?.keyId == request.keyWrite?.keyId && pending != nil }
                }
                return nil
            }
        }
        #expect(try await putFirstKey(device) == nil)
        #expect(isPendingFirst.withLock { $0 })
        try await expectStored(device)
        #expect(writes(device).map(\.replace) == [false])
        #expect(try device.sync.seenGeneration(userId: device.account.userId) == 1)

        // It's this device's to join with, and then it's pending no more
        let pending = try #require(try device.sync.pendingKey(key: key))
        try device.sync.join(syncKey: pending.syncKey, generation: pending.generation, keyId: pending.keyId, keyUpdatedAt: nil, key: key)
        #expect(try await situation(device) == .current && device.sync.pendingKey(key: key) == nil)
        let other = try emptyAccount()
        #expect(try await putFirstKey(other) == nil)
        #expect(try other.sync.pendingKey(key: key)?.syncKey != pending.syncKey)
    }

    /// The server has it, and this device doesn't know.
    @Test(arguments: [true, false]) func aFirstKeyWhoseReplyIsLostIsFound(isServerReached: Bool) async throws {
        let device = try emptyAccount()
        let isLost = OSAllocatedUnfairLock(initialState: false)
        device.server.change { state in
            state.after = { request, _ in
                guard request.method == "PUT" || isLost.withLock({ $0 }) && !isServerReached else { return nil }
                isLost.withLock { $0 = true }
                return .failure(.networkConnectionLost)
            }
        }
        if isServerReached {
            #expect(try await putFirstKey(device) == nil)
        } else {
            await #expect(throws: SealedSyncError.connectionLost) { _ = try await putFirstKey(device) }
            let pending = try #require(try device.sync.pendingKey(key: key))
            device.server.change { $0.after = { _, _ in nil } }
            // After a new start
            let again = device.reopened()
            #expect(try await situation(again) == .committed)
            #expect(try await putFirstKey(again) == nil)
            #expect(try again.sync.pendingKey(key: key) == pending)
        }
        try await expectStored(device)
        #expect(writes(device).count == 1)
    }

    /// A first key that arrived, and the app was closed before it could ask.
    private func firstKeyWithoutAReply() async throws -> SealedDevice {
        let device = try emptyAccount()
        device.server.change { [server = device.server] state in
            state.after = { request, _ in request.method == "PUT" ? .failure(.networkConnectionLost) : nil }
            state.before = { request in
                request.method == "GET" && server.requests.contains { $0.method == "PUT" } ? .failure(.notConnectedToInternet) : nil
            }
        }
        await #expect(throws: SealedSyncError.connectionLost) { _ = try await putFirstKey(device) }
        device.server.change { ($0.before, $0.after) = ({ _ in nil }, { _, _ in nil }) }
        return device.reopened()
    }

    /// The key is this device's own, but the server has it under the password of then. A new device would
    /// need that one, and nobody would know. The reply to the second can be lost as well.
    @Test(arguments: [true, false]) func aFirstKeyWhoseReplyWasLostOpensWithThePasswordOfNow(isLostAgain: Bool) async throws {
        var device = try await firstKeyWithoutAReply()
        let pending = try #require(try device.sync.pendingKey(key: key))
        var password = MadeUp.nextPassword
        if isLostAgain {
            device.server.change { $0.after = { request, _ in request.method == "PUT" ? .failure(.networkConnectionLost) : nil } }
            await #expect(throws: SealedSyncError.connectionLost) {
                _ = try await device.service.sealedVault().putFirstKey(password: password)
            }
            device.server.change { $0.after = { _, _ in nil } }
            (device, password) = (device.reopened(), MadeUp.thirdPassword)
        }
        guard case .stored(let time) = try await device.service.sealedVault().putFirstKey(password: password) else {
            Issue.record("it's this device's own key")
            return
        }
        let vault = device.server.vault(of: device.account)
        #expect(time == vault.keyUpdatedAt && vault.keyId == pending.keyId)
        #expect(try await SealedVaultService.unwrapSyncKey(
            vault.wrappedKey, password: password, userId: device.account.userId, generation: 1
        ) == pending.syncKey)
        // Over the one that was looked at, and no other
        #expect(device.server.requests.filter { $0.method == "PUT" }.dropFirst().map { $0.headers["If-Match"] }
            == (isLostAgain ? ["write 2", "write 3"] : ["write 2"]))
        #expect(try device.sync.seenGeneration(userId: device.account.userId) == 1)
    }

    /// Another device has joined with that first key and changed the password. It was later, so it stays,
    /// whether it came before this device looked or only just before it wrote.
    @Test(arguments: [true, false]) func aFirstKeyThatAnotherDeviceHasWrappedSinceIsLeftAlone(isJustBefore: Bool) async throws {
        let device = try await firstKeyWithoutAReply()
        let pending = try #require(try device.sync.pendingKey(key: key))
        let theirs = try WrappedSyncKey.wrap(
            pending.syncKey, password: MadeUp.thirdPassword, userId: device.account.userId, generation: 1
        )
        device.server.change { [server = device.server, account = device.account] state in
            state.before = { request in
                if request.method == (isJustBefore ? "PUT" : "GET"), server.vault(of: account).wrappedKey != theirs {
                    server.vault(of: account) { $0.write(theirs) }
                }
                return nil
            }
        }
        let service = try await device.service.sealedVault()
        guard case .needsPassword(let standing) = try await service.putFirstKey(password: MadeUp.nextPassword) else {
            Issue.record("that password opens nothing")
            return
        }
        #expect(device.server.vault(of: device.account).wrappedKey == theirs)
        #expect(try await service.openSyncKey(of: #require(standing.vault), password: MadeUp.thirdPassword) == pending.syncKey)
        // With that one it's all there
        guard case .stored = try await service.putFirstKey(password: MadeUp.thirdPassword) else {
            Issue.record("it opens")
            return
        }
        #expect(device.server.vault(of: device.account).wrappedKey == theirs)
    }

    /// What this device wrapped of its pending key it still knows once it has joined with it.
    @Test func theKeysMadeBeforeJoiningAreKnownAfterIt() async throws {
        let device = try emptyAccount()
        #expect(try await putFirstKey(device) == nil)
        let pending = try #require(try device.sync.pendingKey(key: key))
        let sent = device.server.vault(of: device.account).wrappedKey
        #expect(pending.made.contains(sent))
        try device.sync.join(
            syncKey: pending.syncKey, generation: 1, keyId: pending.keyId, keyUpdatedAt: "another time", key: key
        )
        #expect(try device.read(SyncRepository.madeKeys) == pending.made)
        let state = try await app(device)
        try await change(state)
        #expect(state.sealedKeySending == .sent)
        // Of another key they say nothing
        try device.pend(ChangeVault.otherSyncKey, .replace, generation: 2, made: MadeKeys().adding("other"))
        try device.join()
        #expect(try device.read(SyncRepository.madeKeys) == MadeKeys())
    }

    @Test func onlyTheLastWrappedKeysAreRemembered() throws {
        var made = MadeKeys()
        for number in 0..<25 { made = made.adding("key \(number)") }
        // One that is there already takes no second place
        made = made.adding("key 7")
        #expect((0..<25).filter { made.contains("key \($0)") } == Array(5..<25))
        made = made.adding("key 25").adding("key 26").adding("key 27")
        #expect(made.contains("key 7") && !made.contains("key 8") && made.digests.count == 20)
        let stored = try made.stored()
        #expect(MadeKeys(stored: stored) == made)
        #expect(try !made.stored().contains("key"))
        #expect(MadeKeys(stored: nil) == MadeKeys() && MadeKeys(stored: "?") == MadeKeys())
    }

    /// The time goes with the key, so a change of the password before the first sync goes over that one only.
    @Test func aPasswordChangedBeforeTheFirstSyncKnowsWhatItGoesOver() async throws {
        let device = try emptyAccount()
        guard case .stored(let time) = try await device.service.sealedVault().putFirstKey(password: MadeUp.password) else {
            Issue.record("the account was empty")
            return
        }
        #expect(time == device.server.vault(of: device.account).keyUpdatedAt)
        let pending = try #require(try device.sync.pendingKey(key: key))
        try device.sync.join(
            syncKey: pending.syncKey, generation: pending.generation, keyId: pending.keyId, keyUpdatedAt: time, key: key
        )
        let state = try await app(device)
        try await change(state)
        #expect(state.sealedKeySending == .sent && device.server.requests.last?.headers["If-Match"] == time)
    }

    /// It didn't arrive, so the same key goes again.
    @Test func aFirstKeyThatDidNotArriveGoesAgain() async throws {
        let device = try emptyAccount()
        device.server.change { $0.before = { $0.method == "PUT" ? .status(503) : nil } }
        await #expect(throws: SealedSyncError.self) { _ = try await putFirstKey(device) }
        let pending = try #require(try device.sync.pendingKey(key: key))
        device.server.change { $0.before = { _ in nil } }
        #expect(try await putFirstKey(device.reopened()) == nil)
        let sent = try #require(try device.sync.pendingKey(key: key))
        #expect(sent.syncKey == pending.syncKey && sent.generation == pending.generation)
        // Either of the two can be what the server has
        #expect(sent.made.digests.count == 2 && sent.made.digests.first == pending.made.digests.first)
        try await expectStored(device)
    }

    @Test(arguments: [true, false]) func aDeviceThatWasQuickerIsJoined(sealed: Bool) async throws {
        let device = try emptyAccount()
        let wasAsked = OSAllocatedUnfairLock(initialState: false)
        device.server.change { [server = device.server, account = device.account] state in
            state.before = { request in
                guard request.method == "PUT", !wasAsked.withLock({ $0 }) else { return nil }
                wasAsked.withLock { $0 = true }
                server.vault(of: account) {
                    ($0.state, $0.generation, $0.keyId) = sealed ? ("ready", 1, ChangeVault.otherKeyId) : ("legacy", 0, "")
                }
                return nil
            }
        }
        #expect(try await putFirstKey(device) == (sealed ? .needsKey : .needsUpgrade))
        // Nothing would ever ask for it
        #expect(try device.sync.pendingKey(key: key) == nil)
        #expect(device.server.vault(of: device.account).keyId != writes(device).first?.keyId)
    }

    @Test func onlyAnEmptyAccountOfAServerThatIsReadyGetsOne() async throws {
        let device = try SealedDevice(joined: false)
        #expect(try await putFirstKey(device) == .needsKey)
        device.server.vault(of: device.account) { $0.empty(at: 0) }
        device.server.change { $0.isSealedSyncOn = false }
        await #expect(throws: SealedSyncError.sealedSyncOff) { _ = try await putFirstKey(device) }
        device.server.change { $0.isOld = true }
        #expect(try await putFirstKey(device) == .oldServer)
        #expect(writes(device).isEmpty)
        #expect(try device.sync.pendingKey(key: key) == nil)

        // A move that nobody ended
        let other = try emptyAccount()
        other.server.vault(of: other.account) { $0.isMoving = true }
        await #expect(throws: SealedSyncError.moveInProgress(SealedMover(device: "Laptop", lastActivity: "2026-06-01T12:00:00Z"))) { _ = try await putFirstKey(other) }
    }

    @Test func theFirstKeyIsAboveEveryGenerationSeen() async throws {
        #expect([(0, 0), (1, 0), (4, 4), (4, 2), (0, 3), (2, 7)].map { SealedVaultService.firstGeneration(emptyAt: $0, highest: $1) }
            == [1, 1, 4, 4, 4, 8])
        let device = try emptyAccount(at: 6)
        #expect(try await putFirstKey(device) == nil)
        try await expectStored(device, generation: 6)
    }

    /// Of a move that no account is waiting for any more.
    @Test func theKeyOfAMoveIsNoFirstKey() async throws {
        let device = try emptyAccount()
        try device.pend(ChangeVault.otherSyncKey, .upgrade, generation: 1)
        #expect(try await putFirstKey(device) == nil)
        #expect(try device.sync.pendingKey(key: key)?.keyId != ChangeVault.otherKeyId)
        try await expectStored(device)
    }

    @Test(arguments: [true, false]) func thePendingKeyGoesWithTheAccountAndWithAJoining(isLeft: Bool) throws {
        let device = try SealedDevice(joined: false)
        try device.pend(ChangeVault.otherSyncKey, .upgrade, generation: 1)
        try device.write { try $0.execute(sql: "INSERT INTO sealed_move_items (kind, id, state) VALUES ('note', 'n', 'taken')") }
        if isLeft { try device.sync.clearAccount() } else { try device.join() }
        #expect(try device.sync.pendingKey(key: key) == nil)
        #expect(try device.read { try Int.fetchOne($0, sql: "SELECT COUNT(*) FROM sealed_move_items") } == 0)
    }

    // MARK: - A change of the password

    /// An app whose vault opens with `MadeUp.password`, on a device that has joined.
    private func app(_ device: SealedDevice, isLegacy: Bool = false) async throws -> AppState {
        let state = try await TypingApp.app(on: device)
        let vault = try #require(state.encryptionRepo)
        let keyData = key.withUnsafeBytes { Data($0) }
        let verification = try CryptoService.serializeEncryptedJSON(
            CryptoService.encryptText(EncryptionMetadata.verificationPlaintext, key: key)
        )
        var metadata = EncryptionMetadata(
            salt: "", iterations: 0, createdAt: "2026-01-01T00:00:00.000Z", algorithm: "AES-256-GCM", verification: verification
        )
        metadata = try EnvelopeService.envelopeMetadata(for: keyData, localPassword: MadeUp.password, current: metadata)
        metadata.verification = verification
        try vault.store(metadata)
        state.settings.syncEnabled = true
        return state
    }

    private func change(_ state: AppState, to password: String = MadeUp.nextPassword, from old: String = MadeUp.password) async throws {
        try await state.changePassword(currentPassword: old, newPassword: password)
        await state.keySending?.value
    }

    private func opens(_ wrapped: String, with password: String, _ device: SealedDevice) async -> Bool {
        (try? await SealedVaultService.unwrapSyncKey(
            wrapped, password: password, userId: device.account.userId, generation: device.account.generation
        )) == ChangeVault.syncKey
    }

    private func serverOpens(with password: String, _ device: SealedDevice) async -> Bool {
        await opens(device.server.vault(of: device.account).wrappedKey, with: password, device)
    }

    @Test(arguments: [true, false]) func aNewPasswordIsSentToTheServer(hasSynced: Bool) async throws {
        let device = try SealedDevice()
        if hasSynced { try await device.synced() }
        let state = try await app(device)
        try await change(state)
        #expect(await serverOpens(with: MadeUp.nextPassword, device))
        #expect(state.sealedKeySending == .sent && state.userErrorMessage == nil)
        #expect(try device.sync.owedKey() == nil)
        #expect(await state.verifyVaultPassword(MadeUp.nextPassword))
        // Over the one that it knows of, or over any
        #expect(writes(device).map(\.replace) == [hasSynced ? nil : true])
        // And that time is the one it knows from then on
        try await change(state, to: MadeUp.thirdPassword, from: MadeUp.nextPassword)
        #expect(device.server.requests.last?.headers["If-Match"] == "write 2")
        #expect(await serverOpens(with: MadeUp.thirdPassword, device))
    }

    /// It waits through a new start, needs no password, and goes before anything else.
    @Test(arguments: [true, false]) func aNewPasswordThatCannotBeSentGoesWithTheNextSync(isSyncOn: Bool) async throws {
        let device = try SealedDevice()
        try await device.synced()
        let state = try await app(device)
        if isSyncOn {
            device.server.change { $0.before = { _ in .failure(.notConnectedToInternet) } }
        } else {
            state.settings.syncEnabled = false
        }
        try await change(state)
        #expect(state.userErrorMessage == (isSyncOn ? L.changePasswordServerKeyPending : nil))
        #expect(await state.verifyVaultPassword(MadeUp.nextPassword))
        let owed = try #require(try device.sync.owedKey())
        #expect(await opens(owed.wrapped, with: MadeUp.nextPassword, device) && owed.over == "write 1")

        device.server.change { $0.before = { _ in nil } }
        let again = device.reopened()
        try again.note("later")
        let before = device.server.requests.count
        #expect(try await again.synced().keySending == .sent)
        #expect(device.server.requests.dropFirst(before).prefix(3).map(\.name) == ["v2/vault", "v2/vault", "v2/sync/push"])
        #expect(writes(device).last?.wrappedKey == owed.wrapped)
        #expect(await serverOpens(with: MadeUp.nextPassword, device))
        #expect(try await again.synced().keySending == .nothingOwed && device.sync.owedKey() == nil)
    }

    /// The server fails for that request alone: the notes go up all the same.
    @Test func aKeyThatTheServerCannotTakeNowKeepsNoNoteFromSyncing() async throws {
        let device = try SealedDevice()
        try await device.synced()
        let state = try await app(device)
        device.server.change { $0.before = { $0.method == "PUT" ? .status(500) : nil } }
        try await change(state)
        let id = try device.note("later")
        let outcome = try await device.syncing()
        #expect(outcome.stop == .serverFault && device.server.held("note", id, in: device.account) != nil)
        #expect(try device.sync.owedKey() != nil)
        device.server.change { $0.before = { _ in nil } }
        try await device.synced()
        #expect(await serverOpens(with: MadeUp.nextPassword, device))
    }

    /// Of two devices that change the password without knowing of each other, the first one's stays.
    @Test func aPasswordChangedElsewhereMeanwhileIsLeftAlone() async throws {
        let device = try SealedDevice()
        try await device.synced()
        let state = try await app(device)
        let theirs = try WrappedSyncKey.wrap(
            ChangeVault.syncKey, password: MadeUp.thirdPassword, userId: device.account.userId, generation: 1
        )
        device.server.vault(of: device.account) { $0.write(theirs) }
        try await change(state)
        #expect(state.sealedKeySending == .passwordChangedElsewhere)
        #expect(device.server.vault(of: device.account).wrappedKey == theirs)
        #expect(try device.sync.owedKey() == nil)
        #expect(try await device.synced().keySending == .nothingOwed)
        #expect(device.server.vault(of: device.account).wrappedKey == theirs)
        // Once the user has confirmed it, this device's goes over that one
        let there = try #require(try await device.service.sealedVault().readSituation().vault?.key?.updatedAt)
        #expect(try await device.service.sealedVault().rewrapSyncKey(password: MadeUp.nextPassword, over: .written(at: there)) == .sent)
        #expect(await serverOpens(with: MadeUp.nextPassword, device))
    }

    /// The first change here came before the other device's, and that one has been seen since. A second
    /// change here doesn't make it known to the user, so it doesn't go over it either.
    @Test func aSecondChangeThatWaitsGoesOverNoMoreThanTheFirst() async throws {
        let device = try SealedDevice()
        try await device.synced()
        let state = try await app(device)
        device.server.change { $0.before = { $0.method == "PUT" ? .status(500) : nil } }
        try await change(state)
        device.server.vault(of: device.account) { $0.write("theirs") }
        _ = try await device.syncing()
        #expect(try device.read { try String.fetchOne($0, sql: "SELECT key_updated_at FROM sealed_sync") } == "write 2")
        try await change(state, to: MadeUp.thirdPassword, from: MadeUp.nextPassword)
        #expect(try device.sync.owedKey()?.over == "write 1")
        device.server.change { $0.before = { _ in nil } }
        #expect(try await device.synced().keySending == .passwordChangedElsewhere)
        #expect(device.server.vault(of: device.account).wrappedKey == "theirs")
    }

    /// Both users typed the same one, as one who changes it on each device does. That's no disagreement.
    @Test(arguments: [true, false]) func theSamePasswordOnTwoDevicesIsNoConflict(isAtHand: Bool) async throws {
        let device = try SealedDevice()
        try await device.synced()
        let state = try await app(device)
        let theirs = try WrappedSyncKey.wrap(
            ChangeVault.syncKey, password: MadeUp.nextPassword, userId: device.account.userId, generation: 1
        )
        device.server.vault(of: device.account) { $0.write(theirs) }
        if !isAtHand { device.server.change { $0.before = { _ in .failure(.notConnectedToInternet) } } }
        try await change(state)
        device.server.change { $0.before = { _ in nil } }
        if isAtHand {
            #expect(state.sealedKeySending == .sent && state.userErrorMessage == nil)
            #expect(try keyUpdatedAt(device) == "write 2")
        } else {
            // Without the password, nobody can tell
            #expect(try await device.synced().keySending == .passwordChangedElsewhere)
        }
        #expect(try device.sync.owedKey() == nil)
        #expect(device.server.vault(of: device.account).wrappedKey == theirs)
    }

    /// The password at hand can be that of an earlier change than the key that waits by now.
    @Test func aPasswordThatIsNoLongerTheVaultsSettlesNothing() async throws {
        let device = try SealedDevice()
        try await device.synced()
        let user = device.account.userId
        func wrap(_ password: String) throws -> String {
            try WrappedSyncKey.wrap(ChangeVault.syncKey, password: password, userId: user, generation: 1)
        }
        let (theirs, owed) = (try wrap(MadeUp.nextPassword), try wrap(MadeUp.thirdPassword))
        device.server.vault(of: device.account) { $0.write(theirs) }
        try device.write { try SyncRepository.owe(OwedKey(wrapped: owed, over: "write 1"), in: $0) }
        #expect(try await device.service.sealedVault().sendOwedKey(password: MadeUp.nextPassword) == .passwordChangedElsewhere)
    }

    /// The vault is still the one that this device has joined, and nobody has written the key.
    @Test(arguments: [(409, "vault_changed"), (409, "key_changed")], [1, 5])
    func aRefusalThatNothingExplainsKeepsWhatIsOwed(_ refusal: (Int, String), times: Int) async throws {
        let device = try SealedDevice()
        try await device.synced()
        let state = try await app(device)
        let left = OSAllocatedUnfairLock(initialState: times)
        device.server.change { $0.before = { request in
            request.method == "PUT" && left.withLock({ $0 -= 1; return $0 >= 0 }) ? FakeSealedServer.refuse(refusal.0, refusal.1) : nil
        } }
        try await change(state)
        #expect(state.sealedKeySending == (times == 1 ? .sent : nil))
        #expect(state.userErrorMessage == (times == 1 ? nil : L.changePasswordServerKeyPending))
        #expect(try (device.sync.owedKey() == nil) == (times == 1))
        #expect(try await device.synced().keySending == (times == 1 ? .nothingOwed : .sent))
        #expect(await serverOpens(with: MadeUp.nextPassword, device))
    }

    /// The password is changed once more while the key of the change before is being refused. What became of
    /// that one is nothing to anybody, and the newer one has an answer of its own.
    @Test(arguments: [true, false]) func aKeyThatIsNoLongerOwedIsNotReported(isVaultChanged: Bool) async throws {
        let device = try SealedDevice()
        try await device.synced()
        func wrap(_ password: String) throws -> String {
            try WrappedSyncKey.wrap(ChangeVault.syncKey, password: password, userId: device.account.userId, generation: 1)
        }
        let (older, newer) = (try wrap(MadeUp.nextPassword), try wrap(MadeUp.thirdPassword))
        try device.write { try SyncRepository.owe(OwedKey(wrapped: older, over: "write 1"), in: $0) }
        let wasRefused = OSAllocatedUnfairLock(initialState: false)
        device.server.change { [server = device.server, account = device.account, db = device.db] state in
            state.before = { request in
                guard request.method == "PUT", !wasRefused.withLock({ $0 }) else {
                    // It's the same vault again by the time that the newer one is sent
                    if request.method == "PUT" { server.vault(of: account) { $0.generation = 1 } }
                    return nil
                }
                wasRefused.withLock { $0 = true }
                server.vault(of: account) { isVaultChanged ? $0.generation = 2 : $0.write("theirs") }
                let over = isVaultChanged ? "write 1" : "write 2"
                try? db.dbPool.write { try SyncRepository.owe(OwedKey(wrapped: newer, over: over), in: $0) }
                return nil
            }
        }
        #expect(try await device.service.sealedVault().sendOwedKey(password: MadeUp.nextPassword) == .sent)
        #expect(device.server.vault(of: device.account).wrappedKey == newer)
        #expect(try device.sync.owedKey() == nil)
    }

    /// The notes don't wait for a server that only ever refuses the key, and it isn't asked for ever.
    @Test(arguments: [true, false], ["key_changed", "vault_changed"])
    func aServerThatAlwaysRefusesTheKeyStillGetsTheNotes(isOurs: Bool, code: String) async throws {
        let device = try SealedDevice()
        try await device.synced()
        let state = try await app(device)
        device.server.change { $0.before = { _ in .failure(.notConnectedToInternet) } }
        try await change(state)
        let owed = try #require(try device.sync.owedKey())
        // One that this device made before, written again each time
        try device.write {
            try SyncRepository.owe(OwedKey(wrapped: "made before", over: nil), in: $0)
            try SyncRepository.owe(owed, in: $0)
        }
        device.server.change { [server = device.server, account = device.account] state in
            state.before = { request in
                guard request.method == "PUT" else { return nil }
                if isOurs { server.vault(of: account) { $0.write("made before") } }
                return FakeSealedServer.refuse(409, code)
            }
        }
        let id = try device.note("later")
        let before = writes(device).count
        #expect(try await device.syncing().stop == .unreadableReply)
        #expect(writes(device).count == before + 5)
        #expect(device.server.held("note", id, in: device.account) != nil)
        #expect(try device.sync.owedKey()?.wrapped == owed.wrapped)
        device.server.change { $0.before = { _ in nil } }
        #expect(try await device.synced().keySending == .sent)
        #expect(await serverOpens(with: MadeUp.nextPassword, device))
    }

    /// Whatever it holds of the time, the text is the one that the server took from it.
    @Test func thisDeviceKnowsItsOwnKeyByItsText() async throws {
        let device = try SealedDevice()
        try await device.synced()
        let state = try await app(device)
        try await change(state)
        try device.write { try $0.execute(sql: "UPDATE sealed_sync SET key_updated_at = 'write 1'") }
        try await change(state, to: MadeUp.thirdPassword, from: MadeUp.nextPassword)
        #expect(state.sealedKeySending == .sent)
        #expect(await serverOpens(with: MadeUp.thirdPassword, device))
    }

    /// Nobody needs to hear of a key for an account that is no longer theirs.
    @Test func nothingIsSaidOfAnAccountThatWasLeftMeanwhile() async throws {
        let device = try SealedDevice()
        let state = try await app(device)
        device.server.change { [sync = device.sync] server in
            server.after = { request, _ in
                if request.method == "PUT" { try? sync.clearAccount() }
                return nil
            }
        }
        try await change(state)
        #expect(state.userErrorMessage == nil && state.sealedKeySending == nil)
    }

    /// The reply to one is lost, and only the next sync finds out. If the password was changed again before
    /// that, what the server has is still this device's own.
    @Test(arguments: [true, false]) func aNewPasswordWhoseReplyWasLostHasArrived(isChangedAgain: Bool) async throws {
        let device = try SealedDevice()
        try await device.synced()
        let state = try await app(device)
        device.server.change { $0.after = { request, _ in request.method == "PUT" ? .failure(.networkConnectionLost) : nil } }
        try await change(state)
        #expect(try await serverOpens(with: MadeUp.nextPassword, device) && device.sync.owedKey() != nil)
        if isChangedAgain {
            device.server.change { $0.before = { _ in .failure(.notConnectedToInternet) } }
            try await change(state, to: MadeUp.thirdPassword, from: MadeUp.nextPassword)
        }
        device.server.change { ($0.before, $0.after) = ({ _ in nil }, { _, _ in nil }) }
        #expect(try await device.reopened().synced().keySending == .sent)
        #expect(await serverOpens(with: isChangedAgain ? MadeUp.thirdPassword : MadeUp.nextPassword, device))
        #expect(try device.sync.owedKey() == nil)
    }

    /// An older server that stood in for a while, say. It may be put right again.
    @Test func anOldServerIsStillOwedTheKey() async throws {
        let device = try SealedDevice()
        try await device.synced()
        let state = try await app(device)
        device.server.change { [server = device.server] state in
            state.before = { request in
                guard request.method == "PUT" else { return nil }
                server.change { $0.isOld = true }
                return FakeSealedServer.refuse(409, "vault_changed")
            }
        }
        try await change(state)
        #expect(state.sealedKeySending == nil && state.userErrorMessage == L.changePasswordServerKeyPending)
        #expect(try device.sync.owedKey() != nil)
        #expect(try await device.syncing().stop == .oldServer)
        device.server.change { ($0.isOld, $0.before) = (false, { _ in nil }) }
        #expect(try await device.synced().keySending == .sent)
        #expect(await serverOpens(with: MadeUp.nextPassword, device))
    }

    @Test(arguments: [true, false]) func aNewPasswordForAKeyThatIsNoLongerTheAccountsIsDropped(isPutBack: Bool) async throws {
        let device = try SealedDevice()
        let state = try await app(device)
        if isPutBack { try device.join(generation: 3) }
        let before = device.server.vault(of: device.account) { vault in
            if !isPutBack { (vault.generation, vault.keyId) = (2, ChangeVault.otherKeyId) }
            return vault.wrappedKey
        }
        try await change(state)
        #expect(device.server.vault(of: device.account).wrappedKey == before)
        // The server may be put right again
        let owed = try device.sync.owedKey()
        #expect((owed != nil) == isPutBack)
        #expect(state.sealedKeySending == (isPutBack ? nil : .vaultChanged))
        #expect(try await device.syncing().stop == (isPutBack ? .lowerGeneration : .needsKey))
    }

    /// The new lock and what is owed are one step: with only the first, the app could be closed in between,
    /// and no device would ever hear of the new password.
    @Test func aPasswordIsChangedTogetherWithWhatIsOwedOrNotAtAll() async throws {
        let device = try SealedDevice()
        let state = try await app(device)
        try device.write {
            try $0.execute(sql: "CREATE TRIGGER stuck BEFORE UPDATE OF owed_key ON sealed_sync BEGIN SELECT RAISE(ABORT, 'disk full'); END")
        }
        await #expect(throws: (any Error).self) { try await change(state) }
        #expect(await state.verifyVaultPassword(MadeUp.password))
        #expect(try device.sync.owedKey() == nil && writes(device).isEmpty)
    }

    /// Closed in between, the app would take its own key for another device's at the next change.
    @Test func aKeyThatWasSentIsSettledTogetherWithItsTimeOrNotAtAll() async throws {
        let device = try SealedDevice()
        try await device.synced()
        let state = try await app(device)
        try device.write {
            try $0.execute(sql: """
                CREATE TRIGGER stuck BEFORE UPDATE OF key_updated_at ON sealed_sync BEGIN SELECT RAISE(ABORT, 'disk full'); END
                """)
        }
        try await change(state)
        #expect(await serverOpens(with: MadeUp.nextPassword, device))
        #expect(try device.sync.owedKey() != nil)
        try device.write { try $0.execute(sql: "DROP TRIGGER stuck") }
        #expect(try await device.synced().keySending == .sent)
        try await change(state, to: MadeUp.thirdPassword, from: MadeUp.nextPassword)
        #expect(state.sealedKeySending == .sent)
        #expect(await serverOpens(with: MadeUp.thirdPassword, device))
    }

    /// What was wrapped is for the account of then.
    @Test func anAccountLeftDuringTheChangeIsOwedNothing() throws {
        let device = try SealedDevice()
        let joining = try #require(try device.read(SyncRepository.joining))
        for leave in [device.sync.leave, { try device.join() }] {
            try leave()
            #expect(throws: AppStateError.vaultBusy) {
                try device.write { try SyncRepository.owe(SyncKeyRewrapped(joining: joining, wrapped: "wrapped"), in: $0) }
            }
        }
        #expect(throws: AppStateError.vaultBusy) { try device.write { try SyncRepository.owe(.notJoined, in: $0) } }
        #expect(try device.sync.owedKey() == nil)
    }

    /// A vault in the old format gets a new master key with a new password.
    @Test func aLegacyVaultOwesTheKeyToo() async throws {
        let state = try await TestVaults.makeLegacyVault(password: MadeUp.password)
        let sync = try #require(state.syncRepo)
        try sync.beginAccount(userId: MadeUp.userId)
        try sync.join(syncKey: ChangeVault.syncKey, generation: 1, keyId: ChangeVault.syncKeys.keyId, keyUpdatedAt: nil, key: #require(state.keyManager.masterKey))
        try await state.changePassword(currentPassword: MadeUp.password, newPassword: MadeUp.nextPassword)
        let owed = try #require(try sync.owedKey())
        #expect(try await SealedVaultService.unwrapSyncKey(
            owed.wrapped, password: MadeUp.nextPassword, userId: MadeUp.userId, generation: 1
        ) == ChangeVault.syncKey)
        #expect(try sync.syncKey(key: #require(state.keyManager.masterKey)) == ChangeVault.syncKey)
    }

    /// Under the vault's new key, as everything else is.
    @Test func aPendingKeySurvivesANewMasterKey() throws {
        let device = try SealedDevice()
        try device.pend(ChangeVault.otherSyncKey, .replace, generation: 2)
        let next = SymmetricKey(size: .bits256)
        try VaultReKeyService.reKey(
            database: device.db, from: key, to: next,
            newMetadata: EncryptionMetadata(salt: "", iterations: 0, createdAt: "2026-01-01T00:00:00.000Z", algorithm: "AES-256-GCM")
        )
        #expect(try device.sync.pendingKey(key: next)?.syncKey == ChangeVault.otherSyncKey)
        #expect(throws: (any Error).self) { try device.sync.pendingKey(key: key) }
    }

    // MARK: - The password changes meanwhile

    /// Holds the first write of the key that comes, until it's let go.
    private final class Held: Sendable {
        private let (came, go) = (DispatchSemaphore(value: 0), DispatchSemaphore(value: 0))
        private let isFirst = OSAllocatedUnfairLock(initialState: true)

        func hold(_ request: FakeSealedServer.Request) {
            guard request.method == "PUT", request.name == "v2/vault",
                  isFirst.withLock({ let was = $0; $0 = false; return was }) else { return }
            came.signal()
            _ = go.wait(timeout: .now() + 120)
        }

        func hasCome() async {
            await withCheckedContinuation { done in
                Thread.detachNewThread { [came] in
                    _ = came.wait(timeout: .now() + 120)
                    done.resume()
                }
            }
        }

        func letGo() { go.signal() }
    }

    /// Whether a new device could join with this password, whatever the account's key.
    private func lets(in password: String, _ device: SealedDevice) async -> Bool {
        let vault = device.server.vault(of: device.account)
        return (try? await SealedVaultService.unwrapSyncKey(
            vault.wrappedKey, password: password, userId: device.account.userId, generation: vault.generation
        )) != nil
    }

    enum Moment: CaseIterable, Sendable { case duringTheRequest, duringOneWhoseReplyIsLost, afterTheAnswer }

    /// Whoever asks again with the password of now, and whoever goes on to join, ends with a server whose
    /// key opens with that one. Until then it's stored that the server is owed it. So it is for a device
    /// that is still joined to what the account was before it was emptied.
    @Test(arguments: Moment.allCases, [(true, false), (false, false), (true, true), (false, true)])
    func aPasswordChangedBeforeJoiningReachesTheServer(moment: Moment, order: (asksAgain: Bool, wasJoined: Bool)) async throws {
        let asksAgain = order.asksAgain
        let device = try order.wasJoined ? await emptiedAccount() : emptyAccount()
        let state = try await app(device)
        let vault = EncryptionRepository(db: device.db)
        let (lock, held) = (try vault.lock(), Held())
        device.server.change { server in
            if moment != .afterTheAnswer { server.before = { held.hold($0); return nil } }
            if moment == .duringOneWhoseReplyIsLost {
                server.after = { request, reply in
                    request.method == "PUT" && request.name == "v2/vault" && FakeSealedServer.isSuccess(reply) ? .failure(.networkConnectionLost) : nil
                }
            }
        }
        let service = try await device.service.sealedVault()
        let sending = Task { try await service.putFirstKey(password: MadeUp.password, lock: lock) }
        if moment == .afterTheAnswer {
            guard case .stored = try await sending.value else { Issue.record("the account was empty"); return }
            try await change(state)
        } else {
            await held.hasCome()
            try await change(state)
            held.letGo()
            await #expect(throws: VaultLockChanged.self) { _ = try await sending.value }
        }
        // The user has heard that new devices still need the password of before, if that is so. A joined device
        // sends what the server is owed by itself, and says nothing of an account that had no key yet
        #expect(state.userErrorMessage == (order.wasJoined ? nil : L.changePasswordServerKeyPending))
        let hasArrived = order.wasJoined && moment == .afterTheAnswer
        #expect(await lets(in: hasArrived ? MadeUp.nextPassword : MadeUp.password, device))
        device.server.change { ($0.before, $0.after) = ({ _ in nil }, { _, _ in nil }) }

        // After a new start, too
        let again = device.reopened()
        let pending = try #require(try again.sync.pendingKey(key: key))
        #expect(throws: VaultLockChanged.self) {
            try again.sync.join(
                syncKey: pending.syncKey, generation: pending.generation, keyId: pending.keyId, keyUpdatedAt: nil,
                key: key, lock: lock
            )
        }
        #expect(try again.sync.isJoined() == order.wasJoined && again.sync.pendingKey(key: key) == pending)
        var time = device.server.vault(of: device.account).keyUpdatedAt
        if asksAgain {
            let found = try await again.service.sealedVault().putFirstKey(password: MadeUp.nextPassword, lock: vault.lock())
            guard case .stored(let written) = found else { Issue.record("it's this device's own key"); return }
            time = written
            #expect(await lets(in: MadeUp.nextPassword, device))
        }
        try again.sync.join(
            syncKey: pending.syncKey, generation: pending.generation, keyId: pending.keyId, keyUpdatedAt: time,
            key: key, lock: vault.lock()
        )
        #expect(try (again.sync.owedKey() == nil) == (asksAgain || hasArrived))
        #expect(try await again.synced().keySending == (asksAgain || hasArrived ? .nothingOwed : .sent))
        #expect(await lets(in: MadeUp.nextPassword, device))
        #expect(try again.sync.owedKey() == nil && again.sync.keyMark() == nil)
    }

    /// A joined device whose account was emptied since.
    private func emptiedAccount() async throws -> SealedDevice {
        let device = try SealedDevice()
        try await device.synced()
        device.server.vault(of: device.account) { $0.empty(at: 2) }
        return device
    }

    private func wrappedOwedOfPending(_ device: SealedDevice) throws -> String? {
        try device.read { try String.fetchOne($0, sql: "SELECT owed_key FROM sealed_move") }
    }

    /// All through a move, a device holds the account's key and the one that is to replace it. Each is wrapped
    /// with the new password and sent for itself, over its own text and no other.
    @Test(arguments: [true, false]) func aPasswordChangedDuringAMoveIsOwedForBothKeys(isOnline: Bool) async throws {
        let device = try SealedDevice()
        try await device.synced()
        let (state, account) = (try await app(device), device.account)
        let (next, nextId) = (ChangeVault.otherSyncKey, ChangeVault.otherKeyId)
        // What was sent of the new key under the password of then
        let sent = try WrappedSyncKey.wrap(next, password: MadeUp.password, userId: account.userId, generation: 2)
        try device.pend(next, .replace, generation: 2, made: MadeKeys().adding(sent))
        if !isOnline { device.server.change { $0.before = { _ in .failure(.notConnectedToInternet) } } }
        try await change(state)
        #expect(state.sealedKeySending == (isOnline ? .sent : nil))
        #expect(state.userErrorMessage == (isOnline ? nil : L.changePasswordServerKeyPending))
        let owed = try #require(try wrappedOwedOfPending(device))
        #expect(try await SealedVaultService.unwrapSyncKey(
            owed, password: MadeUp.nextPassword, userId: account.userId, generation: 2
        ) == next)

        // As long as the account has its old key, that is all it gets
        device.server.change { $0.before = { _ in nil } }
        let service = try await device.service.sealedVault()
        if isOnline {
            try await device.synced()
            let standing = try await service.readSituation()
            guard case .notEmpty = try await service.confirmPendingKey(
                standing, password: MadeUp.nextPassword, lock: EncryptionRepository(db: device.db).lock()
            ) else { Issue.record("the move isn't through"); return }
            #expect(await serverOpens(with: MadeUp.nextPassword, device))
            #expect(Set(writes(device).map(\.keyId)) == [ChangeVault.syncKeys.keyId])
            #expect(try wrappedOwedOfPending(device) == owed)
        }

        // The move goes through
        device.server.vault(of: account) {
            ($0.generation, $0.keyId) = (2, nextId)
            $0.write(sent)
        }
        let time = device.server.vault(of: account).keyUpdatedAt
        try device.sync.join(syncKey: next, generation: 2, keyId: nextId, keyUpdatedAt: time, key: key)
        #expect(try device.sync.owedKey() == OwedKey(wrapped: owed, over: OwedKey.overNoOthers))
        #expect(try await service.sendOwedKey() == .sent)
        #expect(await lets(in: MadeUp.nextPassword, device))
        #expect(try device.sync.owedKey() == nil && device.sync.keyMark() == nil)
    }

    /// Another device's key is in the account by then. What was owed of this one's two is of no use to it.
    @Test func joiningWithAThirdKeyOwesNothingOfTheOthers() async throws {
        let device = try SealedDevice()
        try await device.synced()
        let state = try await app(device)
        try device.pend(ChangeVault.otherSyncKey, .replace, generation: 2)
        device.server.change { $0.before = { _ in .failure(.notConnectedToInternet) } }
        try await change(state)
        #expect(try device.sync.owedKey() != nil && wrappedOwedOfPending(device) != nil)
        let third = WrappedSyncKey.generate()
        try device.sync.join(
            syncKey: third, generation: 2, keyId: SyncKeys(syncKey: third).keyId, keyUpdatedAt: nil, key: key
        )
        #expect(try device.sync.owedKey() == nil && wrappedOwedOfPending(device) == nil && device.sync.keyMark() == nil)
    }

    /// The account has neither of this device's keys, or is empty and there is none to come. There's no later
    /// to promise it then.
    @Test(arguments: [true, false]) func nothingIsPromisedToAnAccountThatGetsNoKey(isEmpty: Bool) async throws {
        let device = try isEmpty ? await emptiedAccount() : SealedDevice()
        if !isEmpty { try await device.synced() }
        let state = try await app(device)
        if !isEmpty {
            try device.pend(ChangeVault.otherSyncKey, .replace, generation: 2)
            let id = try SyncKeys(syncKey: WrappedSyncKey.generate()).keyId
            device.server.vault(of: device.account) { ($0.generation, $0.keyId) = (2, id) }
        }
        try await change(state)
        #expect(state.sealedKeySending == .vaultChanged && state.userErrorMessage == nil)
    }

    enum Arrived: CaseIterable, Sendable { case ownText, lostReply, sameElsewhere, anotherElsewhere }

    /// The account has the pending key, which this device hasn't joined with yet. It gets the new password at
    /// once all the same, and what the user hears goes by what the server has. So it is if this device's copy
    /// of the other key can't be read.
    @Test(arguments: Arrived.allCases, [true, false])
    func aNewPasswordReachesAnAccountThatHasThePendingKey(arrived: Arrived, isDamaged: Bool) async throws {
        let device = try await emptiedAccount()
        let state = try await app(device)
        _ = try await device.service.sealedVault().putFirstKey(password: MadeUp.password)
        let pending = try #require(try device.sync.pendingKey(key: key))
        if isDamaged { try device.write { try $0.execute(sql: "UPDATE sealed_sync SET sync_key = 'damaged'") } }
        func wrap(_ password: String) throws -> String {
            try WrappedSyncKey.wrap(
                pending.syncKey, password: password, userId: device.account.userId, generation: pending.generation
            )
        }
        switch arrived {
        case .ownText: break
        case .lostReply:
            device.server.change { $0.after = { request, reply in
                request.method == "PUT" && FakeSealedServer.isSuccess(reply) ? .failure(.networkConnectionLost) : nil
            } }
        case .sameElsewhere: let theirs = try wrap(MadeUp.nextPassword); device.server.vault(of: device.account) { $0.write(theirs) }
        case .anotherElsewhere: let theirs = try wrap(MadeUp.thirdPassword); device.server.vault(of: device.account) { $0.write(theirs) }
        }
        let before = device.server.vault(of: device.account).wrappedKey
        try await change(state)

        let isTheirs = arrived == .anotherElsewhere
        #expect(await lets(in: isTheirs ? MadeUp.thirdPassword : MadeUp.nextPassword, device))
        if arrived == .lostReply {
            #expect(state.userErrorMessage == L.changePasswordServerKeyPending && state.sealedKeySending == nil)
            device.server.change { $0.after = { _, _ in nil } }
            // It had arrived, which the next one finds
            #expect(try await device.service.sealedVault().sendPendingKey() == .sent)
        } else {
            #expect(state.userErrorMessage == nil && state.sealedKeySending == (isTheirs ? .passwordChangedElsewhere : .sent))
        }
        if arrived == .sameElsewhere || isTheirs { #expect(device.server.vault(of: device.account).wrappedKey == before) }
        #expect(try (wrappedOwedOfPending(device) == nil) == !isTheirs)

        try device.sync.join(
            syncKey: pending.syncKey, generation: pending.generation, keyId: pending.keyId,
            keyUpdatedAt: device.server.vault(of: device.account).keyUpdatedAt, key: key
        )
        #expect(try await device.synced().keySending == (isTheirs ? .passwordChangedElsewhere : .nothingOwed))
        #expect(await lets(in: isTheirs ? MadeUp.thirdPassword : MadeUp.nextPassword, device))
    }

    /// The user was told that the server will have it later. A sync sends it, though it can do nothing else yet.
    @Test func aNewPasswordOfThePendingKeyThatCannotBeSentGoesWithTheNextSync() async throws {
        let device = try await emptiedAccount()
        let state = try await app(device)
        _ = try await device.service.sealedVault().putFirstKey(password: MadeUp.password)
        device.server.change { $0.before = { _ in .failure(.notConnectedToInternet) } }
        try await change(state)
        #expect(state.userErrorMessage == L.changePasswordServerKeyPending)
        #expect(await lets(in: MadeUp.password, device))

        device.server.change { $0.before = { _ in nil } }
        let outcome = try await device.reopened().syncing()
        #expect(outcome.stop == .needsKey && outcome.keySending == .sent)
        #expect(await lets(in: MadeUp.nextPassword, device))
        #expect(try wrappedOwedOfPending(device) == nil)
        let count = writes(device).count
        #expect(try await device.syncing().keySending == .nothingOwed && writes(device).count == count)
    }

    /// The password is changed once more while the key of the change before is on its way.
    @Test func aPendingKeyThatIsNoLongerOwedSettlesNothing() async throws {
        let device = try await emptiedAccount()
        let state = try await app(device)
        _ = try await device.service.sealedVault().putFirstKey(password: MadeUp.password)
        let pending = try #require(try device.sync.pendingKey(key: key))
        let newer = try WrappedSyncKey.wrap(
            pending.syncKey, password: MadeUp.thirdPassword, userId: device.account.userId, generation: pending.generation
        )
        let isFirst = OSAllocatedUnfairLock(initialState: true)
        device.server.change { [db = device.db] server in
            server.before = { request in
                if request.method == "PUT", isFirst.withLock({ let was = $0; $0 = false; return was }) {
                    try? db.dbPool.write { try $0.execute(sql: "UPDATE sealed_move SET owed_key = ?", arguments: [newer]) }
                }
                return nil
            }
        }
        try await change(state)
        #expect(device.server.vault(of: device.account).wrappedKey == newer)
        #expect(try wrappedOwedOfPending(device) == nil)
    }

    // MARK: - Joining again

    /// A retry, say, after something behind the joining failed.
    @Test(arguments: [KeyMark?.none, .changedElsewhere]) func joiningAgainWithTheSameKeyKeepsWhatIsOwed(mark: KeyMark?) async throws {
        let device = try SealedDevice()
        try await device.synced()
        let state = try await app(device)
        device.server.change { $0.before = { _ in .failure(.notConnectedToInternet) } }
        try await change(state)
        let rows = { try device.read { [try Row.fetchOne($0, sql: "SELECT * FROM sealed_sync")] } }
        let (owed, before) = (try #require(try device.sync.owedKey()), try rows())
        try device.sync.join(
            syncKey: ChangeVault.syncKey, generation: 1, keyId: ChangeVault.syncKeys.keyId, keyUpdatedAt: "write 1", key: key,
            lock: EncryptionRepository(db: device.db).lock(), mark: mark
        )
        #expect(try device.sync.owedKey() == owed && rows() == before)
        device.server.change { $0.before = { _ in nil } }
        #expect(try await device.synced().keySending == .sent)
        #expect(try await serverOpens(with: MadeUp.nextPassword, device) && device.sync.keyMark() == nil)
    }

    /// The way out if this device's copy of the key can't be read: the account's password gives it again.
    @Test(arguments: [KeyMark?.none, .changedElsewhere]) func joiningAgainRepairsADamagedKey(mark: KeyMark?) async throws {
        let device = try SealedDevice()
        try device.note("kept")
        try await device.synced()
        try device.write {
            try $0.execute(sql: "UPDATE sealed_sync SET sync_key = 'damaged'")
            try SyncRepository.setKeyMark(.keyUnreadable, in: $0)
        }
        let cursor = try device.sync.sealedState()?.cursor
        #expect(throws: (any Error).self) { try device.sync.syncKey(key: key) }
        try device.sync.join(
            syncKey: ChangeVault.syncKey, generation: 1, keyId: ChangeVault.syncKeys.keyId, keyUpdatedAt: "write 1", key: key,
            lock: EncryptionRepository(db: device.db).lock(), mark: mark
        )
        #expect(try device.sync.syncKey(key: key) == ChangeVault.syncKey && device.sync.keyMark() == mark)
        #expect(try cursor != nil && device.sync.sealedState()?.cursor == cursor)
        #expect(try await device.synced().pushed == 0)
    }

    /// The vault was asked about the pending key, and there's another one by the time that it answers.
    @Test func aVaultThatNamesAnotherKeyIsNotTakenForThePendingOnes() async throws {
        let device = try await firstKeyWithoutAReply()
        let service = try await device.service.sealedVault()
        let standing = try await service.readSituation()
        #expect(standing.situation == .committed)
        try device.pend(ChangeVault.otherSyncKey, .first, generation: 1)
        let (there, before) = (device.server.vault(of: device.account).wrappedKey, writes(device).count)
        guard case .notEmpty = try await service.confirmPendingKey(
            standing, password: MadeUp.nextPassword, lock: EncryptionRepository(db: device.db).lock()
        ) else { Issue.record("it's the key of before"); return }
        #expect(device.server.vault(of: device.account).wrappedKey == there && writes(device).count == before)
    }

    /// That the account's key can't be read is no reason to forget the one that takes its place.
    @Test func aDamagedKeyLeavesThePendingOneOwed() async throws {
        let device = try SealedDevice()
        try await device.synced()
        let state = try await app(device)
        try device.pend(ChangeVault.otherSyncKey, .replace, generation: 2)
        try device.write { try $0.execute(sql: "UPDATE sealed_sync SET sync_key = 'damaged'") }
        try await change(state)
        #expect(try device.sync.keyMark() == .keyUnreadable && device.sync.owedKey() == nil)
        let owed = try #require(try wrappedOwedOfPending(device))
        #expect(try await SealedVaultService.unwrapSyncKey(
            owed, password: MadeUp.nextPassword, userId: device.account.userId, generation: 2
        ) == ChangeVault.otherSyncKey)
    }

    /// A caller kept its service when the vault got a new master key, and has the lock of now. What it would
    /// store could never be read again.
    @Test(arguments: [true, false]) func aServiceFromBeforeANewMasterKeyStoresNothing(isJoined: Bool) async throws {
        let device = try isJoined ? SealedDevice() : emptyAccount()
        _ = try EncryptionRepository(db: device.db).lock()
        let (service, next) = (try await device.service.sealedVault(), SymmetricKey(size: .bits256))
        let lock = try EncryptionMetadata.blank(of: next, salt: "another")
        if !isJoined { try device.pend(ChangeVault.syncKey, .first, generation: 1) }
        try VaultReKeyService.reKey(database: device.db, from: key, to: next, newMetadata: lock)
        let rows = { try device.read { db in
            [try Row.fetchOne(db, sql: "SELECT * FROM sealed_move"), try Row.fetchOne(db, sql: "SELECT * FROM sealed_sync")]
        } }
        let before = try rows()
        if isJoined {
            await #expect(throws: VaultLockChanged.self) {
                _ = try await service.rewrapSyncKey(password: MadeUp.password, lock: lock, over: .any)
            }
        } else {
            await #expect(throws: VaultLockChanged.self) { _ = try await service.putFirstKey(password: MadeUp.password, lock: lock) }
            // The same for who stores a key without the service
            let pending = PendingKey(purpose: .first, syncKey: ChangeVault.syncKey, keyId: ChangeVault.syncKeys.keyId, generation: 1)
            #expect(throws: VaultLockChanged.self) {
                try device.write { try SyncRepository.savePendingKey(pending, key: key, lock: lock, in: $0) }
            }
            #expect(throws: VaultLockChanged.self) {
                try device.sync.join(
                    syncKey: ChangeVault.syncKey, generation: 1, keyId: pending.keyId, keyUpdatedAt: nil, key: key, lock: lock
                )
            }
        }
        #expect(try rows() == before && writes(device).isEmpty)
    }

    /// Some old vaults have no verification token until their next unlock. Nothing speaks against the key then.
    @Test func anOldVaultWithoutATokenGetsAFirstKeyToo() async throws {
        let device = try emptyAccount()
        var lock = try EncryptionMetadata.blank(of: key)
        lock.verification = nil
        try EncryptionRepository(db: device.db).store(lock)
        guard case .stored(let time) = try await device.service.sealedVault().putFirstKey(password: MadeUp.password, lock: lock) else {
            Issue.record("the account was empty")
            return
        }
        let pending = try #require(try device.sync.pendingKey(key: key))
        try device.sync.join(
            syncKey: pending.syncKey, generation: 1, keyId: pending.keyId, keyUpdatedAt: time, key: key, lock: lock
        )
        #expect(try await device.synced().keySending == .nothingOwed)
    }

    /// Another device has joined with that key and changed the password as well, later than this one. Nobody
    /// here has been told, so its key stays, and that's what is remembered.
    @Test(arguments: [true, false]) func aKeyOwedFromBeforeJoiningGoesOverNoOtherDevices(isKnownToHaveArrived: Bool) async throws {
        let device = try isKnownToHaveArrived ? emptyAccount() : await firstKeyWithoutAReply()
        let state = try await app(device)
        if isKnownToHaveArrived { _ = try await device.service.sealedVault().putFirstKey(password: MadeUp.password) }
        try await change(state)
        device.server.vault(of: device.account) { $0.write("theirs") }
        let pending = try #require(try device.sync.pendingKey(key: key))
        let time = device.server.vault(of: device.account).keyUpdatedAt
        try device.sync.join(syncKey: pending.syncKey, generation: 1, keyId: pending.keyId, keyUpdatedAt: time, key: key)
        #expect(try await device.synced().keySending == .passwordChangedElsewhere)
        #expect(device.server.vault(of: device.account).wrappedKey == "theirs")
        #expect(try device.sync.keyMark() == .changedElsewhere)
    }

    /// Another device has written the key anew, under the password that both had. This one has seen that it
    /// opens, so a later change of the password goes over it, although the text isn't its own.
    @Test func aKeyThatWasSeenToOpenIsGoneOverWhoeverWroteIt() async throws {
        let device = try await firstKeyWithoutAReply()
        let state = try await app(device)
        let pending = try #require(try device.sync.pendingKey(key: key))
        let theirs = try WrappedSyncKey.wrap(
            pending.syncKey, password: MadeUp.password, userId: device.account.userId, generation: 1
        )
        device.server.vault(of: device.account) { $0.write(theirs) }
        guard case .stored(let time) = try await device.service.sealedVault().putFirstKey(password: MadeUp.password) else {
            Issue.record("it opens")
            return
        }
        #expect(device.server.vault(of: device.account).wrappedKey == theirs)
        try await change(state)
        try device.sync.join(syncKey: pending.syncKey, generation: 1, keyId: pending.keyId, keyUpdatedAt: time, key: key)
        #expect(try await device.synced().keySending == .sent)
        #expect(await lets(in: MadeUp.nextPassword, device))
    }

    /// Who joins with a key that opened with another password than this vault's knows that already.
    @Test func aJoiningWithAnotherPasswordSaysSoAndOwesNothing() async throws {
        let device = try emptyAccount()
        let state = try await app(device)
        _ = try await device.service.sealedVault().putFirstKey(password: MadeUp.password)
        try await change(state)
        let pending = try #require(try device.sync.pendingKey(key: key))
        try device.sync.join(
            syncKey: pending.syncKey, generation: 1, keyId: pending.keyId, keyUpdatedAt: nil, key: key,
            lock: EncryptionRepository(db: device.db).lock(), mark: .changedElsewhere
        )
        #expect(try device.sync.keyMark() == .changedElsewhere && device.sync.owedKey() == nil)
        let before = writes(device).count
        try await device.synced()
        #expect(try writes(device).count == before && device.sync.keyMark() == .changedElsewhere)
    }

    /// While the new password's key was being made, a first key became pending, or another one did.
    @Test func aKeyThatBecamePendingDuringTheChangeHasItTriedAgain() throws {
        let device = try emptyAccount()
        try device.pend(ChangeVault.syncKey, .first, generation: 1)
        for made in [SyncKeyRewrapped.notJoined, SyncKeyRewrapped(pendingKeyId: ChangeVault.otherKeyId, wrappedPending: "wrapped")] {
            #expect(throws: AppStateError.vaultBusy) { try device.write { try SyncRepository.owe(made, in: $0) } }
        }
        // One that is no longer pending is nobody's
        try device.write(SyncRepository.discardPendingKey)
        try device.write { try SyncRepository.owe(SyncKeyRewrapped(pendingKeyId: ChangeVault.otherKeyId, wrappedPending: "wrapped"), in: $0) }
        #expect(try device.sync.pendingKey(key: key) == nil)
    }

    /// A key is wrapped for its generation, and opens in no other.
    @Test(arguments: [1, 2]) func whatIsOwedIsOfTheGenerationThatIsJoined(generation: Int) throws {
        let device = try emptyAccount()
        try device.pend(ChangeVault.syncKey, .first, generation: 1)
        try device.write { try SyncRepository.owe(SyncKeyRewrapped(pendingKeyId: ChangeVault.syncKeys.keyId, wrappedPending: "owed"), in: $0) }
        try device.join(generation: generation)
        #expect(try device.sync.owedKey() == (generation == 1 ? OwedKey(wrapped: "owed", over: OwedKey.overNoOthers) : nil))
    }

    /// A vault in the old format gets a new master key with a new password. Nothing may be stored under the
    /// one of before then: it could never be read again.
    @Test(arguments: [true, false]) func aNewMasterKeyMeanwhileLosesNoPendingKey(isOnItsWay: Bool) async throws {
        let device = try emptyAccount()
        let (old, next) = (key, SymmetricKey(size: .bits256))
        let lock = try EncryptionRepository(db: device.db).lock()
        let changed = try EncryptionMetadata.blank(of: next, salt: "another")
        let wasChanged = OSAllocatedUnfairLock(initialState: false)
        device.server.change { [db = device.db, changed] server in
            server.before = { request in
                guard request.method == (isOnItsWay ? "PUT" : "GET"),
                      !wasChanged.withLock({ let was = $0; $0 = true; return was }) else { return nil }
                _ = try? VaultReKeyService.reKey(database: db, from: old, to: next, newMetadata: changed)
                return nil
            }
        }
        let service = try await device.service.sealedVault()
        await #expect(throws: VaultLockChanged.self) { _ = try await service.putFirstKey(password: MadeUp.password, lock: lock) }
        let pending = try device.sync.pendingKey(key: next)
        #expect((pending != nil) == isOnItsWay)
        // Nothing was sent that isn't stored
        #expect(writes(device).count == (isOnItsWay ? 1 : 0))

        let again = SealedVaultService(db: device.db, key: next, client: service.client)
        guard case .stored = try await again.putFirstKey(password: MadeUp.nextPassword, lock: changed) else {
            Issue.record("it's this device's own key")
            return
        }
        #expect(await lets(in: MadeUp.nextPassword, device))
        if isOnItsWay { #expect(try device.sync.pendingKey(key: next)?.keyId == pending?.keyId) }
    }

    /// And the whole change of such a vault, as the app does it.
    @Test func aLegacyVaultOwesAPendingKeyToo() async throws {
        let state = try await TestVaults.makeLegacyVault(password: MadeUp.password)
        let sync = try #require(state.syncRepo)
        try sync.beginAccount(userId: MadeUp.userId)
        let pending = PendingKey(purpose: .first, syncKey: ChangeVault.syncKey, keyId: ChangeVault.syncKeys.keyId, generation: 1)
        let before = try #require(state.keyManager.masterKey)
        let lock = try EncryptionRepository(db: sync.db).lock()
        try await sync.db.dbPool.write { try SyncRepository.savePendingKey(pending, key: before, lock: lock, in: $0) }
        try await state.changePassword(currentPassword: MadeUp.password, newPassword: MadeUp.nextPassword)
        let after = try #require(state.keyManager.masterKey)
        #expect(try sync.pendingKey(key: after)?.syncKey == ChangeVault.syncKey)
        try sync.join(syncKey: ChangeVault.syncKey, generation: 1, keyId: pending.keyId, keyUpdatedAt: "a time", key: after)
        let owed = try #require(try sync.owedKey())
        #expect(try await SealedVaultService.unwrapSyncKey(
            owed.wrapped, password: MadeUp.nextPassword, userId: MadeUp.userId, generation: 1
        ) == ChangeVault.syncKey)
    }

    /// Two calls at once would each make a key, and the server could take the one that wasn't kept.
    @Test func ofTwoFirstKeysOnlyTheOneThatIsKeptIsSent() async throws {
        let device = try emptyAccount()
        _ = try EncryptionRepository(db: device.db).lock()
        let service = try await device.service.sealedVault()
        async let one = try? service.putFirstKey(password: MadeUp.password)
        async let two = try? service.putFirstKey(password: MadeUp.password)
        _ = await (one, two)
        #expect(try await putFirstKey(device) == nil)
        try await expectStored(device)
    }

    /// The one that comes too late is told to try again. It has typed nothing that could be saved later, which
    /// is what the vault's being busy would promise.
    @Test func aFirstKeyThatComesTooLateSaysSo() async throws {
        let device = try emptyAccount()
        let lock = try EncryptionRepository(db: device.db).lock()
        try device.pend(ChangeVault.syncKey, .first, generation: 1)
        let late = PendingKey(purpose: .first, syncKey: ChangeVault.otherSyncKey, keyId: ChangeVault.otherKeyId, generation: 1)
        let service = try await device.service.sealedVault()
        #expect(throws: AppStateError.firstKeyBusy) { try service.hold(late, insteadOf: nil, sending: "late", lock: lock) }
        #expect(try device.sync.pendingKey(key: key)?.keyId == ChangeVault.syncKeys.keyId)
        #expect(AppStateError.firstKeyBusy.errorDescription != AppStateError.vaultBusy.errorDescription)
    }

    /// The server said nothing of the key. It may be one that was put back, or another program for a while,
    /// and the key is there all the same.
    @Test(arguments: [true, false]) func aServerThatIsBehindForAWhileLosesNoPendingKey(isOld: Bool) async throws {
        let device = try emptyAccount()
        if !isOld { try device.write { try SyncRepository.hasSeen(1, in: $0) } }
        device.server.change { [server = device.server, account = device.account] state in
            state.after = { request, _ in
                guard request.method == "PUT" else { return nil }
                if isOld { server.change { $0.isOld = true } } else {
                    server.vault(of: account) { ($0.state, $0.generation) = ("legacy", 0) }
                }
                return .failure(.networkConnectionLost)
            }
        }
        await #expect(throws: SealedSyncError.connectionLost) { _ = try await putFirstKey(device) }
        let pending = try #require(try device.sync.pendingKey(key: key))
        device.server.change { ($0.isOld, $0.after) = (false, { _, _ in nil }) }
        device.server.vault(of: device.account) { ($0.state, $0.generation) = ("ready", pending.generation) }
        #expect(try await situation(device) == .committed)
        #expect(try await putFirstKey(device) == nil)
    }

    /// The server has this device's first text, and takes no other for a long time.
    @Test func anyNumberOfAttemptsKeepsTheTextThatTheServerHas() async throws {
        let device = try await firstKeyWithoutAReply()
        device.server.change { $0.before = { $0.method == "PUT" ? .status(503) : nil } }
        let service = try await device.service.sealedVault()
        for _ in 0...MadeKeys.limit {
            await #expect(throws: SealedSyncError.self) { _ = try await service.putFirstKey(password: MadeUp.nextPassword) }
        }
        device.server.change { $0.before = { _ in nil } }
        guard case .stored = try await service.putFirstKey(password: MadeUp.nextPassword) else {
            Issue.record("it's this device's own text")
            return
        }
        #expect(await lets(in: MadeUp.nextPassword, device))
    }

    /// An earlier text arrives only now, under the password of then. The one that this call has made goes
    /// over it, and there's no third.
    @Test func oneCallMakesOneWrappedKey() async throws {
        let device = try emptyAccount()
        device.server.change { $0.before = { $0.method == "PUT" ? .status(503) : nil } }
        await #expect(throws: SealedSyncError.self) { _ = try await putFirstKey(device) }
        let pending = try #require(try device.sync.pendingKey(key: key))
        let earlier = try #require(writes(device).last?.wrappedKey)
        let isFirst = OSAllocatedUnfairLock(initialState: true)
        device.server.change { [server = device.server, account = device.account] state in
            state.before = { request in
                if request.method == "PUT", isFirst.withLock({ let was = $0; $0 = false; return was }) {
                    server.vault(of: account) {
                        ($0.state, $0.generation, $0.keyId) = ("ready", 1, pending.keyId)
                        $0.write(earlier)
                    }
                }
                return nil
            }
        }
        _ = try await device.service.sealedVault().putFirstKey(password: MadeUp.nextPassword)
        #expect(await lets(in: MadeUp.nextPassword, device))
        #expect(Set(writes(device).map(\.wrappedKey)).count == 2)
        #expect(try device.sync.pendingKey(key: key)?.made.digests.count == 2)
    }

    /// Another call has sent one since this one read what there was.
    @Test func whatAnotherCallHasMadeMeanwhileIsStillKnown() throws {
        let device = try emptyAccount()
        try device.pend(ChangeVault.syncKey, .first, generation: 1, made: MadeKeys().adding("first"))
        let (lock, id) = (try EncryptionRepository(db: device.db).lock(), ChangeVault.syncKeys.keyId)
        try device.write { try SyncRepository.willSend("second", over: "first", ofPending: id, lock: lock, in: $0) }
        try device.write { try SyncRepository.willSend("third", over: "first", ofPending: id, lock: lock, in: $0) }
        let made = try #require(try device.sync.pendingKey(key: key)?.made)
        #expect(["first", "second", "third"].allSatisfy(made.contains) && made.digests.count == 3)
    }

    /// The password was changed while the key was being wrapped with the one of before. What is owed is under
    /// the one of now, and stays.
    @Test func nothingIsStoredOfAPendingKeyUnderAPasswordThatWasGivenUp() throws {
        let device = try emptyAccount()
        let vault = EncryptionRepository(db: device.db)
        try device.pend(ChangeVault.syncKey, .first, generation: 1, made: MadeKeys().adding("first"))
        let (lock, id) = (try vault.lock(), ChangeVault.syncKeys.keyId)
        let pending = try #require(try device.sync.pendingKey(key: key))
        var changed = lock
        changed.deviceSalt = "another"
        try vault.store(changed)
        try device.write { try SyncRepository.owe(SyncKeyRewrapped(pendingKeyId: id, wrappedPending: "of now"), in: $0) }
        let before = try device.read { try Row.fetchOne($0, sql: "SELECT * FROM sealed_move") }
        #expect(throws: VaultLockChanged.self) {
            try device.write { try SyncRepository.willSend("of before", over: "first", ofPending: id, lock: lock, in: $0) }
        }
        #expect(throws: VaultLockChanged.self) {
            try device.write { try SyncRepository.savePendingKey(pending, sending: "of before", key: key, lock: lock, in: $0) }
        }
        #expect(try device.read { try Row.fetchOne($0, sql: "SELECT * FROM sealed_move") } == before)
    }

    /// The password at hand was the vault's when the user confirmed the repair.
    @Test func aRepairWithAnOlderPasswordStoresAndSendsNothing() async throws {
        let device = try SealedDevice()
        try await device.synced()
        let state = try await app(device)
        let lock = try EncryptionRepository(db: device.db).lock()
        try await change(state)
        let (service, there) = (try await device.service.sealedVault(), device.server.vault(of: device.account))
        await #expect(throws: VaultLockChanged.self) {
            _ = try await service.rewrapSyncKey(password: MadeUp.password, lock: lock, over: .written(at: there.keyUpdatedAt))
        }
        #expect(device.server.vault(of: device.account).wrappedKey == there.wrappedKey)
        #expect(try device.sync.owedKey() == nil)
        #expect(await serverOpens(with: MadeUp.nextPassword, device))
    }

    // MARK: - What there is to say of the server's key

    /// A sync finds it out, and nobody may be looking. It's true until this device's own is taken.
    @Test func aPasswordChangedElsewhereIsKeptUntilItIsNoLongerSo() async throws {
        let device = try SealedDevice()
        try await device.synced()
        let state = try await app(device)
        device.server.change { $0.before = { _ in .failure(.notConnectedToInternet) } }
        try await change(state)
        #expect(try device.sync.keyMark() == nil)
        device.server.vault(of: device.account) { $0.write("theirs") }
        device.server.change { $0.before = { _ in nil } }
        #expect(try await device.synced().keySending == .passwordChangedElsewhere)
        #expect(try device.sync.keyMark() == .changedElsewhere)
        let again = device.reopened()
        #expect(try await again.synced().keySending == .nothingOwed)
        #expect(try again.sync.keyMark() == .changedElsewhere)

        // While the next one waits, it's still so
        device.server.change { $0.before = { $0.method == "PUT" ? .status(500) : nil } }
        try await change(state, to: MadeUp.thirdPassword, from: MadeUp.nextPassword)
        #expect(try again.sync.keyMark() == .changedElsewhere)
        device.server.change { $0.before = { _ in nil } }
        #expect(try await again.synced().keySending == .sent)
        #expect(try again.sync.keyMark() == nil)
        #expect(await serverOpens(with: MadeUp.thirdPassword, device))
    }

    /// Another device has wrapped it with this vault's password by now. That it opens says so, if the
    /// password is the vault's of now and the text the server's of now.
    @Test func aServerKeyThatOpensWithThePasswordOfNowNeedsNoMark() async throws {
        let device = try SealedDevice()
        try await device.synced()
        let (state, vault) = (try await app(device), EncryptionRepository(db: device.db))
        let old = try vault.lock()
        device.server.vault(of: device.account) { $0.write("theirs") }
        try await change(state)
        #expect(try device.sync.keyMark() == .changedElsewhere)
        let service = try await device.service.sealedVault()
        let user = device.account.userId
        func write(_ password: String) throws {
            let wrapped = try WrappedSyncKey.wrap(ChangeVault.syncKey, password: password, userId: user, generation: 1)
            device.server.vault(of: device.account) { $0.write(wrapped) }
        }

        try write(MadeUp.password)
        let first = try #require(try await service.readSituation().vault)
        // The server's password is at hand, but it isn't the vault's any more, or nobody says that it is
        _ = try await service.openSyncKey(of: first, password: MadeUp.password, lock: old)
        _ = try await service.openSyncKey(of: first, password: MadeUp.password)
        #expect(try device.sync.keyMark() == .changedElsewhere)
        await #expect(throws: SealedDataError.wrongPassword) {
            _ = try await service.openSyncKey(of: first, password: MadeUp.nextPassword, lock: vault.lock())
        }
        #expect(try device.sync.keyMark() == .changedElsewhere)

        try write(MadeUp.nextPassword)
        let second = try #require(try await service.readSituation().vault)
        try write(MadeUp.thirdPassword)
        _ = try await service.readSituation()
        // There's a later one
        _ = try await service.openSyncKey(of: second, password: MadeUp.nextPassword, lock: vault.lock())
        #expect(try device.sync.keyMark() == .changedElsewhere)
        try write(MadeUp.nextPassword)
        let last = try #require(try await service.readSituation().vault)
        _ = try await service.openSyncKey(of: last, password: MadeUp.nextPassword, lock: vault.lock())
        #expect(try device.sync.keyMark() == nil)
    }

    @Test func whatThereIsToSayOfAKeyGoesWithTheAccount() async throws {
        let device = try SealedDevice()
        try await device.synced()
        let state = try await app(device)
        device.server.vault(of: device.account) { $0.write("theirs") }
        try await change(state)
        #expect(try state.sealedKeySending == .passwordChangedElsewhere && device.sync.keyMark() == .changedElsewhere)
        try state.beginSyncAccount(userId: MadeUp.otherUserId)
        #expect(try state.sealedKeySending == nil && device.sync.keyMark() == nil)
        try device.join()
        #expect(try device.sync.keyMark() == nil)
    }

    /// Somebody who knows the password may be why it's changed. The server can't be told, and that's what is
    /// remembered: no other device has anything to do with it.
    @Test(arguments: ["damaged", "another key"]) func aKeyThatCannotBeReadDoesNotStopAChangeOfThePassword(stored: String) async throws {
        let device = try SealedDevice()
        try await device.synced()
        let state = try await app(device)
        device.server.change { $0.before = { _ in .failure(.notConnectedToInternet) } }
        try await change(state)
        #expect(try device.sync.owedKey() != nil)
        let damaged = stored == "damaged" ? stored
            : try CryptoService.serializeEncryptedJSON(CryptoService.encrypt(ChangeVault.otherSyncKey, key: key))
        try device.write { try $0.execute(sql: "UPDATE sealed_sync SET sync_key = ?", arguments: [damaged]) }
        state.userErrorMessage = nil
        let before = device.server.requests.count

        try await change(state, to: MadeUp.thirdPassword, from: MadeUp.nextPassword)
        #expect(await state.verifyVaultPassword(MadeUp.thirdPassword))
        #expect(await !state.verifyVaultPassword(MadeUp.nextPassword))
        // What was owed before is under a password that was given up
        #expect(try device.sync.owedKey() == nil && device.sync.keyMark() == .keyUnreadable)
        #expect(device.server.requests.count == before && state.userErrorMessage == nil)
        let lock = try EncryptionRepository(db: device.db).lock()
        await #expect(throws: SealedDataError.unsupportedKey) {
            _ = try await device.service.sealedVault().rewrapSyncKey(password: MadeUp.thirdPassword, lock: lock, over: .any)
        }
    }

    /// The answer to the first change comes after the second one, whose own key doesn't get through.
    @Test(arguments: [true, false]) func anEarlierChangeSaysNothingOfALaterOne(isFirstTaken: Bool) async throws {
        let device = try SealedDevice()
        try await device.synced()
        let state = try await app(device)
        let (held, count) = (Held(), OSAllocatedUnfairLock(initialState: 0))
        device.server.change { $0.before = { request in
            guard request.method == "PUT" else { return nil }
            held.hold(request)
            return count.withLock { $0 += 1; return $0 } == 1 && isFirstTaken ? nil : .status(503)
        } }
        try await state.changePassword(currentPassword: MadeUp.password, newPassword: MadeUp.nextPassword)
        let first = try #require(state.keySending)
        await held.hasCome()
        try await state.changePassword(currentPassword: MadeUp.nextPassword, newPassword: MadeUp.thirdPassword)
        held.letGo()
        await first.value
        #expect(state.sealedKeySending == nil)
        await state.keySending?.value
        #expect(try state.sealedKeySending == nil && device.sync.owedKey() != nil)
        #expect(state.userErrorMessage == L.changePasswordServerKeyPending)
    }

    /// The vault was locked while the key was on its way. Nobody is there to be told, and the next unlock
    /// begins with nothing said.
    @Test(arguments: [true, false]) func nothingIsSaidOfAKeyOnceTheVaultIsLocked(isTaken: Bool) async throws {
        let device = try SealedDevice()
        try await device.synced()
        let (state, held) = (try await app(device), Held())
        device.server.change { $0.before = { request in
            held.hold(request)
            return request.method == "PUT" && !isTaken ? .status(503) : nil
        } }
        try await state.changePassword(currentPassword: MadeUp.password, newPassword: MadeUp.nextPassword)
        await held.hasCome()
        state.lock()
        held.letGo()
        await state.keySending?.value
        #expect(state.sealedKeySending == nil && state.userErrorMessage == nil)
        #expect(try (device.sync.owedKey() == nil) == isTaken)
    }

    /// The key that was sent is of a change before the last. The server doesn't have the password of now.
    @Test func aKeyOfAnEarlierChangeIsNotSaidToBeTheLastOne() async throws {
        let device = try SealedDevice()
        try await device.synced()
        let newer = try WrappedSyncKey.wrap(
            ChangeVault.syncKey, password: MadeUp.thirdPassword, userId: device.account.userId, generation: 1
        )
        try device.write { try SyncRepository.owe(OwedKey(wrapped: "older", over: "write 1"), in: $0) }
        let isFirst = OSAllocatedUnfairLock(initialState: true)
        device.server.change { [db = device.db] server in
            server.before = { request in
                if request.method == "PUT", isFirst.withLock({ let was = $0; $0 = false; return was }) {
                    try? db.dbPool.write { try SyncRepository.owe(OwedKey(wrapped: newer, over: "write 1"), in: $0) }
                }
                return nil
            }
        }
        #expect(try await device.synced().keySending == .sent)
        #expect(device.server.vault(of: device.account).wrappedKey == newer)
        #expect(try device.sync.owedKey() == nil)
    }

    // MARK: - Secrets

    @Test func noPasswordOrKeyIsStoredSentOrLogged() async throws {
        let device = try emptyAccount()
        let logged = OSAllocatedUnfairLock(initialState: [String]())
        var said = ""
        try await Log.$listener.withValue({ line in logged.withLock { $0.append(line) } }) {
            device.server.change { $0.before = { $0.method == "PUT" ? .status(500) : nil } }
            do { _ = try await putFirstKey(device) } catch { said += "\(error) \(String(reflecting: error)) \(error.localizedDescription)" }
            device.server.change { $0.before = { _ in nil } }
            let kept = try #require(try device.sync.pendingKey(key: key))
            #expect(try await putFirstKey(device) == nil)
            try device.sync.join(syncKey: kept.syncKey, generation: 1, keyId: kept.keyId, keyUpdatedAt: nil, key: key)
            let state = try await app(device)
            try await change(state)
            device.server.change { $0.before = { $0.method == "PUT" ? .failure(.notConnectedToInternet) : nil } }
            try await change(state, to: MadeUp.thirdPassword, from: MadeUp.nextPassword)
            dump(try await device.syncing(), to: &said)
            dump(kept, to: &said)
            dump(try device.sync.owedKey(), to: &said)
            #expect(try device.sync.owedKey() != nil)
        }
        let keys = [try #require(try device.sync.syncKey(key: key))]
        for request in device.server.requests { said += " \(request.url) \(request.headers) \(String(decoding: request.body, as: UTF8.self))" }
        said += logged.withLock { $0 }.joined(separator: " ")
        let path = device.db.dbPool.path
        let stored = try [path, path + "-wal"].filter(FileManager.default.fileExists).map { try Data(contentsOf: URL(filePath: $0)) }
        for secret in [MadeUp.password, MadeUp.nextPassword, MadeUp.thirdPassword] + keys.map({ $0.base64EncodedString() }) {
            #expect(!said.contains(secret))
            #expect(!stored.contains { $0.range(of: Data(secret.utf8)) != nil })
        }
        for secret in keys { #expect(!stored.contains { $0.range(of: secret) != nil }) }
    }

}

private extension SealedDevice {
    func pend(_ syncKey: Data, _ purpose: PendingKey.Purpose, generation: Int, made: MadeKeys = MadeKeys()) throws {
        let pending = PendingKey(
            purpose: purpose, syncKey: syncKey, keyId: try SyncKeys(syncKey: syncKey).keyId, generation: generation, made: made
        )
        let lock = try EncryptionRepository(db: db).lock()
        try write { try SyncRepository.savePendingKey(pending, key: Self.key, lock: lock, in: $0) }
    }
}
