import CryptoKit
import Foundation
import os
import Testing

@testable import Jottery

/// What the client puts on the wire, and what it makes of what comes back.
@Suite struct SealedClientTests {
    private typealias S = SealedSamples
    private typealias Reply = ScriptedServer.Reply

    private static let keyId = S.keys.keyId
    private static let query = "?generation=3&keyId=\(keyId)"

    /// The answers of a push, as they came.
    private final class Answers: Sendable {
        private let list = OSAllocatedUnfairLock(initialState: [PushAnswer]())
        var all: [PushAnswer] { list.withLock { $0 } }
        var results: [PushResult] { all.flatMap(\.results) }
        func add(_ answer: PushAnswer) { list.withLock { $0.append(answer) } }

        /// Each item, and what became of it.
        var summary: [String] {
            results.map { result in
                let outcome = switch result.outcome {
                case .accepted: "accepted"
                case .rejected(let copies): copies == nil ? "rejected, no copies" : "rejected"
                case .skipped: "skipped"
                case .refused(let refusal): refusal.rawValue
                }
                return "\(result.kind) \(result.id): \(outcome)"
            }
        }
    }

    private func push(_ items: [OutgoingItem], to client: SealedClient) async throws -> Answers {
        let answers = Answers()
        try await client.pushItems(items) { answers.add($0) }
        return answers
    }

    /// The error of a request, which has to fail.
    private func error<Value>(of request: () async throws -> Value) async -> SealedSyncError? {
        await #expect(throws: SealedSyncError.self) { _ = try await request() }
    }

