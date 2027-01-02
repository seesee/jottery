import Foundation
import Observation

// What the account that this device syncs needs from the person, and what is done when they say so: upgrading it, giving
// the password of a key that another device made, uploading again after the server's notes were deleted.
// docs/superpowers/specs/2026-12-30-sealed-sync-design.md, "What the user sees". The web client's `syncAccount.ts`.
//
// With a server that doesn't offer the new kind of sync this shows nothing and stores nothing. To know that, it asks for
// the vault once as the app is unlocked, and when the sync settings are opened.

enum MoveKind: Sendable { case upgrade, replaceKey }

extension MoveRecord {
    /// Nil for a first key, which isn't a move that anybody has to go on with.
    var kind: MoveKind? {
        switch purpose {
        case .upgrade: .upgrade
        case .replace: .replaceKey
        case .first: nil
        }
    }
}

enum AccountNeed: Equatable {
    /// Everything that sorts itself out with the next sync, too.
    case nothing
    case upgrade(Upgrade)
    /// A move of this device's own that was stopped, or that the app was closed in. `mayBeDone`: its commit was sent, and
    /// nobody knows what came of that.
    case unfinished(MoveKind, mayBeDone: Bool)
    case password(Asked)
    case emptied(isPaused: Bool)
    /// `canDelete`: deleting the server's notes is the way back.
    case behind(canDelete: Bool)
    case oldServer

    struct Upgrade: Equatable {
        /// It wasn't offered before.
        var isNew: Bool
        /// This device has never synced the account, so it can't know whether another has upgraded it already.
        var neverSynced: Bool
        /// Another device is at it, or was.
        var begunBy: Beginner?
    }

    /// Nil if it has no name, as it's no longer on the account.
    struct Beginner: Equatable { let device: String? }

    /// The password of the account's key. Which device made the key nobody can know, as the server doesn't say.
    struct Asked: Equatable {
        enum Why: Equatable { case upgraded, replaced, own, damaged }

        let why: Why
        /// This device is in the account already.
        var isIn: Bool
        var hasOwnKey: Bool
        /// What kept the last try from its end.
        var trouble: StopReason?
        /// A password was right, and the account has another key by now.
        var isAnother = false
    }
}

/// A joining whose password was right. What is left takes as long as the account is large, and needs nobody, so it goes
/// on without its dialogue.
enum JoinView: Equatable {
    struct Progress: Equatable { let read: Int, of: Int }

    /// `hasPaused`: while the app was in the background, and goes on.
    case running(Progress?, hasPaused: Bool = false)
    /// It ended, or goes on by itself, while its dialogue was hidden.
    case ended(isJoined: Bool, AccountText)
}

/// The dialogue that is open. `move` shows what runs, or how it ended. `carryOn` asks for the password of one that stopped.
enum AccountDialogue: String, Identifiable, CaseIterable {
    case upgrade, replaceKey, carryOn, move, password, samePassword, upload
    var id: Self { self }
}

/// What an answer of the person's came to.
enum AccountSaid: Equatable {
    case done(isGood: Bool, AccountText)
    /// The password, or what it opened.
    case wrong(AccountText)
    case stopped(StopReason)
}

/// Belongs to the app's state, and to one unlocked session: see `forget()`. No password is kept here but the one that a
/// move may still need, and the one of a joining while it runs. Both go with its end, or as the app locks.
@MainActor
@Observable
final class SyncedAccount {
    // What the screens show
    var need = AccountNeed.nothing
    var joining: JoinView?
    var move: MoveView?
    /// Why this vault's password isn't the account's, for as long as it isn't.
    private(set) var passwordCase: PasswordCase?
    /// The server is still to be sent its key under the password of now.
    private(set) var isPasswordOwed = false
    /// This device is in the account, and the server lets accounts move.
    private(set) var canReplaceKey = false
    /// Why the last sync stopped.
    var stopped: StopReason?
    /// The person has closed the card of that one. Another is shown again.
    var dismissedStop: StopReason?
    /// The account is being looked at because of it, so what it says isn't known yet.
    private(set) var lookedInto: StopReason?
    /// How many things aren't in step, each once however many lists it is in.
    private(set) var outOfStep = 0
    /// Notes that the server had and then lost, as far as a sync has found since the vault was unlocked.
    private(set) var lostNotes: Set<String> = []
    var dialogue: AccountDialogue?
    /// Somebody was sent to Vault Health, which the settings open then.
    var isHealthAskedFor = false

