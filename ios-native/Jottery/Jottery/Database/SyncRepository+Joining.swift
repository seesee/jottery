import CryptoKit
import Foundation
import GRDB

// What a device holds from before it joined a sealed account (`SyncRepository.join`). It's in the account from
// the one transaction that stores the key, which makes all of that ready for the pull as well. From then on
// `sealed_sync.joining` says that it's still to be held against what the account has. That takes one pull from
// the beginning, by whichever sync gets to it, and the last page's transaction ends it (`SealedArrivals`).

extension SyncRepository {
    /// Whether this device is in an account, and what it holds from before isn't held against that yet.
    /// Until then nothing goes up.
    func isComparing() throws -> Bool { try db.dbPool.read(Self.isComparing) }

    static func isComparing(in db: Database) throws -> Bool {
        try Bool.fetchOne(db, sql: "SELECT joining IS NOT NULL FROM sealed_sync") == true
    }

    // MARK: - Before the pull

    /// An item from before, without its text.
    private struct OldRow {
        let item: SealedJoinRules.OldItem
        /// That it's unsent only because another account lacked it is no change.
        let isChanged: Bool
        /// The same, but of a note that was put in the bin and nothing else.
        let isOnlyBinned: Bool
        let parentHash, hashChain, acceptedToken: String?
        /// The other side of the conflict that a note is in.
        let otherSide: SealedJoinRules.OldItem?

        init(_ row: Row, kind: BodyItem.Kind) {
            let hash: String? = row["content_hash"], syncHash: String? = row["sync_hash"]
            item = SealedJoinRules.OldItem(kind: kind, id: row["id"], date: row["modified_at"], contentHash: hash)
            (isChanged, isOnlyBinned) = (row["is_changed"], row["is_only_binned"])
            (parentHash, hashChain) = (row["parent_hash"], row["hash_chain"])
            otherSide = (row["other_date"] as String?).map { .init(kind: kind, id: row["id"], date: $0, contentHash: row["other_hash"]) }
            // With nothing marked, a server has this very state, conflict or not
            let isMarked = row["needs_sync"] || (syncHash == nil && row["synced_at"] == nil)
            acceptedToken = SealedJoinRules.realToken(isMarked ? syncHash : hash)
        }
    }

    /// Give every unsent note and search a token that nothing else has, as its hash may not have moved with the
    /// change, and every other one without a hash the token that all devices make for it. Conflicts stay until
    /// the pull settles them, and deletions too, but for those whose note is here again.
    static func prepareItems(keys: SyncKeys, key: SymmetricKey, in db: Database) throws {
        // Only a note in the bin is there for a deletion
        try db.execute(sql: """
            DELETE FROM note_deletions WHERE token IS NULL AND (
                (kind = 'note' AND id IN (SELECT id FROM notes)) OR (kind = 'search' AND id IN (SELECT id FROM saved_searches)));
            UPDATE notes SET deleted_elsewhere = 0 WHERE deleted_elsewhere = 1 AND deleted = 0;
            """)

        // That a note was only put in the bin is told by its hashes, of which one is another after this
        let notes = try Row.fetchAll(db, sql: """
            SELECT id, modified_at, notes.synced_at, content_hash, parent_hash, hash_chain, notes.sync_hash, needs_sync,
                \(NoteRepository.isChangedSQL) AS is_changed, other.synced_at AS other_date, other.sync_hash AS other_hash,
                needs_sync = 1 AND (only_binned = 1 OR (deleted = 1 AND content_hash IS notes.sync_hash AND notes.sync_hash IS NOT NULL))
                    AND other.note_id IS NULL AS is_only_binned
            FROM notes LEFT JOIN note_sync_metadata AS other ON other.note_id = notes.id AND other.conflict_data IS NOT NULL
            """)
        for row in notes {
            let old = OldRow(row, kind: .note)
            // One that can't be read still says which token the other side has
            let conflict = old.otherSide == nil ? nil : try ConflictRepository.stored(noteId: old.item.id, key: key, in: db)
            try prepare(old, itsChain: conflict?.serverHashChain, in: "notes", keys: keys, db)
        }
        let searches = try Row.fetchAll(db, sql: """
            SELECT id, modified_at, synced_at, content_hash, parent_hash, hash_chain, sync_hash, needs_sync,
                (needs_sync = 1 OR (sync_hash IS NULL AND synced_at IS NULL))
                    AND NOT (lacked_token IS NOT NULL AND lacked_token IS content_hash) AS is_changed,
                0 AS is_only_binned
            FROM saved_searches
            """)
        for row in searches { try prepare(OldRow(row, kind: .search), in: "saved_searches", keys: keys, db) }

        // What no body can have for a token, this one's reader would refuse
        for row in try Row.fetchAll(db, sql: """
            SELECT rowid, content_hash, parent_hash FROM note_versions WHERE content_hash IS NOT NULL OR parent_hash IS NOT NULL
            """) {
            let (hash, parent): (String?, String?) = (row["content_hash"], row["parent_hash"])
            let (real, realParent) = (SealedJoinRules.realToken(hash), SealedJoinRules.realToken(parent))
            guard real != hash || realParent != parent else { continue }
            try db.execute(
                sql: "UPDATE note_versions SET content_hash = ?, parent_hash = ? WHERE rowid = ?",
                arguments: [real, realParent, row["rowid"] as Int64]
            )
        }
    }

