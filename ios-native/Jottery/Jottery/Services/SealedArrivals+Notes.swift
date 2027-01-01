import Foundation
import GRDB

extension SealedArrivals {

    /// The note, its history, its conflict and its deletion change together.
    mutating func applyNote(_ id: String, _ body: SealedBody, ancestor: VersionBody? = nil) throws {
        guard let remote = RemoteItem(body) else { return }
        // A server drops the versions of what is deleted
        if case .gone = remote { try SyncRepository.clearUnopenedVersions(of: id, in: db) }
        let note = try NoteRecord.fetchOne(db, key: id)
        let deletion = try DeletionRecord.fetchOne(db, key: ["kind": NoteRecord.kind, "id": id])
        let isWaiting = try ConflictRepository.isWaiting(noteId: id, in: db)
        let conflict = isWaiting ? try ConflictRepository.stored(noteId: id, key: key, in: db) : nil
        let local = try items.local(
            note, isUnsent: note != nil && NoteRepository.isUnsent(id: id, in: db), isWaiting: isWaiting, deletion: deletion
        )

        // The server has taken this side of a conflict, so the other one is over
        if isWaiting, let note, local.token == remote.token, case .live = remote {
            return try end(conflict, over: note, local, remote)
        }

        let decided = PullRules.decide(local: local, remote: remote, isJoining: isJoining)
        let isSame = try isSameNote(note, body, decided, conflict, remote)
        switch isSame ? .take : decided {
        case .report: return
        case .ignore:
            guard note == nil else { return }
            try settleDeletion(kind: NoteRecord.kind, id: id, held: deletion != nil, body)
            // Gone on both sides, so versions that came by themselves belong to nobody
            if case .gone = remote { try NoteRepository.deleteHistory(of: id, in: db) }
        case .take:
            guard case .note(let theirs) = body else { return }
            let arrived = try items.note(from: theirs, held: note, at: now)
            if let note {
                // Every push comes back like this. Anything else under the token that is held is
                // taken, or two devices could differ for ever. The chain too: version 1 left the same hash with
                // different ones, and the next edit on each device would carry that on
                if local.token == remote.token, !note.isMarkedUnsent, isAsHeld(note, arrived), note.hasSameChain(as: arrived),
                   Date(iso8601: note.modifiedAt) == Date(iso8601: arrived.modifiedAt) { return }
                try keepOtherSide(of: conflict, over: note, chain: remote.chain, arrived)
                try keepUnlessKnown(note, local, over: arrived, remote)
            }
            try arrived.save(db)
            try ConflictRepository.remove(noteId: id, in: db)
            try SyncRepository.cancelDeletion(id: id, in: db)
            if isSame, let note { try sendsTheRest(of: note, local, remote) }
            effects.pulled += 1
            changed(id, endsConflict: isWaiting)
        case .push:
            if let note, let conflict, hasMovedOn(from: conflict, remote) {
                switch body {
                case .note(let theirs):
                    return try ask(about: note, local, theirs, remote, instead: conflict, ancestor: ancestor)
                case .deletion(let theirs): return try ask(about: note, theirs, remote, instead: conflict)
                case .version, .search: return
                }
            }
            // What is chosen in a conflict goes up on top of the side that it was with
            guard !isWaiting, let note, try push(note, local, over: remote) else { return }
            if !isJoining, let had = note.isMarkedUnsent ? note.syncHash?.nonEmpty : local.token {
                try db.execute(sql: "UPDATE notes SET lost_token = ? WHERE id = ? AND lacked_token = ?", arguments: [had, id, had])
            }
            try markVersionsUnsent(of: id)
        case .conflict:
            guard let note, case .note(let theirs) = body else { return }
            try ask(about: note, local, theirs, remote, instead: conflict, ancestor: ancestor)
        case .rebase:
            guard let note, case .deletion(let theirs) = body else { return }
            if isWaiting {
                try ask(about: note, theirs, remote, instead: conflict)
            } else {
                // `deletedElsewhere` goes once the server has taken this
                var edited = note
                edited.onlyBinned = false
                try rebase(edited, onto: remote)
                changed(id)
            }
            try markVersionsUnsent(of: id)
        case .delete:
            guard let note else { return }
            if fate(of: note, local, remote) == .lost { try nameAsLost(note) }
            try bin(note, remote)
        case .resendDeletion: try resend(deletion, local, over: remote)
        }
    }

