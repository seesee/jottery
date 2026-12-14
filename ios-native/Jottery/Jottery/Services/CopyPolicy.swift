import UIKit
import UniformTypeIdentifiers

// MARK: - What Copy Leaves on the Pasteboard

/// How long copied text stays on the pasteboard, and where it may go. A note is
/// decrypted text leaving the vault: it should not sit there until something
/// else happens to be copied, long after the app has locked.
enum CopyPolicy {

    /// Long enough to switch apps and paste, on this device or another of the
    /// user's (Universal Clipboard is left working for notes).
    static let noteLifetime: TimeInterval = 10 * 60
    /// The inbox token is a password in all but name.
    static let tokenLifetime: TimeInterval = 60

    static func noteOptions(now: Date = Date()) -> [UIPasteboard.OptionsKey: Any] {
        [.expirationDate: now.addingTimeInterval(noteLifetime)]
    }

    /// Kept to this device as well as short-lived.
    static func tokenOptions(now: Date = Date()) -> [UIPasteboard.OptionsKey: Any] {
        [.localOnly: true, .expirationDate: now.addingTimeInterval(tokenLifetime)]
    }

    static func copyNote(_ text: String, to pasteboard: UIPasteboard = .general, now: Date = Date()) {
        pasteboard.setItems([[UTType.utf8PlainText.identifier: text]], options: noteOptions(now: now))
    }

    static func copyToken(_ token: String, to pasteboard: UIPasteboard = .general, now: Date = Date()) {
        pasteboard.setItems([[UTType.utf8PlainText.identifier: token]], options: tokenOptions(now: now))
    }
}