    /// Replaced by tests, which don't wait.
    @ObservationIgnored var pause: @Sendable (Duration) async -> Void = { try? await Task.sleep(for: $0) }
    /// Time to go on after the app has left the screen. It's told when that runs out.
    @ObservationIgnored var holdBackgroundTime: @MainActor (@escaping @MainActor () -> Void) -> @MainActor () -> Void = BackgroundTime.hold
    @ObservationIgnored private weak var owner: AppState?
    /// A locked one without a vault once that is gone, which only happens in tests.
    var app: AppState { owner ?? AppState() }
    /// Goes up as the app locks or the account is left. What was begun before shows nothing after.
    @ObservationIgnored private(set) var session = 0
    @ObservationIgnored private var line: Task<Void, Never>?
    /// The move that runs, or waits for an answer.
    @ObservationIgnored var current: Moving?
    @ObservationIgnored var moving: Task<Void, Never>?
    /// For a dialogue that is shown again while it runs.
    @ObservationIgnored private(set) var joiningNow: Task<AccountSaid, Never>?
    @ObservationIgnored private var asking: Task<SealedJoinAnswer, Never>?
    /// The app isn't on the screen.
    @ObservationIgnored private var isAway = false
    @ObservationIgnored private var timesAway = 0
    @ObservationIgnored private var untilBack: [CheckedContinuation<Void, Never>] = []

    init(app: AppState) { owner = app }

    /// For when the app locks, and when this device leaves the account.
    func forget() {
        session += 1
        need = .nothing
        joining = nil
        forgetMove()
        asking?.cancel()
        joiningNow = nil
        cameBack()
        passwordCase = nil
        isPasswordOwed = false
        canReplaceKey = false
        stopped = nil
        dismissedStop = nil
        lookedInto = nil
        outOfStep = 0
        lostNotes = []
        unsentNotes = []
        lackingFiles = []
        unrecorded = 0
        dialogue = nil
        isHealthAskedFor = false
        seen = nil
    }

    /// This device syncs a sealed account.
    var isJoined: Bool { (try? app.syncRepo?.isJoined()) == true }

    // MARK: - One thing at a time

    /// Two at once could each make the account a first key, or ask for the same password.
    func inLine<Result: Sendable>(_ work: @escaping @MainActor () async -> Result) async -> Result {
        let turn = Task { [line] in
            await line?.value
            return await work()
        }
        line = Task { _ = await turn.value }
        return await withTaskCancellationHandler { await turn.value } onCancel: { turn.cancel() }
    }

    /// So often, a second apart, a sync that is running is waited for.
    static let maxWaits = 60

    /// Do something that needs the turn of a sync, as soon as it can be had.
    func inTurnSoon<Result>(_ work: () async -> Result, isBusy: (Result) -> Bool, isOver: () -> Bool = { false }) async -> Result {
        let begun = session
        for _ in 0..<Self.maxWaits {
            let result = await work()
            if !isBusy(result) || Task.isCancelled || session != begun || isOver() { return result }
            await pause(.seconds(1))
        }
        return await work()
    }

    // MARK: - In the background

    /// Nothing else of this app's may sync meanwhile, as it would only be turned away.
    var isWorking: Bool {
        if asking != nil { return true }
        switch move?.step {
        case .running, .givingUp: return true
        default: return false
        }
    }

