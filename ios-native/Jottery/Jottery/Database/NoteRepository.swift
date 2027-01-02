import CryptoKit
import Foundation
import GRDB

/// CRUD operations on notes with automatic encrypt/decrypt.
struct NoteRepository: Sendable {

    let db: DatabaseManager
    let versionRepo: VersionRepository

    // MARK: - Read

    /// Fetch all active (non-deleted, non-archived) notes, decrypted.
    func listActive(key: SymmetricKey) throws -> [DecryptedNote] {
        let records = try db.dbPool.read { db in
            try NoteRecord.filter(Column("deleted") == false && Column("archived") == false)
                .order(Column("modified_at").desc)
                .fetchAll(db)
        }
        var decrypted: [DecryptedNote] = []
        var failCount = 0
        for record in records {
            do {
                decrypted.append(try decrypt(record, key: key))
            } catch {
                failCount += 1
            }
        }
        if failCount > 0 {
            Log.debug("[NoteRepo] \(failCount)/\(records.count) notes failed to decrypt")
        }
        return decrypted
    }

    /// Fetch all deleted notes, decrypted (recycle bin).
    func listDeleted(key: SymmetricKey) throws -> [DecryptedNote] {
        let records = try db.dbPool.read { db in
            try NoteRecord.filter(Column("deleted") == true)
                .order(Column("deleted_at").desc)
                .fetchAll(db)
        }
        return records.compactMap { try? decrypt($0, key: key) }
    }

    /// Fetch a single note by ID, decrypted.
    func get(id: String, key: SymmetricKey) throws -> DecryptedNote? {
        guard let record = try db.dbPool.read({ db in
            try NoteRecord.fetchOne(db, key: id)
        }) else { return nil }
        return try decrypt(record, key: key)
    }

    /// Fetch a raw (encrypted) record by ID.
    func getRaw(id: String) throws -> NoteRecord? {
        try db.dbPool.read { db in
            try NoteRecord.fetchOne(db, key: id)
        }
    }

    /// Fetch all records that need syncing.
    func listNeedingSync() throws -> [NoteRecord] {
        try db.dbPool.read { db in
            try NoteRecord.filter(Column("needs_sync") == true).fetchAll(db)
        }
    }

    /// Fetch the records with nothing unsent, which a first sync sends as well.
    func listSettled() throws -> [NoteRecord] {
        try db.dbPool.read { db in
            try NoteRecord.filter(Column("needs_sync") == false).fetchAll(db)
        }
    }

    /// Queue notes for the next push.
    func markNeedingSync(ids: Set<String>, key: SymmetricKey? = nil) throws {
        try db.dbPool.write { db in
            for id in ids {
                try NoteRecord.noteAccepted(id: id, key: key, in: db)
                try db.execute(sql: "UPDATE notes SET needs_sync = 1 WHERE id = ?", arguments: [id])
            }
        }
    }

    /// Count of notes in use that the server may not have: until a first sync has
    /// finished, that's all of them.
    func countUnsynced() throws -> Int {
        try db.dbPool.read { db in
            let inUse = NoteRecord.filter(Column("deleted") == false)
            guard try Self.hasSynced(db) else { return try inUse.fetchCount(db) }
            return try inUse.filter(Column("needs_sync") == true).fetchCount(db)
        }
    }

    /// The notes that can be typed in.
    func editableIds() throws -> Set<String> {
        try db.dbPool.read { db in
            try String.fetchSet(db, sql: "SELECT id FROM notes WHERE NOT (deleted OR locked OR archived)")
        }
    }

    /// Whether a sync has finished since this device was linked.
    private static func hasSynced(_ db: Database) throws -> Bool {
        try String.fetchOne(db, sql: "SELECT last_sync_at FROM sync_metadata WHERE id = 1") != nil
    }

    /// Count of active notes.
    func countActive() throws -> Int {
        try db.dbPool.read { db in
            try NoteRecord.filter(Column("deleted") == false).fetchCount(db)
        }
    }

    // MARK: - Create

    /// Create a new note with the given content. `id` is for a note that has to
    /// keep one it already has, and `fromInbox` marks an inbox item's note. `original` is
    /// the note that it's a duplicate of.
    func create(
        id: String? = nil,
        content: String,
        tags: [String] = [],
        fromInbox: Bool = false,
        copying original: DecryptedNote? = nil,
        attachments: [AttachmentRef] = [],
        syntaxLanguage: String? = nil,
        key: SymmetricKey
    ) throws -> DecryptedNote {
        let encContent = try CryptoService.encryptText(content, key: key)
        let encTags = try CryptoService.encryptStringArray(tags, key: key)

        let contentJSON = try CryptoService.serializeEncryptedJSON(encContent)
        let tagsJSON = try CryptoService.serializeEncryptedJSON(encTags)

        var record = NoteRecord.new(encryptedContent: contentJSON, encryptedTags: tagsJSON)
        if let id { record.id = id }
        record.fromInbox = fromInbox
        if let original {
            record.syntaxLanguage = original.syntaxLanguage
            record.wordWrap = original.wordWrap
            record.showPreview = original.showPreview
            record.color = original.color
        }
        if !attachments.isEmpty {
            record.attachments = String(decoding: try JSONEncoder().encode(attachments), as: UTF8.self)
        }
        if let syntaxLanguage { record.syntaxLanguage = syntaxLanguage }

        let made = try db.dbPool.write { [record] db in
            var record = record
            if let original {
                record.extra = try String.fetchOne(db, sql: "SELECT extra FROM notes WHERE id = ?", arguments: [original.id])
            }
            return try recordNew(record, key: key, in: db)
        }
        return try decrypt(made, key: key)
    }

    // MARK: - Update

