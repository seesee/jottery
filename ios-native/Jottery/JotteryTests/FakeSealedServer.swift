import Foundation
import os

@testable import Jottery

/// An item as it is on the wire, whatever is in it.
struct WireItem: Codable, Equatable, Sendable {
    var kind = "note"
    var id = UUID().uuidString.lowercased()
    var noteId: String?
    var rev = SyncKeys.newToken()
    /// Newest first.
    var ancestors: [String] = []
    var blobs: [String] = []
    var gone = false
    var data = WireItem.bytes(29)

    var name: String { "\(kind) \(id)" }
    var isVersion: Bool { kind == "version" }

    static func bytes(_ count: Int) -> String { Data(count: count).base64EncodedString() }
}

/// An account with a vault, and a device's key for it.
struct TestAccount: Sendable {
    let endpoint, apiKey: String
    let generation: Int
    let keyId: String
    var userId = "a-user"
}

/// A server of version 2 of the sync protocol, in memory. It does what docs/sync-protocol.md
/// says: SealedAcceptance.swift holds it to that, and the real server to the same. A test can
/// also have it misbehave, through `before`, `after` and what it stores.
final class FakeSealedServer: Sendable {
    typealias Request = ScriptedServer.Request
    typealias Reply = ScriptedServer.Reply

    struct Vault: Sendable {
        struct Held: Sendable { var item: WireItem, seq: Int }

        var state = "ready"
        var generation = 1
        var keyId = ChangeVault.syncKeys.keyId
        var wrappedKey = "opaque"
        var keyWrites = 1
        var keyUpdatedAt: String { "write \(keyWrites)" }
        /// By name.
        var items: [String: Held] = [:]
        var blobs: [String: Data] = [:]
        var inboxCount = 0
        var seq = 0
        var move: Move?
        /// The highest generation that the account or a move of it has had.
        var highest = 0
        /// What a `legacy` account holds, and whether this was one.
        var old: OldAccount?
        var hasMoved = false

        var inOrder: [Held] { items.values.sorted { $0.seq < $1.seq } }

        /// Another device than any of the test's is moving the account.
        var isMoving: Bool {
            get { move != nil }
            set { move = newValue ? Move(moveId: "a-move", by: "nobody", generation: generation + 1, activeAt: Move.start) : nil }
        }

        mutating func store(_ item: WireItem) {
            seq += 1
            items[item.name] = Held(item: item, seq: seq)
        }

        mutating func write(_ wrapped: String) {
            wrappedKey = wrapped
            keyWrites += 1
        }

        /// As its owner has the notes deleted, or before it has any.
        mutating func empty(at generation: Int) { self = Vault(state: "empty", generation: generation, keyId: "", seq: seq) }
    }

    /// A new copy on its way, beside the one in use.
    struct Move: Sendable {
        static let start = Date(iso8601: "2026-06-01T12:00:00.000Z")!

        let moveId: String
        /// The API key of the device.
        let by: String
        let generation: Int
        var activeAt: Date
        var items: [String: WireItem] = [:]
        var blobs: [String: Data] = [:]
    }

    struct State: Sendable {
        /// Only the time since a move was heard of matters.
        var now = Move.start
        var moves = 0
        /// Over which no copy may go, but for twice what the account takes.
        var quota = Int.max
        var vaults: [String: Vault] = [:]
        /// The vault of each API key.
        var devices: [String: String] = [:]
        /// Over its quota: it takes deletions, and what it holds already.
        var isFull = false
        /// How many items a page has at most, whatever was asked for.
        var pageLimit = 500
        /// Of a push of more than one item, and of a file.
        var uploadLimit = 5 * 1024 * 1024
        /// Without version 2, or without the account's approval.
        var isOld = false
        var isDisabled = false
        /// Whether it accepts first keys and moves.
        var isSealedSyncOn = true
        /// Items that it refuses with a 400, by themselves or with others.
        var isBad: @Sendable (WireItem) -> Bool = { _ in false }
        /// The same with a 413, in a move.
        var isTooLarge: @Sendable (WireItem) -> Bool = { _ in false }
        /// Versions that it passes over though it has the note.
        var isSkipped: @Sendable (WireItem) -> Bool = { _ in false }
        /// Answers in place of the server, before anything is stored.
        var before: @Sendable (Request) -> Reply? = { _ in nil }
        /// Sees an answer before the client does, and can change or lose it.
        var after: @Sendable (Request, Reply) -> Reply? = { _, _ in nil }
    }