    /// Whether the person would be asked to choose between two that differ in nothing but dates and chain
    /// (`PullRules.isSameNote`): two devices can have made the same of a note, as with the copies that each makes of
    /// one in a move.
    private func isSameNote(
        _ note: NoteRecord?, _ body: SealedBody, _ action: PullAction, _ conflict: ConflictInfo?, _ remote: RemoteItem
    ) throws -> Bool {
        let isToAsk = action == .conflict || action == .push && conflict.map { hasMovedOn(from: $0, remote) } == true
        guard isToAsk, let note, case .note(let theirs) = body, let own = try? items.body(of: note) else { return false }
        // As this device would send it
        return PullRules.isSameNote(own, try items.body(of: items.note(from: theirs, held: note, at: now)))
    }

    /// The note isn't pushed then, and only whoever pushes one is told what the server lacks of it. It can have removed a
    /// file that it had, if nothing there named it while the note waited in a conflict. So all go up again, and none is
    /// removed here before. So do the steps of its history that the server lost with the note.
    private mutating func sendsTheRest(of note: NoteRecord, _ local: LocalItem, _ remote: RemoteItem) throws {
        for file in SyncService.decodeAttachments(note.attachments) where !sentFiles.contains(file.id) {
            try db.execute(sql: "UPDATE attachments SET uploaded = 0 WHERE id = ?", arguments: [file.data])
            if db.changesCount > 0 { effects.hasMoreToPush = true }
        }
        if fate(of: note, local, remote) == .lost { try markVersionsUnsent(of: note.id) }
        let hasSteps = try Bool.fetchOne(
            db, sql: "SELECT EXISTS (SELECT 1 FROM note_versions WHERE note_id = ? AND sent = 0 AND NOT \(NoteVersionRecord.isDeviceLocalSQL))",
            arguments: [note.id]
        )
        if hasSteps == true { effects.hasMoreToPush = true }
    }

    mutating func changed(_ id: String, endsConflict: Bool = false) {
        effects.changes.updatedIds.insert(id)
        if endsConflict { effects.hasNewConflicts = true }
    }

    /// The server drops the versions of a note that is deleted, so they go up with it again.
    func markVersionsUnsent(of id: String) throws {
        try db.execute(sql: "UPDATE note_versions SET sent = 0 WHERE note_id = ?", arguments: [id])
    }

    // MARK: - Deletions

    /// Carry out another device's deletion as today's sync does: by way of the bin, where the
    /// user can still get the note back. It has the deletion's token from then on, and isn't
    /// sent unless it's changed.
    private mutating func bin(_ note: NoteRecord, _ remote: RemoteItem) throws {
        var held = note
        held.contentHash = remote.token
        held.parentHash = remote.chain.dropFirst().first
        held.hashChain = try NoteRecord.encoded(remote.chain)
        (held.syncHash, held.syncedAt, held.needsSync) = (remote.token, now, false)
        (held.onlyBinned, held.lackedToken, held.deletedElsewhere) = (false, nil, true)
        if !held.deleted {
            (held.deleted, held.deletedAt, held.localDeletedAt) = (true, now, now)
            effects.changes.removedByServerIds.insert(note.id)
        }
        try held.update(db)
        try markVersionsUnsent(of: note.id)
        effects.pulled += 1
        changed(note.id)
    }

    // MARK: - Conflicts

