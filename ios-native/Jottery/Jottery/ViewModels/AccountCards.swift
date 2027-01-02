import Foundation

// What the screens say about the account that this device syncs, and what their buttons start: the card at the top of the
// note list and those in the sync settings. Only which, and in which words. The web client's `accountScreens.ts`.

struct AccountWords: Equatable {
    let text: AccountText
    var arguments: [AccountArgument] = []
    /// It changes all the time, and isn't read out each time.
    var isQuiet = false

    init(_ text: AccountText, _ arguments: AccountArgument..., isQuiet: Bool = false) {
        (self.text, self.arguments, self.isQuiet) = (text, arguments, isQuiet)
    }

    var shown: String { L.account(text, arguments: arguments.map(\.value)) }
}

enum AccountArgument: Equatable {
    case text(String), number(Int)

    var value: any CVarArg {
        switch self {
        case .text(let text): text
        case .number(let number): number
        }
    }
}

enum AccountDeed: Equatable, Hashable {
    case open(AccountDialogue)
    case later, keepPaused, openSettings, openHealth, dismissMove, dismissJoin, dismissStop
}

struct AccountCard: Equatable, Identifiable {
    enum Kind { case move, join, need, stopped, passwordCase, owed, outOfStep }
    enum Tone { case info, warning, good }
    struct Button: Equatable, Hashable {
        let deed: AccountDeed
        let label: AccountText
    }

    let id: Kind
    let tone: Tone
    var title: AccountWords
    var body: [AccountWords] = []
    /// The last one is what most people want. One that is safe to press by mistake comes first.
    var buttons: [Button] = []
}

extension AccountCard {
    enum Place { case top, settings }

    /// All that the cards go by.
    struct State {
        var move: MoveView?
        var joining: JoinView?
        var need = AccountNeed.nothing
        var stopped: StopReason?
        var passwordCase: PasswordCase?
        var isPasswordOwed = false
        var outOfStep = 0
    }

    /// Nothing to tell, as they are over by themselves or are the person's own doing.
    private static let passing: Set<StopReason> = [.locked, .cancelled, .left, .alreadySyncing]
    /// Nothing syncs until somebody does something, so it isn't left for whoever opens the settings.
    private static let urgent: Set<StopReason> = [.updateApp, .revoked, .overQuota]

    /// What is shown at the top of the list, which is one thing at most, or all that there is to say in the sync settings.
    static func cards(for state: State, in place: Place) -> [AccountCard] {
        var cards: [AccountCard] = []
        // The sync was refused because of what the upgrade would settle
        var isRefused = false
        if case .upgrade = state.need { isRefused = state.stopped == .updateApp || state.stopped == .needsUpgrade }
        var isJoining = false
        if case .running = state.joining { isJoining = true }

        if let move = state.move { cards.append(card(for: move)) } else if let joining = state.joining { cards.append(card(for: joining)) }
        // Each says more of the same than the need for it, or for what a move gave up on
        if state.move == nil, !isJoining, let card = card(for: state.need, in: place, isRefused: isRefused) { cards.append(card) }

        let isAsked = switch state.need {
        case .nothing, .upgrade: state.move != nil || isJoining
        default: true
        }
        if let reason = state.stopped, !isAsked, !isRefused, !passing.contains(reason), place == .settings || urgent.contains(reason) {
            cards.append(AccountCard(
                id: .stopped, tone: .warning, title: AccountWords(reason.title), body: [AccountWords(reason.body), AccountWords(.safe)],
                buttons: place == .top ? [Button(deed: .dismissStop, label: .close), Button(deed: .openSettings, label: .openSettings)] : []
            ))
        }
        if place == .top { return Array(cards.prefix(1)) }

        if let found = state.passwordCase, !isJoining {
            cards.append(AccountCard(
                id: .passwordCase, tone: .warning, title: AccountWords(found.title),
                body: [AccountWords(found.body), AccountWords(.passwordFixHint)],
                buttons: [Button(deed: .open(.samePassword), label: .joinUseOwn)]
            ))
        }
        if state.isPasswordOwed {
            cards.append(AccountCard(id: .owed, tone: .info, title: AccountWords(.passwordOwedTitle), body: [AccountWords(.passwordOwed)]))
        }
        if state.outOfStep > 0, state.stopped == nil {
            cards.append(AccountCard(
                id: .outOfStep, tone: .warning, title: AccountWords(.attentionTitle),
                body: [AccountWords(.attentionCount, .number(state.outOfStep))],
                buttons: [Button(deed: .openHealth, label: .attentionShow)]
            ))
        }
        return cards
    }

