import Foundation

// The requests of a move (docs/sync-protocol.md, "Moving an account"), and those of version 1 that one reads an
// account from before sealed sync with. Each can be sent again. Nothing here decides anything.

/// A move that this device has, with the generation that the new copy will have.
struct StartedMove: Equatable, Sendable {
    let moveId: String
    let generation: Int
}

/// A page of what has arrived in the new copy.
struct MoveListPage: Sendable {
    struct Listed: Decodable, Sendable { let kind, id, rev: String }

    let move: StartedMove
    let items: [Listed]
    let files: [String]
    /// For the next page. Nil on the last.
    let after: String?
}

/// What switches the account to the new copy. Printing one doesn't show the key.
struct MoveCommit: Encodable, Sendable, CustomStringConvertible, CustomDebugStringConvertible, CustomReflectable {
    struct Names: Encodable, Sendable {
        struct Name: Encodable, Sendable { let kind, id: String }
        var items: [Name] = []
        var blobs: [String] = []
    }

    let moveId, keyId, wrappedKey: String
    /// The time of the wrapped key that is replaced. Nil if the account has none.
    let keyUpdatedAt: String?
    /// How many the new copy holds.
    let items, blobs: Int
    let readUpTo: String
    let leftBehind: Names

    private enum CodingKeys: String, CodingKey { case moveId, keyId, wrappedKey, keyUpdatedAt, items, blobs, readUpTo, leftBehind }

    func encode(to encoder: Encoder) throws {
        var fields = encoder.container(keyedBy: CodingKeys.self)
        try fields.encode(moveId, forKey: .moveId)
        try fields.encode(keyId, forKey: .keyId)
        try fields.encode(wrappedKey, forKey: .wrappedKey)
        try fields.encode(keyUpdatedAt, forKey: .keyUpdatedAt) // null, not left out
        try fields.encode(items, forKey: .items)
        try fields.encode(blobs, forKey: .blobs)
        try fields.encode(readUpTo, forKey: .readUpTo)
        try fields.encode(leftBehind, forKey: .leftBehind)
    }

    var description: String { "MoveCommit(\(items) items, \(blobs) files)" }
    var debugDescription: String { description }
    var customMirror: Mirror { Mirror(self, children: ["items": items, "files": blobs]) }
}

/// An item that the server doesn't take even by itself.
struct RefusedItem: Sendable {
    let item: SealedItem
    let reason: PushResult.Refusal
}

/// The key of an account of version 1, wrapped with a password.
struct OldWrappedKey: Sendable, CustomStringConvertible, CustomDebugStringConvertible, CustomReflectable {
    let blob: String
    let kdfVersion, kdfIterations: Int
    let updatedAt: String

    var description: String { "OldWrappedKey(written at \(updatedAt))" }
    var debugDescription: String { description }
    var customMirror: Mirror { Mirror(self, children: ["updatedAt": updatedAt]) }
}

/// A page of an account of version 1, each entry as the server sent it. Files that came along are left out:
/// each is asked for by itself.
struct OldPage: Sendable {
    let notes, versions, searches, deletions: [JSONValue]
    let nextCursor: String
    let hasMore: Bool
    /// How many notes there are from where this page starts. Of the rest the server doesn't say.
    let totalCount: Int?
}

extension SealedClient {
    /// What a page of version 1 may take. It counts notes, whatever is in them, so one that is larger is
    /// asked for in smaller ones.
    private static let maxOldPageBytes = 64 * 1024 * 1024
    private static let maxOldNoteBytes = 256 * 1024 * 1024
    /// Its files are base64 in base64, which takes 1.8 times as much.
    private static let maxOldFileBytes = 180 * 1024 * 1024
    private static let maxAbsentBytes = 1024 * 1024
    private static let maxListBytes = 2 * 1024 * 1024

    // MARK: - A move

    /// Start a move, or get the one again that this device has. `takeOver` ends another device's, if nothing
    /// has been heard of it for a quarter of an hour.
    func startMove(takeOver: Bool) async throws -> StartedMove {
        let reply = try await send(
            "POST", "vault/next", body: json(["takeOver": takeOver]), type: "application/json", maxBytes: ReplyLimit.small
        )
        return try (decoded(reply, status: 201) as Started).move
    }

