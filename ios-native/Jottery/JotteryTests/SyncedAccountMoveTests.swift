import Foundation
import GRDB
import os
import Testing

@testable import Jottery

/// Upgrading the account and replacing its key, as the person sees them.
@MainActor
@Suite(.lettingGo)
struct SyncedAccountMoveTests {
    private typealias Quick = MadeUp.Quick

    private func upgrading(_ plant: (inout OldAccount) throws -> Void = { try $0.plantMuch() }) async throws -> AccountApp {
        let app = try await AccountApp(.toUpgrade(plant))
        await app.account.look()
        return app
    }

    @Test("An upgrade says that it is done, and the notes are on the screen") func anUpgrade() async throws {
        let app = try await upgrading()
        let old = app.device.oldAccount
        #expect(await app.account.startMove(.upgrade, password: Quick.thirdPassword) == false)
        #expect(app.account.move == nil)
        #expect(await app.account.startMove(.upgrade, password: Quick.password))
        #expect(app.account.topCard?.body == [AccountWords(.moveWaits)])
        await app.isIdle()
        #expect(app.account.moveSaid == "done" && app.account.need == .nothing && app.account.canReplaceKey)
        #expect(app.state.notes.count == 2 && app.state.archivedNotes.count == 1)
        try await app.device.hasMoved(from: old)
        app.account.dismissMove()
        // The server had lost a file before
        #expect(app.account.topCard == nil && app.account.settingsCards.map(\.id) == [.outOfStep])
    }

    @Test("What can't be converted is only left behind as it was shown, and what is new is marked") func leavingBehind() async throws {
        let app = try await upgrading { try $0.plantBad() }
        _ = await app.account.startMove(.upgrade, password: Quick.password)
        await app.isIdle()
        #expect(app.account.moveSaid == "agree: 4" && app.account.topCard?.title == AccountWords(.leftTitle))
        app.device.server.vault(of: app.device.account) { try! $0.old!.plantNote(ID(70), content: "broken") }
        app.account.agreeToLeave(copyNotes: false)
        await app.isIdle()
        #expect(app.account.moveSaid == "agree: 5, 1 new")
        for _ in 1...3 { // what goes with it is only known then
            app.account.agreeToLeave(copyNotes: false)
            await app.isIdle()
        }
        #expect(app.account.moveSaid == "done, 6 left")
    }

    @Test("A note that is kept as another is in the list as soon as the upgrade is done") func copies() async throws {
        let app = try await upgrading { try $0.plantBad() }
        _ = await app.account.startMove(.upgrade, password: Quick.password)
        await app.isIdle()
        let before = app.state.notes.map(\.id)
        for _ in 1...4 {
            guard case .agree = app.account.move?.step else { break }
            app.account.agreeToLeave(copyNotes: true)
            await app.isIdle()
        }
        #expect(app.account.moveSaid.hasPrefix("done"))
        let stored = try app.device.read { try String.fetchAll($0, sql: "SELECT id FROM notes WHERE deleted = 0 AND archived = 0") }
        // One of them can't be read
        let copies = Set(stored).subtracting(before + [ID(60)])
        #expect(!copies.isEmpty && copies.isSubset(of: app.state.notes.map(\.id)))
    }

    /// The edit's own sync was turned away, and the move had sent what there was.
    @Test("What was written at the very end of an upgrade goes up afterwards, without another edit") func writtenMeanwhile() async throws {
        let first = try await upgrading()
        _ = await first.account.startMove(.upgrade, password: Quick.password)
        await first.isIdle()
        let steps = first.requests.count
        let app = try await upgrading()
        let device = app.device
        let written = OSAllocatedUnfairLock<String?>(initialState: nil)
        device.server.change {
            $0.after = { [server = device.server] _, _ in
                guard written.withLock({ $0 }) == nil, server.requests.count == steps else { return nil }
                do {
                    let id = try device.note("written meanwhile")
                    written.withLock { $0 = id }
                } catch { Issue.record(error) }
                return nil
            }
        }
        app.state.autoSyncPause = { _ in }
        _ = await app.account.startMove(.upgrade, password: Quick.password)
        await app.isIdle()
        let id = try #require(written.withLock { $0 })
        #expect(app.account.moveSaid == "done")
        await waitUntil { device.server.held("note", id, in: device.account) != nil }
        #expect(try await device.opened().text(id) == "written meanwhile")
    }

