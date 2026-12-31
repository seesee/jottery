import CryptoKit
import Foundation

// Between what this device stores, encrypted under the vault's key, and the sealed items
// that version 2 of the sync protocol sends. Nothing here reads or writes the database.
//
// Nothing calls this until sealed sync is switched on
// (docs/superpowers/plans/2026-12-30-sealed-sync-0-roadmap.md).

/// Anything synced, as the server has it (docs/sync-protocol.md, "Items"). Of a pulled one,
/// everything but `data` is the server's word: act on what `open` gives.
struct SealedItem: Sendable {
    /// `note`, `version`, `search`, or one from a later version.
    let kind: String
    let id: String
    let noteId: String?
    let rev: String
    /// Earlier revisions, newest first.
    let ancestors: [String]
    /// Ids of the files it refers to.
    let blobs: [String]
    let gone: Bool
    /// The envelope, not its base64.
    let data: Data

    /// What is sealed in it, or nil if it's of a kind this client doesn't know, which it
    /// passes over. Throws a `SealedDataError` or a `BodyRefusal` for one that can't be
    /// trusted.
    func open(with keys: SyncKeys) throws -> SealedBody? {
        guard let known = BodyItem.Kind(rawValue: kind) else { return nil }
        let text = try keys.openItem(ItemName(kind: kind, id: id, rev: rev), data)
        return try SealedBody.read(BodyItem(kind: known, id: id, rev: rev), Data(text.utf8), keys: keys)
    }
}

/// An item to push, and the token of the state it holds: by the time the server has
/// answered, the item may have a newer one.
struct OutgoingItem: Sendable {
    let item: SealedItem
    let token: String

    /// The server takes an item only over what it says that it follows.
    func replacing(_ rev: String?) -> OutgoingItem {
        guard let rev, !item.ancestors.contains(rev), item.rev != rev else { return self }
        return OutgoingItem(
            item: SealedItem(
                kind: item.kind, id: item.id, noteId: item.noteId, rev: item.rev, ancestors: item.ancestors + [rev],
                blobs: item.blobs, gone: item.gone, data: item.data
            ),
            token: token
        )
    }
}

/// An item that can't be sent as it's stored, so it has to be held back. It names the field
/// and never says what was in it.
struct UnsendableItem: Error, Equatable {
    let kind, id: String
    /// Nil if no one field is to blame.
    let field: String?
}

struct SealedItems: Sendable {
    /// The vault's own key, which everything stored is encrypted under.
    let key: SymmetricKey
    let keys: SyncKeys

    // MARK: - From what is stored

    func body(of note: NoteRecord) throws -> NoteBody {
        try naming(note.id, .note) { read in
            let token = try read("contentHash") { try note.ownToken(keys: keys) }
            return NoteBody(
                id: note.id,
                // No edit would mend it, so an unreadable one mustn't hold the note back for ever
                createdAt: try FieldRules.date(from: note.createdAt) ?? read.date("modifiedAt", note.modifiedAt),
                modifiedAt: try read.date("modifiedAt", note.modifiedAt),
                content: try read("content") { try text(note.content) },
                tags: try read("tags") { try tags(note.tags) },
                attachments: try read("attachments") { try attachments(note.attachments) },
                pinned: note.pinned,
                archived: note.archived,
                archivedAt: try read.date("archivedAt", note.archivedAt),
                locked: note.locked,
                lockedAt: try read.date("lockedAt", note.lockedAt),
                deleted: note.deleted,
                deletedAt: try read.date("deletedAt", note.deletedAt),
                version: Self.within(FieldRules.maxVersion, note.version),
                wordWrap: note.wordWrap,
                syntaxLanguage: ifAny(note.syntaxLanguage),
                color: ifAny(note.color),
                contentHash: token,
                parentHash: ifAny(note.parentHash),
                hashChain: chain(note.chainItem(token: token)),
                extra: try read("extra") { try ExtraFields.open(note.extra, key: key) }
            )
        }
    }

