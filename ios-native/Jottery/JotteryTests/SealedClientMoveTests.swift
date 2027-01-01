import Foundation
import os
import Testing

@testable import Jottery

/// The requests of a move, and what of a server's answers to them is believed.
struct SealedClientMoveTests {
    private func error(_ work: () async throws -> some Any) async -> SealedSyncError? {
        do { _ = try await work() } catch { return error as? SealedSyncError }
        return nil
    }

    private static let commit = MoveCommit(
        moveId: "m", keyId: "k", wrappedKey: "w", keyUpdatedAt: nil, items: 1, blobs: 2, readUpTo: "r",
        leftBehind: .init(items: [.init(kind: "note", id: "n")], blobs: ["f"])
    )
    private static let rev = "AAAAAAAAAAAAAAAAAAAAAA"

    struct Lie: Sendable, CustomTestStringConvertible {
        let testDescription: String
        let status: Int, body: String
        let ask: @Sendable (SealedClient) async throws -> Void

        init(_ name: String, _ status: Int, _ body: String, _ ask: @escaping @Sendable (SealedClient) async throws -> Void) {
            (testDescription, self.status, self.body, self.ask) = (name, status, body, ask)
        }
    }

    private static let start: @Sendable (SealedClient) async throws -> Void = { _ = try await $0.startMove(takeOver: false) }
    private static let list: @Sendable (SealedClient) async throws -> Void = { _ = try await $0.listMove(after: "before") }
    private static let old: @Sendable (SealedClient) async throws -> Void = { _ = try await $0.oldPage(cursor: "before", knownFiles: []) }

    private static func page(_ lists: String, _ rest: String = #""nextCursor":"n","hasMore":false"#) -> String {
        "{\(lists)\(rest)}"
    }
    private static let empty = #""notes":[],"versions":[],"savedSearches":[],"deletions":[],"#

