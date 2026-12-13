import CoreGraphics
import SwiftUI
import Testing

@testable import Jottery

/// On a wide screen the note list sits beside the note. This is the rule for how
/// wide: a quarter of the space, within limits, or up to the fold when the
/// device is partly folded.
struct PaneLayoutTests {

    /// iPhone Duo's fold with the device held like a book, as the device reports it.
    private let duoFold = CGRect(x: 455.5, y: 0, width: 40, height: 669)

    @Test(arguments: [
        (867.0, 240.0),   // iPhone Duo held like a book, beside its vertical bar
        (669.0, 240.0),   // iPhone Duo held upright
        (1194.0, 298.5),  // an 11-inch iPad in landscape
        (1366.0, 341.5),  // a 13-inch iPad in landscape
        (2000.0, 360.0)
    ])
    func aQuarterOfTheWidthWithinLimits(width: Double, expected: Double) {
        let got: CGFloat = PaneLayout.listWidth(containerWidth: CGFloat(width), activeFold: nil)
        #expect(got == CGFloat(expected))
    }

    @Test func partlyFoldedTheDividerGoesOnTheFold() {
        #expect(PaneLayout.listWidth(containerWidth: 867, activeFold: duoFold) == 476)
    }

    @Test func aFoldLeavingJustEnoughEitherSideIsUsed() {
        let fold = CGRect(x: 240, y: 0, width: 40, height: 600)
        #expect(PaneLayout.listWidth(containerWidth: 500, activeFold: fold) == 260)
    }

    @Test func aFoldLeavingTooLittleRoomIsIgnored() {
        let fold = CGRect(x: 180, y: 0, width: 40, height: 600)
        #expect(PaneLayout.listWidth(containerWidth: 400, activeFold: fold) == 240)
    }

    // MARK: - A width the user has dragged to

    @Test func aDraggedWidthIsKept() {
        #expect(PaneLayout.listWidth(containerWidth: 867, activeFold: nil, preferred: 400) == 400)
    }

    @Test func itCantGoNarrowerThanTheUsualWidth() {
        #expect(PaneLayout.listWidth(containerWidth: 867, activeFold: nil, preferred: 100) == 240)
        #expect(PaneLayout.listWidth(containerWidth: 1194, activeFold: nil, preferred: 280) == 298.5)
    }

    @Test func itLeavesTheNoteRoom() {
        #expect(PaneLayout.listWidth(containerWidth: 867, activeFold: nil, preferred: 800) == 547)
    }

    /// A width dragged to on a wider screen, met again where it can't fit.
    @Test func whereTheNoteCantHaveItsRoomTheUsualWidthStands() {
        #expect(PaneLayout.listWidth(containerWidth: 500, activeFold: nil, preferred: 450) == 240)
    }

    @Test func partlyFoldedTheFoldStillWins() {
        #expect(PaneLayout.listWidth(containerWidth: 867, activeFold: duoFold, preferred: 300) == 476)
    }

    @Test func thereIsOneRememberedWidthForEachWayOfHoldingTheScreen() {
        #expect(PaneLayout.widthKey(for: CGSize(width: 867, height: 635)) == "listPaneWidth.wide")
        #expect(PaneLayout.widthKey(for: CGSize(width: 669, height: 835)) == "listPaneWidth.tall")
    }

    /// Hidden while held one way doesn't mean hidden the other.
    @Test func whetherTheListIsHiddenIsRememberedForEachWayOfHoldingTheScreenToo() {
        #expect(PaneLayout.hiddenKey(for: CGSize(width: 867, height: 635)) == "listPaneHidden.wide")
        #expect(PaneLayout.hiddenKey(for: CGSize(width: 669, height: 835)) == "listPaneHidden.tall")
    }

    /// The keyboard takes the bottom of the screen as safe area. Held upright
    /// with it up, what's left is wider than tall, and is still upright.
    @Test func theKeyboardDoesntTurnTheScreenOnItsSide() {
        let leftAboveKeyboard = CGSize(width: 669, height: 480)
        let keyboard = EdgeInsets(top: 116, leading: 0, bottom: 355, trailing: 0)
        let whole = PaneLayout.wholeSize(leftAboveKeyboard, safeArea: keyboard)
        #expect(whole == CGSize(width: 669, height: 951))
        #expect(PaneLayout.isWide(whole) == false)
    }

    @Test func heldLikeABookItIsWideWithOrWithoutTheKeyboard() {
        let bar = EdgeInsets(top: 0, leading: 0, bottom: 34, trailing: 84)
        #expect(PaneLayout.isWide(PaneLayout.wholeSize(CGSize(width: 867, height: 635), safeArea: bar)))
        let keyboard = EdgeInsets(top: 0, leading: 0, bottom: 380, trailing: 84)
        #expect(PaneLayout.isWide(PaneLayout.wholeSize(CGSize(width: 867, height: 289), safeArea: keyboard)))
    }
}
