import Foundation
import GRDB
import os

/// What this device has that no server has taken goes up: deletions by themselves, which make
/// room, then files, then notes with their versions, and searches.
///
/// Nothing says that a request was sent. If no answer comes, the next sync sends the same tokens
/// again, and the server takes them as what it has already.
extension SealedSync {

    private struct Work: Sendable {
        var deletions: [SealedPushQueue.Step] = []
        var others: [SealedPushQueue.Step] = []
    }

    /// Throws `storageQuotaExceeded` once the account has no room for what is no file, though the
    /// deletions went first.
    func push() async throws {
        try settleNameless()
        if try store.read(SyncRepository.hasRecords) { try store.write(SyncRepository.dropSettledRecords) }
        let work = try store.read(Self.readWork)
        hasStepsLeft = false
        // Bad ones among these say nothing yet: the notes may be another matter
        try await send(work.deletions)
        try await sendFiles()
        try await send(work.others)
        try requireSense()
        // Only now is it known whether the server takes anything. In the next round nothing is
        // stopped early, so this can't go on for ever
        if hasStepsLeft, hasServerTakenAny { hasMoreToPush = true }
    }

    /// No other device can have an item with an id that is no UUID, so there's nobody to tell of
    /// its deletion.
    private func settleNameless() throws {
        let nameless = try store.read { db in
            try DeletionRecord.filter(Column("sent") == false).fetchAll(db).filter { !FieldRules.isUUID($0.id) }
        }
        guard !nameless.isEmpty else { return }
        try store.write { db in
            for deletion in nameless {
                try db.execute(
                    sql: "UPDATE note_deletions SET sent = 1 WHERE kind = ? AND id = ?", arguments: [deletion.kind, deletion.id]
                )
            }
        }
    }

    private static func readWork(_ db: Database) throws -> Work {
        var work = Work()
        work.deletions = try Row.fetchAll(db, sql: """
            SELECT kind, id FROM note_deletions WHERE sent = 0 AND (
                (kind = 'note' AND id NOT IN (SELECT id FROM notes))
                OR (kind = 'search' AND id NOT IN (SELECT id FROM saved_searches))
            ) ORDER BY rowid
            """).map { .deletion(kind: $0["kind"], id: $0["id"]) }
        work.others = try String.fetchAll(db, sql: """
            SELECT id FROM notes WHERE \(NoteRepository.isUnsentSQL) OR id IN (
                SELECT note_id FROM note_versions WHERE sent = 0 AND NOT \(NoteVersionRecord.isDeviceLocalSQL)
            ) ORDER BY rowid
            """).map { .note($0) }
        work.others += try String.fetchAll(db, sql: """
            SELECT id FROM saved_searches WHERE needs_sync = 1 OR (sync_hash IS NULL AND synced_at IS NULL) ORDER BY rowid
            """).map(SealedPushQueue.Step.search)
        return work
    }

    // MARK: - Sending

    private func send(_ steps: [SealedPushQueue.Step]) async throws {
        var headless = try await send(steps, isAgain: false)
        // The answer had no room for the server's copy. By itself each has
        while let step = headless.popLast() { _ = try await send([step], isAgain: true) }
    }

    /// Returns what was refused without saying for what.
    private func send(_ steps: [SealedPushQueue.Step], isAgain: Bool) async throws -> [SealedPushQueue.Step] {
        guard !steps.isEmpty else { return [] }
        let queue = SealedPushQueue(steps, store: store, items: items, givenUp: givenUp)
        let headless = Collected<SealedPushQueue.Step>()
        try await client.pushItems(queue) { answer in
            headless.add(try await self.take(answer, to: queue, isAgain: isAgain))
        }
        if let error = queue.error { throw error }
        // It paused at the bad ones that filled a request, and the client took that for the end
        if queue.hasMore { hasStepsLeft = true }
        return headless.all
    }

    /// A server that calls everything bad says nothing about any of it, and isn't understood.
    /// Whatever it takes later in this sync, that isn't held against the items.
    private func requireSense() throws {
        guard accused.count > 1, !hasServerTakenAny else { return }
        accused = []
        throw SealedSyncStop.unreadableReply
    }

    // MARK: - Answers