    /// Update a decrypted note's content and tags back to the database.
    ///
    /// Attachments stay as they're stored. `note.attachments` holds decrypted
    /// filenames, so writing it back would put them in the clear, and sync would
    /// send them to the server. It can also be older than the stored list.
    /// `addAttachment`, `removeAttachment`, `replaceAttachment` and
    /// `restoreVersion` change them.
    ///
    /// `seen` is what the change was made to, if the caller knows. If a sync has stored something
    /// else since, that goes into history first. A device that has joined a sealed account then
    /// writes only what was changed, by `merge`.
    ///
    /// Throws `noteNotFound` if the note has gone since it was read, or into the bin: a sync does
    /// that before any list has heard of it. `isTyped`: it comes from the editor, which takes nothing
    /// for a note that is locked or archived. If it is by now, this throws `noteReadOnly`. And `merge`
    /// throws `noteUnreadable` if what is stored doesn't open.
    func update(_ note: DecryptedNote, over seen: Seen? = nil, isTyped: Bool = false, key: SymmetricKey) throws {
        let encContent = try CryptoService.encryptText(note.content, key: key)
        let encTags = try CryptoService.encryptStringArray(note.tags, key: key)

        let contentJSON = try CryptoService.serializeEncryptedJSON(encContent)
        let tagsJSON = try CryptoService.serializeEncryptedJSON(encTags)

        try db.dbPool.write { db in
            guard let current = try Row.fetchOne(
                db, sql: "SELECT deleted, locked OR archived AS is_read_only FROM notes WHERE id = ?", arguments: [note.id]
            ), note.deleted || !(current["deleted"] as Bool) else { throw AppStateError.noteNotFound }
            if isTyped, current["is_read_only"] { throw AppStateError.noteReadOnly }
            if let seen, try SyncRepository.isJoined(in: db) {
                return try merge(NoteEditorFields(note: note), over: seen, key: key, in: db)
            }
            try recordChange(
                id: note.id, key: key,
                keepingAs: { stored in
                    if let seen, replacesUnseen(NoteEditorFields(note: note), over: seen, stored, key: key) { return "pre-overwrite" }
                    // First-edit snapshot: at version 0, the original state goes into history
                    // and the note advances to version 1
                    return stored.version == 0 ? "manual-sync" : nil
                }, in: db
            ) { record, isJoined in
                // A date that hasn't changed stays as it's written, which may not be how
                // this client writes one. Not joined, it's written afresh, as always.
                func date(_ date: Date?, stored: String?) -> String? {
                    isJoined && stored.flatMap { Date(iso8601: $0) } == date ? stored : date?.iso8601
                }
                record.content = contentJSON
                record.tags = tagsJSON
                record.pinned = note.pinned
                record.archived = note.archived
                record.archivedAt = date(note.archivedAt, stored: record.archivedAt)
                record.locked = note.locked
                record.lockedAt = date(note.lockedAt, stored: record.lockedAt)
                record.deleted = note.deleted
                record.deletedAt = date(note.deletedAt, stored: record.deletedAt)
                record.syntaxLanguage = note.syntaxLanguage
                record.wordWrap = note.wordWrap
                record.showPreview = note.showPreview
                record.color = note.color
                if record.version == 0 { record.version = 1 }
                if record.showPreview { record.fromInbox = false }
            }
        }
    }

    /// The note as it was when someone began to change it.
    enum Seen: Sendable {
        case fields(NoteEditorFields)
        /// It has been changed since, and there's nothing to tell by what.
        case another
    }

    /// Whether storing `edit` whole puts something else in place of text or settings that its writer
    /// hasn't seen. If the stored note can't be read, it does: Keep Server may still mend it.
    private func replacesUnseen(_ edit: NoteEditorFields, over seen: Seen, _ record: NoteRecord, key: SymmetricKey) -> Bool {
        guard let note = try? decrypt(record, key: key) else { return true }
        let stored = NoteEditorFields(note: note)
        let before: NoteEditorFields? = if case .fields(let fields) = seen { fields } else { nil }
        // The pages of a drawing are saved by themselves, and `edit` has them as they are
        let isDrawing = edit.syntaxLanguage == NoteType.drawing && stored.syntaxLanguage == NoteType.drawing
        func replaces<Value: Equatable>(_ field: KeyPath<NoteEditorFields, Value>) -> Bool {
            edit[keyPath: field] != stored[keyPath: field] && before?[keyPath: field] != stored[keyPath: field]
        }
        let replacesText = !isDrawing && !edit.content.hasSameBytes(as: stored.content)
            && before?.content.hasSameBytes(as: stored.content) != true
        // The preview is this device's own affair
        return replacesText || replaces(\.tags) || replaces(\.syntaxLanguage)
            || replaces(\.wordWrap) || replaces(\.color)
    }

    /// Change a note that was read before `db`'s transaction. A sync may have stored something
    /// newer since. Written over whole, that would be gone, and as the note is on its chain, no
    /// server would call it a conflict. So only the fields that were changed are written, and if
    /// that replaces something that wasn't `seen`, it goes into history first.
    private func merge(_ edit: NoteEditorFields, over seen: Seen, key: SymmetricKey, in db: Database) throws {
        guard let record = try NoteRecord.fetchOne(db, key: edit.noteId) else { return }
        guard let note = try? decrypt(record, key: key) else { throw AppStateError.noteUnreadable }
        let stored = NoteEditorFields(note: note)
        let before: NoteEditorFields? = if case .fields(let fields) = seen { fields } else { nil }
        var (merged, replacesUnseen) = (stored, false)
        func take<Value>(_ field: WritableKeyPath<NoteEditorFields, Value>, _ isSame: (Value, Value) -> Bool) {
            if let before, isSame(edit[keyPath: field], before[keyPath: field]) { return }
            guard !isSame(edit[keyPath: field], stored[keyPath: field]) else { return }
            merged[keyPath: field] = edit[keyPath: field]
            if before.map({ !isSame($0[keyPath: field], stored[keyPath: field]) }) ?? true { replacesUnseen = true }
        }
        take(\.content) { $0.hasSameBytes(as: $1) }
        take(\.tags) { $0.count == $1.count && zip($0, $1).allSatisfy { $0.hasSameBytes(as: $1) } }
        take(\.syntaxLanguage, ==)
        take(\.wordWrap, ==)
        take(\.showPreview, ==)
        take(\.color, ==)

        try recordChange(
            id: edit.noteId, key: key,
            keepingAs: { replacesUnseen ? "pre-overwrite" : $0.version == 0 ? "manual-sync" : nil }, in: db
        ) { note, _ in
            try apply(merged, to: &note, key: key)
            if note.version == 0 { note.version = 1 }
        }
    }

