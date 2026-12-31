import CryptoKit
import Foundation
import GRDB

/// The files of a sealed sync. One never changes, so it goes up once, and before the items that
/// name it. They are read, sealed, sent and stored one at a time, as each can take 100 MB.
///
/// A file goes by the id of its `AttachmentRef`, but this device keeps it under `data`.
extension SealedSync {
    /// How often in a row a file can fail. The server may close the connection on one that is too
    /// large before its answer could be read, or fail for this one alone.
    static let maxLostUploads = 3

    private enum FileProblem: Error { case gone, unreadable }

    // MARK: - Sending

    /// Send every file that the server isn't known to have.
    func sendFiles() async throws {
        try await send(try store.read(filesToSend).filter { !$0.isUploaded })
    }

    /// Send the files that the answers to a push have named, whatever was known of them before.
    func sendMissingFiles() async throws {
        let (missing, again) = (missingFiles, toAskAgain)
        (missingFiles, toAskAgain) = ([], [])
        guard !missing.isEmpty else { return }
        let sent = try await send(try store.read(filesToSend).filter { missing.contains($0.id) })
        guard !again.isEmpty, !sent.isSetBack else { return }
        if sent.count > 0 {
            // Those that are pushed again say what else is missing
            hasMoreToPush = true
        } else {
            // It has all that can be had from here. If it names 1,000 files that this device
            // doesn't have, it can lack others that this device does have, and never say so
            var effects = SealedEffects()
            try store.write { db in
                var arrivals = SealedArrivals(items: items, joining: store.joining, now: store.now, db: db, isAnswer: true)
                for sent in again { try arrivals.accepted(sent, isAnother: false) }
                effects = arrivals.effects
            }
            add(effects)
        }
    }

    private typealias File = (id: String, data: String, isUploaded: Bool)

    /// One after another. A file that fails for now is left for the next sync, and what isn't a
    /// file goes in any case. Two in a row, and it isn't the file: the rest is left too. So it is
    /// at once, for this whole sync, if the server asks to be left alone, or if one doesn't fit.
    @discardableResult
    private func send(_ files: [File]) async throws -> (count: Int, isSetBack: Bool) {
        var (count, inARow, isSetBack) = (0, 0, isBusy || isFullForFiles)
        for file in files where !isBusy && !isFullForFiles && !triedFiles.contains(file.id) {
            switch try await send(file.id, storedAs: file.data) {
            case .sent: (count, inARow) = (count + 1, 0)
            case .notTaken:
                inARow = 0
                isSetBack = isSetBack || isFullForFiles
            case .failed(let stop):
                setBack(by: stop)
                (inARow, isSetBack) = (inARow + 1, true)
                if case .busy = stop { isBusy = true }
            }
            if inARow == 2 { break }
        }
        return (count, isSetBack)
    }

    /// The files on this device that belong on the server, because a note or a version there
    /// names them, or is to. A note that waits in a conflict isn't sent, but its versions are, unless
    /// the other side is a deletion.
    private func filesToSend(_ db: Database) throws -> [File] {
        let isHeld = "(deleted_elsewhere = 1 AND NOT \(NoteRepository.isUnsentSQL))"
        let waiting = try String.fetchAll(db, sql: "SELECT note_id FROM note_sync_metadata WHERE conflict_data IS NOT NULL")
        let deleted = try waiting.filter { try ConflictRepository.stored(noteId: $0, key: key, in: db)?.serverDeletedForGoodAt != nil }
        let lists = try String.fetchAll(db, sql: """
            SELECT attachments FROM notes WHERE attachments != '[]' AND NOT \(isHeld)
                AND NOT EXISTS (SELECT 1 FROM note_sync_metadata WHERE note_id = notes.id AND conflict_data IS NOT NULL)
            """) + Row.fetchAll(db, sql: """
            SELECT note_id, attachments FROM note_versions
            WHERE attachments != '[]' AND NOT \(NoteVersionRecord.isDeviceLocalSQL)
                AND note_id IN (SELECT id FROM notes WHERE NOT \(isHeld))
            """).filter { !deleted.contains($0["note_id"]) }.map { $0["attachments"] }
        let uploaded = Dictionary(uniqueKeysWithValues: try Row.fetchAll(db, sql: "SELECT id, uploaded FROM attachments").map {
            ($0["id"] as String, $0["uploaded"] as Int == 1)
        })
        var (known, files) = (Set<String>(), [File]())
        for ref in lists.flatMap(SyncService.decodeAttachments) where known.insert(ref.id).inserted {
            if let isUploaded = uploaded[ref.data] { files.append((ref.id, ref.data, isUploaded)) }
        }
        return files
    }

    private enum Upload {
        case sent
        /// It's held back, gone, or accused.
        case notTaken
        case failed(SealedSyncStop)
    }

