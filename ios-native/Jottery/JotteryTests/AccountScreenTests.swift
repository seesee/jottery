import SwiftUI
import Testing

@testable import Jottery

/// The dialogues and cards about the synced account as they are on the screen: what they say, what can be pressed, and what
/// that starts. `AccountCardTests` and `SyncedAccountTests` are about what is behind them.
@MainActor
@Suite(.lettingGo, .serialized)
struct AccountScreenTests {
    private typealias Dialogue = OpenDialogue
    private typealias Quick = MadeUp.Quick

    private func open(_ dialogue: AccountDialogue, _ app: AccountApp) throws -> ShownScreen {
        app.account.dialogue = dialogue
        return try ShownScreen(Dialogue(), app: app.state)
    }

    private func upgrading(_ plant: (inout OldAccount) throws -> Void = { try $0.plantMuch() }) async throws -> AccountApp {
        let app = try await AccountApp(.toUpgrade(plant))
        await app.account.look()
        return app
    }

    @Test("The upgrade is explained before its password, a wrong one is called wrong, and the right one starts it")
    func upgrade() async throws {
        let app = try await upgrading()
        let screen = try open(.upgrade, app)
        defer { screen.close() }
        #expect(screen.says(.upgradeBody) && screen.says(.upgradeOldVersion) && !screen.says(.upgradeNeverSynced))
        #expect(screen.buttons.contains(L.account(.later)) && !screen.buttons.contains(L.account(.upgradeStart)))
        await screen.shows("the amount") { $0.texts.contains(L.account(.upgradeAmount, 4)) }

        try screen.type(Quick.thirdPassword)
        try await screen.presses(.upgradeStart)
        await screen.shows(.joinWrongHere)
        #expect(app.account.move == nil)

        try screen.type(Quick.password)
        try await screen.presses(.upgradeStart)
        await screen.shows("the move") { _ in app.account.dialogue == .move }
        await app.isIdle()
        await screen.shows(.moveUpgradeDone, .moveUpgradeDoneBody)
        #expect(app.account.topCard == nil)
        try await screen.presses(.close)
        #expect(app.account.move == nil && app.account.dialogue == nil)
    }

    @Test("A device that never synced is warned, and the button that stands out is the one that stops") func neverSynced() async throws {
        let device = try SealedDevice.toUpgrade()
        try await device.db.dbPool.write { try $0.execute(sql: "UPDATE sync_metadata SET last_sync_at = NULL") }
        let app = try await AccountApp(device)
        await app.account.look()
        let screen = try open(.upgrade, app)
        defer { screen.close() }
        #expect(screen.says(.upgradeNeverSynced) && !screen.says(.upgradeBody))
        #expect(screen.buttons == [.upgradeStopHere, .upgradeGoAhead, .later].map { L.account($0) })
        try await screen.presses(.upgradeGoAhead)
        await screen.shows(.upgradeBody)
        app.account.closeDialogue()
        #expect(app.account.topCard == nil && app.account.settingsCards.map(\.id) == [.need])
    }

    // MARK: - A move

    /// One that runs, or how it ended.
    struct Shown: CustomTestStringConvertible {
        var kind = MoveKind.upgrade
        let step: MoveView.Step
        var need = AccountNeed.nothing
        var passwordChanged = false
        let says: [AccountText]
        var neverSays: [AccountText] = []
        let buttons: [AccountText]
        var testDescription: String { step.said }
    }

    private typealias Stopped = MoveView.Stopped
    private static let unfinished = AccountNeed.unfinished(.upgrade, mayBeDone: false)