    /// Make `change` to a note that was read before, and say whether it did anything. Once
    /// joined, it's made to the note as it is by now, unless that has gone.
    func update(_ note: DecryptedNote, key: SymmetricKey, _ change: (inout DecryptedNote) -> Bool) throws {
        let current = try db.dbPool.read { db in
            try SyncRepository.isJoined(in: db) ? NoteRecord.fetchOne(db, key: note.id) : nil
        }
        var changed = try current.map { try decrypt($0, key: key) } ?? note
        guard changed.deleted == note.deleted else { throw AppStateError.noteNotFound }
        let seen = changed
        if change(&changed) { try update(changed, over: .fields(NoteEditorFields(note: seen)), key: key) }
    }

    /// Put a version's text, tags, attachments and display settings back on its
    /// note, as an edit like any other. The state being replaced goes into
    /// history first, and all of it happens or none does. The note keeps its own `extra`.
    ///
    /// `fetchedBlobs` holds the files the version needs that weren't on this
    /// device, by `AttachmentRef.data`. They came from the server, so it has them.
    /// `unavailableBlobs` holds those that couldn't be had. Throws if the note as
    /// it is now doesn't list one of them.
    func restoreVersion(
        _ version: NoteVersionRecord, noteId: String, fetchedBlobs: [String: Data], from joining: SealedJoining? = nil,
        unavailableBlobs: Set<String> = [], key: SymmetricKey
    ) throws {
        // Encrypted afresh, so the hash is a new one. The old one is in the
        // note's chain, and the server would take it for a state it has seen.
        let content = try CryptoService.decryptText(CryptoService.parseEncryptedJSON(version.content), key: key)
        let tags = try Self.decryptTags(version.tags, key: key)
        let contentJSON = try CryptoService.serializeEncryptedJSON(CryptoService.encryptText(content, key: key))
        let tagsJSON = try CryptoService.serializeEncryptedJSON(CryptoService.encryptStringArray(tags, key: key))
        let refs = try JSONDecoder().decode([AttachmentRef].self, from: Data(version.attachments.utf8))

        try db.dbPool.write { db in
            let restored = try recordChange(
                id: noteId, key: key, keepingAs: { _ in "pre-restore" }, in: db
            ) { record, _ in
                let listedNow = Set(Self.attachments(in: record).map(\.data))
                if let ref = refs.first(where: { unavailableBlobs.contains($0.data) && !listedNow.contains($0.data) }) {
                    throw AppStateError.versionAttachmentUnavailable(
                        filename: AttachmentFilename.display(stored: ref.filename, key: key)
                    )
                }
                for ref in refs {
                    guard let blob = fetchedBlobs[ref.data] else { continue }
                    try AttachmentRepository.storeFetchedBlob(
                        id: ref.data, mimeType: ref.mimeType, size: ref.size, data: blob, from: joining, in: db
                    )
                }

                record.content = contentJSON
                record.tags = tagsJSON
                record.attachments = version.attachments
                record.syntaxLanguage = version.syntaxLanguage ?? record.syntaxLanguage
                record.wordWrap = version.wordWrap ?? record.wordWrap
                record.showPreview = version.showPreview ?? record.showPreview
                record.color = version.color
                // As `update` does.
                record.version = max(record.version, 1)
                if record.showPreview { record.fromInbox = false }
            }
            // It can have been deleted for good while the files were fetched.
            guard restored != nil else { throw AppStateError.noteNotFound }
        }
    }

    /// Where an edit that has had to wait is now.
    enum LateEdit { case inNote, inHistory, nowhere }

    /// Save an edit that has had to wait, made to the note when its hash was
    /// `baseHash`, or when it was as `base` says if it had none. What it replaces goes
    /// into history. The edit itself goes there instead, dated `heldAt`, if the note has
    /// changed since or could have (there's nothing to tell by), if it can't be read, or if the caller
    /// knows of something newer (`historyOnly`). `.nowhere` if the note isn't here, or is in the bin,
    /// locked or archived, and stays without this edit. So does one that can't be read once this device
    /// has joined, as nobody would find it there, unless Keep Server can still repair that.
    func saveWaitingEdit(
        _ edit: NoteEditorFields, baseHash: String?, base: NoteRecord? = nil, heldAt: String, historyOnly: Bool,
        key: SymmetricKey
    ) throws -> LateEdit {
        try db.dbPool.write { db in
            guard let stored = try NoteRecord.fetchOne(db, key: edit.noteId),
                  historyOnly || !(stored.deleted || stored.locked || stored.archived) else { return .nowhere }
            let isReadable = (try? decrypt(stored, key: key)) != nil
            guard try isReadable || !SyncRepository.isJoined(in: db)
                || ConflictRepository.isWaiting(noteId: edit.noteId, in: db) else { return .nowhere }
            let isUnchanged = if let baseHash = baseHash?.nonEmpty {
                stored.contentHash == baseHash
            } else {
                stored.contentHash?.nonEmpty == nil && base.map {
                    BodyComparison(key: key).difference(from: $0, to: stored) == .none
                } == true
            }
            guard !historyOnly, isUnchanged, isReadable else {
                guard var edited = try editing(stored, with: edit, key: key, in: db) else { return .inNote }
                edited.modifiedAt = heldAt
                try VersionRepository.createVersion(from: edited, reason: "pre-overwrite", key: key, in: db)
                return .inHistory
            }
            try recordChange(id: edit.noteId, key: key, keepingAs: { _ in "pre-overwrite" }, in: db) { note, _ in
                let wasDrawing = note.syntaxLanguage == NoteType.drawing
                let pages = note.content
                try apply(edit, to: &note, key: key)
                // Saved by themselves, so the edit's can be behind: `NoteEditorFields.applied`
                if wasDrawing && edit.syntaxLanguage == NoteType.drawing { note.content = pages }
                // As `update` does.
                note.version = max(note.version, 1)
            }
            return .inNote
        }
    }