    /// Followed, each of these would have the move seal for a generation that no device can read, go round for
    /// ever, or switch to a copy that the server doesn't have.
    @Test(arguments: [
        Lie("a move without a name", 201, #"{"moveId":"","generation":2}"#, start),
        Lie("a generation of none", 201, #"{"moveId":"m","generation":0}"#, start),
        Lie("a generation that no client can hold", 201, #"{"moveId":"m","generation":9007199254740992}"#, start),
        Lie("a start that is a success of another kind", 200, #"{"moveId":"m","generation":2}"#, start),
        Lie("a list that says nothing of its move", 200, #"{"items":[],"blobs":[],"after":null}"#, list),
        Lie("a page of the list that leads to itself", 200,
            #"{"moveId":"m","generation":2,"items":[],"blobs":["f"],"after":"before"}"#, list),
        Lie("an empty page of the list with another after it", 200, #"{"moveId":"m","generation":2,"items":[],"blobs":[],"after":"n"}"#, list),
        Lie("an item in the list without a revision", 200,
            #"{"moveId":"m","generation":2,"items":[{"kind":"note","id":"n","rev":"x"}],"blobs":[],"after":null}"#, list),
        Lie("items taken with more than a 204", 200, "{}") {
            _ = try await $0.putMoveItems([WireItem().sealed], moveId: "m") { _ in Issue.record("it's taken") }
        },
        Lie("a file taken with a 204", 204, "") { try await $0.putMoveFile(id: "f", moveId: "m", sealed: Data(count: 29)) },
        Lie("a commit that names no generation", 200, #"{"keyUpdatedAt":"t"}"#) { _ = try await $0.commitMove(commit) },
        Lie("an end that is a success of another kind", 200, "{}") { try await $0.endMove(moveId: "m") },
        Lie("a wrapped key without its time", 200, #"{"blob":"b","kdfVersion":1,"kdfIterations":1000000}"#) { _ = try await $0.oldWrappedKey() },
        Lie("an old page without its deletions", 200, #"{"notes":[],"versions":[],"savedSearches":[],"nextCursor":"n","hasMore":false}"#, old),
        Lie("an old page that leads to itself", 200, page(empty, #""nextCursor":"before","hasMore":true"#), old),
        Lie("an old page without a cursor", 200, page(empty, #""nextCursor":"","hasMore":false"#), old),
        Lie("an old file that is no base64", 200, #"{"id":"f","data":"%"}"#) { _ = try await $0.oldFile(id: "f") },
    ])
    func whatMakesNoSenseIsNotFollowed(_ lie: Lie) async {
        let client = ScriptedServer(.status(lie.status, lie.body)).client()
        #expect(await error { try await lie.ask(client) } == .unreadableReply)
    }

    @Test func whatIsNotThereIsNoError() async throws {
        let client = ScriptedServer(.status(404)).client()
        #expect(try await client.listMove() == nil)
        #expect(try await client.oldWrappedKey() == nil)
        #expect(try await client.oldFile(id: "f") == nil)
        #expect(try await client.sealedFile(id: "f") == nil)
    }

    /// A server of version 1 tells this client from older ones by the header, and would answer others in their way.
    @Test func theOldRoutesAreAskedAsOneThatKnowsTheNewFormat() async throws {
        let server = ScriptedServer(.status(200, Self.page(Self.empty)))
        _ = try await server.client().oldPage(cursor: "", knownFiles: ["f"])
        let request = try #require(server.requests.first)
        #expect(request.path == "/v1/sync/pull" && request.headers["Jottery-Format"] == "2")
        #expect(try request.json() == [
            "cursor": .string(""), "limit": .integer(100), "knownNoteIds": .array([]), "knownAttachmentIds": .array([.string("f")]),
        ])
    }

    /// Of a hundred notes each can be large, and the phone has to hold the page.
    @Test func aPageThatIsTooLargeIsAskedForInSmallerOnes() async throws {
        let server = ScriptedServer { request, _ in
            guard case .integer(let limit)? = try? request.json()["limit"] else { return .status(400) }
            return .status(200, limit > 10 ? String(repeating: " ", count: 65 * 1024 * 1024) : Self.page(Self.empty))
        }
        _ = try await server.client().oldPage(cursor: "", knownFiles: [])
        #expect(server.requests.count == 3)
    }

    /// Where the key has no time, leaving it out would be a fault, and no commit would ever go through.
    @Test func aCommitSaysThatThereWasNoKey() async throws {
        let server = ScriptedServer(.status(200, #"{"generation":4,"keyUpdatedAt":"t"}"#))
        #expect(try await server.client().commitMove(Self.commit) == 4)
        #expect(try server.requests.first?.json() == [
            "moveId": .string("m"), "keyId": .string("k"), "wrappedKey": .string("w"), "keyUpdatedAt": .null, "items": .integer(1),
            "blobs": .integer(2), "readUpTo": .string("r"),
            "leftBehind": .object(["items": .array([.object(["kind": .string("note"), "id": .string("n")])]), "blobs": .array([.string("f")])]),
        ])
    }

    /// One item that is refused mustn't take the others with it, nor be taken for sent.
    @Test(arguments: [(413, PushResult.Refusal.tooLarge), (400, .badRequest)])
    func anItemThatIsRefusedIsFound(_ status: Int, _ reason: PushResult.Refusal) async throws {
        let items = (0..<9).map { _ in WireItem() }
        let bad = items[4].id
        let server = ScriptedServer { request, _ in .status(request.moved.contains { $0.id == bad } ? status : 204) }
        let taken = OSAllocatedUnfairLock(initialState: [String]())
        let refused = try await server.client().putMoveItems(items.map(\.sealed), moveId: "m") { some in
            taken.withLock { $0 += some.map(\.id) }
        }
        #expect(refused.map(\.item.id) == [bad] && refused.map(\.reason) == [reason])
        #expect(taken.withLock { $0 } == items.map(\.id).filter { $0 != bad })
    }

    /// What a refusal names is never printed, but it's all read.
    @Test func whatIsAbsentCanBeLongerThanOtherRefusals() async throws {
        let ids = (0..<1000).map { "\($0)-".padding(toLength: 190, withPad: "x", startingAt: 0) }
        let names = ids.map { #""\#($0)""# }.joined(separator: ",")
        let server = ScriptedServer(.status(409, #"{"code":"copy_incomplete","absent":{"items":[],"blobs":[\#(names)]}}"#))
        let refusal = await error { try await server.client().commitMove(Self.commit) }
        #expect(refusal == .copyIncomplete(AbsentNames(items: [], files: ids)))
        #expect(!"\(String(describing: refusal)) \(String(reflecting: refusal))".contains("999-"))
    }
}
