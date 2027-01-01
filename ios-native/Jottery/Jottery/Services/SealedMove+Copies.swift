import Foundation
import GRDB

/// Copies of notes that can't be taken as they are.
///
/// Keep a note that no sealed account can have, for its id or those of its files, as another note of this vault, with its
/// history and files, as the server has them. It goes up with everything else that is new here. The ids follow from the
/// old ones and from what is in the note, so a state of it is copied once, whatever comes in between.
///
/// Until the commit a copy follows its note: each time that the server has another state of that, the copy is brought up
/// to date. One that somebody has touched meanwhile stays, and the new state is copied beside it.
extension SealedMove {
    /// Only an account from before sealed sync has such notes, so this device hasn't joined one.
    func makeCopies(_ move: Moving) async throws {
        let wanted = try notesToCopy()
        guard !wanted.isEmpty else { return }
        var (notes, versions) = ([String: any SourceItem](), [String: [any SourceItem]]())
        try await keepAlive(move)
        try await readPages(move.source, from: "") { page in
            for item in page.items {
                if item.key.kind == BodyItem.Kind.note.rawValue, !item.isGone, wanted.contains(item.key.id) { notes[item.key.id] = item }
                if let noteId = item.noteId, wanted.contains(noteId) { versions[noteId, default: []].append(item) }
            }
            try await keepAlive(move)
            return true
        }
        for (id, note) in notes.sorted(by: { $0.key < $1.key }) { try await keepCopy(of: note, versions[id] ?? [], move) }
    }

    /// Those without a copy of their present state, or whose copy lacks a file that the server has since got. A version that can't be copied is no reason to try for ever, so each
    /// state is only tried once in a call.
    private func notesToCopy() throws -> Set<String> {
        let candidates = try read { db in
            try MoveItem.fetchAll(db, sql: "SELECT * FROM sealed_move_items WHERE can_copy = 1 AND state = 'cannotConvert'").map { note in
                (note, try Row.fetchAll(db, sql: """
                    SELECT id, state, rev, entry, copied_to FROM sealed_move_items
                    WHERE kind = 'version' AND note_id = ? AND state != 'absent' ORDER BY id
                    """, arguments: [note.id]),
                 try note.lackedFiles.compactMap { try SyncRepository.moveItem(ItemKey(kind: MoveItem.file, id: $0), in: db) }
                    .filter { ![.absent, .named].contains($0.state) })
            }
        }
        var wanted: Set<String> = []
        for (note, versions, arrived) in candidates {
            let hasAll = versions.allSatisfy { $0["copied_to"] == note.copiedTo }
            let isCopied = note.copiedTo != nil && note.copiedFrom == note.entry && hasAll && arrived.isEmpty
            let state = ([note.entry ?? ""] + versions.map { "\($0["id"] as String) \($0["rev"] ?? $0["entry"] ?? "")" }
                + arrived.map { "\($0.id) \($0.entry ?? "")" }).joined(separator: "\n")
            if !isCopied, copied[note.id] != state { wanted.insert(note.id) }
            copied[note.id] = state
        }
        return wanted
    }

    /// What tells whether somebody has touched a copy: every save of a note moves its date or its hash.
    private static func mark(of note: NoteRecord) -> String {
        "\(Date(iso8601: note.modifiedAt)?.timeIntervalSince1970 ?? 0)\n\(note.contentHash ?? "")"
    }

