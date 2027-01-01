import SwiftUI

// The dialogues about the synced account. Which one is open belongs to `SyncedAccount`, and so does what they start, so
// that it goes on without them. Each is a sheet over the note list or over Settings, whichever is on the screen.

extension View {
    /// Show them here. `isHere` is false while another sheet of this view covers it.
    func accountDialogues(isHere: Bool = true) -> some View { modifier(AccountDialogues(isHere: isHere)) }
}

private struct AccountDialogues: ViewModifier {
    @Environment(AppState.self) private var appState
    let isHere: Bool

    /// One sheet for all of them: one that follows another takes its place without closing it.
    private struct Shown: Identifiable {
        let dialogue: AccountDialogue
        var id: Int { 0 }
    }

    func body(content: Content) -> some View {
        content.sheet(item: Binding(
            get: { isHere ? appState.account.dialogue.map(Shown.init) : nil },
            set: { if $0 == nil { appState.account.closeDialogue() } }
        )) {
            AccountDialogueView(dialogue: $0.dialogue, account: appState.account)
        }
    }
}

struct AccountDialogueView: View {
    let dialogue: AccountDialogue
    let account: SyncedAccount

    var body: some View {
        switch dialogue {
        case .upgrade: SealedUpgradeView(account: account)
        case .replaceKey: ReplaceKeyView()
        case .carryOn: CarryOnView(account: account)
        case .move: SealedMoveView(account: account)
        case .password: AccountPasswordView(account: account, isIn: false)
        case .samePassword: AccountPasswordView(account: account, isIn: true)
        case .upload: UploadAgainView()
        }
    }
}

// MARK: - What they are made of

/// A title, what there is to say, and the buttons. The title is in the text and not in the bar, where a sentence would be
/// cut off.
struct AccountDialogueFrame<Content: View>: View {
    @Environment(AppState.self) private var appState
    let title: String
    var wayOut = AccountText.later
    /// A step begins that leaving wouldn't stop, or that would go on unseen: there is no way out, by hand either.
    var isBusy = false
    /// Instead of closing it.
    var onWayOut: (() -> Void)?
    @ViewBuilder let content: Content

    var body: some View {
        NavigationStack {
            Form {
                Section {
                    Text(title)
                        .font(.title2.bold())
                        .accessibilityAddTraits(.isHeader)
                        .listRowBackground(Color.clear)
                        // The corners of the row, though nobody sees them, would cut into a longer title
                        .listRowInsets(EdgeInsets(top: 0, leading: 16, bottom: 0, trailing: 16))
                }
                content
            }
            .listSectionSpacing(.compact)
            .contentMargins(.top, 8, for: .scrollContent)
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button(L.account(wayOut)) { (onWayOut ?? appState.account.closeDialogue)() }
                        .disabled(isBusy)
                }
            }
        }
        .interactiveDismissDisabled(isBusy)
        .onChange(of: title) { _, title in AccessibilityNotification.ScreenChanged(title).post() }
    }
}

/// What a dialogue says, one paragraph a line.
struct AccountParagraphs: View {
    let texts: [String]
    init(_ texts: [String]) { self.texts = texts }
    init(_ texts: AccountText...) { self.texts = texts.map { L.account($0) } }

    var body: some View {
        if !texts.isEmpty {
            Section {
                VStack(alignment: .leading, spacing: 10) {
                    ForEach(texts, id: \.self) { Text($0) }
                }
                .frame(maxWidth: .infinity, alignment: .leading)
            }
        }
    }
}

struct AccountPasswordSection: View {
    var label = AccountText.notesPassword
    @Binding var password: String
    var problem: String?
    var isBusy = false

    var body: some View {
        Section {
            PasswordField(L.account(.notesPassword), text: $password, contentType: .password)
                .disabled(isBusy)
        } header: {
            if label != .notesPassword { Text(L.account(label)).textCase(nil) }
        } footer: {
            if let problem {
                Label(problem, systemImage: "exclamationmark.circle")
                    .foregroundStyle(.red)
            }
        }
        .onChange(of: problem) { _, problem in
            if let problem { AccessibilityNotification.Announcement(problem).post() }
        }
    }
}

/// The buttons under it, the one that most people want first.
struct AccountButtons<Content: View>: View {
    @ViewBuilder let content: Content