    private struct Started: Decodable {
        let move: StartedMove

        private enum CodingKeys: String, CodingKey { case moveId, generation }

        init(from decoder: Decoder) throws {
            let fields = try decoder.container(keyedBy: CodingKeys.self)
            let generation = try fields.decode(Int.self, forKey: .generation)
            try fields.require(.generation, (1...Int(FieldRules.maxWhole)).contains(generation))
            move = StartedMove(moveId: try fields.text(.moveId, where: SealedRules.isOpaque), generation: generation)
        }
    }

    private struct List: Decodable {
        let items: [MoveListPage.Listed]
        let blobs: [String]
        let after: String?
    }

    /// Nil if this device has no move.
    func listMove(after: String? = nil) async throws -> MoveListPage? {
        let query = after.map { "?after=\(SyncEndpoint.encodeComponent($0))" } ?? ""
        let reply: BoundedTransfer.Reply
        do {
            reply = try await send("GET", "vault/next\(query)", findsOne: true, maxBytes: Self.maxListBytes)
        } catch SealedSyncError.notFound {
            return nil
        }
        let (started, list): (Started, List) = (try decoded(reply), try decoded(reply))
        guard list.items.count + list.blobs.count <= SealedRules.maxListed, list.blobs.allSatisfy(SealedRules.isId),
              list.items.allSatisfy({ SealedRules.isKind($0.kind) && SealedRules.isId($0.id) && SealedRules.isRev($0.rev) }) else {
            throw SealedSyncError.unreadableReply
        }
        if let next = list.after {
            // It would be read for ever
            guard Self.isPlace(next), after?.hasSameBytes(as: next) != true, list.items.count + list.blobs.count > 0 else {
                throw SealedSyncError.unreadableReply
            }
        }
        return MoveListPage(move: started.move, items: list.items, files: list.blobs, after: list.after)
    }

    /// It can have a name in it, which is longer than a cursor.
    private static func isPlace(_ after: String) -> Bool {
        (1...2_048).contains(after.utf8.count) && after.utf8.allSatisfy { (0x20...0x7E).contains($0) }
    }

    private struct Put: Encodable { let moveId: String, items: [SealedItem] }

    /// Send items to the new copy, in as many requests as that takes. Each replaces what is there. `taken` is
    /// told after each request what the server has. Returns those that it doesn't take even by themselves.
    func putMoveItems(
        _ items: [SealedItem], moveId: String, taken: @Sendable ([SealedItem]) async throws -> Void
    ) async throws -> [RefusedItem] {
        var refused: [RefusedItem] = []
        var parts = PushParts(items.lazy.map { OutgoingItem(item: $0, token: "") }.makeIterator())
        while let part = parts.next(maxBytes: Self.firstPushBytes) {
            var halves = [part.map(\.item)]
            while let batch = halves.popLast() {
                do {
                    let body = try json(Put(moveId: moveId, items: batch))
                    let reply = try await send("PUT", "vault/next/items", body: body, type: "application/json", maxBytes: ReplyLimit.small)
                    guard reply.status == 204 else { throw SealedSyncError.unreadableReply }
                    try await taken(batch)
                } catch let error as SealedSyncError where [.tooLarge, .badRequest].contains(error) {
                    if batch.count == 1 {
                        refused.append(RefusedItem(item: batch[0], reason: error == .tooLarge ? .tooLarge : .badRequest))
                    } else {
                        let middle = batch.count / 2
                        halves += [Array(batch[middle...]), Array(batch[..<middle])]
                    }
                }
            }
        }
        return refused
    }

    /// Send a file to the new copy. One that has it already keeps that.
    func putMoveFile(id: String, moveId: String, sealed: Data) async throws {
        let reply = try await send(
            "PUT", "vault/next/blobs/\(Self.fileName(id))?moveId=\(SyncEndpoint.encodeComponent(moveId))", body: sealed,
            type: "application/octet-stream", findsOne: true, maxBytes: ReplyLimit.small
        )
        guard [200, 201].contains(reply.status) else { throw SealedSyncError.unreadableReply }
    }

