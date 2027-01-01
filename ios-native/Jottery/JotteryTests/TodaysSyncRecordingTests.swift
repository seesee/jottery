import CryptoKit
import Foundation
import GRDB
import os
import Testing

@testable import Jottery

/// A server of version 1 that takes everything, and keeps every request as it came.
private final class RecordingServer: URLProtocol, @unchecked Sendable {
    struct Request: Sendable { let method, url: String, headers: [String: String], body: Data }

    static let requests = OSAllocatedUnfairLock(initialState: [Request]())
    /// What the next pull brings. Nothing, once it has been asked for.
    static let waiting = OSAllocatedUnfairLock(initialState: Data?.none)

    override class func canInit(with request: URLRequest) -> Bool { true }
    override class func canonicalRequest(for request: URLRequest) -> URLRequest { request }
    override func stopLoading() {}

    override func startLoading() {
        let body = Self.body(of: request)
        let url = request.url!
        Self.requests.withLock {
            $0.append(Request(
                method: request.httpMethod ?? "", url: url.absoluteString, headers: request.allHTTPHeaderFields ?? [:], body: body
            ))
        }
        let (status, answer) = Self.answer(request.httpMethod ?? "", url.path, body)
        let response = HTTPURLResponse(url: url, statusCode: status, httpVersion: "HTTP/1.1", headerFields: nil)!
        client?.urlProtocol(self, didReceive: response, cacheStoragePolicy: .notAllowed)
        client?.urlProtocol(self, didLoad: answer)
        client?.urlProtocolDidFinishLoading(self)
    }

    private static func answer(_ method: String, _ path: String, _ body: Data) -> (Int, Data) {
        func json(_ value: Any) -> Data { try! JSONSerialization.data(withJSONObject: value) }
        let time = "2026-05-09T10:00:00.000Z"
        switch "\(method) \(path)" {
        case "POST /api/v1/sync/push":
            let asked = (try? JSONSerialization.jsonObject(with: body)) as? [String: Any]
            let notes = asked?["notes"] as? [[String: Any]] ?? []
            return (200, json([
                "accepted": notes.map { ["id": $0["id"]!, "serverVersion": 1, "syncedAt": time] }, "rejected": [Any](),
            ]))
        case "POST /api/v1/sync/pull":
            let nothing = json([
                "notes": [Any](), "attachments": [Any](), "versions": [Any](), "syncedAt": time, "hasMore": false, "nextCursor": "2",
            ])
            return (200, waiting.withLock { let page = $0; $0 = nil; return page } ?? nothing)
        case "PUT /api/v1/auth/wrapped-key": return (200, Data())
        default: return (404, Data())
        }
    }

    private static func body(of request: URLRequest) -> Data {
        if let body = request.httpBody { return body }
        guard let stream = request.httpBodyStream else { return Data() }
        stream.open()
        defer { stream.close() }
        var (data, buffer) = (Data(), [UInt8](repeating: 0, count: 4096))
        while true {
            let count = stream.read(&buffer, maxLength: buffer.count)
            guard count > 0 else { return data }
            data.append(buffer, count: count)
        }
    }
}

/// Requests and rows as text, with what is encrypted opened, and what is made up anew each time (ids, hashes,
/// and the time of now) named in the order in which it's first seen.
private struct Transcript {
    let key: SymmetricKey
    private var names: [String: String] = [:]
    private var counts: [String: Int] = [:]
    private(set) var lines: [String] = []
    /// "table.column value", which aren't in the lines, and those of them that there were.
    private let wanted: Set<String>
    private(set) var leftOut: Set<String> = []

    init(key: SymmetricKey, leavingOut wanted: Set<String>) { (self.key, self.wanted) = (key, wanted) }

    mutating func name(_ id: String, _ name: String) { names[id] = name }