    /// Go on for as long as iOS lets it once the app has left the screen, then `interrupt` it, and do it again when the
    /// app is back. What has been done by then isn't done twice: the engine goes on from what is stored.
    ///
    /// The same if the connection was lost and iOS gave no warning. Each time again takes another time away, so without
    /// one a connection that stays lost ends it.
    func heldInBackground<Result>(
        interrupt: @escaping @MainActor () -> Void, isCutOff: (Result) -> Bool, goesOn: @MainActor () -> Void = {},
        _ work: () async -> Result
    ) async -> Result {
        let begun = session
        while true {
            let (wasAway, before) = (isAway, timesAway)
            var release: (@MainActor () -> Void)?
            release = holdBackgroundTime { [weak self, pause] in
                // The app isn't told of a return to the lock screen, so what is begun after a lock would wait for it
                if let self, session == begun { wentAway() }
                interrupt()
                // If that takes longer, it is suspended where it is, which is no worse than a connection that is lost
                Task { @MainActor in
                    await pause(.seconds(2))
                    release?()
                }
            }
            let result = await work()
            release?()
            guard wasAway || timesAway != before, session == begun, isCutOff(result) else { return result }
            if isAway { await withCheckedContinuation { untilBack.append($0) } }
            guard session == begun else { return result }
            goesOn()
        }
    }

    /// The app has left the screen.
    func wentAway() {
        isAway = true
        timesAway += 1
    }

    /// The app is on the screen again.
    func cameBack() {
        isAway = false
        let waiting = untilBack
        untilBack = []
        waiting.forEach { $0.resume() }
    }

    // MARK: - Looking

    /// For one connection, as it is when asked.
    struct Asker {
        let service: SyncService
        let vault: SealedVaultService
        let repository: SyncRepository
        let lock: EncryptionMetadata
    }

    func asker() async throws -> Asker {
        guard let service = app.syncService, let repository = app.syncRepo else { throw SealedSyncStop.left }
        let vault = try await service.sealedVault()
        guard let lock = try app.encryptionRepo?.get() else { throw AppStateError.noVault }
        return Asker(service: service, vault: vault, repository: repository, lock: lock)
    }

    /// Find out what the account is to this device, do what needs no answer, and show what does. `password` is the one
    /// that unlocked this vault, where it has just been typed.
    @discardableResult
    func look(password: String? = nil) async -> AccountNeed { await inLine { await self.lookNow(password: password) } }

    /// Whether the server said what `need` is, the last time.
    @ObservationIgnored private(set) var hasAnswer = false

    private func lookNow(password: String? = nil) async -> AccountNeed {
        let begun = session
        let before = unsettledMove()
        do {
            let asker = try await asker()
            let found = try await self.need(asker, try await asker.vault.readSituation(), password)
            guard session == begun else { return .nothing }
            (need, hasAnswer) = (found, true)
            tellIfDone(before)
            return found
        } catch {
            guard session == begun else { return .nothing }
            hasAnswer = false
            switch SealedSyncStop(error) {
            case .left, .locked: need = .nothing
            case .some: // what is known goes on being shown while the server can't be asked, and a move is known
                showPassword()
                if need == .nothing, let record = try? app.syncRepo?.moveRecord(), let kind = record.kind {
                    need = .unfinished(kind, mayBeDone: record.isCommitSent)
                }
            case nil: Log.debug("[Account] could not look at the account: \(error)")
            }
            return need
        }
    }

