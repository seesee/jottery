import Foundation

// Upgrading the account, and replacing its encryption key, as the person sees them: what runs, what it asks for, and how
// it ended. It runs here and not in a dialogue, so that one can be hidden and shown again while the writing goes on.
// The web client's `accountMove.ts`.
//
// The password stays in memory for as long as the move may ask for its next step, and goes with the end of it, or as the
// app locks.

struct MoveView: Equatable {
    let kind: MoveKind
    var step: Step
    /// The vault's password was changed for a new key that didn't come, and nobody may go back to the old one in good faith.
    var passwordChanged = false

    enum Step: Equatable {
        case running(Running)
        case password(Whose, wasWrong: Bool)
        /// `fresh`: what wasn't in the list that was shown before. Nil the first time.
        case agree([LeftItem], fresh: Set<ItemKey>?)
        case elsewhere(SealedMover, canTakeOver: Bool)
        case lost(SealedMover)
        case stopped(Stopped)
        case givingUp(Running)
        case gaveUp
        case done(Done)
    }

    struct Running: Equatable {
        enum Waiting: Equatable {
            /// The server can't be had, and is asked again after so long.
            case seconds(TimeInterval)
            case asking
        }

        var progress: MoveProgress?
        var waiting: Waiting?
        var isStopping = false
        /// It paused while the app was in the background, and goes on.
        var hasPaused = false
    }

    enum Whose {
        /// The one that unlocks this device, as it is now.
        case vault
        /// The other one that the account has.
        case account
    }

    struct Stopped: Equatable {
        enum Known: Equatable {
            /// The account has it all the same, and only this device isn't in yet.
            case isDone
            /// Nobody knows whether the account has it.
            case mayBeDone
            /// Nothing was switched, and it can be gone on with.
            case isKept
            case nothing
        }

        var reason: StopReason
        var known = Known.nothing
        var wasGivingUp = false
        var copyBytes: Int?
    }

    struct Done: Equatable {
        var leftBehind: Int
        var mayHoldOldCopies = false
        var passwordDiffers = false
    }
}

extension SyncedAccount {
    /// What the steps of one move share. Another's answers mustn't be shown for it, nor the other way round.
    @MainActor
    final class Moving {
        let kind: MoveKind
        /// The vault's password was changed for it.
        let hasNewPassword: Bool
        var password: String
        /// It was asked for the account's, so that this vault's own is no longer an honest mistake.
        var wasAskedForAccounts = false
        /// The list as it was last shown.
        var shown: [LeftItem]?
        var agreed: Set<MoveAgreement> = []
        var leftBehind = 0
        /// The account has switched, and only this device is still to follow.
        var isDone = false
        var isStopping = false
        /// Ends what runs for it. What the engine does then is as for `SyncService.stopMove`.
        var cancel: (() -> Void)?

        init(_ kind: MoveKind, password: String, hasNewPassword: Bool = false) {
            (self.kind, self.password, self.hasNewPassword) = (kind, password, hasNewPassword)
        }
    }

    private func show(_ moving: Moving, _ step: MoveView.Step, passwordChanged: Bool = false) {
        if current === moving { move = MoveView(kind: moving.kind, step: step, passwordChanged: passwordChanged) }
    }

    private func forget(_ moving: Moving) {
        moving.password = ""
        if current === moving { current = nil }
    }

    /// For when the app locks. What is stored goes on once it is unlocked.
    func forgetMove() {
        if let current { forget(current) }
        move = nil
    }

    // MARK: - Starting

    /// Begin, or go on with what is stored. `password` is the vault's own. Another, if the account has one, is asked for.
    /// Returns false, and nothing was begun, if it isn't the vault's.
    func startMove(_ kind: MoveKind, password: String, takeOver: Bool = false) async -> Bool {
        let begun = session
        guard await app.verifyVaultPassword(password), begun == session else { return false }
        begin(Moving(kind, password: password), takeOver: takeOver)
        return true
    }