    private let state = OSAllocatedUnfairLock(initialState: State())
    private let transport: ScriptedServer

    init() {
        let state = state
        transport = ScriptedServer { request, _ in
            let (before, after) = state.withLock { ($0.before, $0.after) }
            // Outside the lock: they can look at the server, and change it
            let reply = before(request) ?? state.withLock { $0.answer(request) }
            return after(request, reply) ?? reply
        }
        LettingGo.hooks?.atEnd {
            state.withLock { state in
                (state.before, state.after) = ({ _ in nil }, { _, _ in nil })
                (state.isBad, state.isSkipped, state.isTooLarge) = ({ _ in false }, { _ in false }, { _ in false })
            }
        }
    }

    var endpoint: String { "https://\(transport.host)" }
    var configuration: URLSessionConfiguration { transport.configuration }
    /// Every request that arrived, in order.
    var requests: [Request] { transport.requests }
    /// Waits until `before` and `after` have returned for every request, also for those that were given up.
    func hasAnswered() async { await transport.hasAnswered() }

    @discardableResult
    func change<Value: Sendable>(_ change: @Sendable (inout State) throws -> Value) rethrows -> Value {
        try state.withLock(change)
    }

    /// A new account with a vault, or another device of one.
    func account(like other: TestAccount? = nil) -> TestAccount {
        state.withLock { state in
            let apiKey = "key-\(state.devices.count + 1)"
            let vaultId = other.flatMap { state.devices[$0.apiKey] } ?? apiKey
            state.devices[apiKey] = vaultId
            let vault = state.vaults[vaultId, default: Vault()]
            state.vaults[vaultId] = vault
            return TestAccount(
                endpoint: "https://\(transport.host)", apiKey: apiKey, generation: vault.generation, keyId: vault.keyId,
                userId: "user of \(vaultId)"
            )
        }
    }

    /// What the server holds, to look at or to change behind the client's back.
    @discardableResult
    func vault<Value: Sendable>(of account: TestAccount, _ use: @Sendable (inout Vault) throws -> Value) rethrows -> Value {
        try state.withLock { try use(&$0.vaults[$0.devices[account.apiKey]!]!) }
    }

    func vault(of account: TestAccount) -> Vault { vault(of: account) { $0 } }

    /// Put an item there whatever it was built on, at the end of the sequence.
    func plant(_ item: WireItem, in account: TestAccount) { vault(of: account) { $0.store(item) } }

    func held(_ kind: String, _ id: String, in account: TestAccount) -> WireItem? {
        vault(of: account).items["\(kind) \(id)"]?.item
    }

    /// Do what was asked, and have nobody hear the answer: a request that the client gave up before the server got to it.
    @discardableResult
    func carryOut(_ request: Request) -> Reply { state.withLock { $0.answer(request) } }

    func revoke(_ account: TestAccount) { change { $0.devices[account.apiKey] = nil } }
}

extension ScriptedServer.Request {
    /// The path without `/api` and without the query, its parts not escaped.
    var route: [String] {
        URLComponents(string: url)?.percentEncodedPath.split(separator: "/", omittingEmptySubsequences: false)
            .dropFirst(2).map { $0.removingPercentEncoding ?? "" } ?? []
    }

    /// Such as `v2/sync/push`, or `v2/blobs` without which.
    var name: String { route.prefix(route.dropFirst().first == "sync" ? 3 : 2).joined(separator: "/") }

    var query: [String: String] {
        let items = URLComponents(string: url)?.queryItems ?? []
        return Dictionary(items.map { ($0.name, $0.value ?? "") }) { first, _ in first }
    }

    var apiKey: String { String((headers["Authorization"] ?? "").dropFirst("Bearer ".count)) }

    /// The body of a `PUT /vault/key`.
    var keyWrite: FakeSealedServer.KeyBody? { try? JSONDecoder().decode(FakeSealedServer.KeyBody.self, from: body) }

    var pushed: [WireItem] { (try? JSONDecoder().decode(FakeSealedServer.PushBody.self, from: body))?.items ?? [] }
}

// MARK: - Answering