    /// `record` as saving `edit` to it would leave it, for its history: it isn't stored.
    /// Nil if this device has joined and the edit alters nothing.
    func editing(
        _ record: NoteRecord, with edit: NoteEditorFields, key: SymmetricKey, in db: Database
    ) throws -> NoteRecord? {
        var edited = record
        try apply(edit, to: &edited, key: key)
        guard try SyncRepository.isJoined(in: db) else {
            try stampEdit(&edited, key: key)
            return edited
        }
        if BodyComparison(key: key).difference(from: record, to: edited) == .none { return nil }
        let item = try record.chainItem(key: key, in: db)
        try edited.revise(to: Chain.extend(item, with: SyncKeys.newToken()), accepted: item.acceptedToken)
        edited.modifiedAt = Date().iso8601
        return edited
    }

    private func apply(_ edit: NoteEditorFields, to record: inout NoteRecord, key: SymmetricKey) throws {
        record.content = try CryptoService.serializeEncryptedJSON(CryptoService.encryptText(edit.content, key: key))
        record.tags = try CryptoService.serializeEncryptedJSON(CryptoService.encryptStringArray(edit.tags, key: key))
        record.syntaxLanguage = edit.syntaxLanguage
        record.wordWrap = edit.wordWrap
        record.showPreview = edit.showPreview
        record.color = edit.color
        if record.showPreview { record.fromInbox = false }
    }

    /// On a device that hasn't joined, mark `record` as edited now: a new content hash,
    /// the old one as its parent and in its chain, and a push pending. Call it after
    /// changing the fields, while the hash, chain and `needsSync` are still the stored
    /// ones. Only `recordChange` and its like do: they know whether the device has joined.
    /// The hash covers the tags as sync sends them, hence the key.
    func stampEdit(_ record: inout NoteRecord, key: SymmetricKey) throws {
        let previousHash = record.contentHash
        let previousChain = record.hashChain.flatMap {
            try? JSONDecoder().decode([String].self, from: Data($0.utf8))
        } ?? []

        // Compute content hash using sync-format tags
        let syncTags = try encryptTagsToSyncFormat(Self.decryptTags(record.tags, key: key), key: key)
        let contentHash = HashChainService.computeContentHash(
            encryptedContent: record.content,
            encryptedTags: syncTags,
            attachmentIds: Self.attachments(in: record).map(\.id).sorted(),
            pinned: record.pinned,
            archived: record.archived,
            locked: record.locked,
            syntaxLanguage: record.syntaxLanguage,
            wordWrap: record.wordWrap,
            showPreview: record.showPreview,
            color: record.color
        )
        // With nothing pending, the hash being replaced is the one the server has.
        let serverHash = record.needsSync ? record.syncHash : previousHash
        let hashChain = HashChainService.updateHashChain(
            currentHash: contentHash, parentChain: previousChain, keeping: serverHash
        )

        record.contentHash = contentHash
        record.parentHash = previousHash
        record.hashChain = String(data: try JSONEncoder().encode(hashChain), encoding: .utf8)
        record.syncHash = serverHash
        record.modifiedAt = Date().iso8601
        record.needsSync = true
    }

    /// Update a raw record, for demo data and tests: this records no change.
    func updateRaw(_ record: NoteRecord) throws {
        try db.dbPool.write { db in
            try record.update(db)
        }
    }

    /// Soft-delete a note. Moves `modified_at` on, like any other change, so a
    /// push in flight can't mark it synced (see `markSynced`).
    func softDelete(id: String, key: SymmetricKey? = nil) throws {
        try softDelete(ids: [id], key: key)
    }

    /// Soft-delete many notes in one transaction.
    func softDelete(ids: [String], key: SymmetricKey? = nil) throws {
        let now = Date().iso8601
        try db.dbPool.write { db in
            try softDelete(ids: ids, at: now, key: key, in: db)
        }
    }

    func softDelete(ids: [String], at now: String, key: SymmetricKey?, in db: Database) throws {
        for id in ids {
            try recordChange(id: id, key: key, unjoined: .bin, at: now, in: db) { note, isJoined in
                if isJoined && note.deleted { return }
                note.deleted = true
                note.deletedAt = now
                note.localDeletedAt = now
            }
        }
    }

    /// Restore a soft-deleted note.
    func restore(id: String, key: SymmetricKey? = nil) throws {
        try recordFlag(id: id, key: key) { note, isJoined in
            if isJoined && !note.deleted { return }
            note.deleted = false
            note.deletedAt = nil
            note.localDeletedAt = nil
        }
    }

    /// Change a flag in a transaction of its own.
    @discardableResult
    private func recordFlag(
        id: String, key: SymmetricKey?, at now: String? = nil, _ change: (inout NoteRecord, _ isJoined: Bool) -> Void
    ) throws -> NoteRecord? {
        try db.dbPool.write { try recordChange(id: id, key: key, unjoined: .flag, at: now, in: $0, change) }
    }