    mutating func add(_ request: RecordingServer.Request) throws {
        lines.append("\(request.method) \(shown(request.url))")
        for (header, value) in request.headers.sorted(by: { $0.key < $1.key }) {
            // Random bytes aren't always as long in JSON, where a slash takes two
            lines.append("  \(header): \(header == "Content-Length" ? "(length)" : shown(value))")
        }
        guard !request.body.isEmpty, let body = try JSONSerialization.jsonObject(with: request.body) as? [String: Any] else { return }
        for (field, value) in body.sorted(by: { $0.key < $1.key }) {
            guard let list = value as? [Any], !list.isEmpty else {
                lines.append("  \(field) = \(shown(value))")
                continue
            }
            var items: [String] = []
            for item in list { items.append("  \(field) + \(shown(item))") }
            // Out of a set
            lines += field.hasPrefix("known") ? items.sorted() : items
        }
    }

    /// Every table with a row in it. What is null isn't said.
    mutating func add(_ db: DatabaseManager) throws {
        let tables = try db.dbPool.read { db in
            try String.fetchAll(db, sql: """
                SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%' AND name NOT LIKE 'grdb_%' ORDER BY name
                """).map { ($0, try Row.fetchAll(db, sql: "SELECT * FROM \($0) ORDER BY rowid")) }
        }
        for (table, rows) in tables {
            for row in rows {
                var columns: [String] = []
                for (column, value) in row.sorted(by: { $0.0 < $1.0 }) {
                    switch value.storage {
                    case .null: continue
                    case .int64(let number): columns.append("\(column) \(number)")
                    case .double(let number): columns.append("\(column) \(number)")
                    case .blob(let data): columns.append("\(column) \(shown(String(decoding: data, as: UTF8.self)))")
                    case .string(let text):
                        // Salts, and the vault's key under the password, which aren't the notes'
                        let isRandom = ["salt", "device_salt", "local_wrapped_master", "server_key_seen"].contains(column)
                        columns.append("\(column) \(isRandom ? "(random)" : shown(text))")
                    }
                }
                let new = columns.filter { wanted.contains("\(table).\($0)") }
                leftOut.formUnion(new.map { "\(table).\($0)" })
                columns.removeAll(where: new.contains)
                lines.append("  \(table): \(columns.joined(separator: ", "))")
            }
        }
    }

    mutating func step(_ name: String) { lines.append("== \(name)") }

    private mutating func shown(_ value: Any) -> String {
        switch value {
        case let object as [String: Any]:
            var fields: [String] = []
            for (field, value) in object.sorted(by: { $0.key < $1.key }) { fields.append("\(field) \(shown(value))") }
            return "{\(fields.joined(separator: ", "))}"
        case let list as [Any]:
            var items: [String] = []
            for item in list { items.append(shown(item)) }
            return "[\(items.joined(separator: ", "))]"
        case let number as NSNumber:
            return CFGetTypeID(number) == CFBooleanGetTypeID() ? (number.boolValue ? "true" : "false") : "\(number)"
        case let text as String: return shown(text)
        default: return "null"
        }
    }

    private mutating func shown(_ text: String) -> String {
        if let sealed = try? CryptoService.parseEncryptedJSON(text) {
            guard let opened = try? CryptoService.decrypt(sealed, key: key) else { return "sealed(under another key)" }
            return "sealed(\(named(String(decoding: opened, as: UTF8.self))))"
        }
        if let data = Data(base64Encoded: text), (try? CryptoService.parseEncryptedJSON(String(decoding: data, as: UTF8.self))) != nil {
            return "base64 \(shown(String(decoding: data, as: UTF8.self)))"
        }
        if text.hasPrefix("[") || text.hasPrefix("{"), let value = try? JSONSerialization.jsonObject(with: Data(text.utf8)) {
            return "json \(shown(value))"
        }
        return named(text)
    }

    private mutating func named(_ text: String) -> String {
        var (rest, result) = (Substring(text), "")
        let made = #/[A-Za-z0-9+\/]{43}=|[0-9a-fA-F]{8}(?:-[0-9a-fA-F]{4}){3}-[0-9a-fA-F]{12}|[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9:.]+Z/#
        while let match = rest.firstMatch(of: made) {
            result += rest[..<match.range.lowerBound] + name(of: String(match.output))
            rest = rest[match.range.upperBound...]
        }
        return (result + rest).replacing("\n", with: "\\n")
    }