    /// `itsChain`: that of the other side, if the note is in a conflict.
    private static func prepare(_ old: OldRow, itsChain: [String]? = nil, in table: String, keys: SyncKeys, _ db: Database) throws {
        if !old.isChanged {
            let parent = SealedJoinRules.realToken(old.parentHash)
            if let token = SealedJoinRules.tokenBeforeJoining(old.item, keys: keys) ?? SealedJoinRules.realToken(old.item.contentHash) {
                guard token != old.item.contentHash || parent != old.parentHash else { return }
                return try db.execute(
                    sql: "UPDATE \(table) SET content_hash = ?, parent_hash = ? WHERE id = ?", arguments: [token, parent, old.item.id]
                )
            }
            // No device could make a token for it, so nobody has it under one. It goes up as something new
        }
        // A chain that is no list is none
        let chain = old.hashChain.flatMap { try? JSONDecoder().decode([String].self, from: Data($0.utf8)) }
        let held = ChainItem(parentHash: old.parentHash, hashChain: chain, acceptedToken: old.acceptedToken)
        let token = SyncKeys.newToken()
        let side = old.otherSide.flatMap {
            SealedJoinRules.prepareSide(old.item, chain: held, against: $0, itsChain: itsChain, newToken: token, keys: keys)
        }
        if side != nil, let twofold = old.otherSide.flatMap({ SealedJoinRules.token(of: $0, keys: keys) }) {
            try markTwofold(twofold, of: old.item.id, in: db)
        }
        guard let revision = side?.revision ?? SealedJoinRules.prepareToJoin(old.item, chain: held, unsent: true, newToken: token, keys: keys) else { return }
        try db.execute(
            sql: """
                UPDATE \(table) SET content_hash = ?, parent_hash = ?, hash_chain = ?, sync_hash = ?, needs_sync = 1,
                    \(table == "notes" ? "only_binned = \(old.isOnlyBinned ? 1 : 0)," : "")
                    lacked_token = CASE WHEN ? THEN ? WHEN ? THEN lacked_token END
                WHERE id = ?
                """,
            arguments: [
                revision.contentHash, revision.parentHash, try NoteRecord.encoded(revision.hashChain),
                old.isChanged ? side.map(\.acceptedToken) ?? old.acceptedToken : nil, !old.isChanged, revision.contentHash, old.isOnlyBinned, old.item.id,
            ]
        )
    }

    /// The token stands for two states of the note, so that somebody knew it doesn't say which.
    static func markTwofold(_ token: String, of noteId: String, in db: Database) throws {
        try db.execute(sql: "UPDATE notes SET twofold_token = ? WHERE id = ?", arguments: [token, noteId])
    }

    static func twofoldToken(of noteId: String, in db: Database) throws -> String? {
        try String.fetchOne(db, sql: "SELECT twofold_token FROM notes WHERE id = ?", arguments: [noteId])
    }

    // MARK: - The pull

    /// The account has something of these, were it a deletion or something that nobody can open.
    static func markBrought(_ keys: [ItemKey], in db: Database) throws {
        for key in keys {
            guard let table = [NoteRecord.kind: "notes", SavedSearchRepository.SavedSearchRecord.kind: "saved_searches"][key.kind] else {
                continue
            }
            try db.execute(sql: "UPDATE \(table) SET is_brought = 1 WHERE id = ?", arguments: [key.id])
        }
    }

    /// Everything from before has been held against what the account has.
    static func endJoining(in db: Database) throws {
        try db.execute(sql: """
            UPDATE sealed_sync SET joining = NULL;
            UPDATE notes SET is_brought = 0 WHERE is_brought != 0;
            UPDATE saved_searches SET is_brought = 0 WHERE is_brought != 0;
            """)
    }
}
