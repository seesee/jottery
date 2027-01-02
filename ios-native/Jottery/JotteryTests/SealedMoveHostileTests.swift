import Foundation
import GRDB
import os
import Testing

@testable import Jottery

/// A server that isn't honest about a move. It can spoil one, and keep the account from being moved. Nothing that it says
/// may have this device join what it didn't make, give a key away, leave anything behind unasked, or forget what only it has.
@Suite(.lettingGo)
struct SealedMoveHostileTests {
    private typealias Fake = FakeSealedServer

    enum Purpose: CaseIterable, Sendable {
        case upgrade, replace

        var generation: Int { self == .upgrade ? 1 : 2 }
    }

    /// The device, and a note that only it has.
    private static func make(_ purpose: Purpose) throws -> SealedDevice {
        let device = try purpose == .upgrade ? SealedDevice.toUpgrade() : .toReplace()
        var mine = try device.record(ID(7), "only here", chain: [SealedDevice.hash("mine")])
        (mine.needsSync, mine.syncHash, mine.syncedAt) = (true, nil, nil)
        try device.write { [mine] in try mine.insert($0) }
        return device
    }

    private static func runs(_ purpose: Purpose, _ device: SealedDevice, agreed: Set<MoveAgreement> = []) async -> MoveOutcome {
        await purpose == .upgrade ? device.upgrades(agreed: agreed) : device.replaces(agreed: agreed)
    }

    /// Change what the server says to some requests.
    private static func rewrite(
        _ device: SealedDevice, _ isOne: @escaping @Sendable (Request) -> Bool, _ change: @escaping @Sendable (inout [String: Any]) -> Void
    ) {
        device.server.change { $0.after = { request, reply in isOne(request) ? reply.saying(change) : nil } }
    }

    private static func known(_ device: SealedDevice) throws -> [String] {
        let account = try device.read { try SyncRepository.joining(in: $0) }
        return ["\(account?.generation ?? 0) \(account?.keyId ?? "")", "\(try device.text(ID(7)) ?? "")"]
    }

    /// This device is where it was, with the key that it made.
    private static func expectUntouched(_ device: SealedDevice, _ before: [String], at location: SourceLocation = #_sourceLocation) throws {
        #expect(try known(device) == before, sourceLocation: location)
        #expect(try device.moveRecord != nil, sourceLocation: location)
    }

    private static func left(_ device: SealedDevice) -> [Int] {
        device.server.requests.filter(\.isCommit).map { ($0.committed?.leftBehind?.items?.count ?? 0) + ($0.committed?.leftBehind?.blobs?.count ?? 0) }
    }

    // MARK: - The commit

