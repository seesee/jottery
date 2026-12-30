import Foundation
import Testing

@testable import Jottery

// What a server of version 2 answers (docs/sync-protocol.md, "How a push is judged" and what
// goes with it), as cases that run against any server: the fake one, and the real one if the
// environment says where it is. The web client has the same cases, under the same names.

/// Requests as they are, with nothing of the client in between.
struct TestDevice: Sendable {
    struct PushReply: Decodable {
        struct Accepted: Decodable { let kind, id, rev: String }
        struct Rejected: Decodable { let kind, id: String, head, ancestor: WireItem? }
        struct Skipped: Decodable { let kind, id: String }
        let accepted: [Accepted], rejected: [Rejected], skipped: [Skipped], missingBlobs: [String]
    }
    struct Page: Decodable {
        let items: [WireItem], nextCursor: String, hasMore: Bool, remaining, inboxCount: Int
    }
    struct Answer {
        let status: Int, body: Data
        var code: String? { (try? JSONDecoder().decode([String: String].self, from: body))?["code"] }
    }
    private struct Push: Encodable { let generation: Int, keyId: String, items: [WireItem] }
    private struct Pull: Encodable { let generation: Int, keyId, cursor: String, limit: Int? }

    let account: TestAccount
    private let session: URLSession

    init(_ account: TestAccount, _ configuration: URLSessionConfiguration = .ephemeral) {
        self.account = account
        session = URLSession(configuration: configuration)
    }

