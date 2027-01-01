import CryptoKit
import Foundation
import GRDB

/// Every change to a synced note is recorded here, and to a saved search in
/// `SavedSearchRepository+Change.swift`. `RecordChangeTests` lists the few places that
/// write either in another way, and fails if there's a new one.
///
/// Until this device joins a sealed account, a change stores what it always did. Once it
/// has joined, each state of an item has a random token for its hash, and:
/// - a change that alters nothing in the item's sealed body stores nothing;
/// - any other makes a new token, on top of the item's chain (`Chain`).
///
/// Whether it has joined is read in the transaction that stores the change.
extension NoteRepository {

    /// What a change does to the note's hash on a device that hasn't joined.
    enum UnjoinedStamp {
        /// An edit: see `stampEdit`.
        case edit
        /// A flag: nothing. The note is dated and marked, and its hash stays.
        case flag
        /// The bin: likewise, but with nothing else unsent, `syncHash` keeps the hash the
        /// server has, which says later that being in the bin is all that's unsent.
        case bin
    }

    /// Make `change` to a note, as part of `db`'s transaction. It's given the note as
    /// stored and whether this device has joined. Returns the note as it is afterwards, or
    /// nil if there's none.
    ///
    /// `keepingAs` gives the reason to put the note as it was into history first, if any.
    /// `date` is for a change that wasn't made now. `key` can only be left out where the
    /// device hasn't joined, or the note has a hash.
    @discardableResult
    func recordChange(
        id: String, key: SymmetricKey?, unjoined stamp: UnjoinedStamp = .edit, at date: String? = nil,
        keepingAs reason: (NoteRecord) -> String? = { _ in nil }, in db: Database,
        _ change: (inout NoteRecord, _ isJoined: Bool) throws -> Void
    ) throws -> NoteRecord? {
        guard let before = try NoteRecord.fetchOne(db, key: id) else { return nil }
        let isJoined = try SyncRepository.isJoined(in: db)
        var after = before
        try change(&after, isJoined)

        var isBinning = false
        if isJoined {
            switch BodyComparison(key: key).difference(from: before, to: after) {
            case .none:
                // Every device has its own preview, so nothing is sent
                guard after.showPreview != before.showPreview else { return before }
                var shown = before
                shown.showPreview = after.showPreview
                shown.fromInbox = after.fromInbox
                try shown.update(db)
                return shown
            case .binned: isBinning = true
            case .other: break
            }
        }

        if let reason = reason(before) {
            try VersionRepository.createVersion(from: before, reason: reason, key: key, in: db)
        }

        if isJoined {
            let isChanged = try Self.isChanged(id: id, in: db)
            let item = try before.chainItem(key: key, in: db)
            try after.revise(to: Chain.extend(item, with: SyncKeys.newToken()), accepted: item.acceptedToken)
            after.onlyBinned = isBinning && (!isChanged || before.onlyBinned)
            if after.onlyBinned { after.lackedToken = before.lackedToken }
            after.modifiedAt = date ?? Date().iso8601
        } else {
            switch stamp {
            case .edit:
                guard let key else { throw RecordChangeError.keyNeeded }
                try stampEdit(&after, key: key)
            case .bin where !before.needsSync:
                after.syncHash = before.contentHash
            case .flag, .bin:
                break
            }
            after.modifiedAt = date ?? (stamp == .edit ? after.modifiedAt : Date().iso8601)
            after.needsSync = true
            // From when this device had joined. They would let a deletion elsewhere take this
            (after.onlyBinned, after.lackedToken) = (false, nil)
        }
        try after.update(db)
        return after
    }

    /// Store a new note, made ready but for its hash or token, as part of `db`'s
    /// transaction. Returns it as stored.
    @discardableResult
    func recordNew(_ note: NoteRecord, key: SymmetricKey, in db: Database) throws -> NoteRecord {
        var made = note
        if try SyncRepository.isJoined(in: db) {
            try Self.giveFirstToken(&made, in: db)
        } else {
            try stampEdit(&made, key: key)
            made.modifiedAt = note.modifiedAt
        }
        try made.insert(db)
        return made
    }

