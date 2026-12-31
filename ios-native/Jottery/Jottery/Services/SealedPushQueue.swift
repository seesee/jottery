import Foundation
import GRDB
import os

/// What is to be pushed, by name. The client asks for one item after another as it fills its
/// requests, and each is only then read and sealed, so that neither all of it nor all of what is
/// typed meanwhile has to wait. It keeps what each was made from until its answer has come.
final class SealedPushQueue: Sequence, Sendable {
    enum Step: Sendable {
        case deletion(kind: String, id: String)
        /// With its unsent versions, unless it goes `alone`.
        case note(String, alone: Bool = false)
        case version(String)
        case search(String)
    }

    /// An item on its way, as it was when it was sealed.
    struct Sent: Sendable {
        enum Record: Sendable {
            /// Nil once it's been let go.
            case note(NoteRecord?)
            case version(noteId: String)
            case search
            case deletion
        }

        let key: ItemKey
        let token: String
        /// The hash that is stored, which an item from before there were any doesn't have.
        let storedToken: String
        /// By the rules, for a server that refuses it.
        let state: LocalItem
        let record: Record
        /// Files that it names: where this device keeps each, by id.
        let files: [String: String]

        /// Without what is in it, to be kept until the end of a sync.
        var withoutContents: Sent {
            let record: Record = switch record {
            case .note: .note(nil)
            case .version, .search, .deletion: record
            }
            return Sent(key: key, token: token, storedToken: storedToken, state: state, record: record, files: [:])
        }
    }

    private struct State {
        /// The next one last.
        var steps: [Step]
        var sent: [ItemKey: Sent] = [:]
        var error: (any Error)?
        var isPaused = false
    }

    private let state: OSAllocatedUnfairLock<State>
    private let store: SealedStore
    private let items: SealedItems
    /// Not to be sent again in this sync.
    private let givenUp: Set<ItemKey>

    init(_ steps: [Step], store: SealedStore, items: SealedItems, givenUp: Set<ItemKey>) {
        state = OSAllocatedUnfairLock(initialState: State(steps: steps.reversed()))
        (self.store, self.items, self.givenUp) = (store, items, givenUp)
    }

    func makeIterator() -> AnyIterator<OutgoingItem> { AnyIterator { self.next() } }

    /// What went wrong while an item was read, which a sequence has no way to say.
    var error: (any Error)? { state.withLock { $0.error } }

    /// Hand out nothing more.
    func end(for error: any Error) {
        state.withLock { $0.error = $0.error ?? error }
    }

    /// Hand out nothing for as long as the server has taken nothing, but called several items bad. The
    /// rest of the request that they were in may still say something better.
    func pause(_ isPaused: Bool) { state.withLock { $0.isPaused = isPaused } }

    /// Whether it ended before all was handed out.
    var hasMore: Bool { state.withLock { !$0.steps.isEmpty } }

    func isSent(_ key: ItemKey) -> Sent? { state.withLock { $0.sent[key] } }
    func forget(_ keys: [ItemKey]) { state.withLock { state in keys.forEach { state.sent[$0] = nil } } }

    // MARK: - Reading and sealing

    private func next() -> OutgoingItem? {
        while let step = state.withLock({ $0.error == nil && !$0.isPaused ? $0.steps.popLast() : nil }) {
            do {
                if let item = try outgoing(step) { return item }
            } catch {
                end(for: error)
            }
        }
        return nil
    }

    private func outgoing(_ step: Step) throws -> OutgoingItem? {
        switch step {
        case .deletion(let kind, let id): try deletion(kind: kind, id: id)
        case .note(let id, let isAlone): try note(id, isAlone: isAlone)
        case .version(let key): try version(key)
        case .search(let id): try search(id)
        }
    }

    /// Read an item, and seal it unless it's held back or this sync has given it up. One that
    /// no client could read is held back at once: no server has to say so. Only reads, so that
    /// nobody who writes a note has to wait.
    private func seal(
        kind: String, id: String, _ read: (Database) throws -> (item: OutgoingItem, sent: Sent)?
    ) throws -> OutgoingItem? {
        guard !givenUp.contains(ItemKey(kind: kind, id: id)) else { return nil }
        var token = ""
        do {
            let made = try store.read { db -> (item: OutgoingItem, sent: Sent)? in
                token = try storedToken(kind: kind, id: id, in: db)
                guard try !store.isHeldBack(kind: kind, id: id, token: token, in: db) else { return nil }
                guard let (item, sent) = try read(db) else { return nil }
                return (item.replacing(try SyncRepository.replacedRev(kind: kind, id: id, in: db)), sent)
            }
            guard let made else { return nil }
            state.withLock { $0.sent[made.sent.key] = made.sent }
            return made.item
        } catch let error as UnsendableItem {
            try store.write { db in
                try SyncRepository.recordHeldBack(
                    kind: kind, id: id, token: token, reason: error.field ?? HeldBackItem.unreadable, heldAt: store.now, in: db
                )
            }
            return nil
        }
    }

    private func storedToken(kind: String, id: String, in db: Database) throws -> String {
        let sql = switch BodyItem.Kind(rawValue: kind) {
        case .version: "SELECT content_hash FROM note_versions WHERE version_key = ?1"
        case .search: """
            SELECT content_hash FROM saved_searches WHERE id = ?1
            UNION ALL SELECT token FROM note_deletions WHERE kind = 'search' AND id = ?1
            """
        case .note, nil: """
            SELECT content_hash FROM notes WHERE id = ?1
            UNION ALL SELECT token FROM note_deletions WHERE kind = 'note' AND id = ?1
            """
        }
        return try String.fetchOne(db, sql: sql, arguments: [id]) ?? ""
    }