    /// Throws what concerns the account or this device.
    private func send(_ id: String, storedAs data: String) async throws -> Upload {
        guard try !store.read({ try store.isHeldBack(kind: HeldBackItem.file, id: id, token: id, in: $0) }) else { return .notTaken }
        triedFiles.insert(id)
        do {
            try await client.putFile(id: id) { [store, items] in
                guard let blob = try store.read({ db in
                    try Data.fetchOne(db, sql: "SELECT data FROM attachments WHERE id = ?", arguments: [data])
                }) else { throw FileProblem.gone }
                do {
                    return try SealedFiles.contents(of: blob, key: items.key)
                } catch {
                    throw FileProblem.unreadable
                }
            }
        } catch FileProblem.gone {
            return .notTaken
        } catch FileProblem.unreadable {
            try hold(id, HeldBackItem.unreadable)
            return .notTaken
        } catch let error as SealedSyncError {
            return try refused(id, error)
        }
        try store.write { db in
            try db.execute(sql: "UPDATE attachments SET uploaded = 1 WHERE id = ?", arguments: [data])
            try SyncRepository.clearSetAside(kind: HeldBackItem.file, id: id, in: db)
            try SyncRepository.clearLostUploads(id: id, in: db)
        }
        try serverHasTakenSome()
        lostUploads.remove(id)
        try requestGotThrough()
        return .sent
    }

    private func refused(_ id: String, _ error: SealedSyncError) throws -> Upload {
        // A refusal is an answer
        switch error {
        case .tooLarge, .badRequest, .storageQuotaExceeded: try requestGotThrough()
        default: break
        }
        switch error {
        case .tooLarge:
            try hold(id, HeldBackItem.tooLarge)
            return .notTaken
        case .notSendable:
            try hold(id, HeldBackItem.unreadable)
            return .notTaken
        case .badRequest:
            try store.write { try SyncRepository.clearLostUploads(id: id, in: $0) }
            accuse([HeldBackItem(
                kind: HeldBackItem.file, id: id, token: id, reason: HeldBackItem.badRequest, heldAt: store.now
            )])
            if hasServerTakenAny { try serverHasTakenSome() }
            return .notTaken
        case .storageQuotaExceeded:
            // The deletions have gone already. What is no file is small, and may still fit
            try hold(id, HeldBackItem.overQuota)
            isFullForFiles = true
            return .notTaken
        case .busy(let wait):
            // It asks to be left alone, whatever is sent
            return .failed(.busy(retryAfter: wait))
        default:
            guard let stop = SealedSyncStop(error), stop.isPassing else { throw error }
            lostUploads.insert(id)
            return .failed(stop)
        }
    }

    func hold(_ id: String, _ reason: String) throws {
        try store.write { db in
            try SyncRepository.recordHeldBack(
                kind: HeldBackItem.file, id: id, token: id, reason: reason, heldAt: store.now, in: db
            )
            try SyncRepository.clearLostUploads(id: id, in: db)
        }
    }

    /// The server lacks files that it may have been known to have.
    func noteMissing(_ ids: [String], namedBy sent: [SealedPushQueue.Sent], in db: Database) throws {
        for id in ids {
            let data = sent.lazy.compactMap { $0.files[id] }.first ?? id
            try db.execute(sql: "UPDATE attachments SET uploaded = 0 WHERE id = ?", arguments: [data])
        }
    }

    // MARK: - Removing

    /// Remove the files that nothing names any more: another device took one out of its note, or a
    /// conflict over it has ended. Only once everything has been pulled, as what comes last can name
    /// one, and only those that the server is known to have: if one is named again, it's fetched.
    func removeUnnamedFiles() throws {
        guard try !store.read(unnamedFiles).isEmpty else { return }
        try store.write { db in
            for id in try unnamedFiles(db) { try db.execute(sql: "DELETE FROM attachments WHERE id = ?", arguments: [id]) }
        }
    }

    /// None, if anything can't be read that may name one.
    private func unnamedFiles(_ db: Database) throws -> Set<String> {
        var files = Set(try String.fetchAll(db, sql: "SELECT id FROM attachments WHERE uploaded = 1"))
        guard !files.isEmpty else { return [] }
        for list in try String.fetchAll(db, sql: """
            SELECT attachments FROM notes WHERE attachments != '[]' UNION ALL
            SELECT attachments FROM note_versions WHERE attachments != '[]'
            """) {
            guard let refs = try? JSONDecoder().decode([AttachmentRef].self, from: Data(list.utf8)) else { return [] }
            for ref in refs { files.remove(ref.data) }
        }
        for noteId in try String.fetchAll(db, sql: "SELECT note_id FROM note_sync_metadata WHERE conflict_data IS NOT NULL") {
            guard let conflict = try ConflictRepository.stored(noteId: noteId, key: key, in: db) else { return [] }
            for ref in conflict.serverAttachments + conflict.localAttachments { files.remove(ref.data) }
        }
        return files
    }

