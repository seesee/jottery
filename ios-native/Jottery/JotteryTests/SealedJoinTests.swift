import CryptoKit
import Foundation
import GRDB
import os
import Testing

@testable import Jottery

/// The way into a sealed account: the password, the key, and everything that can change meanwhile.
/// SealedJoinItemsTests has what becomes of the notes.
@Suite(.lettingGo)
struct SealedJoinTests {
    private let password = SealedDevice.password
    private static let id = "11111111-1111-4111-8111-111111111111"

    private struct Refusal: Equatable, CustomStringConvertible {
        let description: String
        init(_ answer: SealedJoinAnswer) {
            description = switch answer {
            case .joined(let outcome, let differs): "joined\(differs ? ", another password" : "")\(outcome.error == nil ? "" : ", with an error")"
            case .needsPassword(let own, let isIn): "needs the password\(own ? ", has the key" : "")\(isIn ? ", is in" : "")"
            case .wrongPassword(let own, let isIn): "wrong password\(own ? ", has the key" : "")\(isIn ? ", is in" : "")"
            case .syncIsRunning(let isIn): "a sync is running\(isIn ? ", is in" : "")"
            case .stopped(let stop, let isIn, _): "\(stop)\(isIn ? ", is in" : "")"
            }
        }
    }

    private func joining(_ device: SealedDevice, _ password: String? = SealedDevice.password) async -> String {
        Refusal(await device.service.join(password: password)).description
    }

    /// A device with something of everything that joining touches.
    private func full(vaultsPassword: String = SealedDevice.password) throws -> SealedDevice {
        let device = try SealedDevice.before(vaultsPassword: vaultsPassword)
        try device.old("sent")
        try device.old("base", id: Self.id, SealedDevice.types("mine"))
        try device.oldConflict(Self.id, with: "asked about")
        try device.search("a search")
        try device.write { try SyncRepository.recordDeletion(id: UUID().uuidString.lowercased(), deletedAt: "2026-05-20T10:00:00.000Z", in: $0) }
        return device
    }

    /// What is known of the account is no change to what is here.
    private func stored(_ device: SealedDevice) throws -> [String: [String]] { try device.everything(but: ["sealed_accounts"]) }

    // MARK: - The password

    @Test func withoutThePasswordNothingHappens() async throws {
        let device = try full()
        let before = try stored(device)
        #expect(await joining(device, nil) == "needs the password")
        #expect(await joining(device, MadeUp.thirdPassword) == "wrong password")
        #expect(await joining(device, "") == "wrong password")
        #expect(try stored(device) == before)
        #expect(Set(device.server.requests.map(\.name)) == ["v2/vault"])
        #expect(device.server.vault(of: device.account).items.isEmpty)
    }