    /// Joined: the first token of a new note. An import can bring back one that was
    /// deleted for good here, and it then goes on from the deletion.
    static func giveFirstToken(_ note: inout NoteRecord, in db: Database) throws {
        let deletion = try DeletionRecord.fetchOne(db, key: ["kind": NoteRecord.kind, "id": note.id])
        let accepted = deletion?.sent == true ? deletion?.token : deletion?.acceptedToken
        let item = ChainItem(
            contentHash: deletion?.token, hashChain: deletion?.decodedChain, acceptedToken: accepted
        )
        try note.revise(to: Chain.extend(item, with: SyncKeys.newToken()), accepted: accepted)
        try SyncRepository.cancelDeletion(id: note.id, in: db)
    }

    /// Store an imported note: a new one, or in place of the one with its id, which goes
    /// into history. The import then carries on from that one, or the server would see a
    /// stranger and call it a conflict.
    func recordImport(_ imported: NoteRecord, key: SymmetricKey) throws {
        try db.dbPool.write { db in
            let replaced = try recordChange(
                id: imported.id, key: key, at: imported.modifiedAt, keepingAs: { _ in "pre-overwrite" }, in: db
            ) { note, isJoined in
                let old = note
                note = imported
                note.version = old.version
                note.contentHash = old.contentHash
                note.parentHash = old.parentHash
                note.hashChain = old.hashChain
                note.syncHash = old.syncHash
                note.needsSync = old.needsSync
                note.extra = old.extra
                if isJoined {
                    // Until a server accepts the change
                    note.deletedElsewhere = old.deletedElsewhere
                    // Or a backup would say that no server had the note, and the change was none
                    note.syncedAt = old.syncedAt
                }
            }
            if replaced == nil { try recordNew(imported, key: key, in: db) }
        }
    }

    /// Joined: a note settled in a conflict, on top of the server's chain. `stored` is the
    /// note as it was, nil if it had been deleted for good here.
    func settled(
        _ note: NoteRecord, over stored: NoteRecord?, onto conflict: ConflictInfo, at date: String,
        key: SymmetricKey, in db: Database
    ) throws -> NoteRecord {
        let serverChain = conflict.repairedServerChain
        // Sent or on its way, the deletion may be what the server has by now
        let deletion = try DeletionRecord.fetchOne(db, key: ["kind": NoteRecord.kind, "id": note.id])
        if stored == nil { try SyncRepository.cancelDeletion(id: note.id, in: db) }
        let accepted = try stored.map { try $0.acceptedToken(key: key, in: db) } ?? deletion?.token

        var settled = note
        try settled.revise(
            to: Chain.place(ChainItem(acceptedToken: accepted), on: serverChain, with: SyncKeys.newToken()),
            // Built on that now, so it has to stay in the chain
            accepted: stored == nil && deletion?.sent == true ? deletion?.token : serverChain.first ?? accepted
        )
        settled.onlyBinned = false
        settled.modifiedAt = date
        return settled
    }
}

extension DeletionRecord {
    /// Newest first, the deletion's own token included.
    var decodedChain: [String] {
        chain.flatMap { try? JSONDecoder().decode([String].self, from: Data($0.utf8)) } ?? []
    }
}

extension ConflictInfo {
    var repairedServerChain: [String] {
        Chain.repair(ChainItem(contentHash: serverContentHash, hashChain: serverHashChain))
    }

    /// Whether the other side is just what the server of this device's sealed account had.
    /// One found before joining isn't, nor in another generation, nor one that lacks a part.
    func holdsServerSideWhole(in db: Database) throws -> Bool {
        guard let serverKeyId, let serverGeneration, serverContentHash?.isEmpty == false, serverHashChain != nil,
              let serverCreatedAt, SyncValidation.isTimestamp(serverCreatedAt), SyncValidation.isTimestamp(serverModifiedAt),
              serverArchived != nil, serverLocked != nil, serverDeleted != nil else { return false }
        return try Bool.fetchOne(
            db, sql: "SELECT EXISTS (SELECT 1 FROM sealed_sync WHERE key_id = ? AND generation = ?)",
            arguments: [serverKeyId, serverGeneration]
        ) == true
    }
}
