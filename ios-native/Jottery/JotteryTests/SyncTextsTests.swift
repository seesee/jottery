import Foundation
import Testing

@testable import Jottery

@Suite("What is said about a synced account")
struct SyncTextsTests {
    private static func table(_ language: String) -> [String: String] {
        Bundle.main.url(forResource: "Localizable", withExtension: "strings", subdirectory: nil, localization: language)
            .flatMap { NSDictionary(contentsOf: $0) as? [String: String] } ?? [:]
    }

    @Test func noScreenShowsANameFromTheCodeInsteadOfAText() {
        let prefix = "accountSync."
        let inCatalog = Set(Self.table("en-GB").keys.filter { $0.hasPrefix(prefix) })
        let asked = Set(AccountText.allCases.map(\.key))
        #expect(asked.subtracting(inCatalog).isEmpty, "these would be shown as they're written here")
        #expect(inCatalog.subtracting(asked).isEmpty, "these are in the catalog, and no screen can show them")
        #expect(AccountText.allCases.count > 200)
    }

    @Test(arguments: StopReason.allCases)
    func everyReasonToStopHasATextOfItsOwn(reason: StopReason) {
        #expect(reason.title.rawValue == "stop.\(reason.rawValue).title")
        #expect(reason.body.rawValue == "stop.\(reason.rawValue).body")
    }

    @Test func noTextIsWithoutAReasonThatShowsIt() {
        let ofReasons = Set(StopReason.allCases.flatMap { [$0.title, $0.body] })
        let others = AccountText.allCases.filter { $0.rawValue.hasPrefix("stop.") && !ofReasons.contains($0) }
        #expect(others == [.stopRestoredBefore])
    }

    @Test func aFileThatIsHeldBackForTheLineOrTheRoomIsntCalledBad() {
        func said(_ reason: String) -> AccountText {
            HeldBackItem(kind: "file", id: "f", token: "f", reason: reason, heldAt: "").text
        }
        #expect(said(HeldBackItem.connectionLost) == .healthHeldCutOff)
        #expect(said(HeldBackItem.overQuota) == .stopOverQuotaTitle)
        #expect(said(HeldBackItem.tooLarge) == .healthHeldTooLarge)
        #expect(said("modifiedAt") == .healthHeldValue)
    }

    /// What the code calls these things says nothing to a person.
    @Test(arguments: ["en-GB", "en-US"])
    func noTextUsesAWordFromTheCode(language: String) {
        let words = /\b(sealed|generation|join(?:ing|ed|s)?|legacy|token|rev|vault's|blob|pending)\b/.ignoresCase()
        for (key, text) in Self.table(language) where key.hasPrefix("accountSync.") {
            #expect(text.firstMatch(of: words) == nil, "\(key): \(text)")
        }
    }

    @Test func numbersAndNamesGoWhereTheyBelong() {
        #expect(L.account(.moveReadOf, 3, 12).contains("3"))
        #expect(L.account(.moveReadOf, 3, 12).contains("12"))
        #expect(L.account(.moveProgress, 25).contains("25"))
        #expect(!L.account(.moveProgress, 25).contains("%%"))
        #expect(L.account(.elsewhereBody, "Ada's phone").contains("Ada's phone"))
    }

    @Test func aDevicesNameCantTurnTheTextAroundIt() {
        #expect(SyncValidation.displayName(" A\u{202E}b\u{200F}c\n\u{2028}d ") == "Abcd")
        #expect(SyncValidation.displayName(String(repeating: "x", count: 500))?.count == 80)
        #expect(SyncValidation.displayName("\u{200E}\u{0}") == nil)
        #expect(SyncValidation.displayName("👩‍🚀") == "👩‍🚀")
    }
}