extension FakeSealedServer {
    struct VaultName: Decodable { let generation: Int, keyId: String }
    struct PushBody: Decodable { let items: [WireItem] }
    struct PullBody: Decodable { let cursor: String, limit: Int? }
    struct KeyBody: Decodable { let generation: Int, keyId, wrappedKey: String, replace: Bool? }

    static let pageBytes = 16 * 1024 * 1024
    static let maxItemBytes = 11 * 1024 * 1024

    static func json(_ value: some Encodable, status: Int = 200) -> Reply {
        .parts(status, [try! JSONEncoder().encode(value)])
    }

    static func isSuccess(_ reply: Reply) -> Bool {
        switch reply {
        case .parts(200..<300, _, _), .status(200..<300, _, _): true
        default: false
        }
    }

    static func refuse(_ status: Int, _ code: String? = nil) -> Reply {
        json(["error": "refused"].merging(code.map { ["code": $0] } ?? [:]) { $1 }, status: status)
    }

    /// As the server counts: its data, its chain, and two rows for each file it names.
    static func size(of item: WireItem) -> Int {
        let link = 36 + item.kind.utf8.count + item.id.utf8.count
        let files = item.gone ? 0 : Set(item.blobs).reduce(0) { $0 + 2 * (link + $1.utf8.count) }
        let ancestors = item.ancestors.isEmpty ? 2 : 25 * item.ancestors.count + 1
        return dataCount(item) + ancestors + files
    }

    private static func dataCount(_ item: WireItem) -> Int { Data(base64Encoded: item.data)?.count ?? 0 }

    /// The status that an item by itself is refused with.
    static func fault(of item: WireItem) -> Int? {
        let isKind = (1...20).contains(item.kind.count) && item.kind.utf8.allSatisfy { (97...122).contains($0) }
        let isFine = isKind && SealedRules.isId(item.id) && item.noteId.map(SealedRules.isId) != false
            && !(item.isVersion && (item.noteId == nil || item.gone))
            && ([item.rev] + item.ancestors).allSatisfy(SealedRules.isRev) && item.blobs.allSatisfy(SealedRules.isId)
            && dataCount(item) >= 29
        if !isFine { return 400 }
        return dataCount(item) > maxItemBytes ? 413 : nil
    }
}

extension FakeSealedServer.State {
    typealias Fake = FakeSealedServer

    mutating func answer(_ request: Fake.Request) -> Fake.Reply {
        let route = request.route
        guard let device = devices[request.apiKey], var vault = vaults[device] else { return Fake.refuse(401) }
        if isDisabled { return Fake.refuse(403) }
        if route == ["v1", "sync", "status"] {
            return Fake.json(SyncStatusResponse(
                clientId: device, deviceName: "test", serverLastModified: "then", noteCount: vault.old?.noteCount ?? 0
            ))
        }
        if route.first == "v1", var old = vault.old {
            defer {
                vault.old = old
                vaults[device] = vault
            }
            return old.answer(request) ?? Fake.refuse(404)
        }
        if route.first == "v1", vault.hasMoved { return Fake.refuse(426, "update_required") }
        // As an older server answers its unknown paths
        if isOld, route.first == "v2" { return Fake.refuse(401) }
        if route == ["v2", "vault"] { return standing(of: vault, to: request.apiKey) }
        if route == ["v2", "vault", "key"] {
            defer { vaults[device] = vault }
            return putKey(request, to: &vault)
        }
        if route.starts(with: ["v2", "vault", "next"]) {
            defer { vaults[device] = vault }
            return moving(request, Array(route.dropFirst(3)), &vault)
        }

        guard let named = request.body.isEmpty || request.method == "PUT"
            ? Int(request.query["generation"] ?? "").map({ (generation: $0, keyId: request.query["keyId"]) })
            : (try? JSONDecoder().decode(Fake.VaultName.self, from: request.body)).map({ ($0.generation, $0.keyId) }),
            vault.state == "ready", named.generation == vault.generation, named.keyId == vault.keyId else {
            return Fake.refuse(409, "vault_changed")
        }
        defer { vaults[device] = vault }

        switch (request.method, route.dropFirst().first, route.count) {
        case ("PUT", "blobs", 3): return put(request.body, as: route[2], in: &vault)
        case ("GET", "blobs", 3): return vault.blobs[route[2]].map { .parts(200, [$0]) } ?? Fake.refuse(404)
        case ("HEAD", "blobs", 3): return .status(vault.blobs[route[2]] == nil ? 404 : 200)
        case ("GET", "items", 4): return vault.items["\(route[2]) \(route[3])"].map { Fake.json($0.item) } ?? Fake.refuse(404)
        case ("POST", "sync", 3) where route[2] == "push":
            return (try? JSONDecoder().decode(Fake.PushBody.self, from: request.body)).map { push($0.items, to: &vault) }
                ?? Fake.refuse(400)
        case ("POST", "sync", 3) where route[2] == "pull":
            return (try? JSONDecoder().decode(Fake.PullBody.self, from: request.body)).map { [pageLimit] in Self.page($0, of: vault, atMost: pageLimit) }
                ?? Fake.refuse(400)
        default: return Fake.refuse(404)
        }
    }