    nonisolated static var steps: [Shown] {
        func stopped(_ stopped: MoveView.Stopped, need: AccountNeed = .nothing, says: [AccountText], never: [AccountText] = [], _ buttons: [AccountText]) -> Shown {
            Shown(step: .stopped(stopped), need: need, says: [.safe] + says, neverSays: never, buttons: buttons)
        }
        let unfinished = AccountNeed.unfinished(.upgrade, mayBeDone: false)
        let uncertain = AccountNeed.unfinished(.upgrade, mayBeDone: true)
        return [
            Shown(step: .running(.init()), says: [.moveUpgradeTitle, .moveStarting, .moveKeepOpen, .movePauses, .moveMayLock, .moveStopHint],
                  neverSays: [.moveGoesOn], buttons: [.moveStop, .moveBackground]),
            Shown(step: .running(.init(progress: .init(read: 3, of: 8), waiting: .asking, hasPaused: true)),
                  says: [.moveGoesOn, .moveRetrying], neverSays: [.moveStarting], buttons: [.moveStop, .moveBackground]),
            Shown(step: .running(.init(isStopping: true)), says: [.moveStopping], neverSays: [.moveStop], buttons: [.moveBackground]),
            Shown(step: .givingUp(.init()), says: [.moveGiveUpTitle, .moveGivingUp], neverSays: [.moveKeepOpen], buttons: [.moveStop, .moveBackground]),
            Shown(step: .password(.vault, wasWrong: false), says: [.moveVaultPassword], neverSays: [.joinWrong, .joinWrongHere],
                  buttons: [.moveStop, .later]),
            Shown(step: .password(.account, wasWrong: true), says: [.moveAccountPassword, .joinWrong], neverSays: [.joinWrongHere],
                  buttons: [.moveStop, .later]),
            Shown(step: .elsewhere(SealedMover(device: "Tablet", lastActivity: nil), canTakeOver: false), says: [.elsewhereWait],
                  neverSays: [.elsewhereTakeOver, .elsewhereUnnamed], buttons: [.close]),
            Shown(step: .elsewhere(SealedMover(device: nil, lastActivity: nil), canTakeOver: true),
                  says: [.elsewhereUnnamed, .elsewhereTakeOverHint, .elsewherePassword], neverSays: [.elsewhereWait], buttons: [.close]),
            Shown(step: .gaveUp, says: [.stopCancelledTitle, .moveGaveUp], neverSays: [.moveUpgradeTitle], buttons: [.close]),
            Shown(step: .done(.init(leftBehind: 0)), says: [.moveUpgradeDone, .moveUpgradeDoneBody],
                  neverSays: [.joinDoneDiffers, .moveOldCopies, .replaceOpenDevices], buttons: [.close]),
            Shown(kind: .replaceKey, step: .done(.init(leftBehind: 0, mayHoldOldCopies: true, passwordDiffers: true)),
                  says: [.moveReplaceDone, .moveReplaceDoneBody, .joinDoneDiffers, .moveOldCopies, .replaceOpenDevices], buttons: [.close]),
            stopped(.init(reason: .offline, known: .isKept), need: unfinished, says: [.stopOfflineBody, .moveStopped], never: [.moveMayBeDone],
                    [.carryOn, .close]),
            stopped(.init(reason: .offline, known: .mayBeDone), need: uncertain, says: [.moveMayBeDone], never: [.moveStopped, .moveSwitched],
                    [.carryOn, .close]),
            stopped(.init(reason: .needsKey, known: .isDone), need: .password(.init(why: .own, isIn: false, hasOwnKey: true)),
                    says: [.stopNeedsKeyTitle, .joinOwn], never: [.moveStopped, .moveSwitched], [.carryOn, .close]),
            stopped(.init(reason: .offline, known: .isDone), says: [.moveSwitched], never: [.moveStopped, .joinOwn], [.close]),
            stopped(.init(reason: .offline, known: .isKept, wasGivingUp: true), need: unfinished, says: [.moveNotGivenUp], never: [.moveStopped],
                    [.carryOn, .close]),
            stopped(.init(reason: .alreadyMoved), says: [.stopAlreadyMovedTitle], never: [.moveStopped, .moveMayBeDone], [.close]),
            Shown(kind: .replaceKey, step: .stopped(.init(reason: .offline)), passwordChanged: true, says: [.movePasswordChanged],
                  neverSays: [.moveStopped], buttons: [.close]),
        ]
    }