    private func keepCopy(of source: any SourceItem, _ versions: [any SourceItem], _ move: Moving) async throws {
        let entry = source.entry
        while true {
            let (row, held) = try read { db in
                let row = try SyncRepository.moveItem(source.key, in: db)
                return (row, try row?.copiedTo.flatMap { try NoteRecord.fetchOne(db, key: $0) })
            }
            guard let row else { return }
            let isCurrent = row.copiedTo != nil && row.copiedFrom == entry
            let isBehind = !isCurrent && held.map(Self.mark) == row.copiedAs && held != nil

            guard let copy = source.copy(to: isCurrent || isBehind ? row.copiedTo : nil), case .note(let body) = copy.body else { return }
            let history = versions.compactMap { version in
                version.copy(to: body.id).flatMap { copy -> (key: ItemKey, body: VersionBody, copy: ItemCopy)? in
                    guard case .version(let body) = copy.body else { return nil }
                    return (version.key, body, copy)
                }
            }
            var (fetched, lacking) = (Set<String>(), [String]())
            for file in copy.files + history.flatMap(\.copy.files) where !fetched.contains(file.to.id) {
                if try await keepFile(file.from, as: file.to, move) { fetched.insert(file.to.id) } else if !lacking.contains(file.from) { lacking.append(file.from) }
            }

            let items = move.items
            var made = try items.note(from: body, held: held, at: now.iso8601)
            // No server has it yet, whatever its hash was
            (made.needsSync, made.syncedAt, made.syncHash, made.localDeletedAt) = (true, nil, nil, body.deleted ? now.iso8601 : nil)
            let records = try history.map { version in
                var record = try items.version(from: version.body, held: nil)
                // One made under the key of this move would be another than that of a device that takes the move over, and the
                // version would be there twice. Without any, each makes the same under the key that the account gets
                if !version.copy.hasHash { (record.contentHash, record.parentHash) = (nil, nil) }
                return (record: record, otherKey: version.copy.otherKey)
            }
            let isKept = try write { [made, lacking] db -> Bool in
                try SyncRepository.requireMove(move.stored, in: db)
                // Nothing names them until now, so they can have been cleared away
                for id in fetched where try !Bool.fetchOne(db, sql: "SELECT EXISTS (SELECT 1 FROM attachments WHERE id = ?)", arguments: [id])! { return false }
                let present = try NoteRecord.fetchOne(db, key: body.id)
                // Somebody has touched it just now
                if isBehind, present.map(Self.mark) != row.copiedAs { return false }
                // The person has deleted this very copy for good, here or on another device that had it from the server
                let isGone = try DeletionRecord.fetchOne(db, key: ["kind": NoteRecord.kind, "id": body.id]) != nil
                    || SyncRepository.moveItem(ItemKey(kind: NoteRecord.kind, id: body.id), in: db)?.gone == true
                let isNew = present == nil && !isCurrent && !isGone
                if isNew {
                    try made.insert(db)
                } else if isBehind {
                    try self.bringUpToDate(made, in: db)
                }
                if isNew || present != nil {
                    for (record, otherKey) in records { try Self.keep(record, otherKey: otherKey, in: db) }
                }
                var rows = try SyncRepository.moveItems([source.key] + history.map(\.key), in: db)
                for key in rows.keys { rows[key]?.copiedTo = body.id }
                try rows[source.key]?.lacks(lacking)
                if !isCurrent {
                    let stored = try NoteRecord.fetchOne(db, key: body.id)
                    rows[source.key]?.copiedFrom = entry
                    // One that was there already is as an earlier move made it, and has been touched if it differs from that
                    rows[source.key]?.copiedAs = Self.mark(of: isNew || isBehind ? stored ?? made : made)
                }
                try SyncRepository.settle(rows.values, of: move.stored, in: db)
                return true
            }
            guard isKept else { continue }
            if !copiedNoteIds.contains(body.id) { copiedNoteIds.append(body.id) }
            return await around.hasCopied([body.id])
        }
    }

    /// A later state of a note in place of the copy of an earlier one, as a change to that.
    private nonisolated func bringUpToDate(_ made: NoteRecord, in db: Database) throws {
        let notes = NoteRepository(db: around.db, versionRepo: VersionRepository(db: around.db))
        try notes.recordChange(id: made.id, key: around.key, at: made.modifiedAt, in: db) { note, _ in
            let held = note
            note = made
            (note.contentHash, note.parentHash, note.hashChain) = (held.contentHash, held.parentHash, held.hashChain)
            (note.syncHash, note.syncedAt, note.needsSync) = (held.syncHash, held.syncedAt, held.needsSync)
            note.version = max(held.version, made.version)
        }
    }

    /// Add a version to a copy, unless it's there. A sync of the copy can have given its number to another.
    private static func keep(_ version: NoteVersionRecord, otherKey: String?, in db: Database) throws {
        var version = version
        version.sent = false
        guard let held = try NoteVersionRecord.fetchOne(db, key: version.versionKey) else { return try version.insert(db) }
        let isSame = version.contentHash != nil && held.contentHash == version.contentHash
            || Date(iso8601: held.createdAt) == Date(iso8601: version.createdAt)
        guard !isSame, let otherKey, try !NoteVersionRecord.exists(db, key: otherKey) else { return }
        version.versionKey = otherKey
        try version.insert(db)
    }

    /// Returns whether this vault has it now. The server can have lost it.
    private func keepFile(_ from: String, as file: AttachmentBody, _ move: Moving) async throws -> Bool {
        let files = AttachmentRepository(db: around.db)
        if try files.hasBlob(id: file.id) { return true }
        try await keepAlive(move)
        let contents: Data?
        do { contents = try await patiently { try await move.source.contents(ofFile: from) } } catch is UnmovableFile { return false }
        guard let contents else { return false }
        let blob = try SealedFiles.blob(of: contents, key: around.key)
        try write {
            try AttachmentRepository.storeBlob(
                id: file.id, mimeType: file.mimeType, size: contents.count, data: blob, uploaded: false, in: $0
            )
        }
        return true
    }
}
