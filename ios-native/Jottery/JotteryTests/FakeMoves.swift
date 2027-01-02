import Foundation

@testable import Jottery

// The routes of a move on the `FakeSealedServer` (docs/sync-protocol.md, "Moving an account").

extension FakeSealedServer {
    struct StartBody: Decodable {
        let takeOver: Bool

        private enum CodingKeys: String, CodingKey { case takeOver }

        init(from decoder: Decoder) throws {
            let fields = try decoder.container(keyedBy: CodingKeys.self)
            // Null is no answer
            takeOver = fields.contains(.takeOver) ? try fields.decode(Bool.self, forKey: .takeOver) : false
        }
    }

    struct MoveItemsBody: Decodable { let moveId: String, items: [WireItem] }

    struct CommitBody: Decodable {
        struct Name: Codable, Hashable { let kind, id: String }
        struct Left: Decodable { let items: [Name]?, blobs: [String]? }

        let moveId, keyId, wrappedKey: String
        let keyUpdatedAt: String?
        let items, blobs: Int
        let readUpTo: String
        let leftBehind: Left?
    }

    /// Whoever moves an account is taken to have given up after so long.
    static let idleTime: TimeInterval = 15 * 60
    static let listedAtOnce = 2_000

    static func size(of items: some Sequence<WireItem>, _ blobs: [String: Data]) -> Int {
        items.reduce(0) { $0 + size(of: $1) } + blobs.values.reduce(0) { $0 + $1.count }
    }
}

extension ScriptedServer.Request {
    /// The items of a request to the new copy.
    var moved: [WireItem] { (try? JSONDecoder().decode(FakeSealedServer.MoveItemsBody.self, from: body))?.items ?? [] }
    var committed: FakeSealedServer.CommitBody? { try? JSONDecoder().decode(FakeSealedServer.CommitBody.self, from: body) }
    /// As `name`, with what is asked of a move.
    var step: String { "\(method) \(route.prefix(4).joined(separator: "/"))" }
}

extension FakeSealedServer.State {
    private typealias Vault = FakeSealedServer.Vault
    private typealias Move = FakeSealedServer.Move

    func name(of move: FakeSealedServer.Move) -> String? { move.by == "nobody" || devices[move.by] != nil ? "Laptop" : nil }

    func refusal(by move: FakeSealedServer.Move) -> FakeSealedServer.Reply {
        struct Refusal: Encodable { let error = "refused", code = "move_in_progress", device: String?, lastActivity: String }
        return Fake.json(Refusal(device: name(of: move), lastActivity: move.activeAt.iso8601), status: 409)
    }

    mutating func moving(
        _ request: Fake.Request, _ route: [String], _ vault: inout FakeSealedServer.Vault
    ) -> FakeSealedServer.Reply {
        switch (request.method, route.first) {
        case ("POST", nil): return start(request, &vault)
        case ("GET", nil): return Self.list(vault.move, for: request.apiKey, after: request.query["after"])
        case ("DELETE", nil):
            guard let moveId = request.query["moveId"] else { return Fake.refuse(400) }
            guard isHeld(moveId, by: request, &vault) else { return Fake.refuse(409, "move_lost") }
            vault.move = nil
            return .status(204)
        case ("PUT", "items"): return put(request, &vault)
        case ("PUT", "blobs") where route.count == 2: return putFile(request, route[1], &vault)
        case ("POST", "commit"): return commit(request, &vault)
        default: return Fake.refuse(404)
        }
    }

    /// Whether this is the move, and the device its own. That counts as activity.
    private func isHeld(_ moveId: String, by request: Fake.Request, _ vault: inout Vault) -> Bool {
        guard vault.move?.moveId == moveId, vault.move?.by == request.apiKey else { return false }
        vault.move?.activeAt = now
        return true
    }