    /// Switch the account to the new copy. Sent again after it was, it says the same.
    func commitMove(_ commit: MoveCommit) async throws -> Int {
        struct Committed: Decodable { let generation: Int, keyUpdatedAt: String }
        let reply = try await send(
            "POST", "vault/next/commit", body: json(commit), type: "application/json", maxBytes: ReplyLimit.small,
            maxRefusalBytes: Self.maxAbsentBytes
        )
        let committed: Committed = try decoded(reply)
        guard committed.generation > 0, SealedVault.isKeyTime(committed.keyUpdatedAt) else { throw SealedSyncError.unreadableReply }
        return committed.generation
    }

    /// End a move, and delete its copy.
    func endMove(moveId: String) async throws {
        let reply = try await send("DELETE", "vault/next?moveId=\(SyncEndpoint.encodeComponent(moveId))", maxBytes: ReplyLimit.small)
        guard reply.status == 204 else { throw SealedSyncError.unreadableReply }
    }

    /// An address drops `.` and `..` even when they're escaped, so those can't be asked for.
    private static func fileName(_ id: String) throws -> String {
        guard SealedRules.isId(id), id != ".", id != ".." else { throw SealedSyncError.notSendable }
        return SyncEndpoint.encodeComponent(id)
    }

    // MARK: - An account from before sealed sync

    /// Nil if the account has none.
    func oldWrappedKey() async throws -> OldWrappedKey? {
        struct Key: Decodable { let blob: String, kdfVersion, kdfIterations: Int, updatedAt: String }
        do {
            let key: Key = try decoded(await sendOld("GET", "auth/wrapped-key", idle: TimeLimit.small, maxBytes: ReplyLimit.small))
            guard SealedVault.isKeyTime(key.updatedAt) else { throw SealedSyncError.unreadableReply }
            return OldWrappedKey(blob: key.blob, kdfVersion: key.kdfVersion, kdfIterations: key.kdfIterations, updatedAt: key.updatedAt)
        } catch SealedSyncError.notFound {
            return nil
        }
    }

    private struct OldPull: Encodable {
        let cursor: String
        let limit: Int
        let knownNoteIds: [String]
        let knownAttachmentIds: [String]
    }

    private struct OldReply: Decodable {
        let notes, versions, savedSearches, deletions: [JSONValue]
        let nextCursor: String
        let hasMore: Bool
        let totalCount: Int?
    }

    /// One page of what changed after a cursor, which is empty for everything. `knownFiles` needn't come along.
    /// They are all asked for one by one, so those that do are for nothing.
    func oldPage(cursor: String, knownFiles: [String], limit: Int = 100) async throws -> OldPage {
        let body = try json(OldPull(cursor: cursor, limit: limit, knownNoteIds: [], knownAttachmentIds: knownFiles))
        let reply: OldReply
        do {
            reply = try decoded(await sendOld(
                "POST", "sync/pull", body: body, maxBytes: limit > 1 ? Self.maxOldPageBytes : Self.maxOldNoteBytes
            ))
        } catch SealedSyncError.replyTooLarge where limit > 1 {
            return try await oldPage(cursor: cursor, knownFiles: knownFiles, limit: max(1, limit / 4))
        }
        guard !reply.nextCursor.isEmpty, SyncValidation.opaqueToken(reply.nextCursor) != nil,
              !(reply.hasMore && reply.nextCursor.hasSameBytes(as: cursor)) else { throw SealedSyncError.unreadableReply }
        return OldPage(
            notes: reply.notes, versions: reply.versions, searches: reply.savedSearches, deletions: reply.deletions,
            nextCursor: reply.nextCursor, hasMore: reply.hasMore, totalCount: reply.totalCount.flatMap { $0 >= 0 ? $0 : nil }
        )
    }

    /// A file as version 1 has it: encrypted, as text in JSON. Nil if the server has none.
    func oldFile(id: String) async throws -> Data? {
        struct File: Decodable { let data: String }
        do {
            let file: File = try decoded(await sendOld("GET", "sync/attachments/\(Self.fileName(id))", maxBytes: Self.maxOldFileBytes))
            guard let stored = Data(base64Encoded: file.data) else { throw SealedSyncError.unreadableReply }
            return stored
        } catch SealedSyncError.notFound {
            return nil
        }
    }
}
