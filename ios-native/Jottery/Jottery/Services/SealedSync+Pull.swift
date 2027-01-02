import Foundation
import GRDB

/// What the server has that this device doesn't, page by page. Each page is opened, stored with
/// its cursor and let go before the next is asked for: a sync that ends in between goes on after
/// the last page it stored.
extension SealedSync {
    /// How long a device goes by its cursor alone. What it has missed, for whatever reason, it
    /// then finds.
    static let timeBetweenFullPulls: TimeInterval = 30 * 24 * 60 * 60

    /// More than any account has.
    static let mostItems = 10_000_000

    func pull() async throws {
        let (start, isWhole) = try begin()
        // By their bytes. Each page can be a good answer, and the server still go round in circles
        var followed: Set<Data> = []
        // Nor go on for ever, with another cursor each time
        var (count, limit) = (0, Int?.none)
        var (cursor, hasMore) = (start, true)
        while hasMore {
            followed.insert(Data(cursor.utf8))
            let page = try await client.pull(cursor: cursor)
            guard !page.hasMore || !followed.contains(Data(page.nextCursor.utf8)),
                  page.remaining <= Self.mostItems else { throw SealedSyncError.unreadableReply }
            // Other devices can add to it meanwhile
            let most = limit ?? 2 * page.remaining + 10_000
            (count, limit) = (count + page.items.count, most)
            guard count <= most else { throw SealedSyncError.unreadableReply }
            try requestGotThrough()
            outcome.inboxCount = page.inboxCount
            hasMore = page.hasMore
            try await store(page, isLastOfAll: isWhole && !page.hasMore)
            cursor = page.nextCursor
            store.surroundings.hasPulled(page.items.count, page.remaining)
            await tell()
        }
    }

    /// Where to go on from. A pull from the beginning, once begun, goes on from its own cursor
    /// until it reaches the end.
    private func begin() throws -> (cursor: String, isWhole: Bool) {
        guard let state = try store.read(SyncRepository.sealedState) else { throw SealedSyncStop.left }
        guard !state.isPullingAll, let last = state.lastFullPull.flatMap({ Date(iso8601: $0) }) else {
            return (state.cursor ?? "", true)
        }
        // The clock may have been wrong then, or be now
        let time = abs(store.surroundings.now().timeIntervalSince(last))
        guard time >= Self.timeBetweenFullPulls else { return (state.cursor ?? "", false) }
        try store.write(SyncRepository.beginFullPull)
        return ("", true)
    }

    private func store(_ page: SealedPage, isLastOfAll: Bool) async throws {
        var opened: [(key: ItemKey, body: SealedBody)] = []
        var refused: [(key: ItemKey, noteId: String?, rev: String, reason: UnverifiedItem.Reason)] = []
        for received in page.items {
            switch received {
            case .unreadable(let kind, let id, let rev):
                if let kind, let id, BodyItem.Kind(rawValue: kind) != nil {
                    refused.append((ItemKey(kind: kind, id: id), nil, rev ?? "", .unreadable))
                } else {
                    outcome.nameless += 1
                }
            case .item(let item):
                let key = ItemKey(kind: item.kind, id: item.id)
                switch open(item) {
                case .opened(let body): opened.append((key, body))
                case .refused(let reason): refused.append((key, item.noteId, item.rev, reason))
                // From a later client: it means nothing here, and is no fault
                case .unknown: break
                }
            }
        }

        // What was typed since the push has to count before the page is stored
        if !opened.isEmpty { await store.surroundings.saveUnsavedText() }
        var effects = SealedEffects()
        try store.write { db in
            var arrivals = self.arrivals(in: db)
            arrivals.isJoining = try SyncRepository.isComparing(in: db)
            for (key, body) in opened {
                if arrivals.isJoining { try arrivals.settleFromBefore(kind: key.kind, id: key.id, body) }
                try arrivals.apply(kind: key.kind, id: key.id, body)
                if !givenUp.contains(key) { try SyncRepository.clearUnopened(kind: key.kind, id: key.id, in: db) }
            }
            let unrecorded = try refused.count { try !record($0.key, of: $0.noteId, rev: $0.rev, $0.reason, in: db) }
            if unrecorded > 0 { try SyncRepository.countUnrecorded(unrecorded, in: db) }
            if arrivals.isJoining {
                for item in refused { try arrivals.settleUnverified(kind: item.key.kind, id: item.key.id) }
                try SyncRepository.markBrought(opened.map(\.key) + refused.map(\.key), in: db)
            }
            try SyncRepository.setSealedCursor(page.nextCursor, in: db)
            if isLastOfAll {
                if arrivals.isJoining { try arrivals.compare() }
                try SyncRepository.setLastFullPull(store.now, in: db)
            }
            effects = arrivals.effects
        }
        add(effects)
        // That is how the server says that a file has arrived
        for case (_, .note(let note)) in opened { note.attachments.forEach { absentFiles.remove($0.id) } }
    }
}

// MARK: - Shared with the push

extension UnverifiedItem {
    enum Reason: String {
        /// It isn't an item, or not one that holds what it should.
        case unreadable
        /// Its envelope doesn't open under the account's key and the item's name.
        case sealed
        /// It opens, but as another item or another revision.
        case wrongItem, wrongRevision
        /// The server refused a push, without its own copy or for one that the push was built on.
        case noHead, contradiction
    }
}

extension SealedSync {
    enum Opening {
        case opened(SealedBody)
        case unknown
        case refused(UnverifiedItem.Reason)
    }

    nonisolated func open(_ item: SealedItem) -> Opening {
        do {
            return try item.open(with: items.keys).map(Opening.opened) ?? .unknown
        } catch BodyRefusal.wrongItem {
            return .refused(.wrongItem)
        } catch BodyRefusal.wrongRevision {
            return .refused(.wrongRevision)
        } catch is BodyRefusal {
            return .refused(.unreadable)
        } catch {
            return .refused(.sealed)
        }
    }

    /// Returns false if there are too many already. Then a pull counts it for good, and a push, which the
    /// next one does again, for this sync. What a push finds that a pull does too, only that counts.
    @discardableResult
    nonisolated func record(
        _ key: ItemKey, of noteId: String? = nil, rev: String, _ reason: UnverifiedItem.Reason, in db: Database
    ) throws -> Bool {
        try SyncRepository.recordUnverified(
            kind: key.kind, id: key.id, noteId: noteId, rev: rev, reason: reason.rawValue, in: db
        )
    }

    /// What a transaction has done, once it has gone through.
    func add(_ effects: SealedEffects) {
        untold.merge(effects.changes)
        hasUntoldConflicts = hasUntoldConflicts || effects.hasNewConflicts
        hasMoreToPush = hasMoreToPush || effects.hasMoreToPush
        outcome.conflictNoteIds.formUnion(effects.conflictNoteIds)
        outcome.lostByServer.formUnion(effects.lostByServer)
        outcome.pushed += effects.pushed
        outcome.pulled += effects.pulled
        outcome.unrecorded += effects.unrecorded
    }
}