    private static func json(_ value: some Encodable) throws -> String {
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.sortedKeys, .withoutEscapingSlashes]
        return String(decoding: try encoder.encode(value), as: UTF8.self)
    }

    private static func fields(_ item: SealedItem) throws -> [String: JSONValue] {
        try JSONDecoder().decode([String: JSONValue].self, from: Data(json(item).utf8))
    }

    /// Small items, all different.
    private static func made(_ count: Int, bytes: Int = 0) throws -> [OutgoingItem] {
        try (0..<count).map { index in
            let id = String(format: "00000000-0000-4000-8000-%012d", index)
            let rev = try S.keys.revisionId(.note, id: id, token: S.token("a"))
            return OutgoingItem(
                item: SealedItem(
                    kind: "note", id: id, noteId: nil, rev: rev, ancestors: [], blobs: [], gone: false,
                    data: Data(repeating: 2, count: max(29, bytes))
                ),
                token: S.token("a")
            )
        }
    }

    /// Takes every item, but for the refusals of a server: over `maxBytes`, or with an item in
    /// it that breaks a rule.
    private static func store(
        _ request: ScriptedServer.Request, maxBytes: Int = .max, bad: Set<String> = []
    ) -> Reply {
        guard case .array(let items)? = try? request.json()["items"] else { return .status(400) }
        var accepted: [JSONValue] = []
        for case .object(let item) in items {
            guard case .string(let id)? = item["id"], !bad.contains(id) else {
                return .status(400, #"{"error":"no","code":"bad_request"}"#)
            }
            accepted.append(.object(["kind": item["kind"]!, "id": item["id"]!, "rev": item["rev"]!]))
        }
        guard request.body.count <= maxBytes else { return .status(413) }
        return .status(200, (try? json([
            "accepted": JSONValue.array(accepted), "rejected": .array([]), "skipped": .array([]),
            "missingBlobs": .array([]),
        ])) ?? "")
    }

    private static let vaultJSON = """
        {"state":"ready","generation":3,"keyId":"\(keyId)","wrappedKey":"{\\"v\\":2,\\"ct\\":\\"c2VjcmV0\\"}",\
        "keyUpdatedAt":"2026-05-01T10:00:00.123Z","move":null,"sealedSync":true}
        """

    // MARK: - On the wire

    @Test func theseAreTheRequests() async throws {
        let server = ScriptedServer(.status(404))
        let client = server.client()
        _ = await error { try await client.vault() }
        _ = await error { try await client.pull(cursor: "v2.3.\"/é", limit: 7) }
        _ = await error { try await client.item(kind: "version", id: "a/b%2F?&+=#é :;") }
        _ = await error { try await client.file(id: "x/../y") }
        _ = await error { try await client.putFile(id: "x+y", sealed: Data([2, 0, 255])) }

        let requests = server.requests.filter { !$0.url.contains("/api/v1/") }
        #expect(requests.map { "\($0.method) \($0.url)" } == [
            "GET https://\(server.host)/api/v2/vault",
            "POST https://\(server.host)/api/v2/sync/pull",
            "GET https://\(server.host)/api/v2/items/version/a%2Fb%252F%3F%26%2B%3D%23%C3%A9%20%3A%3B\(Self.query)",
            "GET https://\(server.host)/api/v2/blobs/x%2F..%2Fy\(Self.query)",
            "PUT https://\(server.host)/api/v2/blobs/x%2By\(Self.query)",
        ])
        #expect(server.requests.allSatisfy { $0.headers["Authorization"] == "Bearer the api key" })
        #expect(requests.map { $0.headers["Content-Type"] } == [
            nil, "application/json", nil, nil, "application/octet-stream",
        ])
        #expect(String(decoding: requests[1].body, as: UTF8.self)
            == #"{"cursor":"v2.3.\"/é","generation":3,"keyId":"\#(Self.keyId)","limit":7}"#)
        #expect(requests[4].body == Data([2, 0, 255]))
        #expect([0, 2, 3].allSatisfy { requests[$0].body.isEmpty })
    }

    /// Every byte of a push, with the text that is sealed in it written out here.
    @Test func thisIsAPush() async throws {
        let nonce = try AES.GCM.Nonce(data: Data(repeating: 0xA0, count: 12))
        var note = try S.note(content: "Dear/ \"é\"")
        (note.attachments, note.extra) = ("[]", nil)
        let items = [
            try S.items.outgoing(note, nonceForTesting: nonce),
            try S.items.outgoing(S.version(), nonceForTesting: nonce),
            try S.items.outgoing(S.deletion(of: S.searchId, kind: "search"), nonceForTesting: nonce),
        ]
        let server = ScriptedServer { request, _ in Self.store(request) }
        #expect(try await push(items, to: server.client()).summary == [
            "note \(S.noteId): accepted", "version \(S.versionId): accepted", "search \(S.searchId): accepted",
        ])

        func rev(_ kind: RevisionKind, _ id: String, _ digit: Character) throws -> String {
            try S.keys.revisionId(kind, id: id, token: S.token(digit))
        }
        func data(_ kind: String, _ id: String, _ rev: String, _ body: String) throws -> String {
            try S.keys.sealItem(ItemName(kind: kind, id: id, rev: rev), body: body, nonceForTesting: nonce)
                .base64EncodedString()
        }
        let (a, b) = (S.token("a"), S.token("b"))
        let noteRev = try rev(.note, S.noteId, "a"), oldRev = try rev(.note, S.noteId, "b")
        let goneRev = try rev(.search, S.searchId, "f")
        let noteBody = """
            {"archived":true,"archivedAt":"2026-01-03T00:00:00.000Z","attachments":[],"color":"red",\
            "content":"Dear/ \\"é\\"","contentHash":"\(a)","createdAt":"2026-01-01T00:00:00.000Z","deleted":true,\
            "deletedAt":"2026-01-05T00:00:00.000Z","hashChain":["\(a)","\(b)"],"id":"\(S.noteId)","locked":true,\
            "lockedAt":"2026-01-04T00:00:00.000Z","modifiedAt":"2026-01-02T00:00:00.000Z","parentHash":"\(b)",\
            "pinned":true,"syntaxLanguage":"python","tags":["Work","work stuff"],"version":12,"wordWrap":false}
            """
        let versionBody = """
            {"attachments":[{"alt":"a boat","filename":"photo.png","id":"\(S.fileId)","mimeType":"image/png","size":7}],\
            "color":"blue","content":"Dear","contentHash":"\(b)","createdAt":"2026-01-01T12:00:00.000Z","later":true,\
            "noteId":"\(S.noteId)","parentHash":"\(S.token("c"))","reason":"sync",\
            "syncedAt":"2026-01-01T13:00:00.000Z","syntaxLanguage":"markdown","tags":["Work"],"version":11,\
            "versionKey":"\(S.versionId)","wordWrap":true}
            """
        let goneBody = """
            {"contentHash":"\(S.token("f"))","deletedAt":"2026-01-07T00:00:00.000Z","gone":true,\
            "hashChain":["\(S.token("f"))","\(a)"]}
            """
        let expected = """
            {"generation":3,"items":[\
            {"ancestors":["\(oldRev)"],"blobs":[],"data":"\(try data("note", S.noteId, noteRev, noteBody))",\
            "gone":false,"id":"\(S.noteId)","kind":"note","noteId":null,"rev":"\(noteRev)"},\
            {"ancestors":[],"blobs":["\(S.fileId)"],"data":"\(try data("version", S.versionId, oldRev, versionBody))",\
            "gone":false,"id":"\(S.versionId)","kind":"version","noteId":"\(S.noteId)","rev":"\(oldRev)"},\
            {"ancestors":["\(try rev(.search, S.searchId, "a"))"],"blobs":[],\
            "data":"\(try data("search", S.searchId, goneRev, goneBody))",\
            "gone":true,"id":"\(S.searchId)","kind":"search","noteId":null,"rev":"\(goneRev)"}\
            ],"keyId":"\(Self.keyId)"}
            """
        #expect(server.requests.map(\.path) == ["/v2/sync/push"])
        #expect(try #require(server.requests.first).body == Data(expected.utf8))
    }

    /// Everything that the fixtures say an item may be goes up as the server and the other
    /// clients take it.
    @Test func aPushFollowsTheSharedRules() async throws {
        let keys = try SealedBodyFixture.keys()
        let items = SealedItems(key: S.key, keys: keys)
        let outgoing: [OutgoingItem] = try SealedBodyFixture.read.map { item in
            switch try item.read(keys) {
            case .note(let body): try items.outgoing(items.note(from: body, held: nil, at: S.now))
            case .version(let body): try items.outgoing(items.version(from: body, held: nil))
            case .search(let body): try items.outgoing(items.search(from: body, at: S.now))
            case .deletion(let body): try items.outgoing(items.deletion(from: body, of: item.kind, id: item.id))
            }
        }
        let server = ScriptedServer { request, _ in Self.store(request) }
        let answers = try await push(outgoing, to: server.client(keys: keys))
        #expect(answers.results.count == outgoing.count && !outgoing.isEmpty)

        var count = 0
        for request in server.requests {
            count += try SealedRequestRules.check(request.json(), keys: keys, generation: 3)
        }
        #expect(count == outgoing.count)
    }

    // MARK: - The vault

    @Test func aVaultIsRead() async throws {
        let move = #"{"device":" My\u0007 phone","startedAt":"2026-05-01T10:00:00Z","lastActivity":"2026-05-01T11:00:00Z","mine":true}"#
        let empty = """
            {"state":"empty","generation":0,"keyId":null,"wrappedKey":null,"keyUpdatedAt":null,"move":\(move),\
            "sealedSync":false,"later":1}
            """
        let client = ScriptedServer(.status(200, Self.vaultJSON), .status(200, empty)).client()
        let ready = try await client.vault()
        #expect(ready.state == .ready && ready.generation == 3 && ready.move == nil && ready.sealedSync)
        let key = try #require(ready.key)
        #expect(key.id == Self.keyId && key.wrapped == #"{"v":2,"ct":"c2VjcmV0"}"#)
        #expect(key.updatedAt == "2026-05-01T10:00:00.123Z")

        let other = try await client.vault()
        #expect(other.state == .empty && other.generation == 0 && other.key == nil && !other.sealedSync)
        #expect(try #require(other.move).mine && other.move?.device?.contains("\u{7}") == false)
    }

    /// The times of a move are only shown.
    @Test func aMovesTimesNeedntBeDates() async throws {
        let move = #""move":{"device":null,"startedAt":"last Tuesday","lastActivity":"é","mine":false}"#
        let json = Self.vaultJSON.replacingOccurrences(of: #""move":null"#, with: move)
        let read = try #require(await ScriptedServer(.status(200, json)).client().vault().move)
        #expect(read.startedAt == "last Tuesday" && read.lastActivity == "é" && read.device == nil && !read.mine)
    }

    @Test(arguments: [
        ("state", #""new""#), ("state", "null"), ("generation", "0"), ("generation", "-1"), ("generation", "\"3\""),
        ("generation", "1.5"), ("keyId", "null"), ("keyId", #""short""#), ("keyId", #""AAAAAAAAAAAAAAAAAAAAA/""#),
        ("wrappedKey", "null"), ("wrappedKey", #""""#), ("wrappedKey", "\"" + String(repeating: "x", count: 8_193) + "\""),
        ("keyUpdatedAt", "null"), ("keyUpdatedAt", #""a\nb""#), ("sealedSync", "null"), ("sealedSync", "1"),
        ("move", "[]"), ("move", #"{"device":null,"startedAt":"","lastActivity":"x","mine":true}"#),
        ("move", #"{"device":null,"startedAt":"x","lastActivity":"a\nb","mine":true}"#),
        ("move", "{\"device\":null,\"startedAt\":\"\(String(repeating: "x", count: 201))\",\"lastActivity\":\"x\",\"mine\":true}"),
        ("state", #""legacy""#),
    ])
    func aVaultThatIsNoneIsUnreadable(_ name: String, _ value: String) async throws {
        var fields = try JSONDecoder().decode([String: JSONValue].self, from: Data(Self.vaultJSON.utf8))
        fields[name] = try JSONDecoder().decode(JSONValue.self, from: Data(value.utf8))
        let client = ScriptedServer(.status(200, try Self.json(fields))).client()
        #expect(await error { try await client.vault() } == .unreadableReply)
    }

    // MARK: - Its key

    @Test func aKeyIsWrittenOverTheOneThatIsMeant() async throws {
        let server = ScriptedServer(.status(200, #"{"generation":5,"keyUpdatedAt":"now"}"#))
        // Not the client's own vault
        let client = server.client(generation: 3)
        for condition in [SealedClient.KeyCondition.first, .any, .written(at: "then")] {
            #expect(try await client.putKey("wrapped", keyId: Self.keyId, generation: 5, over: condition) == "now")
        }
        #expect(server.requests.map { "\($0.method) \($0.path)" } == Array(repeating: "PUT /v2/vault/key", count: 3))
        #expect(server.requests.map { $0.headers["If-Match"] } == [nil, nil, "then"])
        let common: [String: JSONValue] = ["generation": .integer(5), "keyId": .string(Self.keyId), "wrappedKey": .string("wrapped")]
        #expect(try server.requests.map { try $0.json() } == [
            common.merging(["replace": .bool(false)]) { $1 }, common.merging(["replace": .bool(true)]) { $1 }, common,
        ])
    }

    @Test(arguments: [
        #"{"generation":4,"keyUpdatedAt":"now"}"#, #"{"generation":5}"#, #"{"generation":5,"keyUpdatedAt":""}"#,
        #"{"generation":5,"keyUpdatedAt":"a\nb"}"#, "",
    ])
    func aKeyThatIsNotSaidToBeWrittenIsNot(_ reply: String) async {
        let client = ScriptedServer(.status(200, reply)).client()
        #expect(await error { try await client.putKey("w", keyId: Self.keyId, generation: 5, over: .any) } == .unreadableReply)
    }

    /// It has nothing to name or to seal anything with.
    @Test func aClientWithoutAVaultOnlyAsksAboutTheAccounts() async throws {
        let server = ScriptedServer(.status(200, Self.vaultJSON))
        let client = SealedClient(endpoint: "https://\(server.host)", apiKey: "the api key", configuration: server.configuration)
        #expect(try await client.vault().generation == 3)
        #expect(await error { try await client.pull(cursor: "") } == .notSendable)
        #expect(await error { try await client.item(kind: "note", id: "x") } == .notSendable)
        #expect(await error { try await client.putFile(id: "x") { Data() } } == .notSendable)
        #expect(server.requests.count == 1)
    }

    // MARK: - What went wrong

    @Test(arguments: [
        (400, "", SealedSyncError.badRequest),
        (403, #"{"error":"x","code":"sealed_sync_off"}"#, .sealedSyncOff),
        (403, #"{"error":"x"}"#, .disabled),
        (403, "<html>", .disabled),
        (408, "", .timedOut(retryAfter: 60)),
        (409, #"{"code":"vault_changed"}"#, .vaultChanged),
        (409, #"{"code":"key_changed"}"#, .keyChanged),
        (409, #"{"code":"move_in_progress","device":"Laptop","lastActivity":"2026-06-01T12:00:00Z"}"#,
         .moveInProgress(SealedMover(device: "Laptop", lastActivity: "2026-06-01T12:00:00Z"))),
        (409, #"{"code":"move_lost"}"#, .moveLost),
        (409, #"{"code":"copy_changed"}"#, .copyChanged),
        (409, #"{"code":"copy_incomplete"}"#, .copyIncomplete(nil)),
        (409, #"{"code":"copy_incomplete","absent":{"items":[{"kind":"note","id":"n"}],"blobs":["f"]}}"#,
         .copyIncomplete(AbsentNames(items: [ItemKey(kind: "note", id: "n")], files: ["f"]))),
        (409, #"{"code":"other"}"#, .unexpected(status: 409)),
        (413, "", .tooLarge),
        (429, "", .busy(retryAfter: 60)),
        (500, "", .serverFault(status: 500)),
        (502, "<html>", .serverFault(status: 502)),
        (503, "", .busy(retryAfter: 60)),
        (507, #"{"code":"storage_quota_exceeded"}"#, .storageQuotaExceeded),
        (426, #"{"code":"update_required"}"#, .vaultChanged),
        (426, "", .unexpected(status: 426)),
        (200, "", .unreadableReply),
        (204, "", .unreadableReply),
        (200, "<html>", .unreadableReply),
        (200, "[]", .unreadableReply),
    ])
    func eachRefusalIsToldApart(_ status: Int, _ body: String, _ expected: SealedSyncError) async throws {
        let server = ScriptedServer(.status(status, body))
        #expect(await error { try await server.client().pull(cursor: "") } == expected)
        // Trying again is for the sync
        #expect(server.requests.count == 1)
    }

    @Test(arguments: [("1", 1.0), ("120", 120), ("0", 1), ("-5", 1), ("nan", 60), ("99999", 3600), ("soon", 60)])
    func theWaitIsWhatTheServerSaysWithinReason(_ header: String, _ wait: TimeInterval) async {
        for (status, expected) in [
            (503, SealedSyncError.busy(retryAfter: wait)), (429, .busy(retryAfter: wait)),
            (408, .timedOut(retryAfter: wait)),
        ] {
            let client = ScriptedServer(.status(status, headers: ["Retry-After": header])).client()
            #expect(await error { try await client.pull(cursor: "") } == expected)
        }
    }

    @Test(arguments: [
        (URLError.Code.notConnectedToInternet, SealedSyncError.offline), (.cannotFindHost, .offline),
        (.cannotConnectToHost, .offline), (.networkConnectionLost, .connectionLost),
        (.timedOut, .timedOut(retryAfter: nil)), (.serverCertificateUntrusted, .insecureConnection),
        (.appTransportSecurityRequiresSecureConnection, .insecureConnection), (.badServerResponse, .connectionLost),
    ])
    func aLostConnectionIsToldApart(_ code: URLError.Code, _ expected: SealedSyncError) async {
        let server = ScriptedServer(.failure(code))
        #expect(await error { try await server.client().pull(cursor: "") } == expected)
        #expect(server.requests.count == 1)
    }

    @Test func itIsKnownWhatMayHaveBeenStored() {
        let unsure: [SealedSyncError] = [
            .timedOut(retryAfter: 1), .connectionLost, .offline, .serverFault(status: 502), .unreadableReply, .replyTooLarge, .cancelled,
        ]
        let sure: [SealedSyncError] = [
            .vaultChanged, .tooLarge, .badRequest, .busy(retryAfter: 1), .storageQuotaExceeded, .revoked,
        ]
        #expect(unsure.allSatisfy(\.mayHaveTakenEffect) && !sure.contains(where: \.mayHaveTakenEffect))
    }

    /// An older server answers the paths of version 2 with a 401, whatever the key is.
    @Test(arguments: [401, 404]) func anOlderServerIsToldFromARevokedKey(_ status: Int) async throws {
        let info = #"{"clientId":"c","lastSyncAt":null,"noteCount":2,"deviceName":"phone"}"#
        let isGone = status == 401
        for (reply, expected) in [
            (Reply.status(200, info), SealedSyncError.oldServer),
            (.status(401), .revoked), (.status(403), .disabled),
            (.status(404), isGone ? .revoked : .unexpected(status: 404)),
            (.status(503, headers: ["Retry-After": "2"]), .busy(retryAfter: 2)),
            (.failure(.notConnectedToInternet), .offline), (.status(200, "<html>"), .unreadableReply),
        ] {
            let server = ScriptedServer(.status(status), reply)
            #expect(await error { try await server.client().vault() } == expected)
            #expect(server.requests.map(\.path) == ["/v2/vault", "/v1/sync/status"])
            #expect(server.requests.last?.headers["Authorization"] == "Bearer the api key")
        }
    }

    @Test func aMissingItemOrFileIsNoOldServer() async {
        let server = ScriptedServer(.status(404))
        #expect(await error { try await server.client().item(kind: "note", id: S.noteId) } == .notFound)
        #expect(await error { try await server.client().file(id: S.fileId) } == .notFound)
        #expect(server.requests.count == 2)
    }

    @Test func aRedirectIsNotFollowed() async throws {
        let elsewhere = ScriptedServer(.status(200, Self.vaultJSON))
        let server = ScriptedServer(.redirect("https://\(elsewhere.host)/api/v2/vault"))
        #expect(await error { try await server.client().vault() } == .unexpected(status: 307))
        #expect(elsewhere.requests.isEmpty)
    }

    @Test func anAddressThatIsNoneIsRefused() async {
        let server = ScriptedServer(.status(200, Self.vaultJSON))
        #expect(await error { try await server.client(endpoint: "not an address").vault() } == .badAddress)
        for id in ["", ".", "..", "a\nb", String(repeating: "x", count: 201)] {
            #expect(await error { try await server.client().item(kind: "note", id: id) } == .notSendable)
            #expect(await error { try await server.client().file(id: id) } == .notSendable)
        }
        #expect(await error { try await server.client().item(kind: "a/b", id: "x") } == .notSendable)
        #expect(server.requests.isEmpty)
    }

    // MARK: - How much is read

    @Test func aReplyIsReadUpToItsLimit() async throws {
        let limit = SealedClient.ReplyLimit.small
        let vault = Data(Self.vaultJSON.utf8)
        let full = vault + Data(repeating: UInt8(ascii: " "), count: limit - vault.count)
        // As it arrives
        let atLimit = ScriptedServer(.parts(200, [full.prefix(9), full.dropFirst(9)])).client()
        #expect(try await atLimit.vault().state == .ready)
        let over = ScriptedServer(.parts(200, [full, Data(" ".utf8)])).client()
        #expect(await error { try await over.vault() } == .replyTooLarge)
        // By what the server says of it, before any has
        let announced = ScriptedServer(.status(200, "{}", headers: ["Content-Length": "\(limit + 1)"])).client()
        #expect(await error { try await announced.vault() } == .replyTooLarge)
        let page = ScriptedServer(.status(200, "{}", headers: ["Content-Length": "\(64 * 1024 * 1024 + 1)"])).client()
        #expect(await error { try await page.pull(cursor: "") } == .replyTooLarge)
        let file = ScriptedServer(.status(200, "{}", headers: ["Content-Length": "\(100 * 1024 * 1024 + 1)"])).client()
        #expect(await error { try await file.file(id: S.fileId) } == .replyTooLarge)
        #expect(await error { try await file.item(kind: "note", id: S.noteId) } == .replyTooLarge)
    }

    /// What it was refused for counts, however long the page is that says so.
    @Test func aLongRefusalIsCutShort() async {
        let page = Data(repeating: UInt8(ascii: "x"), count: BoundedTransfer.maxRefusalBytes)
        let client = ScriptedServer(.parts(503, [page, page], headers: ["Retry-After": "9"])).client()
        #expect(await error { try await client.vault() } == .busy(retryAfter: 9))
    }

    /// Parsed, each of these would take far more memory than it has bytes.
    @Test func aReplyWithTooMuchInItIsntParsed() async throws {
        func isParsable(_ json: String) -> Bool { ReplyShape.isParsable(Data(json.utf8)) }
        #expect(!isParsable(String(repeating: "[],", count: 600_000)))
        #expect(!isParsable("[" + String(repeating: "0,", count: 1_000_001)))
        #expect(isParsable("[" + String(repeating: "0,", count: 900_000)))
        #expect(!isParsable(String(repeating: "[", count: 33)) && isParsable(String(repeating: "{", count: 32)))
        // Only a value counts, and not what is in a text
        let text = String(repeating: "[,{", count: 500_000)
        #expect(isParsable("[\"\(text)\\\"\(text)\"]") && isParsable(String(repeating: "[]", count: 400_000)))
        #expect(isParsable("\"\\"))

        // Only in a field that would otherwise be passed over
        let deep = String(repeating: "[", count: 40) + String(repeating: "]", count: 40)
        let vault = Self.vaultJSON.dropLast() + ",\"later\":\(deep)}"
        #expect(await error { try await ScriptedServer(.status(200, String(vault))).client().vault() } == .unreadableReply)
    }

    /// The decoder takes other encodings too, in which what the scan goes by is something else:
    /// a U+2200 in UTF-16 has the byte of a quote.
    @Test func aReplyIsUTF8() async throws {
        let marks: [(String.Encoding, [UInt8])] = [
            (.utf16LittleEndian, [0xFF, 0xFE]), (.utf16BigEndian, [0xFE, 0xFF]),
            (.utf32LittleEndian, [0xFF, 0xFE, 0, 0]), (.utf32BigEndian, [0, 0, 0xFE, 0xFF]),
        ]
        let many = "[\"\u{2200}\"," + String(repeating: "[],", count: 1_100_000) + "0]"
        var replies: [Data] = [Data([0xEF, 0xBB, 0xBF] + Self.vaultJSON.utf8), Data(Self.vaultJSON.utf8) + [0]]
        for (encoding, mark) in marks {
            let vault = try #require(Self.vaultJSON.data(using: encoding))
            replies += [vault, Data(mark) + vault]
            let values = try #require(many.data(using: encoding))
            #expect(!ReplyShape.isParsable(values) && !ReplyShape.isParsable(Data(mark) + values))
        }
        for (index, reply) in replies.enumerated() {
            let client = ScriptedServer(.parts(200, [reply])).client()
            #expect(await error { try await client.vault() } == .unreadableReply, "\(index)")
        }
        // Nor does the reason for a refusal count then
        let refusal = try #require(#"{"code":"vault_changed"}"#.data(using: .utf16LittleEndian))
        let client = ScriptedServer(.parts(409, [refusal])).client()
        #expect(await error { try await client.vault() } == .unexpected(status: 409))
    }

    @Test func aTextInAReplyIsWholeUTF8() {
        func isParsable(_ bytes: [UInt8]) -> Bool { ReplyShape.isParsable(Data([0x22] + bytes + [0x22])) }
        for text in ["é", "\u{7FF}\u{800}\u{D7FF}\u{E000}\u{FFFF}", "\u{10000}\u{10FFFF}", "\u{FEFF}"] {
            #expect(isParsable(Array(text.utf8)), "\(text)")
        }
        for bytes: [UInt8] in [
            [0x80], [0xC3], [0xC3, 0x28], [0xC0, 0x80], [0xC1, 0xBF], [0xE0, 0x80, 0x80], [0xE2, 0x82], [0xED, 0xA0, 0x80],
            [0xF0, 0x80, 0x80, 0x80], [0xF4, 0x90, 0x80, 0x80], [0xF5, 0x80, 0x80, 0x80], [0xFF], [0x5C, 0xC3],
        ] {
            #expect(!isParsable(bytes), "\(bytes)")
        }
        #expect(!ReplyShape.isParsable(Data("[é]".utf8)))
    }

    // MARK: - Ending

    @Test func stoppingEndsARequestAndAllowsNoMore() async throws {
        let server = ScriptedServer(.never)
        let client = server.client()
        async let failure = error { try await client.pull(cursor: "") }
        var events = server.events.makeAsyncIterator()
        _ = await events.next()
        client.stop()
        #expect(await failure == .cancelled)
        client.stop()
        #expect(await error { try await client.vault() } == .cancelled)
        #expect(await error { try await client.putFile(id: "x", sealed: Data()) } == .cancelled)
        #expect(server.requests.count == 1)
    }

    @Test func cancellingTheTaskEndsItsRequest() async throws {
        let server = ScriptedServer(.never)
        let client = server.client()
        let task = Task { await error { try await client.pull(cursor: "") } }
        var events = server.events.makeAsyncIterator()
        _ = await events.next()
        task.cancel()
        #expect(await task.value == .cancelled)

        // Before it could begin
        let late = Task {
            while !Task.isCancelled { await Task.yield() }
            return await error { try await client.pull(cursor: "") }
        }
        late.cancel()
        #expect(await late.value == .cancelled)
    }

    @Test func theTimeLimitsAreThoseAgreed() async {
        let server = ScriptedServer(.status(401))
        _ = await error { try await server.client().vault() }
        #expect(server.requests.map(\.timeout) == [30, 30])
        let bulk = ScriptedServer(.status(400))
        _ = await error { try await bulk.client().pull(cursor: "") }
        _ = await error { try await bulk.client().item(kind: "note", id: S.noteId) }
        _ = await error { try await bulk.client().file(id: S.fileId) }
        _ = await error { try await bulk.client().putFile(id: S.fileId, sealed: Data()) }
        #expect(bulk.requests.map(\.timeout) == [120, 120, 120, 120])

        let configuration = SealedClient.defaultConfiguration
        #expect(configuration.timeoutIntervalForRequest == 120 && configuration.timeoutIntervalForResource == 76 * 60)
        #expect(SealedClient.TimeLimit.small == 30)
        #expect(configuration.urlCache == nil && configuration.httpCookieStorage == nil)
    }

    // MARK: - Pulling

    private static func page(
        _ items: [JSONValue], cursor: JSONValue = .string("v2.3.9"), hasMore: Bool = false,
        remaining: JSONValue = .integer(0), _ change: [String: JSONValue?] = [:]
    ) throws -> Reply {
        var fields: [String: JSONValue] = [
            "items": .array(items), "nextCursor": cursor, "hasMore": .bool(hasMore), "remaining": remaining,
            "inboxCount": .integer(2),
        ]
        for (name, value) in change { fields[name] = value }
        return .status(200, try json(fields))
    }

    @Test func aPageIsReadAndOneBadItemCostsNoOther() async throws {
        let note = try Self.fields(S.items.outgoing(S.note()).item)
        func changed(_ name: String, _ value: JSONValue?) -> JSONValue {
            var fields = note
            fields[name] = value
            return .object(fields)
        }
        let version = try Self.fields(S.items.outgoing(S.version()).item)
        var orphan = version
        orphan["noteId"] = .null
        var goneVersion = version
        goneVersion["gone"] = .bool(true)

        let long = String(repeating: "x", count: 201)
        let bad: [JSONValue] = [
            changed("rev", .string("short")), changed("rev", nil), changed("ancestors", .array([.string("x")])),
            changed("ancestors", nil), changed("blobs", .array([.string("")])), changed("blobs", .string("x")),
            changed("gone", .integer(0)), changed("data", .string("AAAA")), changed("data", nil),
            changed("data", .string(String(repeating: "A", count: 40) + "\n")),
            changed("data", .string(String(repeating: "A", count: 38) + "B=")), // spare bits
            changed("data", .string(String(repeating: "A", count: 39))),
            changed("noteId", .integer(1)), .object(orphan), .object(goneVersion),
        ]
        let nameless: [JSONValue] = [
            changed("id", .string(long)), changed("id", .string("a\u{7}")), changed("kind", .string("Note")), .null, .array([]),
        ]
        let later = changed("kind", .string("folder"))
        var more = note
        more["later"] = .array([.null])
        let reply = try Self.page([.object(note)] + bad + nameless + [.object(version), later, .object(more)], hasMore: true)
        let page = try await ScriptedServer(reply).client().pull(cursor: "", limit: 500)

        #expect(page.nextCursor == "v2.3.9" && page.hasMore && page.remaining == 0 && page.inboxCount == 2)
        var good: [SealedItem] = []
        var names: [String?] = []
        for entry in page.items {
            switch entry {
            case .item(let item): good.append(item)
            case .unreadable(let kind, let id, _): names.append(id.map { "\(kind ?? "?") \($0)" })
            }
        }
        #expect(good.map(\.kind) == ["note", "version", "folder", "note"])
        #expect(try good[0].open(with: S.keys) != nil)
        #expect(try good[1].open(with: S.keys) != nil)
        #expect(names.prefix(bad.count) == ArraySlice(
            Array(repeating: "note \(S.noteId)", count: 13) + Array(repeating: "version \(S.versionId)", count: 2)
        ))
        #expect(names.suffix(nameless.count) == [nil, nil, "? \(S.noteId)", nil, nil])
    }

    @Test func aPageThatCantBeOneIsUnreadable() async throws {
        let item = JSONValue.object(try Self.fields(S.items.outgoing(S.note()).item))
        let replies = [
            try Self.page([item, item, item]), // more than asked for
            try Self.page([], hasMore: true),
            try Self.page([item], cursor: .string("here"), hasMore: true), // no further than before
            try Self.page([item], cursor: .string("")), try Self.page([item], cursor: .string("a\nb")),
            try Self.page([item], cursor: .string(String(repeating: "x", count: 5_000))),
            try Self.page([item], cursor: .integer(1)), try Self.page([item], remaining: .integer(-1)),
            try Self.page([item], remaining: .string("1")), try Self.page([item], ["hasMore": nil]),
            try Self.page([item], ["items": nil]), try Self.page([item], ["inboxCount": .integer(-1)]),
            try Self.page([item], ["nextCursor": nil]),
        ]
        for (index, reply) in replies.enumerated() {
            let client = ScriptedServer(reply).client()
            #expect(await error { try await client.pull(cursor: "here", limit: 2) } == .unreadableReply, "\(index)")
        }
        // The last page can end where it began
        #expect(try await ScriptedServer(Self.page([], cursor: .string("here"))).client().pull(cursor: "here").items.isEmpty)
    }

    @Test func oneItemIsTheOneAskedFor() async throws {
        let item = try S.items.outgoing(S.note()).item
        let client = ScriptedServer(.status(200, try Self.json(item))).client()
        #expect(try await client.item(kind: "note", id: S.noteId).data == item.data)
        #expect(await error { try await client.item(kind: "note", id: S.versionId) } == .unreadableReply)
        #expect(await error { try await client.item(kind: "search", id: S.noteId) } == .unreadableReply)
    }

    // MARK: - The answers to a push

    private static func answer(
        accepted: [JSONValue] = [], rejected: [JSONValue] = [], skipped: [JSONValue] = [], missing: [String] = []
    ) throws -> Reply {
        .status(200, try json([
            "accepted": JSONValue.array(accepted), "rejected": .array(rejected), "skipped": .array(skipped),
            "missingBlobs": .array(missing.map(JSONValue.string)),
        ]))
    }

    private static func name(_ item: OutgoingItem, _ more: [String: JSONValue] = [:]) -> JSONValue {
        .object(["kind": .string(item.item.kind), "id": .string(item.item.id)].merging(more) { $1 })
    }

    private static func taken(_ item: OutgoingItem, rev: String? = nil) -> JSONValue {
        name(item, ["rev": .string(rev ?? item.item.rev)])
    }

    @Test func eachItemHasItsAnswer() async throws {
        let note = try S.items.outgoing(S.note())
        let version = try S.items.outgoing(S.version())
        let old = try S.items.outgoing(S.version(key: "\(S.noteId):4"))
        let search = try S.items.outgoing(S.search())
        let other = S.token("x")
        let reply = try Self.answer(
            accepted: [Self.taken(version, rev: other), Self.taken(note)], rejected: [Self.name(search)],
            skipped: [Self.name(old)], missing: [S.fileId]
        )
        let answers = try await push([note, version, old, search], to: ScriptedServer(reply).client())
        // In the order they were given
        #expect(answers.summary == [
            "note \(S.noteId): accepted", "version \(S.versionId): accepted", "version \(S.noteId):4: skipped",
            "search \(S.searchId): rejected, no copies",
        ])
        #expect(answers.results.map(\.token) == [note, version, old, search].map(\.token))
        #expect(answers.results.map(\.rev) == [note, version, old, search].map(\.item.rev))
        guard case .accepted(let rev) = answers.results[1].outcome else { throw BodyRefusal.wrongItem }
        #expect(rev == other)
        #expect(answers.all.map(\.missingBlobs) == [[S.fileId]] && answers.all[0].namesAllMissingBlobs)
    }

    @Test func aRejectionHasTheServersCopies() async throws {
        let note = try S.items.outgoing(S.note())
        let head = JSONValue.object(try Self.fields(S.items.outgoing(S.note(content: "theirs")).item))
        let ancestor = JSONValue.object(try Self.fields(S.items.outgoing(S.version()).item))
        let stranger = JSONValue.object(try Self.fields(S.items.outgoing(S.version(of: S.searchId)).item))
        let otherNote = JSONValue.object(try Self.fields(S.items.outgoing(S.note(id: S.versionId)).item))

        func copies(_ fields: [String: JSONValue]) async throws -> ServerCopies? {
            let reply = try Self.answer(rejected: [Self.name(note, fields)])
            let answers = try await push([note], to: ScriptedServer(reply).client())
            guard case .rejected(let copies) = answers.results[0].outcome else { throw BodyRefusal.wrongItem }
            return copies
        }
        func isReadable(_ copies: ServerCopies?) -> Bool {
            if case .item? = copies?.head { true } else { false }
        }

        let both = try await copies(["head": head, "ancestor": ancestor])
        guard case .item(let theirs)? = both?.head, case .note(let body)? = try theirs.open(with: S.keys) else {
            throw BodyRefusal.wrongItem
        }
        #expect(body.content == "theirs" && both?.ancestor?.id == S.versionId)
        for none in [stranger, head, .null, .string("x"), .object([:])] {
            let copies = try await copies(["head": head, "ancestor": none])
            #expect(isReadable(copies) && copies?.ancestor == nil)
        }
        // A copy that can't be read isn't the same as no copy
        for bad in [otherNote, ancestor, .string("x"), .object([:])] {
            let copies = try #require(await copies(["head": bad, "ancestor": ancestor]))
            guard case .unreadable("note", S.noteId, _) = copies.head else { throw BodyRefusal.wrongItem }
            #expect(copies.ancestor == nil)
        }
        #expect(try await copies(["head": .null]) == nil)
    }

    @Test func anAnswerThatIsNoneIsUnreadable() async throws {
        let note = try S.items.outgoing(S.note()), version = try S.items.outgoing(S.version())
        let stranger = try S.items.outgoing(S.search())
        let (n, v) = (Self.taken(note), Self.taken(version))
        let replies = [
            try Self.answer(accepted: [n]), try Self.answer(accepted: [n, v, n]),
            try Self.answer(accepted: [n, v], skipped: [Self.name(version)]),
            try Self.answer(accepted: [n, v], rejected: [Self.name(note)]),
            try Self.answer(accepted: [n, v, Self.taken(stranger)]),
            try Self.answer(accepted: [v], skipped: [Self.name(note)]), // only a version is skipped
            try Self.answer(accepted: [n], rejected: [Self.name(version)]), // and never rejected
            try Self.answer(accepted: [Self.taken(note, rev: S.token("x")), v]), // not what was sent
            try Self.answer(accepted: [n, Self.taken(version, rev: "short")]),
            try Self.answer(accepted: [n, Self.name(version)]),
            try Self.answer(accepted: [n, v], missing: [""]),
            try Self.answer(accepted: [n, v], missing: (0...1000).map(String.init)),
            .status(200, #"{"accepted":[],"rejected":[],"skipped":[]}"#),
        ]
        for (index, reply) in replies.enumerated() {
            let client = ScriptedServer(reply).client()
            #expect(await error { try await push([note, version], to: client) } == .unreadableReply, "\(index)")
        }
    }

    // MARK: - Cutting a push

    @Test func nothingToPushIsNoRequest() async throws {
        let server = ScriptedServer(.status(500))
        #expect(try await push([], to: server.client()).all.isEmpty && server.requests.isEmpty)
    }

    private func sizes(_ server: ScriptedServer) throws -> [Int] {
        try server.requests.map { request in
            guard case .array(let items)? = try request.json()["items"] else { return -1 }
            return items.count
        }
    }

    @Test func aRequestHasAThousandItemsAtMost() async throws {
        let server = ScriptedServer { request, _ in Self.store(request) }
        let answers = try await push(Self.made(2_001), to: server.client())
        #expect(try sizes(server) == [1_000, 1_000, 1])
        #expect(answers.all.count == 3 && Set(answers.results.map(\.id)).count == 2_001)
    }

    @Test func aRequestHasFourMegabytesAtMost() async throws {
        let server = ScriptedServer { request, _ in Self.store(request) }
        // Each counts for two bytes more, its empty list of ancestors
        let quarter = 1024 * 1024 - 2
        var items = try Self.made(9, bytes: quarter)
        #expect(SealedRules.countedSize(of: items[0].item) == 1024 * 1024)
        _ = try await push(items, to: server.client())
        #expect(try sizes(server) == [4, 4, 1])

        // One that is larger by itself is tried all the same
        items = try Self.made(1, bytes: 5 * 1024 * 1024)
        let large = ScriptedServer { request, _ in Self.store(request) }
        #expect(try await push(items, to: large.client()).results.count == 1)
    }

    /// As `counted_size` in server/src/db/items.rs has it.
    @Test func sizesAreCountedAsTheServerDoes() {
        func size(ancestors: Int = 0, blobs: [String] = [], gone: Bool = false) -> Int {
            SealedRules.countedSize(of: SealedItem(
                kind: "note", id: "é", noteId: nil, rev: "", ancestors: Array(repeating: S.token("a"), count: ancestors),
                blobs: blobs, gone: gone, data: Data(count: 100)
            ))
        }
        #expect(size() == 102 && size(ancestors: 2) == 151 && size(gone: true) == 102)
        #expect(size(blobs: ["ab", "ab"]) == 102 + 2 * (36 + 4 + 2 + 2))
        // Two spellings of one text are two files
        #expect(size(blobs: ["\u{E9}", "e\u{301}"]) == 102 + 2 * (42 + 2) + 2 * (42 + 3))
    }

    @Test func aServerThatTakesLessGetsLess() async throws {
        // An item takes some 1,500 bytes as JSON
        let server = ScriptedServer { request, _ in Self.store(request, maxBytes: 200_000) }
        let client = server.client()
        let items = try Self.made(300, bytes: 1_000)
        let answers = try await push(items, to: client)
        #expect(answers.results.map(\.id) == items.map(\.item.id))
        #expect(Set(answers.summary.map { $0.suffix(8) }) == ["accepted"])
        // 450,000, then halves of 225,000, then quarters that fit
        #expect(try sizes(server) == [300, 150, 75, 75, 150, 75, 75])
        // It isn't asked again
        _ = try await push(items, to: client)
        #expect(try sizes(server).dropFirst(7).allSatisfy { $0 <= 76 })
    }

    @Test(arguments: [413, 400]) func oneItemTheServerDoesntTakeCostsNoOther(_ status: Int) async throws {
        let items = try Self.made(100)
        let bad = items[37].item.id
        let server = ScriptedServer { request, _ in
            guard case .status(400, _, _) = Self.store(request, bad: [bad]) else { return Self.store(request) }
            return .status(status)
        }
        let client = server.client()
        let answers = try await push(items, to: client)
        #expect(answers.results.map(\.id) == items.map(\.item.id))
        let refused = answers.results.filter { if case .refused = $0.outcome { true } else { false } }
        #expect(refused.map(\.id) == [bad])
        #expect(answers.summary[37] == "note \(bad): \(status == 413 ? "tooLarge" : "badRequest")")
        #expect(server.requests.count < 16)
        // The next push is as large as this one was
        #expect(await client.pushBytes == SealedClient.firstPushBytes)
    }

    /// Only what the push itself was answered is about the items.
    @Test func anotherRequestsRefusalCutsNoPush() async throws {
        for status in [400, 413] {
            let server = ScriptedServer(.status(401), .status(status))
            #expect(await error { try await push(Self.made(4), to: server.client()) } == .unexpected(status: status))
            #expect(server.requests.count == 2)
        }
        let server = ScriptedServer(.parts(200, [], headers: ["Content-Length": "\(65 * 1024 * 1024)"]))
        #expect(await error { try await push(Self.made(4), to: server.client()) } == .replyTooLarge)
        #expect(server.requests.count == 1)
    }

    @Test func anItemIsntNamedTwiceInARequest() async throws {
        let server = ScriptedServer { request, _ in Self.store(request) }
        let items = try Self.made(3)
        _ = try await push([items[0], items[1], items[0], items[2]], to: server.client())
        #expect(try sizes(server) == [2, 2])
    }

    /// To Swift these two are the same text, and to the server and the other clients they aren't.
    @Test func namesAreComparedByTheirBytes() async throws {
        let one = try S.items.outgoing(S.version(key: "\(S.noteId):\u{E9}"))
        let other = try S.items.outgoing(S.version(key: "\(S.noteId):e\u{301}"))
        let server = ScriptedServer { request, _ in Self.store(request) }
        let answers = try await push([one, other], to: server.client())
        #expect(server.requests.count == 1 && answers.results.count == 2)

        let wrong = ScriptedServer(try Self.answer(accepted: [Self.taken(other)]))
        #expect(await error { try await push([one], to: wrong.client()) } == .unreadableReply)
        let item = ScriptedServer(.status(200, try Self.json(other.item)))
        #expect(await error { try await item.client().item(kind: "version", id: one.item.id) } == .unreadableReply)
    }

    @Test func aNotesVersionsGoWithIt() async throws {
        func item(_ kind: String, _ id: String, of noteId: String? = nil, megabytes: Double) -> OutgoingItem {
            OutgoingItem(
                item: SealedItem(
                    kind: kind, id: id, noteId: noteId, rev: S.token("a"), ancestors: [], blobs: [], gone: false,
                    data: Data(count: Int(megabytes * 1024 * 1024))
                ),
                token: S.token("a")
            )
        }
        func requests(_ items: [OutgoingItem]) async throws -> [[String]] {
            let server = ScriptedServer { request, _ in Self.store(request) }
            _ = try await push(items, to: server.client())
            return try server.requests.map { request in
                guard case .array(let items)? = try request.json()["items"] else { return [] }
                return items.map { item in
                    guard case .string(let id)? = SealedFixtures.field("id", of: item) else { return "" }
                    return id
                }
            }
        }
        #expect(try await requests([
            item("note", "a", megabytes: 1), item("version", "a:1", of: "a", megabytes: 2),
            item("note", "b", megabytes: 0.5), item("version", "b:1", of: "b", megabytes: 1),
            item("search", "c", megabytes: 0.1),
        ]) == [["a", "a:1"], ["b", "b:1", "c"]])
        // Too much for one request, so in as few as it takes
        #expect(try await requests([
            item("note", "a", megabytes: 3), item("version", "a:1", of: "a", megabytes: 0.5),
            item("version", "a:2", of: "a", megabytes: 3), item("version", "a:3", of: "a", megabytes: 0.5),
        ]) == [["a", "a:1"], ["a:2", "a:3"]])
    }

    /// What went before is done, and is known to be.
    @Test func aFailureComesAfterTheAnswersBeforeIt() async throws {
        let server = ScriptedServer { request, count in count < 2 ? Self.store(request) : .status(507) }
        let answers = Answers()
        let failure = await error {
            try await server.client().pushItems(Self.made(4_000)) { answers.add($0) }
        }
        #expect(failure == .storageQuotaExceeded)
        #expect(answers.results.count == 2_000 && server.requests.count == 3)
    }

    @Test func whatTheCallerThrowsEndsThePush() async throws {
        struct Locked: Error {}
        let server = ScriptedServer { request, _ in Self.store(request) }
        await #expect(throws: Locked.self) {
            try await server.client().pushItems(Self.made(4_000)) { _ in throw Locked() }
        }
        #expect(server.requests.count == 1)
    }

    // MARK: - Files

    @Test(arguments: [200, 201]) func aFileGoesUpSealedAndComesBack(_ status: Int) async throws {
        let file = Data("the file itself".utf8)
        let sent = ScriptedServer(.status(status))
        try await sent.client().putFile(id: S.fileId) { file }
        let sealed = try #require(sent.requests.first).body
        #expect(sealed.count == file.count + 29 && sealed.first == 2 && sealed.range(of: file) == nil)

        let kept = ScriptedServer(.parts(200, [sealed]))
        #expect(try await kept.client().file(id: S.fileId) == file)
        // Under another name, under another key, or altered: a fault, and not a missing file
        #expect(await error { try await kept.client().file(id: S.noteId) } == .unverifiedFile)
        let otherKeys = try SyncKeys(syncKey: Data(repeating: 4, count: 32))
        #expect(await error { try await kept.client(keys: otherKeys).file(id: S.fileId) } == .unverifiedFile)
        for broken in [Data(), sealed.dropLast(), file] {
            let server = ScriptedServer(.parts(200, [broken]))
            #expect(await error { try await server.client().file(id: S.fileId) } == .unverifiedFile)
        }
    }

    @Test func onlyThoseTwoSayThatAFileIsHeld() async {
        for (reply, expected) in [
            (Reply.status(202), SealedSyncError.unreadableReply), (.status(204), .unreadableReply),
            (.status(413), .tooLarge), (.status(400), .badRequest), (.status(507), .storageQuotaExceeded),
        ] {
            let client = ScriptedServer(reply).client()
            #expect(await error { try await client.putFile(id: S.fileId) { Data() } } == expected)
        }
    }

    @Test func aFileThatCantBeReadHereIsTheCallersError() async {
        struct Unreadable: Error {}
        let server = ScriptedServer(.status(201))
        await #expect(throws: Unreadable.self) {
            try await server.client().putFile(id: S.fileId) { throw Unreadable() }
        }
        #expect(server.requests.isEmpty)
    }

    // MARK: - Nothing secret

    @Test func noErrorSaysWhatWasSentOrAnswered() async throws {
        let secrets = ["the api key", "photo", "c2VjcmV0", Self.keyId, S.noteId, "Dear", "the server said"]
        func shown(_ value: Any) -> String {
            var text = "\(value) \(String(reflecting: value)) "
            dump(value, to: &text)
            if let error = value as? any Error { text += error.localizedDescription + "\(error as NSError)" }
            return text
        }
        let body = #"{"error":"the server said photo","code":"c2VjcmV0","keyId":"\#(Self.keyId)"}"#
        for reply in [400, 401, 403, 404, 409, 413, 500, 503, 200].map({ Reply.status($0, body) })
            + [.failure(.badServerResponse), .redirect("https://photo.example/\(S.noteId)")] {
            let client = ScriptedServer(reply).client()
            let errors = [
                await error { try await client.vault() }, await error { try await client.pull(cursor: "photo") },
                await error { try await client.item(kind: "note", id: S.noteId) },
                await error { try await client.file(id: S.noteId) },
            ]
            for case let error? in errors where error != .unverifiedFile {
                let text = shown(error)
                #expect(!secrets.contains(where: text.contains), "\(text)")
            }
        }
        // The wrapped key could be put to a guess of the password
        let vault = try await ScriptedServer(.status(200, Self.vaultJSON)).client().vault()
        let key = try #require(vault.key)
        #expect(!shown(vault).contains("c2VjcmV0") && !shown(key).contains("c2VjcmV0"))
    }
}

/// What a push has to be, for the server and for the other clients: checked from the request
/// alone and the shared rules, not from what this client meant to send.
enum SealedRequestRules {
    /// Returns how many items it has.
    static func check(_ request: [String: JSONValue], keys: SyncKeys, generation: Int64) throws -> Int {
        #expect(Set(request.keys) == ["generation", "keyId", "items"])
        #expect(request["generation"] == .integer(generation) && request["keyId"] == .string(keys.keyId))
        guard case .array(let items)? = request["items"] else { throw BodyRefusal.field("items") }
        #expect((1...1_000).contains(items.count))
        for case .object(let item) in items { try check(item, keys) }
        return items.count
    }

    private static func check(_ item: [String: JSONValue], _ keys: SyncKeys) throws {
        func text(_ name: String) throws -> String {
            guard case .string(let text)? = item[name] else { throw BodyRefusal.field(name) }
            return text
        }
        func texts(_ value: JSONValue?) throws -> [String] {
            guard case .array(let list)? = value else { throw BodyRefusal.unreadable }
            return try list.map {
                guard case .string(let text) = $0 else { throw BodyRefusal.unreadable }
                return text
            }
        }
        #expect(Set(item.keys) == ["kind", "id", "noteId", "rev", "ancestors", "blobs", "gone", "data"])
        let kind = try #require(BodyItem.Kind(rawValue: text("kind")))
        let id = try text("id"), rev = try text("rev")
        let data = try #require(try Data(base64Encoded: text("data")))
        #expect((1...200).contains(id.utf8.count) && data.count >= 29)

        // Opens under its name, and is read as the body fixture says, `rev` and id included
        let opened = Data(try keys.openItem(ItemName(kind: kind.rawValue, id: id, rev: rev), data).utf8)
        _ = try SealedBody.read(BodyItem(kind: kind, id: id, rev: rev), opened, keys: keys)
        let body = try JSONDecoder().decode([String: JSONValue].self, from: opened)

        let ancestors = try texts(item["ancestors"]), blobs = try texts(item["blobs"])
        #expect(item["noteId"] == (kind == .version ? body["noteId"] : .null))
        #expect(item["gone"] == .bool(body["gone"] != nil))
        let chain = try kind == .version ? [] : texts(body["hashChain"]).dropFirst()
        let earlier = try chain.map { try keys.revisionId(kind == .search ? .search : .note, id: id, token: $0) }
        #expect(ancestors == earlier)
        guard case .array(let attachments)? = body["attachments"] else {
            #expect(blobs.isEmpty)
            return
        }
        #expect(attachments.compactMap { SealedFixtures.field("id", of: $0) } == blobs.map(JSONValue.string))
    }
}