    /// Throws unless everything that the user has put into the note can be read. Kept and sent
    /// without a part of it, the note would lose that part on every device.
    static func requireReadable(_ note: NoteRecord, key: SymmetricKey) throws {
        _ = try text(note.content, key: key)
        _ = try tags(note.tags, key: key)
        _ = try attachments(note.attachments, key: key)
        _ = try ExtraFields.open(note.extra, key: key)
    }

    func body(of version: NoteVersionRecord) throws -> VersionBody {
        try naming(version.versionKey, .version) { read in
            VersionBody(
                versionKey: version.versionKey,
                noteId: version.noteId,
                version: Self.within(FieldRules.maxVersion, version.version),
                createdAt: try read.date("createdAt", version.createdAt),
                syncedAt: try read.date("syncedAt", version.syncedAt),
                content: try read("content") { try text(version.content) },
                tags: try read("tags") { try tags(version.tags) },
                attachments: try read("attachments") { try attachments(version.attachments) },
                syntaxLanguage: ifAny(version.syntaxLanguage),
                wordWrap: version.wordWrap,
                color: ifAny(version.color),
                reason: version.reason,
                contentHash: try read("contentHash") { try token(of: version) },
                parentHash: ifAny(version.parentHash),
                extra: try read("extra") { try ExtraFields.open(version.extra, key: key) }
            )
        }
    }

    func body(of search: SavedSearchRepository.SavedSearchRecord) throws -> SearchBody {
        try naming(search.id, .search) { read in
            let token = try read("contentHash") { try search.ownToken(keys: keys) }
            // A reader takes any other for none
            let isPlace = search.displayOrder.magnitude <= UInt(FieldRules.maxWhole)
            return SearchBody(
                id: search.id,
                name: try read("name") { try text(search.name) },
                query: try read("query") { try text(search.query) },
                order: isPlace ? search.displayOrder : 0,
                createdAt: try read.date("createdAt", search.createdAt),
                modifiedAt: try read.date("modifiedAt", search.modifiedAt),
                deleted: search.deleted,
                deletedAt: try read.date("deletedAt", search.deletedAt),
                version: Self.within(FieldRules.maxVersion, search.version),
                contentHash: token,
                hashChain: chain(search.chainItem(token: token)),
                extra: try read("extra") { try ExtraFields.open(search.extra, key: key) }
            )
        }
    }

    func body(of deletion: DeletionRecord) throws -> DeletionBody {
        let kind = try kind(of: deletion)
        // The body doesn't say whose it is, so nothing else would refuse it
        guard FieldRules.isUUID(deletion.id) else {
            throw UnsendableItem(kind: deletion.kind, id: deletion.id, field: "id")
        }
        return try naming(deletion.id, kind) { read in
            let token = try read("contentHash") { try self.token(of: deletion) }
            return DeletionBody(
                deletedAt: try read.date("deletedAt", deletion.deletedAt),
                contentHash: token,
                hashChain: chain(ChainItem(
                    contentHash: token, hashChain: deletion.decodedChain, acceptedToken: deletion.acceptedToken
                )),
                extra: [:]
            )
        }
    }

    /// The token of the state a version holds. One from before there were hashes has the
    /// token that every device makes for it, from its id and date.
    func token(of version: NoteVersionRecord) throws -> String {
        if let contentHash = version.contentHash, !contentHash.isEmpty { return contentHash }
        return try keys.legacyToken(
            kind: BodyItem.Kind.version.rawValue, id: version.versionKey, stored: version.createdAt
        )
    }

    /// One from before this device joined has none of its own.
    func token(of deletion: DeletionRecord) throws -> String {
        try deletion.token?.nonEmpty
            ?? keys.legacyToken(kind: deletion.kind, id: deletion.id, stored: deletion.deletedAt)
    }

    private func kind(of deletion: DeletionRecord) throws -> BodyItem.Kind {
        guard let kind = BodyItem.Kind(rawValue: deletion.kind), kind != .version else {
            throw UnsendableItem(kind: deletion.kind, id: deletion.id, field: "kind")
        }
        return kind
    }

    // MARK: - Sealing

    // `nonceForTesting` is as in `SyncKeys`: using one twice under a key gives the text away.

    func outgoing(_ note: NoteRecord, nonceForTesting nonce: AES.GCM.Nonce? = nil) throws -> OutgoingItem {
        try seal(.note(body(of: note)), kind: .note, id: note.id, nonce)
    }