    private mutating func start(_ request: Fake.Request, _ vault: inout Vault) -> Fake.Reply {
        struct Started: Encodable { let moveId: String, generation: Int }
        guard let body = try? JSONDecoder().decode(Fake.StartBody.self, from: request.body) else { return Fake.refuse(400) }
        guard isSealedSyncOn else { return Fake.refuse(403, "sealed_sync_off") }
        if let move = vault.move, vault.state != "empty" {
            if move.by == request.apiKey {
                vault.move?.activeAt = now
                return Fake.json(Started(moveId: move.moveId, generation: move.generation), status: 201)
            }
            let isQuiet = name(of: move) == nil || now.timeIntervalSince(move.activeAt) >= Fake.idleTime
            guard body.takeOver, isQuiet else { return refusal(by: move) }
        }
        vault.move = nil
        guard vault.state != "empty" else { return Fake.refuse(409, "vault_changed") }
        let generation = max(vault.generation, vault.highest) + 1
        guard generation <= Int(FieldRules.maxWhole) else { return Fake.refuse(400) }
        moves += 1
        vault.highest = generation
        vault.move = Move(moveId: "move-\(moves)", by: request.apiKey, generation: generation, activeAt: now)
        return Fake.json(Started(moveId: "move-\(moves)", generation: generation), status: 201)
    }

    private static func list(_ move: Move?, for apiKey: String, after: String?) -> Fake.Reply {
        struct Entry: Encodable { let kind, id, rev: String }
        struct List: Encodable { let moveId: String, generation: Int, items: [Entry], blobs: [String], after: String? }
        let from = after.map { Data(base64Encoded: $0).flatMap { Int(String(decoding: $0, as: UTF8.self)) } }
        if case .some(.none) = from { return Fake.refuse(400) }
        guard let move, move.by == apiKey else { return Fake.refuse(404) }
        let (items, blobs, start) = (move.items.keys.sorted(), move.blobs.keys.sorted(), from.flatMap { $0 } ?? 0)
        let end = min(start + Fake.listedAtOnce, items.count + blobs.count)
        let page = (start..<max(start, end))
        return Fake.json(List(
            moveId: move.moveId, generation: move.generation,
            items: page.filter { $0 < items.count }.map { let item = move.items[items[$0]]!; return Entry(kind: item.kind, id: item.id, rev: item.rev) },
            blobs: page.filter { $0 >= items.count }.map { blobs[$0 - items.count] },
            after: end < items.count + blobs.count ? Data(String(end).utf8).base64EncodedString() : nil
        ))
    }

    private func put(_ request: Fake.Request, _ vault: inout Vault) -> Fake.Reply {
        guard let body = try? JSONDecoder().decode(Fake.MoveItemsBody.self, from: request.body) else { return Fake.refuse(400) }
        guard body.items.count <= 1000 else { return Fake.refuse(413) }
        if let fault = body.items.lazy.compactMap(Fake.fault).first { return Fake.refuse(fault) }
        guard !body.items.contains(where: isBad), Set(body.items.map(\.name)).count == body.items.count else { return Fake.refuse(400) }
        guard isHeld(body.moveId, by: request, &vault) else { return Fake.refuse(409, "move_lost") }
        if body.items.contains(where: isTooLarge) { return Fake.refuse(413) }
        guard body.items.count <= 1 || body.items.reduce(0, { $0 + Fake.size(of: $1) }) <= max(Fake.pageBytes, uploadLimit) else {
            return Fake.refuse(413)
        }
        let before = vault.move
        for item in body.items {
            var stored = item
            stored.blobs = item.gone ? [] : Set(item.blobs).sorted()
            vault.move?.items[item.name] = stored
        }
        guard isOverQuota(vault) else { return .status(204) }
        vault.move = before
        return Fake.refuse(507, "storage_quota_exceeded")
    }

    private func putFile(_ request: Fake.Request, _ id: String, _ vault: inout Vault) -> Fake.Reply {
        guard let moveId = request.query["moveId"], SealedRules.isId(id) else { return Fake.refuse(400) }
        guard isHeld(moveId, by: request, &vault) else { return Fake.refuse(409, "move_lost") }
        guard request.body.count >= 29 else { return Fake.refuse(400) }
        guard vault.move?.blobs[id] == nil else { return .status(200) }
        vault.move?.blobs[id] = request.body
        guard isOverQuota(vault) else { return .status(201) }
        vault.move?.blobs[id] = nil
        return Fake.refuse(507, "storage_quota_exceeded")
    }

    /// The quota, or twice what the account takes now.
    private func isOverQuota(_ vault: Vault) -> Bool {
        guard quota < Int.max, let move = vault.move else { return false }
        let used = vault.old?.contents.bytes ?? Fake.size(of: vault.items.values.map(\.item), vault.blobs)
        return Fake.size(of: move.items.values, move.blobs) > max(quota, 2 * used)
    }