    private static func card(for move: MoveView) -> AccountCard {
        let tone: Tone = switch move.step {
        case .password, .agree, .stopped: .warning
        case .done: .good
        default: .info
        }
        var card = AccountCard(
            id: .move, tone: tone, title: AccountWords(move.step == .gaveUp ? .moveGaveUp : move.title),
            buttons: [Button(deed: .open(.move), label: .moveShow)]
        )
        switch move.step {
        case .running: card.body = [AccountWords(.moveWaits)]
        case .gaveUp: card.buttons = [Button(deed: .dismissMove, label: .close)]
        // Hidden, it says what waits, and then what was in its way: that can have gone by since
        case .stopped(let stopped) where [.isKept, .mayBeDone].contains(stopped.known):
            card.title = AccountWords(unfinishedWords(move.kind, mayBeDone: stopped.known == .mayBeDone).title)
            card.body = [AccountWords(move.title)]
        case .stopped(let stopped) where stopped.known == .isDone: card.body = stopped.knownText.map { [AccountWords($0)] } ?? []
        default: break
        }
        if move.passwordChanged { card.body.append(AccountWords(.movePasswordChanged)) }
        return card
    }

    private static func card(for joining: JoinView) -> AccountCard {
        switch joining {
        case .running(let progress, _):
            let read = progress.map { [AccountWords(.moveReadOf, .number($0.read), .number($0.of), isQuiet: true)] } ?? []
            return AccountCard(
                id: .join, tone: .info, title: AccountWords(.joinGettingTitle), body: read + [AccountWords(.moveKeepOpen)],
                buttons: [Button(deed: .open(.password), label: .moveShow)]
            )
        case .ended(let isJoined, let text):
            return AccountCard(
                id: .join, tone: isJoined ? .good : .info, title: AccountWords(text), buttons: [Button(deed: .dismissJoin, label: .close)]
            )
        }
    }

    private static func card(for need: AccountNeed, in place: Place, isRefused: Bool) -> AccountCard? {
        func card(_ title: AccountText, _ tone: Tone, _ body: [AccountWords], _ buttons: [Button]) -> AccountCard {
            AccountCard(id: .need, tone: tone, title: AccountWords(title), body: body, buttons: buttons)
        }
        let isTop = place == .top
        switch need {
        case .nothing: return nil
        case .upgrade(let upgrade):
            if isTop, !upgrade.isNew, !isRefused { return nil }
            let later = isTop && !isRefused ? [Button(deed: .later, label: .later)] : []
            return card(
                .upgradeTitle, isRefused ? .warning : .info,
                (isRefused ? [AccountWords(.upgradeRefused)] : []) + upgrade.begunWords + [AccountWords(.upgradeBody)],
                later + [Button(deed: .open(.upgrade), label: .upgradeStart)]
            )
        case .unfinished(let kind, let mayBeDone):
            let words = unfinishedWords(kind, mayBeDone: mayBeDone)
            return card(words.title, .info, [AccountWords(words.body)], [Button(deed: .open(.carryOn), label: .carryOn)])
        case .password(let asked):
            // What kept the last try from its end, as its dialogue can have been hidden
            let trouble = asked.trouble.map { [AccountWords($0.title)] } ?? []
            return card(.joinTitle, .warning, [AccountWords(asked.words)] + trouble, [Button(deed: .open(.password), label: .joinEnter)])
        case .emptied(isPaused: true):
            if isTop { return nil }
            return card(.emptiedTitle, .warning, [AccountWords(.emptiedPaused)], [Button(deed: .open(.upload), label: .emptiedUpload)])
        case .emptied(isPaused: false):
            return card(.emptiedTitle, .warning, [AccountWords(.emptiedBody), AccountWords(.safe)], [
                Button(deed: .keepPaused, label: .emptiedKeepPaused), Button(deed: .open(.upload), label: .emptiedUpload),
            ])
        case .behind(let canDelete):
            return card(
                .stopRestoredTitle, .warning, [AccountWords(canDelete ? .stopRestoredBody : .stopRestoredBefore), AccountWords(.safe)],
                isTop ? [Button(deed: .openSettings, label: .openSettings)] : []
            )
        case .oldServer:
            if isTop { return nil }
            return card(.stopOldServerTitle, .warning, [AccountWords(.stopOldServerBody), AccountWords(.safe)], [])
        }
    }