    func outgoing(_ version: NoteVersionRecord, nonceForTesting nonce: AES.GCM.Nonce? = nil) throws -> OutgoingItem {
        // A reader would take a longer one, but the server wouldn't
        guard NoteVersionRecord.isKey(version.versionKey, ofVersionOf: version.noteId) else {
            throw UnsendableItem(kind: "version", id: version.versionKey, field: "versionKey")
        }
        return try seal(.version(body(of: version)), kind: .version, id: version.versionKey, nonce)
    }

    func outgoing(
        _ search: SavedSearchRepository.SavedSearchRecord, nonceForTesting nonce: AES.GCM.Nonce? = nil
    ) throws -> OutgoingItem {
        try seal(.search(body(of: search)), kind: .search, id: search.id, nonce)
    }

    func outgoing(_ deletion: DeletionRecord, nonceForTesting nonce: AES.GCM.Nonce? = nil) throws -> OutgoingItem {
        try seal(.deletion(body(of: deletion)), kind: kind(of: deletion), id: deletion.id, nonce)
    }

    /// The only place that works out what the server is told about an item, all of it from
    /// the body.
    private func seal(
        _ body: SealedBody, kind: BodyItem.Kind, id: String, _ nonce: AES.GCM.Nonce?
    ) throws -> OutgoingItem {
        do {
            let token: String
            var noteId: String?
            var chain: [String] = []
            var blobs: [String] = []
            switch body {
            case .note(let note):
                (token, chain, blobs) = (note.contentHash, note.hashChain, note.attachments.map(\.id))
            case .version(let version):
                (token, noteId, blobs) = (version.contentHash, version.noteId, version.attachments.map(\.id))
            case .search(let search):
                (token, chain) = (search.contentHash, search.hashChain)
            case .deletion(let deletion):
                (token, chain) = (deletion.contentHash, deletion.hashChain)
            }
            // First, as it refuses what the rest relies on
            let written = try body.write()

            // A version's is that of the note state it holds
            func rev(_ token: String) throws -> String {
                try keys.revisionId(kind == .search ? .search : .note, id: noteId ?? id, token: token)
            }
            let name = ItemName(kind: kind.rawValue, id: id, rev: try rev(token))
            let text = String(decoding: written, as: UTF8.self)
            let isGone = if case .deletion = body { true } else { false }
            return OutgoingItem(
                item: SealedItem(
                    kind: name.kind, id: id, noteId: noteId, rev: name.rev,
                    ancestors: try chain.dropFirst().map(rev), blobs: blobs, gone: isGone,
                    data: try nonce.map { try keys.sealItem(name, body: text, nonceForTesting: $0) }
                        ?? keys.sealItem(name, body: text)
                ),
                token: token
            )
        } catch BodyRefusal.field(let field) {
            throw UnsendableItem(kind: kind.rawValue, id: id, field: field)
        } catch is BodyRefusal {
            throw UnsendableItem(kind: kind.rawValue, id: id, field: nil)
        } catch is SealedDataError {
            throw UnsendableItem(kind: kind.rawValue, id: id, field: nil)
        }
    }

    // MARK: - To what is stored

    /// A server's note as this device stores it when it takes it at `now`, with nothing
    /// unsent. `held` is the note it replaces, for what only this device knows. A field the
    /// server's copy lacks is absent, or this client's default: never what `held` has.
    func note(from body: NoteBody, held: NoteRecord?, at now: String) throws -> NoteRecord {
        NoteRecord(
            id: body.id,
            createdAt: body.createdAt,
            modifiedAt: body.modifiedAt,
            syncedAt: now,
            content: try stored(body.content),
            tags: try stored(body.tags),
            attachments: try stored(body.attachments, held: held?.attachments),
            pinned: body.pinned,
            archived: body.archived,
            archivedAt: body.archivedAt,
            locked: body.locked,
            lockedAt: body.lockedAt,
            deleted: body.deleted,
            deletedAt: body.deletedAt,
            version: body.version,
            wordWrap: body.wordWrap ?? true,
            syntaxLanguage: body.syntaxLanguage ?? NoteType.fallback,
            showPreview: held?.showPreview ?? false,
            color: body.color,
            contentHash: body.contentHash,
            parentHash: body.parentHash,
            hashChain: try stored(chain: body.hashChain),
            needsSync: false,
            syncHash: body.contentHash,
            localDeletedAt: body.deleted ? binnedHere(body, held: held) ?? now : nil,
            fromInbox: held?.fromInbox ?? false,
            extra: try ExtraFields.seal(body.extra, key: key)
        )
    }