    private func need(_ asker: Asker, _ found: SealedVaultService.Standing, _ password: String?) async throws -> AccountNeed {
        let begun = session
        let (repository, vault) = (asker.repository, found.vault)
        let metadata = try repository.getMetadata()
        let isJoined = try repository.isJoined()
        let hasBeenSealed = try isJoined || metadata?.userId.map(repository.seenGeneration) ?? 0 > 0
        let offersSealed = vault?.sealedSync == true
        // Of an account that was never sealed, where that is off: today's sync goes on as it always has
        let isEmptied = found.situation == .serverEmpty && (offersSealed || hasBeenSealed)
        let notes = try repository.changeAccountNotes(ifStill: asker.vault.connection) { notes in
            if !isEmptied { notes.emptied = nil }
        }
        if session == begun { canReplaceKey = found.situation == .current && offersSealed }

        if [.current, .needsUpgrade].contains(found.situation), let record = try repository.moveRecord(), let kind = record.kind {
            showPassword(session: begun)
            return .unfinished(kind, mayBeDone: record.isCommitSent)
        }
        switch found.situation {
        case .current:
            if (try? repository.joinedAccount(key: asker.vault.key)) == nil { return await joinOrAsk(why: .damaged, password) }
            if let password { try await checkPassword(asker, password) }
            showPassword(session: begun)
            return .nothing
        case .needsKey: return await joinOrAsk(why: isJoined ? .replaced : .upgraded, password)
        case .committed: return await joinOrAsk(why: .own, password)
        case .needsUpgrade:
            guard offersSealed else { return .nothing }
            showPassword(session: begun)
            let other = vault?.move.flatMap { $0.mine ? nil : AccountNeed.Beginner(device: $0.device.flatMap(SyncValidation.displayName)) }
            return .upgrade(AccountNeed.Upgrade(
                isNew: !notes.isUpgradeOffered, neverSynced: metadata?.lastSyncAt?.nonEmpty == nil, begunBy: other
            ))
        case .newAccount:
            guard offersSealed, let password else { return .nothing }
            _ = try await giveFirstKey(password)
            return .nothing
        case .serverEmpty:
            guard isEmptied else { return .nothing }
            let emptied = try repository.changeAccountNotes(ifStill: asker.vault.connection) { $0.emptied = $0.emptied ?? .asked }.emptied
            return .emptied(isPaused: emptied == .paused)
        case .lowerGeneration: return .behind(canDelete: vault?.state != .legacy)
        case .oldServer: return hasBeenSealed ? .oldServer : .nothing
        }
    }

    // MARK: - The password of the server's key

    /// Is this vault's password the account's? If the server can't be asked, that stays as it was.
    private func checkPassword(_ asker: Asker, _ password: String) async throws {
        do {
            switch try await asker.vault.checkPassword(password, lock: asker.lock) {
            case .inStep: try remember(nil, asker)
            case .differs(let isDamaged): try remember(isDamaged ? .damaged : .cannotOpen, asker)
            }
        } catch is VaultLockChanged {
            // Whatever has changed it sees to the server's too
        } catch {
            if SealedSyncStop(error) == nil { throw error }
        }
    }

    /// That it was changed elsewhere is known only once, and says more than that it doesn't open.
    private func remember(_ found: PasswordCase?, _ asker: Asker) throws {
        try asker.repository.changeAccountNotes(ifStill: asker.vault.connection) { notes in
            notes.passwordCase = found == .cannotOpen && notes.passwordCase == .changedElsewhere ? .changedElsewhere : found
        }
    }

    /// Show whether the password is the account's, as it is stored.
    func showPassword() { showPassword(session: session) }

    private func showPassword(session begun: Int) {
        guard begun == session, let repository = app.syncRepo else { return }
        do {
            passwordCase = try repository.keyMark() == .changedElsewhere ? try repository.accountNotes().passwordCase ?? .cannotOpen : nil
            isPasswordOwed = try repository.isPasswordOwed()
        } catch {
            Log.debug("[Account] could not read what is known of the password: \(error)")
        }
    }

    /// Another device gave the account another password while this one's was changed.
    func passwordWasChangedElsewhere() {
        try? noted { $0.passwordCase = .changedElsewhere }
        showPassword()
    }