    /// Replace the key, and change the password of this vault and of the account with it. That first, as today's change
    /// of the password: closed at any moment after it, the app goes on with the password that is then typed to unlock.
    /// Throws as `AppState.changePassword`, if the password hasn't changed.
    func replaceKey(password: String, newPassword: String) async throws {
        let begun = session
        do {
            try await app.changePassword(currentPassword: password, newPassword: newPassword)
        } catch {
            // The dialogue would say that it failed, and not that the old password is gone. The move says both, if it fails too
            guard await app.verifyVaultPassword(newPassword) else { throw error }
            Log.debug("[Account] the password has changed, but not all that follows from it: \(error)")
        }
        guard begun == session else { return }
        showPassword()
        begin(Moving(.replaceKey, password: newPassword, hasNewPassword: true))
    }

    /// Go on with what this device had begun. If that is over, nothing is begun afresh.
    func carryOn(password: String) async -> Bool {
        guard let kind = (try? app.syncRepo?.moveRecord())?.kind else {
            await look()
            return true
        }
        return await startMove(kind, password: password)
    }

    private func begin(_ moving: Moving, takeOver: Bool = false) {
        if let current { forget(current) }
        current = moving
        go(moving, takeOver: takeOver)
    }

    private func go(_ moving: Moving, takeOver: Bool = false, copyNotes: Bool = false) {
        show(moving, .running(MoveView.Running()))
        let before = self.moving
        self.moving = Task { [weak self] in
            await before?.value
            await self?.run(moving, takeOver: takeOver, copyNotes: copyNotes)
        }
    }

    /// See to the account with the password that has just unlocked the vault, if it was typed, and go on with a move that
    /// was under way. Returns whether version 1's upkeep of the account's key would only be in the way.
    func followUp(password: String?) async -> Bool {
        let begun = session
        let need = await look(password: password)
        guard begun == session else { return true }
        let isJoined = (try? app.syncRepo?.isJoined()) == true
        // Unless the person had stopped it, or the server can't be had just now
        if hasAnswer, case .unfinished(let kind, _) = need, let password, current == nil, (try? app.syncRepo?.accountNotes())?.isMoveStopped == false {
            begin(Moving(kind, password: password))
        }
        return switch need {
        case .password, .emptied, .behind, .oldServer: true
        default: isJoined
        }
    }

    /// What was under way as a look at the account began.
    func unsettledMove() -> (kind: MoveKind, leftBehind: Int)? {
        if current == nil, let kind = (try? app.syncRepo?.moveRecord())?.kind {
            return (kind, (try? app.syncRepo?.countLeftBehind()) ?? 0)
        }
        // This device no longer has a record of it
        guard let move, case .stopped(let stopped) = move.step, [.mayBeDone, .isDone].contains(stopped.known) else { return nil }
        return (move.kind, 0)
    }

    /// The app was closed, or the answer lost, as the server switched, and this device has followed since: that is the end of it,
    /// whatever the move could say as it ended. If this device still needs the password for that, the switch is certain at least.
    func tellIfDone(_ before: (kind: MoveKind, leftBehind: Int)?) {
        if current == nil, case .password(let asked) = need, asked.why == .own, case .stopped(var stopped) = move?.step {
            (stopped.reason, stopped.known) = (.needsKey, .isDone)
            move?.step = .stopped(stopped)
        }
        guard let before, need == .nothing, current == nil, (try? app.syncRepo?.isJoined()) == true,
              case .some(.none) = try? app.syncRepo?.moveRecord() else { return }
        move = MoveView(kind: before.kind, step: .done(MoveView.Done(leftBehind: before.leftBehind)))
    }

    // MARK: - Running

    private enum MoveEvent: Sendable { case progress(MoveProgress), waiting(TimeInterval?) }

