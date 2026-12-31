import Foundation
import Testing

@testable import Jottery

/// docs/sealed-join-fixture.json, run by web and the TUI too. If two devices make another token
/// for the same old note, every note is in a conflict; and a wrong answer on an old deletion
/// loses one.
enum SealedJoinFixture {
    struct File: Decodable {
        let syncKey: Data
        let newToken: String
        let tokens: [TokenCase]
        let items: [ItemCase]
        let deletions: [DeletionCase]
        let situations: [SituationCase]
    }

    struct TokenCase: Decodable, Sendable, CustomTestStringConvertible {
        struct Item: Decodable, Sendable {
            let kind: BodyItem.Kind
            let id, date: String
            let contentHash: String?
        }

        let name: String
        let item: Item
        let token: String?
        var testDescription: String { name }
    }

    struct ItemCase: Decodable, Sendable, CustomTestStringConvertible {
        struct Item: Decodable, Sendable {
            let kind: BodyItem.Kind
            let id, date: String
            let contentHash, parentHash, acceptedToken: String?
            let hashChain: [String]?
            let unsent, onlyBinned, deletedElsewhere: Bool
        }

        struct Prepared: Decodable, Sendable {
            let contentHash: String
            let parentHash: String?
            let hashChain: [String]
        }

        let name: String
        let item: Item
        let prepared: Prepared?
        let notBrought: SealedJoinRules.AfterPull
        var testDescription: String { name }
    }

    struct DeletionCase: Decodable, Sendable, CustomTestStringConvertible {
        struct Deletion: Decodable, Sendable {
            let kind: BodyItem.Kind
            let id, deletedAt: String
        }

        struct Server: Decodable, Sendable {
            enum State: String, Decodable { case live, gone, unverified, absent }

            let state: State
            let modifiedAt: String?
            let chain: [String]?
        }

        enum Outcome: String, Decodable { case send, drop }

        let name: String
        let deletion: Deletion
        let server: Server
        let outcome: Outcome
        let chain: [String]?
        var testDescription: String { name }
    }

    struct SituationCase: Decodable, Sendable, CustomTestStringConvertible {
        let name: String
        let vault: SealedVault?
        let device: SealedJoinRules.Device
        let situation: SealedJoinRules.Situation
        var testDescription: String { name }
    }

    static func load() throws -> File { try SealedFixtures.load(File.self, "sealed-join-fixture.json") }

    /// Test arguments can't throw, so a fixture that doesn't load gives none here;
    /// `theFixtureLoads` says why.
    static let file = try? load()

    static func keys() throws -> SyncKeys { try SyncKeys(syncKey: load().syncKey) }
}

@Suite struct SealedJoinFixtureTests {
    typealias Rules = SealedJoinRules

    @Test(arguments: SealedJoinFixture.file?.tokens ?? [])
    func makesTheTokenOfTheFixture(_ test: SealedJoinFixture.TokenCase) throws {
        let item = Rules.OldItem(kind: test.item.kind, id: test.item.id, date: test.item.date, contentHash: test.item.contentHash)
        #expect(try Rules.tokenBeforeJoining(item, keys: SealedJoinFixture.keys()) == test.token)
    }