    /// Make this vault's password the account's, over whatever another device has given it. Only for the button that says
    /// so: it is the one call that replaces a key without looking at it.
    private func useOwnPassword(_ password: String) async -> AccountSaid {
        do {
            guard await app.verifyVaultPassword(password) else { return .wrong(.joinWrongHere) }
            var asker = try await asker()
            if try await asker.vault.readSituation().situation != .current {
                let answer = await joinWatched { await $0.joinWithOwnKey(password: password, watch: $1) }
                settle(answer)
                switch answer {
                case .joined: break
                case .stopped(let stop, _, _): return .stopped(StopReason(stop))
                case .syncIsRunning: return .stopped(.alreadySyncing)
                case .needsPassword, .wrongPassword: return .stopped(.needsKey)
                }
                asker = try await self.asker()
            }
            if try await asker.vault.checkPassword(password, lock: asker.lock) != .inStep {
                _ = try await asker.vault.rewrapSyncKey(password: password, lock: asker.lock, over: .any)
            }
            try remember(nil, asker)
            showPassword()
            return .done(isGood: true, .passwordFixed)
        } catch is VaultLockChanged {
            return .wrong(.joinWrongHere) // it has another by now
        } catch {
            showPassword()
            return .stopped(Self.reason(error))
        }
    }

    static func reason(_ error: any Error) -> StopReason {
        let reason = StopReason(error)
        if reason == .failed { Log.debug("[Account] failed: \(error)") }
        return reason
    }

    // MARK: - Joining

    /// Read everything again, and say what the sync of it came to. Not for one that never began.
    private func readAgain(after answer: SealedJoinAnswer) async -> SealedJoinAnswer {
        if case .syncIsRunning = answer { return answer }
        let begun = session
        await app.readAgain()
        guard begun == session else { return answer }
        switch answer {
        case .joined(let outcome, let passwordDiffers):
            hasSynced(outcome)
            rememberJoined(passwordDiffers: passwordDiffers)
        case .stopped(let stop, let isIn, let outcome):
            if let outcome { hasSynced(outcome) }
            if isIn, case .sync = stop { stopped = StopReason(stop) }
        default: break
        }
        return answer
    }

    /// This device is in the account now, whoever brought it there.
    func rememberJoined(passwordDiffers: Bool) {
        do {
            try noted { $0.passwordCase = passwordDiffers ? .changedElsewhere : nil }
        } catch {
            Log.debug("[Account] could not note how the joining ended: \(error)")
        }
        showPassword()
    }

    /// What is left to ask after a try, which is nothing if this device is in and has the key.
    private func joinOrAsk(why: AccountNeed.Asked.Why, _ password: String?) async -> AccountNeed {
        let isIn = (try? app.syncRepo?.isJoined()) == true
        guard let password else { return .password(AccountNeed.Asked(why: why, isIn: isIn, hasOwnKey: why == .own)) }
        let answer = await joinWatched { await $0.join(password: password, watch: $1) }
        joining = nil
        if answer.isInNow { return .nothing }
        var asked = AccountNeed.Asked(why: why, isIn: answer.isIn, hasOwnKey: answer.hasOwnKey ?? (why == .own))
        if case .stopped(let stop, _, _) = answer { asked.trouble = StopReason(stop) }
        if case .needsPassword = answer { asked.isAnother = true }
        return .password(asked)
    }

    private enum JoinStep: Sendable { case entered, pulled(Int, Int) }

    /// Once the password was right, `joining` says how far it is. Its dialogue follows it, whoever began it.
    private func joinWatched(_ ask: @escaping @Sendable (SyncService, JoinWatch) async -> SealedJoinAnswer) async -> SealedJoinAnswer {
        guard joiningNow == nil else { return await joinShown(ask) }
        let running = Task { await joinShown(ask) }
        let said = Task { Self.said(await running.value) }
        joiningNow = said
        defer { if joiningNow == said { joiningNow = nil } }
        return await running.value
    }

