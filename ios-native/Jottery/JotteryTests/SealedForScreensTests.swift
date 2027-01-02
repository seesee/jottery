import Foundation
import GRDB
import os
import Testing

@testable import Jottery

/// What the engine tells the screens beside its answers: how far a joining is, whether this vault's password opens the
/// server's key, and that a move may have gone through.
@Suite(.lettingGo)
struct SealedForScreensTests {
    private typealias Fake = FakeSealedServer

    // MARK: - A move that may have gone through

    @Test("After the app was closed in an uncertain upgrade, nobody is told that nothing came of it")
    func uncertaintyIsKept() async throws {
        let device = try SealedDevice.toUpgrade()
        await device.losesTheReply { await device.upgrades() }
        #expect(try device.sync.moveRecord()?.isCommitSent == true)

        // Opened again, and the server still can't be had
        let later = device.reopened()
        device.server.change { $0.before = { _ in .failure(.notConnectedToInternet) } }
        #expect(await later.upgrades().said == "stopped: offline, may be done")
        device.isHonest()
        #expect(await later.upgrades().said == "done: joined")
    }

    @Test("An upgrade that the server refused is no uncertain one, now or after the app was closed", arguments: [true, false])
    func aRefusalIsAnAnswer(replyArrives: Bool) async throws {
        let device = try SealedDevice.toUpgrade()
        if replyArrives {
            try await device.stopsHalfway { await device.upgrades() }
        } else {
            // It never arrived, which only the vault says
            device.once(before: \.isCommit) { .failure(.networkConnectionLost) }
            let isSeen = OSAllocatedUnfairLock(initialState: false)
            device.around.state.withLock { $0.whileWaiting = { isSeen.withLock { $0 = true } } }
            #expect(await device.upgrades().said == "done: joined")
            #expect(isSeen.withLock { $0 })
            return
        }
        #expect(try device.sync.moveRecord()?.isCommitSent == false)
    }

    @Test("Once the account was seen as it was, an upgrade isn't uncertain any more")
    func theVaultSettlesIt() async throws {
        let device = try SealedDevice.toUpgrade()
        try await device.stopsHalfway { await device.upgrades() }
        try device.write { try $0.execute(sql: "UPDATE sealed_move SET commit_sent = 1") }
        // It sees the account, and gets no further
        device.server.change { $0.before = { $0.name == "v2/vault" ? nil : Fake.refuse(403) } }
        #expect(await device.upgrades().said == "stopped: disabled")
        #expect(try device.sync.moveRecord()?.isCommitSent == false)
    }

    // MARK: - A joining under way

    @Test("How much of the account is here can be shown while it arrives") func aJoiningSaysHowFarItIs() async throws {
        let device = try SealedDevice()
        for n in 1...7 { _ = try device.note("note \(n)") }
        try await device.synced()
        let other = try device.another()
        try other.sync.leave()
        try other.isLocked(with: SealedDevice.password)
        try other.accountOpens(with: SealedDevice.password)
        device.server.change { $0.pageLimit = 3 }

        let told = OSAllocatedUnfairLock(initialState: [String]())
        let answer = await other.service.join(password: SealedDevice.password, watch: JoinWatch(
            hasEntered: { told.withLock { $0.append("in") } }, hasPulled: { items, left in told.withLock { $0.append("\(items), \(left) left") } }
        ))
        guard case .joined = answer else {
            Issue.record("not joined: \(answer)")
            return
        }
        // The sync that follows pulls once more, and finds nothing
        let all = told.withLock { $0 }
        // Each note has a first version
        #expect(Array(all.prefix(6)) == ["in", "3, 11 left", "3, 8 left", "3, 5 left", "3, 2 left", "2, 0 left"])
        #expect(all.dropFirst(6).allSatisfy { $0 == "0, 0 left" }, "\(all)")
    }

    @Test("A wrong password never looks like a joining that has begun") func aWrongPasswordTellsNothing() async throws {
        let device = try SealedDevice.before()
        let isIn = OSAllocatedUnfairLock(initialState: false)
        let answer = await device.service.join(password: MadeUp.nextPassword, watch: JoinWatch(hasEntered: { isIn.withLock { $0 = true } }))
        guard case .wrongPassword(_, isIn: false) = answer else {
            Issue.record("\(answer)")
            return
        }
        #expect(!isIn.withLock { $0 })
    }

    @Test("A joining that only the line has ended asks for no password again", arguments: [
        (SealedSyncStop.offline, true), (.cancelled, true), (.locked, true), (.overQuota, true), (.busy(retryAfter: 9), true),
        (.needsKey, false), (.moving, false), (.serverEmpty, false), (.lowerGeneration, false), (.left, false), (.needsUpgrade, false),
    ])
    func whetherItIsInNow(stop: SealedSyncStop, isInNow: Bool) {
        #expect(SealedJoinAnswer.stopped(.sync(stop), isIn: true, sync: SealedSyncOutcome()).isInNow == isInNow)
        // In by a key of before, or not at all
        #expect(!SealedJoinAnswer.stopped(.sync(stop), isIn: true, sync: nil).isInNow)
        #expect(!SealedJoinAnswer.stopped(.sync(stop), isIn: false, sync: SealedSyncOutcome()).isInNow)
    }

    // MARK: - The password of the server's key

    private func check(_ device: SealedDevice, _ password: String = SealedDevice.password) async throws -> SealedVaultService.KeyStanding {
        try await device.service.sealedVault().checkPassword(password, lock: EncryptionRepository(db: device.db).lock())
    }

    /// Joined, with the same password for the vault and the account.
    private func joined() async throws -> SealedDevice {
        let device = try SealedDevice.before()
        try await device.joins()
        return device
    }

    @Test("A password that another device gave the account is noticed here, and so is that it's the same again")
    func twoPasswords() async throws {
        let device = try await joined()
        #expect(try await check(device) == .inStep)
        try device.accountOpens(with: MadeUp.nextPassword)
        #expect(try await check(device) == .differs(isDamaged: false))
        #expect(try device.sync.keyMark() == .changedElsewhere)
        try device.accountOpens(with: SealedDevice.password)
        #expect(try await check(device) == .inStep)
        #expect(try device.sync.keyMark() == nil)
    }

    @Test("A key on the server that nothing opens isn't called another password") func aDamagedKey() async throws {
        let device = try await joined()
        device.server.vault(of: device.account) { $0.write("no key at all") }
        #expect(try await check(device) == .differs(isDamaged: true))
    }

    @Test("A server that was put back to this device's old password is given the new one again") func anOldServer() async throws {
        let device = try await joined()
        try device.changesPassword(to: MadeUp.nextPassword)
        #expect(try await check(device, MadeUp.nextPassword) == .inStep)
        let first = device.server.vault(of: device.account).wrappedKey
        try device.changesPassword(to: MadeUp.thirdPassword)
        #expect(try await check(device, MadeUp.thirdPassword) == .inStep)
        device.server.vault(of: device.account) { $0.write(first) }
        #expect(try await check(device, MadeUp.thirdPassword) == .inStep)
        #expect(try await device.opened(with: MadeUp.thirdPassword).items.isEmpty)
    }

    @Test("A server that can't be asked changes nothing that is known of the password") func offline() async throws {
        let device = try await joined()
        try device.accountOpens(with: MadeUp.nextPassword)
        _ = try await check(device)
        device.server.change { $0.before = { _ in .failure(.notConnectedToInternet) } }
        await #expect(throws: (any Error).self) { try await check(device) }
        #expect(try device.sync.keyMark() == .changedElsewhere)
    }
}
