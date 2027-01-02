import SwiftUI

/// A new encryption key: what it does and doesn't do, the present password, and which one the new key gets.
struct ReplaceKeyView: View {
    @Environment(AppState.self) private var appState

    private enum Choice { case change, keep }

    @State private var isChecked = false
    @State private var password = ""
    @State private var choice: Choice?
    @State private var newPassword = ""
    @State private var repeated = ""
    @State private var isWrong = false
    @State private var failure: String?
    @State private var isBusy = false

    private var isShort: Bool { !newPassword.isEmpty && PasswordPolicy.violation(newNotesPassword: newPassword) == .tooShort }

    private var canStart: Bool {
        switch choice {
        case .keep: true
        case .change: !newPassword.isEmpty && !isShort && newPassword == repeated
        case nil: false
        }
    }

    var body: some View {
        AccountDialogueFrame(title: L.account(.replaceTitle), isBusy: isBusy) {
            if isChecked { choosing } else { explaining }
        }
    }

    @ViewBuilder
    private var explaining: some View {
        AccountParagraphs([
            L.account(.replaceWhat), L.account(.replaceLimits), L.account(.replaceAmount, appState.notes.count + appState.archivedNotes.count),
        ])
        Section {
            Text(L.account(.replaceDevices))
            if let page = appState.account.devicesPage { Link(L.account(.replaceOpenDevices), destination: page) }
        }
        AccountPasswordSection(
            label: .replaceCurrent, password: $password, problem: isWrong ? L.account(.joinWrongHere) : nil, isBusy: isBusy
        )
        .onSubmit(check)
        AccountButtons {
            AccountButton(label: L.account(.replaceCheck), isMain: true, isBusy: isBusy, isOff: password.isEmpty, action: check)
        }
    }

    @ViewBuilder
    private var choosing: some View {
        Section {
            row(.change, .replaceChange, .replaceChangeHint)
            row(.keep, .replaceKeep, .replaceKeepHint)
        } header: {
            Text(L.account(.replaceChoose)).textCase(nil)
        }
        .disabled(isBusy)
        if choice == .change {
            Section {
                PasswordField(L.changePasswordNew, text: $newPassword, contentType: .newPassword)
                PasswordField(L.changePasswordConfirm, text: $repeated, contentType: .newPassword)
            } footer: {
                if isShort { Text(L.notesPasswordTooShort(PasswordPolicy.minimumNotesPasswordLength)).foregroundStyle(.red) }
            }
            .disabled(isBusy)
            .onSubmit(start)
        }
        if let failure {
            Section { Text(failure).foregroundStyle(.red) }
        }
        AccountButtons {
            AccountButton(label: L.account(.replaceStart), isMain: true, isBusy: isBusy, isOff: !canStart, action: start)
        }
    }

    private func row(_ value: Choice, _ title: AccountText, _ hint: AccountText) -> some View {
        Button {
            choice = value
        } label: {
            HStack {
                VStack(alignment: .leading, spacing: 3) {
                    Text(L.account(title)).foregroundStyle(Color.primary)
                    Text(L.account(hint)).font(.subheadline).foregroundStyle(Color.secondary)
                }
                Spacer()
                if choice == value { Image(systemName: "checkmark").fontWeight(.semibold) }
            }
        }
        .accessibilityAddTraits(choice == value ? .isSelected : [])
    }

    private func check() {
        guard !password.isEmpty, !isBusy else { return }
        isBusy = true
        isWrong = false
        Task {
            isChecked = await appState.verifyVaultPassword(password)
            isBusy = false
            if !isChecked { (isWrong, password) = (true, "") }
        }
    }

    private func start() {
        guard canStart, !isBusy else { return }
        isBusy = true
        failure = nil
        let account = appState.account
        Task {
            defer { isBusy = false }
            if choice == .change {
                do { try await account.replaceKey(password: password, newPassword: newPassword) } catch {
                    failure = error.localizedDescription
                    return
                }
            } else if await !account.startMove(.replaceKey, password: password) {
                // It was changed meanwhile
                (isChecked, isWrong, password) = (false, true, "")
                return
            }
            (password, newPassword, repeated) = ("", "", "")
            account.showMove()
        }
    }
}