    var body: some View {
        Section {
            VStack(spacing: 10) { content }
                .listRowBackground(Color.clear)
                .listRowInsets(EdgeInsets())
        }
    }
}

struct AccountButton: View {
    let label: String
    var isMain = false
    var isBusy = false
    var isOff = false
    let action: () -> Void

    var body: some View {
        Button(action: action) {
            HStack(spacing: 8) {
                if isBusy { ProgressView() }
                Text(label).multilineTextAlignment(.center)
            }
            .frame(maxWidth: .infinity, minHeight: 28)
        }
        .accountButton(isMain: isMain)
        .disabled(isBusy || isOff)
    }
}

/// Why something stopped, and that the notes are safe.
struct AccountStopSection: View {
    let reason: StopReason
    var isTitled = true

    var body: some View {
        Section {
            VStack(alignment: .leading, spacing: 6) {
                if isTitled { Label(L.account(reason.title), systemImage: "exclamationmark.triangle.fill").font(.headline) }
                Text(L.account(reason.body))
                Text(L.account(.safe))
            }
            .frame(maxWidth: .infinity, alignment: .leading)
        }
        .onAppear { AccessibilityNotification.Announcement(L.account(reason.title)).post() }
    }
}

/// How far the reading of an account is, as a bar and in numbers.
struct AccountProgressSection: View {
    let label: AccountText
    /// Nil: it hasn't said yet.
    let progress: MoveProgress?
    var notes: [String] = []

    private var counts: [String] {
        guard let progress else { return [L.account(.moveStarting)] }
        guard let of = progress.of, of > 0 else { return [L.account(.moveRead, progress.read)] }
        return [L.account(.moveReadOf, min(progress.read, of), of)]
    }

    var body: some View {
        Section {
            VStack(alignment: .leading, spacing: 10) {
                if let progress, let of = progress.of, of > 0 {
                    ProgressView(value: Double(min(progress.read, of)), total: Double(of))
                        .accessibilityLabel(L.account(label))
                } else {
                    ProgressView()
                        .accessibilityLabel(L.account(label))
                }
                ForEach(counts + notes, id: \.self) { Text($0).font(.subheadline).monospacedDigit() }
            }
            .frame(maxWidth: .infinity, alignment: .leading)
        }
        // In quarters, or whoever has it read out hears nothing else
        .onChange(of: progress?.quarter) { _, quarter in
            if let quarter { AccessibilityNotification.Announcement(L.account(.moveProgress, quarter)).post() }
        }
    }
}

// MARK: - The password of the account's key

/// The password of a key that another device made. Where this device holds that key too, there is a second way: to give the
/// account this device's password.
struct AccountPasswordView: View {
    let account: SyncedAccount
    /// Only to give the account this device's password, as it syncs already.
    let isIn: Bool

    /// As it was when this opened: an answer changes what is needed while it is still being read. Opened on a joining that
    /// needed nothing yet, it is what that came to need.
    @State private var asked: AccountNeed.Asked?
    @State private var usesOwn: Bool
    @State private var password = ""
    @State private var said: AccountSaid?
    @State private var isBusy = false

    init(account: SyncedAccount, isIn: Bool) {
        (self.account, self.isIn) = (account, isIn)
        let asked: AccountNeed.Asked? = if case .password(let asked) = account.need { asked } else { nil }
        _asked = State(initialValue: asked)
        _usesOwn = State(initialValue: isIn)
        _said = State(initialValue: asked?.trouble.map(AccountSaid.stopped))
    }

    /// The password was right, and the rest needs nobody, so this can be hidden.
    private var running: (progress: JoinView.Progress?, hasPaused: Bool)? {
        if case .running(let progress, let hasPaused) = account.joining { (progress, hasPaused) } else { nil }
    }

    private var hasOwnKey: Bool { if case .password(let asked) = account.need { asked.hasOwnKey } else { false } }

    private var ended: AccountText? { if case .done(_, let text) = said { text } else { nil } }

    private var problem: String? { if case .wrong(let text) = said { L.account(text) } else { nil } }

    private var title: AccountText {
        if running != nil { return .joinGettingTitle }
        return usesOwn ? .joinUseOwn : .joinTitle
    }

