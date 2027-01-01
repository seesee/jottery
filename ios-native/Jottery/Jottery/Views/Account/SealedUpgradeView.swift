import SwiftUI

/// The upgrade, before it begins. A device that never synced the account is warned first.
struct SealedUpgradeView: View {
    let account: SyncedAccount
    @State private var isWarned: Bool
    @State private var password = ""
    @State private var isWrong = false
    @State private var isBusy = false
    @State private var count: Int?

    init(account: SyncedAccount) {
        self.account = account
        let isWarned = if case .upgrade(let upgrade) = account.need { upgrade.neverSynced } else { false }
        _isWarned = State(initialValue: isWarned)
    }

    private var begun: [String] {
        if case .upgrade(let upgrade) = account.need { upgrade.begunWords.map(\.shown) } else { [] }
    }

    var body: some View {
        AccountDialogueFrame(title: L.account(.upgradeTitle), isBusy: isBusy) {
            if isWarned {
                AccountParagraphs(.upgradeNeverSynced)
                AccountButtons {
                    AccountButton(label: L.account(.upgradeStopHere), isMain: true, action: account.closeDialogue)
                    AccountButton(label: L.account(.upgradeGoAhead)) { isWarned = false }
                }
            } else {
                AccountParagraphs(
                    begun + [L.account(.upgradeBody), L.account(.upgradeOldVersion)] + (count.map { [L.account(.upgradeAmount, $0)] } ?? [])
                )
                AccountPasswordSection(password: $password, problem: isWrong ? L.account(.joinWrongHere) : nil, isBusy: isBusy)
                    .onSubmit(start)
                AccountButtons {
                    AccountButton(label: L.account(.upgradeStart), isMain: true, isBusy: isBusy, isOff: password.isEmpty, action: start)
                }
            }
        }
        .task { count = await account.countServerNotes() }
    }

    private func start() {
        guard !password.isEmpty, !isBusy else { return }
        isBusy = true
        isWrong = false
        Task {
            let isRight = await account.startMove(.upgrade, password: password)
            isBusy = false
            password = ""
            if isRight { account.dialogue = .move } else { isWrong = true }
        }
    }
}

/// A move that was stopped: go on with it, or drop what was prepared.
struct CarryOnView: View {
    let account: SyncedAccount
    /// As it was when this opened, as it is over once something is done about it.
    @State private var mayBeDone: Bool
    @State private var words: (title: AccountText, body: AccountText)
    @State private var password = ""
    @State private var isWrong = false
    @State private var isBusy = false

    init(account: SyncedAccount) {
        self.account = account
        let (kind, mayBeDone) = if case .unfinished(let kind, let mayBeDone) = account.need { (kind, mayBeDone) } else { (MoveKind.upgrade, false) }
        _mayBeDone = State(initialValue: mayBeDone)
        _words = State(initialValue: AccountCard.unfinishedWords(kind, mayBeDone: mayBeDone))
    }

    var body: some View {
        AccountDialogueFrame(title: L.account(words.title), isBusy: isBusy) {
            AccountParagraphs(words.body)
            AccountPasswordSection(password: $password, problem: isWrong ? L.account(.joinWrongHere) : nil, isBusy: isBusy)
                .onSubmit(carryOn)
            AccountButtons {
                AccountButton(label: L.account(.carryOn), isMain: true, isBusy: isBusy, isOff: password.isEmpty, action: carryOn)
            }
            if !mayBeDone { AccountParagraphs(.moveGiveUpHint) }
            AccountButtons {
                AccountButton(label: L.account(.moveGiveUp), isOff: isBusy) {
                    account.giveUp()
                    account.showMove()
                }
            }
        }
    }

    private func carryOn() {
        guard !password.isEmpty, !isBusy else { return }
        isBusy = true
        isWrong = false
        Task {
            let isRight = await account.carryOn(password: password)
            isBusy = false
            password = ""
            if isRight { account.showMove() } else { isWrong = true }
        }
    }
}

/// An upgrade or a new key under way: how far it is, what it asks for, and how it ended. It runs without this, so that
/// closing it stops nothing.
struct SealedMoveView: View {
    let account: SyncedAccount
    /// What is shown while this closes, once its end was seen.
    @State private var last: MoveView?
    @State private var password = ""
    @State private var isWrongHere = false
    @State private var isBusy = false
    @State private var keepsCopies = true

