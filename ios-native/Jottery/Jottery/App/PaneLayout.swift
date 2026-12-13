import CoreGraphics

/// How wide the note list is when it sits beside the open note, on any screen
/// wide enough for both: iPhone Duo's inner display, and iPad.
///
/// A quarter of the space, within limits. With iPhone Duo partly folded, like a
/// book, the divider goes on the fold instead, so that neither pane spans it
/// (see `FoldLayout`).
enum PaneLayout {

    /// Narrower than this, a note's title and preview stop being readable.
    static let minimumListWidth: CGFloat = FoldLayout.minimumListWidth
    /// Wider than this, the list takes room the note makes better use of.
    static let maximumListWidth: CGFloat = 360
    static let listShare: CGFloat = 0.25

    /// `activeFold` is a fold running top to bottom while the device is partly
    /// folded, in the container's coordinates.
    static func listWidth(containerWidth: CGFloat, activeFold: CGRect?) -> CGFloat {
        if let activeFold, let onFold = FoldLayout.listWidth(fold: activeFold, containerWidth: containerWidth) {
            return onFold
        }
        return min(max(containerWidth * listShare, minimumListWidth), maximumListWidth)
    }
}
