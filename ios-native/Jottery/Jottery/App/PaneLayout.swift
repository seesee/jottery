import SwiftUI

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

    /// The least the note is left with, however far the divider is dragged.
    static let minimumNoteWidth: CGFloat = 320

    /// `activeFold` is a fold running top to bottom while the device is partly
    /// folded, in the container's coordinates. `preferred` is a width the user
    /// dragged the divider to: never narrower than the usual width, and never so
    /// wide that the note is squeezed.
    static func listWidth(containerWidth: CGFloat, activeFold: CGRect?, preferred: CGFloat? = nil) -> CGFloat {
        if let activeFold, let onFold = FoldLayout.listWidth(fold: activeFold, containerWidth: containerWidth) {
            return onFold
        }
        let usual = min(max(containerWidth * listShare, minimumListWidth), maximumListWidth)
        guard let preferred else { return usual }
        let widest = max(containerWidth - minimumNoteWidth, usual)
        return min(max(preferred, usual), widest)
    }

    /// Where the dragged width is remembered. A screen held upright and one held
    /// on its side each keep their own, going by the shape of the space, which is
    /// what the width has to fit.
    static func widthKey(for size: CGSize) -> String {
        isWide(size) ? "listPaneWidth.wide" : "listPaneWidth.tall"
    }

    /// Where it's remembered that the list was hidden, likewise one for each.
    static func hiddenKey(for size: CGSize) -> String {
        isWide(size) ? "listPaneHidden.wide" : "listPaneHidden.tall"
    }

    /// The space a view has with its safe area put back. The keyboard is safe
    /// area, and with it up a screen held upright leaves a space wider than tall:
    /// which way the screen is held has to be judged without it.
    static func wholeSize(_ size: CGSize, safeArea: EdgeInsets) -> CGSize {
        CGSize(
            width: size.width + safeArea.leading + safeArea.trailing,
            height: size.height + safeArea.top + safeArea.bottom
        )
    }

    /// Of a whole size (`wholeSize`), not what the keyboard has left.
    static func isWide(_ size: CGSize) -> Bool {
        size.width > size.height
    }
}