    var body: some View {
        Group {
            if let move = account.move ?? last {
                AccountDialogueFrame(title: L.account(move.title), wayOut: wayOut(of: move.step), isBusy: isBusy) {
                    content(of: move)
                    if move.passwordChanged { AccountParagraphs(.movePasswordChanged) }
                    buttons(of: move)
                }
            }
        }
        .onChange(of: account.move, initial: true) { old, new in
            if let new { last = new }
            // What was typed for one step isn't for the next
            if old?.title != new?.title { (password, isWrongHere) = ("", false) }
        }
        .onChange(of: account.keepsAwake, initial: true) { _, keepsAwake in UIApplication.shared.isIdleTimerDisabled = keepsAwake }
        .onDisappear { UIApplication.shared.isIdleTimerDisabled = false }
    }

    private func wayOut(of step: MoveView.Step) -> AccountText {
        switch step {
        case .running, .givingUp: .moveBackground
        case .password, .agree: .later
        default: .close
        }
    }

    @ViewBuilder
    private func content(of move: MoveView) -> some View {
        switch move.step {
        case .running(let running):
            AccountProgressSection(label: move.title, progress: running.progress, notes: notes(of: running))
            AccountParagraphs(
                (running.hasPaused ? [L.account(.moveGoesOn)] : [])
                    + [L.account(.moveKeepOpen), L.account(.movePauses)] + (account.locksItself ? [L.account(.moveMayLock)] : [])
                    + [L.account(.moveStopHint)]
            )
        case .givingUp(let running):
            AccountParagraphs([L.account(.moveGivingUp)] + (running.waiting.map { [$0.words.shown] } ?? []))
        case .password(let whose, let wasWrong):
            AccountParagraphs(whose == .vault ? .moveVaultPassword : .moveAccountPassword)
            AccountPasswordSection(password: $password, problem: problem(whose, wasWrong: wasWrong), isBusy: isBusy)
                .onSubmit(answer)
        case .agree(let items, let fresh):
            AccountParagraphs([L.account(.leftIntro, items.count)] + (fresh == nil ? [] : [L.account(.leftGrown)]))
            LeftList(items: items, kind: move.kind, fresh: fresh ?? [])
            if copies(in: items) > 0 {
                Section {
                    Toggle(isOn: $keepsCopies) { Text("\(L.account(.leftKeepCopies)) (\(copies(in: items)))") }
                }
            }
        case .elsewhere(let mover, let canTakeOver):
            AccountParagraphs(elsewhere(mover, canTakeOver: canTakeOver))
            if canTakeOver {
                AccountPasswordSection(
                    label: .elsewherePassword, password: $password, problem: isWrongHere ? L.account(.joinWrongHere) : nil, isBusy: isBusy
                )
                .onSubmit(takeOver)
            }
        case .lost(let mover):
            AccountParagraphs([L.account(.elsewhereLost, mover.device ?? L.account(.elsewhereAnotherDevice))])
        case .stopped(let stopped):
            AccountStopSection(reason: stopped.reason, isTitled: false)
            if let known = stopped.knownText { AccountParagraphs(known) }
            if let bytes = stopped.copyBytes {
                AccountParagraphs([L.account(.moveRoomUsed, ByteCountFormatter.string(fromByteCount: Int64(bytes), countStyle: .file))])
            }
        case .gaveUp: AccountParagraphs(.moveGaveUp)
        case .done(let done):
            AccountParagraphs(
                [L.account(move.kind == .upgrade ? .moveUpgradeDoneBody : .moveReplaceDoneBody)]
                    + (done.passwordDiffers ? [L.account(.joinDoneDiffers)] : [])
                    + (done.leftBehind > 0 ? [L.account(.moveLeftBehind, done.leftBehind)] : [])
                    + (done.mayHoldOldCopies ? [L.account(.moveOldCopies)] : [])
            )
            if move.kind == .replaceKey, let page = account.devicesPage {
                Section { Link(L.account(.replaceOpenDevices), destination: page) }
            }
        }
    }

