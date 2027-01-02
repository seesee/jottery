import Foundation
import GRDB
import os
import Testing

@testable import Jottery

/// What the account needs from the person, and what comes of their answers.
@MainActor
@Suite(.lettingGo)
struct SyncedAccountTests {
    private typealias Quick = MadeUp.Quick
    private typealias Asked = AccountNeed.Asked

    private func app(_ device: SealedDevice) async throws -> AccountApp { try await AccountApp(device) }

    // MARK: - What is asked

    @Test("Each thing that an account can need is asked for, and no other") func everyNeed() async throws {
        let upgrade = try await app(.toUpgrade())
        #expect(await upgrade.account.look() == .upgrade(.init(isNew: true, neverSynced: false)))

        let other = try await app(.inside())
        #expect(await other.account.look() == .nothing)
        try other.device.accountMoves()
        #expect(await other.account.look() == .password(Asked(why: .replaced, isIn: true, hasOwnKey: false)))

        let another = try await app(.outside())
        #expect(await another.account.look() == .password(Asked(why: .upgraded, isIn: false, hasOwnKey: false)))

        let emptied = try await app(.inside())
        emptied.device.server.vault(of: emptied.device.account) { $0.empty(at: 2) }
        #expect(await emptied.account.look() == .emptied(isPaused: false))

        let old = try await app(.inside())
        old.device.server.change { $0.isOld = true }
        #expect(await old.account.look() == .oldServer)

        let behind = try await app(.inside())
        try behind.device.write { try $0.execute(sql: "UPDATE sealed_sync SET generation = 5") }
        #expect(await behind.account.look() == .behind(canDelete: true))
        behind.device.server.vault(of: behind.device.account) { ($0.state, $0.generation, $0.keyId) = ("legacy", 0, "") }
        #expect(await behind.account.look() == .behind(canDelete: false))
    }

    @Test("With a server where sealed sync is off or unknown, nothing is asked, stored or changed", arguments: [true, false])
    func nothingIsNew(isOld: Bool) async throws {
        for device in [try SealedDevice.toUpgrade(), try SealedDevice.before(vaultsPassword: Quick.password)] {
            device.server.change { ($0.isSealedSyncOn, $0.isOld) = (false, isOld) }
            if device.server.vault(of: device.account).old == nil { device.server.vault(of: device.account) { $0.empty(at: 0) } }
            let app = try await app(device)
            let before = try TestVaults.everyRow(device.db)
            #expect(await app.account.followUp(password: Quick.password) == false)
            #expect(app.account.need == .nothing && app.account.settingsCards.isEmpty && app.account.topCard == nil)
            #expect(!app.account.canReplaceKey)
            #expect(app.requests == ["GET v2/vault"] + (isOld ? ["GET v1/sync/status"] : []))
            #expect(try TestVaults.everyRow(device.db) == before)
        }
    }

    @Test("What was last known is still shown while the server can't be asked") func offlineChangesNothing() async throws {
        let app = try await app(.outside())
        let need = await app.account.look()
        app.device.server.change { $0.before = { _ in .failure(.notConnectedToInternet) } }
        #expect(await app.account.look() == need && app.account.need == need)
    }

    // MARK: - Joining

    @Test("The password that unlocks the phone lets it into the upgraded account without another question")
    func theTypedPasswordIsTried() async throws {
        let app = try await app(.outside())
        #expect(await app.account.followUp(password: Quick.password))
        #expect(app.account.need == .nothing && app.account.joining == nil && app.account.passwordCase == nil)
        #expect(app.state.notes.map(\.content) == ["from the account"])
    }