    @Test("A stopped upgrade loses nothing, isn't called finished, and doesn't start again by itself") func stopping() async throws {
        let app = try await upgrading()
        let gate = AsyncGate()
        app.device.around.state.withLock { $0.whileWaiting = { await gate.wait() } }
        app.device.server.change { $0.before = { $0.isItems ? .failure(.networkConnectionLost) : nil } }
        _ = await app.account.startMove(.upgrade, password: Quick.password)
        await waitUntil { if case .running(let running) = app.account.move?.step { running.waiting != nil } else { false } }
        app.account.stopMove()
        await gate.open()
        await app.isIdle()
        #expect(app.account.moveSaid == "stopped: cancelled, isKept")
        #expect(app.account.need == .unfinished(.upgrade, mayBeDone: false))

        app.device.isHonest()
        let later = try await app.reopened()
        #expect(await later.account.followUp(password: Quick.password) == false)
        #expect(later.account.move == nil && later.account.topCard?.title == AccountWords(.moveUnfinishedUpgrade))
        #expect(await later.account.carryOn(password: Quick.password))
        await later.isIdle()
        #expect(later.account.moveSaid == "done")
    }

    @Test("An upgrade that the app was closed in goes on by itself at the next unlock with the password") func closed() async throws {
        let app = try await upgrading()
        try await app.device.stopsHalfway { await app.device.upgrades() }
        let byFace = try await app.reopened()
        #expect(await byFace.account.followUp(password: nil) == false)
        #expect(byFace.account.need == .unfinished(.upgrade, mayBeDone: false) && byFace.account.move == nil)
        let later = try await byFace.reopened()
        _ = await later.account.followUp(password: Quick.password)
        await later.isIdle()
        #expect(later.account.moveSaid == "done")
    }

    /// What the person has to see to isn't tried again at every unlock.
    @Test("An upgrade that the server refuses starts again at every unlock, or one that only lost the connection never does", arguments: [true, false])
    func afterAStop(isRefused: Bool) async throws {
        let app = try await upgrading()
        app.device.server.change { $0.before = { $0.isItems ? isRefused ? FakeSealedServer.refuse(403) : .failure(.notConnectedToInternet) : nil } }
        _ = await app.account.startMove(.upgrade, password: Quick.password)
        await app.isIdle()
        #expect(app.account.moveSaid == (isRefused ? "stopped: disabled, isKept" : "stopped: offline, isKept"))
        app.device.isHonest()
        let later = try await app.reopened()
        _ = await later.account.followUp(password: Quick.password)
        await later.isIdle()
        #expect(later.account.moveSaid == (isRefused ? "-" : "done"))
        guard isRefused else { return }
        #expect(later.account.topCard?.title == AccountWords(.moveUnfinishedUpgrade))
        #expect(await later.account.carryOn(password: Quick.password))
        await later.isIdle()
        #expect(later.account.moveSaid == "done")
    }

    @Test("While nobody knows whether the server switched, nobody is told that it hasn't") func uncertain() async throws {
        let app = try await upgrading()
        await app.device.losesTheReply {
            _ = await app.account.startMove(.upgrade, password: Quick.password)
            await app.isIdle()
            return MoveOutcome(result: .stopped(.sync(.offline), mayBeDone: true), copiedNoteIds: [])
        }
        #expect(app.account.moveSaid == "stopped: offline, mayBeDone")
        #expect(app.account.need == .unfinished(.upgrade, mayBeDone: true))

        // Still out of reach after the app was closed
        app.device.server.change { $0.before = { _ in .failure(.notConnectedToInternet) } }
        let offline = try await app.reopened()
        _ = await offline.account.followUp(password: Quick.password)
        await offline.isIdle()
        #expect(offline.account.need == .unfinished(.upgrade, mayBeDone: true))
        #expect(offline.account.settingsCards.first?.title == AccountWords(.moveUncertainTitle))

        app.device.isHonest()
        let later = try await offline.reopened()
        #expect(await later.account.followUp(password: Quick.password))
        await later.isIdle()
        #expect(later.account.moveSaid == "done" && later.account.need == .nothing)
    }