    /// Delete a note, its version history and any attachment nothing else
    /// uses, and queue the deletion so other devices hear about it. One
    /// transaction, so a note can't go without the deletion being recorded.
    func permanentlyDelete(id: String, deletedAt: String = Date().iso8601, key: SymmetricKey? = nil) throws {
        try db.dbPool.write { db in
            try Self.permanentlyDelete(id: id, deletedAt: deletedAt, key: key, in: db)
        }
    }

    /// Joined, the deletion is a state of its own, with a new token on the note's chain.
    private static func permanentlyDelete(id: String, deletedAt: String, key: SymmetricKey?, in db: Database) throws {
        guard let note = try NoteRecord.fetchOne(db, key: id) else { return }
        var deletion = DeletionRecord(kind: NoteRecord.kind, id: id, deletedAt: deletedAt)
        if try SyncRepository.isJoined(in: db) {
            let item = try note.chainItem(key: key, in: db)
            let revision = Chain.extend(item, with: SyncKeys.newToken())
            deletion.token = revision.contentHash
            deletion.chain = try NoteRecord.encoded(revision.hashChain)
            deletion.acceptedToken = item.acceptedToken
        }
        let versions = try String.fetchAll(
            db, sql: "SELECT attachments FROM note_versions WHERE note_id = ?", arguments: [id]
        )

        try db.execute(sql: "DELETE FROM notes WHERE id = ?", arguments: [id])
        try db.execute(sql: "DELETE FROM note_versions WHERE note_id = ?", arguments: [id])
        try deletion.save(db)
        try removeUnreferencedBlobs(listedIn: [note.attachments] + versions, in: db)
    }

    /// Delete the versions of a note that is gone, and any attachment that only they had.
    static func deleteHistory(of id: String, in db: Database) throws {
        let versions = try String.fetchAll(
            db, sql: "DELETE FROM note_versions WHERE note_id = ? RETURNING attachments", arguments: [id]
        )
        if !versions.isEmpty { try removeUnreferencedBlobs(listedIn: versions, in: db) }
    }

    /// Delete the blobs in these attachment lists that nothing refers to any
    /// more. Several notes can share an attachment, and a version of another
    /// note can still need it. Ids are UUIDs, so a substring match is exact.
    private static func removeUnreferencedBlobs(listedIn lists: [String], in db: Database) throws {
        let blobIds = Set(lists.flatMap { json -> [String] in
            let refs = try? JSONDecoder().decode([AttachmentRef].self, from: Data(json.utf8))
            return refs?.map(\.data) ?? []
        })
        for blobId in blobIds {
            try db.execute(sql: """
                DELETE FROM attachments WHERE id = ?1
                    AND NOT EXISTS (SELECT 1 FROM notes WHERE instr(attachments, ?1) > 0)
                    AND NOT EXISTS (SELECT 1 FROM note_versions WHERE instr(attachments, ?1) > 0)
            """, arguments: [blobId])
        }
    }

    /// What became of a note the server listed as permanently deleted.
    enum ServerDeletionResult: Equatable {
        /// It was in use, and has moved to the bin.
        case movedToBin
        /// It was in the bin already, or isn't here.
        case nothingToDo
        /// It has an edit the server hasn't seen, which outranks the deletion.
        case keptLocalEdit
    }

    /// Apply a permanent deletion from the server, which moves the note to the
    /// bin rather than deleting it. Tombstones aren't authenticated, so if a
    /// server deleted everything outright, every device would lose every note.
    /// The bin gives the user time to notice, and restoring a note pushes it
    /// back. The purge deletes it in the end, going by this device's clock.
    /// A note already in the bin, with nothing else unsent, stops waiting to go up.
    func applyServerDeletion(id: String) throws -> ServerDeletionResult {
        let now = Date().iso8601
        return try db.dbPool.write { db in
            guard let row = try Row.fetchOne(
                db,
                sql: "SELECT deleted, needs_sync, content_hash, sync_hash FROM notes WHERE id = ?",
                arguments: [id]
            ) else {
                return .nothingToDo
            }
            let isDeleted: Bool = row["deleted"]
            let needsSync: Bool = row["needs_sync"]
            let contentHash: String? = row["content_hash"]
            let isOnlyBinned = isDeleted && contentHash != nil && contentHash == row["sync_hash"]
            if needsSync && !isOnlyBinned { return .keptLocalEdit }
            if isDeleted {
                try db.execute(sql: """
                    UPDATE notes SET needs_sync = 0, only_binned = 0, lacked_token = NULL, deleted_elsewhere = 1 WHERE id = ?
                """, arguments: [id])
                return .nothingToDo
            }
            try db.execute(sql: """
                UPDATE notes SET deleted = 1, deleted_at = ?, local_deleted_at = ?, deleted_elsewhere = 1 WHERE id = ?
            """, arguments: [now, now, id])
            return .movedToBin
        }
    }

    /// Archive a note.
    /// Returns the time it stored, as reading the note back would give it.
    @discardableResult
    func archive(id: String, key: SymmetricKey? = nil) throws -> Date {
        let now = Date()
        let stored = try recordFlag(id: id, key: key, at: now.iso8601) { Self.archive(&$0, at: now.iso8601, isJoined: $1) }
        return stored?.archivedAt.flatMap { Date(iso8601: $0) } ?? Date(iso8601: now.iso8601) ?? now
    }

    /// Archive many notes in one transaction.
    func archive(ids: [String], key: SymmetricKey? = nil) throws {
        let now = Date().iso8601
        try db.dbPool.write { db in
            for id in ids {
                try recordChange(id: id, key: key, unjoined: .flag, at: now, in: db) {
                    Self.archive(&$0, at: now, isJoined: $1)
                }
            }
        }
    }