    @Test func theRightPasswordJoins() async throws {
        let device = try full()
        try device.plant(UUID().uuidString.lowercased(), "theirs", chain: [SealedDevice.hash("other")])
        #expect(await joining(device) == "joined")
        #expect(try Set(device.notes.listActive(key: SealedDevice.key).map(\.content)) == ["sent", "mine", "theirs"])
        #expect(try device.sync.syncKey(key: SealedDevice.key) == ChangeVault.syncKey && device.sync.keyMark() == nil)
        // Again, without it: there's nothing left to do
        let requests = try await device.requests { #expect(await joining(device, nil) == "joined") }
        #expect(requests == ["v2/vault", "v2/vault", "v2/sync/pull"])
        #expect(!device.server.requests.contains { $0.method == "PUT" && $0.name == "v2/vault" })
    }

    /// This device keeps its own password, and the account its.
    @Test func anAccountWithAnotherPasswordIsJoinedAndTheDifferenceKept() async throws {
        let device = try full(vaultsPassword: MadeUp.nextPassword)
        let (lock, text) = (try EncryptionRepository(db: device.db).get(), device.server.vault(of: device.account).wrappedKey)
        #expect(await joining(device, MadeUp.nextPassword) == "wrong password")
        #expect(await joining(device) == "joined, another password")
        #expect(try device.sync.keyMark() == .changedElsewhere && device.sync.owedKey() == nil)
        #expect(try EncryptionRepository(db: device.db).get()?.localWrappedMaster == lock?.localWrappedMaster)
        #expect(device.server.vault(of: device.account).wrappedKey == text)
    }

    /// From before there was an envelope.
    @Test func aVaultOfTheOldKindKnowsItsPassword() async throws {
        let salt = CryptoService.generateSalt()
        let derived = try CryptoService.deriveKey(password: password, salt: salt, iterations: 100_000)
        var old = try EncryptionMetadata.blank(of: derived, salt: salt.base64EncodedString())
        old.iterations = 100_000
        #expect(await old.isOpened(with: password, giving: derived))
        #expect(await !old.isOpened(with: MadeUp.nextPassword, giving: derived))
        #expect(await !old.isOpened(with: password, giving: SealedDevice.key))
    }

    /// The one of now counts, not the one that it was typed for.
    @Test(arguments: [true, false]) func aPasswordChangedInTheMiddleIsSeen(isChangedToTheAccounts: Bool) async throws {
        let device = try full(vaultsPassword: isChangedToTheAccounts ? MadeUp.nextPassword : password)
        let changes = OSAllocatedUnfairLock(initialState: 0)
        device.around.state.withLock {
            $0.passes = { moment in
                guard moment == .beforeStoring, changes.withLock({ $0 += 1; return $0 }) == 1 else { return }
                try device.isLocked(with: isChangedToTheAccounts ? SealedDevice.password : MadeUp.nextPassword)
            }
        }
        #expect(await joining(device) == (isChangedToTheAccounts ? "joined" : "joined, another password"))
        #expect(try device.sync.keyMark() == (isChangedToTheAccounts ? nil : .changedElsewhere))
    }

    /// A server could have any text there.
    @Test(arguments: ["opaque", "another key", "too many iterations"]) func whatIsNoKeyIsNotTried(_ what: String) async throws {
        let device = try full()
        let text = switch what {
        case "another key": try device.wrapped(ChangeVault.otherSyncKey, with: password)
        case "too many iterations": try device.wrapped(with: password).replacing("100000", with: "4000000000")
        default: what
        }
        device.server.vault(of: device.account) { $0.write(text) }
        let before = try stored(device)
        #expect(await joining(device) == "unreadableKey(hasOwnKey: false)")
        #expect(try stored(device) == before)
    }

    // MARK: - What the account is

    @Test(arguments: [
        ("an old server", "sync(Jottery.SealedSyncStop.oldServer)"), ("put back", "sync(Jottery.SealedSyncStop.lowerGeneration)"),
        ("not upgraded", "sync(Jottery.SealedSyncStop.needsUpgrade)"), ("emptied", "sync(Jottery.SealedSyncStop.serverEmpty)"),
        ("new", "newAccount"), ("revoked", "sync(Jottery.SealedSyncStop.revoked)"), ("disabled", "sync(Jottery.SealedSyncStop.disabled)"),
        ("offline", "sync(Jottery.SealedSyncStop.offline)"), ("nobody's", "unknownUser"),
    ]) func whatCannotBeJoinedSaysSo(_ what: String, _ answer: String) async throws {
        let device = try full()
        let account = device.account
        switch what {
        case "an old server": device.server.change { $0.isOld = true }
        case "put back": try device.write { try SyncRepository.hasSeen(5, in: $0) }
        case "not upgraded": device.server.vault(of: account) { ($0.state, $0.generation) = ("legacy", 0) }
        case "emptied", "new":
            device.server.vault(of: account) { $0.empty(at: 0) }
            if what == "emptied" { try device.sync.updateLastSync(at: "2026-05-01T10:00:00.000Z") }
        case "revoked": device.server.revoke(account)
        case "disabled": device.server.change { $0.isDisabled = true }
        case "offline": device.server.change { $0.before = { _ in .failure(.notConnectedToInternet) } }
        default: try device.write { try $0.execute(sql: "UPDATE sync_metadata SET user_id = NULL") }
        }
        let before = try stored(device)
        #expect(await joining(device) == answer)
        #expect(try stored(device) == before && !device.sync.isJoined())
        if what == "nobody's" { #expect(device.server.requests.isEmpty) }
    }

    /// It was given up for another while the password was being tried.
    @Test func anAccountThatWasLeftMeanwhileIsNotJoined() async throws {
        let device = try full()
        device.around.state.withLock {
            $0.passes = { _ in try device.sync.beginAccount(userId: MadeUp.otherUserId) }
        }
        #expect(await joining(device) == "sync(Jottery.SealedSyncStop.left)")
        #expect(try !device.sync.isJoined() && device.sync.seenGeneration(userId: MadeUp.otherUserId) == 0)
    }

    // MARK: - Beside a sync

    /// One of version 1 that runs, or waits to, stores and sends nothing of its kind once this device is in.
    @Test func aSyncThatRunsKeepsEverybodyOut() async throws {
        let device = try full()
        let (go, came) = (DispatchSemaphore(value: 0), AsyncStream<Void>.makeStream())
        device.server.change {
            $0.before = { request in
                guard request.name == "v1/sync/push" else { return nil }
                came.continuation.yield()
                go.wait()
                return .status(500)
            }
        }
        let before = try stored(device)
        let syncing = Task { try? await device.service.sync() }
        var arrived = came.stream.makeAsyncIterator()
        await arrived.next()
        #expect(await joining(device) == "a sync is running")
        // Nor by another service over the same notes
        #expect(await joining(device.reopened()) == "a sync is running")
        #expect(try stored(device) == before)
        go.signal()
        _ = await syncing.value
        #expect(await joining(device) == "joined")
    }

    @Test func aSyncThatWaitedForTheJoiningIsASealedOne() async throws {
        let device = try full()
        let (go, came) = (DispatchSemaphore(value: 0), AsyncStream<Void>.makeStream())
        device.server.change {
            $0.before = { request in
                guard request.name == "v2/sync/pull" else { return nil }
                came.continuation.yield()
                go.wait()
                return nil
            }
        }
        let joining = Task { await device.service.join(password: SealedDevice.password) }
        var arrived = came.stream.makeAsyncIterator()
        await arrived.next()
        #expect(try await device.service.sync().updatedIds.isEmpty)
        #expect(Refusal(await device.service.join(password: SealedDevice.password)).description == "a sync is running, is in")
        let waiting = Task { try await device.service.syncAfterSetUp { _ in } }
        for _ in 0..<20 { go.signal() }
        #expect(Refusal(await joining.value).description == "joined")
        try await waiting.value
        #expect(!device.server.requests.contains { $0.name.hasPrefix("v1/sync/pu") })
    }

    // MARK: - While it's under way

    /// `before`: what the server does in place of answering the first pull.
    private func firstPull(of device: SealedDevice, _ before: @escaping @Sendable (SealedDevice) throws -> Void) {
        let isOver = OSAllocatedUnfairLock(initialState: false)
        device.server.change {
            $0.before = { request in
                guard request.name == "v2/sync/pull", !isOver.withLock({ let was = $0; $0 = true; return was }) else { return nil }
                try? before(device)
                return nil
            }
        }
    }

    /// The same password opens the next key too, and everything begins again with that.
    @Test func aKeyThatIsReplacedMeanwhileIsJoinedInstead() async throws {
        let device = try full()
        let sent = UUID().uuidString.lowercased()
        firstPull(of: device) { try $0.accountMoves() }
        try device.old("sent too", id: sent)
        #expect(await joining(device) == "joined")
        #expect(try device.sync.sealedState()?.generation == 2)
        let keys = try SyncKeys(syncKey: ChangeVault.otherSyncKey)
        let held = try #require(device.server.held("note", sent, in: device.account))
        #expect(try held.sealed.open(with: keys) != nil)
        #expect(device.server.vault(of: device.account).items.keys.filter { $0.hasPrefix("note") }.count == 4)
    }

    /// What the first pull brought before that says nothing of the account as it is now.
    @Test func whatTheKeyBeforeBroughtIsForgotten() async throws {
        let device = try SealedDevice.before()
        for text in ["first", "second"] {
            let id = UUID().uuidString.lowercased()
            try device.old(text, id: id)
            try device.plant(id, text, chain: [SealedDevice.hash("one"), SealedDevice.hash("zero")])
        }
        let pulls = OSAllocatedUnfairLock(initialState: 0)
        device.server.change {
            $0.pageLimit = 1
            $0.before = { request in
                if request.name == "v2/sync/pull", pulls.withLock({ $0 += 1; return $0 }) == 2 { try? device.accountMoves() }
                return nil
            }
        }
        #expect(await joining(device) == "joined")
        #expect(try device.sync.sealedState()?.generation == 2)
        #expect(device.server.vault(of: device.account).items.keys.filter { $0.hasPrefix("note") }.count == 2)
    }

    /// With another password, this device is in by the key of before, and the sync waits for that of now.
    @Test func aKeyThatIsReplacedUnderAnotherPasswordIsAskedFor() async throws {
        let device = try full()
        firstPull(of: device) { try $0.accountMoves(opensWith: MadeUp.nextPassword) }
        #expect(await joining(device) == "needs the password, is in")
        #expect(try device.sync.sealedState()?.generation == 1 && device.isComparing())
        #expect(try await device.reopened().syncing().stop == .needsKey)
        #expect(await joining(device, nil) == "needs the password, is in")
        #expect(await joining(device) == "wrong password, is in")
        #expect(device.server.requests.allSatisfy { $0.name != "v2/sync/push" && $0.name != "v1/sync/push" })
        #expect(await joining(device, MadeUp.nextPassword) == "joined, another password")
        #expect(try device.sync.sealedState()?.generation == 2)
    }

    @Test(arguments: [("emptied", "serverEmpty"), ("put back", "lowerGeneration"), ("an old server", "oldServer"), ("offline", "offline")])
    func anAccountThatChangesMeanwhileLosesNothing(_ what: String, _ stop: String) async throws {
        let device = try full()
        firstPull(of: device) { device in
            switch what {
            case "emptied": device.server.vault(of: device.account) { $0.empty(at: 2) }
            case "put back": device.server.vault(of: device.account) { ($0.state, $0.generation) = ("legacy", 0) }
            case "an old server": device.server.change { $0.isOld = true }
            default: break
            }
        }
        if what == "offline" { device.server.change { $0.before = { $0.name == "v2/sync/pull" ? .failure(.notConnectedToInternet) : nil } } }
        let texts = try device.notes.listActive(key: SealedDevice.key).map(\.content).sorted()
        #expect(await joining(device) == "sync(Jottery.SealedSyncStop.\(stop)), is in")
        #expect(try device.notes.listActive(key: SealedDevice.key).map(\.content).sorted() == texts && device.isComparing())
        #expect(device.server.requests.allSatisfy { $0.name != "v2/sync/push" && $0.name != "v1/sync/push" })
    }

    /// The rest needs no password: the next sync does it.
    @Test func whatWasStoppedGoesOnByItself() async throws {
        let device = try full()
        device.server.change { $0.before = { $0.name == "v2/sync/pull" ? .status(500) : nil } }
        #expect(await joining(device) == "sync(Jottery.SealedSyncStop.serverFault), is in")
        device.server.change { $0.before = { _ in nil } }
        let again = device.reopened()
        try await again.synced()
        #expect(try !again.isComparing() && again.textOnServer(Self.id) == "mine")
    }

    /// It said for how long, to whichever sync asked last.
    @Test func aBusyServerIsLeftAlone() async throws {
        let device = try full()
        device.server.change { $0.before = { $0.name == "v2/sync/pull" ? .status(503, headers: ["Retry-After": "3600"]) : nil } }
        #expect(await joining(device).hasSuffix("busy(retryAfter: 3600.0)), is in"))
        let requests = await device.requests {
            let answer = await joining(device)
            #expect(answer.contains("busy") && answer.hasSuffix("is in"))
        }
        #expect(requests.isEmpty)
    }

    /// Of a joined device whose copy of the key is damaged.
    @Test func aKeyThatCannotBeReadAnyMoreIsRepaired() async throws {
        let device = try full()
        try await device.joins()
        try device.note("typed since")
        try device.write { try $0.execute(sql: "UPDATE sealed_sync SET sync_key = 'damaged'") }
        #expect(await joining(device, nil) == "needs the password, is in")
        #expect(await joining(device) == "joined")
        #expect(device.server.vault(of: device.account).items.keys.filter { $0.hasPrefix("note") }.count == 4)
    }

    // MARK: - With a key of this device's own

    /// As after a first key, or a move, that went through.
    private func withOwnKey(
        _ purpose: PendingKey.Purpose, on server: String, vaultsPassword: String, isKnown: Bool = true
    ) throws -> SealedDevice {
        let device = try full(vaultsPassword: vaultsPassword)
        let text = try device.wrapped(with: server)
        device.server.vault(of: device.account) { $0.write(text) }
        let pending = PendingKey(
            purpose: purpose, syncKey: ChangeVault.syncKey, keyId: ChangeVault.syncKeys.keyId, generation: 1,
            made: isKnown ? MadeKeys().adding(text) : MadeKeys()
        )
        let lock = try EncryptionRepository(db: device.db).lock()
        try device.write { try SyncRepository.savePendingKey(pending, key: SealedDevice.key, lock: lock, in: $0) }
        return device
    }

    private func keyWrites(_ device: SealedDevice) -> Int {
        device.server.requests.filter { $0.method == "PUT" && $0.name == "v2/vault" }.count
    }

    /// The password was changed since the key was sent. The server gets it under the one of now, once.
    @Test(arguments: [PendingKey.Purpose.first, .upgrade, .replace], [true, false])
    func anOwnKeyUnderAnOlderPasswordIsWrappedAgain(_ purpose: PendingKey.Purpose, byItself: Bool) async throws {
        let device = try withOwnKey(purpose, on: MadeUp.thirdPassword, vaultsPassword: password)
        #expect(await joining(device, nil) == "needs the password, has the key")
        #expect(await joining(device, MadeUp.nextPassword) == "wrong password, has the key")
        #expect(keyWrites(device) == 0)
        let answer = byItself ? await device.service.joinWithOwnKey(password: password) : await device.service.join(password: password)
        #expect(Refusal(answer).description == "joined")
        #expect(keyWrites(device) == 1)
        let other = try device.anotherBefore()
        #expect(await joining(other) == "joined")
    }

    /// Another device has wrapped it since, with a password that nobody here knows. That one's text stays.
    @Test func anOwnKeyNeedsNoPassword() async throws {
        let device = try withOwnKey(.first, on: MadeUp.thirdPassword, vaultsPassword: password, isKnown: false)
        #expect(await joining(device) == "wrong password, has the key")
        #expect(Refusal(await device.service.joinWithOwnKey(password: MadeUp.nextPassword)).description == "needs the password, has the key")
        #expect(try !device.sync.isJoined())
        #expect(Refusal(await device.service.joinWithOwnKey()).description == "joined, another password")
        #expect(keyWrites(device) == 0)
        #expect(try device.sync.keyMark() == .changedElsewhere && device.sync.pendingKey(key: SealedDevice.key) == nil)
    }

    /// Nobody's password opens what is there, and this device's own key does.
    @Test func anUnreadableKeyLeavesTheOwnOne() async throws {
        let device = try withOwnKey(.first, on: MadeUp.thirdPassword, vaultsPassword: password, isKnown: false)
        device.server.vault(of: device.account) { $0.write("no wrapped key") }
        #expect(await joining(device) == "unreadableKey(hasOwnKey: true)")
        #expect(Refusal(await device.service.joinWithOwnKey()).description == "joined, another password")
    }

    /// The account gets another key again and again while this device joins, the last one a key of its own.
    @Test func anOwnKeyThatCameDuringTheJoiningIsNamed() async throws {
        let device = try full()
        let pulls = OSAllocatedUnfairLock(initialState: 0)
        let others = (0..<3).map { _ in SymmetricKey(size: .bits256).withUnsafeBytes { Data($0) } }
        device.server.change {
            $0.before = { request in
                guard request.name == "v2/sync/pull" else { return nil }
                let count = pulls.withLock { $0 += 1; return $0 }
                guard count <= 3 else { return nil }
                try? device.accountMoves(to: others[count - 1], generation: count + 1)
                if count == 3 {
                    let own = others[2]
                    try? device.write {
                        try SyncRepository.savePendingKey(
                            PendingKey(purpose: .replace, syncKey: own, keyId: SyncKeys(syncKey: own).keyId, generation: 4, made: MadeKeys()),
                            key: SealedDevice.key, lock: EncryptionRepository(db: device.db).lock(), in: $0
                        )
                    }
                }
                return nil
            }
        }
        #expect(await joining(device) == "needs the password, has the key, is in")
    }

    @Test func theOtherDevicesPasswordJoinsWithAnOwnKeyToo() async throws {
        let device = try withOwnKey(.first, on: MadeUp.thirdPassword, vaultsPassword: password, isKnown: false)
        #expect(await joining(device, MadeUp.thirdPassword) == "joined, another password")
        #expect(keyWrites(device) == 0)
    }

    /// The password was changed here while the server couldn't be reached. Until it has the key under the new one, the
    /// two differ only for that.
    @Test func aKeyThatIsStillToBeSentIsNoOtherPassword() async throws {
        let device = try withOwnKey(.first, on: MadeUp.thirdPassword, vaultsPassword: password)
        let owed = try device.wrapped(with: password)
        try device.write { try $0.execute(sql: "UPDATE sealed_move SET owed_key = ?", arguments: [owed]) }
        #expect(Refusal(await device.service.joinWithOwnKey()).description == "joined")
        #expect(try device.sync.keyMark() == nil)
        try await device.synced()
        #expect(await joining(try device.anotherBefore()) == "joined")
    }

    @Test func aKeyThatTheAccountDoesNotHaveJoinsNothing() async throws {
        let device = try full()
        let before = try stored(device)
        #expect(Refusal(await device.service.joinWithOwnKey()).description == "needs the password")
        #expect(Refusal(await device.service.joinWithOwnKey(password: password)).description == "needs the password")
        #expect(try stored(device) == before)
    }
}
