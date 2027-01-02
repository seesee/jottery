import CryptoKit
import Foundation
import Testing

@testable import Jottery

/// An account of version 1 on a `FakeSealedServer`, as docs/sync-protocol.md has it, and its conversion into a
/// sealed one. Only what devices need to live with one another: no limits, no purging and no timestamp mode.
struct OldAccount: Sendable {
    private struct Held<Value: Sendable>: Sendable { var value: Value, seq: Int }

    private var notes: [String: Held<SyncNote>] = [:]
    private var deletions: [String: Held<SyncDeletion>] = [:]
    private var versions: [String: Held<SyncNoteVersion>] = [:]
    private var searches: [String: Held<SyncSavedSearch>] = [:]
    /// What no client of today would send, by its name.
    private var planted: [String: Held<Planted>] = [:]
    /// The account's key wrapped with a password, and how often it was written.
    private(set) var key: PutWrappedKeyRequest?
    private var keyWrites = 0
    var noteCount: Int { notes.count }
    var keyUpdatedAt: String? { key.map { _ in "old write \(keyWrites)" } }
    /// As they came, in base64.
    private(set) var blobs: [String: String] = [:]
    private var seq = 0

    private mutating func next() -> Int {
        seq += 1
        return seq
    }

    /// Every device gets the note again.
    private mutating func announce(_ noteId: String) {
        let seq = next()
        notes[noteId]?.seq = seq
    }

    func has(_ noteId: String) -> Bool { notes[noteId] != nil }

    mutating func write(_ blob: String, iterations: Int = 1_000_000) {
        key = PutWrappedKeyRequest(blob: blob, kdfVersion: 1, kdfIterations: iterations)
        keyWrites += 1
    }

    // MARK: - As it has taken them

    mutating func store(_ note: SyncNote) { notes[note.id] = Held(value: note, seq: next()) }
    mutating func store(_ version: SyncNoteVersion) { versions[version.versionKey] = Held(value: version, seq: next()) }
    mutating func store(_ search: SyncSavedSearch) { searches[search.id] = Held(value: search, seq: next()) }
    /// A note goes with its history.
    mutating func store(_ deletion: SyncDeletion) {
        lose("note \(deletion.id)")
        deletions[deletion.id] = Held(value: deletion, seq: next())
    }
    mutating func forgetKey() { key = nil }
    /// What no device hears of: its disk fails, say.
    mutating func damage(_ noteId: String) {
        guard let held = notes[noteId] else { return }
        let note = held.value
        notes[noteId] = Held(value: SyncNote(
            id: note.id, createdAt: note.createdAt, modifiedAt: note.modifiedAt, content: "{}", tags: note.tags, attachments: note.attachments,
            pinned: note.pinned, archived: note.archived, deleted: note.deleted, version: note.version, contentHash: note.contentHash,
            parentHash: note.parentHash, hashChain: note.hashChain
        ), seq: held.seq)
    }

    // MARK: - From older clients

    /// One of the lists of a page.
    enum List: String, Sendable {
        case notes, versions, savedSearches, deletions

        var kind: String {
            switch self {
            case .notes, .deletions: "note"
            case .versions: "version"
            case .savedSearches: "search"
            }
        }
    }

    private struct Planted: Sendable { let list: List, fields: [String: JSONValue] }

    /// An entry as it stands, in place of the one with its name.
    mutating func plant(_ fields: [String: JSONValue], in list: List) {
        guard case .string(let id)? = fields[list == .versions ? "versionKey" : "id"] else { return }
        lose("\(list.kind) \(id)", withHistory: false)
        deletions[id] = list.kind == "note" ? nil : deletions[id]
        planted["\(list.kind) \(id)"] = Held(value: Planted(list: list, fields: fields), seq: next())
    }

    mutating func plantFile(_ id: String, _ stored: Data) { blobs[id] = stored.base64EncodedString() }

    /// Everything in it again, which is later than all there was.
    mutating func touch(_ noteId: String) { announce(noteId) }