    /// The server has taken this device's side.
    private mutating func end(
        _ conflict: ConflictInfo?, over note: NoteRecord, _ local: LocalItem, _ remote: RemoteItem
    ) throws {
        try keepOtherSide(of: conflict, over: note, chain: remote.chain)
        var settled = note
        try settled.accept(token: local.token, chain: remote.chain, at: now)
        try settled.update(db)
        try ConflictRepository.remove(noteId: note.id, in: db)
        changed(note.id, endsConflict: true)
    }

    /// Whether the other side came from the account as it is now.
    func isOfThisAccount(_ conflict: ConflictInfo) -> Bool {
        conflict.serverKeyId == joining.keyId && conflict.serverGeneration == joining.generation
    }

    /// Whether the server's copy was built on the side that the user is to choose about. This device
    /// can know that copy already, from another's backup, but the user hasn't seen it.
    private func hasMovedOn(from conflict: ConflictInfo, _ remote: RemoteItem) -> Bool {
        guard isOfThisAccount(conflict),
              let side = conflict.serverContentHash else { return false }
        return side != remote.token && remote.chain.contains(side)
    }

    /// The other side of a conflict that ends, or gets another, without anybody being asked. It
    /// may be nowhere else (`PullRules.keeping`). A deletion has no text to keep, and one that can't be read is no use.
    /// `arrived`: what the server has now, nil if that is no note, or this device's side.
    mutating func keepOtherSide(
        of conflict: ConflictInfo?, over note: NoteRecord, chain: [String], _ arrived: NoteRecord? = nil
    ) throws {
        guard var conflict, conflict.serverDeletedForGoodAt == nil, canRead(conflict) else { return }
        let twofold = try String.fetchOne(db, sql: "SELECT twofold_token FROM notes WHERE id = ?", arguments: [note.id])
        switch try PullRules.keeping(
            otherSide: conflict.serverContentHash, stoodForTwo: twofold != nil && twofold == conflict.serverContentHash, under: chain,
            isElsewhere: isElsewhere(conflict, note, arrived)
        ) {
        case .not: return
        case .underItsToken: break
        case .underNewToken: conflict.serverContentHash = SyncKeys.newToken()
        }
        try SyncService.keepServerSideInHistory(of: conflict, over: note, syncedAt: now, key: key, in: db)
        effects.hasMoreToPush = true
    }

    /// Whether all that the history would show of the other side is here already: a pin or the bin isn't in there.
    private func isElsewhere(_ conflict: ConflictInfo, _ note: NoteRecord, _ arrived: NoteRecord?) throws -> Bool {
        let side = try SyncService.applyingServerCopy(from: conflict, to: note, syncedAt: now, key: key, in: db)
        let comparison = BodyComparison(key: key)
        func isIn(_ note: NoteRecord) -> Bool {
            var version = NoteVersionRecord.from(note, reason: "")
            version.extra = note.extra
            return comparison.isSame(version, as: side)
        }
        if try isIn(note) || isIn(readBack(note)) || arrived.map(isIn) == true { return true }
        return try NoteVersionRecord.filter(Column("note_id") == note.id).fetchAll(db).contains { comparison.isSame($0, as: side) }
    }

    /// Whether the other side of a conflict can be read.
    private func canRead(_ conflict: ConflictInfo) -> Bool {
        SyncService.decryptServerNoteForDisplay(
            content: conflict.serverEncryptedContent, syncTags: conflict.serverEncryptedTags, key: key
        ) != nil
    }

    /// What became of a state that the server had accepted.
    private enum Fate { case known, tooFarBack, lost }

