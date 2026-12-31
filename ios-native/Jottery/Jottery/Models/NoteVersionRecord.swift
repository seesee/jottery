import Foundation
import GRDB

/// On-disk version snapshot. Maps directly to the `note_versions` SQLite table.
struct NoteVersionRecord: Codable, FetchableRecord, PersistableRecord, Identifiable {
    static let databaseTableName = "note_versions"

    // MARK: - Columns

    /// The primary key: `<noteId>:<version>`, `<noteId>:local:<uuid>` for a state the
    /// server never had (see `isDeviceLocal`), or under sealed sync a UUID.
    var versionKey: String
    var noteId: String
    var version: Int
    var createdAt: String          // ISO 8601
    var syncedAt: String           // ISO 8601
    var content: String            // Encrypted JSON
    var tags: String               // Encrypted JSON (storage format — single blob)
    var attachments: String        // JSON array
    var syntaxLanguage: String?
    var wordWrap: Bool?
    var showPreview: Bool?
    var color: String?
    var reason: String             // The values are listed in docs/backup-format.md
    var contentHash: String?
    var parentHash: String?
    /// A server holds it, under sealed sync. False on a version that's only waiting
    /// to go up and on one that never may: `isDeviceLocal` tells those apart.
    var sent: Bool = false
    /// As `NoteRecord.extra`.
    var extra: String?

    var id: String { versionKey }

    // MARK: - Column Mapping

    enum Columns: String, ColumnExpression {
        case versionKey = "version_key"
        case noteId = "note_id"
        case version
        case createdAt = "created_at"
        case syncedAt = "synced_at"
        case content
        case tags
        case attachments
        case syntaxLanguage = "syntax_language"
        case wordWrap = "word_wrap"
        case showPreview = "show_preview"
        case color
        case reason
        case contentHash = "content_hash"
        case parentHash = "parent_hash"
        case sent
        case extra
    }

    // MARK: - Coding Keys

    enum CodingKeys: String, CodingKey {
        case versionKey = "version_key"
        case noteId = "note_id"
        case version
        case createdAt = "created_at"
        case syncedAt = "synced_at"
        case content
        case tags
        case attachments
        case syntaxLanguage = "syntax_language"
        case wordWrap = "word_wrap"
        case showPreview = "show_preview"
        case color
        case reason
        case contentHash = "content_hash"
        case parentHash = "parent_hash"
        case sent
        case extra
    }

    // MARK: - Versions Only This Device Has

    /// Whether this is a state the server never had, so there's no server number
    /// to file it under. Its key can't equal a numbered one, and `version` only
    /// says which version the note was at. It's never sent to the server, nor
    /// put in a backup: another client restoring it would send it. If the server
    /// later takes the state as it is, `VersionRepository.createVersion` gives
    /// it a number.
    var isDeviceLocal: Bool { versionKey.hasPrefix("\(noteId):local:") }

    /// `isDeviceLocal`, for a query on `note_versions`.
    static let isDeviceLocalSQL = "substr(version_key, length(note_id) + 1, 7) = ':local:'"

    /// Whether the key is the one that today's sync goes by, `<noteId>:<version>`.
    static let isNumberedSQL = "version_key = note_id || ':' || version"

    /// Whether `key` can be that of a version of the note: a UUID, or from before
    /// those, the note's id and a colon followed by anything. That's what a sealed
    /// body may say, and 200 bytes without control characters is all the protocol takes.
    static func isKey(_ key: String, ofVersionOf noteId: String) -> Bool {
        if SyncValidation.isId(key) { return true }
        return key.utf8.count <= 200 && key.utf8.starts(with: "\(noteId):".utf8)
            && !key.unicodeScalars.contains { $0.properties.generalCategory == .control }
    }

    static func deviceLocalKey(noteId: String) -> String { "\(noteId):local:\(UUID().uuidString)" }

    /// Whether this holds the same content and attachments as `note`. The hash
    /// alone can't say: released builds changed attachments without moving it on.
    func isSameState(as note: NoteRecord) -> Bool {
        guard hasSameAttachments(as: note) else { return false }
        guard contentHash != nil || note.contentHash != nil else {
            return content.hasSameBytes(as: note.content) && tags.hasSameBytes(as: note.tags)
        }
        return contentHash == note.contentHash
    }

    func hasSameAttachments(as note: NoteRecord) -> Bool {
        if attachments.hasSameBytes(as: note.attachments) { return true }
        guard let mine = Self.attachmentIds(attachments), let theirs = Self.attachmentIds(note.attachments) else {
            return false
        }
        return mine.elementsEqual(theirs) { $0.hasSameBytes(as: $1) }
    }

    private static func attachmentIds(_ json: String) -> [String]? {
        try? JSONDecoder().decode([AttachmentRef].self, from: Data(json.utf8)).map(\.id).sorted()
    }

    // MARK: - Factory

    /// A version snapshot of a NoteRecord, under the server's number.
    static func from(_ note: NoteRecord, reason: String) -> NoteVersionRecord {
        let now = ISO8601DateFormatter.jottery.string(from: Date())
        return NoteVersionRecord(
            versionKey: "\(note.id):\(note.version)",
            noteId: note.id,
            version: note.version,
            createdAt: note.modifiedAt,
            syncedAt: now,
            content: note.content,
            tags: note.tags,
            attachments: note.attachments,
            syntaxLanguage: note.syntaxLanguage,
            wordWrap: note.wordWrap,
            showPreview: note.showPreview,
            color: note.color,
            reason: reason,
            contentHash: note.contentHash,
            parentHash: note.parentHash
        )
    }
}
