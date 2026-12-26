import Foundation
import GRDB

/// CRUD operations on version snapshots in the `note_versions` table.
struct VersionRepository: Sendable {

    let db: DatabaseManager

    // MARK: - Create

    /// Put a note's state into its history. See `createVersion(from:reason:in:)`.
    func createVersion(from record: NoteRecord, reason: String) throws {
        try db.dbPool.write { db in
            try Self.createVersion(from: record, reason: reason, in: db)
        }
    }

    /// Put a note's state into its history, unless it's there already. Never
    /// overwrites another version.
    ///
    /// A state the server has goes under the server's number. Any other is this
    /// device's alone (`NoteVersionRecord.isDeviceLocal`): with changes waiting
    /// to go up, `record.version` is still the number of an earlier state.
    static func createVersion(from record: NoteRecord, reason: String, in db: Database) throws {
        let history = try NoteVersionRecord.filter(Column("note_id") == record.id).fetchAll(db)
        guard !history.contains(where: { $0.isSameState(as: record) }) else { return }

        var version = NoteVersionRecord.from(record, reason: reason)
        // The same hash with other attachments is what a released build left
        // behind, so what the server has under this number isn't certain.
        let hashIsStale = record.contentHash != nil && history.contains { $0.contentHash == record.contentHash }
        let numberIsTaken = history.contains { $0.versionKey == version.versionKey }
        if record.needsSync || hashIsStale || numberIsTaken {
            version.versionKey = NoteVersionRecord.deviceLocalKey(noteId: record.id)
        }
        try version.insert(db)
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

    /// The versions of a note that may go to the server: those with a server
    /// number, in its order.
    func getVersionsToPush(noteId: String) throws -> [NoteVersionRecord] {
        try db.dbPool.read { db in
            try NoteVersionRecord
                .filter(Column("note_id") == noteId)
                .filter(sql: "NOT \(NoteVersionRecord.isDeviceLocalSQL)")
                .order(Column("version").asc)
                .fetchAll(db)
        }
    }

    // MARK: - Upsert

    /// Insert or replace a version record (used when storing pulled versions from server).
    func insertOrReplace(_ record: NoteVersionRecord) throws {
        try db.dbPool.write { db in
            try record.save(db)
        }
    }

    /// Insert a version unless one with this key is already here.
    func insertIfAbsent(_ record: NoteVersionRecord) throws {
        try db.dbPool.write { db in
            try record.insert(db, onConflict: .ignore)
        }
    }

    // MARK: - Delete

}