    func ask(_ method: String, _ path: String, _ body: Data? = nil) async throws -> Answer {
        var request = URLRequest(url: try #require(URL(string: "\(account.endpoint)/api/\(path)")))
        request.httpMethod = method
        request.setValue("Bearer \(account.apiKey)", forHTTPHeaderField: "Authorization")
        request.setValue(method == "PUT" ? "application/octet-stream" : "application/json", forHTTPHeaderField: "Content-Type")
        request.httpBody = body
        let (data, response) = try await session.data(for: request)
        return Answer(status: try #require(response as? HTTPURLResponse).statusCode, body: data)
    }

    func query(generation: Int? = nil, keyId: String? = nil) -> String {
        "generation=\(generation ?? account.generation)&keyId=\(keyId ?? account.keyId)"
    }

    func pushing(_ items: [WireItem], generation: Int? = nil, keyId: String? = nil) async throws -> Answer {
        try await ask("POST", "v2/sync/push", JSONEncoder().encode(Push(
            generation: generation ?? account.generation, keyId: keyId ?? account.keyId, items: items
        )))
    }

    private func decoded<Value: Decodable>(_ answer: Answer) throws -> Value {
        try #require(answer.status == 200)
        return try JSONDecoder().decode(Value.self, from: answer.body)
    }

    @discardableResult
    func push(_ items: WireItem...) async throws -> PushReply { try decoded(await pushing(items)) }

    func page(_ cursor: String = "", limit: Int? = nil) async throws -> Page {
        try decoded(await ask("POST", "v2/sync/pull", JSONEncoder().encode(Pull(
            generation: account.generation, keyId: account.keyId, cursor: cursor, limit: limit
        ))))
    }

    func all(limit: Int? = nil) async throws -> [WireItem] {
        var page = try await page(limit: limit)
        var items = page.items
        while page.hasMore {
            page = try await self.page(page.nextCursor, limit: limit)
            items += page.items
        }
        return items
    }

    func item(_ kind: String, _ id: String) async throws -> WireItem? {
        let answer = try await ask("GET", "v2/items/\(kind)/\(id)?\(query())")
        return answer.status == 404 ? nil : try decoded(answer)
    }

    func put(_ id: String, _ data: Data = Data(count: 29)) async throws -> Int {
        try await ask("PUT", "v2/blobs/\(id)?\(query())", data).status
    }

    func file(_ id: String) async throws -> Answer { try await ask("GET", "v2/blobs/\(id)?\(query())") }
}

struct AcceptanceCase: Sendable, CustomTestStringConvertible {
    let testDescription: String
    let run: @Sendable (TestDevice) async throws -> Void

    init(_ name: String, _ run: @escaping @Sendable (TestDevice) async throws -> Void) {
        (testDescription, self.run) = (name, run)
    }
}

private typealias Reply = TestDevice.PushReply

private func newId() -> String { UUID().uuidString.lowercased() }

private func version(of note: WireItem, id: String = newId(), rev: String? = nil, blobs: [String] = []) -> WireItem {
    WireItem(kind: "version", id: id, noteId: note.id, rev: rev ?? note.rev, blobs: blobs)
}

/// The same item after a change.
private func next(_ item: WireItem, gone: Bool = false, ancestors: [String]? = nil) -> WireItem {
    var changed = item
    changed.rev = SyncKeys.newToken()
    changed.ancestors = ancestors ?? [item.rev] + item.ancestors
    changed.gone = gone
    return changed
}

private func expectAccepted(_ reply: Reply, _ items: WireItem..., at location: SourceLocation = #_sourceLocation) {
    #expect(reply.rejected.isEmpty && reply.skipped.isEmpty, sourceLocation: location)
    #expect(
        reply.accepted.map { "\($0.kind) \($0.id) \($0.rev)" }.sorted() == items.map { "\($0.name) \($0.rev)" }.sorted(),
        sourceLocation: location
    )
}

private let mb = 1024 * 1024

let acceptanceCases = [
    AcceptanceCase("takes what it has none of, a deletion too") { server async throws in
        let items = [WireItem(), WireItem(kind: "search"), WireItem(gone: true), WireItem(kind: "later")]
        expectAccepted(try await server.push(items[0], items[1], items[2], items[3]), items[0], items[1], items[2], items[3])
        #expect(try await server.all() == items)
    },

    AcceptanceCase("takes the same revision again, which changes nothing") { server async throws in
        let (note, search, gone) = (WireItem(), WireItem(kind: "search"), WireItem(gone: true))
        let version = version(of: note)
        try await server.push(note, search, gone, version)
        let cursor = try await server.page().nextCursor
        // Whatever else it says, as a revision is one state
        let again = [note, search, gone, version].map { item in
            var item = item
            (item.data, item.ancestors) = (WireItem.bytes(40), [SyncKeys.newToken()])
            return item
        }
        expectAccepted(try await server.push(again[0], again[1], again[2], again[3]), note, search, gone, version)
        #expect(try await server.page(cursor).items == [])
        #expect(try await server.item("note", note.id) == note)
    },

    AcceptanceCase("takes what is built on its copy, however far back, and moves it to the end") { server async throws in
        let (first, other) = (WireItem(), WireItem())
        try await server.push(first, other)
        let edited = next(first, ancestors: [SyncKeys.newToken(), SyncKeys.newToken(), first.rev])
        expectAccepted(try await server.push(edited), edited)
        #expect(try await server.all() == [other, edited])
    },

    AcceptanceCase("rejects anything else with its copy, for every kind") { server async throws in
        for held in [WireItem(), WireItem(kind: "search"), WireItem(gone: true)] {
            try await server.push(held)
            let reply = try await server.push(WireItem(kind: held.kind, id: held.id, ancestors: [SyncKeys.newToken()]))
            #expect(reply.accepted.isEmpty && reply.skipped.isEmpty && reply.missingBlobs.isEmpty)
            #expect(reply.rejected.map(\.id) == [held.id] && reply.rejected.first?.kind == held.kind)
            #expect(reply.rejected.first?.head == held && reply.rejected.first?.ancestor == nil)
            #expect(try await server.item(held.kind, held.id) == held)
        }
    },

    AcceptanceCase("takes an edit built on a deletion, and rejects a deletion that isn't built on its copy") { server async throws in
        let note = WireItem()
        try await server.push(note)
        #expect(try await server.push(WireItem(id: note.id, gone: true)).rejected.first?.head == note)
        let gone = next(note, gone: true)
        expectAccepted(try await server.push(gone), gone)
        let back = next(gone)
        expectAccepted(try await server.push(back), back)
        #expect(try await server.all() == [back])
    },

    AcceptanceCase("drops the versions of a deleted note, and tells of them no more") { server async throws in
        let (note, other) = (WireItem(), WireItem())
        let (mine, another) = (version(of: note), version(of: other))
        try await server.push(note, other, mine, another)
        let gone = next(note, gone: true)
        try await server.push(gone)
        #expect(try await server.item("version", mine.id) == nil)
        #expect(try await Set(server.all().map(\.name)) == [note.name, other.name, another.name])
        // Even once it is back, until a device sends them again
        try await server.push(next(gone))
        #expect(try await server.item("version", mine.id) == nil)
        expectAccepted(try await server.push(mine), mine)
    },

    AcceptanceCase("keeps a version that it has, and says which") { server async throws in
        let note = WireItem()
        let held = version(of: note)
        try await server.push(note, held)
        let other = version(of: note, id: held.id, rev: SyncKeys.newToken())
        expectAccepted(try await server.push(other), held)
        #expect(try await server.item("version", held.id) == held)
    },

    AcceptanceCase("takes a version with its note in any order, and with one that it rejects") { server async throws in
        let note = WireItem()
        let first = version(of: note)
        expectAccepted(try await server.push(first, note), first, note)
        let second = version(of: note)
        let reply = try await server.push(second, WireItem(id: note.id))
        #expect(reply.accepted.map(\.id) == [second.id] && reply.rejected.map(\.id) == [note.id])
    },

    AcceptanceCase("skips a version whose note it lacks, or has as deleted") { server async throws in
        let gone = WireItem(gone: true)
        try await server.push(gone)
        let (orphan, late) = (version(of: WireItem()), version(of: gone))
        let reply = try await server.push(orphan, late)
        #expect(Set(reply.skipped.map(\.id)) == [orphan.id, late.id])
        #expect(reply.accepted.isEmpty && reply.rejected.isEmpty)
    },

    AcceptanceCase("gives the newest version that both sides have in their history") { server async throws in
        let base = WireItem()
        let shared = next(base)
        let theirs = next(shared)
        let versions = [version(of: base), version(of: shared), version(of: theirs)]
        try await server.push(theirs, versions[0], versions[1], versions[2])
        let rejected = try await server.push(next(shared)).rejected.first
        #expect(rejected?.head == theirs && rejected?.ancestor == versions[1])
        // One that came with the push counts, and one that only the pushed side has doesn't
        let mine = next(base)
        #expect(try await server.push(mine, version(of: mine)).rejected.first?.ancestor == versions[0])
    },

    AcceptanceCase("names the files it lacks of what it took, and only of that") { server async throws in
        let files = [newId(), newId(), newId()].sorted()
        #expect(try await server.put(files[1]) == 201)
        let note = WireItem(blobs: [files[2], files[1], files[0], files[2]])
        #expect(try await server.push(note, WireItem(blobs: [newId()], gone: true)).missingBlobs == [files[0], files[2]])
        #expect(try await server.item("note", note.id)?.blobs == files)
        // Again, for one that it held already
        #expect(try await server.push(note).missingBlobs == [files[0], files[2]])
        #expect(try await server.push(WireItem(id: note.id, blobs: [newId()])).missingBlobs == [])
    },

    AcceptanceCase("names a thousand files at most") { server async throws in
        let files = (0..<1001).map { _ in newId() }.sorted()
        #expect(try await server.push(WireItem(blobs: files)).missingBlobs == Array(files.prefix(1000)))
    },

    AcceptanceCase("keeps the first file of an id") { server async throws in
        let (id, data) = (newId(), Data(repeating: 7, count: 30))
        #expect(try await server.file(id).status == 404)
        #expect(try await server.put(id, data) == 201)
        #expect(try await server.put(id) == 200)
        #expect(try await server.file(id).body == data)
        #expect(try await server.put(newId(), Data(count: 28)) == 400)
    },

    AcceptanceCase("sends the items that name a late file again") { server async throws in
        let file = newId()
        let (note, other) = (WireItem(blobs: [file]), WireItem())
        let version = version(of: note, blobs: [file])
        try await server.push(note, version, other)
        let cursor = try await server.page().nextCursor
        _ = try await server.put(file)
        let again = try await server.page(cursor)
        #expect(Set(again.items.map(\.name)) == [note.name, version.name])
        _ = try await server.put(file)
        #expect(try await server.page(again.nextCursor).items == [])
    },

    AcceptanceCase("pages in the order things came, and starts afresh from a cursor it can't use") { server async throws in
        let items = (0..<5).map { _ in WireItem() }
        for item in items { try await server.push(item) }
        let first = try await server.page(limit: 2)
        #expect(first.items == Array(items[..<2]) && first.hasMore && first.remaining == 3 && first.inboxCount == 0)
        let second = try await server.page(first.nextCursor, limit: 2)
        #expect(second.items == Array(items[2..<4]) && second.hasMore && second.remaining == 1)
        let third = try await server.page(second.nextCursor, limit: 2)
        #expect(third.items == Array(items[4...]) && !third.hasMore && third.remaining == 0)
        for cursor in ["nonsense", "17", "v2.99.1", "v2.1.999999"] {
            #expect(try await server.page(cursor, limit: 2).items == Array(items[..<2]))
        }
    },

    AcceptanceCase("ends a page at 16 MiB, and leaves out the copies that would pass it") { server async throws in
        let large = (0..<3).map { _ in WireItem(data: WireItem.bytes(9 * mb)) }
        for item in large { try await server.push(item) }
        let page = try await server.page()
        #expect(page.items.map(\.id) == [large[0].id] && page.hasMore && page.remaining == 2)
        let rejected = try await server.push(WireItem(id: large[0].id), WireItem(id: large[1].id), WireItem(id: large[2].id)).rejected
        #expect(rejected.filter { $0.head != nil }.count == 1 && rejected.count == 3)
        let alone = try #require(rejected.first { $0.head == nil })
        #expect(try await server.push(WireItem(id: alone.id)).rejected.first?.head?.id == alone.id)
    },

    AcceptanceCase("refuses what breaks a rule, and stores none of the request") { server async throws in
        let good = WireItem()
        let bad = [
            WireItem(kind: "Note"), WireItem(kind: ""), WireItem(id: ""), WireItem(id: "a\nb"),
            WireItem(id: String(repeating: "a", count: 201)), WireItem(rev: "short"), WireItem(ancestors: ["short"]),
            WireItem(blobs: [""]), WireItem(data: WireItem.bytes(28)), WireItem(data: "!"), WireItem(kind: "version"),
            WireItem(kind: "version", noteId: good.id, gone: true),
        ]
        for (index, item) in bad.enumerated() {
            #expect(try await server.pushing([good, item]).status == 400, "number \(index)")
        }
        #expect(try await server.pushing([good, good]).status == 400)
        #expect(try await server.pushing((0..<1001).map { _ in WireItem() }).status == 413)
        // Five MiB for a request, but one item always goes
        #expect(try await server.pushing((0..<2).map { _ in WireItem(data: WireItem.bytes(3 * mb)) }).status == 413)
        #expect(try await server.all() == [])
        let huge = WireItem(data: WireItem.bytes(6 * mb))
        expectAccepted(try await server.push(huge), huge)
        #expect(try await server.put(newId(), Data(count: 5 * mb + 1)) == 413)
    },

    AcceptanceCase("refuses another generation or key") { server async throws in
        for (generation, keyId) in [(2, nil), (nil, String(repeating: "A", count: 22))] as [(Int?, String?)] {
            let query = server.query(generation: generation, keyId: keyId)
            let answers = [
                try await server.pushing([WireItem()], generation: generation, keyId: keyId),
                try await server.ask("GET", "v2/items/note/x?\(query)"),
                try await server.ask("PUT", "v2/blobs/x?\(query)", Data(count: 29)),
            ]
            #expect(answers.map(\.status) == [409, 409, 409] && answers.map(\.code) == Array(repeating: "vault_changed", count: 3))
        }
    },
]

struct FakeSealedServerTests {