    private func joinShown(_ ask: @escaping @Sendable (SyncService, JoinWatch) async -> SealedJoinAnswer) async -> SealedJoinAnswer {
        let begun = session
        var hasPaused = false
        let (steps, feed) = AsyncStream.makeStream(of: JoinStep.self)
        let shown = Task { [weak self] in
            var read = 0
            for await step in steps {
                guard let self, session == begun else { continue }
                switch step {
                // Again, if the account was given another key meanwhile
                case .entered:
                    read = 0
                    joining = .running(nil, hasPaused: hasPaused)
                    // Known now, and the password can be changed before the end, or there is none
                    if (try? app.syncRepo?.keyMark()) == .changedElsewhere { rememberJoined(passwordDiffers: true) }
                case .pulled(let count, let remaining):
                    read += count
                    joining = .running(JoinView.Progress(read: read, of: read + remaining), hasPaused: hasPaused)
                }
            }
        }
        let watch = JoinWatch(hasEntered: { feed.yield(.entered) }, hasPulled: { feed.yield(.pulled($0, $1)) })
        let answer = await heldInBackground(interrupt: { [weak self] in self?.asking?.cancel() }, isCutOff: \.isCutOff, goesOn: { hasPaused = true }) { () -> SealedJoinAnswer in
            guard let service = app.syncService else { return .stopped(.sync(.left), isIn: false, sync: nil) }
            let running = Task { await inTurnSoon({ await ask(service, watch) }, isBusy: \.isBusy) }
            asking = running
            defer { asking = nil }
            return await running.value
        }
        feed.finish()
        await shown.value
        // What was written meanwhile was turned away
        if session == begun { app.scheduleAutoSync() }
        return await readAgain(after: answer)
    }

    /// Join with the account's password, or give the account this device's. It goes on without its dialogue once the
    /// password was right, and how it ended is then on the card.
    @discardableResult
    func startJoining(_ password: String, usesOwn: Bool = false) -> Task<AccountSaid, Never> {
        let begun = session
        let running = Task { [weak self] () -> AccountSaid in
            guard let self else { return .stopped(.locked) }
            let said = await inLine { usesOwn ? await self.useOwnPassword(password) : await self.join(password) }
            guard session == begun else { return .stopped(.locked) }
            joiningNow = nil
            let isHidden = joining != nil && dialogue != .password && dialogue != .samePassword
            switch said {
            case .done(let isGood, let text) where isHidden: joining = .ended(isJoined: isGood, text)
            default: joining = nil
            }
            // What has no name isn't in what is needed yet
            if isHidden, said == .stopped(.failed), case .password(var asked) = need {
                asked.trouble = .failed
                need = .password(asked)
            }
            return said
        }
        joiningNow = running
        return running
    }

    private func join(_ password: String) async -> AccountSaid {
        let answer = await joinWatched { await $0.join(password: password, watch: $1) }
        settle(answer)
        if case .joined = answer { await lookNow() }
        return Self.said(answer)
    }

    /// Show what is left, without asking the server again for what it has just said.
    private func settle(_ answer: SealedJoinAnswer) {
        guard !app.isLocked else { return }
        if answer.isInNow {
            need = .nothing
            return
        }
        guard case .password(var asked) = need else { return }
        asked.isIn = answer.isIn
        asked.hasOwnKey = answer.hasOwnKey ?? asked.hasOwnKey
        asked.trouble = nil
        if case .stopped(let stop, _, _) = answer { asked.trouble = StopReason(stop) }
        if case .needsPassword = answer { asked.isAnother = true }
        need = .password(asked)
    }

    /// What an answer leaves to say: that it is over, or why it isn't.
    static func said(_ answer: SealedJoinAnswer) -> AccountSaid {
        switch answer {
        case .joined(_, let passwordDiffers): .done(isGood: true, passwordDiffers ? .joinDoneDiffers : .joinDone)
        case .wrongPassword: .wrong(.joinWrong)
        case .needsPassword: .wrong(.joinAlmost)
        case .syncIsRunning: .stopped(.alreadySyncing)
        // The next sync goes on with it, and says by itself what is in its way
        case .stopped(let stop, _, _): answer.isInNow ? .done(isGood: false, .joinGoesOn) : .stopped(StopReason(stop))
        }
    }

