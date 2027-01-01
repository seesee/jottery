import CryptoKit
import Foundation
import GRDB

/// CRUD operations on version snapshots in the `note_versions` table.
struct VersionRepository: Sendable {

    let db: DatabaseManager

    // MARK: - Create

    /// Put a note's state into its history. See `createVersion(from:reason:key:in:)`.
    func createVersion(from record: NoteRecord, reason: String, key: SymmetricKey? = nil) throws {
        try db.dbPool.write { db in
            try Self.createVersion(from: record, reason: reason, key: key, in: db)
        }
    }

    /// The same for a state that today's sync has sent and the server has taken, under the number
    /// that it has there. The note itself can have been edited meanwhile, or be gone, and then its
    /// history is too.
    func createVersion(ofTaken sent: NoteRecord, key: SymmetricKey) throws {
        var taken = sent
        taken.needsSync = false
        try db.dbPool.write { [taken] db in
            guard try NoteRecord.exists(db, key: taken.id) else { return }
            try Self.createVersion(from: taken, reason: "sync", key: key, in: db)
        }
    }

    /// Put a note's state into its history, unless it's there already. Never
    /// overwrites another version.
    ///
    /// A state the server has goes under the server's number. Any other is this
    /// device's alone (`NoteVersionRecord.isDeviceLocal`): with changes waiting
    /// to go up, `record.version` is still the number of an earlier state. Once
    /// the server takes that state, its version is given the number too, so that
    /// it's sent like any other.
    ///
    /// Once this device has joined a sealed account, every version has a UUID and may go
    /// up, whether or not the server has had that state. One that's this device's alone
    /// stays so: it gets no number, and its state isn't stored again under a UUID. `key`
    /// is for a note from before there were hashes, which has its token as one then. A flag gives
    /// a note another token, but history shows none, so that alone makes no version.
    /// A token that stood for two states of a note (`SyncRepository.twofoldToken`) can have both here, the second under a new one.
    /// `staysHere`: joined too, it's to be this device's alone.
    static func createVersion(
        from record: NoteRecord, reason: String, key: SymmetricKey?, staysHere: Bool = false, in db: Database
    ) throws {
        let history = try NoteVersionRecord.filter(Column("note_id") == record.id).fetchAll(db)
        guard try !SyncRepository.isJoined(in: db) else {
            var version = NoteVersionRecord.from(record, reason: reason)
            version.versionKey = staysHere ? NoteVersionRecord.deviceLocalKey(noteId: record.id) : CryptoService.generateUUID()
            version.extra = record.extra
            let comparison = BodyComparison(key: key)
            if let token = record.contentHash, try token == SyncRepository.twofoldToken(of: record.id, in: db) {
                // The same token in the history can be that of the other state
                guard !history.contains(where: { comparison.isSame($0, as: version) }) else { return }
                if history.contains(where: { $0.contentHash == token }) { version.contentHash = SyncKeys.newToken() }
            } else {
                guard !history.contains(where: { $0.isSameState(as: record) }) else { return }
                if key != nil { version.contentHash = try record.ownToken(key: key, in: db) }
                guard !history.contains(where: { $0.contentHash != nil && $0.contentHash == version.contentHash
                    && $0.hasSameAttachments(as: record) }) else { return }
                let newest = history.enumerated().filter { !$1.isDeviceLocal }.max {
                    (Date(iso8601: $0.element.createdAt) ?? .distantPast, $0.offset)
                        < (Date(iso8601: $1.element.createdAt) ?? .distantPast, $1.offset)
                }?.element
                if let newest, comparison.isSame(newest, as: record) { return }
            }
            try version.insert(db)
            return
        }
        let sameState = history.filter { $0.isSameState(as: record) }
        guard sameState.allSatisfy(\.isDeviceLocal) else { return }

        var version = NoteVersionRecord.from(record, reason: reason)
        // The same hash with other attachments is what a released build left
        // behind, so what the server has under this number isn't certain.
        let hashIsStale = record.contentHash != nil && history.contains {
            $0.contentHash == record.contentHash && !$0.hasSameAttachments(as: record)
        }
        let numberIsTaken = history.contains { $0.versionKey == version.versionKey }
        let isNumbered = !record.needsSync && !hashIsStale && !numberIsTaken

        if let held = sameState.first {
            guard isNumbered else { return }
            try db.execute(sql: """
                UPDATE note_versions SET version_key = ?, version = ?, synced_at = ?, reason = ? WHERE version_key = ?
            """, arguments: [version.versionKey, version.version, version.syncedAt, version.reason, held.versionKey])
            return
        }
        if !isNumbered {
            version.versionKey = NoteVersionRecord.deviceLocalKey(noteId: record.id)
        }
        try version.insert(db)
    }

    private static let replacedReason = "pre-overwrite"