    private func take(
        _ answer: PushAnswer, to queue: SealedPushQueue, isAgain: Bool
    ) async throws -> [SealedPushQueue.Step] {
        var heads: [ItemKey: (head: ReceivedItem, ancestor: SealedItem?)] = [:]
        for result in answer.results {
            if case .rejected(let copies?) = result.outcome { heads[result.key] = (copies.head, copies.ancestor) }
        }
        // What was typed since the push has to count before the server's side is stored
        if !heads.isEmpty { await store.surroundings.saveUnsavedText() }

        try requestGotThrough()
        if answer.results.contains(where: { !$0.isRefused }) { hasServerTakenAny = true }
        var (effects, lost, headless) = (SealedEffects(), [ItemKey](), [SealedPushQueue.Step]())
        var (accused, again) = ([HeldBackItem](), [SealedPushQueue.Sent]())
        var (skipped, doubted) = ([String: [ItemKey]](), [String: String]())
        try store.write { db in
            if hasServerTakenAny { try holdAccused(in: db) }
            // First, as nothing says it again once the items that name the files are marked as taken
            try noteMissing(answer.missingBlobs, namedBy: answer.results.compactMap { queue.isSent($0.key) }, in: db)
            var arrivals = SealedArrivals(items: items, joining: store.joining, now: store.now, db: db, isAnswer: true)

            for result in answer.results {
                guard let sent = queue.isSent(result.key) else { continue }
                switch result.outcome {
                case .accepted(let rev):
                    let isAnother = rev != result.rev
                    // A version that lost its id to another says nothing about its own files
                    if !answer.namesAllMissingBlobs, !sent.files.isEmpty, !isAnother {
                        again.append(sent.withoutContents)
                    } else {
                        try arrivals.accepted(sent, isAnother: isAnother)
                    }
                case .rejected(nil):
                    if isAgain {
                        lost.append(result.key)
                        if try !record(result.key, rev: "", .noHead, in: db) { arrivals.effects.unrecorded += 1 }
                    } else {
                        headless.append(sent.step)
                    }
                case .rejected(.some):
                    guard let copies = heads[result.key] else { continue }
                    if try !apply(copies.head, copies.ancestor, to: sent, &arrivals) { lost.append(result.key) }
                case .skipped:
                    if case .version(let noteId) = sent.record { skipped[noteId, default: []].append(sent.key) }
                case .refused(let refusal):
                    let held = HeldBackItem(
                        kind: sent.key.kind, id: sent.key.id, token: sent.storedToken, reason: refusal.rawValue, heldAt: store.now
                    )
                    if refusal == .badRequest, !hasServerTakenAny { accused.append(held) } else { try held.save(db) }
                }
            }
            for (id, versions) in skipped {
                guard let token = try cleanToken(of: id, in: db) else { continue }
                guard let asked = askedNotes[id] else {
                    doubted[id] = token
                    continue
                }
                // It was about another state, so that's for the next sync
                guard asked == token else { continue }
                // It has the note, by its own word, and passes over its versions all the same
                lost += versions
                for version in versions where try !record(version, of: id, rev: "", .noHead, in: db) {
                    arrivals.effects.unrecorded += 1
                }
            }
            effects = arrivals.effects
        }
        doubtedNotes.merge(doubted) { $1 }
        queue.forget(answer.results.map(\.key))
        add(effects)
        givenUp.formUnion(lost)
        toAskAgain += again
        missingFiles.formUnion(answer.missingBlobs)
        accuse(accused)
        queue.pause(self.accused.count > 1 && !hasServerTakenAny)
        return headless
    }

    // MARK: - What the server seems to lack

    /// Nil unless the note is here, in step with the server as far as is known.
    private func cleanToken(of id: String, in db: Database) throws -> String? {
        guard let note = try NoteRecord.fetchOne(db, key: id), !note.isMarkedUnsent, !note.deletedElsewhere,
              try !ConflictRepository.isWaiting(noteId: id, in: db) else { return nil }
        return try note.ownToken(keys: keys)
    }