    /// The other side was built on this state, if its chain has the token, or that of an edit on top
    /// of it: the server took that as well, though its answer may be lost. If not, the server lost it:
    /// it was put back from a backup, or lied. But a chain that is full says that only of what is no
    /// older than its end. After a day of saves by another device it has nothing of this one's, but
    /// for its last, which can be far older: `Chain.cut` keeps the token there that a device had
    /// accepted when it settled a conflict.
    private func fate(of note: NoteRecord, _ local: LocalItem, _ remote: RemoteItem) -> Fate {
        // Of one that the server lacked, what this device had of it is what counts, not what the server had before
        guard let accepted = note.isMarkedUnsent ? note.lackedToken ?? note.syncHash?.nonEmpty ?? local.token : local.token,
              !remote.chain.contains(accepted), local.token.map(remote.chain.contains) != true else { return .known }
        let isCut = remote.chain.count >= Chain.maxLength && Set(remote.chain.dropLast()).isDisjoint(with: local.chain)
        return isCut ? .tooFarBack : .lost
    }

    /// A state that the server lost goes into history, and up from there. One that is only too far
    /// back goes there for this device alone, as nobody can tell whether the others had it. (A
    /// deletion leaves the note in the bin, so that needs none.)
    ///
    /// So does text under a token that another device used for something else: that of a note in the
    /// bin for a deletion, which has the deletion's token, or where one token has two contents.
    /// The other side knows the token, but nothing says that it knew the text, which gets a new one.
    private mutating func keepUnlessKnown(
        _ note: NoteRecord, _ local: LocalItem, over arrived: NoteRecord, _ remote: RemoteItem
    ) throws {
        let hasOthersToken = local.token == remote.token || note.deletedElsewhere && !note.isMarkedUnsent
        let fate = fate(of: note, local, remote)
        guard hasOthersToken || fate != .known else { return }
        let own = readBack(note)
        guard !BodyComparison(key: key).isSame(NoteVersionRecord.from(own, reason: ""), as: arrived) else { return }
        var kept = note
        if hasOthersToken { kept.contentHash = SyncKeys.newToken() }
        try VersionRepository.createVersion(
            from: kept, reason: "pre-overwrite", key: key, staysHere: fate == .tooFarBack, in: db
        )
        guard fate != .tooFarBack else { return }
        // It can be there already, and have been lost with the note
        try markVersionsUnsent(of: note.id)
        effects.hasMoreToPush = true
        if fate == .lost { try nameAsLost(note) }
    }

    /// Only what a server is known to have accepted. That isn't known of a state from a backup, which comes without
    /// the time of a sync, and what is here as this device joins was for another server. Nor is it of what the account
    /// merely lacks, unless that was found to have had it: nobody was told then, as it was to go up again.
    private mutating func nameAsLost(_ note: NoteRecord) throws {
        if isJoining { return }
        if let lacked = note.lackedToken {
            let lost = try String.fetchOne(db, sql: "SELECT lost_token FROM notes WHERE id = ?", arguments: [note.id])
            if lost == lacked { effects.lostByServer.insert(note.id) }
        } else if note.syncedAt?.nonEmpty != nil, !note.isMarkedUnsent || note.syncHash?.nonEmpty != nil {
            effects.lostByServer.insert(note.id)
        }
    }

    /// Whether nothing would change by storing what arrived, flags and all.
    private func isAsHeld(_ note: NoteRecord, _ arrived: NoteRecord) -> Bool {
        let comparison = BodyComparison(key: key)
        return comparison.difference(from: note, to: arrived) == .none
            || comparison.difference(from: readBack(note), to: arrived) == .none
    }

    /// As another device would have it: a body leaves out what no client could show. As it is, if it
    /// can't be sent.
    private func readBack(_ note: NoteRecord) -> NoteRecord {
        guard case .note(let body)? = try? items.outgoing(note).item.open(with: items.keys) else { return note }
        return (try? items.note(from: body, held: note, at: now)) ?? note
    }