    /// Put a note that a backup's copy replaces into its history, unless a version there shows
    /// the same. For a device that hasn't joined: `JoinedRestore` does it for one that has.
    ///
    /// The version is this device's alone, whatever the server has: under a number, it could
    /// keep out one that the backup has. No part of it is one that can't be read, which would
    /// only stop `VaultReKeyService`: a note whose text can't be has nothing to keep.
    static func keepReplaced(_ record: NoteRecord, key: SymmetricKey?, in db: Database) throws {
        if let key, SyncService.decryptNoteForDisplay(content: record.content, tags: record.tags, key: key) == nil { return }
        var version = NoteVersionRecord.from(record, reason: replacedReason)
        version.versionKey = NoteVersionRecord.deviceLocalKey(noteId: record.id)
        version.extra = record.extra
        if let key { try leaveOutUnreadable(of: &version, key: key) }
        let history = try NoteVersionRecord.filter(Column("note_id") == record.id).fetchAll(db)
        guard !history.contains(where: { BodyComparison(key: key).isSame($0, as: version) }) else { return }
        try version.insert(db)
    }

    /// Leaves out the files whose name doesn't open, and unknown fields that don't.
    private static func leaveOutUnreadable(of version: inout NoteVersionRecord, key: SymmetricKey) throws {
        func opens(_ stored: String) -> Bool {
            (try? CryptoService.decrypt(CryptoService.parseEncryptedJSON(stored), key: key)) != nil
        }
        version.extra = version.extra.flatMap { opens($0) ? $0 : nil }

        let files = SyncService.decodeAttachments(version.attachments)
        let readable = files
            .filter { !AttachmentFilename.isEncrypted($0.filename) || opens($0.filename) }
            .map { file in
                var file = file
                file.extra = file.extra.flatMap { opens($0) ? $0 : nil }
                return file
            }
        guard readable != files || files.isEmpty else { return }
        version.attachments = String(decoding: try JSONEncoder().encode(readable), as: UTF8.self)
    }

    // MARK: - Read

    /// Every version of a note, oldest state first. Numbers can't give the order,
    /// as a device-local version repeats the one its note was at, and clients
    /// don't format their timestamps alike, so those are compared as times.
    func getVersions(noteId: String) throws -> [NoteVersionRecord] {
        let versions = try db.dbPool.read { db in
            try NoteVersionRecord
                .filter(Column("note_id") == noteId)
                .order(Column.rowID)
                .fetchAll(db)
        }
        return versions.enumerated()
            .map { (created: Date(iso8601: $1.createdAt) ?? .distantPast, position: $0, version: $1) }
            .sorted { ($0.created, $0.position) < ($1.created, $1.position) }
            .map(\.version)
    }

    /// The versions of a note that today's sync sends: those with a server number, in its
    /// order. One with a UUID, or that shares another's number, waits for sealed sync. Any
    /// number made up for it could be one that another device comes to by itself, and
    /// would then lose a version over.
    func getVersionsToPush(noteId: String) throws -> [NoteVersionRecord] {
        try db.dbPool.read { db in
            try NoteVersionRecord
                .filter(Column("note_id") == noteId)
                .filter(sql: NoteVersionRecord.isNumberedSQL)
                .order(Column("version").asc)
                .fetchAll(db)
        }
    }

    // MARK: - Insert

    /// Insert a pulled version, unless one with this key is
    /// already here. Joined, one of another state gets another key.
    func insertIfAbsent(_ record: NoteVersionRecord) throws {
        try db.dbPool.write { db in
            if try SyncRepository.isJoined(in: db) { return try JoinedRestore(key: nil, db: db).restore(record) }
            try record.insert(db, onConflict: .ignore)
        }
    }

    /// The same for one from a backup. It takes the place of what `keepReplaced` stored of
    /// the same state, or history would have that twice, unless it says less. Not that of
    /// other device-local ones, which can come from the same backup.
    func restore(_ record: NoteVersionRecord, key: SymmetricKey) throws {
        try db.dbPool.write { db in
            if try SyncRepository.isJoined(in: db) { return try JoinedRestore(key: nil, db: db).restore(record) }
            var record = record
            if try NoteVersionRecord.exists(db, key: record.versionKey) {
                // Two devices can each have gone on from one number. Another state is stored under an id of its
                // own, once
                let history = try NoteVersionRecord
                    .filter(Column("note_id") == record.noteId).filter(sql: "NOT \(NoteVersionRecord.isDeviceLocalSQL)")
                    .fetchAll(db)
                guard !history.contains(where: { BodyComparison(key: key).isSame($0, as: record) }) else { return }
                record.versionKey = CryptoService.generateUUID()
            }
            if let hash = record.contentHash?.nonEmpty {
                let kept = try NoteVersionRecord
                    .filter(Column("note_id") == record.noteId && Column("content_hash") == hash)
                    .filter(Column("reason") == Self.replacedReason)
                    .filter(sql: NoteVersionRecord.isDeviceLocalSQL)
                    .fetchAll(db)
                for version in kept where BodyComparison(key: key).isSame(record, as: version) { try version.delete(db) }
            }
            try record.insert(db)
        }
    }
}