    /// That it isn't finished is not said while it may be.
    static func unfinishedWords(_ kind: MoveKind, mayBeDone: Bool) -> (title: AccountText, body: AccountText) {
        if mayBeDone { return (.moveUncertainTitle, .moveUncertain) }
        return (kind == .upgrade ? .moveUnfinishedUpgrade : .moveUnfinishedReplace, .moveUnfinished)
    }
}

extension MoveKind {
    var title: AccountText { self == .upgrade ? .moveUpgradeTitle : .moveReplaceTitle }
}

extension AccountNeed.Asked {
    /// Why the account's password is asked for.
    var words: AccountText {
        if isAnother { return .joinAlmost }
        return switch why {
        case .upgraded: .joinUpgraded
        case .replaced: .joinReplaced
        case .own: .joinOwn
        case .damaged: .joinDamaged
        }
    }
}

extension AccountNeed.Upgrade {
    /// The person can have forgotten that another device is at it.
    var begunWords: [AccountWords] {
        guard let begunBy else { return [] }
        return [begunBy.device.map { AccountWords(.upgradeBegunOn, .text($0)) } ?? AccountWords(.upgradeBegun)]
    }
}

// MARK: - For the screens

extension SyncedAccount {
    private var state: AccountCard.State {
        AccountCard.State(
            move: move, joining: joining, need: need, stopped: stopped == lookedInto ? nil : stopped, passwordCase: passwordCase,
            isPasswordOwed: isPasswordOwed, outOfStep: outOfStep
        )
    }

    /// Nothing over what a dialogue says already.
    var topCard: AccountCard? {
        guard dialogue == nil, let card = AccountCard.cards(for: state, in: .top).first else { return nil }
        return card.id == .stopped && stopped == dismissedStop ? nil : card
    }

    var settingsCards: [AccountCard] { AccountCard.cards(for: state, in: .settings) }

    /// An answer that can't be stored is told as an error, and the question stays, for the person to answer it again.
    func act(_ deed: AccountDeed) {
        do {
            switch deed {
            case .open(let dialogue): self.dialogue = dialogue
            case .later: try upgradeLater()
            case .keepPaused: try keepPaused()
            case .openSettings: app.presentedSheet = .settings
            case .openHealth:
                if case .settings = app.presentedSheet { isHealthAskedFor = true } else { app.presentedSheet = .vaultHealth }
            case .dismissMove: dismissMove()
            case .dismissJoin: joining = nil
            case .dismissStop: dismissedStop = stopped
            }
        } catch {
            app.reportError(L.account(Self.reason(error).title))
        }
    }

    /// The dialogue that goes on from where a move ended, if there is anything to go on with.
    var nextDialogue: AccountDialogue? {
        switch need {
        case .unfinished: .carryOn
        case .password: .password
        case .upgrade: .upgrade
        case .emptied: .upload
        default: nil
        }
    }

    /// The way out of a dialogue, by its button or by hand. Nothing is ever lost by it: what runs goes on.
    func closeDialogue() {
        let closed = dialogue
        dialogue = nil
        switch closed {
        case .upgrade: act(.later)
        case .move where move?.step.isEnd == true: dismissMove()
        default: break
        }
    }

    /// For when the sync settings are opened. What is under way sees to itself.
    func lookAgain() async {
        if app.syncEnabled, current == nil, joining == nil { await look() }
    }

    /// What runs, or how it ended. If it is over already, there is nothing left to show.
    func showMove() { dialogue = current != nil || move != nil ? .move : nil }

    /// The screen isn't left to go dark while somebody watches a move.
    var keepsAwake: Bool {
        guard dialogue == .move else { return false }
        return switch move?.step {
        case .running, .givingUp: true
        default: false
        }
    }