    private mutating func ask(
        about note: NoteRecord, _ local: LocalItem, _ body: NoteBody, _ remote: RemoteItem,
        instead conflict: ConflictInfo?, ancestor: VersionBody?
    ) throws {
        if let conflict, conflict.serverContentHash == remote.token, conflict.serverDeletedForGoodAt == nil,
           try conflict.holdsServerSideWhole(in: db) { return }
        let theirs = try items.note(from: body, held: note, at: now)
        try keepOtherSide(of: conflict, over: note, chain: remote.chain, theirs)

        var asked = try side(of: note)
        asked.serverContent = body.content
        asked.serverTags = body.tags
        asked.serverModifiedAt = body.modifiedAt
        asked.serverEncryptedContent = theirs.content
        asked.serverEncryptedTags = try body.tags.map { try CryptoService.encryptTagForSync($0, key: key) }
        asked.serverVersion = body.version
        asked.serverAttachments = SyncService.decodeAttachments(theirs.attachments)
        asked.serverPinned = body.pinned
        asked.serverSyntaxLanguage = body.syntaxLanguage
        asked.serverWordWrap = body.wordWrap
        (asked.serverArchived, asked.serverArchivedAt) = (body.archived, body.archivedAt)
        (asked.serverLocked, asked.serverLockedAt) = (body.locked, body.lockedAt)
        (asked.serverDeleted, asked.serverDeletedAt) = (body.deleted, body.deletedAt)
        asked.serverColor = body.color
        asked.serverExtra = body.extra
        asked.serverCreatedAt = body.createdAt
        let common = try commonAncestor(of: note.id, local.chain, remote.chain, before: conflict, ancestor)
        (asked.ancestor, asked.ancestorHash) = (common?.text, common?.hash)

        var waiting = note
        waiting.syncHash = try note.isMarkedUnsent ? note.syncHash : note.ownToken(keys: items.keys)
        (waiting.contentHash, waiting.needsSync, waiting.onlyBinned, waiting.lackedToken) = (local.token, true, false, nil)
        // It can know of that copy, but the person doesn't
        let held = ChainItem(
            contentHash: local.token, parentHash: note.parentHash, hashChain: local.chain, acceptedToken: waiting.syncHash
        )
        if let side = Chain.apart(held, from: remote.chain, with: SyncKeys.newToken()) {
            (waiting.contentHash, waiting.parentHash) = (side.revision.contentHash, side.revision.parentHash)
            (waiting.hashChain, waiting.syncHash) = (try NoteRecord.encoded(side.revision.hashChain), side.acceptedToken)
            if let token = remote.token { try SyncRepository.markTwofold(token, of: note.id, in: db) }
        }
        try waiting.update(db)
        try save(asked, from: remote, parent: body.parentHash)
    }

    /// Another device has deleted a note that waits for the user, who is still to choose, now
    /// between this side and the deletion. The last copy there was stays in the conflict.
    private mutating func ask(
        about note: NoteRecord, _ body: DeletionBody, _ remote: RemoteItem, instead conflict: ConflictInfo?
    ) throws {
        if let conflict, conflict.serverContentHash == remote.token, conflict.serverDeletedForGoodAt != nil,
           try conflict.holdsServerSideWhole(in: db) { return }
        try keepOtherSide(of: conflict, over: note, chain: remote.chain)
        var asked = try conflict.flatMap { canRead($0) ? $0 : nil } ?? side(of: note)
        asked.serverDeletedForGoodAt = body.deletedAt
        // One from before joining may lack them
        asked.serverCreatedAt = asked.serverCreatedAt ?? note.createdAt
        asked.serverArchived = asked.serverArchived ?? false
        asked.serverLocked = asked.serverLocked ?? false
        asked.serverDeleted = asked.serverDeleted ?? false
        // There's no text on that side any more, to be read or merged
        (asked.serverUnreadable, asked.offersBothDrawings) = (false, false)
        try save(asked, from: remote, parent: remote.chain.dropFirst().first)
        try markVersionsUnsent(of: note.id)
    }

