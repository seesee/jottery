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

        // Only a sealed copy counts
        for state in ["legacy", "empty"] {
            server(state, 9)
            _ = try await situation(device)
            #expect(try seen() == [0, 0])
        }
        server("ready", 3)
        _ = try await situation(device)
        #expect(try seen() == [3, 0])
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
        #expect(try seen() == [5, 4])
        try sync.beginAccount(userId: user)
        #expect(try await situation(device) == .lowerGeneration)
        #expect(try device.reopened().sync.seenGeneration(userId: user) == 5)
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
        try device.sync.join(syncKey: pending.syncKey, generation: pending.generation, keyId: pending.keyId, key: key)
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

    /// It didn't arrive, so the same key goes again.
    @Test func aFirstKeyThatDidNotArriveGoesAgain() async throws {
        let device = try emptyAccount()
        device.server.change { $0.before = { $0.method == "PUT" ? .status(503) : nil } }
        await #expect(throws: SealedSyncError.self) { _ = try await putFirstKey(device) }
        let pending = try #require(try device.sync.pendingKey(key: key))
        device.server.change { $0.before = { _ in nil } }
        #expect(try await putFirstKey(device.reopened()) == nil)
        #expect(try device.sync.pendingKey(key: key) == pending)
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
        await #expect(throws: SealedSyncError.moveInProgress) { _ = try await putFirstKey(other) }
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
        try sync.join(syncKey: ChangeVault.syncKey, generation: 1, keyId: ChangeVault.syncKeys.keyId, key: #require(state.keyManager.masterKey))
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
            try device.sync.join(syncKey: kept.syncKey, generation: 1, keyId: kept.keyId, key: key)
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

    // MARK: - Not joined

    /// Nobody who hasn't joined is to notice any of this, their server included.
    @Test func aDeviceThatHasNotJoinedAsksForWhatItAlwaysHas() async throws {
        let device = try SealedDevice(joined: false)
        device.answersToday()
        try device.note("a note")
        let state = try await app(device)
        _ = try await device.service.sync()
        try await change(state)
        _ = try await device.service.sync()
        let said = try device.server.requests.map { request in
            "\(request.method) \(request.path) \(try request.json().keys.sorted().joined(separator: " "))"
        }
        #expect(said == [
            "POST /v1/sync/push attachments attachmentsAuthoritative notes versions",
            "POST /v1/sync/pull cursor knownAttachmentIds knownNoteIds limit offset",
            "PUT /v1/auth/wrapped-key blob kdfIterations kdfVersion replace",
            "POST /v1/sync/pull cursor knownAttachmentIds knownNoteIds lastSyncAt limit offset",
        ])
        #expect(try device.sync.owedKey() == nil)
        let rows = try device.read { db in
            try ["sealed_sync", "sealed_accounts", "sealed_move", "sealed_move_items"].map {
                try Int.fetchOne(db, sql: "SELECT COUNT(*) FROM \($0)")
            }
        }
        #expect(rows == [0, 0, 0, 0])
    }
}

private extension SealedDevice {
    func pend(_ syncKey: Data, _ purpose: PendingKey.Purpose, generation: Int) throws {
        let pending = PendingKey(purpose: purpose, syncKey: syncKey, keyId: try SyncKeys(syncKey: syncKey).keyId, generation: generation)
        try write { try SyncRepository.savePendingKey(pending, key: Self.key, in: $0) }
    }
}