    // MARK: - The first key

    /// Nil: the account has another by now.
    private func giveFirstKey(_ password: String) async throws -> SealedJoinAnswer? {
        let asker = try await asker()
        do {
            if case .notEmpty = try await asker.vault.putFirstKey(password: password, lock: asker.lock) { return nil }
        } catch {
            let isIn = (try? asker.repository.isJoined()) == true
            if error is VaultLockChanged { throw error }
            return .stopped(SealedJoinStop(error), isIn: isIn, sync: nil)
        }
        let answer = await joinWatched { await $0.joinWithOwnKey(password: password, watch: $1) }
        joining = nil
        return answer
    }

    /// Upload this device's notes to an account that was emptied. If another device was first, this one joins what it made.
    func uploadAgain(_ password: String) async -> AccountSaid {
        await inLine { [self] in
            guard await app.verifyVaultPassword(password) else { return .wrong(.joinWrongHere) }
            isUploadingAgain = true
            defer { isUploadingAgain = false }
            do {
                if let answer = try await giveFirstKey(password) {
                    if answer.isIn { await lookNow() }
                    if case .wrongPassword = answer { return .wrong(.joinWrongHere) }
                    return Self.said(answer)
                }
                let answer = await joinWatched { await $0.join(password: password, watch: $1) }
                joining = nil
                // Whatever came of it, it is another question by now than whether to upload
                await lookNow()
                return Self.said(answer)
            } catch is VaultLockChanged {
                return .wrong(.joinWrongHere)
            } catch {
                return .stopped(Self.reason(error))
            }
        }
    }

    // MARK: - Answers that are remembered

    @discardableResult
    func noted(_ change: (inout AccountNotes) -> Void) throws -> AccountNotes? {
        guard let repository = app.syncRepo else { return nil }
        return try repository.changeAccountNotes(ifStill: repository.db.syncTurns.connection, change)
    }

    /// The upgrade stays in the settings. Today's sync goes on.
    func upgradeLater() throws {
        try noted { $0.isUpgradeOffered = true }
        if case .upgrade(var upgrade) = need {
            upgrade.isNew = false
            need = .upgrade(upgrade)
        }
    }

    func keepPaused() throws {
        try noted { $0.emptied = .paused }
        if case .emptied = need { need = .emptied(isPaused: true) }
    }

    // MARK: - Keeping up

    /// The first look since the unlock. What a device of version 1 uploads before that could settle what the account
    /// becomes, so its first sync waits for it.
    @ObservationIgnored private var seen: Task<Void, Never>?

    /// See to the account once, as the vault is unlocked.
    func begin(_ work: @escaping @MainActor () async -> Void) { seen = Task { await work() } }

    func waitUntilSeen() async {
        guard (try? app.syncRepo?.isJoined()) == false else { return }
        await seen?.value
    }

    /// What a sync found that can need an answer of the person.
    private static let asks: Set<StopReason> = [.restored, .needsKey, .needsUpgrade, .emptied, .oldServer, .updateApp, .failed]

    /// Why a sync stopped, if that is about a sealed account. Version 1 has words of its own for the rest.
    private func reason(ofSync error: any Error) -> StopReason? {
        if let stop = SealedSyncStop(error) { return StopReason(stop) }
        // The account has nothing for version 1, or the server no longer does
        if case SyncClientError.httpError(status: 426, _) = error { return .updateApp }
        return (try? app.syncRepo?.isJoined()) == true ? .failed : nil
    }