    /// Hidden, it went on being called uncertain after it was known to be done, beside notes that sync.
    @Test("A hidden upgrade whose end the next sync finds is never said to be done", arguments: [true, false])
    func foundDoneByASync(isReplacing: Bool) async throws {
        let app = isReplacing ? try await AccountApp(.toReplace()) : try await upgrading()
        await app.account.look()
        await app.device.losesTheReply {
            _ = await app.account.startMove(isReplacing ? .replaceKey : .upgrade, password: Quick.password)
            await app.isIdle()
            return MoveOutcome(result: .stopped(.sync(.offline), mayBeDone: true), copiedNoteIds: [])
        }
        #expect(app.account.moveSaid == "stopped: offline, mayBeDone")
        #expect(app.account.topCard?.title == AccountWords(.moveUncertainTitle))
        app.device.isHonest()
        for _ in 1...2 {
            await app.state.triggerSync()
            _ = await app.account.following?.value
            await app.isIdle()
        }
        // The phone isn't in without the password, but no longer uncertain
        #expect(app.account.moveSaid == "stopped: needsKey, isDone" && app.account.topCard?.body == [AccountWords(.joinOwn)])
        #expect(app.account.nextDialogue == .password)
        _ = await app.account.startJoining(Quick.password).value
        await app.isIdle()
        #expect(app.account.moveSaid == "done" && app.account.need == .nothing)
        #expect(app.account.topCard?.title == AccountWords(isReplacing ? .moveReplaceDone : .moveUpgradeDone))
    }

    /// The answer to the commit was lost, and later the connection too, once the switch was found.
    @Test("The server has switched, but this phone isn't in yet: nobody is told that all is done, nor that nothing has happened")
    func cutOffAfterTheSwitch() async throws {
        var said: [String] = []
        // Cut off before the switch is found, between that and getting in, and after it
        for allowed in 1...3 {
            let app = try await upgrading()
            await app.device.losesTheReply {
                _ = await app.account.startMove(.upgrade, password: Quick.password)
                await app.isIdle()
                return MoveOutcome(result: .stopped(.sync(.offline), mayBeDone: true), copiedNoteIds: [])
            }
            let count = app.requests.count
            app.device.server.change {
                $0.before = { [server = app.device.server] _ in server.requests.count > count + allowed ? .failure(.notConnectedToInternet) : nil }
            }
            _ = await app.account.carryOn(password: Quick.password)
            await app.isIdle()
            said.append(app.account.moveSaid)
            #expect(try (app.account.moveSaid == "done") == app.device.sync.isJoined())
        }
        #expect(said == ["stopped: offline, mayBeDone", "stopped: offline, isDone", "done"])
    }

    @Test("It is uncertain what came of an upgrade, and said so, though this phone has no record of it any more") func uncertainWithoutARecord() async throws {
        let app = try await upgrading()
        let isOver = OSAllocatedUnfairLock(initialState: false)
        app.device.server.change {
            $0.before = { [db = app.device.db] request in
                guard request.isCommit || isOver.withLock({ $0 }) else { return nil }
                isOver.withLock { $0 = true }
                do { try db.dbPool.write { try $0.execute(sql: "DELETE FROM sealed_move") } } catch { Issue.record(error) }
                return .failure(.notConnectedToInternet)
            }
        }
        _ = await app.account.startMove(.upgrade, password: Quick.password)
        await app.isIdle()
        #expect(app.account.moveSaid.hasSuffix("mayBeDone"), "\(app.account.moveSaid)")
    }

    @Test("An upgrade that iOS ends in the background goes on once the app is back, without a question") func inTheBackground() async throws {
        let app = try await upgrading()
        let old = app.device.oldAccount
        let isFirst = OSAllocatedUnfairLock(initialState: true)
        let gate = AsyncGate()
        app.device.around.state.withLock { $0.whileWaiting = { await gate.wait() } }
        app.device.server.change { $0.before = { $0.isItems && isFirst.withLock { $0 } ? .failure(.networkConnectionLost) : nil } }
        _ = await app.account.startMove(.upgrade, password: Quick.password)
        await waitUntil { await gate.waitingCount > 0 }
        app.background.runsOut()
        await gate.open()
        await waitUntil { app.background.held.isEmpty }
        #expect(app.account.moveSaid == "running")
        isFirst.withLock { $0 = false }
        app.account.cameBack()
        await app.isIdle()
        #expect(app.account.moveSaid == "done")
        try await app.device.hasMoved(from: old)
    }

