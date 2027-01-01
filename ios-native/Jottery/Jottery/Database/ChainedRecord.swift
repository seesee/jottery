import CryptoKit
import Foundation
import GRDB

/// A synced item as it's stored, by what its chain is made from (`Chain`).
protocol ChainedRecord {
    /// Its kind in sealed sync.
    static var kind: String { get }
    var id: String { get }
    var modifiedAt: String { get }
    var syncedAt: String? { get }
    var contentHash: String? { get set }
    var parentHash: String? { get set }
    /// A JSON array.
    var hashChain: String? { get set }
    var syncHash: String? { get set }
    var needsSync: Bool { get set }
    var lackedToken: String? { get set }
}

extension NoteRecord: ChainedRecord {
    static let kind = "note"
}

extension SavedSearchRepository.SavedSearchRecord: ChainedRecord {
    static let kind = "search"
}

enum RecordChangeError: Error, Equatable {
    /// The item is from before there were hashes, and only the vault's key can say
    /// what its token is.
    case keyNeeded
}

/// Only for a device that has joined a sealed account.
extension ChainedRecord {

    /// The token of this state: its hash or, from before there were any, the token that
    /// every device makes for it from its date.
    func ownToken(key: SymmetricKey?, in db: Database) throws -> String {
        if let hash = contentHash?.nonEmpty { return hash }
        guard let key, let syncKey = try SyncRepository.syncKey(key: key, in: db) else {
            throw RecordChangeError.keyNeeded
        }
        return try ownToken(keys: SyncKeys(syncKey: syncKey))
    }

    func ownToken(keys: SyncKeys) throws -> String {
        if let hash = contentHash?.nonEmpty { return hash }
        return try keys.legacyToken(kind: Self.kind, id: id, stored: modifiedAt)
    }

    /// Whether this holds something that no server has accepted: it's marked as changed, or
    /// never was accepted at all. For a search, that's all that "unsent" means. A note in a
    /// conflict is unsent as well: `NoteRepository.isUnsent`.
    var isMarkedUnsent: Bool { needsSync || (syncHash == nil && syncedAt == nil) }

    /// Whether it's only unsent because the account lacks it as it is. Nobody here has changed that, so to the
    /// rules of a pull it's an item in step. A note in a conflict is changed all the same.
    var isOnlyLacked: Bool { lackedToken != nil && lackedToken == contentHash }

    /// However each was written.
    func hasSameChain(as other: Self) -> Bool {
        func decoded(_ chain: String?) -> [String]? { chain.flatMap { try? JSONDecoder().decode([String].self, from: Data($0.utf8)) } }
        return hashChain == other.hashChain || decoded(hashChain) == decoded(other.hashChain)
    }

    /// For a backup, which isn't to have a mark that says nothing any more.
    var markedLackedToken: String? { needsSync && (isOnlyLacked || (self as? NoteRecord)?.onlyBinned == true) ? lackedToken : nil }

    /// Have it go up as it is, as the account lacks that. `hasChange`: something else is unsent than that, and
    /// `isBinning`, no more than that the note was put in the bin, which a deletion may take along too.
    mutating func isLacked(as token: String, over accepted: String?, hasChange: Bool, isBinning: Bool = false) {
        let before = isBinning ? lackedToken ?? (isMarkedUnsent ? syncHash : nil) : nil
        lackedToken = hasChange ? before : token
        (contentHash, syncHash, needsSync) = (token, accepted, true)
    }

    /// The last token of the item that a server accepted. With nothing marked as unsent
    /// that's its own, conflict or not, and `syncHash` can be out of date.
    func acceptedToken(key: SymmetricKey?, in db: Database) throws -> String? {
        isMarkedUnsent ? syncHash : try ownToken(key: key, in: db)
    }

    func chainItem(key: SymmetricKey?, in db: Database) throws -> ChainItem {
        chainItem(token: try ownToken(key: key, in: db))
    }

    /// `token` is the item's own.
    func chainItem(token: String) -> ChainItem {
        ChainItem(
            contentHash: token,
            parentHash: parentHash,
            hashChain: hashChain.flatMap { try? JSONDecoder().decode([String].self, from: Data($0.utf8)) },
            acceptedToken: isMarkedUnsent ? syncHash : token
        )
    }

    /// Give the item a new token, which no server has. `accepted` is the last that one had.
    mutating func revise(to revision: Revision, accepted: String?) throws {
        contentHash = revision.contentHash
        parentHash = revision.parentHash
        hashChain = try Self.encoded(revision.hashChain)
        syncHash = accepted
        needsSync = true
        lackedToken = nil
    }

    static func encoded(_ chain: [String]) throws -> String {
        String(decoding: try JSONEncoder().encode(chain), as: UTF8.self)
    }
}

extension ChainedRecord where Self: FetchableRecord & TableRecord {

    /// Call this before marking an item to be sent again just as it is: from then on, only
    /// `syncHash` says which state the server has. Not joined, it does nothing.
    static func noteAccepted(id: String, key: SymmetricKey?, in db: Database) throws {
        guard try SyncRepository.isJoined(in: db), let item = try fetchOne(db, key: id), !item.needsSync else { return }
        try db.execute(
            sql: "UPDATE \(databaseTableName) SET sync_hash = ? WHERE id = ?",
            arguments: [item.acceptedToken(key: key, in: db), id]
        )
    }
}

extension String {
    /// For a content hash: an empty one is none.
    var nonEmpty: String? { isEmpty ? nil : self }

    /// Whether both are the same bytes of UTF-8. `==` takes an é that's one character for
    /// one made of an e and an accent, but text in a body is never normalised.
    func hasSameBytes(as other: String) -> Bool {
        utf8.count == other.utf8.count && Data(utf8) == Data(other.utf8)
    }
}