    /// The server passed over a version of a note that is in step here, so it lacks the note, or
    /// has deleted it. It's asked which, once in a sync. Only after a pull, which may have brought
    /// the deletion: a note that was sent again before that would come back.
    ///
    /// It still does if another device deletes it just after the server has said that it has none:
    /// then this device's goes up as something new. That's accepted, as no text is lost by it.
    func askForDoubted() async throws {
        let doubted = doubtedNotes
        doubtedNotes = [:]
        for (id, token) in doubted where try store.read({ try cleanToken(of: id, in: $0) }) == token {
            var found: SealedItem?
            do {
                found = try await client.item(kind: NoteRecord.kind, id: id)
            } catch SealedSyncError.notFound {
                // It has none, so this device's goes up as it was
            } catch {
                guard let stop = SealedSyncStop(error), stop.isPassing else { throw error }
                setBack(by: stop)
                continue
            }
            var asked = token
            try requestGotThrough()
            var effects = SealedEffects()
            try store.write { db in
                guard try cleanToken(of: id, in: db) == token else { return }
                guard let found else {
                    try db.execute(
                        sql: """
                            UPDATE notes SET needs_sync = 1, sync_hash = NULL, content_hash = ?, lacked_token = ?, lost_token = ?
                            WHERE id = ?
                            """,
                        arguments: [token, token, token, id]
                    )
                    try db.execute(sql: "UPDATE note_versions SET sent = 0 WHERE note_id = ?", arguments: [id])
                    effects.hasMoreToPush = true
                    return
                }
                switch open(found) {
                case .opened(let body):
                    var arrivals = SealedArrivals(items: items, joining: store.joining, now: store.now, db: db)
                    try arrivals.apply(kind: NoteRecord.kind, id: id, body)
                    effects = arrivals.effects
                    // It may have come after the versions were passed over, so they get another try
                    if case .note = body { effects.hasMoreToPush = true }
                    asked = try cleanToken(of: id, in: db) ?? token
                case .refused(let reason): try record(ItemKey(kind: NoteRecord.kind, id: id), rev: found.rev, reason, in: db)
                case .unknown: break
                }
            }
            askedNotes[id] = asked
            add(effects)
        }
    }

    /// The server's copy goes through the same rules as one that is pulled. Returns false if it
    /// makes no sense, and is only recorded.
    private func apply(
        _ head: ReceivedItem, _ ancestor: SealedItem?, to sent: SealedPushQueue.Sent, _ arrivals: inout SealedArrivals
    ) throws -> Bool {
        guard case .item(let item) = head else {
            try record(sent.key, rev: "", .unreadable, in: arrivals.db)
            return false
        }
        let body: SealedBody
        switch open(item) {
        case .opened(let opened): body = opened
        case .unknown:
            try record(sent.key, rev: item.rev, .unreadable, in: arrivals.db)
            return false
        case .refused(let reason):
            try record(sent.key, rev: item.rev, reason, in: arrivals.db)
            return false
        }
        // It was told that the push is built on this very state, or is it, and refused it all the same
        let isContradiction = switch RemoteItem(body).map({ PullRules.decide(local: sent.state, remote: $0) }) {
        case .push, .resendDeletion, nil: true
        case .ignore: if case .live = sent.state { true } else { false }
        default: false
        }
        if isContradiction {
            if try !record(sent.key, rev: item.rev, .contradiction, in: arrivals.db) { arrivals.effects.unrecorded += 1 }
            return false
        }
        var version: VersionBody?
        if let ancestor, case .opened(.version(let opened)) = open(ancestor) { version = opened }
        try SyncRepository.clearSetAside(kind: sent.key.kind, id: sent.key.id, in: arrivals.db)
        try arrivals.apply(kind: sent.key.kind, id: sent.key.id, body, ancestor: version)
        return true
    }

    // MARK: - What is called bad

    /// The server called an item bad, by itself. That is held against the item only once the
    /// server takes something.
    func accuse(_ items: [HeldBackItem]) {
        accused += items
        givenUp.formUnion(items.map { ItemKey(kind: $0.kind, id: $0.id) })
    }

    func holdAccused(in db: Database) throws {
        for item in accused { try item.save(db) }
    }

    func serverHasTakenSome() throws {
        hasServerTakenAny = true
        guard !accused.isEmpty else { return }
        try store.write(holdAccused)
        accused = []
    }
}

private final class Collected<Element: Sendable>: Sendable {
    private let elements = OSAllocatedUnfairLock(initialState: [Element]())
    func add(_ more: [Element]) { elements.withLock { $0 += more } }
    var all: [Element] { elements.withLock { $0 } }
}

private extension PushResult {
    var key: ItemKey { ItemKey(kind: kind, id: id) }
    var isRefused: Bool { if case .refused = outcome { true } else { false } }
}

private extension SealedPushQueue.Sent {
    var step: SealedPushQueue.Step {
        switch record {
        case .note: .note(key.id, alone: true)
        case .version: .version(key.id)
        case .search: .search(key.id)
        case .deletion: .deletion(kind: key.kind, id: key.id)
        }
    }
}

// MARK: - Taken by the server