    /// What a commit is held against.
    struct Contents {
        let items: [(kind: String, id: String, noteId: String?)], files: [String]
        let seq: Int, bytes: Int, keyUpdatedAt: String?
    }

    var contents: Contents {
        let rest = planted.map { name, held -> (kind: String, id: String, noteId: String?) in
            let noteId: String? = if case .string(let id)? = held.value.fields["noteId"] { id } else { nil }
            return (held.value.list.kind, String(name.dropFirst(held.value.list.kind.count + 1)), noteId)
        }
        let texts = notes.values.reduce(0) { $0 + $1.value.content.utf8.count } + versions.values.reduce(0) { $0 + $1.value.content.utf8.count }
        return Contents(
            items: (Array(notes.keys) + Array(deletions.keys)).map { ("note", $0, nil) }
                + versions.values.map { ("version", $0.value.versionKey, $0.value.noteId) } + searches.keys.map { ("search", $0, nil) } + rest,
            files: Array(blobs.keys), seq: seq, bytes: texts + blobs.values.reduce(0) { $0 + $1.utf8.count }, keyUpdatedAt: keyUpdatedAt
        )
    }

    // MARK: - Answering

    /// Nil for what it doesn't know.
    mutating func answer(_ request: FakeSealedServer.Request) -> FakeSealedServer.Reply? {
        let route = request.route
        switch (request.method, route.dropFirst().first, route.dropFirst(2).first) {
        case ("GET", "auth", "wrapped-key"):
            return key.map {
                FakeSealedServer.json(WrappedKeyResponse(
                    blob: $0.blob, kdfVersion: $0.kdfVersion, kdfIterations: $0.kdfIterations, updatedAt: keyUpdatedAt
                ))
            } ?? FakeSealedServer.refuse(404)
        case ("PUT", "auth", "wrapped-key"):
            guard let sent = try? JSONDecoder().decode(PutWrappedKeyRequest.self, from: request.body) else { return FakeSealedServer.refuse(400) }
            let ifMatch = request.headers["If-Match"]?.trimmingCharacters(in: ["\""])
            guard key == nil || (ifMatch.map { $0 == keyUpdatedAt } ?? (sent.replace != false)) else { return FakeSealedServer.refuse(409, "key_exists") }
            write(sent.blob, iterations: sent.kdfIterations)
            return FakeSealedServer.json(["updatedAt": keyUpdatedAt])
        case ("POST", "sync", "push"):
            return (try? JSONDecoder().decode(SyncPushRequest.self, from: request.body)).map { push($0) }
        case ("POST", "sync", "pull"):
            return (try? JSONDecoder().decode(SyncPullRequest.self, from: request.body)).map { pull($0) }
        case ("GET", "sync", "attachments") where route.count == 4:
            return blobs[route[3]].map { FakeSealedServer.json(SyncAttachment(id: route[3], data: $0)) } ?? FakeSealedServer.refuse(404)
        default: return nil
        }
    }

    /// Strictly, as instants. A date that can't be read is no later than any.
    private static func isLater(_ one: String, than other: String) -> Bool {
        guard let one = Date(iso8601: one), let other = Date(iso8601: other) else { return false }
        return one > other
    }

