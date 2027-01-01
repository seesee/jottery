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
    let title: AccountWords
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
        let show = [Button(deed: .open(.move), label: .moveShow)]
        var card = switch move.step {
        case .running:
            AccountCard(id: .move, tone: .info, title: AccountWords(move.kind.title), body: [AccountWords(.moveWaits)], buttons: show)
        case .givingUp: AccountCard(id: .move, tone: .info, title: AccountWords(.moveGiveUpTitle), buttons: show)
        case .password: AccountCard(id: .move, tone: .warning, title: AccountWords(.movePasswordTitle), buttons: show)
        case .agree: AccountCard(id: .move, tone: .warning, title: AccountWords(.leftTitle), buttons: show)
        case .elsewhere: AccountCard(id: .move, tone: .info, title: AccountWords(.elsewhereTitle), buttons: show)
        case .lost: AccountCard(id: .move, tone: .info, title: AccountWords(.elsewhereLostTitle), buttons: show)
        case .stopped(let stopped): AccountCard(id: .move, tone: .warning, title: AccountWords(stopped.reason.title), buttons: show)
        case .gaveUp:
            AccountCard(id: .move, tone: .info, title: AccountWords(.moveGaveUp), buttons: [Button(deed: .dismissMove, label: .close)])
        case .done:
            AccountCard(id: .move, tone: .good, title: AccountWords(move.kind == .upgrade ? .moveUpgradeDone : .moveReplaceDone), buttons: show)
        }
        if move.passwordChanged { card.body.append(AccountWords(.movePasswordChanged)) }
        return card
    }

    private static func card(for joining: JoinView) -> AccountCard {
        switch joining {
        case .running(let progress):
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
            case .openHealth: isHealthAskedFor = true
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

    /// Close a dialogue that is over, but not another that was opened meanwhile.
    func close(_ own: AccountDialogue...) {
        if let dialogue, own.contains(dialogue) { self.dialogue = nil }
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

extension MoveProgress {
    /// In quarters, which is often enough for somebody who has it read out.
    var quarter: Int? { of.flatMap { $0 > 0 ? min(4, 4 * read / $0) * 25 : nil } }
}
