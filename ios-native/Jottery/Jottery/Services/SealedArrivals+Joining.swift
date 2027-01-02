import Foundation
import GRDB

/// What becomes of the items from before as a device joins. `SealedJoinRules` decides, and this carries it out.
/// What the rules of any pull can say, they do: these only settle first what they don't know.
extension SealedArrivals {
    /// How far ahead of this device's clock a deletion can be dated. One of a clock that was wrong would win over
    /// every change that is made for as long.
    private static let clockTolerance: TimeInterval = 24 * 60 * 60

    // MARK: - As the pull brings an item

    /// What waited here from before for an item that the account has. The note's conflict was with another
    /// server's copy, and a deletion was to go there.
    mutating func settleFromBefore(kind: String, id: String, _ body: SealedBody) throws {
        guard let remote = RemoteItem(body) else { return }
        if kind == NoteRecord.kind { try endOldConflict(id, chain: remote.chain, body) }
        let modifiedAt: String? = switch body {
        case .note(let note): note.modifiedAt
        case .search(let search): search.modifiedAt
        case .deletion, .version: nil
        }
        try settleOldDeletion(kind: kind, id: id, modifiedAt.map { .live(modifiedAt: $0, chain: remote.chain) } ?? .gone)
    }

    /// End a conflict with a copy that isn't this account's. Whether the note is in one with what the account
    /// has is for the rules to say: it's unsent in any case. The other side stays in its history, unless the
    /// account's copy was built on it.
    private mutating func endOldConflict(_ id: String, chain: [String], _ body: SealedBody? = nil) throws {
        guard let note = try NoteRecord.fetchOne(db, key: id), try ConflictRepository.isWaiting(noteId: id, in: db) else { return }
        let conflict = try ConflictRepository.stored(noteId: id, key: key, in: db)
        if let conflict, isOfThisAccount(conflict) { return }
        // Nobody can tell of one that can't be read, but the account's copy has been here before it then
        if conflict == nil, try Bool.fetchOne(db, sql: "SELECT is_brought FROM notes WHERE id = ?", arguments: [id]) == true { return }
        var other = conflict
        other?.serverContentHash = SealedJoinRules.realToken(conflict?.serverContentHash)
        other?.serverParentHash = SealedJoinRules.realToken(conflict?.serverParentHash)
        let arrived: NoteRecord? = if case .note(let theirs) = body { try items.note(from: theirs, held: note, at: now) } else { nil }
        try keepOtherSide(of: other, over: note, chain: chain, arrived)
        try ConflictRepository.remove(noteId: id, in: db)
        changed(id, endsConflict: true)
    }

    /// The account has something of this name that nobody can open. The note here stays as it is, and a deletion
    /// isn't sent.
    mutating func settleUnverified(kind: String, id: String) throws {
        if kind == NoteRecord.kind { try endOldConflict(id, chain: []) }
        try settleOldDeletion(kind: kind, id: id, .unverified)
    }

    /// One with a token was made since this device joined, or in a sealed account, and the rules know it.
    mutating func settleOldDeletion(kind: String, id: String, _ server: SealedJoinRules.ServerItem) throws {
        guard var deletion = try DeletionRecord.fetchOne(db, key: ["kind": kind, "id": id]), !deletion.sent,
              deletion.token?.nonEmpty == nil, let known = BodyItem.Kind(rawValue: kind) else { return }
        let isHere = try known == .note ? NoteRecord.exists(db, key: id) : SavedSearchRepository.SavedSearchRecord.exists(db, key: id)
        let outcome: SealedJoinRules.OldDeletion = isHere || isOfTheFuture(deletion) ? .drop : SealedJoinRules.settleOldDeletion(
            kind: known, id: id, deletedAt: deletion.deletedAt, server: server, keys: items.keys
        )
        switch outcome {
        case .drop: try deletion.delete(db)
        case .send(let chain):
            deletion.token = chain.first
            deletion.chain = try NoteRecord.encoded(chain)
            deletion.acceptedToken = if case .live(_, let theirs) = server { theirs.first } else { nil }
            try deletion.update(db)
        }
    }

    private func isOfTheFuture(_ deletion: DeletionRecord) -> Bool {
        guard let deleted = SealedJoinRules.readOldDate(deletion.deletedAt).flatMap({ Date(iso8601: $0) }),
              let now = Date(iso8601: now) else { return false }
        return deleted.timeIntervalSince(now) > Self.clockTolerance
    }

    // MARK: - After the pull

    /// The pull has come to its end, so what it hasn't brought the account doesn't have. That goes up, unless
    /// it's only here because another device deleted it. With this the device has joined.
    mutating func compare() throws {
        for id in try String.fetchAll(db, sql: "SELECT id FROM notes WHERE is_brought = 0") {
            try endOldConflict(id, chain: [])
            guard let row = try Row.fetchOne(db, sql: """
                SELECT \(NoteRepository.isChangedSQL) AS is_changed, \(NoteRepository.isUnsentSQL) AS is_unsent,
                    only_binned, deleted_elsewhere
                FROM notes WHERE id = ?
                """, arguments: [id]) else { continue }
            let (isChanged, isUnsent): (Bool, Bool) = (row["is_changed"], row["is_unsent"])
            let old = SealedJoinRules.PulledOver(
                unsent: isChanged, onlyBinned: row["only_binned"], deletedElsewhere: row["deleted_elsewhere"], brought: false
            )
            switch SealedJoinRules.afterFullPull(old) {
            case .leave where isUnsent:
                // It was put in the bin here too, which is all that the other device's deletion asks for
                try db.execute(
                    sql: """
                        UPDATE notes SET needs_sync = 0, only_binned = 0, lacked_token = NULL, sync_hash = content_hash, synced_at = ?
                        WHERE id = ?
                        """,
                    arguments: [now, id]
                )
            case .leave: break
            case .upload:
                guard var note = try NoteRecord.fetchOne(db, key: id), let token = note.contentHash else { continue }
                note.isLacked(as: token, over: nil, hasChange: isChanged, isBinning: note.onlyBinned)
                try note.update(db)
                try markVersionsUnsent(of: id)
            }
        }
        for var search in try SavedSearchRepository.SavedSearchRecord.fetchAll(db, sql: "SELECT * FROM saved_searches WHERE is_brought = 0") {
            guard let token = search.contentHash else { continue }
            search.isLacked(as: token, over: nil, hasChange: search.isMarkedUnsent && !search.isOnlyLacked)
            try search.update(db)
        }
        for deletion in try DeletionRecord.filter(Column("token") == nil && Column("sent") == false).fetchAll(db) {
            try settleOldDeletion(kind: deletion.kind, id: deletion.id, .absent)
        }
        try SyncRepository.endJoining(in: db)
    }
}