    private static func archive(_ note: inout NoteRecord, at now: String, isJoined: Bool) {
        if isJoined && note.archived { return }
        note.archived = true
        note.archivedAt = now
    }

    /// Unarchive a note.
    func unarchive(id: String, key: SymmetricKey? = nil) throws {
        try recordFlag(id: id, key: key) { note, isJoined in
            if isJoined && !note.archived { return }
            note.archived = false
            note.archivedAt = nil
        }
    }

    /// Fetch all archived notes, decrypted.
    func listArchived(key: SymmetricKey) throws -> [DecryptedNote] {
        let records = try db.dbPool.read { db in
            try NoteRecord.filter(Column("archived") == true && Column("deleted") == false)
                .order(Column("archived_at").desc)
                .fetchAll(db)
        }
        return records.compactMap { try? decrypt($0, key: key) }
    }

    /// Toggle lock status.
    func toggleLock(id: String, key: SymmetricKey? = nil) throws {
        let now = Date().iso8601
        try recordFlag(id: id, key: key, at: now) { note, _ in
            note.locked.toggle()
            note.lockedAt = note.locked ? now : nil
        }
    }

    /// Toggle pin status.
    func togglePin(id: String, key: SymmetricKey? = nil) throws {
        try recordFlag(id: id, key: key) { note, _ in note.pinned.toggle() }
    }

    /// Mark note as synced, optionally updating version from server.
    ///
    /// `synced_at`/`version` always update. `needs_sync` is cleared only when
    /// `ifModifiedAt` is nil (unconditional, for legacy callers) or matches the
    /// row's current `modified_at` — i.e. the note hasn't been edited again
    /// since the snapshot that was actually pushed. This stops an edit made
    /// during the push round-trip from being clobbered back to "synced" when
    /// the server never saw it. A conflict over the note is settled either way, as
    /// what was in it is no longer what the server has.
    func markSynced(
        id: String,
        syncedAt: String,
        serverVersion: Int? = nil,
        ifModifiedAt: String? = nil,
        pushedHash: String? = nil
    ) throws {
        try db.dbPool.write { db in
            try ConflictRepository.remove(noteId: id, in: db)
            if let pushedHash {
                try db.execute(sql: "UPDATE notes SET sync_hash = ? WHERE id = ?", arguments: [pushedHash, id])
            }
            if let serverVersion {
                try db.execute(sql: """
                    UPDATE notes SET synced_at = ?, version = ? WHERE id = ?
                """, arguments: [syncedAt, serverVersion, id])
            } else {
                try db.execute(sql: """
                    UPDATE notes SET synced_at = ? WHERE id = ?
                """, arguments: [syncedAt, id])
            }
            if let ifModifiedAt {
                try db.execute(sql: """
                    UPDATE notes SET needs_sync = 0, only_binned = 0, lacked_token = NULL, deleted_elsewhere = 0
                    WHERE id = ? AND modified_at = ?
                """, arguments: [id, ifModifiedAt])
            } else {
                try db.execute(sql: """
                    UPDATE notes SET needs_sync = 0, only_binned = 0, lacked_token = NULL, deleted_elsewhere = 0 WHERE id = ?
                """, arguments: [id])
            }
        }
    }

    /// Whether this device has something of the note that no server has accepted:
    /// it's marked as changed, in a conflict that isn't settled, or was never
    /// accepted at all. Restoring a note, or taking it through an older build,
    /// leaves no `sync_hash`, but `synced_at` then says that a server had it.
    static let isUnsentSQL = """
        (notes.needs_sync = 1
        OR (notes.sync_hash IS NULL AND notes.synced_at IS NULL)
        OR EXISTS (SELECT 1 FROM note_sync_metadata
                   WHERE note_id = notes.id AND conflict_data IS NOT NULL))
        """

    /// Whether that is a change which was made here. What is unsent only because the account lacks it isn't,
    /// unless it's in a conflict. `NoteRecord.isOnlyLacked`
    static let isChangedSQL = """
        (((notes.needs_sync = 1 OR (notes.sync_hash IS NULL AND notes.synced_at IS NULL))
            AND NOT (notes.lacked_token IS NOT NULL AND notes.lacked_token IS notes.content_hash))
        OR EXISTS (SELECT 1 FROM note_sync_metadata
                   WHERE note_id = notes.id AND conflict_data IS NOT NULL))
        """

    static func isChanged(id: String, in db: Database) throws -> Bool {
        try Bool.fetchOne(db, sql: "SELECT \(isChangedSQL) FROM notes WHERE id = ?", arguments: [id]) ?? true
    }

    /// Goes by the note as it's stored now. One that isn't stored is unsent.
    static func isUnsent(id: String, in db: Database) throws -> Bool {
        try Bool.fetchOne(db, sql: "SELECT \(isUnsentSQL) FROM notes WHERE id = ?", arguments: [id]) ?? true
    }

    func isUnsent(_ note: NoteRecord) throws -> Bool {
        try db.dbPool.read { try Self.isUnsent(id: note.id, in: $0) }
    }

    // MARK: - Attachment Management

    /// Add an attachment reference to a note's attachments JSON array. An edit
    /// like any other, so the note's hash moves on (see `recordChange`).
    func addAttachment(noteId: String, ref: AttachmentRef, key: SymmetricKey) throws {
        try db.dbPool.write { db in
            try recordChange(id: noteId, key: key, in: db) { note, _ in
                note.attachments = try Self.encoded(Self.attachments(in: note) + [ref])
            }
        }
    }

