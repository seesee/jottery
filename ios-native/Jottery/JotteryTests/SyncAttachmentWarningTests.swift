import Foundation
import Testing

@testable import Jottery

/// Coverage for the server's attachmentWarnings push-response field. What the
/// client does about it is in SyncProtocolTests.
struct SyncAttachmentWarningTests {

    @Test func pushResponseDecodesWithWarnings() throws {
        let json = """
        {"accepted":[],"rejected":[],"attachmentWarnings":[{"noteId":"n1","attachmentIds":["a1","a2"]}]}
        """
        let response = try JSONDecoder().decode(SyncPushResponse.self, from: Data(json.utf8))
        let warnings = try #require(response.attachmentWarnings)
        #expect(warnings.count == 1)
        #expect(warnings[0].noteId == "n1")
        #expect(warnings[0].attachmentIds == ["a1", "a2"])
    }

    @Test func pushResponseDecodesWithoutWarnings() throws {
        let json = """
        {"accepted":[],"rejected":[]}
        """
        let response = try JSONDecoder().decode(SyncPushResponse.self, from: Data(json.utf8))
        #expect(response.attachmentWarnings == nil)
    }
}
