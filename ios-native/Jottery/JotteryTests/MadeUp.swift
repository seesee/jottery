@testable import Jottery

/// Passwords, accounts and addresses for tests. None is anyone's, and they are written down here only.
enum MadeUp {
    /// Of a vault's notes, before and after a change.
    static let password = "notes-password-correct-horse"
    static let nextPassword = "a-brand-new-notes-password"
    static let thirdPassword = "yet-another-notes-password"
    static let accountPassword = "server-password-battery-staple"

    /// The same, where keys are made of them so often that it can't take the time it should.
    enum Quick {
        static let password = named("quick-notes-password")
        static let nextPassword = named("quick-new-notes-password")
        static let thirdPassword = named("quick-other-notes-password")

        private static func named(_ password: String) -> String {
            _ = CryptoService.quickPasswords.withLock { $0.insert(password) }
            return password
        }
    }

    static let userId = "b3c1f5a2-8f0e-4c55-9d52-2f6a1c0e7a11"
    static let otherUserId = "5d0f8f0e-3c1b-4c55-9d52-2f6a1c0e7a99"
    static let server = "https://sync.example.test"
}