    @Test("Each step of a move says what is known and no more, and offers what can be done", arguments: steps)
    func eachStep(shown: Shown) async throws {
        let app = try await AccountApp(.inside())
        app.account.need = shown.need
        app.account.move = MoveView(kind: shown.kind, step: shown.step, passwordChanged: shown.passwordChanged)
        let screen = try open(.move, app)
        defer { screen.close() }
        for text in shown.says { #expect(screen.says(text), "\(screen.texts)") }
        for text in shown.neverSays { #expect(!screen.texts.contains(L.account(text)), "\(screen.texts)") }
        #expect(screen.buttons.filter { $0 != L.commonShowPassword } == shown.buttons.map { L.account($0) })
    }

    @Test("A phone that never locks by itself says during a move that it may") func neverLocks() async throws {
        let app = try await AccountApp(.inside())
        app.state.keyManager.autoLockTimeout = 0
        app.account.move = MoveView(kind: .upgrade, step: .running(.init()))
        let screen = try open(.move, app)
        defer { screen.close() }
        #expect(screen.says(.movePauses) && !screen.says(.moveMayLock))
    }

    @Test("What can't be converted is listed by what becomes of it, and the button says how much stays behind") func leftBehind() async throws {
        let app = try await upgrading { try $0.plantBad() }
        _ = await app.account.startMove(.upgrade, password: Quick.password)
        await app.isIdle()
        guard case .agree(let items, _) = app.account.move?.step else {
            Issue.record("\(app.account.moveSaid)")
            return
        }
        let screen = try open(.move, app)
        defer { screen.close() }
        #expect(screen.texts.contains(L.account(.leftIntro, items.count)) && !screen.says(.leftGrown))
        #expect(screen.says(.leftOldOnlyHint) && !screen.says(.leftLost))
        for item in items { #expect(screen.says(item.reason.text), "\(item) in \(screen.texts)") }
        let copies = items.count { $0.canCopy }
        #expect(screen.buttons.contains(L.account(copies > 0 ? .leftAgreeCopies : .leftAgree, items.count - copies)))
        try await screen.presses(.leftNotNow)
        await app.isIdle()
        #expect(app.account.moveSaid == "stopped: cancelled, isKept")
        await screen.shows(.moveStopped)
    }

    @Test("A move that was stopped can be given up, and its end is seen") func givingUp() async throws {
        let app = try await upgrading()
        try await app.device.stopsHalfway { await app.device.upgrades() }
        await app.account.look()
        let screen = try open(.carryOn, app)
        defer { screen.close() }
        #expect(screen.says(.moveUnfinishedUpgrade) && screen.says(.moveGiveUpHint))
        try await screen.presses(.moveGiveUp)
        await app.isIdle()
        await screen.shows(.moveGaveUp)
    }

    @Test("While nobody knows whether the server switched, the dialogue doesn't say what giving up would do") func uncertain() async throws {
        let app = try await AccountApp(.inside())
        app.account.need = .unfinished(.upgrade, mayBeDone: true)
        let screen = try open(.carryOn, app)
        defer { screen.close() }
        #expect(screen.says(.moveUncertain) && !screen.says(.moveGiveUpHint) && !screen.says(.moveUnfinished))
    }

    @Test("The screen stays awake only while a move runs on it") func awake() async throws {
        let app = try await AccountApp(.inside())
        app.account.move = MoveView(kind: .upgrade, step: .running(.init()))
        #expect(!app.account.keepsAwake)
        let screen = try open(.move, app)
        await screen.shows("staying awake") { _ in UIApplication.shared.isIdleTimerDisabled }
        app.account.move?.step = .gaveUp
        await screen.shows("going dark") { _ in !UIApplication.shared.isIdleTimerDisabled }
        app.account.move?.step = .running(.init())
        await screen.shows("staying awake") { _ in UIApplication.shared.isIdleTimerDisabled }
        screen.close()
        await screen.shows("going dark") { _ in !UIApplication.shared.isIdleTimerDisabled }
    }

    // MARK: - Another key

    @Test("A new key keeps the present password only if the person says so, after it was checked") func replacing() async throws {
        let app = try await AccountApp(.toReplace())
        await app.account.look()
        let settings = try ShownScreen(SettingsView(), app: app.state)
        try await settings.presses(.replaceTitle)
        settings.close()
        #expect(app.account.dialogue == .replaceKey)
        let screen = try open(.replaceKey, app)
        defer { screen.close() }
        #expect(screen.says(.replaceWhat) && screen.says(.replaceLimits) && screen.says(.replaceOpenDevices) && !screen.says(.replaceKeep))
        try screen.type(Quick.thirdPassword)
        try await screen.presses(.replaceCheck)
        await screen.shows(.joinWrongHere)
        try screen.type(Quick.password)
        try await screen.presses(.replaceCheck)
        await screen.shows(.replaceKeep, .replaceKeepHint, .replaceChangeHint)
        #expect(!screen.buttons.contains(L.account(.replaceStart)))
        let keep = try #require(screen.buttons.first { $0.contains(L.account(.replaceKeep)) })
        try screen.press(keep)
        try await screen.presses(.replaceStart)
        await screen.shows("the move") { _ in app.account.dialogue == .move }
        await app.isIdle()
        await screen.shows(.moveReplaceDone, .replaceOpenDevices)
        _ = try await app.device.opened(with: Quick.password)
    }

    // MARK: - The password

    @Test("A wrong password is called wrong, and while the right one is checked there is no way out. Then it can be hidden")
    func joining() async throws {
        let app = try await AccountApp(.outside(account: Quick.nextPassword))
        await app.account.look()
        let screen = try open(.password, app)
        defer { screen.close() }
        #expect(screen.says(.joinUpgraded) && !screen.says(.joinUseOwn))
        try screen.type(Quick.thirdPassword)
        try await screen.presses(.carryOn)
        await screen.shows(.joinWrong)

        let (checking, pulling) = (AsyncGate(), AsyncGate())
        let before = Task { await app.account.inLine { await checking.wait() } }
        await app.device.service.setUnsavedTextHandler { await pulling.wait() }
        try screen.type(Quick.nextPassword)
        try await screen.presses(.carryOn)
        await screen.shows("no way out") { $0.buttons.allSatisfy { $0 == L.commonShowPassword } }
        // Nobody knows yet whether it's right
        #expect(!screen.says(.joinGettingTitle))
        await checking.open()
        await before.value
        await screen.shows(.joinGettingTitle, .moveKeepOpen, .movePauses)
        try await screen.presses(.moveBackground)
        #expect(app.account.topCard?.title == AccountWords(.joinGettingTitle))

        // Shown again, from the card
        app.account.act(.open(.password))
        let again = try ShownScreen(Dialogue(), app: app.state)
        defer { again.close() }
        await again.shows(.joinGettingTitle)
        await pulling.open()
        await again.shows(.joinDoneDiffers)
        try await again.presses(.close)
        #expect(app.account.topCard == nil && app.account.dialogue == nil)
    }

    /// How a joining that began by itself, as the phone was unlocked, ends while somebody watches it.
    enum End: CaseIterable { case done, offline, anotherKey, emptied, firstKey }

    @Test("The card of a joining that the unlock began shows how far it is, and doesn't ask for the password again unless it's needed", arguments: End.allCases)
    func joiningByItself(_ end: End) async throws {
        let device = end == .firstKey ? try SealedDevice.before(vaultsPassword: Quick.password) : try .outside()
        if end == .firstKey { device.server.vault(of: device.account) { $0.empty(at: 0) } }
        try device.old("mine")
        // There is a page left to ask for, so that what becomes of the server meanwhile is met
        for number in 2...3 where end != .firstKey { try device.plant(ID(number), "another", chain: [SealedDevice.hash("one")]) }
        device.server.change { $0.pageLimit = 1 }
        let app = try await AccountApp(device)
        let gate = AsyncGate()
        await device.service.setUnsavedTextHandler { await gate.wait() }
        let unlocking = Task { await app.account.followUp(password: Quick.password) }
        await waitUntil { await gate.waitingCount > 0 && app.account.topCard != nil }
        #expect(app.account.topCard?.title == AccountWords(.joinGettingTitle) && app.account.topCard?.buttons.map(\.deed) == [.open(.password)])
        let screen = try open(.password, app)
        defer { screen.close() }
        await screen.shows(.joinGettingTitle, .moveKeepOpen)
        #expect(screen.buttons == [L.account(.moveBackground)])

        switch end {
        case .done, .firstKey: break
        case .offline: device.server.change { $0.before = { _ in .failure(.notConnectedToInternet) } }
        case .anotherKey: try device.accountMoves(opensWith: Quick.nextPassword)
        case .emptied: device.server.vault(of: device.account) { $0.empty(at: 2) }
        }
        await gate.open()
        _ = await unlocking.value
        switch end {
        case .done, .firstKey: await screen.shows(.joinDone)
        case .offline: await screen.shows(.joinGoesOn)
        case .emptied:
            // It says why, and what the password is for
            await screen.shows(.joinTitle, .joinUpgraded, StopReason.emptied.title)
        case .anotherKey:
            await screen.shows(.joinTitle, .joinAlmost)
            try screen.type(Quick.nextPassword)
            try await screen.presses(.carryOn)
            await screen.shows(.joinDoneDiffers)
        }
        try await screen.presses(end == .emptied ? .later : .close)
        #expect(app.account.dialogue == nil && app.account.joining == nil && app.account.joiningNow == nil)
        #expect((app.account.topCard != nil) == (end == .emptied))
    }

    @Test("Where this device has the account's key too, it can give the account its own password") func useOwn() async throws {
        let app = try await AccountApp(.inside(account: Quick.nextPassword))
        await app.account.look(password: Quick.password)
        let settings = try ShownScreen(SettingsView(), app: app.state)
        #expect(settings.says(.passwordCannotOpen) && settings.says(.passwordFixHint))
        try await settings.presses(.joinUseOwn)
        settings.close()
        let screen = try open(.samePassword, app)
        defer { screen.close() }
        try screen.type(Quick.nextPassword)
        try await screen.presses(.joinUseOwn)
        await screen.shows(.joinWrongHere)
        try screen.type(Quick.password)
        try await screen.presses(.joinUseOwn)
        await screen.shows(.passwordFixed)
        _ = try await app.device.opened(with: Quick.password)
    }

    @Test("Before the password is changed, it says what that doesn't do, and that it takes the place of another device's") func changing() async throws {
        let app = try await AccountApp(.inside(account: Quick.nextPassword))
        func says(_ texts: [AccountText], not others: [AccountText]) throws {
            let screen = try ShownScreen(ChangePasswordView(), app: app.state)
            defer { screen.close() }
            for text in texts { #expect(screen.says(text), "\(screen.texts)") }
            for text in others { #expect(!screen.says(text), "\(screen.texts)") }
        }
        try says([.passwordLimits], not: [.passwordLimitsReplace, .passwordTakesOver])
        await app.account.look()
        try says([.passwordLimitsReplace], not: [.passwordTakesOver])
        try app.device.write { try SyncRepository.setKeyMark(.changedElsewhere, in: $0) }
        app.account.rememberJoined(passwordDiffers: true)
        try says([.passwordLimitsReplace, .passwordTakesOver], not: [])
    }

    // MARK: - An emptied account

    @Test("An emptied account is uploaded to only with the password, and can be left paused") func emptied() async throws {
        let app = try await AccountApp(.inside())
        _ = try app.device.note("mine")
        app.device.server.vault(of: app.device.account) { $0.empty(at: 2) }
        await app.account.look()
        let screen = try open(.upload, app)
        defer { screen.close() }
        #expect(screen.says(.emptiedBody) && screen.says(.safe))
        try await screen.presses(.emptiedKeepPaused)
        #expect(app.account.need == .emptied(isPaused: true) && app.account.dialogue == nil)
        app.account.dialogue = .upload
        try screen.type(Quick.password)
        try await screen.presses(.emptiedUpload)
        await screen.shows(.joinDone)
        #expect(try await app.device.opened().items.count > 0)
    }

    // MARK: - Where sealed sync is off

    @Test("With today's servers, no screen says a word about any of this, and nothing else is asked or stored", arguments: [true, false])
    func nothingIsNew(isOld: Bool) async throws {
        let app = try await AccountApp(.toUpgrade())
        app.device.server.change { ($0.isSealedSyncOn, $0.isOld) = (false, isOld) }
        await app.state.triggerSync()
        let before = try TestVaults.everyRow(app.device.db)
        let asked = app.requests.count
        _ = await app.account.followUp(password: Quick.password)

        // Words that the app uses anyway
        let ordinary: Set<AccountText> = [.notesPassword, .close, .later, .kindNote, .kindFile, .kindSearch, .moveShow, .moveStop, .leftNew]
        let new = Set(AccountText.allCases).subtracting(ordinary).map { L.account($0) }
        func isToday(_ view: some View, _ name: Comment) async throws {
            let screen = try ShownScreen(view, app: app.state)
            for _ in 1...20 { await Task.yield() }
            #expect(screen.texts.count > 3, name)
            #expect(screen.texts.filter { text in new.contains { text.contains($0) } } == [], name)
            screen.close()
        }
        try await isToday(NavigationStack { NoteListView(showsTagsInList: false) }, "the notes")
        try await isToday(SettingsView(), "the settings")
        try await isToday(ChangePasswordView(), "the password")
        try await isToday(NavigationStack { VaultHealthView() }, "Vault Health")
        let note = try #require(app.state.notes.first)
        try await isToday(NavigationStack { NoteEditorView(note: note) }, "a note")
        try await isToday(NavigationStack { ConflictDetailView(conflict: .withDeletion(of: note)) }, "a conflict")
        #expect(try TestVaults.everyRow(app.device.db) == before)
        // The vault at the unlock and in the settings. The device's name there and the inbox are as ever
        #expect(Set(app.requests.dropFirst(asked)).isSubset(of: ["GET v2/vault", "GET v1/sync/status", "GET v1/inbox"]))
        #expect(app.requests.dropFirst(asked).count { $0 == "GET v2/vault" } <= 2)
    }
}

private extension ConflictInfo {
    /// Version 1's sync knows deletions too, and says nothing of them.
    static func withDeletion(of note: DecryptedNote) -> ConflictInfo {
        ConflictInfo(
            id: note.id, localContent: note.content, localTags: note.tags, localModifiedAt: Dates.early, localAttachments: [],
            serverContent: "the other side", serverTags: [], serverModifiedAt: Dates.early, serverEncryptedContent: "",
            serverEncryptedTags: [], serverVersion: 1, serverAttachments: [], serverPinned: false, serverShowPreview: nil,
            serverDeletedForGoodAt: Dates.early
        )
    }
}