    @Test("A move that the server says it made and didn't isn't taken for made", arguments: Purpose.allCases)
    func aCommitThatIsALie(_ purpose: Purpose) async throws {
        let device = try Self.make(purpose)
        let before = try Self.known(device)
        device.server.change { $0.before = { request in
            request.isCommit ? .status(200, #"{"generation":\#(purpose.generation),"keyUpdatedAt":"now"}"#) : nil
        } }
        #expect(await Self.runs(purpose, device).said == "stopped: notCommitted")
        try Self.expectUntouched(device, before)
        device.isHonest()
        #expect(await Self.runs(purpose, device).said == "done: joined")
        _ = try await device.opened()
    }

    @Test("A commit under a key that isn't this device's is neither joined nor given its key", arguments: Purpose.allCases)
    func aCommitUnderAnothersKey(_ purpose: Purpose) async throws {
        let device = try Self.make(purpose)
        let (before, sent) = (try Self.known(device), OSAllocatedUnfairLock(initialState: 0))
        let wrapped = try WrappedSyncKey.wrap(
            ChangeVault.otherSyncKey, password: Quick.password, userId: device.account.userId, generation: purpose.generation
        )
        let keyId = try SyncKeys(syncKey: ChangeVault.otherSyncKey).keyId
        device.server.change { $0.before = { request in
            guard request.isCommit else { return nil }
            device.server.vault(of: device.account) { ($0.state, $0.generation, $0.keyId, $0.wrappedKey) = ("ready", purpose.generation, keyId, wrapped) }
            sent.withLock { $0 = device.server.requests.count { $0.method != "GET" } }
            return .status(200, #"{"generation":\#(purpose.generation),"keyUpdatedAt":"now"}"#)
        } }
        #expect(await Self.runs(purpose, device).said == "stopped: needsKey, may be done")
        try Self.expectUntouched(device, before)
        #expect(device.server.requests.count { $0.method != "GET" } == sent.withLock { $0 })
    }

    @Test("A later generation for this device's key isn't joined, as the key opens nothing under that", arguments: Purpose.allCases)
    func aLaterGenerationForItsKey(_ purpose: Purpose) async throws {
        let device = try Self.make(purpose)
        let before = try Self.known(device)
        Self.rewrite(device, { $0.step == "GET v2/vault" }) { if $0["generation"] as? Int == purpose.generation { $0["generation"] = 7 } }
        #expect(await Self.runs(purpose, device).said.hasPrefix("stopped"))
        try Self.expectUntouched(device, before)
        #expect(device.count { $0.method == "PUT" && $0.route.last == "key" } == 0)
    }

    @Test("Another's wrapped key for the copy that this device sent doesn't get it to use theirs", arguments: Purpose.allCases)
    func anothersKeyForItsCopy(_ purpose: Purpose) async throws {
        let device = try Self.make(purpose)
        let wrapped = try WrappedSyncKey.wrap(
            ChangeVault.otherSyncKey, password: Quick.password, userId: device.account.userId, generation: purpose.generation
        )
        device.server.change { $0.after = { request, reply in
            guard request.isCommit, Fake.isSuccess(reply) else { return nil }
            device.server.vault(of: device.account) { $0.wrappedKey = wrapped }
            return nil
        } }
        _ = await Self.runs(purpose, device)
        let key = try device.read { try SyncRepository.syncKey(key: SealedDevice.key, in: $0) }
        #expect(key != ChangeVault.otherSyncKey)
        #expect(try device.text(ID(7)) == "only here")
    }

    @Test("Every key that the account is given is the one that this device made", arguments: Purpose.allCases)
    func onlyItsOwnKeyIsGiven(_ purpose: Purpose) async throws {
        let device = try Self.make(purpose)
        #expect(await Self.runs(purpose, device).said == "done: joined")
        let vault = device.server.vault(of: device.account)
        let sent = device.server.requests.compactMap(\.committed?.wrappedKey)
        #expect(!sent.isEmpty && vault.generation == purpose.generation)
        for wrapped in sent {
            let key = try await SealedVaultService.unwrapSyncKey(
                wrapped, password: Quick.password, userId: device.account.userId, generation: purpose.generation
            )
            #expect(try SyncKeys(syncKey: key).keyId == vault.keyId)
            #expect(try device.read { try SyncRepository.syncKey(key: SealedDevice.key, in: $0) } == key)
        }
    }

    // MARK: - What is absent

    @Test("Nothing is left behind because the server says it lacks what nobody had", arguments: Purpose.allCases)
    func whatNobodyHadIsNotLeftBehind(_ purpose: Purpose) async throws {
        let device = try Self.make(purpose)
        let before = try Self.known(device)
        device.server.change { $0.before = { $0.isCommit ? SealedDevice.absent([("note", ID(777))], files: [ID(778)]) : nil } }
        #expect(await Self.runs(purpose, device).said == "stopped: copyIncomplete")
        #expect(Self.left(device) == Array(repeating: 0, count: 10))
        try Self.expectUntouched(device, before)
    }

    @Test("A server that won't have what the person agreed to leave doesn't keep the move going", arguments: Purpose.allCases)
    func whatWasAgreedToIsNamedForEver(_ purpose: Purpose) async throws {
        let device = try Self.make(purpose)
        switch purpose {
        case .upgrade: device.changeOld { $0.damage(ID(1)) }
        case .replace: device.server.plant(WireItem(id: ID(1)), in: device.account)
        }
        device.server.change { $0.before = { $0.isCommit ? SealedDevice.absent([("note", ID(1))]) : nil } }
        let (outcome, agreed, _) = await device.agreeing { await Self.runs(purpose, device, agreed: $0) }
        #expect(agreed.map(\.item) == [ItemKey(kind: "note", id: ID(1))])
        #expect(outcome.said == "stopped: copyIncomplete" && device.count(\.isCommit) == 10)
    }

    @Test("A file that is named as lacking again and again is no progress each time", arguments: Purpose.allCases)
    func aFileIsNamedForEver(_ purpose: Purpose) async throws {
        let device = try Self.make(purpose)
        switch purpose {
        case .upgrade: try device.changeOld { try $0.plantFiles([90]) }
        case .replace: try device.plantFile(90)
        }
        device.server.change { $0.before = { $0.isCommit ? SealedDevice.absent(files: [ID(90)]) : nil } }
        #expect(await Self.runs(purpose, device).said == "stopped: copyIncomplete")
        #expect((10...11).contains(device.count(\.isCommit)))
    }

    @Test("An old server that lacks another file at each commit doesn't keep the move going for ever") func anotherFileIsLackingEachTime() async throws {
        let device = try SealedDevice.toUpgrade()
        device.server.change { $0.before = { request in
            guard request.isCommit else { return nil }
            let id = UUID().uuidString.lowercased()
            do { try device.changeOld { $0.plantFile(id, try OldAccount.blob("x")) } } catch { Issue.record(error) }
            return SealedDevice.absent(files: [id])
        } }
        #expect(await device.upgrades().said == "stopped: copyIncomplete" && device.count(\.isCommit) == 100)
    }

    // MARK: - The list of the copy

    @Test("A copy that loses what it is sent is never made the account", arguments: Purpose.allCases)
    func aCopyThatLosesThings(_ purpose: Purpose) async throws {
        let device = try Self.make(purpose)
        let before = try Self.known(device)
        Self.rewrite(device, \.isList) { $0["items"] = Array(($0["items"] as? [Any] ?? []).dropFirst()) }
        #expect(await Self.runs(purpose, device).said == "stopped: copyIncomplete")
        #expect(device.count(\.isCommit) == 0)
        try Self.expectUntouched(device, before)
    }

    @Test("The list of another move is no reason to commit this one", arguments: Purpose.allCases)
    func theListOfAnotherMove(_ purpose: Purpose) async throws {
        let device = try Self.make(purpose)
        let before = try Self.known(device)
        Self.rewrite(device, \.isList) { if ($0["items"] as? [Any])?.isEmpty == false { $0["moveId"] = "another" } }
        #expect(await Self.runs(purpose, device).said == "stopped: keepsChanging")
        #expect(try device.count(\.isCommit) == 0 && Self.known(device) == before)
    }

    enum Endless: CaseIterable, Sendable { case others, same, round }

    @Test("A list of the copy that has no end doesn't keep the app busy for ever", arguments: Endless.allCases)
    func aListWithoutAnEnd(_ list: Endless) async throws {
        let device = try SealedDevice.toUpgrade()
        let n = OSAllocatedUnfairLock(initialState: 0)
        device.server.change {
            $0.before = { request in
                guard request.isList, device.count(\.isItems) > 0 else { return nil }
                let count = n.withLock { $0 += 1; return $0 }
                guard count < 2_000, let move = device.server.vault(of: device.account).move, let item = move.items.values.first else { return Fake.refuse(400) }
                func entry(_ id: String) -> String { #"{"kind":"note","id":"\#(id)","rev":"\#(item.rev)"}"# }
                let entries = switch list {
                case .others: (0..<1_000).map { entry("\(count)-\($0)") }
                case .same: Array(repeating: entry(item.id), count: 1_000)
                case .round: [entry(item.id)]
                }
                let after = list == .round ? "round.\(count % 3)" : "further.\(count)"
                return .status(200, """
                    {"moveId":"\(move.moveId)","generation":\(move.generation),"items":[\(entries.joined(separator: ","))],"blobs":[],"after":"\(after)"}
                    """)
            }
        }
        #expect(await device.upgrades().said == "stopped: unreadableReply" && device.count(\.isCommit) == 0)
        let asked = n.withLock { $0 }
        #expect(asked < 15, "\(asked)")
    }

    @Test("An account whose pages have no end doesn't keep the app busy for ever", arguments: Purpose.allCases, [true, false])
    func pagesWithoutAnEnd(_ purpose: Purpose, areRound: Bool) async throws {
        // That of version 1 counts only its notes, and may have a million of everything else
        guard areRound || purpose == .replace else { return }
        let device = try Self.make(purpose)
        if purpose == .replace { for n in 100..<500 { try device.plant(ID(n), "text \(n)", chain: [SealedDevice.hash("\(n)")]) } }
        let (n, first) = (OSAllocatedUnfairLock(initialState: 0), OSAllocatedUnfairLock(initialState: Fake.Reply?.none))
        // As the move reads them: the sync before it has its own pages
        @Sendable func isPage(_ request: Request) -> Bool { request.route.last == "pull" && device.count(\.isStart) > 0 }
        device.server.change {
            $0.before = { request in
                guard isPage(request), let page = first.withLock({ $0 }) else { return nil }
                let count = n.withLock { $0 += 1; return $0 }
                return count > 1_000 ? Fake.refuse(400) : page.saying { ($0["nextCursor"], $0["hasMore"]) = (areRound ? "round.\(count % 3)" : "further.\(count)", true) }
            }
            $0.after = { request, reply in
                guard isPage(request), Fake.isSuccess(reply), first.withLock({ $0 }) == nil else { return nil }
                first.withLock { $0 = reply }
                return reply.saying { ($0["nextCursor"], $0["hasMore"]) = ("further.0", true) }
            }
        }
        #expect(await Self.runs(purpose, device).said == "stopped: unreadableReply")
        #expect(n.withLock { $0 } < 120 && device.count(\.isCommit) == 0)
    }

    // MARK: - The start and the end

    @Test("A move of a generation that the account has had isn't begun", arguments: Purpose.allCases)
    func aGenerationFromBefore(_ purpose: Purpose) async throws {
        let device = try Self.make(purpose)
        Self.rewrite(device, \.isStart) { $0["generation"] = purpose.generation - 1 }
        #expect(try await Self.runs(purpose, device).said == "stopped: unreadableReply" && device.moveRows() == 0)
    }

    @Test("A server that says another move each time doesn't keep the app beginning", arguments: Purpose.allCases)
    func anotherMoveEachTime(_ purpose: Purpose) async throws {
        let device = try Self.make(purpose)
        let (before, n) = (try Self.known(device), OSAllocatedUnfairLock(initialState: 0))
        Self.rewrite(device, \.isStart) { $0["moveId"] = "another-\(n.withLock { $0 += 1; return $0 })" }
        #expect(await Self.runs(purpose, device).said.hasPrefix("stopped"))
        #expect(try n.withLock { $0 } < 10 && Self.known(device) == before)
    }

    @Test("The key of a move that went through is kept, though the server says at first that nothing came of it", arguments: Purpose.allCases)
    func aLieAsItIsGivenUp(_ purpose: Purpose) async throws {
        let device = try Self.make(purpose)
        let was = OSAllocatedUnfairLock(initialState: Fake.Reply?.none)
        device.server.change { $0.after = { request, reply in
            if request.step == "GET v2/vault", was.withLock({ $0 }) == nil { was.withLock { $0 = reply } }
            return nil
        } }
        _ = try await device.service.sealedVault().readSituation()
        await device.losesTheReply { await Self.runs(purpose, device) }
        let record = try #require(try device.moveRecord)
        device.once(before: { $0.step == "GET v2/vault" }) { was.withLock { $0 } }
        let said = await device.service.giveUpMove(record.moveId).said
        #expect(said == "committed" || said.hasPrefix("stopped"), "\(said)")
        #expect(try device.moveRecord?.moveId == record.moveId)
        device.isHonest()
        #expect(await Self.runs(purpose, device).said == "done: joined")
    }
}