    /// `parent`: as the item says, which needn't be the next one in its chain.
    private mutating func save(_ conflict: ConflictInfo, from remote: RemoteItem, parent: String?) throws {
        var conflict = conflict
        conflict.serverContentHash = remote.token
        conflict.serverParentHash = parent
        conflict.serverHashChain = remote.chain
        (conflict.serverKeyId, conflict.serverGeneration) = (joining.keyId, joining.generation)
        try ConflictRepository.save(conflict, sealed: ConflictRepository.sealed(conflict, key: key), in: db)
        effects.conflictNoteIds.insert(conflict.id)
        changed(conflict.id, endsConflict: true)
    }

    /// A conflict of the note with itself, for a server's side to be put in.
    private func side(of note: NoteRecord) throws -> ConflictInfo {
        let text = SyncService.decryptNoteForDisplay(content: note.content, tags: note.tags, key: key)
        let attachments = SyncService.decodeAttachments(note.attachments)
        return ConflictInfo(
            id: note.id,
            localContent: text?.content ?? "",
            localTags: text?.tags ?? [],
            localModifiedAt: note.modifiedAt,
            localAttachments: attachments,
            serverContent: text?.content ?? "",
            serverTags: text?.tags ?? [],
            serverModifiedAt: note.modifiedAt,
            serverEncryptedContent: note.content,
            serverEncryptedTags: try (text?.tags ?? []).map { try CryptoService.encryptTagForSync($0, key: key) },
            serverVersion: note.version,
            serverAttachments: attachments,
            serverPinned: note.pinned,
            serverSyntaxLanguage: note.syntaxLanguage,
            serverWordWrap: note.wordWrap,
            serverShowPreview: nil,
            serverContentHash: nil,
            serverParentHash: nil,
            serverHashChain: nil,
            localUnreadable: text == nil
        )
    }

    /// The newest state that both sides were built on, of those whose text is known: from the
    /// server, from the history here, or from the conflict before this one. It only helps the
    /// user to compare, so none is no fault.
    private func commonAncestor(
        of noteId: String, _ localChain: [String], _ remoteChain: [String],
        before conflict: ConflictInfo?, _ given: VersionBody?
    ) throws -> (hash: String, text: ConflictAncestor)? {
        func place(_ hash: String?) -> Int? {
            guard let hash, remoteChain.contains(hash) else { return nil }
            return localChain.firstIndex(of: hash)
        }
        var known: [(place: Int, hash: String, text: () throws -> ConflictAncestor?)] = []
        func add(_ hash: String?, _ text: @escaping () throws -> ConflictAncestor?) {
            if let hash, let place = place(hash) { known.append((place, hash, text)) }
        }
        if let given, given.noteId.hasSameBytes(as: noteId) {
            add(given.contentHash) { ConflictAncestor(content: given.content, tags: given.tags) }
        }
        if let ancestor = conflict?.ancestor { add(conflict?.ancestorHash) { ancestor } }
        let history = try Row.fetchAll(
            db, sql: "SELECT version_key, content_hash FROM note_versions WHERE note_id = ? AND content_hash IS NOT NULL",
            arguments: [noteId]
        )
        for row in history {
            let versionKey: String = row["version_key"]
            add(row["content_hash"]) { [db, key] in
                try NoteVersionRecord.fetchOne(db, key: versionKey)
                    .flatMap { SyncService.decryptNoteForDisplay(content: $0.content, tags: $0.tags, key: key) }
                    .map { ConflictAncestor(content: $0.content, tags: $0.tags) }
            }
        }
        for one in known.sorted(by: { $0.place < $1.place }) {
            if let text = try one.text() { return (one.hash, text) }
        }
        return nil
    }
}

extension NoteRecord {
    /// A server has this very state.
    mutating func accept(token: String?, chain: [String], at now: String) throws {
        (contentHash, syncHash, syncedAt, needsSync) = (token, token, now, false)
        (onlyBinned, lackedToken, deletedElsewhere) = (false, nil, false)
        hashChain = try Self.encoded(chain)
    }
}
