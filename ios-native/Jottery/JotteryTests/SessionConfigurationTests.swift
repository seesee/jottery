import Foundation
import Testing

@testable import Jottery

/// Whether a response reaches the on-disk cache depends on the server's
/// headers. Jottery's sends no-store, but a proxy in front of a self-hosted one
/// can strip it, so the app's own sessions keep nothing (ios-09).
struct SessionConfigurationTests {

    @Test(arguments: ["sync", "events"])
    func nothingIsCachedAndNoCookiesAreKept(which: String) {
        let config = which == "sync" ? SyncClient.defaultConfiguration : SSEClient.defaultConfiguration

        #expect(config.urlCache == nil)
        #expect(config.httpCookieStorage == nil)
        #expect(!config.httpShouldSetCookies)
        #expect(config.httpCookieAcceptPolicy == .never)
        #expect([.reloadIgnoringLocalCacheData, .reloadIgnoringLocalAndRemoteCacheData].contains(config.requestCachePolicy))
    }

    @Test func theTimeoutsAreAsTheyWere() {
        #expect(SyncClient.defaultConfiguration.timeoutIntervalForRequest == 30)
        #expect(SyncClient.defaultConfiguration.timeoutIntervalForResource == 60)
        #expect(SSEClient.defaultConfiguration.timeoutIntervalForRequest == 45)
        #expect(SSEClient.defaultConfiguration.timeoutIntervalForResource == 0)
    }
}
