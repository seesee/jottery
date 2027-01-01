import CryptoKit
import Foundation

@testable import Jottery

/// An account of version 1 on a `FakeSealedServer`, as docs/sync-protocol.md has it, and its conversion into a
/// sealed one. Only what devices need to live with one another: no limits, no purging and no timestamp mode.
struct OldAccount: Sendable {
    private struct Held<Value: Sendable>: Sendable { var value: Value, seq: Int }

    private var notes: [String: Held<SyncNote>] = [:]
    private var deletions: [String: Held<SyncDeletion>] = [:]
    private var versions: [String: Held<SyncNoteVersion>] = [:]
    private var searches: [String: Held<SyncSavedSearch>] = [:]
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

    // MARK: - Answering

    /// Nil for what it doesn't know.
    mutating func answer(_ request: FakeSealedServer.Request) -> FakeSealedServer.Reply? {
        let route = request.route
        switch (request.method, route.dropFirst().first, route.dropFirst(2).first) {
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

    /// Everything since the cursor, on one page.
    private func pull(_ request: SyncPullRequest) -> FakeSealedServer.Reply {
        let from = request.cursor.flatMap(Int.init) ?? 0
        func since<Value>(_ all: [String: Held<Value>]) -> [Value] {
            all.values.filter { $0.seq > from }.sorted { $0.seq < $1.seq }.map(\.value)
        }
        let (changed, known) = (since(notes), Set(request.knownAttachmentIds))
        let files = Set(changed.flatMap(\.attachments).map(\.id)).subtracting(known).sorted()
        struct Page: Encodable {
            let notes: [SyncNote], deletions: [SyncDeletion], attachments: [SyncAttachment], versions: [SyncNoteVersion]
            let savedSearches: [SyncSavedSearch], syncedAt: String, totalCount: Int, hasMore: Bool, nextCursor: String
        }
        return FakeSealedServer.json(Page(
            notes: changed, deletions: since(deletions), attachments: files.compactMap { id in blobs[id].map { SyncAttachment(id: id, data: $0) } },
            versions: since(versions), savedSearches: since(searches), syncedAt: Date().iso8601, totalCount: changed.count, hasMore: false,
            nextCursor: String(seq)
        ))
    }

    /// What it holds, by name. A note goes with its history.
    var names: [String] {
        (notes.keys.map { "note \($0)" } + versions.keys.map { "version \($0)" } + searches.keys.map { "search \($0)" }
            + blobs.keys.map { "file \($0)" }).sorted()
    }

    /// Without a word about it: a server can lose something, and a move leave something behind.
    mutating func lose(_ name: String) {
        let id = String(name.split(separator: " ")[1])
        switch name.split(separator: " ")[0] {
        case "note":
            notes[id] = nil
            versions = versions.filter { $0.value.value.noteId != id }
        case "version": versions[id] = nil
        case "search": searches[id] = nil
        default: blobs[id] = nil
        }
    }

    // MARK: - Moving

    /// All of it as the device that moves the account seals it, by name.
    func bodies(with items: SealedItems) throws -> [String: SealedBody] {
        func open(_ text: String) throws -> String {
            try CryptoService.decryptText(CryptoService.parseEncryptedJSON(text), key: items.key)
        }
        func tags(_ sealed: [String]) throws -> [String] {
            try sealed.map { try JSONDecoder().decode(String.self, from: Data(open($0).utf8)) }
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
            let id = String(name.split(separator: " ")[1])
            switch body {
            case .note(let note): vault.store(WireItem(try items.outgoing(items.note(from: note, held: nil, at: note.modifiedAt)).item))
            case .version(let version): vault.store(WireItem(try items.outgoing(items.version(from: version, held: nil)).item))
            case .search(let search): vault.store(WireItem(try items.outgoing(items.search(from: search, at: search.modifiedAt)).item))
            case .deletion(let deletion): vault.store(WireItem(try items.outgoing(items.deletion(from: deletion, of: .note, id: id)).item))
            }
        }
        for (id, blob) in blobs {
            guard let stored = Data(base64Encoded: blob) else { continue }
            vault.blobs[id] = try items.keys.sealBlob(id: id, SealedFiles.contents(of: stored, key: items.key))
        }
        (vault.state, vault.generation, vault.keyId, vault.old, vault.hasMoved) = ("ready", 1, items.keys.keyId, nil, true)
        vault.write(wrappedKey)
    }
}