    private mutating func push(_ request: SyncPushRequest) -> FakeSealedServer.Reply {
        var (accepted, rejected, skippedDeleted, rejectedDeletions) = ([SyncAccepted](), [SyncRejected](), [String](), [String]())
        for note in request.notes {
            if let deletion = deletions[note.id] {
                guard Self.isLater(note.modifiedAt, than: deletion.value.deletedAt) else {
                    skippedDeleted.append(note.id)
                    continue
                }
                deletions[note.id] = nil
            }
            let head = notes[note.id]?.value
            guard head.map({ Self.accepts(note, over: $0) }) ?? true else {
                rejected.append(rejection(of: note, by: head!))
                continue
            }
            store(note, over: head, hasAllFiles: request.attachmentsAuthoritative == true)
            planted["note \(note.id)"] = nil
            accepted.append(SyncAccepted(id: note.id, serverVersion: note.version, syncedAt: Date().iso8601))
        }
        let taken = Set(accepted.map(\.id))
        for version in request.versions where taken.contains(version.noteId) {
            // One that another device had under that number stays
            if let held = versions[version.versionKey], held.value.contentHash != version.contentHash { continue }
            versions[version.versionKey] = Held(value: version, seq: next())
        }
        for blob in request.attachments {
            let naming = notes.values.filter { $0.value.attachments.contains { $0.id == blob.id } }
            guard !naming.isEmpty || versions.values.contains(where: { $0.value.attachments.contains { $0.id == blob.id } }) else { continue }
            blobs[blob.id] = blob.data
            for held in naming { announce(held.value.id) }
        }
        for search in request.savedSearches ?? [] {
            if let held = searches[search.id], Self.isLater(held.value.modifiedAt, than: search.modifiedAt) { continue }
            searches[search.id] = Held(value: search, seq: next())
        }
        for deletion in request.deletions ?? [] {
            guard let note = notes[deletion.id] else { continue }
            if Self.isLater(note.value.modifiedAt, than: deletion.deletedAt) {
                announce(deletion.id)
                rejectedDeletions.append(deletion.id)
                continue
            }
            notes[deletion.id] = nil
            versions = versions.filter { $0.value.value.noteId != deletion.id }
            deletions[deletion.id] = Held(value: deletion, seq: next())
        }
        let warnings = accepted.compactMap { item -> AttachmentWarning? in
            let lacking = notes[item.id]?.value.attachments.map(\.id).filter { blobs[$0] == nil } ?? []
            return lacking.isEmpty ? nil : AttachmentWarning(noteId: item.id, attachmentIds: lacking)
        }
        return FakeSealedServer.json(SyncPushResponse(
            accepted: accepted, rejected: rejected, errors: [], attachmentWarnings: warnings, rejectedDeletions: rejectedDeletions,
            skippedDeleted: skippedDeleted
        ))
    }

    private static func accepts(_ note: SyncNote, over head: SyncNote) -> Bool {
        if let hash = note.contentHash, let parent = note.parentHash, let held = head.contentHash {
            return held == parent || held == hash || note.hashChain?.contains(held) == true
        }
        return !isLater(head.modifiedAt, than: note.modifiedAt)
    }

    private mutating func store(_ note: SyncNote, over head: SyncNote?, hasAllFiles: Bool) {
        let named = Set(note.attachments.map(\.id))
        let kept = hasAllFiles ? [] : (head?.attachments ?? []).filter { !named.contains($0.id) }
        let stored = SyncNote(
            id: note.id, createdAt: note.createdAt, modifiedAt: note.modifiedAt, content: note.content, tags: note.tags,
            attachments: note.attachments + kept, pinned: note.pinned, archived: note.archived, archivedAt: note.archivedAt,
            locked: note.locked, lockedAt: note.lockedAt, deleted: note.deleted, deletedAt: note.deletedAt, version: note.version,
            wordWrap: note.wordWrap, syntaxLanguage: note.syntaxLanguage, showPreview: note.showPreview, color: note.color,
            contentHash: note.contentHash, parentHash: note.parentHash, hashChain: note.hashChain
        )
        notes[note.id] = Held(value: stored, seq: next())
    }