    func putKey(_ request: Fake.Request, to vault: inout Fake.Vault) -> Fake.Reply {
        let ifMatch = request.headers["If-Match"]?.trimmingCharacters(in: ["\""])
        guard request.method == "PUT", let body = request.keyWrite, (1...Int(FieldRules.maxWhole)).contains(body.generation),
              SealedRules.isRev(body.keyId), !body.wrappedKey.isEmpty, ifMatch != nil || body.replace != nil else { return Fake.refuse(400) }
        guard body.wrappedKey.utf8.count <= 8_192 else { return Fake.refuse(413) }
        let isFirst = ifMatch == nil && body.replace == false
        if isFirst, vault.state == "empty", body.generation >= vault.generation {
            guard isSealedSyncOn else { return Fake.refuse(403, "sealed_sync_off") }
            guard !vault.isMoving else { return refusal(by: vault.move!) }
            (vault.state, vault.generation, vault.keyId) = ("ready", body.generation, body.keyId)
        } else {
            guard vault.state == "ready", body.generation == vault.generation, body.keyId == vault.keyId else {
                return Fake.refuse(409, "vault_changed")
            }
            guard !isFirst, ifMatch == nil || ifMatch == vault.keyUpdatedAt else { return Fake.refuse(409, "key_changed") }
        }
        vault.write(body.wrappedKey)
        struct Written: Encodable { let generation: Int, keyUpdatedAt: String }
        return Fake.json(Written(generation: vault.generation, keyUpdatedAt: vault.keyUpdatedAt))
    }

    func standing(of vault: Fake.Vault, to apiKey: String) -> Fake.Reply {
        struct Move: Encodable { let device: String?, startedAt = "then", lastActivity: String, mine: Bool }
        struct Standing: Encodable {
            let state: String, generation: Int
            let keyId, wrappedKey, keyUpdatedAt: String?
            let move: Move?
            let sealedSync: Bool

            enum CodingKeys: String, CodingKey { case state, generation, keyId, wrappedKey, keyUpdatedAt, move, sealedSync }

            func encode(to encoder: Encoder) throws {
                var fields = encoder.container(keyedBy: CodingKeys.self)
                try fields.encode(state, forKey: .state)
                try fields.encode(generation, forKey: .generation)
                // Null, not left out
                try fields.encode(keyId, forKey: .keyId)
                try fields.encode(wrappedKey, forKey: .wrappedKey)
                try fields.encode(keyUpdatedAt, forKey: .keyUpdatedAt)
                try fields.encode(move, forKey: .move)
                try fields.encode(sealedSync, forKey: .sealedSync)
            }
        }
        let isReady = vault.state == "ready"
        return Fake.json(Standing(
            state: vault.state, generation: vault.generation, keyId: isReady ? vault.keyId : nil,
            wrappedKey: isReady ? vault.wrappedKey : nil, keyUpdatedAt: isReady ? vault.keyUpdatedAt : nil,
            move: vault.move.map { Move(device: name(of: $0), lastActivity: $0.activeAt.iso8601, mine: $0.by == apiKey) },
            sealedSync: isSealedSyncOn
        ))
    }

