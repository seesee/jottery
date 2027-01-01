import SwiftUI

struct ChangePasswordView: View {
    @Environment(AppState.self) private var appState
    @Environment(\.dismiss) private var dismiss

    @State private var currentPassword = ""
    @State private var newPassword = ""
    @State private var confirmPassword = ""
    @State private var errorMessage: String?
    @State private var isProcessing = false
    @State private var showSuccess = false
    /// What kind of vault this was when the screen opened, which is what the
    /// change that follows does to it.
    @State private var keepsKey = true
    /// The account that this device syncs has a key of its own.
    @State private var isSealed = false

    var body: some View {
        NavigationStack {
            Form {
                Section {
                    PasswordField(L.changePasswordCurrent, text: $currentPassword, contentType: .password)
                }

                Section {
                    PasswordField(L.changePasswordNew, text: $newPassword, contentType: .newPassword)
                    PasswordField(L.changePasswordConfirm, text: $confirmPassword, contentType: .newPassword)
                } footer: {
                    VStack(alignment: .leading, spacing: 4) {
                        if newPasswordIsTooShort {
                            Text(L.notesPasswordTooShort(PasswordPolicy.minimumNotesPasswordLength))
                                .foregroundStyle(.red)
                        }
                        Text(Self.warning(keepsKey: keepsKey))
                            .foregroundStyle(.secondary)
                        if isSealed {
                            Text(L.account(appState.account.canReplaceKey ? .passwordLimitsReplace : .passwordLimits))
                                .foregroundStyle(.secondary)
                            if appState.account.passwordCase == .changedElsewhere {
                                Text(L.account(.passwordTakesOver))
                            }
                        } else {
                            Text(L.changePasswordOldBackups)
                                .foregroundStyle(.secondary)
                        }
                    }
                }

                if let errorMessage {
                    Section {
                        Text(errorMessage)
                            .foregroundStyle(.red)
                    }
                }

                Section {
                    Button {
                        changePassword()
                    } label: {
                        HStack {
                            Text(L.changePasswordAction)
                            Spacer()
                            if isProcessing {
                                ProgressView()
                                    .controlSize(.small)
                            }
                        }
                    }
                    .disabled(!isValid || isProcessing)
                }
            }
            .onAppear {
                keepsKey = appState.passwordChangeKeepsKey
                isSealed = (try? appState.syncRepo?.isJoined()) == true
                // A joining can have found out meanwhile that the account has another
                appState.account.showPassword()
            }
            .interactiveDismissDisabled(isProcessing)
            .navigationTitle(L.changePasswordTitle)
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button(L.commonCancel) { dismiss() }
                        .disabled(isProcessing)
                }
            }
            .alert(L.changePasswordSuccessTitle, isPresented: $showSuccess) {
                Button(L.settingsDone) { dismiss() }
            } message: {
                Text(Self.success(keepsKey: keepsKey))
            }
        }
    }

    /// What a change of password does. Only an old-format vault is re-encrypted;
    /// every other keeps its key, so the text must not promise a new one.
    static func warning(keepsKey: Bool) -> String {
        keepsKey ? L.changePasswordWarningSameKey : L.changePasswordWarning
    }

    static func success(keepsKey: Bool) -> String {
        keepsKey ? L.changePasswordSuccessSameKey : L.changePasswordSuccessMessage
    }

    private var newPasswordIsTooShort: Bool {
        !newPassword.isEmpty && PasswordPolicy.violation(newNotesPassword: newPassword) == .tooShort
    }

    private var isValid: Bool {
        !currentPassword.isEmpty &&
        !newPassword.isEmpty &&
        !newPasswordIsTooShort &&
        newPassword == confirmPassword &&
        newPassword != currentPassword
    }

    private func changePassword() {
        errorMessage = nil
        isProcessing = true

        Task { @MainActor in
            defer { isProcessing = false }

            do {
                try await appState.changePassword(
                    currentPassword: currentPassword,
                    newPassword: newPassword
                )
                showSuccess = true
            } catch AppStateError.wrongPassword {
                errorMessage = L.unlockIncorrectPassword
            } catch {
                errorMessage = error.localizedDescription
            }
        }
    }
}
