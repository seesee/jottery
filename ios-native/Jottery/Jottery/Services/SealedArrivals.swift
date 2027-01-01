import CryptoKit
import Foundation
import GRDB

/// What storing something from a server has done, for the sync to go on from. It counts once
/// its transaction has gone through.
struct SealedEffects: Sendable {
    var changes = SyncChanges()
    /// Notes with a new conflict, or whose conflict has another server's side now.
    var conflictNoteIds: Set<String> = []
    /// Whether the user is to be asked about something else than before.
    var hasNewConflicts = false
    /// Notes that the server had taken as they were, and then lost.
    var lostByServer: Set<String> = []
    var hasMoreToPush = false
    var pushed = 0
    var pulled = 0
    /// Refusals of a push that there was no room to record.
    var unrecorded = 0

    mutating func merge(_ other: SealedEffects) {
        changes.merge(other.changes)
        conflictNoteIds.formUnion(other.conflictNoteIds)
        lostByServer.formUnion(other.lostByServer)
        hasNewConflicts = hasNewConflicts || other.hasNewConflicts
        hasMoreToPush = hasMoreToPush || other.hasMoreToPush
        pushed += other.pushed
        pulled += other.pulled
        unrecorded += other.unrecorded
    }
}

/// What a sealed sync does with the items that a server has, whether they were pulled or came
/// back with a refused push. `PullRules` decides, and this carries it out, in `db`'s
/// transaction. SealedArrivals+Notes.swift has what is done with a note.
struct SealedArrivals {
    let items: SealedItems
    let joining: SealedJoining
    let now: String
    let db: Database
    /// They answer a push, which was refused for them.
    var isAnswer = false
    /// Items from before are still being held against what the account has.
    var isJoining = false
    var effects = SealedEffects()

    var key: SymmetricKey { items.key }

    /// `body` is what `SealedItem.open` gave for the item. `ancestor` came with it.
    mutating func apply(kind: String, id: String, _ body: SealedBody, ancestor: VersionBody? = nil) throws {
        switch (kind, body) {
        case (_, .version(let version)): try apply(version)
        case (SavedSearchRepository.SavedSearchRecord.kind, _): try applySearch(id, body)
        default: try applyNote(id, body, ancestor: ancestor)
        }
    }

    // MARK: - Versions

    /// One never changes, and is known by its id.
    private mutating func apply(_ body: VersionBody) throws {
        let held = try NoteVersionRecord.fetchOne(db, key: body.versionKey)
        let own = try held.map { (id: $0.versionKey, contentHash: try items.token(of: $0) as String?) }
        switch Chain.resolveVersion(held: own, pulled: (body.versionKey, body.contentHash)) {
        case .ignore:
            guard let held else { return }
            // One from a backup can have got another number there
            if held.version != body.version {
                try db.execute(
                    sql: "UPDATE note_versions SET version = ? WHERE version_key = ?", arguments: [body.version, held.versionKey]
                )
            }
            if !held.sent { try Self.markSent(held.versionKey, in: db) }
        case .storeAndRename:
            if let held { try rename(held) }
            fallthrough
        case .store:
            try items.version(from: body, held: nil).insert(db)
            effects.pulled += 1
        }
    }

    static func markSent(_ versionKey: String, in db: Database) throws {
        try db.execute(sql: "UPDATE note_versions SET sent = 1 WHERE version_key = ?", arguments: [versionKey])
    }

    /// Another device took the same id for another state, so this one's goes on under a new
    /// one, and is to be sent.
    mutating func rename(_ version: NoteVersionRecord) throws {
        try db.execute(
            sql: "UPDATE note_versions SET version_key = ?, sent = 0 WHERE version_key = ?",
            arguments: [CryptoService.generateUUID(), version.versionKey]
        )
        effects.hasMoreToPush = true
    }

    // MARK: - Searches

    /// As with a note, but nobody is asked: of two changes the later wins, and the server's if
    /// neither is later.
    private mutating func applySearch(_ id: String, _ body: SealedBody) throws {
        guard let remote = RemoteItem(body) else { return }
        let held = try SavedSearchRepository.SavedSearchRecord.fetchOne(db, key: id)
        let deletion = try DeletionRecord.fetchOne(db, key: ["kind": SavedSearchRepository.SavedSearchRecord.kind, "id": id])
        let local = try items.local(held, isUnsent: held?.isMarkedUnsent ?? false, isWaiting: false, deletion: deletion)
            .beside(remote, wasAccepted: held?.syncHash != nil)

        switch PullRules.decide(local: local, remote: remote) {
        case .report: return
        case .ignore: try settleDeletion(kind: SavedSearchRepository.SavedSearchRecord.kind, id: id, held: held == nil, body)
        case .take: try takeSearch(body, over: local.token == remote.token ? held : nil)
        case .push: try push(held, local, over: remote)
        case .conflict:
            guard let held, case .search(let theirs) = body else { return }
            // A date that can't be read is no later than any
            let isLater = switch (Date(iso8601: held.modifiedAt), Date(iso8601: theirs.modifiedAt)) {
            case let (mine?, theirs?): mine > theirs
            default: false
            }
            if isLater { try rebase(held, onto: remote) } else { try takeSearch(body) }
        case .rebase:
            if let held { try rebase(held, onto: remote) }
        case .delete:
            guard case .deletion(let theirs) = body else { return }
            try held?.delete(db)
            try items.deletion(from: theirs, of: .search, id: id).save(db)
            effects.pulled += 1
        case .resendDeletion: try resend(deletion, local, over: remote)
        }
    }