    func push(_ items: [WireItem], to vault: inout Fake.Vault) -> Fake.Reply {
        guard items.count <= 1000 else { return Fake.refuse(413) }
        if let fault = items.lazy.compactMap(Fake.fault).first { return Fake.refuse(fault) }
        guard !items.contains(where: isBad), Set(items.map(\.name)).count == items.count else { return Fake.refuse(400) }
        guard items.count == 1 || items.reduce(0, { $0 + Fake.size(of: $1) }) <= uploadLimit else { return Fake.refuse(413) }

        let before = vault
        var accepted: [WireItem] = [], rejected: [WireItem] = [], skipped: [WireItem] = []
        for item in items.filter({ !$0.isVersion }) + items.filter(\.isVersion) {
            let head = vault.items[item.name]?.item
            let note = item.isVersion ? vault.items["note \(item.noteId!)"]?.item : nil
            if let head, item.isVersion || head.rev == item.rev {
                accepted.append(head)
            } else if item.isVersion, note?.gone != false || isSkipped(item) {
                skipped.append(item)
            } else if !item.isVersion, let head, !item.ancestors.contains(head.rev) {
                rejected.append(item)
            } else if isFull, !item.gone {
                vault = before
                return Fake.refuse(507, "storage_quota_exceeded")
            } else {
                var stored = item
                stored.blobs = item.gone ? [] : Set(item.blobs).sorted()
                vault.store(stored)
                if item.gone, item.kind == "note" {
                    vault.items = vault.items.filter { !$0.value.item.isVersion || $0.value.item.noteId != item.id }
                }
                accepted.append(stored)
            }
        }
        struct Name: Encodable { let kind, id: String, rev: String? }
        struct Answer: Encodable {
            let accepted: [Name], rejected: [Rejection], skipped: [Name], missingBlobs: [String]
        }
        let missing = Set(accepted.flatMap(\.blobs)).subtracting(vault.blobs.keys).sorted()
        return Fake.json(Answer(
            accepted: accepted.map { Name(kind: $0.kind, id: $0.id, rev: $0.rev) },
            rejected: Self.rejections(rejected, by: vault),
            skipped: skipped.map { Name(kind: $0.kind, id: $0.id, rev: nil) }, missingBlobs: Array(missing.prefix(1000))
        ))
    }

    struct Rejection: Encodable { let kind, id: String, head, ancestor: WireItem? }

    /// Each with the server's copy and the version that both have, as far as one reply goes.
    static func rejections(_ rejected: [WireItem], by vault: Fake.Vault) -> [Rejection] {
        let versions = vault.inOrder.map(\.item).filter(\.isVersion)
        var (size, isOver) = (0, false)
        return rejected.enumerated().map { index, item in
            let head = vault.items[item.name]!.item
            let theirs = Set([head.rev] + head.ancestors)
            let own = versions.filter { $0.noteId == item.id }
            let common = ([item.rev] + item.ancestors).lazy.filter(theirs.contains)
                .compactMap { rev in own.first { $0.rev == rev } }.first
            let ancestor = item.kind == "note" ? common : nil
            size += Fake.size(of: head) + (ancestor.map(Fake.size) ?? 0)
            isOver = isOver || index > 0 && size > Fake.pageBytes
            return Rejection(kind: item.kind, id: item.id, head: isOver ? nil : head, ancestor: isOver ? nil : ancestor)
        }
    }

    func put(_ data: Data, as id: String, in vault: inout Fake.Vault) -> Fake.Reply {
        if data.count > uploadLimit { return Fake.refuse(413) }
        if data.count < 29 { return Fake.refuse(400) }
        if vault.blobs[id] != nil { return .status(200) }
        if isFull { return Fake.refuse(507, "storage_quota_exceeded") }
        vault.blobs[id] = data
        for held in vault.inOrder where held.item.blobs.contains(id) { vault.store(held.item) }
        return .status(201)
    }

    static func page(_ request: Fake.PullBody, of vault: Fake.Vault, atMost limit: Int) -> Fake.Reply {
        let from = place(of: request.cursor, in: vault)
        let waiting = vault.inOrder.filter { $0.seq > from }
        var (page, size) = ([Fake.Vault.Held](), 0)
        for held in waiting.prefix(min(max(request.limit ?? 100, 1), limit)) {
            size += Fake.size(of: held.item)
            if !page.isEmpty, size > Fake.pageBytes { break }
            page.append(held)
        }
        struct Page: Encodable {
            let items: [WireItem], nextCursor: String, hasMore: Bool, remaining, inboxCount: Int
        }
        let remaining = waiting.count - page.count
        return Fake.json(Page(
            items: page.map(\.item), nextCursor: "v2.\(vault.generation).\(page.last?.seq ?? from)", hasMore: remaining > 0,
            remaining: remaining, inboxCount: vault.inboxCount
        ))
    }
}
