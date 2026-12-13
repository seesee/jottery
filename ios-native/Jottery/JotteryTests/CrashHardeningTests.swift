import CoreGraphics
import Foundation
import Testing

@testable import Jottery

/// Input from outside the app that used to be able to stop it: a number that
/// isn't one, or more than there's memory for.
@MainActor
struct CrashHardeningTests {

    // MARK: - How long the server says to wait

    @Test func aWaitThatIsntANumberFallsBackToAMinute() {
        #expect(SyncClient.retryWait(header: "nan", body: nil) == 60)
        #expect(SyncClient.retryWait(header: "soon", body: nil) == 60)
        #expect(SyncClient.retryWait(header: nil, body: nil) == 60)
    }

    @Test func aWaitIsKeptBetweenASecondAndAnHour() {
        #expect(SyncClient.retryWait(header: "inf", body: nil) == 3600)
        #expect(SyncClient.retryWait(header: "-inf", body: nil) == 1)
        #expect(SyncClient.retryWait(header: "1e300", body: nil) == 3600)
        #expect(SyncClient.retryWait(header: "0", body: nil) == 1)
        #expect(SyncClient.retryWait(header: "30", body: nil) == 30)
        #expect(SyncClient.retryWait(header: nil, body: 120) == 120)
        #expect(SyncClient.retryWait(header: "nan", body: 120) == 120)
    }

    /// Turning a wait into whole seconds for a message: `Int(_:)` stops the app
    /// on a value that isn't finite.
    @Test func anyWaitCanBeShownAsWholeSeconds() {
        #expect(SyncClientError.wholeSeconds(.nan) == 60)
        #expect(SyncClientError.wholeSeconds(.infinity) == 3600)
        #expect(SyncClientError.wholeSeconds(-.infinity) == 1)
        #expect(SyncClientError.wholeSeconds(1e300) == 3600)
        #expect(SyncClientError.wholeSeconds(1.2) == 2)
        #expect(SyncClientError.rateLimited(retryAfter: .nan).errorDescription != nil)
        #expect(SyncClientError.serverBusy(retryAfter: .infinity).errorDescription != nil)
    }

    // MARK: - Counting up

    @Test func oneMoreThanTheMostThereIsStaysPut() {
        #expect(Int.max.oneMoreOrMost == Int.max)
        #expect(41.oneMoreOrMost == 42)
    }

    // MARK: - Pasted pictures

    /// Turning a picture into a PNG holds all of it in memory at once.
    @Test func aPictureTooBigToHoldIsntReencoded() {
        #expect(PasteboardService.canReencode(pixels: CGSize(width: 4000, height: 3000)))
        #expect(PasteboardService.canReencode(pixels: CGSize(width: 20000, height: 20000)) == false)
        #expect(PasteboardService.canReencode(pixels: CGSize(width: CGFloat.infinity, height: 10)) == false)
        #expect(PasteboardService.canReencode(pixels: CGSize(width: CGFloat.nan, height: 10)) == false)
    }

    // MARK: - Import errors

    /// The same message twice is two rows: a list keyed by the message itself
    /// has two rows with one identity.
    @Test func repeatedImportErrorsAreSeparateRows() {
        let rows = ImportErrorRow.rows(["Bad note", "Bad note", "Other"])
        #expect(rows.map(\.message) == ["Bad note", "Bad note", "Other"])
        #expect(Set(rows.map(\.id)).count == 3)
    }
}