    /// Show what a move says of itself for as long as `work` runs, in the order that it says it.
    private func told<Result: Sendable>(
        _ moving: Moving, as step: @escaping (MoveView.Running) -> MoveView.Step,
        _ work: @escaping @MainActor (AsyncStream<MoveEvent>.Continuation) async -> Result,
        isCutOff: (Result) -> Bool
    ) async -> Result {
        var running = MoveView.Running()
        show(moving, step(running))
        let (events, feed) = AsyncStream.makeStream(of: MoveEvent.self)
        func tell() {
            running.isStopping = moving.isStopping
            show(moving, step(running))
        }
        let shown = Task {
            for await event in events {
                switch event {
                case .progress(let progress): (running.progress, running.waiting) = (progress, nil)
                case .waiting(let seconds): running.waiting = seconds.map(MoveView.Running.Waiting.seconds) ?? .asking
                }
                tell()
            }
        }
        let result = await heldInBackground(
            interrupt: { moving.cancel?() }, isCutOff: { !moving.isStopping && isCutOff($0) },
            goesOn: {
                running = MoveView.Running(hasPaused: true)
                tell()
            }
        ) {
            let working = Task { await work(feed) }
            moving.cancel = { working.cancel() }
            defer { moving.cancel = nil }
            return await working.value
        }
        feed.finish()
        await shown.value
        return result
    }

    private func run(_ moving: Moving, takeOver: Bool, copyNotes: Bool) async {
        guard current === moving else { return }
        moving.isStopping = false
        let begun = session
        do { try noted { $0.isMoveStopped = false } } catch { Log.debug("[Account] could not note that a move goes on: \(error)") }
        let outcome = await told(moving, as: MoveView.Step.running) { [self] feed in
            guard let service = app.syncService else { return MoveOutcome(result: .stopped(.sync(.left), mayBeDone: false), copiedNoteIds: []) }
            let options = MoveOptions(
                purpose: moving.kind == .upgrade ? .upgrade : .replaceKey(newPassword: nil), password: moving.password,
                takeOver: takeOver, agreed: moving.agreed, copyNotes: copyNotes,
                onProgress: { feed.yield(.progress($0)) }, onWaiting: { feed.yield(.waiting($0)) }
            )
            return await inTurnSoon({ await service.runMove(options) }, isBusy: \.isBusy, isOver: { moving.isStopping })
        } isCutOff: { $0.isCutOff }
        guard session == begun else { return }
        if !outcome.isBusy { await showWhatChanged(outcome) }
        guard session == begun else { return }
        await settle(moving, outcome.result)
        // What was written meanwhile waits for it
        if current == nil { app.scheduleAutoSync() }
    }

    /// Whatever the answer, there can be copies that no list shows, and a joining can have stored pages.
    private func showWhatChanged(_ outcome: MoveOutcome) async {
        await app.readAgain()
        guard case .done(let join, _, _) = outcome.result else { return }
        switch join {
        case .joined(let synced, let passwordDiffers):
            hasSynced(synced)
            rememberJoined(passwordDiffers: passwordDiffers)
        case .stopped(_, _, let synced?): hasSynced(synced)
        default: break
        }
    }

    /// What can be said of a move that ended early, which is only what is known. `isUncertain` is as the move itself says,
    /// which also knows it where the record is gone or can't be read.
    private func ended(_ moving: Moving, _ reason: StopReason, isUncertain: Bool = false) -> MoveView.Stopped {
        var stopped = MoveView.Stopped(reason: reason)
        if moving.isDone {
            stopped.known = .isDone
            return stopped
        }
        // What was there before is over by then, and nothing of it is kept
        if [.alreadyMoved, .needsKey, .emptied].contains(reason) { return stopped }
        let record = storedMove()
        if isUncertain || record?.isCommitSent == true {
            stopped.known = .mayBeDone
        // Of a server that is behind nobody knows what it will have
        } else if record != nil, ![.restored, .oldServer].contains(reason) {
            stopped.known = .isKept
        }
        return stopped
    }

    /// Storage that can't be read says nothing, and is no reason to say nothing at all.
    private func storedMove() -> MoveRecord? {
        do { return try app.syncRepo?.moveRecord() } catch {
            Log.debug("[Account] could not read the move: \(error)")
            return nil
        }
    }