/// Whether two states of an item differ in what a sealed body holds, going by what the
/// fields say: encrypting the same text again gives another ciphertext.
///
/// Equal ciphertext isn't decrypted, so a flag costs nothing to compare. A text that
/// can't be read counts as different.
struct BodyComparison {
    let key: SymmetricKey?

    enum Difference {
        case none
        /// It was put in the bin, and that is all.
        case binned
        case other
    }

    /// The fields of `NoteBody`, but for those that say which state it is and when it was
    /// made. The preview isn't in a body: every device has its own.
    ///
    /// The text comes last, so that it's only decrypted if nothing else says it already.
    func difference(from before: NoteRecord, to after: NoteRecord) -> Difference {
        let isSame = before.pinned == after.pinned
            && before.archived == after.archived && sameDate(before.archivedAt, after.archivedAt)
            && before.locked == after.locked && sameDate(before.lockedAt, after.lockedAt)
            && before.wordWrap == after.wordWrap
            && before.syntaxLanguage.hasSameBytes(as: after.syntaxLanguage)
            && sameName(before.color, after.color)
            && sameDate(before.createdAt, after.createdAt)
            && sameAttachments(before.attachments, after.attachments)
            && sameText(before.extra, after.extra)
            && same(before.tags, after.tags) { try NoteRepository.decryptTags($0, key: $1).map { Data($0.utf8) } }
            && sameText(before.content, after.content)
        return binDifference(
            isSame, before: (before.deleted, before.deletedAt), after: (after.deleted, after.deletedAt)
        )
    }

    /// The fields of `SearchBody`, likewise.
    func difference(
        from before: SavedSearchRepository.SavedSearchRecord, to after: SavedSearchRepository.SavedSearchRecord
    ) -> Difference {
        let isSame = before.displayOrder == after.displayOrder
            && sameDate(before.createdAt, after.createdAt)
            && sameText(before.extra, after.extra)
            && sameText(before.name, after.name)
            && sameText(before.query, after.query)
        return binDifference(
            isSame, before: (before.deleted, before.deletedAt), after: (after.deleted, after.deletedAt)
        )
    }

    /// Whether a version shows what the note does. Its flags aren't in its history.
    func isSame(_ version: NoteVersionRecord, as note: NoteRecord) -> Bool {
        (version.syntaxLanguage ?? "").hasSameBytes(as: note.syntaxLanguage)
            && version.wordWrap == note.wordWrap && sameName(version.color, note.color)
            && sameAttachments(version.attachments, note.attachments)
            && sameText(version.extra, note.extra)
            && same(version.tags, note.tags) { try NoteRepository.decryptTags($0, key: $1).map { Data($0.utf8) } }
            && sameText(version.content, note.content)
    }

    /// Whether a version shows all that another does. Clients of old left out what they didn't
    /// know, so the other may lack its type or word wrap, but not the version itself.
    func isSame(_ version: NoteVersionRecord, as other: NoteVersionRecord) -> Bool {
        (other.syntaxLanguage == nil || version.syntaxLanguage == other.syntaxLanguage)
            && (other.wordWrap == nil || version.wordWrap == other.wordWrap)
            && sameName(version.color, other.color)
            && sameAttachments(version.attachments, other.attachments)
            && sameText(version.extra, other.extra)
            && same(version.tags, other.tags) { try NoteRepository.decryptTags($0, key: $1).map { Data($0.utf8) } }
            && sameText(version.content, other.content)
    }

    private func binDifference(
        _ isOtherwiseSame: Bool, before: (deleted: Bool, at: String?), after: (deleted: Bool, at: String?)
    ) -> Difference {
        guard isOtherwiseSame else { return .other }
        if before.deleted == after.deleted { return sameDate(before.at, after.at) ? .none : .other }
        return after.deleted ? .binned : .other
    }

    /// Clients don't format their dates alike.
    private func sameDate(_ before: String?, _ after: String?) -> Bool {
        guard let before, let after else { return before == nil && after == nil }
        if before.hasSameBytes(as: after) { return true }
        guard let was = Date(iso8601: before) else { return false }
        return was == Date(iso8601: after)
    }

    /// An empty name isn't written into a body.
    private func sameName(_ before: String?, _ after: String?) -> Bool {
        (before ?? "").hasSameBytes(as: after ?? "")
    }

    private func sameText(_ before: String?, _ after: String?) -> Bool {
        same(before, after) {
            Data(try CryptoService.decryptText(CryptoService.parseEncryptedJSON($0), key: $1).utf8)
        }
    }

    private func same<Value: Equatable>(
        _ before: String?, _ after: String?, opened: (String, SymmetricKey) throws -> Value
    ) -> Bool {
        guard let before, let after else { return before == nil && after == nil }
        if before.hasSameBytes(as: after) { return true }
        guard let key,
              let was = try? opened(before, key), let `is` = try? opened(after, key) else { return false }
        return was == `is`
    }

    private func sameAttachments(_ before: String, _ after: String) -> Bool {
        if before.hasSameBytes(as: after) { return true }
        guard let was = try? JSONDecoder().decode([AttachmentRef].self, from: Data(before.utf8)),
              let now = try? JSONDecoder().decode([AttachmentRef].self, from: Data(after.utf8)),
              was.count == now.count else { return false }
        return zip(was, now).allSatisfy {
            $0.id.hasSameBytes(as: $1.id) && $0.mimeType.hasSameBytes(as: $1.mimeType) && $0.size == $1.size
                && sameText($0.filename, $1.filename) && sameText($0.extra, $1.extra)
        }
    }
}
