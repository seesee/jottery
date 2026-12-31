import Testing

@testable import Jottery

/// The change-password screen said "this will re-encrypt all your data". For a
/// vault made today it doesn't: the password wraps the key, and the key stays.
/// Someone changing a leaked password must not be told otherwise (ios-18).
@MainActor
struct ChangePasswordWordingTests {

    @Test func aVaultMadeTodayKeepsItsKey() async throws {
        let state = try TestVaults.makeState()
        try await state.createVault(password: "notes-password-correct-horse")

        #expect(state.passwordChangeKeepsKey)
    }

    @Test func anOldFormatVaultIsReEncrypted() async throws {
        let state = try await TestVaults.makeLegacyVault(password: "notes-password-correct-horse")

        #expect(!state.passwordChangeKeepsKey)
    }

    @Test func theTextSaysWhichHappens() {
        #expect(ChangePasswordView.warning(keepsKey: true) == L.changePasswordWarningSameKey)
        #expect(ChangePasswordView.success(keepsKey: true) == L.changePasswordSuccessSameKey)
        #expect(ChangePasswordView.warning(keepsKey: false) == L.changePasswordWarning)
        #expect(ChangePasswordView.success(keepsKey: false) == L.changePasswordSuccessMessage)

        #expect(L.changePasswordWarningSameKey != L.changePasswordWarning)
        #expect(L.changePasswordSuccessSameKey != L.changePasswordSuccessMessage)
        #expect(!L.changePasswordWarningSameKey.contains("changePassword."), "in the catalogue")
        #expect(!L.changePasswordSuccessSameKey.contains("changePassword."), "in the catalogue")
    }

    /// Nothing is kept to be saved later, as it is for a note: the old password still applies.
    @Test func aRefusedChangeSaysThatThePasswordIsStillTheSame() {
        #expect(AppStateError.passwordNotChanged.localizedDescription == "Your password wasn't changed. Try again.")
    }
}