    // MARK: - Fetching

    /// Fetch the files that notes name and this device lacks. What nobody has is only told. One that
    /// can't be fetched for now doesn't keep the others away, but after two in a row the rest waits.
    func fetchFiles() async throws {
        var (lacking, inARow) = ([String: [String]](), 0)
        let failedBefore = absentFiles.failed.withLock { $0 }
        let named = try store.read(lackingFiles)
        for (ref, noteIds) in named.filter({ !failedBefore.contains($0.ref.id) }) + named.filter({ failedBefore.contains($0.ref.id) }) {
            var isAbsent = absentFiles.contains(ref.id, in: store.joining)
            if !isAbsent, inARow < 2, !failedFetches.contains(ref.id) {
                do {
                    isAbsent = try await !fetch(ref, for: noteIds)
                    inARow = 0
                    absentFiles.failed.withLock { _ = $0.remove(ref.id) }
                } catch {
                    guard let stop = SealedSyncStop(error), stop.isPassing else { throw error }
                    if case .busy = stop {
                        // Twice is enough
                        if isBusy { throw error }
                        (isBusy, inARow) = (true, 2)
                    }
                    setBack(by: stop)
                    inARow += 1
                    failedFetches.insert(ref.id)
                    absentFiles.failed.withLock { _ = $0.insert(ref.id) }
                }
            }
            if isAbsent { noteIds.forEach { lacking[$0, default: []].append(ref.id) } }
        }
        outcome.lackingFiles = lacking
    }

    private func lackingFiles(_ db: Database) throws -> [(ref: AttachmentRef, noteIds: [String])] {
        let held = Set(try String.fetchAll(db, sql: "SELECT id FROM attachments"))
        var (order, named) = ([String](), [String: (ref: AttachmentRef, noteIds: [String])]())
        func add(_ refs: [AttachmentRef], of noteId: String) {
            for ref in refs where !held.contains(ref.data) {
                if named[ref.id] == nil { order.append(ref.id) }
                named[ref.id, default: (ref, [])].noteIds.append(noteId)
            }
        }
        for row in try Row.fetchAll(db, sql: "SELECT id, attachments FROM notes WHERE attachments != '[]' ORDER BY rowid") {
            add(SyncService.decodeAttachments(row["attachments"]), of: row["id"])
        }
        // The user may keep the other side of a conflict
        for noteId in try String.fetchAll(db, sql: "SELECT note_id FROM note_sync_metadata WHERE conflict_data IS NOT NULL") {
            let conflict = try ConflictRepository.stored(noteId: noteId, key: key, in: db)
            add(conflict?.serverAttachments ?? [], of: noteId)
        }
        return order.compactMap { named[$0] }
    }

    /// Returns whether it's here now.
    private func fetch(_ ref: AttachmentRef, for noteIds: [String]) async throws -> Bool {
        let file: Data
        do {
            file = try await client.file(id: ref.id)
        } catch SealedSyncError.notFound, SealedSyncError.notSendable {
            absentFiles.insert(ref.id, in: store.joining)
            return false
        } catch SealedSyncError.unverifiedFile {
            // Or it would be fetched again and again
            absentFiles.insert(ref.id, in: store.joining)
            try store.write { try record(ItemKey(kind: HeldBackItem.file, id: ref.id), rev: "", .sealed, in: $0) }
            return false
        }
        try requestGotThrough()
        let blob = try SealedFiles.blob(of: file, key: key)
        try store.write { db in
            // The user may have removed it meanwhile
            let isNamed = try Bool.fetchOne(db, sql: """
                SELECT EXISTS (SELECT 1 FROM notes WHERE instr(attachments, ?1) > 0)
                    OR EXISTS (SELECT 1 FROM note_versions WHERE instr(attachments, ?1) > 0)
                """, arguments: [ref.id]) == true
            // Only a conflict's list has to be opened to be read
            guard try isNamed || lackingFiles(db).contains(where: { $0.ref.id == ref.id }) else { return }
            try AttachmentRepository.storeBlob(
                id: ref.data, mimeType: ref.mimeType, size: file.count, data: blob, uploaded: true, in: db
            )
            try SyncRepository.clearSetAside(kind: HeldBackItem.file, id: ref.id, in: db)
        }
        var effects = SealedEffects()
        effects.changes.updatedIds = Set(noteIds)
        add(effects)
        return true
    }
}

extension HeldBackItem {
    /// The kind of a file, which is no item.
    static let file = "file"
}
