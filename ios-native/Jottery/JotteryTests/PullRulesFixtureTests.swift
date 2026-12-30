import Foundation
import Testing

@testable import Jottery

/// docs/sync-rules-fixture.json, which every client runs: what one does with a
/// pulled item the others must do too.
enum PullRulesFixture {
    struct File: Decodable {
        let cases: [Case]
    }

    struct Case: Decodable, Sendable, CustomTestStringConvertible {
        let name: String
        let local: LocalItem
        let remote: RemoteItem
        let action: PullAction
        var testDescription: String { name }
    }

    /// Throws if the fixture can't be read, or holds a state or action unknown
    /// here.
    static func load() throws -> [Case] {
        // Up from this file to the repository root, which the simulator can read.
        let root = URL(fileURLWithPath: #filePath)
            .deletingLastPathComponent().deletingLastPathComponent()
            .deletingLastPathComponent().deletingLastPathComponent()
        let url = root.appendingPathComponent("docs/sync-rules-fixture.json")
        return try JSONDecoder().decode(File.self, from: Data(contentsOf: url)).cases
    }

    /// Test arguments can't throw, so a fixture that doesn't load gives none
    /// here; `theFixtureLoads` says why.
    static let cases: [Case] = (try? load()) ?? []
}

@Suite struct PullRulesFixtureTests {
    @Test(arguments: PullRulesFixture.cases)
    func decidesAsTheFixtureDoes(_ item: PullRulesFixture.Case) {
        #expect(PullRules.decide(local: item.local, remote: item.remote) == item.action)
    }

    /// Fails with the read or decoding error itself.
    @Test func theFixtureLoads() throws {
        _ = try PullRulesFixture.load()
    }

    /// So that an empty or unreadable fixture can't pass.
    @Test(arguments: PullAction.allCases)
    func theFixtureHasACaseForEveryAction(_ action: PullAction) {
        #expect(PullRulesFixture.cases.contains { $0.action == action })
    }

    /// A field left out must not read as nil or false.
    @Test(arguments: ["token", "chain", "unsent", "onlyBinned", "deletedElsewhere"])
    func refusesALocalItemWithoutAField(_ field: String) throws {
        var item: [String: Any] = [
            "state": "live", "token": NSNull(), "chain": [String](),
            "unsent": false, "onlyBinned": false, "deletedElsewhere": false,
        ]
        let whole = try JSONSerialization.data(withJSONObject: item)
        #expect(throws: Never.self) { try JSONDecoder().decode(LocalItem.self, from: whole) }

        item[field] = nil
        let short = try JSONSerialization.data(withJSONObject: item)
        #expect(throws: DecodingError.self) { try JSONDecoder().decode(LocalItem.self, from: short) }
    }
}