    private func settle(_ moving: Moving, _ result: MoveResult) async {
        switch result {
        case .done(let join, let leftBehind, let mayHoldOldCopies):
            await settleDone(moving, join, leftBehind: leftBehind, mayHoldOldCopies: mayHoldOldCopies)
        case .needsAgreement(let items):
            let before = moving.shown.map { Set($0.map(\.agreement)) }
            moving.shown = items
            show(moving, .agree(items, fresh: before.map { before in Set(items.filter { !before.contains($0.agreement) }.map(\.key)) }))
        case .needsPassword: await askForAccounts(moving, isWrong: false)
        case .wrongPassword: await askForAccounts(moving, isWrong: true)
        case .inProgress(let mover):
            // One that is no longer on the account doesn't finish it
            let isIdle = mover.lastActivity.map { Date().timeIntervalSince($0) >= Self.idle } ?? false
            await end(moving, .elsewhere(mover, canTakeOver: mover.device == nil || isIdle))
        case .takenOver(let mover): await end(moving, .lost(mover))
        case .updateApp: await stop(moving, .updateApp)
        case .switchedOff: await stop(moving, .switchedOff)
        case .overQuota(let copyBytes): await stop(moving, .overQuota, copyBytes: copyBytes)
        case .syncIsRunning: await stop(moving, .alreadySyncing)
        case .stopped(let stop, let mayBeDone):
            let reason = StopReason(stop)
            await self.stop(moving, reason, isUncertain: mayBeDone)
        }
    }

    /// The first one typed was this vault's, and calling that wrong would be false. Once the account's was asked for, it is wrong.
    private func askForAccounts(_ moving: Moving, isWrong: Bool) async {
        let isVaults = await app.verifyVaultPassword(moving.password)
        show(moving, .password(.account, wasWrong: moving.wasAskedForAccounts ? isWrong || isVaults : isWrong && !isVaults))
    }

    /// The server lets another device take over after this long.
    private static let idle: TimeInterval = 15 * 60

    private func rememberStopped(_ isStopped: Bool) {
        do { try noted { $0.isMoveStopped = isStopped } } catch { Log.debug("[Account] could not note that a move was stopped: \(error)") }
    }

    private func stop(_ moving: Moving, _ reason: StopReason, isUncertain: Bool = false, copyBytes: Int? = nil) async {
        var stopped = ended(moving, reason, isUncertain: isUncertain)
        stopped.copyBytes = copyBytes
        await end(moving, .stopped(stopped))
    }

    private func end(_ moving: Moving, _ step: MoveView.Step) async {
        if !step.passes { rememberStopped(true) }
        showWhatIsLeft(moving)
        var passwordChanged = moving.hasNewPassword
        if case .done = step { passwordChanged = false }
        show(moving, step, passwordChanged: passwordChanged)
        forget(moving)
        await look()
    }

    /// What is known without the server, or what was needed before would be offered until that has answered.
    private func showWhatIsLeft(_ moving: Moving) {
        guard current === moving else { return }
        let record = storedMove()
        need = record.flatMap { record in record.kind.map { .unfinished($0, mayBeDone: record.isCommitSent) } } ?? .nothing
    }

    /// The account has the new copy. Whatever is left is this device's.
    private func settleDone(_ moving: Moving, _ join: SealedJoinAnswer, leftBehind: Int, mayHoldOldCopies: Bool) async {
        moving.isDone = true
        moving.leftBehind = max(moving.leftBehind, leftBehind)
        var done = MoveView.Done(leftBehind: moving.leftBehind, mayHoldOldCopies: mayHoldOldCopies)
        switch join {
        case .joined(_, let passwordDiffers):
            done.passwordDiffers = passwordDiffers
            await end(moving, .done(done))
        case .needsPassword: show(moving, .password(.vault, wasWrong: false))
        case .wrongPassword: await askForAccounts(moving, isWrong: true)
        case .syncIsRunning: await stop(moving, .alreadySyncing)
        case .stopped(let stop, _, _):
            // It has the key, so the next sync goes on with what is left
            if join.isInNow { await end(moving, .done(done)) } else { await self.stop(moving, StopReason(stop)) }
        }
    }

    // MARK: - What the person answers

    /// Another password, which was asked for. What was agreed to so far still holds.
    func answer(password: String) async -> Bool {
        guard let current, case .password(let whose, _) = move?.step else { return true }
        if whose == .vault, await !app.verifyVaultPassword(password) {
            show(current, .password(whose, wasWrong: true))
            return false
        }
        guard self.current === current else { return true }
        current.password = password
        current.wasAskedForAccounts = current.wasAskedForAccounts || whose == .account
        go(current)
        return true
    }