    @Test(arguments: acceptanceCases) func answersAsTheServerDoes(_ each: AcceptanceCase) async throws {
        let server = FakeSealedServer()
        try await each.run(TestDevice(server.account(), server.configuration))
    }

    @Test func aFullServerTakesDeletionsAndWhatItHolds() async throws {
        let server = FakeSealedServer()
        let device = TestDevice(server.account(), server.configuration)
        let (note, other) = (WireItem(), WireItem())
        try await device.push(note, other)
        server.change { $0.isFull = true }
        expectAccepted(try await device.push(note), note)
        let gone = next(note, gone: true)
        expectAccepted(try await device.push(gone), gone)
        let refused = try await device.pushing([next(other, gone: true), WireItem()])
        #expect(refused.status == 507 && refused.code == "storage_quota_exceeded")
        #expect(server.held("note", other.id, in: device.account) == other)
        #expect(try await device.put(newId()) == 507)
    }

    @Test func twoDevicesShareAnAccountAndNoOtherOne() async throws {
        let server = FakeSealedServer()
        let account = server.account()
        let (one, two) = (TestDevice(account, server.configuration), TestDevice(server.account(like: account), server.configuration))
        let note = WireItem()
        try await one.push(note)
        #expect(try await two.all() == [note])
        #expect(try await TestDevice(server.account(), server.configuration).all() == [])
        server.revoke(two.account)
        #expect(try await two.pushing([]).status == 401)
    }