extension SealedArrivals {
    /// An answer is about what was sent. The item may have changed since: then it stays unsent,
    /// on top of what the server has now.
    mutating func accepted(_ sent: SealedPushQueue.Sent, isAnother: Bool) throws {
        effects.pushed += 1
        try SyncRepository.clearSetAside(kind: sent.key.kind, id: sent.key.id, in: db)
        switch sent.record {
        case .note(let pushed): try accepted(pushed, sent)
        case .version: try acceptedVersion(sent, isAnother: isAnother)
        case .search: try acceptedSearch(sent)
        case .deletion: try acceptedDeletion(sent)
        }
    }

    private mutating func accepted(_ pushed: NoteRecord?, _ sent: SealedPushQueue.Sent) throws {
        guard var note = try NoteRecord.fetchOne(db, key: sent.key.id) else { return try acceptedBeforeDeletion(sent) }
        let token = try note.ownToken(keys: items.keys)
        if try ConflictRepository.isWaiting(noteId: note.id, in: db) {
            note.syncHash = sent.token
        } else if token == sent.token {
            note.syncHash = token
            // As it went up. Worked out again, it could lack what the server took before this
            try note.accept(token: token, chain: sent.state.chain, at: now)
        } else if note.isMarkedUnsent {
            (note.syncHash, note.syncedAt, note.needsSync, note.lackedToken) = (sent.token, now, true, nil)
            // Another device's deletion may take it along only if that is all that was done to it since
            note.onlyBinned = pushed.map { BodyComparison(key: key).difference(from: $0, to: note) == .binned } ?? false
        } else {
            return
        }
        try note.update(db)
        effects.changes.updatedIds.insert(note.id)
    }

    private mutating func acceptedSearch(_ sent: SealedPushQueue.Sent) throws {
        guard var search = try SavedSearchRepository.SavedSearchRecord.fetchOne(db, key: sent.key.id) else {
            return try acceptedBeforeDeletion(sent)
        }
        let token = try search.ownToken(keys: items.keys)
        if token == sent.token {
            search.syncHash = token
            search.hashChain = try NoteRecord.encoded(sent.state.chain)
            (search.contentHash, search.syncedAt, search.needsSync, search.lackedToken) = (token, now, false, nil)
        } else if search.isMarkedUnsent {
            (search.syncHash, search.syncedAt, search.needsSync, search.lackedToken) = (sent.token, now, true, nil)
        } else {
            return
        }
        try search.update(db)
    }

    /// It has been deleted here since, and what the deletion is built on is what the server took.
    private func acceptedBeforeDeletion(_ sent: SealedPushQueue.Sent) throws {
        try db.execute(
            sql: "UPDATE note_deletions SET accepted_token = ? WHERE kind = ? AND id = ? AND sent = 0",
            arguments: [sent.token, sent.key.kind, sent.key.id]
        )
    }

    private mutating func acceptedDeletion(_ sent: SealedPushQueue.Sent) throws {
        let (kind, id) = (sent.key.kind, sent.key.id)
        // An import can have brought it back meanwhile, on top of the deletion
        if kind == NoteRecord.kind, let note = try NoteRecord.fetchOne(db, key: id) {
            return try acceptedUnder(note, sent)
        }
        if kind != NoteRecord.kind, let search = try SavedSearchRepository.SavedSearchRecord.fetchOne(db, key: id) {
            return try acceptedUnder(search, sent)
        }
        guard var deletion = try DeletionRecord.fetchOne(db, key: ["kind": kind, "id": id]), !deletion.sent else { return }
        deletion.acceptedToken = sent.token
        if try items.token(of: deletion) == sent.token {
            (deletion.token, deletion.sent) = (sent.token, true)
            deletion.chain = try NoteRecord.encoded(sent.state.chain)
            if kind == NoteRecord.kind {
                try NoteRepository.deleteHistory(of: id, in: db)
                try SyncRepository.clearUnopenedVersions(of: id, in: db)
            }
        }
        try deletion.update(db)
    }

    private func acceptedUnder<Record: ChainedRecord & PersistableRecord>(_ held: Record, _ sent: SealedPushQueue.Sent) throws {
        guard held.isMarkedUnsent, held.chainItem(token: sent.token).hashChain?.contains(sent.token) == true else { return }
        var changed = held
        (changed.syncHash, changed.needsSync) = (sent.token, true)
        try changed.update(db)
    }

    /// `isAnother`: the server has another version under this one's id.
    private mutating func acceptedVersion(_ sent: SealedPushQueue.Sent, isAnother: Bool) throws {
        // A pull can have renamed it meanwhile
        guard let version = try NoteVersionRecord.fetchOne(db, key: sent.key.id),
              try items.token(of: version) == sent.token else { return }
        if isAnother { try rename(version) } else { try Self.markSent(version.versionKey, in: db) }
    }
}
