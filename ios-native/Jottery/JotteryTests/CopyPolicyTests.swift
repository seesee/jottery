import Foundation
import Testing
import UIKit

@testable import Jottery

/// A copied note is decrypted text on the system pasteboard. It used to stay
/// there until something else was copied (ios-08).
@MainActor
struct CopyPolicyTests {

    private let now = Date(timeIntervalSince1970: 1_800_000_000)

    @Test func aCopiedNoteLeavesThePasteboardAfterTenMinutes() throws {
        let options = CopyPolicy.noteOptions(now: now)

        let expiry = try #require(options[.expirationDate] as? Date)
        #expect(expiry == now.addingTimeInterval(600))
    }

    /// Copy on the phone, paste on the Mac: left working on purpose.
    @Test func aCopiedNoteCanStillGoToTheUsersOtherDevices() {
        #expect(CopyPolicy.noteOptions(now: now)[.localOnly] == nil)
    }

    @Test func aCopiedNoteIsStillThereToPaste() {
        let pasteboard = UIPasteboard.withUniqueName()

        CopyPolicy.copyNote("line one\nline two — ünïcode", to: pasteboard, now: Date())

        #expect(pasteboard.string == "line one\nline two — ünïcode")
    }

    @Test func theInboxTokenStaysOnThisDeviceForAMinute() throws {
        let options = CopyPolicy.tokenOptions(now: now)

        #expect(options[.localOnly] as? Bool == true)
        #expect(try #require(options[.expirationDate] as? Date) == now.addingTimeInterval(60))
    }

    @Test func theInboxTokenIsStillThereToPaste() {
        let pasteboard = UIPasteboard.withUniqueName()

        CopyPolicy.copyToken("jti_token", to: pasteboard, now: Date())

        #expect(pasteboard.string == "jti_token")
    }
}