    /// Remove an attachment reference from a note's attachments JSON array, and
    /// its blob unless another note or a stored version still needs it. An edit
    /// like any other, so the note's hash moves on (see `recordChange`); if the
    /// note doesn't have the attachment, nothing changes.
    func removeAttachment(noteId: String, attachmentId: String, key: SymmetricKey) throws {
        try db.dbPool.write { db in
            guard let record = try NoteRecord.fetchOne(db, key: noteId) else { return }
            let current = Self.attachments(in: record)
            let removed = current.filter { $0.id == attachmentId }
            guard !removed.isEmpty else { return }
            try recordChange(id: noteId, key: key, in: db) { note, _ in
                note.attachments = try Self.encoded(current.filter { $0.id != attachmentId })
            }
            try Self.removeUnreferencedBlobs(listedIn: [Self.encoded(removed)], in: db)
        }
    }

    private static func encoded(_ attachments: [AttachmentRef]) throws -> String {
        String(decoding: try JSONEncoder().encode(attachments), as: UTF8.self)
    }

    /// The attachment references as stored, with their filenames encrypted.
    private static func attachments(in record: NoteRecord) -> [AttachmentRef] {
        (try? JSONDecoder().decode([AttachmentRef].self, from: Data(record.attachments.utf8))) ?? []
    }

    /// Encrypt any filename older builds stored in plaintext, in notes and in
    /// their version snapshots, and queue those notes for a push so the server's
    /// copy is replaced too (versions go up with their note). Returns how many
    /// notes that was. Does nothing once everything is encrypted, so it can run
    /// on every unlock. `modified_at` is left alone: the note hasn't been edited.
    @discardableResult
    func encryptPlaintextAttachmentFilenames(key: SymmetricKey) throws -> Int {
        try db.dbPool.write { db in
            var noteIds = Set<String>()

            let notes = try Row.fetchAll(db, sql: "SELECT id, attachments FROM notes WHERE attachments != '[]'")
            for row in notes {
                let id: String = row["id"]
                guard let json = try Self.repairedAttachments(row["attachments"], key: key) else { continue }
                try db.execute(sql: "UPDATE notes SET attachments = ? WHERE id = ?", arguments: [json, id])
                noteIds.insert(id)
            }

            let versions = try Row.fetchAll(db, sql: """
                SELECT version_key, note_id, attachments FROM note_versions WHERE attachments != '[]'
            """)
            for row in versions {
                let versionKey: String = row["version_key"]
                guard let json = try Self.repairedAttachments(row["attachments"], key: key) else { continue }
                try db.execute(
                    sql: "UPDATE note_versions SET attachments = ? WHERE version_key = ?",
                    arguments: [json, versionKey]
                )
                noteIds.insert(row["note_id"])
            }

            for id in noteIds {
                try NoteRecord.noteAccepted(id: id, key: key, in: db)
                try db.execute(sql: "UPDATE notes SET needs_sync = 1 WHERE id = ?", arguments: [id])
            }
            return noteIds.count
        }
    }

    /// The JSON to store instead of `json`, or nil if it needs no change.
    private static func repairedAttachments(_ json: String, key: SymmetricKey) throws -> String? {
        guard let refs = try? JSONDecoder().decode([AttachmentRef].self, from: Data(json.utf8)) else { return nil }
        let repaired = try AttachmentFilename.encryptingPlaintext(in: refs, key: key)
        guard repaired.changed else { return nil }
        return String(data: try JSONEncoder().encode(repaired.refs), encoding: .utf8)
    }

    // MARK: - Insert Raw (for sync pull)

    /// Insert or replace a raw record (from server). Ends a conflict over the note.
    func insertOrReplace(_ record: NoteRecord) throws {
        try db.dbPool.write { db in
            try ConflictRepository.remove(noteId: record.id, in: db)
            try record.save(db)
        }
    }

    /// Write the notes `changes` makes of the note as it's stored now, nil if it
    /// isn't here. One transaction, so nothing can change the note in between, and
    /// either all of it is written or none. Joined, files that only the note named go.
    func rewrite(id: String, _ changes: (NoteRecord?, Database) throws -> [NoteRecord]) throws {
        try db.dbPool.write { db in
            let stored = try NoteRecord.fetchOne(db, key: id)
            for record in try changes(stored, db) {
                try record.save(db)
            }
            if let stored, try SyncRepository.isJoined(in: db) {
                try Self.removeUnreferencedBlobs(listedIn: [stored.attachments], in: db)
            }
        }
    }

    /// Write a batch of restored notes in one transaction. A note here that's
    /// at least as new as the backup's copy stays as it is: it holds edits the
    /// backup doesn't, and they'd otherwise be overwritten and synced everywhere.
    /// An older one is replaced, and goes into its history.
    ///
    /// On a device that has never synced they aren't queued: the first sync sends
    /// every note anyway, and a restored note isn't an edit, which would outlast a
    /// deletion made on another device since the backup. Those in `unsent` had an edit
    /// waiting to go up when the backup was made. It still is, if a server had the note
    /// before it: a note that none had may have been sent, and changed, since then.
    ///
    /// Joined to a sealed account, `JoinedRestore` does it, which needs `key`.
    func restore(_ records: [NoteRecord], unsent: Set<String> = [], key: SymmetricKey? = nil) throws -> (restored: Int, keptNewer: Int) {
        try db.dbPool.write { db in
            var restored = 0
            var keptNewer = 0
            if try SyncRepository.isJoined(in: db) {
                let restore = JoinedRestore(key: key, db: db)
                for record in records {
                    if try restore.restore(record, wasUnsent: unsent.contains(record.id)) { restored += 1 } else { keptNewer += 1 }
                }
                return (restored, keptNewer)
            }
            let hasSynced = try Self.hasSynced(db)
            for var record in records {
                let wasUnsent = unsent.contains(record.id) && record.syncedAt != nil
                record.needsSync = hasSynced || wasUnsent
                record.onlyBinned = record.onlyBinned && wasUnsent
                if !record.onlyBinned, !record.isOnlyLacked { record.lackedToken = nil }
                let existing = try NoteRecord.fetchOne(db, key: record.id)
                if let existing, !Date.isLater(record.modifiedAt, than: existing.modifiedAt) {
                    keptNewer += 1
                } else {
                    if let existing { try VersionRepository.keepReplaced(existing, key: key, in: db) }
                    try record.save(db)
                    restored += 1
                }
            }
            return (restored, keptNewer)
        }
    }

