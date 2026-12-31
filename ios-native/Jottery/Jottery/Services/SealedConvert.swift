import Foundation

// Moving an account to sealed sync: from an item of version 1, once it is decrypted, to the body
// that is sealed. docs/sealed-convert-fixture.json is the contract with the other clients, and
// says what a decrypted item is: all as the server sent it, so before any check of today's pull.
//
// What version 1 let through is put right here, and only here. Then the item is stored as any
// other, in memory, and `SealedItems` makes its body, so that there is one way of making them.
//
// Nothing calls this until sealed sync is switched on
// (docs/superpowers/plans/2026-12-30-sealed-sync-0-roadmap.md).

// MARK: - Decrypted items of version 1

// What the server may leave out is optional, null included. Text that was encrypted is plain.

struct OpenedAttachment: Decodable, Sendable {
    let id, filename, mimeType: String
    let size: Int
}

struct OpenedNote: Decodable, Sendable {
    var id, createdAt, modifiedAt, content: String
    /// In one list.
    var tags: [String]
    var attachments: [OpenedAttachment]
    var pinned: Bool?
    var archived: Bool?
    var archivedAt: String?
    var locked: Bool?
    var lockedAt: String?
    var deleted: Bool?
    var deletedAt: String?
    var version: Int
    var wordWrap: Bool?
    var syntaxLanguage, color, contentHash, parentHash: String?
    var hashChain: [String]?
}

struct OpenedVersion: Decodable, Sendable {
    var versionKey, noteId: String
    var version: Int
    var createdAt: String
    var syncedAt: String?
    var content: String
    var tags: [String]
    var attachments: [OpenedAttachment]
    var syntaxLanguage: String?
    var wordWrap: Bool?
    var color, reason, contentHash, parentHash: String?
}

struct OpenedSearch: Decodable, Sendable {
    var id, name, query: String
    var order: Int?
    var createdAt, modifiedAt: String
    var deleted: Bool?
    var deletedAt: String?
    var version: Int
}

/// Of a note that was deleted for good.
struct OpenedDeletion: Decodable, Sendable {
    var id, deletedAt: String
}

/// Which field stands in the way. Never what is in it.
struct CannotConvert: Error, Equatable {
    let field: String
}

// MARK: - Converting

/// `items` has the vault's own key and the account's keys. Throws `CannotConvert`.
enum SealedConvert {
    static func convertNote(_ note: OpenedNote, with items: SealedItems) throws -> NoteBody {
        try require(FieldRules.isUUID(note.id), "id")
        let attachments = try stored(note.attachments, with: items)
        let modifiedAt = try firstReadable("modifiedAt", note.modifiedAt, note.createdAt)
        let hash = SealedJoinRules.realToken(note.contentHash)
        // The chain of a made token holds just that
        let parentHash = hash == nil ? nil : SealedJoinRules.realToken(note.parentHash)
        let chain = hash == nil ? [] : (note.hashChain ?? []).filter(FieldRules.isToken)
        var body = try naming {
            try items.body(of: NoteRecord(
                id: note.id,
                createdAt: firstReadable("createdAt", note.createdAt, note.modifiedAt),
                modifiedAt: modifiedAt,
                content: items.stored(note.content),
                tags: items.stored(note.tags),
                attachments: attachments,
                pinned: note.pinned ?? false,
                archived: note.archived ?? false,
                archivedAt: SealedJoinRules.readOldDate(note.archivedAt),
                locked: note.locked ?? false,
                lockedAt: SealedJoinRules.readOldDate(note.lockedAt),
                deleted: note.deleted ?? false,
                deletedAt: SealedJoinRules.readOldDate(note.deletedAt),
                version: note.version,
                wordWrap: note.wordWrap ?? true,
                syntaxLanguage: note.syntaxLanguage ?? "",
                showPreview: false,
                color: note.color,
                contentHash: hash ?? madeToken(.note, note.id, note.modifiedAt, written: modifiedAt, keys: items.keys),
                parentHash: parentHash,
                hashChain: NoteRecord.encoded(chain),
                needsSync: true
            ))
        }
        // A record always says whether it wraps, and the note may not
        body.wordWrap = note.wordWrap
        return body
    }