    private func rejection(of note: SyncNote, by head: SyncNote) -> SyncRejected {
        let theirs = Set(head.hashChain ?? [])
        let common = (note.hashChain ?? []).first(where: theirs.contains)
        let ancestor = versions.values.map(\.value).first { $0.noteId == note.id && common != nil && $0.contentHash == common }
        return SyncRejected(
            id: head.id, reason: "conflict", serverModifiedAt: head.modifiedAt, serverContent: head.content, serverTags: head.tags,
            serverVersion: head.version, serverAttachments: head.attachments, serverPinned: head.pinned, serverArchived: head.archived,
            serverArchivedAt: head.archivedAt, serverLocked: head.locked, serverLockedAt: head.lockedAt, serverDeleted: head.deleted,
            serverDeletedAt: head.deletedAt, serverSyntaxLanguage: head.syntaxLanguage, serverWordWrap: head.wordWrap,
            serverShowPreview: head.showPreview, serverColor: head.color, serverContentHash: head.contentHash,
            serverParentHash: head.parentHash, serverHashChain: head.hashChain, ancestorHash: common,
            ancestorContent: ancestor?.content, ancestorTags: ancestor?.tags
        )
    }

    private enum Entry: Encodable {
        case note(SyncNote), version(SyncNoteVersion), search(SyncSavedSearch), deletion(SyncDeletion), planted(Planted)

        var list: List {
            switch self {
            case .note: .notes
            case .version: .versions
            case .search: .savedSearches
            case .deletion: .deletions
            case .planted(let planted): planted.list
            }
        }

        /// Only those of notes come along.
        var files: [String] { if case .note(let note) = self { note.attachments.map(\.id) } else { [] } }

        func encode(to encoder: Encoder) throws {
            switch self {
            case .note(let value): try value.encode(to: encoder)
            case .version(let value): try value.encode(to: encoder)
            case .search(let value): try value.encode(to: encoder)
            case .deletion(let value): try value.encode(to: encoder)
            case .planted(let value): try value.fields.encode(to: encoder)
            }
        }
    }

    /// What has changed since the cursor, in the order that it was stored, as far as one page goes.
    private func pull(_ request: SyncPullRequest) -> FakeSealedServer.Reply {
        let from = request.cursor.flatMap(Int.init) ?? 0
        func since<Value>(_ all: [String: Held<Value>], _ made: (Value) -> Entry) -> [(seq: Int, entry: Entry)] {
            all.values.compactMap { $0.seq > from ? ($0.seq, made($0.value)) : nil }
        }
        let waiting = (since(notes, Entry.note) + since(deletions, Entry.deletion) + since(versions, Entry.version)
            + since(searches, Entry.search) + since(planted, Entry.planted)).sorted { $0.seq < $1.seq }
        let page = waiting.prefix(max(request.limit ?? 100, 1))
        func on(_ list: List) -> [Entry] { page.map(\.entry).filter { $0.list == list } }
        let files = Set(page.flatMap(\.entry.files)).subtracting(request.knownAttachmentIds).sorted()
        struct Page: Encodable {
            let notes: [Entry], deletions: [Entry], attachments: [SyncAttachment], versions: [Entry]
            let savedSearches: [Entry], syncedAt: String, totalCount: Int, hasMore: Bool, nextCursor: String
        }
        let hasMore = page.count < waiting.count
        return FakeSealedServer.json(Page(
            notes: on(.notes), deletions: on(.deletions), attachments: files.compactMap { id in blobs[id].map { SyncAttachment(id: id, data: $0) } },
            versions: on(.versions), savedSearches: on(.savedSearches), syncedAt: Date().iso8601,
            totalCount: waiting.count { $0.entry.list == .notes }, hasMore: hasMore, nextCursor: String(hasMore ? page.last!.seq : seq)
        ))
    }

    /// What it holds, by name. A note goes with its history.
    var names: [String] {
        (notes.keys.map { "note \($0)" } + versions.keys.map { "version \($0)" } + searches.keys.map { "search \($0)" }
            + blobs.keys.map { "file \($0)" }).sorted()
    }

    /// Without a word about it: a server can lose something, and a move leave something behind.
    mutating func lose(_ name: String, withHistory: Bool = true) {
        let id = String(name.split(separator: " ", maxSplits: 1)[1])
        planted[name] = nil
        switch name.split(separator: " ")[0] {
        case "note":
            notes[id] = nil
            if withHistory { versions = versions.filter { $0.value.value.noteId != id } }
        case "version": versions[id] = nil
        case "search": searches[id] = nil
        default: blobs[id] = nil
        }
    }

