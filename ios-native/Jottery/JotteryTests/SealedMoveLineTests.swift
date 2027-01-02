import Foundation
import GRDB
import os
import Testing

@testable import Jottery

/// A move whose server refuses something or can't be had, that another device has taken, whose record is damaged, or that
/// the person stops or gives up.
@Suite(.lettingGo)
struct SealedMoveLineTests {
    private typealias Fake = FakeSealedServer

    // MARK: - Refusals

    private struct Busy: Encodable { let error = "no", code = "move_in_progress", device: String?, lastActivity: String }

    enum StartRefusal: CaseIterable, Sendable {
        case another, nameless, switchedOff, noGeneration, revoked, closed

        var reply: FakeSealedServer.Reply {
            switch self {
            case .another: Fake.json(Busy(device: "My\u{202E}\n phone", lastActivity: "2026-12-01T09:00:00+00:00"), status: 409)
            case .nameless: Fake.json(Busy(device: nil, lastActivity: "lately"), status: 409)
            case .switchedOff: Fake.refuse(403, "sealed_sync_off")
            case .noGeneration: Fake.refuse(400)
            case .revoked: Fake.refuse(401)
            case .closed: Fake.refuse(403)
            }
        }

        var said: String {
            switch self {
            case .another: "inProgress: My phone"
            case .nameless: "inProgress: -"
            case .switchedOff: "switchedOff"
            case .noGeneration: "stopped: noGenerationLeft"
            case .revoked: "stopped: revoked"
            case .closed: "stopped: disabled"
            }
        }
    }

