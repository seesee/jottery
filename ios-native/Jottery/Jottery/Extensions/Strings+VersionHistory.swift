import Foundation

extension L {

    // MARK: - What an old version shows (the web's `versionHistory.*`, word for word)

    static var versionShowAs: String { String(localized: "versionHistory.showAs") }
    static var versionPreview: String { String(localized: "versionHistory.preview") }
    static var versionText: String { String(localized: "versionHistory.text") }

    static var versionNoPages: String { String(localized: "versionHistory.noPages") }
    static func versionPagesChanged(_ count: Int) -> String { String(localized: "versionHistory.pagesChanged \(count)") }
    static func versionPagesRemoved(_ count: Int) -> String { String(localized: "versionHistory.pagesRemoved \(count)") }
    /// Both, as each number needs its own form.
    static func versionPagesChanged(_ changed: Int, removed: Int) -> String {
        versionPagesChanged(changed) + String(localized: "versionHistory.pagesAlsoRemoved \(removed)")
    }
    static var versionChanged: String { String(localized: "versionHistory.changed") }
    static var versionPageChanged: String { String(localized: "versionHistory.changedInVersion") }

    static var versionFetching: String { String(localized: "versionHistory.fetching") }
    static var versionUnreachable: String { String(localized: "versionHistory.unreachable") }
    static var versionNeverUploaded: String { String(localized: "versionHistory.neverUploaded") }
    /// Ends in a colon: the reason follows.
    static func versionPicturesMissing(_ count: Int) -> String {
        String(localized: "versionHistory.picturesMissing \(count)")
    }

    static var versionReasonSynced: String { String(localized: "versionHistory.reason.synced") }
    static var versionReasonSaved: String { String(localized: "versionHistory.reason.saved") }
    static var versionReasonDrawingChange: String { String(localized: "versionHistory.reason.beforeDrawingChange") }
    static var versionReasonOverwrite: String { String(localized: "versionHistory.reason.beforeOverwrite") }
    static var versionReasonRestore: String { String(localized: "versionHistory.reason.beforeRestore") }
    static var versionReasonConflict: String { String(localized: "versionHistory.reason.afterConflict") }

    /// Only here: the web shows an empty version as an empty box.
    static var versionEmpty: String { String(localized: "versionHistory.emptyVersion") }
}