    /// Since when the note has been in this device's bin, if it's still the same time in it: a
    /// note can have been out of the bin in between. `deletedAt` is another device's word,
    /// so the purge doesn't go by that.
    private func binnedHere(_ body: NoteBody, held: NoteRecord?) -> String? {
        guard let held, held.deleted, let before = held.deletedAt.flatMap({ Date(iso8601: $0) }),
              let after = body.deletedAt.flatMap({ Date(iso8601: $0) }), before == after else { return nil }
        return held.localDeletedAt
    }

    func version(from body: VersionBody, held: NoteVersionRecord?) throws -> NoteVersionRecord {
        NoteVersionRecord(
            versionKey: body.versionKey,
            noteId: body.noteId,
            version: body.version,
            createdAt: body.createdAt,
            syncedAt: body.syncedAt,
            content: try stored(body.content),
            tags: try stored(body.tags),
            attachments: try stored(body.attachments, held: held?.attachments),
            syntaxLanguage: body.syntaxLanguage,
            wordWrap: body.wordWrap,
            showPreview: held?.showPreview,
            color: body.color,
            reason: body.reason,
            contentHash: body.contentHash,
            parentHash: body.parentHash,
            sent: true,
            extra: try ExtraFields.seal(body.extra, key: key)
        )
    }

    func search(from body: SearchBody, at now: String) throws -> SavedSearchRepository.SavedSearchRecord {
        SavedSearchRepository.SavedSearchRecord(
            id: body.id,
            name: try stored(body.name),
            query: try stored(body.query),
            displayOrder: body.order,
            createdAt: body.createdAt,
            modifiedAt: body.modifiedAt,
            syncedAt: now,
            deleted: body.deleted,
            deletedAt: body.deletedAt,
            version: body.version,
            needsSync: false,
            contentHash: body.contentHash,
            // Not in a body by itself
            parentHash: body.hashChain.dropFirst().first,
            hashChain: try stored(chain: body.hashChain),
            syncHash: body.contentHash,
            extra: try ExtraFields.seal(body.extra, key: key)
        )
    }

    /// The deletion of the item that `body` came from, which it doesn't name.
    func deletion(from body: DeletionBody, of kind: BodyItem.Kind, id: String) throws -> DeletionRecord {
        DeletionRecord(
            kind: kind.rawValue, id: id, deletedAt: body.deletedAt, token: body.contentHash,
            chain: try stored(chain: body.hashChain), sent: true, acceptedToken: body.contentHash
        )
    }

    // MARK: - Fields

    /// Reads the fields of one item, each under its name, so that one that can't be read
    /// is known by it.
    private struct Reading {
        let kind: BodyItem.Kind
        let id: String

        func callAsFunction<Value>(_ field: String, _ read: () throws -> Value) throws -> Value {
            // Not the error itself: what a decoder says can quote the text
            do { return try read() } catch { throw UnsendableItem(kind: kind.rawValue, id: id, field: field) }
        }

        func date(_ field: String, _ stored: String) throws -> String {
            guard let date = FieldRules.date(from: stored) else {
                throw UnsendableItem(kind: kind.rawValue, id: id, field: field)
            }
            return date
        }

        func date(_ field: String, _ stored: String?) throws -> String? {
            try stored.map { try date(field, $0) }
        }
    }

    private func naming<Body>(
        _ id: String, _ kind: BodyItem.Kind, _ make: (Reading) throws -> Body
    ) throws -> Body {
        try make(Reading(kind: kind, id: id))
    }

    /// A count that no reader would take is the nearest that it does.
    private static func within(_ most: Int64, _ count: Int) -> Int { min(max(count, 0), Int(most)) }