    @ViewBuilder
    private func buttons(of move: MoveView) -> some View {
        switch move.step {
        case .running(let running), .givingUp(let running):
            AccountButtons {
                AccountButton(
                    label: L.account(running.isStopping ? .moveStopping : .moveStop), isBusy: running.isStopping, action: account.stopMove
                )
            }
        case .password:
            AccountButtons {
                AccountButton(label: L.account(.carryOn), isMain: true, isBusy: isBusy, isOff: password.isEmpty, action: answer)
                AccountButton(label: L.account(.moveStop), isOff: isBusy, action: account.stopMove)
            }
        case .agree(let items, _):
            let copies = keepsCopies ? copies(in: items) : 0
            AccountButtons {
                AccountButton(label: L.account(copies > 0 ? .leftAgreeCopies : .leftAgree, items.count - copies), isMain: true) {
                    account.agreeToLeave(copyNotes: copies > 0)
                }
                AccountButton(label: L.account(.leftNotNow), action: account.stopMove)
            }
        case .elsewhere(_, canTakeOver: true):
            AccountButtons {
                AccountButton(label: L.account(.elsewhereTakeOver), isMain: true, isBusy: isBusy, isOff: password.isEmpty, action: takeOver)
            }
        case .stopped:
            if let next = account.nextDialogue {
                AccountButtons {
                    AccountButton(label: L.account(.carryOn), isMain: true) {
                        account.dismissMove()
                        account.dialogue = next
                    }
                }
            }
        default: EmptyView()
        }
    }

    private func notes(of running: MoveView.Running) -> [String] {
        var notes = running.progress.map { [L.account(.moveSent, $0.sent), L.account(.moveFiles, $0.files)] } ?? []
        if let waiting = running.waiting { notes.append(waiting.words.shown) }
        return notes
    }

    private func elsewhere(_ mover: SealedMover, canTakeOver: Bool) -> [String] {
        var texts = [mover.device.map { L.account(.elsewhereBody, $0) } ?? L.account(.elsewhereUnnamed)]
        if let date = mover.lastActivity {
            texts.append(L.account(.elsewhereLastSeen, date.formatted(date: .abbreviated, time: .shortened)))
        }
        return texts + [L.account(canTakeOver ? .elsewhereTakeOverHint : .elsewhereWait)]
    }

    private func problem(_ whose: MoveView.Whose, wasWrong: Bool) -> String? {
        if isWrongHere || (wasWrong && whose == .vault) { return L.account(.joinWrongHere) }
        return wasWrong ? L.account(.joinWrong) : nil
    }

    private func copies(in items: [LeftItem]) -> Int { items.count { $0.canCopy || $0.copiedTo != nil } }

    private func answer() { give { await account.answer(password: password) } }

    private func takeOver() {
        give { [kind = (account.move ?? last)?.kind] in
            guard let kind else { return true }
            return await account.startMove(kind, password: password, takeOver: true)
        }
    }

    private func give(_ isTaken: @escaping () async -> Bool) {
        guard !password.isEmpty, !isBusy else { return }
        isBusy = true
        isWrongHere = false
        Task {
            isWrongHere = !(await isTaken())
            password = ""
            isBusy = false
        }
    }
}

/// What can't be converted, by what becomes of it. New ones are named as such, not only coloured.
struct LeftList: View {
    let items: [LeftItem]
    let kind: MoveKind
    let fresh: Set<ItemKey>

    var body: some View {
        ForEach(LeftFate.groups(of: items, kind), id: \.fate) { fate, items in
            Section {
                ForEach(items) { row($0) }
            } header: {
                Text("\(L.account(fate.title)) (\(items.count))").textCase(nil)
            } footer: {
                if let hint = fate.hint { Text(L.account(hint)) }
            }
        }
    }

    private func row(_ item: LeftItem) -> some View {
        VStack(alignment: .leading, spacing: 3) {
            if fresh.contains(item.key) {
                Text(L.account(.leftNew))
                    .font(.caption.bold())
                    .padding(.horizontal, 6)
                    .padding(.vertical, 2)
                    .background(.orange.opacity(0.25), in: RoundedRectangle(cornerRadius: 4))
            }
            Text(item.title.flatMap(SyncValidation.displayName) ?? L.account(.leftUntitled))
            Text(facts(of: item).joined(separator: " · "))
                .font(.caption)
                .foregroundStyle(.secondary)
            Text(([item.reason.text] + (item.copiedTo == nil ? [] : [.leftCopied])).map { L.account($0) }.joined(separator: " · "))
                .font(.caption)
                .foregroundStyle(.secondary)
        }
        .accessibilityElement(children: .combine)
    }

    private func facts(of item: LeftItem) -> [String] {
        var facts = [AccountText(rawValue: "kind.\(item.key.kind)").map { L.account($0) }].compactMap(\.self)
        if let date = item.date.flatMap({ Date(iso8601: $0) }) { facts.append(date.formatted(date: .abbreviated, time: .omitted)) }
        return facts + (item.hasEarlier ? [L.account(.leftEarlier)] : [])
    }
}