    var body: some View {
        Group {
            if let ended {
                AccountDialogueFrame(title: L.account(ended), wayOut: .close) {}
            } else if let running {
                AccountDialogueFrame(title: L.account(title), wayOut: .moveBackground) {
                    AccountProgressSection(label: title, progress: running.progress.map { MoveProgress(read: $0.read, of: $0.of) })
                    AccountParagraphs(
                        (running.hasPaused ? [L.account(.moveGoesOn)] : []) + [L.account(.moveKeepOpen), L.account(.movePauses)]
                    )
                }
            } else {
                question
            }
        }
        .task {
            // It was shown again while it runs, or began with the unlock
            if let going = account.joiningNow { await follow(going) }
        }
        .onChange(of: account.need) { _, need in
            if asked == nil, case .password(let now) = need { asked = now }
        }
    }

    private var question: some View {
        AccountDialogueFrame(
            title: L.account(title), wayOut: .later, isBusy: isBusy
        ) {
            AccountParagraphs(paragraphs)
            AccountPasswordSection(
                label: usesOwn ? .joinDevicePassword : .notesPassword, password: $password, problem: problem, isBusy: isBusy
            )
            .onSubmit(start)
            if case .stopped(let reason) = said { AccountStopSection(reason: reason) }
            AccountButtons {
                AccountButton(
                    label: L.account(usesOwn ? .joinUseOwn : .carryOn), isMain: true, isBusy: isBusy, isOff: password.isEmpty, action: start
                )
            }
            if hasOwnKey, !isIn {
                if !usesOwn { AccountParagraphs(.joinUnknown, .joinUseOwnHint) }
                AccountButtons {
                    AccountButton(label: L.account(usesOwn ? .joinEnter : .joinUseOwn), isOff: isBusy, action: switchWay)
                }
            }
        }
    }

    private var paragraphs: [String] {
        if usesOwn { return [L.account(.joinUseOwnHint)] }
        guard let asked else { return [] }
        // Right after the try, the field says it
        let why = problem == L.account(asked.words) ? [] : [L.account(asked.words)]
        return why + [L.account(.joinNewPassword)]
    }

    private func start() {
        guard !password.isEmpty, !isBusy else { return }
        let going = account.startJoining(password, usesOwn: usesOwn)
        Task { await follow(going) }
    }

    /// Show what comes of it. Hidden, the card does that.
    private func follow(_ going: Task<AccountSaid, Never>) async {
        isBusy = true
        said = nil
        let came = await going.value
        isBusy = false
        said = came
        password = ""
    }

    private func switchWay() {
        usesOwn.toggle()
        password = ""
        said = nil
    }
}

// MARK: - An emptied server

/// The server's notes were deleted, and the person wants this device's there.
struct UploadAgainView: View {
    @Environment(AppState.self) private var appState
    @State private var password = ""
    @State private var said: AccountSaid?
    @State private var isBusy = false

    private var ended: AccountText? { if case .done(_, let text) = said { text } else { nil } }

    private var problem: String? { if case .wrong(let text) = said { L.account(text) } else { nil } }

    var body: some View {
        if let ended {
            AccountDialogueFrame(title: L.account(ended), wayOut: .close) {}
        } else {
            AccountDialogueFrame(title: L.account(.emptiedTitle), wayOut: .close, isBusy: isBusy) {
                AccountParagraphs(.emptiedBody, .safe)
                AccountPasswordSection(password: $password, problem: problem, isBusy: isBusy)
                    .onSubmit(upload)
                if appState.account.isUploadingAgain { AccountParagraphs(.emptiedWorking) }
                if case .stopped(let reason) = said { AccountStopSection(reason: reason) }
                AccountButtons {
                    AccountButton(label: L.account(.emptiedUpload), isMain: true, isBusy: isBusy, isOff: password.isEmpty, action: upload)
                    AccountButton(label: L.account(.emptiedKeepPaused), isOff: isBusy) {
                        appState.account.act(.keepPaused)
                        appState.account.closeDialogue()
                    }
                }
            }
        }
    }

    private func upload() {
        guard !password.isEmpty, !isBusy else { return }
        isBusy = true
        said = nil
        Task {
            let came = await appState.account.uploadAgain(password)
            isBusy = false
            password = ""
            // Another device was first, and made a key under another password
            if case .password = appState.account.need {
                appState.account.dialogue = .password
            } else {
                said = came
            }
        }
    }
}