    private mutating func name(of made: String) -> String {
        if made.contains(":") { return made.hasPrefix("2026-05") ? made : "(now)" }
        if let name = names[made] { return name }
        let kind = made.hasSuffix("=") ? "hash" : "id"
        counts[kind, default: 0] += 1
        let name = "(\(kind) \(counts[kind]!))"
        names[made] = name
        return name
    }
}

/// A device that hasn't joined a sealed account sends and stores what the last release without one did, but
/// for repairs that are meant for it as well. `TodaysSync.recording.txt` is what v1.6.2 made of this very
/// test: run there with `RECORD_TODAY` set to a path, it writes the file.
@Suite(.serialized)
@MainActor
struct TodaysSyncRecordingTests {

    /// The wanted differences, all of them: columns from after that release, which hold what nobody has set.
    /// Nothing that is sent is any different, and the new tables have no row.
    private static let wanted: Set<String> = [
        // Whether a sealed account has the version, which is how joining sends the history
        "note_versions.sent 0",
        // What a deletion is to other devices of a sealed account, and whether joining has brought the item
        "notes.deleted_elsewhere 0", "notes.only_binned 0", "notes.is_brought 0", "saved_searches.is_brought 0",
        // By which a device knows the account's key again that it still owes a change of the password
        "sync_metadata.server_key_seen (random)",
    ]