    /// An empty name or hash is none.
    private func ifAny(_ text: String?) -> String? { text?.isEmpty == true ? nil : text }

    /// The item's chain, repaired as a change would, so that what the server accepted last
    /// is in it. An entry that is no token would be dropped by every reader.
    private func chain(_ item: ChainItem) -> [String] {
        Chain.repair(item).filter(FieldRules.isToken)
    }

    /// By its bytes: `CryptoService.decryptText` drops a byte order mark.
    private func text(_ stored: String) throws -> String { try Self.text(stored, key: key) }

    private static func text(_ stored: String, key: SymmetricKey) throws -> String {
        let bytes = try CryptoService.decrypt(CryptoService.parseEncryptedJSON(stored), key: key)
        let text = String(decoding: bytes, as: UTF8.self)
        guard text.utf8.elementsEqual(bytes) else { throw CryptoError.invalidUTF8 }
        return text
    }

    /// As `NoteRepository.decryptTags`, but a list that can't be read isn't an empty one:
    /// sent, that would take the tags off the note on every device. Only an entry that is no
    /// text is left out.
    private func tags(_ stored: String) throws -> [String] { try Self.tags(stored, key: key) }

    private static func tags(_ stored: String, key: SymmetricKey) throws -> [String] {
        let plain = try text(stored, key: key)
        guard plain.hasPrefix("[") else { return try NoteRepository.decryptTags(stored, key: key) }
        let entries = try JSONDecoder().decode([JSONValue].self, from: Data(plain.utf8))
        return entries.compactMap { if case .string(let tag) = $0 { tag } else { nil } }
    }

    /// Likewise.
    private func attachments(_ stored: String) throws -> [AttachmentBody] { try Self.attachments(stored, key: key) }

    private static func attachments(_ stored: String, key: SymmetricKey) throws -> [AttachmentBody] {
        try JSONDecoder().decode([AttachmentRef].self, from: Data(stored.utf8)).map { ref in
            AttachmentBody(
                id: ref.id,
                // Older builds stored names in the clear
                filename: AttachmentFilename.isEncrypted(ref.filename) ? try text(ref.filename, key: key) : ref.filename,
                mimeType: ref.mimeType,
                size: within(FieldRules.maxWhole, ref.size),
                extra: try ExtraFields.open(ref.extra, key: key)
            )
        }
    }

    private func stored(_ text: String) throws -> String {
        try CryptoService.serializeEncryptedJSON(CryptoService.encryptText(text, key: key))
    }

    private func stored(_ tags: [String]) throws -> String {
        try CryptoService.serializeEncryptedJSON(CryptoService.encryptStringArray(tags, key: key))
    }

    private func stored(chain: [String]) throws -> String {
        try NoteRecord.encoded(Array(chain.prefix(Chain.maxLength)))
    }

    /// `held` is the list it replaces. Where this device keeps the file and its thumbnail
    /// is its own business. The name is kept as it came: it's made safe whenever it's read.
    private func stored(_ attachments: [AttachmentBody], held: String?) throws -> String {
        let held = held.flatMap { try? JSONDecoder().decode([AttachmentRef].self, from: Data($0.utf8)) } ?? []
        let refs = try attachments.map { body in
            let own = held.first { $0.id.hasSameBytes(as: body.id) }
            return AttachmentRef(
                id: body.id,
                filename: try stored(body.filename),
                mimeType: body.mimeType,
                size: body.size,
                data: own?.data ?? body.id,
                thumbnailData: own?.thumbnailData,
                extra: try ExtraFields.seal(body.extra, key: key)
            )
        }
        return String(decoding: try JSONEncoder().encode(refs), as: UTF8.self)
    }
}

extension SyncKeys {
    /// The token of a state from before there were hashes, from its date as this device has it.
    /// The clients write one time in different ways, so its canonical spelling goes in. Any other
    /// text, which they don't all read alike, goes in as it is.
    func legacyToken(kind: String, id: String, stored date: String) throws -> String {
        let isKnown = FieldRules.isDate(date)
        return try legacyToken(kind: kind, id: id, date: isKnown ? FieldRules.canonicalDate(from: date) ?? date : date)
    }
}