    /// Leave behind exactly what is on the screen, or first keep copies of the notes among it that can have one.
    func agreeToLeave(copyNotes: Bool) {
        guard let current, case .agree(let items, _) = move?.step else { return }
        current.agreed.formUnion(items.map(\.agreement))
        go(current, copyNotes: copyNotes)
    }

    /// Nothing is lost by it: what was prepared is kept.
    func stopMove() {
        guard let current else { return }
        switch move?.step {
        case .running(var running):
            running.isStopping = true
            show(current, .running(running))
        case .givingUp(var running):
            running.isStopping = true
            show(current, .givingUp(running))
        default:
            // It waits for an answer, so there is nothing to stop but that
            moving = Task { await settle(current, .stopped(.sync(.cancelled), mayBeDone: false)) }
            return
        }
        current.isStopping = true
        current.cancel?()
    }

    /// Drop what was prepared, here and on the server. `stopMove` stops that too.
    func giveUp() {
        moving = Task { await drop() }
    }

    private func drop() async {
        let begun = session
        let record: MoveRecord?
        do {
            record = try app.syncRepo?.moveRecord()
        } catch {
            // What is needed stays as it is: to go on with it, or to give it up
            guard case .unfinished(let kind, let mayBeDone) = need else { return }
            let moving = Moving(kind, password: "")
            current = moving
            var stopped = ended(moving, Self.reason(error), isUncertain: mayBeDone)
            stopped.wasGivingUp = true
            show(moving, .stopped(stopped))
            forget(moving)
            return
        }
        // It is over already
        guard let record, let kind = record.kind else { return _ = await look() }
        let moving = Moving(kind, password: "")
        current = moving
        rememberStopped(true) // until it is over, it isn't to go on by itself
        let result = await told(moving, as: MoveView.Step.givingUp) { [self] feed -> GiveUpResult in
            guard let service = app.syncService else { return .stopped(.sync(.left)) }
            return await inTurnSoon(
                { await service.giveUpMove(record.moveId) { feed.yield(.waiting($0)) } }, isBusy: \.isBusy, isOver: { moving.isStopping }
            )
        } isCutOff: { $0.isCutOff }
        guard session == begun else { return }
        // It is over, whatever becomes of noting that. The next move that begins takes the note back
        if result.isOver { rememberStopped(false) }
        let step: MoveView.Step
        switch result {
        case .gaveUp: step = .gaveUp
        case .committed:
            moving.isDone = true
            step = .stopped(ended(moving, .needsKey))
        case .stopped(let stop):
            var stopped = ended(moving, StopReason(stop))
            stopped.wasGivingUp = true
            step = .stopped(stopped)
        case .syncIsRunning:
            var stopped = ended(moving, .alreadySyncing)
            stopped.wasGivingUp = true
            step = .stopped(stopped)
        }
        showWhatIsLeft(moving)
        show(moving, step)
        forget(moving)
        await look()
        app.scheduleAutoSync()
    }

    /// The end was seen.
    func dismissMove() {
        if current == nil { move = nil }
    }
}

private extension MoveView.Step {
    /// Whether nothing is left of it, or what ended it goes by without the person, so that it goes on at the next unlock.
    /// Anything else waits for them.
    var passes: Bool {
        if case .done = self { return true }
        guard case .stopped(let stopped) = self else { return false }
        return [.busy, .offline, .timedOut, .serverError, .locked].contains(stopped.reason)
    }
}

private extension MoveOutcome {
    var isBusy: Bool { if case .syncIsRunning = result { true } else { false } }
    var isCutOff: Bool { if case .stopped(.sync(let stop), _) = result { stop.isCutOff } else { false } }
}

private extension GiveUpResult {
    var isBusy: Bool { if case .syncIsRunning = self { true } else { false } }
    var isCutOff: Bool { if case .stopped(.sync(let stop)) = self { stop.isCutOff } else { false } }
    var isOver: Bool {
        switch self {
        case .gaveUp, .committed: true
        default: false
        }
    }
}
