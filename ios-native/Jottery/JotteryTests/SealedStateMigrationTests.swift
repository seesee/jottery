import CryptoKit
import Foundation
import GRDB
import Testing

@testable import Jottery

/// The migration that makes room for sealed sync's state. It runs once, on what
/// may be the only copy of someone's notes, before the password is entered.
struct SealedStateMigrationTests {

    private static let lastBefore = "ios_w3_settings_2"
    /// The last step of v1.3.1, of v1.6.2, and of sealed sync's own first one.
    private static let earlierVersions = ["ios_007_add_envelope", lastBefore, "ios_010_sealed_sync"]
    private static let allTables = [
        "notes", "note_versions", "saved_searches", "note_deletions", "note_sync_metadata", "attachments",
        "settings", "sync_metadata", "encryption_metadata",
    ]

    private func databasePath() throws -> String {
        let dir = FileManager.default.temporaryDirectory
            .appendingPathComponent("jottery-sealed-migration-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        return dir.appendingPathComponent("test.db").path
    }

    /// A vault as the released app leaves it, made by its own migrations.
    private func previousVault(at path: String, upTo last: String = lastBefore, _ fill: (Database) throws -> Void) throws {
        var config = Configuration()
        config.foreignKeysEnabled = true
        let pool = try DatabasePool(path: path, configuration: config)
        try DatabaseManager.migrator.migrate(pool, upTo: last)
        try pool.write(fill)
        try pool.close()
    }

    /// The columns each table has now, and every row of them.
    private func contents(_ path: String, columns: [String: [String]]? = nil) throws -> (columns: [String: [String]], rows: [String: [Row]]) {
        let queue = try DatabaseQueue(path: path)
        defer { try? queue.close() }
        return try queue.read { db in
            var (names, rows) = ([String: [String]](), [String: [Row]]())
            for table in Self.allTables {
                let wanted = try columns?[table] ?? db.columns(in: table).map(\.name)
                names[table] = wanted
                rows[table] = try Row.fetchAll(
                    db, sql: "SELECT \(wanted.map { "\"\($0)\"" }.joined(separator: ", ")) FROM \(table) ORDER BY 1, 2"
                )
            }
            return (names, rows)
        }
    }

    private func insertNote(
        _ db: Database, _ id: String, deleted: Bool = false, deletedAt: String? = nil, localDeletedAt: String? = nil,
        modifiedAt: String = "2026-12-01T10:00:00.000Z", needsSync: Bool = false, syncHash: String? = "hash"
    ) throws {
        // Not JSON: a migration that opened the content or the tags would fail on it
        try db.execute(sql: """
            INSERT INTO notes (id, created_at, modified_at, synced_at, content, tags, attachments, deleted, deleted_at,
                local_deleted_at, needs_sync, content_hash, parent_hash, hash_chain, sync_hash)
            VALUES (?, '2026-11-01T10:00:00Z', ?, '2026-12-01T10:00:05Z', ?, ?, '[]', ?, ?, ?, ?, 'hash', 'parent',
                '["hash","parent"]', ?)
            """, arguments: [
                id, modifiedAt, "ciphertext of \(id)", "tags of \(id)", deleted, deletedAt, localDeletedAt, needsSync, syncHash,
            ])
    }

    private func insertVersion(_ db: Database, key: String, note: String, number: Int, createdAt: String) throws {
        try db.execute(sql: """
            INSERT INTO note_versions (version_key, note_id, version, created_at, synced_at, content, tags, attachments, reason)
            VALUES (?, ?, ?, ?, '2026-12-01T10:00:05Z', ?, 'tags', '[]', 'sync')
            """, arguments: [key, note, number, createdAt, "ciphertext of \(key)"])
    }

    private func fillAwkwardly(_ db: Database) throws {
        let time = "2026-12-05T10:00:00.000Z"
        try insertNote(db, "plain")
        try insertNote(db, "edited", needsSync: true)
        try insertNote(db, "never-synced", needsSync: true, syncHash: nil)
        // By hand: the change is the binning, so all three times agree
        try insertNote(db, "binned-here", deleted: true, deletedAt: time, localDeletedAt: time, modifiedAt: time, needsSync: true)
        try insertNote(db, "binned-here-sent", deleted: true, deletedAt: time, localDeletedAt: time, modifiedAt: time)
        // Another device put it in the bin: the server's time, and this device's
        try insertNote(db, "binned-elsewhere", deleted: true, deletedAt: "2026-12-04T10:00:00Z", localDeletedAt: time)
        // Another device deleted it for good, and this one holds it in the bin
        try insertNote(db, "deleted-elsewhere", deleted: true, deletedAt: time, localDeletedAt: time)
        // The same, but edited since
        try insertNote(db, "deleted-elsewhere-edited", deleted: true, deletedAt: time, localDeletedAt: time, needsSync: true)
        try insertNote(db, "in-conflict", needsSync: true)

        try insertVersion(db, key: "plain:1", note: "plain", number: 1, createdAt: "2026-12-01T09:00:00Z")
        try insertVersion(db, key: "plain:other-device", note: "plain", number: 1, createdAt: "2026-12-01T09:00:00Z")
        try insertVersion(db, key: "plain:local:A", note: "plain", number: 1, createdAt: "2026-12-01T09:00:00Z")
        try insertVersion(db, key: "gone:3", note: "gone", number: 3, createdAt: "2026-12-01T09:00:00Z")

        try db.execute(sql: """
            INSERT INTO note_deletions (id, deleted_at) VALUES
                ('gone', '2026-12-02T10:00:00Z'), ('gone-too', 'not a date'), ('plain', '2026-12-02T10:00:00Z');
            INSERT INTO note_sync_metadata (note_id, synced_at, sync_hash, server_version, last_sync_status, conflict_data)
                VALUES ('in-conflict', '2026-12-01T10:00:05Z', 'theirs', 4, 'conflict', '{"not":"ours"}');
            INSERT INTO saved_searches (id, name, query, created_at, modified_at, needs_sync, deleted) VALUES
                ('s1', 'name', 'query', '2026-12-01T10:00:00Z', '2026-12-01T10:00:00Z', 1, 0),
                ('s2', 'name', 'query', '2026-12-01T10:00:00Z', '2026-12-01T10:00:00Z', 0, 1);
            INSERT INTO attachments (id, filename, mime_type, size, data, uploaded) VALUES
                ('a1', '', '', 3, x'010203', 1), ('a2', '', '', 0, x'', 2);
            UPDATE sync_metadata SET pull_cursor = 'cursor', user_id = 'user', last_sync_at = '2026-12-01T10:00:05Z';
            """)
    }

    @Test func everythingIsAsItWasAndTheNewFieldsHaveTheirDefaults() throws {
        let path = try databasePath()
        try previousVault(at: path, fillAwkwardly)
        let before = try contents(path)

        let db = try DatabaseManager(path: path)

        let after = try contents(path, columns: before.columns)
        for table in Self.allTables {
            #expect(after.rows[table] == before.rows[table], "\(table)")
        }
        let repo = NoteRepository(db: db, versionRepo: VersionRepository(db: db))
        let notes = try db.dbPool.read { try NoteRecord.fetchAll($0) }
        #expect(notes.count == 9)
        #expect(notes.allSatisfy { !$0.onlyBinned && $0.extra == nil })
        #expect(notes.filter(\.deletedElsewhere).map(\.id) == ["deleted-elsewhere"])
        #expect(try db.dbPool.read { try NoteVersionRecord.fetchAll($0) }.allSatisfy { !$0.sent && $0.extra == nil })
        let searches = try db.dbPool.read { try SavedSearchRepository.SavedSearchRecord.fetchAll($0) }
        #expect(searches.count == 2)
        #expect(searches.allSatisfy {
            $0.contentHash == nil && $0.parentHash == nil && $0.hashChain == nil && $0.syncHash == nil && $0.extra == nil
        })

        let syncRepo = SyncRepository(db: db)
        let deletions = try syncRepo.deletions()
        #expect(deletions.count == 3)
        #expect(deletions.allSatisfy { $0.kind == "note" && $0.token == nil && $0.chain == nil && !$0.sent && $0.acceptedToken == nil })
        // "plain" is held here again, so its deletion waits
        #expect(Set(try syncRepo.getPendingDeletions().map(\.id)) == ["gone", "gone-too"])
        #expect(try !syncRepo.isJoined())
        #expect(try syncRepo.unverifiedItems().isEmpty)
        #expect(try syncRepo.heldBackItems().isEmpty)

        let unsent = try notes.filter { try repo.isUnsent($0) }.map(\.id)
        #expect(Set(unsent) == ["edited", "never-synced", "binned-here", "deleted-elsewhere-edited", "in-conflict"])
        #expect(try syncRepo.getMetadata()?.pullCursor == "cursor")
    }

    // MARK: - From every earlier version

    private func tables(_ db: Database) throws -> [String] {
        try String.fetchAll(db, sql: """
            SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%' AND name != 'grdb_migrations' ORDER BY name
            """)
    }

    /// Something of its own in every column of every table: what none of the app's code reads is kept too.
    private func fillAll(_ db: Database) throws {
        // First what others refer to
        for table in try tables(db).sorted(by: { a, b in a == "notes" && b != "notes" }) {
            let columns = try db.columns(in: table)
            func values(_ row: Int) -> [any DatabaseValueConvertible] {
                columns.enumerated().map { index, column in
                    switch column.type.uppercased() {
                    case "INTEGER": column.name == "id" ? 1 : column.name.contains("deleted") ? 0 : index + row
                    case "BLOB": Data([UInt8(index), UInt8(row)])
                    default: column.name == "id" || column.name.hasSuffix("_id") ? "id-\(row)" : "\(table) \(column.name) \(row)"
                    }
                }
            }
            let isOneRow = columns.contains { $0.name == "id" && $0.type.uppercased() == "INTEGER" }
            let names = columns.map { "\"\($0.name)\"" }.joined(separator: ", ")
            for row in isOneRow ? 1...1 : 1...3 {
                try db.execute(
                    sql: "INSERT OR REPLACE INTO \(table) (\(names)) VALUES (\(columns.map { _ in "?" }.joined(separator: ", ")))",
                    arguments: StatementArguments(values(row))
                )
            }
        }
    }

    @Test(arguments: earlierVersions) func everyRowOfEveryTableSurvives(from version: String) throws {
        let path = try databasePath()
        var before: [String: [Row]] = [:]
        try previousVault(at: path, upTo: version) { db in
            try fillAll(db)
            for table in try tables(db) { before[table] = try Row.fetchAll(db, sql: "SELECT * FROM \(table) ORDER BY rowid") }
        }
        #expect(before.count >= 9 && before.values.allSatisfy { !$0.isEmpty })
        #expect((before["sealed_sync"] != nil) == (version == "ios_010_sealed_sync"))

        let db = try DatabaseManager(path: path)

        try db.dbPool.read { db in
            for (table, rows) in before {
                let names = try #require(rows.first).columnNames.map { "\"\($0)\"" }.joined(separator: ", ")
                #expect(try Row.fetchAll(db, sql: "SELECT \(names) FROM \(table) ORDER BY rowid") == rows, "\(table)")
            }
            // Nothing is on its way: a device that was joined has joined to the end
            #expect(try Int.fetchOne(db, sql: "SELECT COUNT(*) FROM sealed_sync WHERE coalesce(joining, owed_key, key_mark) IS NOT NULL") == 0)
            for table in ["notes", "saved_searches"] {
                #expect(try Int.fetchOne(db, sql: "SELECT COUNT(*) FROM \(table) WHERE is_brought = 0") == 3)
            }
            for table in ["sealed_move", "sealed_move_items"] {
                #expect(try Int.fetchOne(db, sql: "SELECT COUNT(*) FROM \(table)") == 0)
            }
        }
    }

    /// Joined before there was a record of the generations seen: what it's in is one.
    @Test func aDeviceThatHadJoinedHasSeenItsOwnGeneration() throws {
        let path = try databasePath()
        try previousVault(at: path, upTo: "ios_010_sealed_sync") { db in
            try db.execute(sql: """
                UPDATE sync_metadata SET user_id = 'user';
                INSERT INTO sealed_sync (id, sync_key, generation, key_id) VALUES (1, 'key', 7, 'id');
                """)
        }
        let repo = SyncRepository(db: try DatabaseManager(path: path))
        #expect(try repo.seenGeneration(userId: "user") == 7 && repo.seenGeneration(userId: "another") == 0)
    }

    @Test func aVaultWithNoServerMigrates() throws {
        let path = try databasePath()
        try previousVault(at: path) { try insertNote($0, "only", needsSync: true, syncHash: nil) }

        let db = try DatabaseManager(path: path)

        #expect(try db.dbPool.read { try NoteRecord.fetchOne($0, key: "only") }?.content == "ciphertext of only")
        #expect(try !SyncRepository(db: db).isJoined())
    }

    /// A migration that stops part-way leaves the vault as it was, and the next
    /// launch runs it again.
    @Test func aMigrationThatFailsAtItsLastStepChangesNothing() throws {
        let path = try databasePath()
        try previousVault(at: path) { db in
            try fillAwkwardly(db)
            try db.execute(sql: "CREATE TABLE sealed_held_back (in_the_way INTEGER)")
        }
        let before = try contents(path)

        #expect(throws: (any Error).self) { try DatabaseManager(path: path) }

        let after = try contents(path)
        #expect(after.columns == before.columns)
        #expect(after.rows == before.rows)

        let queue = try DatabaseQueue(path: path)
        try queue.write { try $0.execute(sql: "DROP TABLE sealed_held_back") }
        try queue.close()
        let db = try DatabaseManager(path: path)
        #expect(try db.dbPool.read { try NoteRecord.fetchCount($0) } == 9)
    }

    @Test func aLargeVaultMigrates() throws {
        let path = try databasePath()
        try previousVault(at: path) { db in
            try db.execute(sql: """
                WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 20000)
                INSERT INTO notes (id, created_at, modified_at, content, tags, attachments, deleted, deleted_at, local_deleted_at)
                SELECT 'note-' || i, '2026-12-01T10:00:00Z', '2026-12-01T10:00:00Z', hex(randomblob(1000)), 'tags', '[]',
                    i % 10 = 0, iif(i % 10 = 0, 'then', NULL), iif(i % 10 = 0, 'then', NULL)
                FROM n
                """)
        }

        let db = try DatabaseManager(path: path)

        #expect(try db.dbPool.read { try NoteRecord.fetchCount($0) } == 20_000)
        #expect(try db.dbPool.read { try NoteRecord.filter(sql: "deleted_elsewhere = 1").fetchCount($0) } == 2_000)
    }

    /// Clients number versions on their own, so two can have one number, and one
    /// time too. What's shown mustn't change from one look to the next.
    @Test func versionsWithOneNumberKeepTheirOrder() throws {
        let path = try databasePath()
        try previousVault(at: path) { db in
            try insertNote(db, "note")
            for key in ["note:b", "note:a", "note:c"] {
                try insertVersion(db, key: key, note: "note", number: 1, createdAt: "2026-12-01T09:00:00Z")
            }
        }
        let repo = VersionRepository(db: try DatabaseManager(path: path))

        #expect(try repo.getVersions(noteId: "note").map(\.versionKey) == ["note:b", "note:a", "note:c"])
    }
}
