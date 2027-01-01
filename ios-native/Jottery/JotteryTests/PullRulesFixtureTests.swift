import Foundation
import Testing

@testable import Jottery

/// docs/sync-rules-fixture.json, which every client runs: what one does with a
/// pulled item the others must do too.
enum PullRulesFixture {
    struct File: Decodable {
        let cases, casesWhileJoining: [Case]
        /// What both sides of `casesOfSameNote` and `casesOfOpenConflict` are, but for what each says.
        let sameNote: [String: JSONValue]
        let casesOfSameNote: [SameNote]
        let casesOfOpenConflict: [OpenConflict]
    }

    struct Case: Decodable, Sendable, CustomTestStringConvertible {
        let name: String
        let local: LocalItem
        let remote: RemoteItem
        let action: PullAction
        var testDescription: String { name }
    }

    /// What becomes of a conflict as the server's item comes under the token that this device's side has.
    struct OpenConflict: Decodable, Sendable, CustomTestStringConvertible, TwoNotes {
        let name: String
        let local: LocalItem
        let otherSide: String
        let remote: RemoteItem
        let differs: [String: [JSONValue]]
        let isOver: Bool
        var testDescription: String { name }
    }

    /// The one exception to row 19.
    struct SameNote: Decodable, Sendable, CustomTestStringConvertible, TwoNotes {
        let name: String
        let local: LocalItem
        let remote: RemoteItem
        let differs: [String: [JSONValue]]
        let action: PullAction
        var testDescription: String { name }
    }

    /// Throws if the fixture can't be read, or holds a state or action unknown
    /// here.
    static func load() throws -> File {
        // Up from this file to the repository root, which the simulator can read.
        let root = URL(fileURLWithPath: #filePath)
            .deletingLastPathComponent().deletingLastPathComponent()
            .deletingLastPathComponent().deletingLastPathComponent()
        let url = root.appendingPathComponent("docs/sync-rules-fixture.json")
        return try JSONDecoder().decode(File.self, from: Data(contentsOf: url))
    }

    /// Test arguments can't throw, so a fixture that doesn't load gives none
    /// here; `theFixtureLoads` says why.
    static let cases: [Case] = (try? load())?.cases ?? []
    static let whileJoining: [Case] = (try? load())?.casesWhileJoining ?? []
    static let sameNote: [SameNote] = (try? load())?.casesOfSameNote ?? []
    static let openConflict: [OpenConflict] = (try? load())?.casesOfOpenConflict ?? []
}

/// A case with a note on either side.
protocol TwoNotes {
    var local: LocalItem { get }
    var remote: RemoteItem { get }
    /// Each with what this device has, and then what the server has. Null is none.
    var differs: [String: [JSONValue]] { get }
}

extension TwoNotes {
    /// Both as this client reads them.
    func bodies() throws -> (own: NoteBody, theirs: NoteBody) {
        let (note, keys) = (try PullRulesFixture.load().sameNote, ChangeVault.syncKeys)
        func body(_ side: Int, _ chain: [String]) throws -> NoteBody {
            let tokens = chain.map(SealedDevice.hash)
            var fields = note.merging(differs.mapValues { $0[side] }) { $1 }
            fields["contentHash"] = .string(tokens[0])
            fields["parentHash"] = tokens.dropFirst().first.map(JSONValue.string) ?? .null
            fields["hashChain"] = .array(tokens.map(JSONValue.string))
            guard case .string(let id)? = note["id"] else { throw CocoaError(.coderInvalidValue) }
            let item = BodyItem(kind: .note, id: id, rev: try keys.revisionId(.note, id: id, token: tokens[0]))
            guard case .note(let body) = try SealedBody.read(item, JSONEncoder().encode(JSONValue.object(fields)), keys: keys) else {
                throw CocoaError(.coderInvalidValue)
            }
            return body
        }
        return (try body(0, local.chain), try body(1, remote.chain))
    }
}

@Suite struct PullRulesFixtureTests {
    @Test(arguments: PullRulesFixture.cases)
    func decidesAsTheFixtureDoes(_ item: PullRulesFixture.Case) {
        #expect(PullRules.decide(local: item.local, remote: item.remote) == item.action)
    }

    @Test("A device that joins decides otherwise than the other clients", arguments: PullRulesFixture.whileJoining)
    func decidesAsTheFixtureDoesWhileJoining(_ item: PullRulesFixture.Case) {
        #expect(PullRules.decide(local: item.local, remote: item.remote, isJoining: true) == item.action)
    }

    /// Everything but row 15.
    @Test func joiningChangesNothingElse() {
        for item in PullRulesFixture.cases where !item.name.hasPrefix("row 15: ") {
            #expect(PullRules.decide(local: item.local, remote: item.remote, isJoining: true) == item.action, "\(item.name)")
        }
    }

    /// Fails with the read or decoding error itself. An empty list would pass by itself.
    @Test func theFixtureLoads() throws {
        let file = try PullRulesFixture.load()
        #expect(!file.casesWhileJoining.isEmpty)
        #expect(Set(file.casesOfOpenConflict.map(\.isOver)) == [true, false])
        #expect(Set(file.casesOfSameNote.map(\.action)) == [.take, .conflict])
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