    @Test(arguments: SealedJoinFixture.file?.items ?? [])
    func preparesAnItemAsTheFixtureDoes(_ test: SealedJoinFixture.ItemCase) throws {
        let item = test.item
        let prepared = try Rules.prepareToJoin(
            Rules.OldItem(kind: item.kind, id: item.id, date: item.date, contentHash: item.contentHash),
            chain: ChainItem(
                contentHash: item.contentHash, parentHash: item.parentHash, hashChain: item.hashChain, acceptedToken: item.acceptedToken
            ),
            unsent: item.unsent,
            newToken: SealedJoinFixture.load().newToken,
            keys: SealedJoinFixture.keys()
        )
        #expect(prepared == test.prepared.map {
            Revision(contentHash: $0.contentHash, parentHash: $0.parentHash, hashChain: $0.hashChain)
        })
    }

    @Test(arguments: SealedJoinFixture.file?.items ?? [])
    func uploadsAfterThePullAsTheFixtureDoes(_ test: SealedJoinFixture.ItemCase) {
        func decide(brought: Bool) -> Rules.AfterPull {
            Rules.afterFullPull(Rules.PulledOver(
                unsent: test.item.unsent, onlyBinned: test.item.onlyBinned, deletedElsewhere: test.item.deletedElsewhere, brought: brought
            ))
        }
        #expect(decide(brought: false) == test.notBrought)
        #expect(decide(brought: true) == .leave)
    }

    @Test(arguments: SealedJoinFixture.file?.deletions ?? [])
    func settlesAnOldDeletionAsTheFixtureDoes(_ test: SealedJoinFixture.DeletionCase) throws {
        let server: Rules.ServerItem = switch test.server.state {
        case .live: .live(modifiedAt: try #require(test.server.modifiedAt), chain: try #require(test.server.chain))
        case .gone: .gone
        case .unverified: .unverified
        case .absent: .absent
        }
        let settled = try Rules.settleOldDeletion(
            kind: test.deletion.kind, id: test.deletion.id, deletedAt: test.deletion.deletedAt, server: server, keys: SealedJoinFixture.keys()
        )
        switch test.outcome {
        case .send: #expect(settled == .send(chain: try #require(test.chain)))
        case .drop: #expect(settled == .drop)
        }
    }

    @Test(arguments: SealedJoinFixture.file?.situations ?? [])
    func findsTheSituationOfTheFixture(_ test: SealedJoinFixture.SituationCase) {
        #expect(Rules.situation(vault: test.vault, device: test.device) == test.situation)
    }

    /// Fails with the read or decoding error itself, or for an answer that no case expects.
    @Test func theFixtureLoads() throws {
        let file = try SealedJoinFixture.load()
        #expect(!file.tokens.isEmpty)
        #expect(Set(file.items.map(\.notBrought)) == Set(Rules.AfterPull.allCases))
        #expect(Set(file.deletions.map(\.outcome)) == [.send, .drop])
        #expect(Set(file.situations.map(\.situation)) == Set(Rules.Situation.allCases))
    }

    /// Decoding passes over a field that it doesn't know, which would then go untested, and
    /// takes a missing one for nil.
    @Test func theFixtureHasTheFieldsKnownHere() throws {
        let file = try JSONDecoder().decode(JSONValue.self, from: SealedFixtures.data("sealed-join-fixture.json"))
        #expect(SealedFixtures.names(file) == ["description", "syncKey", "newToken", "tokens", "items", "deletions", "situations"])

        func expect(_ section: String, _ fields: Set<String>, with parts: [String: Set<String>]) {
            for item in SealedFixtures.cases(section, in: file) {
                #expect(SealedFixtures.names(item).union(["chain"]) == fields.union(["name", "chain"]))
                for (part, fields) in parts {
                    guard let value = SealedFixtures.field(part, of: item), value != .null else { continue }
                    #expect(SealedFixtures.names(value) == fields)
                }
            }
        }
        expect("tokens", ["item", "token"], with: ["item": ["kind", "id", "date", "contentHash"]])
        expect("items", ["item", "prepared", "notBrought"], with: [
            "item": [
                "kind", "id", "date", "contentHash", "parentHash", "hashChain", "acceptedToken", "unsent", "onlyBinned", "deletedElsewhere",
            ],
            "prepared": ["contentHash", "parentHash", "hashChain"],
        ])
        expect("deletions", ["deletion", "server", "outcome"], with: ["deletion": ["kind", "id", "deletedAt"]])
        expect("situations", ["vault", "device", "situation"], with: [
            "vault": ["state", "generation", "keyId", "wrappedKey", "keyUpdatedAt", "move", "sealedSync"],
            "device": ["hasSynced", "generation", "keyId", "highestGeneration", "pendingKeyId"],
        ])
    }
}
