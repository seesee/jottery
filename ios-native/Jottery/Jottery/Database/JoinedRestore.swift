import CryptoKit
import Foundation
import GRDB

/// Where an item from a backup goes in, on a device that has joined a sealed account.
///
/// The backup's own word for what a server had isn't gone by: it can be about another server, and
/// released web clients also wrote it of notes that were refused. So everything is sent again. If
/// the server has that state, or one built on it, nothing comes of that, and no question either,
/// as long as the item keeps its token. It only gets a new one if it takes the place of
/// something: then it's an edit, on top of what is here or of the deletion.
///
/// A note that the backup doesn't call unsent isn't an edit, so it mustn't outlast a deletion made
/// on another device since. `onlyBinned` says that, bin or not: it's sent, and a deletion wins.
struct JoinedRestore {
    let key: SymmetricKey?
    let db: Database

    /// The item as it's to be stored, or nil if what is here stays. A deletion that was made here is
    /// undone.
    func placed<Record: ChainedRecord>(
        _ backedUp: Record, over existing: Record?, isSameBody: (Record, Record) -> Bool
    ) throws -> Record? {
        let token = try backedUp.ownToken(key: key, in: db)
        var item = backedUp.chainItem(token: token)
        item.acceptedToken = nil
        let chain = Chain.repair(item)
        var placed = backedUp

        /// On top of `base`, with what the backup knew behind it.
        func revise(on base: ChainItem) throws {
            var base = base
            let known = Chain.repair(base)
            base.hashChain = known + chain.filter { !known.contains($0) }
            try placed.revise(to: Chain.extend(base, with: SyncKeys.newToken()), accepted: base.acceptedToken)
        }

        if let existing {
            // Whatever its token: another would only have it go up again as a change
            if isSameBody(existing, backedUp) { return nil }
            let own = try existing.chainItem(key: key, in: db)
            if own.contentHash != token, let ownToken = own.contentHash, chain.contains(ownToken) {
                // A later state of what is here
                item.acceptedToken = own.acceptedToken
                (placed.contentHash, placed.syncHash) = (token, own.acceptedToken)
                placed.hashChain = try Record.encoded(Chain.repair(item))
            } else {
                try revise(on: own)
            }
        } else if let deletion = try DeletionRecord.fetchOne(db, key: ["kind": Record.kind, "id": backedUp.id]) {
            try revise(on: ChainItem(
                contentHash: deletion.token, hashChain: deletion.decodedChain,
                acceptedToken: deletion.sent ? deletion.token : deletion.acceptedToken
            ))
            try deletion.delete(db)
        } else {
            (placed.contentHash, placed.syncHash) = (token, nil)
            placed.hashChain = try Record.encoded(chain)
        }
        placed.needsSync = true
        return placed
    }

    /// Returns false if what is here stays.
    func restore(_ backedUp: NoteRecord, wasUnsent: Bool) throws -> Bool {
        let existing = try NoteRecord.fetchOne(db, key: backedUp.id)
        if let existing, !Date.isLater(backedUp.modifiedAt, than: existing.modifiedAt) { return false }
        // Another device had deleted it already, so it isn't sent, now as then
        if backedUp.deletedElsewhere, !wasUnsent {
            guard try existing == nil && !DeletionRecord.exists(db, key: ["kind": NoteRecord.kind, "id": backedUp.id]) else {
                return false
            }
            var held = backedUp
            (held.needsSync, held.onlyBinned, held.syncedAt) = (false, false, nil)
            held.syncHash = held.contentHash
            try held.insert(db)
            return true
        }

        let comparison = BodyComparison(key: key)
        guard var placed = try placed(backedUp, over: existing, isSameBody: {
            comparison.difference(from: $0, to: $1) == .none
        }) else { return false }
        placed.onlyBinned = placed.contentHash == backedUp.contentHash && (backedUp.onlyBinned || !wasUnsent)
        // The backup's was with a server that may have been another
        placed.syncedAt = existing?.syncedAt
        if let existing {
            placed.version = max(existing.version, placed.version)
            placed.deletedElsewhere = existing.deletedElsewhere
            // Unless the backup's is a later state of it, which then kept its token
            if placed.contentHash != backedUp.contentHash {
                try VersionRepository.createVersion(from: existing, reason: "pre-overwrite", key: key, in: db)
            }
        }
        try placed.save(db)
        return true
    }

    func restore(_ backedUp: SavedSearchRepository.SavedSearchRecord) throws {
        let existing = try SavedSearchRepository.SavedSearchRecord.fetchOne(db, key: backedUp.id)
        if let existing, !Date.isLater(backedUp.modifiedAt, than: existing.modifiedAt) { return }
        let comparison = BodyComparison(key: key)
        try placed(backedUp, over: existing) { comparison.difference(from: $0, to: $1) == .none }?.save(db)
    }

    /// A version whose id is taken by another state gets one of its own, unless that state is in the
    /// note's history already.
    func restore(_ backedUp: NoteVersionRecord) throws {
        guard let held = try NoteVersionRecord.fetchOne(db, key: backedUp.versionKey) else { return try backedUp.insert(db) }
        let history = try NoteVersionRecord.filter(Column("note_id") == backedUp.noteId).fetchAll(db)
        func isSame(_ other: NoteVersionRecord) -> Bool {
            backedUp.contentHash.map { $0 == other.contentHash } ?? (other.contentHash == nil && other.createdAt == backedUp.createdAt)
        }
        guard !isSame(held), !history.contains(where: isSame) else { return }
        var version = backedUp
        version.versionKey = CryptoService.generateUUID()
        try version.insert(db)
    }
}