    // MARK: - Purge

    /// Permanently delete notes that have been in the recycle bin longer than
    /// the given interval, by this device's clock: a date from the server can't
    /// make a note skip the bin. A note with a change waiting to go up stays, and once
    /// this device has joined, any that no server has accepted as it is.
    /// Returns the number of notes purged.
    ///
    /// The deletion is sent with the time of the note's last change, which is when it was binned
    /// if nothing was changed in it there. So an edit made elsewhere since then still beats it.
    ///
    /// Does nothing while this device joins an account, and the next unlock does it. Version 1 moves no hash as
    /// a note is taken out of the bin, so until the whole pull is here, nobody knows that another device did that.
    @discardableResult
    func purgeOldDeletedNotes(
        olderThan interval: TimeInterval = 30 * 24 * 60 * 60, key: SymmetricKey? = nil
    ) throws -> Int {
        let cutoff = Date().addingTimeInterval(-interval).iso8601
        return try db.dbPool.write { db in
            if try SyncRepository.isComparing(in: db) { return 0 }
            let isUnsent = try SyncRepository.isJoined(in: db) ? Self.isUnsentSQL : "needs_sync = 1"
            let rows = try Row.fetchAll(db, sql: """
                SELECT id, deleted_at, modified_at FROM notes
                WHERE deleted = 1 AND NOT \(isUnsent) AND local_deleted_at IS NOT NULL AND local_deleted_at < ?
            """, arguments: [cutoff])
            for row in rows {
                let deletedAt = Self.lastChange(deletedAt: row["deleted_at"], modifiedAt: row["modified_at"])
                try Self.permanentlyDelete(id: row["id"], deletedAt: deletedAt, key: key, in: db)
            }
            return rows.count
        }
    }

    /// The server takes no deletion from before the note's last change, and compares to the last digit, while a
    /// `Date` here is only good to the millisecond. So it's the next one, as far as this device's clock has got.
    private static func lastChange(deletedAt: String?, modifiedAt: String?) -> String {
        let now = Date()
        guard let last = [deletedAt, modifiedAt].compactMap({ $0.flatMap(Date.init(iso8601:)) }).max() else { return now.iso8601 }
        // And a half, so that it's later whether the text is rounded or cut off
        return min(last.addingTimeInterval(0.0015), now).iso8601
    }

    // MARK: - Private

    /// Encrypt plaintext tags to sync format (each tag JSON-encoded then individually encrypted).
    /// This is needed for content hash computation to match the web client.
    private func encryptTagsToSyncFormat(_ tags: [String], key: SymmetricKey) throws -> [String] {
        try tags.map { tag in
            try CryptoService.encryptTagForSync(tag, key: key)
        }
    }

    /// Decrypt the tags as a record stores them: one blob for the whole list.
    static func decryptTags(_ stored: String, key: SymmetricKey) throws -> [String] {
        let text = try CryptoService.decryptText(CryptoService.parseEncryptedJSON(stored), key: key)
        if text.isEmpty { return [] }
        if text.hasPrefix("[") {
            return (try? JSONDecoder().decode([String].self, from: Data(text.utf8))) ?? []
        }
        // Plain string — single tag or comma-separated
        return text.split(separator: ",")
            .map { String($0).trimmingCharacters(in: .whitespaces) }
            .filter { !$0.isEmpty }
    }

    /// Decrypt a `NoteRecord` to a `DecryptedNote`.
    func decrypt(_ record: NoteRecord, key: SymmetricKey) throws -> DecryptedNote {
        let encContent = try CryptoService.parseEncryptedJSON(record.content)
        let content = try CryptoService.decryptText(encContent, key: key)

        let tags = try Self.decryptTags(record.tags, key: key)

        let rawAttachments: [AttachmentRef]
        if let data = record.attachments.data(using: .utf8) {
            rawAttachments = (try? JSONDecoder().decode([AttachmentRef].self, from: data)) ?? []
        } else {
            rawAttachments = []
        }

        // Decrypt attachment filenames (stored as encrypted JSON strings)
        let attachments = rawAttachments.map { ref -> AttachmentRef in
            var decrypted = ref
            decrypted.filename = AttachmentFilename.display(stored: ref.filename, key: key)
            return decrypted
        }

        let hashChain: [String]
        if let chainStr = record.hashChain, let data = chainStr.data(using: .utf8) {
            hashChain = (try? JSONDecoder().decode([String].self, from: data)) ?? []
        } else {
            hashChain = []
        }

        return DecryptedNote(
            id: record.id,
            createdAt: Date(iso8601: record.createdAt) ?? Date(),
            modifiedAt: Date(iso8601: record.modifiedAt) ?? Date(),
            syncedAt: record.syncedAt.flatMap { Date(iso8601: $0) },
            content: content,
            tags: tags,
            attachments: attachments,
            pinned: record.pinned,
            archived: record.archived,
            archivedAt: record.archivedAt.flatMap { Date(iso8601: $0) },
            locked: record.locked,
            lockedAt: record.lockedAt.flatMap { Date(iso8601: $0) },
            deleted: record.deleted,
            deletedAt: record.deletedAt.flatMap { Date(iso8601: $0) },
            version: record.version,
            wordWrap: record.wordWrap,
            syntaxLanguage: record.syntaxLanguage,
            showPreview: record.showPreview,
            color: record.color,
            contentHash: record.contentHash,
            parentHash: record.parentHash,
            hashChain: hashChain,
            needsSync: record.needsSync,
            decryptedAt: Date()
        )
    }
}