    /// `same`: the search here has the same token, so it needn't be stored again if it's the same.
    private mutating func takeSearch(_ body: SealedBody, over same: SavedSearchRepository.SavedSearchRecord? = nil) throws {
        guard case .search(let theirs) = body else { return }
        let arrived = try items.search(from: theirs, at: now)
        if let same, !same.isMarkedUnsent, BodyComparison(key: key).difference(from: same, to: arrived) == .none,
           Date(iso8601: same.modifiedAt) == Date(iso8601: arrived.modifiedAt) { return }
        try arrived.save(db)
        try DeletionRecord.deleteOne(db, key: ["kind": SavedSearchRepository.SavedSearchRecord.kind, "id": theirs.id])
        effects.pulled += 1
    }

    // MARK: - Of any kind

    /// This device's own goes on, on top of the server's side.
    mutating func rebase<Record: ChainedRecord & PersistableRecord>(_ held: Record, onto remote: RemoteItem) throws {
        guard let token = remote.token else { return }
        let accepted = try held.isMarkedUnsent ? held.syncHash : held.ownToken(keys: items.keys)
        var rebased = held
        try rebased.revise(
            to: Chain.place(ChainItem(acceptedToken: accepted), on: remote.chain, with: SyncKeys.newToken()), accepted: token
        )
        try rebased.update(db)
        effects.hasMoreToPush = true
    }

    /// The server is behind, so what is here goes up, again if need be. Returns whether
    /// that is new.
    @discardableResult
    mutating func push<Record: ChainedRecord & PersistableRecord>(
        _ held: Record?, _ local: LocalItem, over remote: RemoteItem
    ) throws -> Bool {
        guard var pushed = held, let own = local.token, let token = remote.token else { return false }
        if pushed.needsSync, pushed.syncHash == token {
            // It goes with the next push in any case
            if isAnswer { effects.hasMoreToPush = true }
            return false
        }
        (pushed.contentHash, pushed.syncHash, pushed.needsSync) = (own, token, true)
        try pushed.update(db)
        effects.hasMoreToPush = true
        return true
    }

    mutating func resend(_ deletion: DeletionRecord?, _ local: LocalItem, over remote: RemoteItem) throws {
        guard var deletion, let own = local.token, let token = remote.token else { return }
        if !deletion.sent, deletion.acceptedToken == token {
            if isAnswer { effects.hasMoreToPush = true }
            return
        }
        (deletion.sent, deletion.token, deletion.acceptedToken) = (false, own, token)
        deletion.chain = try NoteRecord.encoded(local.chain)
        try deletion.save(db)
        effects.hasMoreToPush = true
    }

    /// A deletion that met another on the server is as good as sent: it takes on the other's token.
    mutating func settleDeletion(kind: String, id: String, held isDeletedHere: Bool, _ body: SealedBody) throws {
        guard isDeletedHere, isAnswer, case .deletion(let theirs) = body, let known = BodyItem.Kind(rawValue: kind) else {
            return
        }
        try items.deletion(from: theirs, of: known, id: id).save(db)
    }
}

// MARK: - As the rules see it

extension RemoteItem {
    /// Nil for a version, which the rules aren't about.
    init?(_ body: SealedBody) {
        switch body {
        case .note(let note): self = .live(token: note.contentHash, chain: note.hashChain)
        case .search(let search): self = .live(token: search.contentHash, chain: search.hashChain)
        case .deletion(let deletion): self = .gone(token: deletion.contentHash, chain: deletion.hashChain)
        case .version: return nil
        }
    }

    var token: String? {
        switch self {
        case .live(let token, _), .gone(let token, _): token
        case .unverified, .absent: nil
        }
    }

    var chain: [String] {
        switch self {
        case .live(_, let chain), .gone(_, let chain): chain
        case .unverified, .absent: []
        }
    }
}

extension LocalItem {
    /// As the rules are to see it beside `remote`. What was only unsent because the account lacked it, or because
    /// it came from a backup, no longer is once the account has that very state: its copy is the one to go by.
    /// One that was accepted before is unsent for what was done with it since.
    func beside(_ remote: RemoteItem, wasAccepted: Bool) -> LocalItem {
        guard !wasAccepted, case .live(let token, let chain, true, true, let deletedElsewhere) = self, case .live = remote,
              token == remote.token else { return self }
        return .live(token: token, chain: chain, unsent: false, onlyBinned: false, deletedElsewhere: deletedElsewhere)
    }

    var token: String? {
        switch self {
        case .none: nil
        case .live(let token, _, _, _, _): token
        case .deleted(let token, _): token
        }
    }

    var chain: [String] {
        switch self {
        case .none: []
        case .live(_, let chain, _, _, _), .deleted(_, let chain): chain
        }
    }
}

extension SealedItems {
    /// What this device has of an item. If it's here, a deletion of it is no longer so.
    /// `isWaiting`: the note is in a conflict, whose local side is an edit whatever it is.
    func local(
        _ held: (some ChainedRecord)?, isUnsent: Bool, isWaiting: Bool, deletion: DeletionRecord?
    ) throws -> LocalItem {
        if let held {
            let token = try held.ownToken(keys: keys)
            let note = held as? NoteRecord
            // Either way, nobody has changed what is in it
            let isNoEdit = note?.onlyBinned == true || (held as? SavedSearchRepository.SavedSearchRecord)?.onlyLacking == true
            return .live(
                token: token, chain: Chain.repair(held.chainItem(token: token)), unsent: isUnsent,
                onlyBinned: isNoEdit && !isWaiting, deletedElsewhere: note?.deletedElsewhere == true
            )
        }
        guard let deletion else { return .none }
        let token = try token(of: deletion)
        return .deleted(token: token, chain: Chain.repair(ChainItem(
            contentHash: token, hashChain: deletion.decodedChain, acceptedToken: deletion.acceptedToken
        )))
    }
}