    private func deletion(kind: String, id: String) throws -> OutgoingItem? {
        try seal(kind: kind, id: id) { db in
            guard let deletion = try DeletionRecord.fetchOne(db, key: ["kind": kind, "id": id]), !deletion.sent else { return nil }
            // An import can have brought it back
            let table = kind == NoteRecord.kind ? NoteRecord.databaseTableName : SavedSearchRepository.SavedSearchRecord.databaseTableName
            guard try Bool.fetchOne(db, sql: "SELECT EXISTS (SELECT 1 FROM \(table) WHERE id = ?)", arguments: [id]) != true else {
                return nil
            }
            let item = try items.outgoing(deletion)
            let state = try items.local(nil as NoteRecord?, isUnsent: false, isWaiting: false, deletion: deletion)
            return (item, Sent(
                key: ItemKey(kind: kind, id: id), token: item.token, storedToken: deletion.token ?? "", state: state,
                record: .deletion, files: [:]
            ))
        }
    }

    private func note(_ id: String, isAlone: Bool) throws -> OutgoingItem? {
        let item = try seal(kind: NoteRecord.kind, id: id) { db in
            // One that waits for the user isn't sent
            guard let note = try NoteRecord.fetchOne(db, key: id), note.isMarkedUnsent,
                  try !ConflictRepository.isWaiting(noteId: id, in: db) else { return nil }
            let item = try items.outgoing(note)
            let state = try items.local(note, isUnsent: true, isWaiting: false, deletion: nil)
            return (item, Sent(
                key: ItemKey(kind: NoteRecord.kind, id: id), token: item.token, storedToken: note.contentHash ?? "",
                state: state.toBeSent, record: .note(note), files: Self.files(note.attachments)
            ))
        }
        if let item, case .note(let note?) = isSent(ItemKey(kind: NoteRecord.kind, id: id))?.record {
            // As today's sync does once the server has a state. Two sides that were built on it
            // can then be compared with it. Before it's sent, as nobody may be there afterwards
            try store.write { db in
                guard try NoteRecord.exists(db, key: id) else { return }
                try VersionRepository.createVersion(from: note, reason: "sync", key: items.key, in: db)
            }
            if isAlone { return item }
        }
        guard !isAlone else { return item }
        let versions = try store.read { db -> [String] in
            // The server only passes over one whose note it doesn't have
            guard try item != nil || isOnServer(id, in: db) else { return [] }
            return try String.fetchAll(db, sql: """
                SELECT version_key FROM note_versions
                WHERE note_id = ? AND sent = 0 AND NOT \(NoteVersionRecord.isDeviceLocalSQL) ORDER BY rowid DESC
                """, arguments: [id])
        }
        state.withLock { $0.steps += versions.map(Step.version) }
        return item
    }

    private func isOnServer(_ id: String, in db: Database) throws -> Bool {
        guard let note = try NoteRecord.fetchOne(db, key: id), !note.deletedElsewhere else { return false }
        if let conflict = try ConflictRepository.stored(noteId: id, key: items.key, in: db) {
            if conflict.serverDeletedForGoodAt != nil { return false }
            if try conflict.holdsServerSideWhole(in: db) { return true }
        }
        return !note.isMarkedUnsent || note.syncHash?.nonEmpty != nil
    }

    private func version(_ versionKey: String) throws -> OutgoingItem? {
        try seal(kind: "version", id: versionKey) { db in
            guard let version = try NoteVersionRecord.fetchOne(db, key: versionKey), !version.sent else { return nil }
            let item = try items.outgoing(version)
            return (item, Sent(
                key: ItemKey(kind: "version", id: versionKey), token: item.token, storedToken: version.contentHash ?? "",
                state: .none, record: .version(noteId: version.noteId), files: Self.files(version.attachments)
            ))
        }
    }

    private func search(_ id: String) throws -> OutgoingItem? {
        try seal(kind: SavedSearchRepository.SavedSearchRecord.kind, id: id) { db in
            guard let search = try SavedSearchRepository.SavedSearchRecord.fetchOne(db, key: id), search.isMarkedUnsent else {
                return nil
            }
            let item = try items.outgoing(search)
            let state = try items.local(search, isUnsent: true, isWaiting: false, deletion: nil)
            return (item, Sent(
                key: ItemKey(kind: SavedSearchRepository.SavedSearchRecord.kind, id: id), token: item.token,
                storedToken: search.contentHash ?? "", state: state, record: .search, files: [:]
            ))
        }
    }

    private static func files(_ attachments: String) -> [String: String] {
        Dictionary(SyncService.decodeAttachments(attachments).map { ($0.id, $0.data) }, uniquingKeysWith: { first, _ in first })
    }
}

private extension LocalItem {
    /// A note that goes up is one the user wants there, whatever has been deleted elsewhere.
    var toBeSent: LocalItem {
        guard case .live(let token, let chain, _, _, _) = self else { return self }
        return .live(token: token, chain: chain, unsent: true, onlyBinned: false, deletedElsewhere: false)
    }
}

extension HeldBackItem {
    static let tooLarge = "tooLarge"
    static let badRequest = "badRequest"
    static let connectionLost = "connectionLost"
    static let overQuota = "overQuota"
    static let unreadable = "unreadable"
}

extension SealedStore {
    /// How long an item that the server refused waits, unless it changes.
    private static let holdTime: TimeInterval = 24 * 60 * 60

    /// Whether an item that was refused is still to wait. The clock may have been put back since.
    func isHeldBack(kind: String, id: String, token: String, in db: Database) throws -> Bool {
        guard let held = try HeldBackItem.fetchOne(db, key: ["kind": kind, "id": id]), held.token == token,
              let since = Date(iso8601: held.heldAt) else { return false }
        return abs(surroundings.now().timeIntervalSince(since)) < Self.holdTime
    }
}