    /// Whether Jottery locks when nobody touches it, which a move doesn't change.
    var locksItself: Bool { app.keyManager.autoLockTimeout > 0 }

    /// Where the server shows the devices of the account, and lets them be removed.
    var devicesPage: URL? { app.settings.syncEndpoint.flatMap { try? SyncEndpoint.normalise($0) }.flatMap { URL(string: $0 + "/user") } }

    /// How much an account from before the upgrade has. Nil if the server doesn't say.
    func countServerNotes() async -> Int? {
        guard let count = try? await app.syncClient?.status().noteCount, count >= 0 else { return nil }
        return count
    }

    /// For deleting the server's notes: the generation that the account is to end above, or this device would go on refusing
    /// a server that was put back to an old backup. Nil for an account that was never sealed, which takes none.
    func generationToPass() async throws -> Int? {
        guard let repository = app.syncRepo, let userId = try repository.getMetadata()?.userId else { return nil }
        guard try repository.seenGeneration(userId: userId) > 0 else { return nil }
        let vault: SealedVault?
        do { vault = try await asker().vault.readSituation().vault } catch {
            guard SealedSyncStop(error) != nil else { throw error }
            vault = nil
        }
        return vault?.state == .legacy ? nil : try repository.seenGeneration(userId: userId)
    }
}

/// What becomes of something that can't be converted, the worst first. `lost`: the old copy goes with the switch, as its
/// key is the one that is replaced.
enum LeftFate: CaseIterable {
    case lost, oldOnly, copy, here, gone

    init(_ item: LeftItem, of kind: MoveKind) {
        self = if item.isGone { .gone } else if item.canCopy || item.copiedTo != nil { .copy } else if item.isHeldHere { .here }
        else if kind == .upgrade { .oldOnly } else { .lost }
    }

    static func groups(of items: [LeftItem], _ kind: MoveKind) -> [(fate: LeftFate, items: [LeftItem])] {
        allCases.compactMap { fate in
            let those = items.filter { LeftFate($0, of: kind) == fate }
            return those.isEmpty ? nil : (fate, those)
        }
    }
}

extension MoveView.Step {
    /// There is nothing more to do than to have seen it.
    var isEnd: Bool {
        switch self {
        case .elsewhere, .lost, .stopped, .gaveUp, .done: true
        case .running, .givingUp, .password, .agree: false
        }
    }
}

extension MoveView {
    var title: AccountText {
        switch step {
        case .running: kind.title
        case .gaveUp: .stopCancelledTitle
        case .givingUp: .moveGiveUpTitle
        case .password: .movePasswordTitle
        case .agree: .leftTitle
        case .elsewhere: .elsewhereTitle
        case .lost: .elsewhereLostTitle
        case .stopped(let stopped): stopped.reason.title
        case .done: kind == .upgrade ? .moveUpgradeDone : .moveReplaceDone
        }
    }
}

extension MoveView.Stopped {
    /// What became of it, where that is known.
    var knownText: AccountText? {
        switch known {
        // Not that it may ask for the password, where it does
        case .isDone: reason == .needsKey ? .joinOwn : .moveSwitched
        case .mayBeDone: .moveMayBeDone
        case _ where wasGivingUp: .moveNotGivenUp
        case .isKept: .moveStopped
        case .nothing: nil
        }
    }
}

extension MoveView.Running.Waiting {
    var words: AccountWords {
        switch self {
        case .seconds(let seconds): AccountWords(.moveWaiting, .number(Int(seconds.rounded(.up))))
        case .asking: AccountWords(.moveRetrying)
        }
    }
}

extension LeftFate {
    var title: AccountText {
        switch self {
        case .lost: .leftLost
        case .oldOnly: .leftOldOnly
        case .copy: .leftCopy
        case .here: .leftHere
        case .gone: .leftGone
        }
    }

    var hint: AccountText? {
        switch self {
        case .lost: .leftLostHint
        case .oldOnly: .leftOldOnlyHint
        case .copy: .leftCopyHint
        case .here, .gone: nil
        }
    }
}

extension MoveProgress {
    /// In quarters, which is often enough for somebody who has it read out.
    var quarter: Int? { of.flatMap { $0 > 0 ? min(4, 4 * read / $0) * 25 : nil } }
}
