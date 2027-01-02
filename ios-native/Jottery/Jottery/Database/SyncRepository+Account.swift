import Foundation
import GRDB

/// What is remembered of the person's answers about the account, and of its password. It belongs to one connection and
/// goes with that.
struct AccountNotes: Codable, Equatable, Sendable {
    enum Emptied: String, Codable, Sendable { case asked, paused }

    /// "Later" was the answer to the upgrade, which is then only in the settings.
    var isUpgradeOffered = false
    /// The server's notes were deleted, and the person was asked what to do, or has chosen to keep sync paused.
    var emptied: Emptied?
    /// They have stopped the move that is stored, or it waits for something that only they can do, so it doesn't go on by itself.
    var isMoveStopped = false
    /// What is known of why the server's key doesn't open with this vault's password. Only good while that is so
    /// (`SyncRepository.keyMark`).
    var passwordCase: PasswordCase?
}

extension SyncRepository {
    /// What can't be read is as if nothing had been answered: the person is asked again.
    func accountNotes() throws -> AccountNotes { try db.dbPool.read(Self.accountNotes) }

    private static func accountNotes(in db: Database) throws -> AccountNotes {
        try String.fetchOne(db, sql: "SELECT account_notes FROM sync_metadata WHERE id = 1")
            .flatMap { try? JSONDecoder().decode(AccountNotes.self, from: Data($0.utf8)) } ?? AccountNotes()
    }

    /// Nothing is written if nothing changes, nor once `connection` is over. Returns what is stored then.
    @discardableResult
    func changeAccountNotes(ifStill connection: Int, _ change: (inout AccountNotes) -> Void) throws -> AccountNotes {
        func changed(_ notes: AccountNotes) -> AccountNotes {
            var new = notes
            change(&new)
            return new
        }
        let now = try accountNotes()
        guard changed(now) != now else { return now }
        let turns = db.syncTurns
        return try db.dbPool.write { db in
            let notes = try Self.accountNotes(in: db)
            guard connection == turns.connection else { return notes }
            let new = changed(notes)
            let text = String(decoding: try JSONEncoder().encode(new), as: UTF8.self)
            try db.execute(sql: "UPDATE sync_metadata SET account_notes = ? WHERE id = 1", arguments: [text])
            return new
        }
    }

    /// Whether the server is still to be sent this account's key under the password of now: by version 1, or of a sealed
    /// account, or of a move.
    func isPasswordOwed() throws -> Bool {
        try db.dbPool.read { db in
            try Bool.fetchOne(db, sql: """
                SELECT EXISTS (SELECT 1 FROM sync_metadata WHERE pending_wrapped_key IS NOT NULL)
                    OR EXISTS (SELECT 1 FROM sealed_sync WHERE owed_key IS NOT NULL)
                    OR EXISTS (SELECT 1 FROM sealed_move WHERE owed_key IS NOT NULL AND purpose != 'first')
                """) == true
        }
    }

    /// Of the move that is stored.
    func countLeftBehind() throws -> Int { try db.dbPool.read { try Self.leftBehind(in: $0).count } }
}