    private func commit(_ request: Fake.Request, _ vault: inout Vault) -> Fake.Reply {
        struct Committed: Encodable { let generation: Int, keyUpdatedAt: String }
        struct Absent: Encodable { var items: [Fake.CommitBody.Name], blobs: [String] }
        struct Incomplete: Encodable { let error = "refused", code = "copy_incomplete", absent: Absent }

        guard let body = request.committed, SealedRules.isRev(body.keyId), !body.wrappedKey.isEmpty else { return Fake.refuse(400) }
        let (leftItems, leftFiles) = (body.leftBehind?.items ?? [], body.leftBehind?.blobs ?? [])
        func length(_ names: [String]) -> Int { Set(names).reduce(0) { $0 + $1.utf8.count } }
        guard body.wrappedKey.utf8.count <= 8_192,
              max(length(leftItems.map { $0.kind + $0.id }), length(leftFiles)) <= SealedRules.maxListBytes else { return Fake.refuse(413) }

        let isOwn = vault.move?.moveId == body.moveId && vault.move?.by == request.apiKey
        if vault.state == "ready", vault.keyId == body.keyId {
            return isOwn ? Fake.refuse(400) : Fake.json(Committed(generation: vault.generation, keyUpdatedAt: vault.keyUpdatedAt))
        }
        guard isHeld(body.moveId, by: request, &vault), let move = vault.move else { return Fake.refuse(409, "move_lost") }

        let old = vault.old?.contents
        guard body.keyUpdatedAt == (vault.state == "legacy" ? old?.keyUpdatedAt : vault.keyUpdatedAt) else {
            return Fake.refuse(409, "key_changed")
        }
        let readUpTo: Int
        if let old {
            readUpTo = Int(body.readUpTo).flatMap { $0 <= old.seq ? $0 : nil } ?? 0
        } else {
            readUpTo = Self.place(of: body.readUpTo, in: vault)
        }
        guard !(old.map { $0.seq > readUpTo } ?? vault.items.values.contains { $0.seq > readUpTo }) else {
            return Fake.refuse(409, "copy_changed")
        }
        guard body.items == move.items.count, body.blobs == move.blobs.count else { return Fake.refuse(409, "copy_incomplete") }

        let left = Set(leftItems.map { "\($0.kind) \($0.id)" } + leftFiles.map { "file \($0)" })
        func isGone(_ noteId: String?) -> Bool { noteId.flatMap { move.items["note \($0)"] }?.gone == true }
        let held = old?.items ?? vault.items.values.map { ($0.item.kind, $0.item.id, $0.item.noteId) }
        let items = held.filter { kind, id, noteId in
            move.items["\(kind) \(id)"] == nil && !left.contains("\(kind) \(id)") && !(kind == "version" && isGone(noteId))
        }.map { Fake.CommitBody.Name(kind: $0.0, id: $0.1) }
        let files = (old?.files ?? Array(vault.blobs.keys)).filter { move.blobs[$0] == nil && !left.contains("file \($0)") }
        guard items.isEmpty, files.isEmpty else {
            let named = Array(items.prefix(1000))
            return Fake.json(Incomplete(absent: Absent(items: named, blobs: Array(files.sorted().prefix(1000 - named.count)))), status: 409)
        }

        vault.items = [:]
        vault.seq = 0
        for item in move.items.values.sorted(by: { $0.name < $1.name }) where !(item.isVersion && isGone(item.noteId)) { vault.store(item) }
        vault.hasMoved = vault.hasMoved || vault.state == "legacy"
        (vault.state, vault.generation, vault.keyId, vault.blobs, vault.old, vault.move) =
            ("ready", move.generation, body.keyId, move.blobs, nil, nil)
        vault.write(body.wrappedKey)
        return Fake.json(Committed(generation: vault.generation, keyUpdatedAt: vault.keyUpdatedAt))
    }

    /// Where a cursor is in the order of this account's changes. One of another copy is at the start.
    static func place(of cursor: String, in vault: FakeSealedServer.Vault) -> Int {
        let parts = cursor.split(separator: ".").map(String.init)
        guard parts.count == 3, parts[0] == "v2", Int(parts[1]) == vault.generation else { return 0 }
        return Int(parts[2]).flatMap { $0 <= vault.seq ? $0 : nil } ?? 0
    }
}