    /// What happens to an upgrade that iOS gives no warning.
    enum Away: CaseIterable { case cutOffAway, cutOffOnceBack, staysOffline, neverAway, stoppedByHand, refused }

    @Test("An upgrade that lost its connection while the app was away waits to be started by hand, or one that ended otherwise starts again", arguments: Away.allCases)
    func awayWithoutAWarning(_ away: Away) async throws {
        enum Answers { case cutOff, offline, refused, fine }
        let app = try await upgrading()
        let answers = OSAllocatedUnfairLock(initialState: Answers.cutOff)
        let gate = AsyncGate()
        app.device.around.state.withLock {
            $0.whileWaiting = {
                await gate.wait()
                // The next try is the one that gets through
                if away == .cutOffOnceBack, await app.account.moveSaid.hasSuffix("paused") { answers.withLock { $0 = .fine } }
            }
        }
        app.device.server.change {
            $0.before = { request in
                guard request.isItems else { return nil }
                return switch answers.withLock({ $0 }) {
                case .cutOff: .failure(.networkConnectionLost)
                case .offline: .failure(.notConnectedToInternet)
                case .refused: FakeSealedServer.refuse(403)
                case .fine: nil
                }
            }
        }
        _ = await app.account.startMove(.upgrade, password: Quick.password)
        await waitUntil { await gate.waitingCount > 0 }

        if away != .neverAway { app.state.handleScenePhaseChange(.background) }
        if away == .cutOffOnceBack { app.state.handleScenePhaseChange(.active) }
        answers.withLock { $0 = away == .refused ? .refused : .offline }
        if away == .stoppedByHand { app.account.stopMove() }
        await gate.open()
        switch away {
        case .cutOffAway, .staysOffline:
            // Not before it's back, when there is a connection again at the earliest
            await waitUntil { app.background.held.isEmpty }
            #expect(app.account.moveSaid == "running")
            if away == .cutOffAway { answers.withLock { $0 = .fine } }
            app.state.handleScenePhaseChange(.active)
        default: break
        }
        await app.isIdle()
        if [.stoppedByHand, .refused].contains(away) {
            app.state.handleScenePhaseChange(.active)
            await app.isIdle()
        }
        switch away {
        case .cutOffAway, .cutOffOnceBack: #expect(app.account.moveSaid == "done")
        case .staysOffline, .neverAway: #expect(app.account.moveSaid == "stopped: offline, isKept")
        case .stoppedByHand: #expect(app.account.moveSaid == "stopped: cancelled, isKept")
        case .refused: #expect(app.account.moveSaid.hasPrefix("stopped: ") && !app.account.moveSaid.contains("offline"), "\(app.account.moveSaid)")
        }
        #expect(app.background.held.isEmpty)
    }

    @Test("Another device that upgrades is named, and can be taken over from once it has gone quiet") func elsewhere() async throws {
        let server = FakeSealedServer()
        let first = try SealedDevice.toUpgrade(on: server)
        try await first.stopsHalfway { await first.upgrades() }
        first.isHonest()
        let second = try SealedDevice(on: server, as: server.account(like: first.account), joined: false)
        try second.isLocked(with: Quick.password)
        let app = try await AccountApp(second)
        guard case .upgrade(let upgrade) = await app.account.look() else {
            Issue.record("\(app.account.need)")
            return
        }
        #expect(upgrade.neverSynced && upgrade.begunBy != nil)
        server.vault(of: first.account) { $0.move?.activeAt = Date() }
        _ = await app.account.startMove(.upgrade, password: Quick.password)
        await app.isIdle()
        #expect(app.account.moveSaid.hasPrefix("elsewhere: ") && !app.account.moveSaid.contains("can take over"))
        server.change { $0.now = Date() }
        server.vault(of: first.account) { $0.move?.activeAt = Date(timeIntervalSinceNow: -16 * 60) }
        _ = await app.account.startMove(.upgrade, password: Quick.password)
        await app.isIdle()
        #expect(app.account.moveSaid.hasSuffix("can take over"))
        _ = await app.account.startMove(.upgrade, password: Quick.password, takeOver: true)
        await app.isIdle()
        #expect(app.account.moveSaid.hasPrefix("done"))
    }