    static func convertVersion(_ version: OpenedVersion, with items: SealedItems) throws -> VersionBody {
        try require(FieldRules.isUUID(version.noteId), "noteId")
        try require(NoteVersionRecord.isKey(version.versionKey, ofVersionOf: version.noteId), "versionKey")
        let attachments = try stored(version.attachments, with: items)
        let createdAt = try firstReadable("createdAt", version.createdAt, version.syncedAt)
        return try naming {
            try items.body(of: NoteVersionRecord(
                versionKey: version.versionKey,
                noteId: version.noteId,
                version: version.version,
                createdAt: createdAt,
                syncedAt: firstReadable("syncedAt", version.syncedAt, version.createdAt),
                content: items.stored(version.content),
                tags: items.stored(version.tags),
                attachments: attachments,
                syntaxLanguage: version.syntaxLanguage,
                wordWrap: version.wordWrap,
                color: version.color,
                reason: version.reason?.nonEmpty ?? "sync",
                contentHash: SealedJoinRules.realToken(version.contentHash)
                    ?? madeToken(.version, version.versionKey, version.createdAt, written: createdAt, keys: items.keys),
                parentHash: SealedJoinRules.realToken(version.parentHash)
            ))
        }
    }

    static func convertSearch(_ search: OpenedSearch, with items: SealedItems) throws -> SearchBody {
        try require(FieldRules.isUUID(search.id), "id")
        let modifiedAt = try firstReadable("modifiedAt", search.modifiedAt, search.createdAt)
        return try naming {
            try items.body(of: SavedSearchRepository.SavedSearchRecord(
                id: search.id,
                name: items.stored(search.name),
                query: items.stored(search.query),
                displayOrder: search.order ?? 0,
                createdAt: firstReadable("createdAt", search.createdAt, search.modifiedAt),
                modifiedAt: modifiedAt,
                deleted: search.deleted ?? false,
                deletedAt: SealedJoinRules.readOldDate(search.deletedAt),
                version: search.version,
                needsSync: true,
                contentHash: madeToken(.search, search.id, search.modifiedAt, written: modifiedAt, keys: items.keys)
            ))
        }
    }

    static func convertDeletion(_ deletion: OpenedDeletion, with items: SealedItems) throws -> DeletionBody {
        try require(FieldRules.isUUID(deletion.id), "id")
        let deletedAt = try firstReadable("deletedAt", deletion.deletedAt)
        return try naming {
            try items.body(of: DeletionRecord(
                kind: BodyItem.Kind.note.rawValue, id: deletion.id, deletedAt: deletedAt,
                token: madeToken(.note, deletion.id, deletion.deletedAt, written: deletedAt, keys: items.keys)
            ))
        }
    }

    // MARK: - Putting right

    private static func require(_ isRight: Bool, _ field: String) throws {
        guard isRight else { throw CannotConvert(field: field) }
    }

    /// What `SealedItems` refuses to send can't be converted either.
    private static func naming<Body>(_ make: () throws -> Body) throws -> Body {
        do {
            return try make()
        } catch let item as UnsendableItem {
            throw CannotConvert(field: item.field ?? "id")
        }
    }

    /// The first date that can be read. A wrong date loses less than leaving out the item.
    private static func firstReadable(_ field: String, _ dates: String?...) throws -> String {
        guard let read = dates.lazy.compactMap(SealedJoinRules.readOldDate).first else { throw CannotConvert(field: field) }
        return read
    }

    /// The token that every device makes for an item without a hash. `written` is the date its
    /// body gets.
    private static func madeToken(
        _ kind: BodyItem.Kind, _ id: String, _ date: String, written: String, keys: SyncKeys
    ) -> String? {
        func token(by date: String) -> String? {
            SealedJoinRules.tokenBeforeJoining(.init(kind: kind, id: id, date: date, contentHash: nil), keys: keys)
        }
        return token(by: date) ?? token(by: written)
    }

    private static func stored(_ attachments: [OpenedAttachment], with items: SealedItems) throws -> String {
        // Left out, a file would be gone from its note without a word
        try require(attachments.allSatisfy { FieldRules.isUUID($0.id) }, "attachments")
        let bodies = attachments.map {
            AttachmentBody(id: $0.id, filename: $0.filename, mimeType: $0.mimeType, size: $0.size, extra: [:])
        }
        return try items.stored(bodies, held: nil)
    }
}