    @Test func aTestCanAnswerInItsPlace() async throws {
        let server = FakeSealedServer()
        let device = TestDevice(server.account(), server.configuration)
        let note = WireItem()
        server.change { $0.before = { $0.name == "v2/sync/push" ? .status(503) : nil } }
        #expect(try await device.pushing([note]).status == 503)
        server.change { $0.before = { _ in nil }; $0.after = { _, _ in .failure(.networkConnectionLost) } }
        await #expect(throws: URLError.self) { try await device.pushing([note]) }
        #expect(server.held("note", note.id, in: device.account) == note)
        #expect(server.requests.map(\.name) == ["v2/sync/push", "v2/sync/push"] && server.requests.last?.pushed == [note])
    }
}

/// The same cases against a real server, which task-I5-live-run.py starts. Each has an account
/// of its own, by its place in the list.
@Suite(.enabled(if: ProcessInfo.processInfo.environment["SEALED_SERVER"] != nil), .serialized)
struct RealSealedServerTests {
    @Test(arguments: acceptanceCases.indices) func answersAsTheFakeOneDoes(_ index: Int) async throws {
        let environment = ProcessInfo.processInfo.environment
        let account = TestAccount(
            endpoint: environment["SEALED_SERVER"] ?? "", apiKey: "\(environment["SEALED_KEY"] ?? "")-\(index)",
            generation: 1, keyId: ChangeVault.syncKeys.keyId
        )
        try await acceptanceCases[index].run(TestDevice(account))
    }
}