    @Test("The person hears why a move can't start, each reason by itself", arguments: StartRefusal.allCases)
    func aStartThatIsRefused(_ refusal: StartRefusal) async throws {
        let device = try SealedDevice.toUpgrade()
        device.once(before: \.isStart) {
            if refusal == .revoked { device.server.revoke(device.account) }
            return refusal.reply
        }
        let outcome = await device.upgrades()
        #expect(try outcome.said == refusal.said && device.moveRows() == 0)
        if case .inProgress(let mover) = outcome.result { #expect((mover.lastActivity == nil) == (refusal == .nameless)) }
    }

    @Test("An account without room for its copy can go on once there is some") func aFullQuota() async throws {
        let device = try SealedDevice.toUpgrade()
        let old = device.oldAccount
        device.once(before: \.isFile) { Fake.refuse(507, "storage_quota_exceeded") }
        guard case .overQuota(let bytes) = await device.upgrades().result else {
            Issue.record("it isn't full")
            return
        }
        #expect(try bytes > 1_000 && device.moveRows() > 2)
        #expect(await device.upgrades().said == "done: joined")
        try await device.hasMoved(from: old)
    }

    @Test("A note that the server finds too large loses only the oldest of its past", arguments: [0, 6, 10])
    func aNoteIsSentWithAsMuchOfItsPastAsGoes(_ most: Int) async throws {
        let chain = [SealedDevice.hash("now")] + (0..<10).map { SealedDevice.hash("earlier-\($0)") }
        let device = try SealedDevice.toUpgrade { try $0.plantNote(ID(1), chain: chain) }
        let all = OSAllocatedUnfairLock(initialState: [String]())
        device.server.change {
            $0.isTooLarge = { item in
                all.withLock { if item.ancestors.count > $0.count { $0 = item.ancestors } }
                return item.ancestors.count > most
            }
        }
        #expect(await device.upgrades().said == "done: joined")
        #expect(all.withLock(\.count) == 10)
        #expect(try await device.opened().items["note \(ID(1))"]?.ancestors == Array(all.withLock { $0 }.prefix(most)))
    }

    @Test("A note that is too large by itself is asked about, and nothing else is kept from the copy") func aNoteThatIsTooLarge() async throws {
        let device = try SealedDevice.toUpgrade()
        device.server.change { $0.isTooLarge = { $0.id == ID(1) } }
        let first = await device.upgrades()
        let left = try #require(first.asked("note", ID(1)))
        #expect(first.asked.count == 1 && left.reason == .tooLarge && left.title == "Title" && (left.size ?? 0) > 50 && !left.isHeldHere)
        #expect(try await device.service.giveUpMove(try #require(try device.moveRecord).moveId).said == "gaveUp")
        device.server.change { $0.isTooLarge = { _ in false } }
        #expect(await device.upgrades().said == "done: joined")
    }

    @Test("A file that is too large is named as its note names it, and tried again each time") func aFileThatIsTooLarge() async throws {
        let device = try SealedDevice.toUpgrade()
        let old = device.oldAccount
        device.server.change { $0.before = { $0.isFile && $0.route.last == ID(40) ? Fake.refuse(413) : nil } }
        let left = try #require(await device.upgrades().asked(MoveItem.file, ID(40)))
        #expect(left.reason == .tooLarge && left.title == "file 40.txt" && left.noteId == ID(1) && (left.size ?? 0) > 0)
        device.isHonest()
        #expect(await device.upgrades().said == "done: joined")
        try await device.hasMoved(from: old)
    }

    @Test("A server that refuses everything doesn't make the person leave everything behind") func aServerThatRefusesEverything() async throws {
        let device = try SealedDevice.toUpgrade()
        device.server.change { $0.before = { $0.isItems || $0.isFile ? Fake.refuse(400) : nil } }
        #expect(await device.upgrades().said == "stopped: unreadableReply")
    }

    @Test("More left behind than can be named says so, and keeps what was sent") func tooMuchLeftBehind() async throws {
        let device = try SealedDevice.toUpgrade { try $0.plantMuch(); try $0.plantNote("odd") }
        device.server.change { $0.before = { $0.isCommit ? Fake.refuse(413) : nil } }
        #expect(await device.agreeing { await device.upgrades(agreed: $0) }.outcome.said == "stopped: tooMuchLeft")
        #expect(try device.moveRows() > 2)
    }

    @Test("A commit with numbers that never fit is no use after ten") func numbersThatNeverFit() async throws {
        let device = try SealedDevice.toUpgrade()
        device.server.change { $0.before = { $0.isCommit ? Fake.refuse(409, "copy_incomplete") : nil } }
        #expect(await device.upgrades().said == "stopped: copyIncomplete" && device.count(\.isCommit) == 10)
        #expect(try device.moveRows() > 2)
    }

    // MARK: - Waits

    enum Fault: CaseIterable, Sendable {
        case busy, slow, broken, offline, lost

        var reply: FakeSealedServer.Reply {
            switch self {
            case .busy: .status(429, headers: ["Retry-After": "7"])
            case .slow: .failure(.timedOut)
            case .broken: .status(500)
            case .offline: .failure(.notConnectedToInternet)
            case .lost: .failure(.networkConnectionLost)
            }
        }

        var wait: TimeInterval { switch self { case .busy: 7; case .slow: 15; case .broken, .offline: 60; case .lost: 2 } }
    }

    /// Coming back from the background the app finds every connection lost.
    @Test("A server that can't be had for a moment is asked again, and nothing is lost", arguments: Fault.allCases)
    func whatPassesIsAskedForAgain(_ fault: Fault) async throws {
        let device = try SealedDevice.toUpgrade()
        let old = device.oldAccount
        let (failed, told) = (OSAllocatedUnfairLock(initialState: Set<String>()), OSAllocatedUnfairLock(initialState: [TimeInterval?]()))
        device.server.change {
            $0.before = { request in
                // Joining has waits of its own
                guard device.server.vault(of: device.account).state == "legacy", request.step.contains("vault/next") || device.count(\.isStart) > 1,
                      failed.withLock({ $0.insert(request.step).inserted }) else { return nil }
                return fault.reply
            }
        }
        var options = MoveOptions(purpose: .upgrade, password: Quick.password)
        options.onWaiting = { seconds in told.withLock { $0.append(seconds) } }
        #expect(await device.moves(options).said == "done: joined")
        let waits = device.around.state.withLock(\.waits)
        #expect(Set(waits) == [fault.wait] && waits.count > 5)
        #expect(told.withLock { $0 } == waits.flatMap { [$0, nil] })
        try await device.hasMoved(from: old)
    }

    @Test("Ten failures in a row end it, with what the server asked for, and it goes on later") func tenFailuresEndIt() async throws {
        let device = try SealedDevice.toUpgrade()
        device.server.change { $0.before = { $0.isItems ? .status(503, headers: ["Retry-After": "30"]) : nil } }
        #expect(await device.upgrades().said == "stopped: busy(retryAfter: 30.0)")
        #expect(device.count(\.isItems) == 10 && device.around.state.withLock(\.waits.count) == 9)
        device.isHonest()
        #expect(await device.upgrades().said == "done: joined")
    }

    @Test("A commit whose reply is lost is sent again, and the account has moved once") func aLostReplyIsAskedForAgain() async throws {
        let device = try SealedDevice.toUpgrade()
        device.changeOld { $0.lose("file \(ID(44))") }
        let (old, lost) = (device.oldAccount, OSAllocatedUnfairLock(initialState: 0))
        device.server.change { $0.after = { request, _ in request.isCommit && lost.withLock({ $0 += 1; return $0 }) < 3 ? .failure(.networkConnectionLost) : nil } }
        #expect(await device.upgrades().said == "done: joined" && device.count(\.isCommit) == 3)
        #expect(device.around.state.withLock(\.waits) == [2, 60])
        try await device.hasMoved(from: old)
    }

    /// What the server says to everything after the commit, whose answer was lost, or what broke here after one that wasn't.
    enum Since: CaseIterable, Sendable {
        case revoked, closed, switchedOff, isFull, brokenHere

        var reply: FakeSealedServer.Reply? {
            switch self {
            case .revoked: Fake.refuse(401)
            case .closed: Fake.refuse(403)
            case .switchedOff: Fake.refuse(403, "sealed_sync_off")
            case .isFull: Fake.refuse(507, "storage_quota_exceeded")
            case .brokenHere: nil
            }
        }

        var said: String { [.revoked: "revoked", .closed: "disabled", .switchedOff: "switchedOff", .isFull: "overQuota"][self] ?? "" }
    }

    /// The device can be let out between the two.
    @Test("Nobody is told that nothing came of a move that went through", arguments: [true, false], Since.allCases)
    func aRefusalAfterALostReplyIsNoAnswer(isUpgrade: Bool, _ since: Since) async throws {
        let device = try isUpgrade ? SealedDevice.toUpgrade() : .toReplace()
        device.changeOld { $0.lose("file \(ID(44))") }
        let isMade = OSAllocatedUnfairLock(initialState: false)
        func runs() async -> String { await (isUpgrade ? device.upgrades() : device.replaces()).said }
        device.server.change {
            $0.before = { _ in isMade.withLock { $0 } ? since.reply : nil }
            $0.after = { request, _ in
                guard request.isCommit, !isMade.withLock({ let was = $0; $0 = true; return was }) else { return nil }
                if since == .brokenHere { try? device.write { try $0.execute(sql: "ALTER TABLE sealed_move RENAME TO aside") } }
                return since == .brokenHere ? nil : .failure(.networkConnectionLost)
            }
        }
        let said = await runs()
        #expect(since == .brokenHere ? said.hasPrefix("stopped: failed") && said.hasSuffix(", may be done") : said == "stopped: \(since.said), may be done")
        #expect(device.server.vault(of: device.account).generation == (isUpgrade ? 1 : 2))
        device.isHonest()
        if since == .brokenHere { try device.write { try $0.execute(sql: "ALTER TABLE aside RENAME TO sealed_move") } }
        #expect(await runs().hasPrefix("done: joined"))
    }

    /// The first commit is lost on its way, and something that can't be moved arrives before the second.
    @Test("What would be left behind is only asked about if the account hasn't moved after all", arguments: [true, false])
    func aQuestionAfterALostReply(isReadable: Bool) async throws {
        let device = try SealedDevice.toUpgrade()
        device.once(before: \.isCommit) {
            try device.changeOld { try $0.plantNote(ID(60), content: "{}") }
            return .failure(.networkConnectionLost)
        }
        device.server.change { hooks in
            let once = hooks.before
            hooks.before = { request in
                if !isReadable, request.step == "GET v2/vault", device.count(\.isCommit) > 1 { return .failure(.notConnectedToInternet) }
                return once(request)
            }
        }
        #expect(await device.upgrades().said == (isReadable ? "asks: note:\(ID(60))" : "stopped: offline, may be done"))
    }

    /// The account is given yet another key before this device hears of its own.
    @Test("Who replaced the key as another device did too isn't told that nothing came of it") func anotherKeyRightAfterTheCommit() async throws {
        let device = try SealedDevice.toReplace()
        device.server.change { $0.after = { request, reply in
            request.isCommit && Fake.isSuccess(reply) ? .failure(.networkConnectionLost) : nil
        } }
        let syncKey = WrappedSyncKey.generate()
        let keyId = try SyncKeys(syncKey: syncKey).keyId
        let wrapped = try WrappedSyncKey.wrap(syncKey, password: Quick.password, userId: device.account.userId, generation: 3)
        Self.whileWaiting(device) {
            device.isHonest()
            device.server.vault(of: device.account) { vault in
                guard vault.generation == 2 else { return }
                (vault.generation, vault.highest, vault.keyId, vault.items, vault.blobs) = (3, 3, keyId, [:], [:])
                vault.write(wrapped)
            }
        }
        let said = await device.replaces().said
        #expect(said == "stopped: needsKey, may be done")
    }

    @Test("Who gives the account another key hears if notes under the old one may still be on the server", arguments: [true, false])
    func theServerIsAskedToFinishDeleting(answers: Bool) async throws {
        let device = try SealedDevice.toReplace()
        await device.losesTheReply { await device.replaces() }
        let commits = device.count(\.isCommit)
        if !answers { device.server.change { $0.before = { $0.isCommit ? Fake.refuse(500) : nil } } }
        #expect(await device.replaces().said == (answers ? "done: joined" : "done: joined, old copies"))
        #expect(device.count(\.isCommit) == commits + 1)
    }

    @Test("A move that takes long isn't taken for abandoned") func theServerHearsOfItEveryTenMinutes() async throws {
        let device = try SealedDevice.toUpgrade()
        device.server.change {
            $0.before = { request in
                if request.step.hasPrefix("GET v1/sync/attachments") { device.clock.pass(days: 11 / 1440) }
                return nil
            }
        }
        #expect(await device.upgrades().said == "done: joined" && device.count(\.isStart) > 3)
    }

    // MARK: - Another's

    private static func takesOver(_ device: SealedDevice) async throws -> SealedDevice {
        let other = try SealedDevice(on: device.server, as: device.server.account(like: device.account), joined: false)
        try other.isLocked(with: Quick.password)
        device.server.change { $0.now += 16 * 60 }
        other.once(before: \.isItems) { Fake.refuse(403) }
        #expect(await other.upgrades(takingOver: true).said == "stopped: disabled")
        other.isHonest()
        return other
    }

    @Test("A move that another device has taken over says whose it is, and can be taken back") func itIsTakenOver() async throws {
        let device = try SealedDevice.toUpgrade()
        let old = device.oldAccount
        try await device.stopsHalfway { await device.upgrades() }
        _ = try await Self.takesOver(device)
        #expect(try await device.upgrades().said == "takenOver: Laptop" && device.moveRows() == 0)
        #expect(await device.upgrades().said == "inProgress: Laptop")
        #expect(await device.upgrades(takingOver: true).said == "inProgress: Laptop")
        device.server.change { $0.now += 16 * 60 }
        #expect(await device.upgrades().said == "inProgress: Laptop") // not unasked
        #expect(await device.upgrades(takingOver: true).said == "done: joined")
        try await device.hasMoved(from: old)
    }

    @Test("A move that is taken over while it runs ends, and keeps nothing") func itIsTakenOverInTheMiddle() async throws {
        let device = try SealedDevice.toUpgrade()
        let other = device.server.account(like: device.account)
        device.once(before: \.isFile) {
            device.server.vault(of: device.account) { vault in
                vault.move = FakeSealedServer.Move(moveId: "theirs", by: other.apiKey, generation: 2, activeAt: FakeSealedServer.Move.start)
            }
            return nil
        }
        #expect(try await device.upgrades().said == "takenOver: Laptop" && device.moveRows() == 0)
    }

    @Test("An account that another device has moved by then is joined") func anotherHasFinishedIt() async throws {
        let device = try SealedDevice.toUpgrade()
        try await device.stopsHalfway { await device.upgrades() }
        let other = try await Self.takesOver(device)
        #expect(await other.upgrades().said == "done: joined")
        #expect(try await device.upgrades().said == "stopped: needsKey" && device.moveRows() == 0)
        guard case .joined(_, passwordDiffers: false) = await device.service.join(password: Quick.password) else {
            Issue.record("it doesn't join")
            return
        }
    }

    @Test("A move of an account that is emptied ends", arguments: [true, false]) func theAccountIsEmptied(isInTheMiddle: Bool) async throws {
        let device = try SealedDevice.toReplace()
        let empty: @Sendable () -> Void = { device.server.vault(of: device.account) { $0.empty(at: 5) } }
        if isInTheMiddle {
            device.once(before: \.isFile) { empty(); return nil }
        } else {
            try await device.stopsHalfway { await device.replaces() }
            empty()
        }
        #expect(try await device.replaces().said == "stopped: serverEmpty" && device.moveRows() == 0)
    }

    @Test("A move that the server has forgotten begins again under another key") func theServerForgetsIt() async throws {
        let device = try SealedDevice.toUpgrade()
        let old = device.oldAccount
        try await device.stopsHalfway { await device.upgrades() }
        let keyId = try device.pendingKeyId
        device.server.vault(of: device.account) { $0.move = nil }
        #expect(await device.upgrades().said == "done: joined")
        #expect(try await device.hasMoved(from: old).keys.keyId != keyId)
    }

    @Test("A server that was put back to last week, or is of an older version, doesn't cost the key", arguments: [true, false])
    func aServerThatIsBehindCostsNoKey(isOld: Bool) async throws {
        let device = try SealedDevice.toUpgrade()
        try await device.stopsHalfway { await device.upgrades() }
        let rows = try device.moveRows()
        if isOld {
            device.server.change { $0.isOld = true }
        } else {
            try device.write { try SyncRepository.hasSeen(9, in: $0) }
        }
        #expect(await device.upgrades().said == (isOld ? "stopped: oldServer" : "stopped: lowerGeneration"))
        #expect(try device.moveRows() == rows)
    }

    // MARK: - The record

    @Test("The key is stored before anything is sent that only it opens, and a page is done only once it's in the copy")
    func theKeyComesFirst() async throws {
        let device = try SealedDevice.toUpgrade()
        device.changeOld { $0.lose("file \(ID(44))") }
        let held = OSAllocatedUnfairLock(initialState: [(keyId: String?, cursor: String?)]())
        device.server.change {
            $0.before = { request in
                guard request.isItems || request.isFile || request.isCommit else { return nil }
                let row = try? device.read { try Row.fetchOne($0, sql: "SELECT key_id, cursor FROM sealed_move") }
                let (keyId, cursor): (String?, String?) = (row?["key_id"], row?["cursor"])
                held.withLock { $0.append((keyId, cursor)) }
                return nil
            }
        }
        #expect(await device.upgrades().said == "done: joined")
        let (all, keyId) = (held.withLock { $0 }, try await device.opened().keys.keyId)
        #expect(all.count > 3 && all.allSatisfy { $0.keyId == keyId })
        #expect(all.dropLast().allSatisfy { $0.cursor == "" } && all.last?.cursor != "")
    }

    enum Damage: CaseIterable, Sendable { case isGone, otherMove, otherGeneration, unreadableKey, notItsKey, lacksRows, isOnlyNamed, lostByServer, otherRevision }

    @Test("A damaged record of a move costs no note", arguments: Damage.allCases) func aDamagedRecord(_ damage: Damage) async throws {
        let device = try SealedDevice.toUpgrade()
        let old = device.oldAccount
        try await device.stopsHalfway { await device.upgrades() }
        let (keyId, items, ends) = (try device.pendingKeyId, device.count(\.isItems), device.count(\.isEnd))
        func change(_ change: @Sendable (inout FakeSealedServer.Move) -> Void) {
            device.server.vault(of: device.account) { vault in
                guard var move = vault.move else { return }
                change(&move)
                vault.move = move
            }
        }
        switch damage {
        case .isGone: try device.write { try $0.execute(sql: "DELETE FROM sealed_move; DELETE FROM sealed_move_items") }
        case .otherMove:
            device.server.vault(of: device.account) { vault in
                let move = vault.move!
                vault.move = FakeSealedServer.Move(moveId: "another", by: move.by, generation: move.generation, activeAt: move.activeAt)
            }
        case .otherGeneration: try device.write { try $0.execute(sql: "UPDATE sealed_move SET generation = generation + 1") }
        case .unreadableKey: try device.write { try $0.execute(sql: "UPDATE sealed_move SET pending_key = 'x'") }
        case .notItsKey: try device.write { try $0.execute(sql: "UPDATE sealed_move SET key_id = 'AAAAAAAAAAAAAAAAAAAAAA'") }
        case .lacksRows: try device.write { try $0.execute(sql: "DELETE FROM sealed_move_items WHERE id IN ('\(ID(1))', '\(ID(41))')") }
        case .isOnlyNamed:
            change { $0.items["note \(ID(1))"] = nil }
            try device.write { db in
                try db.execute(sql: """
                    UPDATE sealed_move_items SET state = 'named' WHERE id = '\(ID(1))';
                    INSERT INTO sealed_move_items (kind, id, state) VALUES ('note', 'gone since', 'named')
                    """)
            }
        case .lostByServer: change { ($0.items["note \(ID(1))"], $0.blobs[ID(41)]) = (nil, nil) }
        case .otherRevision: change { $0.items["note \(ID(1))"]?.rev = SyncKeys.newToken() }
        }
        #expect(await device.upgrades().said == "done: joined")
        let isSameKey = try await device.hasMoved(from: old).keys.keyId == keyId
        #expect(isSameKey == [.lacksRows, .isOnlyNamed, .lostByServer, .otherRevision].contains(damage))
        #expect((device.count(\.isEnd) > ends) == [.isGone, .otherGeneration, .unreadableKey, .notItsKey].contains(damage))
        #expect(device.count(\.isItems) == items + 1)
    }

    @Test("Nothing is stored for a move that is over, nor is the next one taken away with it") func theRecordIsOfOneMove() async throws {
        let device = try SealedDevice.toUpgrade()
        try await device.stopsHalfway { await device.upgrades() }
        let move = try #require(try device.read(SyncRepository.storedMove))
        let (row, rows) = (MoveItem(kind: "note", id: "new"), try device.moveRows())
        try device.write { try $0.execute(sql: "UPDATE sealed_move SET pending_key = 'another'") }
        #expect(throws: SealedSyncStop.left) { try device.write { try SyncRepository.settle([row], of: move, cursor: "further", in: $0) } }
        try device.write { try SyncRepository.discard(move, in: $0) }
        #expect(try device.moveRows() == rows)
    }

    @Test("Nothing that was taken is sent twice, and no file goes twice because of a stop") func nothingGoesTwice() async throws {
        let device = try SealedDevice.toUpgrade()
        device.server.change { $0.after = { request, _ in
            if request.isFile, device.count(\.isFile) == 2 { Task { await device.service.stopMove() } }
            return nil
        } }
        let first = await device.upgrades()
        device.isHonest()
        if first.said != "done: joined" {
            #expect(first.said == "stopped: cancelled")
            #expect(await device.upgrades().said == "done: joined")
        }
        // The reply to the one that was under way can have come too late
        let files = device.server.requests.filter(\.isFile).compactMap(\.route.last)
        #expect(Set(files).count == 4 && files.count <= 5 && device.count(\.isItems) <= 2)
    }

    // MARK: - The person

    private static func whileWaiting(_ device: SealedDevice, _ act: @escaping @Sendable () async -> Void) {
        device.around.state.withLock { $0.whileWaiting = act }
    }

    @Test("A stopped move goes on later, whichever way it was stopped", arguments: [true, false]) func itCanBeStopped(byTask: Bool) async throws {
        let device = try SealedDevice.toUpgrade()
        let old = device.oldAccount
        device.server.change { $0.before = { $0.isItems ? .status(503) : nil } }
        let running = OSAllocatedUnfairLock(initialState: Task<String, Never>?.none)
        Self.whileWaiting(device) {
            if byTask { running.withLock { $0 }?.cancel() } else { await device.service.stopMove() }
        }
        // It has to be there before it's cancelled
        let task = running.withLock { running in
            let task = Task { await device.upgrades().said }
            running = task
            return task
        }
        #expect(await task.value == "stopped: cancelled")
        #expect(try device.count(\.isItems) == 1 && device.moveRows() > 1)
        device.isHonest()
        Self.whileWaiting(device) {}
        #expect(await device.upgrades().said == "done: joined")
        try await device.hasMoved(from: old)
    }

    /// Wait in a request for something of the service.
    private static func waiting(_ work: @escaping @Sendable () async -> Void) {
        let isDone = DispatchSemaphore(value: 0)
        Task.detached {
            await work()
            isDone.signal()
        }
        isDone.wait()
    }

    enum OtherStep: CaseIterable, Sendable { case syncBefore, joining }

    /// At the first page of each, of which there are more.
    @Test("A stop is heard in the sync before a move and in the joining after it", arguments: [true, false], OtherStep.allCases)
    func theStepsAroundItCanBeStopped(isUpgrade: Bool, _ step: OtherStep) async throws {
        let device = try isUpgrade ? SealedDevice.toUpgrade { old in for n in 1...1000 { try old.plantNote(ID(n)) } } : .toReplace()
        func runs() async -> String { await (isUpgrade ? device.upgrades() : device.replaces()).said }
        let (hasCommitted, stoppedAt) = (OSAllocatedUnfairLock(initialState: false), OSAllocatedUnfairLock(initialState: Int?.none))
        device.server.change {
            $0.before = { request in
                guard request.step.hasSuffix("sync/pull"), hasCommitted.withLock({ $0 }) == (step == .joining),
                      stoppedAt.withLock({ $0 }) == nil else { return nil }
                stoppedAt.withLock { $0 = device.server.requests.count }
                Self.waiting { await device.service.stopMove() }
                return nil
            }
            $0.after = { request, reply in
                if request.isCommit, Fake.isSuccess(reply) { hasCommitted.withLock { $0 = true } }
                return nil
            }
        }
        let said = await runs()
        #expect(said == (step == .joining ? "done: cancelled" : "stopped: cancelled"))
        await device.server.hasAnswered()
        #expect(device.server.requests.count == stoppedAt.withLock { $0 })
        device.isHonest()
        // It's in the account by then, so its next sync does the rest
        if step == .joining { try await device.synced() } else { #expect(await runs() == "done: joined") }
        _ = try await device.opened()
    }

    @Test("A stop while the answer to the commit is lost says what came of it, or that it isn't known", arguments: [true, false])
    func aStopDoesNotHideThatItMoved(isOffline: Bool) async throws {
        let device = try SealedDevice.toUpgrade()
        device.changeOld { $0.lose("file \(ID(44))") }
        let isMade = OSAllocatedUnfairLock(initialState: false)
        device.server.change {
            $0.before = { _ in isOffline && isMade.withLock { $0 } ? .failure(.notConnectedToInternet) : nil }
            $0.after = { request, _ in
                guard request.isCommit else { return nil }
                isMade.withLock { $0 = true }
                return .failure(.timedOut)
            }
        }
        Self.whileWaiting(device) { await device.service.stopMove() }
        #expect(await device.upgrades().said == (isOffline ? "stopped: cancelled, may be done" : "done: cancelled"))
        device.isHonest()
        Self.whileWaiting(device) {}
        #expect(await device.upgrades().said == "done: joined")
    }

    enum End: CaseIterable, Sendable { case locked, left }

    @Test("Nothing more is asked once the app is locked or sync is switched off, and it goes on from there", arguments: End.allCases, [true, false])
    func itEndsWithTheApp(_ end: End, atTheCommit: Bool) async throws {
        let device = try SealedDevice.toUpgrade()
        device.changeOld { $0.lose("file \(ID(44))") }
        let isOver = OSAllocatedUnfairLock(initialState: false)
        device.server.change {
            $0.before = { request in
                if isOver.withLock({ $0 }) { Issue.record("it still asks for \(request.step)") }
                return nil
            }
            $0.after = { request, _ in
                guard atTheCommit ? request.isCommit : request.isItems else { return nil }
                return .failure(.timedOut)
            }
        }
        Self.whileWaiting(device) {
            isOver.withLock { $0 = true }
            switch end {
            case .locked: await device.service.stop()
            case .left: try? device.sync.beginAccount(userId: device.account.userId)
            }
        }
        let said = await device.upgrades().said
        #expect(said == "stopped: \(end)" + (atTheCommit ? ", may be done" : ""))
        #expect(device.server.vault(of: device.account).state == (atTheCommit ? "ready" : "legacy"))
        device.isHonest()
        Self.whileWaiting(device) {}
        guard end == .locked else {
            // That connection is over, and the move with it
            #expect(try device.moveRows() == 0)
            return
        }
        #expect(await device.reopened().upgrades().said == "done: joined")
    }

    @Test("The person is told how far it is, and not all the time") func progressIsToldNowAndThen() async throws {
        let device = try SealedDevice.toUpgrade { old in for n in 100..<400 { try old.plantNote(ID(n)) } }
        let told = OSAllocatedUnfairLock(initialState: [Date]())
        device.server.change { $0.before = { _ in device.clock.pass(days: 0.1 / 86_400); return nil } }
        var options = MoveOptions(purpose: .upgrade, password: Quick.password)
        options.onProgress = { _ in told.withLock { $0.append(device.clock.now) } }
        #expect(await device.moves(options).said == "done: joined")
        let times = told.withLock { $0 }
        #expect(times.count > 2)
        #expect(zip(times.dropFirst(), times).dropLast().allSatisfy { $0.timeIntervalSince($1) >= 0.25 })
    }

    @Test("Printing what a move is given shows no password, and printing what it leaves no title") func nothingPrivateIsPrinted() async throws {
        let options = MoveOptions(purpose: .replaceKey(newPassword: Quick.nextPassword), password: Quick.password)
        var text = "\(options) \(String(reflecting: options))"
        dump(options, to: &text)
        #expect(!text.contains(Quick.password) && !text.contains(Quick.nextPassword))
        let device = try SealedDevice.toUpgrade { try $0.plantNote("my-note", "a title") }
        let left = try #require(await device.upgrades().asked.first)
        var said = "\(left) \(String(reflecting: left))"
        dump(left, to: &said)
        #expect(left.title == "a title" && !said.contains("a title"))
    }

    // MARK: - Giving up

    private static func halfway() async throws -> (SealedDevice, moveId: String) {
        let device = try SealedDevice.toUpgrade()
        try await device.stopsHalfway { await device.upgrades() }
        return (device, try #require(try device.moveRecord).moveId)
    }

    @Test("A move that is given up leaves the account as it was", arguments: [false, true]) func itIsGivenUp(isReplyLost: Bool) async throws {
        let (device, moveId) = try await Self.halfway()
        let lost = OSAllocatedUnfairLock(initialState: !isReplyLost)
        device.server.change { $0.after = { request, _ in
            request.isEnd && !lost.withLock({ let was = $0; $0 = true; return was }) ? .failure(.networkConnectionLost) : nil
        } }
        #expect(await device.service.giveUpMove(moveId).said == "gaveUp")
        let vault = device.server.vault(of: device.account)
        #expect(try vault.state == "legacy" && vault.move == nil && device.moveRows() == 0)
        #expect(await device.service.giveUpMove(moveId).said == "gaveUp")
        #expect(await device.upgrades().said == "done: joined")
    }

    @Test("Giving up what has gone through deletes nothing, and the key is kept") func whatHasGoneThroughIsNotGivenUp() async throws {
        let device = try SealedDevice.toUpgrade()
        let old = device.oldAccount
        await device.losesTheReply { await device.upgrades() }
        let (record, ends) = (try #require(try device.moveRecord), device.count(\.isEnd))
        #expect(await device.service.giveUpMove(record.moveId).said == "committed")
        #expect(try device.count(\.isEnd) == ends && device.moveRecord?.moveId == record.moveId)
        #expect(await device.upgrades().said == "done: joined")
        try await device.hasMoved(from: old)
    }

    /// The commit was on its way all the while.
    @Test("A commit that gets there just before the end of the move keeps its key") func aCommitThatComesLate() async throws {
        let device = try SealedDevice.toUpgrade()
        device.changeOld { $0.lose("file \(ID(44))") }
        let commit = OSAllocatedUnfairLock(initialState: Request?.none)
        device.server.change { $0.before = { request in
            guard request.isCommit else { return nil }
            commit.withLock { $0 = request }
            return .failure(.notConnectedToInternet)
        } }
        #expect(await device.upgrades().said == "stopped: offline")
        let record = try #require(try device.moveRecord)
        device.once(before: \.isEnd) {
            let late = commit.withLock { $0 }!
            #expect(Fake.isSuccess(device.server.change { $0.answer(late) }))
            return nil
        }
        #expect(await device.service.giveUpMove(record.moveId).said == "committed")
        #expect(try device.moveRecord?.moveId == record.moveId)
        #expect(await device.upgrades().said == "done: joined")
    }

    /// As the one above, but the person begins again: the server then starts another move, whose id isn't the record's.
    @Test("A commit that gets there just before the next start keeps its key", arguments: [true, false])
    func aCommitThatComesBeforeTheStart(isUpgrade: Bool) async throws {
        let device = try isUpgrade ? SealedDevice.toUpgrade() : .toReplace()
        device.changeOld { $0.lose("file \(ID(44))") }
        device.server.vault(of: device.account) { $0.blobs[ID(44)] = nil }
        func runs() async -> String { await (isUpgrade ? device.upgrades() : device.replaces()).said }
        let commit = OSAllocatedUnfairLock(initialState: Request?.none)
        device.server.change { $0.before = { request in
            guard request.isCommit else { return nil }
            commit.withLock { $0 = request }
            return .failure(.notConnectedToInternet)
        } }
        #expect(await runs() == "stopped: offline")
        device.once(before: \.isStart) {
            let late = commit.withLock { $0 }!
            #expect(Fake.isSuccess(device.server.change { $0.answer(late) }))
            return nil
        }
        #expect(await runs().hasPrefix("done: joined"))
    }

    /// When the server gets to items that the app gave up waiting for, and has sent again since.
    enum Arrival: CaseIterable, Sendable { case beforeTheList, beforeTheCommit }

    @Test("Items that the server gets to late don't bring back an old text", arguments: Arrival.allCases)
    func itemsThatComeLate(_ arrival: Arrival) async throws {
        let device = try SealedDevice.toUpgrade()
        try device.changeOld { old in
            // A commit would be refused for it, and the copy looked at again
            old.lose("file \(ID(44))")
            try old.plantNote(ID(1), "before", files: [OldAccount.file(ID(40))], chain: [SealedDevice.hash("before")])
        }
        let (late, hasArrived) = (OSAllocatedUnfairLock(initialState: Request?.none), OSAllocatedUnfairLock(initialState: false))
        device.server.change { $0.before = { request in
            guard let held = late.withLock({ $0 }) else {
                guard request.isItems else { return nil }
                late.withLock { $0 = request }
                // Another device writes meanwhile
                try? device.changeOld {
                    try $0.plantNote(
                        ID(1), "after", files: [OldAccount.file(ID(40))], modified: Dates.late,
                        chain: [SealedDevice.hash("after"), SealedDevice.hash("before")]
                    )
                }
                return .failure(.timedOut)
            }
            let isNew = device.server.vault(of: device.account).move?.items["note \(ID(1))"]?.ancestors.isEmpty == false
            if isNew, arrival == .beforeTheList ? request.isList : request.isCommit,
               !hasArrived.withLock({ let was = $0; $0 = true; return was }) {
                #expect(Fake.isSuccess(device.server.carryOut(held)))
            }
            return nil
        } }
        #expect(await device.upgrades().said == "done: joined")
        #expect(hasArrived.withLock { $0 })
        let text = try await device.opened().text(ID(1))
        // The commit says how many items the copy holds, not in which state: what comes between the last look at the
        // copy and the commit isn't noticed. That takes a change to the protocol
        withKnownIssue { #expect(text == "after") } when: { arrival == .beforeTheCommit }
    }

    @Test("Giving up a move from before doesn't touch the one of now") func anotherMoveIsGivenUp() async throws {
        let (device, moveId) = try await Self.halfway()
        let rows = try device.moveRows()
        #expect(await device.service.giveUpMove("before").said == "gaveUp")
        #expect(try device.moveRows() == rows && device.moveRecord?.moveId == moveId)
    }

    @Test("Giving up says that it waits, can be stopped, and forgets nothing without the server's word") func givingUpWithoutAServer() async throws {
        let (device, moveId) = try await Self.halfway()
        let rows = try device.moveRows()
        for isOnlyTheEnd in [true, false] {
            device.server.change { $0.before = { !isOnlyTheEnd || $0.isEnd ? .status(503) : nil } }
            #expect(await device.service.giveUpMove(moveId).said == "stopped: busy(retryAfter: 60.0)")
            #expect(try device.moveRows() == rows)
        }
        Self.whileWaiting(device) { await device.service.stopMove() }
        let told = OSAllocatedUnfairLock(initialState: 0)
        #expect(await device.service.giveUpMove(moveId) { _ in told.withLock { $0 += 1 } }.said == "stopped: cancelled")
        #expect(try told.withLock { $0 } == 1 && device.moveRows() == rows)
    }

    // MARK: - Who it belongs to

    @Test("A password that was changed here and not yet at the server is the account's after the move", arguments: [nil, 400, 426, 500])
    func aWaitingChangeOfThePasswordComesFirst(refusal: Int?) async throws {
        let device = try SealedDevice.toUpgrade()
        try device.isLocked(with: Quick.nextPassword)
        try device.sync.savePendingWrappedKey(try device.oldKey(with: Quick.nextPassword))
        if let refusal { device.server.change { $0.before = { $0.step == "PUT v1/auth/wrapped-key" ? Fake.refuse(refusal) : nil } } }
        // The one that was given up opens what the server has, if that took nothing
        #expect(await device.upgrades().said == "wrongPassword")
        #expect(device.count(\.isStart) == 0)
        #expect(await device.upgrades(Quick.nextPassword).said == "done: joined")
        _ = try await device.opened(with: Quick.nextPassword)
        #expect(try device.lockState() == "the same")
    }

    enum Text: CaseIterable, Sendable { case known, unknown, anothers }

    /// The server takes no change of a password any more, and this device still owes it one.
    @Test("Only the password of an account as this device last knew it gives way to the vault's own", arguments: Text.allCases)
    func whatTheServerHasDecides(_ text: Text) async throws {
        let device = try SealedDevice.toUpgrade()
        // It says which text of the server's the vault's password opened
        if text != .unknown { try device.sync.markServerKeyOpened(with: try #require(device.oldAccount.key?.blob)) }
        try device.changesPassword(to: Quick.nextPassword)
        if text == .anothers { try device.changeOld { $0.write(try device.oldKey(with: Quick.thirdPassword)) } }
        device.server.change { $0.before = { $0.step == "PUT v1/auth/wrapped-key" ? Fake.refuse(426) : nil } }
        #expect(await device.upgrades().said == "wrongPassword")
        let own = await device.upgrades(Quick.nextPassword).said
        #expect(own == (text == .anothers ? "needsPassword" : "done: joined"))
        guard text == .anothers else { return _ = try await device.opened(with: Quick.nextPassword) }
        #expect(device.count(\.isStart) == 0)
        #expect(await device.upgrades(Quick.thirdPassword).said == "done: joined, password differs")
        _ = try await device.opened(with: Quick.thirdPassword)
    }

    /// The change was made offline, and the key is replaced as soon as there's a connection.
    @Test("A password that was just changed can replace the key at once, and isn't called another device's", arguments: [nil, Quick.thirdPassword])
    func aChangeThatIsOwedGoesBeforeAReplacement(chosen: String?) async throws {
        let device = try SealedDevice.toReplace()
        try device.changesPassword(to: Quick.nextPassword)
        #expect(await device.replaces(Quick.nextPassword, with: chosen).said == "done: joined" + (chosen == nil ? "" : ", password differs"))
        _ = try await device.opened(with: chosen ?? Quick.nextPassword)
    }

    /// The change sends it in the background, and a replacement with a new password begins right after.
    @Test("A new password that reaches the server while a replacement looks at it isn't taken for a wrong one")
    func theChangeArrivesMeanwhile() async throws {
        let device = try SealedDevice.toReplace()
        try device.changesPassword(to: Quick.nextPassword)
        let owed = try #require(try device.sync.owedKey())
        let isOver = OSAllocatedUnfairLock(initialState: false)
        device.server.change {
            $0.after = { [server = device.server, account = device.account, db = device.db] request, _ in
                guard request.step == "GET v2/vault", !isOver.withLock({ let was = $0; $0 = true; return was }) else { return nil }
                server.vault(of: account) { $0.write(owed.wrapped) }
                do { try db.dbPool.write(SyncRepository.forgetOwedKey) } catch { Issue.record(error) }
                return nil
            }
        }
        #expect(await device.replaces(Quick.nextPassword).said == "done: joined")
        _ = try await device.opened(with: Quick.nextPassword)
    }

    /// Somebody who changes a password that has leaked replaces the key too.
    @Test("A key isn't replaced under the password that was given up, nor while the server lacks the new one", arguments: [nil, Quick.thirdPassword], [true, false])
    func thePasswordThatWasGivenUpReplacesNothing(chosen: String?, isTaken: Bool) async throws {
        let device = try SealedDevice.toReplace()
        try device.changesPassword(to: Quick.nextPassword)
        if !isTaken { device.server.change { $0.before = { $0.step == "PUT v2/vault/key" ? Fake.refuse(500) : nil } } }
        for password in isTaken ? [Quick.password] : [Quick.password, Quick.nextPassword] {
            #expect(await device.replaces(password, with: chosen).said == (isTaken ? "wrongPassword" : "stopped: serverFault"))
        }
        #expect(try device.count(\.isStart) == 0 && device.server.vault(of: device.account).generation == 1)
        #expect(try device.lockState() == (isTaken ? "the same" : "the same, owed"))
        device.isHonest()
        #expect(await device.replaces(Quick.nextPassword, with: chosen).said.hasPrefix("done: joined"))
        _ = try await device.opened(with: chosen ?? Quick.nextPassword)
    }

    enum Event: CaseIterable, Sendable { case none, lostReply, ownChange, ownChangeAndLostReply }

    /// An upgrade with the password that another device gave the account, and a replacement with one that was chosen.
    /// This vault's own is another, and that must never go over it, whatever this device has to send itself.
    @Test("The account keeps the password that was named for it, whatever becomes of this vault's own", arguments: [true, false], Event.allCases)
    func aNamedPasswordStaysTheAccounts(isUpgrade: Bool, _ event: Event) async throws {
        let device = try isUpgrade ? SealedDevice.toUpgrade() : .toReplace()
        device.changeOld { $0.lose("file \(ID(44))") }
        if isUpgrade { try device.changeOld { $0.write(try device.oldKey(with: Quick.nextPassword)) } }
        func runs() async -> MoveOutcome {
            await isUpgrade ? device.upgrades(Quick.nextPassword) : device.replaces(with: Quick.nextPassword)
        }
        var own = Quick.password
        if event == .ownChange || event == .ownChangeAndLostReply {
            own = Quick.thirdPassword
            device.once(before: \.isItems) { try device.changesPassword(to: Quick.thirdPassword); return nil }
        }
        if event == .lostReply || event == .ownChangeAndLostReply {
            let isOver = OSAllocatedUnfairLock(initialState: false)
            device.server.change {
                let before = $0.before
                $0.before = { isOver.withLock { $0 } ? .failure(.notConnectedToInternet) : before($0) }
                $0.after = { request, reply in
                    guard request.isCommit, Fake.isSuccess(reply) else { return nil }
                    isOver.withLock { $0 = true }
                    return .failure(.networkConnectionLost)
                }
            }
            #expect(await runs().said == "stopped: offline, may be done")
            device.isHonest()
        }
        #expect(await runs().said == "done: joined, password differs")
        #expect(try device.lockState() == "changedElsewhere")

        // Neither an unlock nor a sync sends this vault's over it
        let vault = try await device.service.sealedVault()
        let there = try #require(try await vault.readSituation().vault)
        await #expect(throws: SealedDataError.wrongPassword) { _ = try await vault.openSyncKey(of: there, password: own) }
        try await device.synced()
        _ = try await device.opened(with: Quick.nextPassword)
        #expect(try device.lockState() == "changedElsewhere")
        #expect(device.count { $0.method == "PUT" && $0.step == "PUT v2/vault/key" } == 0)
    }

    /// The joined account has a later password of another device, and a replacement is under way.
    @Test("What this device sent for one key isn't taken for what it sent for the other") func eachWrappingIsOfItsKey() async throws {
        let device = try SealedDevice.toReplace()
        try await device.stopsHalfway { await device.replaces() }
        try device.changesPassword(to: Quick.nextPassword)
        let (joined, pending) = (try device.read { try SyncRepository.owedKey(in: $0) }, try device.read { try SyncRepository.owedPendingKey(in: $0) })
        let (ofJoined, ofPending) = (try #require(joined?.wrapped), try #require(pending?.wrapped))
        let made = try device.read { try SyncRepository.madeKeys(in: $0) }
        #expect(made.contains(ofJoined) && !made.contains(ofPending))
        #expect(pending?.made.contains(ofPending) == true && pending?.made.contains(ofJoined) == false)
        #expect(await device.replaces(Quick.nextPassword).said == "done: joined")
        #expect(try device.lockState() == "the same")
    }
}