    @Test("The account's other password is asked for, and a wrong one is called wrong") func anotherPassword() async throws {
        let device = try SealedDevice.toUpgrade()
        try device.isLocked(with: Quick.nextPassword)
        let app = try await AccountApp(device)
        _ = await app.account.startMove(.upgrade, password: Quick.nextPassword)
        await app.isIdle()
        #expect(app.account.moveSaid == "password: account")
        // This phone's own once more, which isn't what was asked for
        for wrong in [Quick.nextPassword, Quick.thirdPassword, Quick.nextPassword] {
            _ = await app.account.answer(password: wrong)
            await app.isIdle()
            #expect(app.account.moveSaid == "password: account, wrong")
        }
        _ = await app.account.answer(password: Quick.thirdPassword)
        await app.isIdle()
        #expect(app.account.moveSaid == "password: account, wrong")
        _ = await app.account.answer(password: Quick.password)
        await app.isIdle()
        #expect(app.account.moveSaid.hasPrefix("done"))
    }

    @Test("Giving up leaves the account as it was, and says so") func givingUp() async throws {
        let app = try await upgrading()
        try await app.device.stopsHalfway { await app.device.upgrades() }
        await app.account.look()
        app.account.giveUp()
        await app.isIdle()
        #expect(app.account.moveSaid == "gave up" && app.account.topCard?.title == AccountWords(.moveGaveUp))
        #expect(try app.device.moveRows() == 0)
        guard case .upgrade = app.account.need else {
            Issue.record("\(app.account.need)")
            return
        }
        app.account.act(.dismissMove)
        #expect(app.account.move == nil)
    }

    @Test("Giving up that doesn't reach the server isn't told as done") func givingUpOffline() async throws {
        let app = try await upgrading()
        try await app.device.stopsHalfway { await app.device.upgrades() }
        await app.account.look()
        app.device.server.change { $0.before = { _ in .failure(.notConnectedToInternet) } }
        app.account.giveUp()
        await app.isIdle()
        #expect(app.account.moveSaid == "stopped: offline, isKept, giving up")
        #expect(app.account.need == .unfinished(.upgrade, mayBeDone: false))
    }

    // MARK: - Another key

    @Test("A replaced key goes with a new password, which the account and this device then both have") func replacing() async throws {
        let app = try await AccountApp(.toReplace())
        await app.account.look()
        let before = app.device.server.vault(of: app.device.account).keyId
        await #expect(throws: AppStateError.self) { try await app.account.replaceKey(password: Quick.thirdPassword, newPassword: Quick.nextPassword) }
        #expect(app.account.move == nil)
        try await app.account.replaceKey(password: Quick.password, newPassword: Quick.nextPassword)
        await app.isIdle()
        #expect(app.account.moveSaid == "done")
        #expect(app.device.server.vault(of: app.device.account).keyId != before)
        _ = try await app.device.opened(with: Quick.nextPassword)
        #expect(await app.state.verifyVaultPassword(Quick.nextPassword))
    }

    @Test("If the key couldn't be replaced, the person still hears that the password has changed") func theNewPasswordStays() async throws {
        let app = try await AccountApp(.toReplace())
        await app.account.look()
        app.device.server.change { $0.before = { _ in .failure(.notConnectedToInternet) } }
        try await app.account.replaceKey(password: Quick.password, newPassword: Quick.nextPassword)
        await app.isIdle()
        #expect(app.account.moveSaid == "stopped: offline, nothing, password changed")
        #expect(app.account.topCard?.body == [AccountWords(.movePasswordChanged)])
    }

    @Test("A locked app keeps no password of a move, and shows nothing of it") func locked() async throws {
        let app = try await upgrading { try $0.plantBad() }
        _ = await app.account.startMove(.upgrade, password: Quick.password)
        await app.isIdle()
        let current = try #require(app.account.current)
        app.state.lock()
        #expect(current.password.isEmpty && app.account.move == nil && app.account.current == nil && app.account.topCard == nil)
    }
}