    func describe(_ error: any Error) -> String {
        if case .busy(let wait) = SealedSyncStop(error) { return SyncClientError.serverBusy(retryAfter: wait).localizedDescription }
        return reason(ofSync: error).map { L.account($0.title) } ?? SyncEndpoint.describeSyncFailure(error)
    }

    func syncFailed(_ error: any Error) async {
        if let reason = reason(ofSync: error) { await syncStopped(reason) }
    }

    /// A sync got to its end. Look at the account if something is asked for, as another device can have settled it. That
    /// isn't waited for: the sync can be that of a joining, which has the turn that the look needs.
    func syncSucceeded() {
        stopped = nil
        dismissedStop = nil
        countOutOfStep()
        guard asking == nil, current == nil else { return }
        if need != .nothing { following = Task { await look() } } else { showPassword() }
    }

    /// Look at the account if the sync stopped over that.
    private func syncStopped(_ reason: StopReason) async {
        let isNews = reason != stopped
        stopped = reason
        if (try? app.syncRepo?.isJoined()) == true, let outcome = await app.syncService?.sealedOutcome { hasSynced(outcome) }
        guard isNews, Self.asks.contains(reason), !app.isLocked else { return }
        lookedInto = reason
        await look()
        if lookedInto == reason { lookedInto = nil }
    }

    /// The last look that a sync has begun, for tests to wait for.
    @ObservationIgnored private(set) var following: Task<AccountNeed, Never>?

    /// What one sync of a sealed account says, which the next doesn't say again.
    func hasSynced(_ outcome: SealedSyncOutcome) {
        lostNotes.formUnion(outcome.lostByServer)
        lackingFiles = Set(outcome.lackingFiles.values.joined())
        unrecorded = outcome.unrecorded
        if outcome.keySending == .passwordChangedElsewhere { passwordWasChangedElsewhere() }
        countOutOfStep()
    }

    /// Notes whose changes stay here, as what the server has under their name can't be verified.
    private(set) var unsentNotes: Set<String> = []
    /// Neither this device nor the server has them.
    @ObservationIgnored private var lackingFiles: Set<String> = []
    func noLongerLacks(_ file: String) { lackingFiles.remove(file) }

    /// More than there is room to list.
    private(set) var unrecorded = 0

    /// Goes up with each count, as what is stored can have changed though there is as much of it.
    private(set) var counts = 0
    /// The password was right, and this device's notes are going up to an emptied account.
    private(set) var isUploadingAgain = false

    func countOutOfStep() {
        counts += 1
        guard !app.isLocked, let repository = app.syncRepo else { return }
        do {
            let items = try repository.unverifiedItems().filter { !$0.isReplaced }
            let unverified = items.map { "\($0.kind) \($0.id)" }
            // Today's sync sends them all the same
            unsentNotes = try repository.isJoined() ? Set(items.filter { $0.kind == NoteRecord.kind }.map(\.id)) : []
            let heldBack = try repository.heldBackItems().map { "\($0.kind) \($0.id)" }
            let names = Set(unverified + heldBack + lostNotes.map { "note \($0)" } + lackingFiles.map { "\(HeldBackItem.file) \($0)" })
            outOfStep = names.count + unrecorded
        } catch {
            Log.debug("[Account] could not count what isn't in step: \(error)")
        }
    }
}

extension SealedJoinAnswer {
    var isBusy: Bool { if case .syncIsRunning = self { true } else { false } }

    /// It was ended, or its connection was, and not by anything that the person has to know.
    var isCutOff: Bool {
        if case .stopped(.sync(let stop), _, _) = self { stop.isCutOff } else { false }
    }

    /// Nil if it doesn't say.
    var hasOwnKey: Bool? {
        switch self {
        case .needsPassword(let hasOwnKey, _), .wrongPassword(let hasOwnKey, _): hasOwnKey
        default: nil
        }
    }
}

extension SealedSyncStop {
    var isCutOff: Bool { [.cancelled, .connectionLost, .offline].contains(self) }
}
