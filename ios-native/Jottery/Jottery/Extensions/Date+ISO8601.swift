import Foundation
import UIKit

extension RelativeDateTimeFormatter {
    /// Shared formatter — creating `RelativeDateTimeFormatter` is expensive
    /// on first use (ICU locale data loading). A shared instance avoids
    /// per-row allocation in note lists and amortises the cold-start cost.
    nonisolated(unsafe) static let shared: RelativeDateTimeFormatter = {
        let formatter = RelativeDateTimeFormatter()
        formatter.unitsStyle = .short
        return formatter
    }()
}

extension ISO8601DateFormatter {
    /// Shared formatter matching Jottery's ISO 8601 format with timezone.
    nonisolated(unsafe) static let jottery: ISO8601DateFormatter = {
        let formatter = ISO8601DateFormatter()
        formatter.formatOptions = [.withInternetDateTime, .withFractionalSeconds]
        return formatter
    }()
}

extension Date {
    /// Format as ISO 8601 string with timezone.
    var iso8601: String {
        ISO8601DateFormatter.jottery.string(from: self)
    }

    /// Parse an ISO 8601 string.
    init?(iso8601 string: String) {
        // Try with fractional seconds first
        if let date = ISO8601DateFormatter.jottery.date(from: string) {
            self = date
            return
        }
        // Fall back to without fractional seconds
        let plain = ISO8601DateFormatter()
        plain.formatOptions = [.withInternetDateTime]
        if let date = plain.date(from: string) {
            self = date
            return
        }
        return nil
    }

    /// Whether one timestamp is later than another, compared as instants:
    /// different devices don't format them alike.
    static func isLater(_ first: String, than second: String) -> Bool {
        guard let firstDate = Date(iso8601: first), let secondDate = Date(iso8601: second) else {
            return first > second
        }
        return firstDate > secondDate
    }

    /// The date for a note that is to come back after it was deleted for good at
    /// `deletedAt`: now, or just after that if this device's clock is behind it.
    /// The server takes back only a note modified later than its deletion.
    ///
    /// It's never over a day ahead of this device's clock. The time comes from the
    /// server, and one that made it up could otherwise date the note so far ahead
    /// that no honest server would take it.
    static func toOutlast(_ deletedAt: String?) -> String {
        let now = Date()
        // Two milliseconds, as writing a date out can lose a fraction of one.
        let earliest = deletedAt.flatMap { Date(iso8601: $0) }?.addingTimeInterval(0.002)
        return min(max(earliest ?? now, now), now.addingTimeInterval(24 * 60 * 60)).iso8601
    }

    /// Relative time description (e.g. "2 hours ago", "Yesterday").
    var relativeDescription: String {
        RelativeDateTimeFormatter.shared.localizedString(for: self, relativeTo: Date())
    }

    /// Pre-warm expensive subsystems so the first search-bar tap feels instant.
    /// Call once after unlock on the main thread — the heavy work (ICU locale
    /// loading, keyboard framework init) is done before the user interacts.
    @MainActor static func warmUpForSearch() {
        // 1. Trigger RelativeDateTimeFormatter ICU locale loading
        _ = RelativeDateTimeFormatter.shared.localizedString(for: Date(), relativeTo: Date())

        // 2. Pre-warm the iOS keyboard subsystem.
        //    When the user unlocks via Face ID the keyboard has never been loaded
        //    in this process. Briefly making a hidden field first responder forces
        //    the system to initialise the input stack without showing the keyboard.
        guard let scene = UIApplication.shared.connectedScenes.first as? UIWindowScene,
              let window = scene.windows.first else { return }
        let field = UITextField(frame: CGRect(x: -1, y: -1, width: 1, height: 1))
        field.autocorrectionType = .no
        window.addSubview(field)
        field.becomeFirstResponder()
        field.resignFirstResponder()
        field.removeFromSuperview()
    }
}