    @Test(.timeLimit(.minutes(5))) func aDeviceThatHasNotJoinedSendsAndStoresWhatItAlwaysHas() async throws {
        let transcript = try await transcript()
        if let path = ProcessInfo.processInfo.environment["RECORD_TODAY"] {
            try Data((transcript.lines.joined(separator: "\n") + "\n").utf8).write(to: URL(filePath: path))
            return
        }
        let file = URL(filePath: #filePath).deletingLastPathComponent().appending(path: "TodaysSync.recording.txt")
        let recorded = try String(contentsOf: file, encoding: .utf8).split(separator: "\n").map(String.init)
        for (number, (line, then)) in zip(transcript.lines, recorded).enumerated() {
            #expect(line == then, "line \(number + 1)")
        }
        #expect(transcript.lines.count == recorded.count)
        #expect(transcript.leftOut == Self.wanted, "what is no longer a difference has no place in the list")
    }

    private func transcript() async throws -> Transcript {
        let state = try TestVaults.makeState()
        try await state.createVault(password: MadeUp.password)
        let key = try #require(state.keyManager.masterKey)
        let sync = try #require(state.syncRepo)
        try sync.beginAccount(userId: MadeUp.userId)
        state.settings.syncEnabled = true
        let configuration = URLSessionConfiguration.ephemeral
        configuration.protocolClasses = [RecordingServer.self]
        let client = SyncClient(endpoint: MadeUp.server, apiKey: "device-key", configuration: configuration)
        state.syncClient = client
        let (notes, files) = (try #require(state.noteRepo), try #require(state.attachmentRepo))
        let searches = try #require(state.savedSearchRepo)
        let service = SyncService(
            syncClient: client, noteRepo: notes, syncRepo: sync, versionRepo: try #require(state.versionRepo), attachmentRepo: files,
            savedSearchRepo: searches, key: key
        )
        RecordingServer.requests.withLock { $0 = [] }
        defer { RecordingServer.requests.withLock { $0 = [] } }

        var result = Transcript(key: key, leavingOut: Self.wanted)
        func file(_ text: String) throws -> AttachmentRef {
            let (ref, blob) = try AttachmentRepository.seal(Data(text.utf8), filename: "\(text).txt", mimeType: "text/plain", key: key)
            try files.storeBlob(id: ref.id, mimeType: ref.mimeType, size: ref.size, data: blob)
            result.name(ref.id, "(file \(text))")
            return ref
        }
        func edit(_ id: String, _ text: String) throws {
            var note = try #require(try notes.get(id: id, key: key))
            note.content = text
            try notes.update(note, key: key)
        }
        func ends(_ step: String) throws {
            result.step(step)
            for request in RecordingServer.requests.withLock({ let all = $0; $0 = []; return all }) { try result.add(request) }
            try result.add(#require(state.db))
        }

        // The ids in the order in which they are made, so that they're the same in every run
        let plan = try notes.create(content: "The plan\nfirst", tags: ["Work", "home"], attachments: [file("one"), file("two")], key: key).id
        let list = try notes.create(content: "# List", tags: ["work"], syntaxLanguage: "markdown", key: key).id
        let (binned, gone) = (try notes.create(content: "In the bin", key: key).id, try notes.create(content: "For good", key: key).id)
        for (id, name) in [(plan, "(plan)"), (list, "(list)"), (binned, "(binned)"), (gone, "(gone)")] { result.name(id, name) }
        try edit(plan, "The plan\nsecond")
        try edit(plan, "The plan\nthird")
        try notes.togglePin(id: list)
        try notes.softDelete(id: binned)
        let search = try searches.create(name: "Plans", query: "#work", key: key).id
        let other = try searches.create(name: "Others", query: "-#work", key: key).id
        result.name(search, "(search)")
        result.name(other, "(other search)")

        let theirs = "7d0f8f0e-3c1b-4c55-9d52-2f6a1c0e7a77"
        result.name(theirs, "(theirs)")
        let hash = Data(repeating: 7, count: 32).base64EncodedString()
        result.name(hash, "(their hash)")
        func sealed(_ text: String) throws -> String { try CryptoService.serializeEncryptedJSON(CryptoService.encryptText(text, key: key)) }
        let page: [String: Any] = [
            "notes": [[
                "id": theirs, "createdAt": "2026-05-01T10:00:00.000Z", "modifiedAt": "2026-05-02T10:00:00.000Z",
                "content": try sealed("Another device's"), "tags": [Any](), "attachments": [Any](), "pinned": true, "archived": false,
                "deleted": false, "version": 2, "wordWrap": true, "syntaxLanguage": "markdown", "contentHash": hash, "hashChain": [hash],
            ]],
            "versions": [[
                "versionKey": "\(theirs)-1", "noteId": theirs, "version": 1, "createdAt": "2026-05-01T10:00:00.000Z",
                "syncedAt": "2026-05-01T10:00:00.000Z", "content": try sealed("What it was"), "tags": [Any](), "attachments": [Any](),
                "pinned": false, "deleted": false, "contentHash": hash,
            ]],
            "attachments": [Any](), "syncedAt": "2026-05-09T10:00:00.000Z", "hasMore": false, "nextCursor": "1",
        ]
        let waiting = try JSONSerialization.data(withJSONObject: page)
        RecordingServer.waiting.withLock { $0 = waiting }
        _ = try await service.sync()
        try ends("The first sync")

        try edit(plan, "The plan\nfourth")
        try edit(theirs, "Another device's, and mine")
        try notes.addAttachment(noteId: list, ref: file("three"), key: key)
        try notes.permanentlyDelete(id: gone)
        try searches.update(id: search, name: "All plans", query: "#work", key: key)
        try searches.delete(id: other)
        _ = try await service.sync()
        try ends("After changes, and a deletion for good")

        try await state.changePassword(currentPassword: MadeUp.password, newPassword: MadeUp.nextPassword)
        // It goes up in the background, and is then marked as sent
        func isSent() throws -> Bool { try sync.getMetadata().map { $0.serverKeyOpened && $0.pendingWrappedKey == nil } == true }
        while try !isSent() { await Task.yield() }
        _ = try await service.sync()
        try ends("After a new password")

        try await service.forceFullSync()
        try ends("Everything once more")
        return result
    }
}