    // MARK: - Moving

    /// All of it as the device that moves the account seals it, by name.
    func bodies(with items: SealedItems) throws -> [String: SealedBody] {
        func open(_ text: String) throws -> String {
            try SealedItems.text(text, key: items.key)
        }
        func tags(_ sealed: [String]) throws -> [String] {
            try sealed.flatMap { entry -> [String] in
                let json = Data(try open(entry).utf8)
                return try (try? [JSONDecoder().decode(String.self, from: json)]) ?? JSONDecoder().decode([String].self, from: json)
            }
        }
        func files(_ refs: [AttachmentRef]) throws -> [OpenedAttachment] {
            try refs.map { OpenedAttachment(id: $0.id, filename: try open($0.filename), mimeType: $0.mimeType, size: $0.size) }
        }
        var all: [String: SealedBody] = [:]
        for note in notes.values.map(\.value) {
            all["note \(note.id)"] = .note(try SealedConvert.convertNote(OpenedNote(
                id: note.id, createdAt: note.createdAt, modifiedAt: note.modifiedAt, content: open(note.content), tags: tags(note.tags),
                attachments: files(note.attachments), pinned: note.pinned, archived: note.archived, archivedAt: note.archivedAt,
                locked: note.locked, lockedAt: note.lockedAt, deleted: note.deleted, deletedAt: note.deletedAt, version: note.version,
                wordWrap: note.wordWrap, syntaxLanguage: note.syntaxLanguage, color: note.color, contentHash: note.contentHash,
                parentHash: note.parentHash, hashChain: note.hashChain
            ), with: items))
        }
        for version in versions.values.map(\.value) {
            all["version \(version.versionKey)"] = .version(try SealedConvert.convertVersion(OpenedVersion(
                versionKey: version.versionKey, noteId: version.noteId, version: version.version, createdAt: version.createdAt,
                syncedAt: version.syncedAt, content: open(version.content), tags: tags(version.tags),
                attachments: files(version.attachments), syntaxLanguage: version.syntaxLanguage, wordWrap: version.wordWrap,
                color: version.color, reason: version.reason, contentHash: version.contentHash, parentHash: version.parentHash
            ), with: items))
        }
        for search in searches.values.map(\.value) {
            all["search \(search.id)"] = .search(try SealedConvert.convertSearch(OpenedSearch(
                id: search.id, name: open(search.name), query: open(search.query), order: search.order, createdAt: search.createdAt,
                modifiedAt: search.modifiedAt, deleted: search.deleted, deletedAt: search.deletedAt, version: search.version
            ), with: items))
        }
        for deletion in deletions.values.map(\.value) {
            all["note \(deletion.id)"] = .deletion(try SealedConvert.convertDeletion(
                OpenedDeletion(id: deletion.id, deletedAt: deletion.deletedAt), with: items
            ))
        }
        return all
    }

    /// Put it into `vault`, whose key opens with `wrappedKey`, in no order that means anything.
    func move(into vault: inout FakeSealedServer.Vault, with items: SealedItems, wrappedKey: String) throws {
        for (name, body) in try bodies(with: items).sorted(by: { $0.key < $1.key }) {
            let parts = name.split(separator: " ", maxSplits: 1).map(String.init)
            vault.store(WireItem(try items.seal(body, kind: #require(BodyItem.Kind(rawValue: parts[0])), id: parts[1]).item))
        }
        for (id, blob) in blobs {
            guard let stored = Data(base64Encoded: blob) else { continue }
            vault.blobs[id] = try items.keys.sealBlob(id: id, SealedFiles.contents(of: stored, key: items.key))
        }
        (vault.state, vault.generation, vault.keyId, vault.old, vault.hasMoved) = ("ready", 1, items.keys.keyId, nil, true)
        vault.write(wrappedKey)
    }
}