    @Test("What is being typed in an open note is still there after the account's notes have come, and after an upgrade", arguments: [true, false])
    func theOpenNote(isUpgrade: Bool) async throws {
        let app = try await app(isUpgrade ? .toUpgrade() : .outside())
        let id = try app.device.note("mine")
        try await app.state.loadNotes()
        app.state.selectedNoteId = id
        let editor = await openEditor(nil, in: app.state)
        try await editor.typeText("typed ")
        if isUpgrade {
            await app.account.look()
            _ = await app.account.startMove(.upgrade, password: Quick.password)
            await app.isIdle()
            #expect(app.account.moveSaid == "done")
        } else {
            #expect(await app.account.followUp(password: Quick.password))
        }
        #expect(app.state.notes.count > 1 && app.state.selectedNoteId == id)
        #expect(editor.shownText?.contains("typed ") == true)
        try await editor.typeText("more ")
        await editor.leave()
        for part in ["mine", "typed ", "more "] { #expect(try app.device.text(id)?.contains(part) == true) }
        #expect(app.state.pendingConflicts.isEmpty)
    }

    @Test("Another password of the account is asked for, a wrong one is called wrong, and the difference stays on show")
    func joiningWithAnother() async throws {
        let app = try await app(.outside(account: Quick.nextPassword))
        #expect(await app.account.followUp(password: Quick.password))
        #expect(app.account.need == .password(Asked(why: .upgraded, isIn: false, hasOwnKey: false)))
        #expect(await app.account.startJoining(Quick.thirdPassword).value == .wrong(.joinWrong))
        #expect(app.account.need != .nothing && app.account.topCard?.title == AccountWords(.joinTitle))

        app.account.dialogue = .password
        #expect(await app.account.startJoining(Quick.nextPassword).value == .done(isGood: true, .joinDoneDiffers))
        #expect(app.account.need == .nothing && app.account.passwordCase == .changedElsewhere && app.account.joining == nil)
        #expect(app.state.notes.map(\.content) == ["from the account"])
        // And after the next start
        let later = try await app.reopened()
        await later.account.look(password: Quick.password)
        #expect(later.account.passwordCase == .changedElsewhere)
        #expect(later.account.settingsCards.map(\.id) == [.passwordCase])

        #expect(await later.account.startJoining(Quick.nextPassword, usesOwn: true).value == .wrong(.joinWrongHere))
        #expect(await later.account.startJoining(Quick.password, usesOwn: true).value == .done(isGood: true, .passwordFixed))
        #expect(later.account.passwordCase == nil)
        _ = try await later.device.opened(with: Quick.password)
    }

    @Test("A joining that goes on without its dialogue says on the card how far it is, and that it ended")
    func aHiddenJoining() async throws {
        let app = try await app(.outside(account: Quick.nextPassword))
        await app.account.look()
        let gate = AsyncGate()
        await app.device.service.setUnsavedTextHandler { await gate.wait() }
        app.account.dialogue = .password
        let running = app.account.startJoining(Quick.nextPassword)
        await waitUntil { app.account.joining != nil }
        app.account.dialogue = nil
        #expect(app.account.topCard?.title == AccountWords(.joinGettingTitle))
        // Known already, for whoever changes the password meanwhile
        #expect(app.account.passwordCase == .changedElsewhere)
        await gate.open()
        _ = await running.value
        #expect(app.account.topCard?.title == AccountWords(.joinDoneDiffers))
        app.account.act(.dismissJoin)
        #expect(app.account.topCard == nil)
    }

    @Test("A joining whose connection was lost is called finished only by the sync that finishes it", arguments: [true, false])
    func cutOff(isIn: Bool) {
        let answer = SealedJoinAnswer.stopped(.sync(.offline), isIn: isIn, sync: SealedSyncOutcome(stop: .offline))
        #expect(SyncedAccount.said(answer) == (isIn ? .done(isGood: false, .joinGoesOn) : .stopped(.offline)))
    }

    /// iOS ends an app that keeps the time it has asked back, however long a request takes to stop.
    @Test("A joining that iOS ends in the background goes on by itself, without the password being asked for again", arguments: [true, false])
    func joiningInTheBackground(isSlowToStop: Bool) async throws {
        let app = try await app(.outside())
        let pauses = PauseLog()
        app.account.pause = { await pauses.record($0) }
        let gate = AsyncGate()
        await app.device.service.setUnsavedTextHandler { await gate.wait() }
        let looking = Task { await app.account.followUp(password: Quick.password) }
        await waitUntil { await gate.waitingCount > 0 }
        app.background.runsOut()
        if isSlowToStop {
            #expect(await waitUntil { app.background.held.isEmpty })
            #expect(await pauses.pauses == [.seconds(2)])
        }
        await gate.open()
        await waitUntil { app.background.held.isEmpty }
        app.account.cameBack()
        _ = await looking.value
        #expect(app.account.need == .nothing && app.state.notes.map(\.content) == ["from the account"])
        #expect(app.background.held.isEmpty)
    }

    @Test("After a lock, nothing of a joining that was under way is shown") func lockedMeanwhile() async throws {
        let app = try await app(.outside())
        let gate = AsyncGate()
        await app.device.service.setUnsavedTextHandler { await gate.wait() }
        let running = app.account.startJoining(Quick.password)
        await waitUntil { await gate.waitingCount > 0 }
        app.state.lock()
        await gate.open()
        #expect(await running.value == .stopped(.locked))
        #expect(app.account.joining == nil && app.account.need == .nothing && app.account.topCard == nil && app.state.notes.isEmpty)
    }

    @Test("iOS wants its time back just after a lock in the background, and what is begun after the next unlock waits for ever once it's offline")
    func aWarningAfterTheLock() async throws {
        let app = try await app(.inside())
        let gate = AsyncGate()
        func isCutOff(after work: @escaping () async -> Void = {}) -> Task<Bool, Never> {
            Task { await app.account.heldInBackground(interrupt: {}, isCutOff: { $0 }) { await work(); return true } }
        }
        let first = isCutOff { await gate.wait() }
        await waitUntil { await gate.waitingCount > 0 }
        app.state.handleScenePhaseChange(.background)
        app.state.lock()
        app.background.runsOut()
        await gate.open()
        #expect(await first.value)

        // Back at the lock screen, which the account isn't told of
        app.state.handleScenePhaseChange(.active)
        var hasEnded = false
        Task { _ = await isCutOff().value; hasEnded = true }
        #expect(await waitUntil { hasEnded })
        app.account.cameBack()
    }

    // MARK: - The password of the server's key

    @Test("A server's key that doesn't open with this password is told at the unlock, each case in its own words")
    func theKeyIsChecked() async throws {
        let app = try await app(.inside(account: Quick.nextPassword))
        await app.account.look(password: Quick.password)
        #expect(app.account.passwordCase == .cannotOpen)
        app.device.server.vault(of: app.device.account) { $0.write("nothing that opens") }
        await app.account.look(password: Quick.password)
        #expect(app.account.passwordCase == .damaged)
        try app.device.accountOpens(with: Quick.password)
        await app.account.look(password: Quick.password)
        #expect(app.account.passwordCase == nil)
    }

    @Test("A phone whose own copy of the key is damaged gets it again with the password") func damagedKey() async throws {
        let app = try await app(.inside())
        try app.device.write { try $0.execute(sql: "UPDATE sealed_sync SET sync_key = 'x'") }
        #expect(await app.account.look() == .password(Asked(why: .damaged, isIn: true, hasOwnKey: false)))
        #expect(await app.account.startJoining(Quick.password).value == .done(isGood: true, .joinDone))
        #expect(app.account.need == .nothing)
    }

    // MARK: - An emptied account

    @Test("Notes deleted on the server are never uploaded unasked, and the answer is remembered") func emptied() async throws {
        let app = try await app(.inside())
        _ = try app.device.note("mine")
        try await app.device.synced()
        app.device.server.vault(of: app.device.account) { $0.empty(at: 2) }
        await app.state.triggerSync()
        #expect(app.account.need == .emptied(isPaused: false) && app.account.stopped == .emptied)
        #expect(app.device.server.vault(of: app.device.account).items.isEmpty)
        app.account.act(.keepPaused)
        #expect(app.account.need == .emptied(isPaused: true) && app.account.topCard == nil)

        let later = try await app.reopened()
        #expect(await later.account.followUp(password: Quick.password))
        #expect(later.account.need == .emptied(isPaused: true))
        #expect(later.account.settingsCards.first?.body == [AccountWords(.emptiedPaused)])
        #expect(await later.account.uploadAgain(Quick.thirdPassword) == .wrong(.joinWrongHere))
        #expect(await later.account.uploadAgain(Quick.password) == .done(isGood: true, .joinDone))
        #expect(later.account.need == .nothing)
        #expect(try await later.device.opened().items.count > 0)
    }

    @Test("If another phone was quicker to upload, this one joins what that made") func emptiedAndTaken() async throws {
        let app = try await app(.inside())
        app.device.server.vault(of: app.device.account) { $0.empty(at: 2) }
        await app.account.look()
        try app.device.accountMoves(opensWith: Quick.password, generation: 3)
        app.device.server.vault(of: app.device.account) { $0.state = "ready" }
        #expect(await app.account.uploadAgain(Quick.password) == .done(isGood: true, .joinDone))
        #expect(app.account.need == .nothing)
    }

    @Test("A new account gets its key at the unlock, without a question") func theFirstKey() async throws {
        let device = try SealedDevice.before(vaultsPassword: Quick.password)
        device.server.vault(of: device.account) { $0.empty(at: 0) }
        let app = try await app(device)
        // By Face ID there is no password to wrap it with
        #expect(await app.account.look() == .nothing)
        #expect(try !device.sync.isJoined())
        #expect(await app.account.followUp(password: Quick.password))
        #expect(app.account.need == .nothing && app.account.settingsCards.isEmpty)
        #expect(try device.sync.isJoined())
    }

    @Test("Deleting the server's notes names the highest generation seen, or this phone would refuse the server for ever")
    func deletingTheServersNotes() async throws {
        let app = try await app(.inside())
        try app.device.write { try SyncRepository.hasSeen(5, in: $0) }
        #expect(try await app.account.generationToPass() == 5)
        app.device.server.change { $0.before = { _ in .failure(.notConnectedToInternet) } }
        #expect(try await app.account.generationToPass() == 5)
        app.device.isHonest()
        // Put back to before the upgrade, it takes none
        app.device.server.vault(of: app.device.account) { ($0.state, $0.generation, $0.keyId) = ("legacy", 0, "") }
        #expect(try await app.account.generationToPass() == nil)

        let never = try await self.app(.toUpgrade())
        #expect(try await never.account.generationToPass() == nil)
        #expect(never.requests.isEmpty)
    }

    // MARK: - Keeping up

    @Test("A sync that another device's new key stops asks for the password at once") func aSyncFindsIt() async throws {
        let app = try await app(.inside())
        await app.state.triggerSync()
        #expect(app.account.stopped == nil && app.account.topCard == nil)
        try app.device.accountMoves(opensWith: Quick.nextPassword)
        await app.state.triggerSync()
        #expect(app.account.need == .password(Asked(why: .replaced, isIn: true, hasOwnKey: false)))
        #expect(app.state.syncError == L.account(.stopNeedsKeyTitle))
    }

    @Test("When the server no longer takes today's sync, the upgrade is urgent and can't be put off") func refused() async throws {
        let app = try await app(.toUpgrade())
        await app.account.look()
        try app.account.upgradeLater()
        #expect(app.account.topCard == nil)
        app.device.server.change { $0.before = { $0.step.contains("v1/sync") ? FakeSealedServer.refuse(426, "update_required") : nil } }
        await app.state.triggerSync()
        #expect(app.account.topCard?.tone == .warning)
        #expect(app.account.topCard?.buttons.map(\.deed) == [.open(.upgrade)])
    }

    @Test("The upgrade is offered once, and is then in the settings") func later() async throws {
        let app = try await app(.toUpgrade())
        await app.account.look()
        #expect(app.account.topCard?.buttons.map(\.deed) == [.later, .open(.upgrade)])
        app.account.act(.later)
        #expect(app.account.topCard == nil && app.account.settingsCards.map(\.id) == [.need])
        let again = try await app.reopened()
        await again.account.look()
        #expect(again.account.topCard == nil && again.account.settingsCards.map(\.id) == [.need])
    }

    @Test("What is known of the account goes with it when this device leaves it") func left() async throws {
        let app = try await app(.toUpgrade())
        await app.account.look()
        app.account.act(.later)
        try app.device.sync.beginAccount(userId: MadeUp.otherUserId)
        #expect(try app.device.sync.accountNotes() == AccountNotes())
    }
}
