import Foundation

/// How a batch of attachments went.
struct AttachmentBatchResult {
    /// What went in, in the order it came, with names in the clear.
    var added: [AttachmentRef] = []
    var tooLarge: [String] = []
    var empty: [String] = []
    var failedCount = 0

    /// What to tell the user about whatever didn't go in.
    var problem: String? {
        if tooLarge.count > 1 { return L.attachmentsTooLargeCount(tooLarge.count) }
        if let filename = tooLarge.first { return L.attachmentsTooLarge(filename) }
        if failedCount > 0 { return L.errorCouldntAddAttachment }
        if let filename = empty.first { return L.attachmentsEmptyFile(filename) }
        return nil
    }
}

extension AppState {

    /// Another device deleted the note that is typed in, or locked or archived it, or what is stored of it
    /// can't be read. The bin has it as it was, or it stays as it is. What was typed before anybody could
    /// see that goes into a new note, with its tags and files. The user is told, and goes on there. `base`
    /// is what the edit was made to, if that's known: one that only changes a setting has no text to lose,
    /// and is saved in the old note if that is still in use. `held` is the note as the edit has it, for one
    /// that can't be read and that no list has either.
    func saveEditInNewNote(
        _ edit: NoteEditorFields, over base: NoteEditorFields? = nil, held: DecryptedNote? = nil
    ) throws {
        guard !isReKeying else { throw AppStateError.vaultBusy }
        guard let noteRepo, let attachmentRepo, let key = keyManager.masterKey else { throw AppStateError.notInitialised }
        if let made = editInNewNote, made.edit.noteId == edit.noteId, let note = displayedNote(id: made.id) {
            if edit == made.edit { return }
            var more = edit
            more.content = NoteCombining.content(edit.content, followingCopies: made.newFileIds)
            return try saveNote(more.applied(to: note))
        }
        let stored = try? noteRepo.get(id: edit.noteId, key: key)
        let isReadOnly = stored.map { !$0.deleted && ($0.locked || $0.archived) } ?? false
        if let stored, !stored.deleted, !isReadOnly {
            // It's only the list that lacks it
            try noteRepo.update(edit.applied(to: stored), over: .another, key: key)
            return refreshNoteFromStore(id: edit.noteId)
        }

        // The list can still have what can't be read any more
        let isDamaged = try stored == nil && noteRepo.getRaw(id: edit.noteId) != nil
        let known = isDamaged ? displayedNote(id: edit.noteId) ?? held : stored
        let edited = known.map(edit.applied)
        let content = edited?.content ?? edit.content
        func hasNothing(over other: NoteEditorFields) -> Bool {
            // The pages of a drawing are saved by themselves
            let isDrawing = edit.syntaxLanguage == NoteType.drawing && other.syntaxLanguage == NoteType.drawing
            return (isDrawing || other.content.hasSameBytes(as: edit.content)) && other.tags == edit.tags
        }
        if let base, hasNothing(over: base) {
            guard let stored, isReadOnly else { return }
            let changed = edit.settings(over: base, on: stored)
            guard NoteEditorFields(note: changed) != NoteEditorFields(note: stored) else { return }
            try noteRepo.update(changed, over: .fields(NoteEditorFields(note: stored)), key: key)
            return refreshNoteFromStore(id: edit.noteId)
        }
        if let stored, hasNothing(over: NoteEditorFields(note: stored)) { return }
        let before = base ?? known.map { NoteEditorFields(note: $0) }
        guard !content.allSatisfy(\.isWhitespace) || !edit.tags.isEmpty && edit.tags != before?.tags else { return }

        var newFileIds: [String: String] = [:]
        func make(_ attachments: [AttachmentRef], _ newIds: [String: String]) throws -> DecryptedNote {
            newFileIds = newIds
            return try noteRepo.create(
                content: NoteCombining.content(content, followingCopies: newIds), tags: edit.tags, copying: edited,
                attachments: attachments, syntaxLanguage: edit.syntaxLanguage, key: key
            )
        }
        let note = try known.map { try Self.withCopiedFiles(of: $0, in: attachmentRepo, key: key, make: make) } ?? make([], [:])
        goOn(in: note, after: edit, newFileIds: newFileIds, because: isDamaged ? .damaged : isReadOnly ? .readOnly : .deleted)
    }

    /// What was typed in one note has gone into a new one.
    private func goOn(
        in note: DecryptedNote, after edit: NoteEditorFields, newFileIds: [String: String], because reason: NewNoteReason
    ) {
        editInNewNote = (edit, note.id, newFileIds)
        changeLists { notes.insert(note, at: 0) }
        if selectedNoteId == edit.noteId { selectedNoteId = note.id }
        reportNewNote(insteadOf: edit.noteId, because: reason)
        scheduleAutoSync()
    }

    /// Why what was typed in a note is in a new one.
    enum NewNoteReason { case deleted, readOnly, damaged }

    func reportNewNote(insteadOf id: String, because reason: NewNoteReason) {
        // An import or a restore here did that, and no other device
        guard reason != .damaged, !replacedHere.contains(id) else { return reportWhenSeen(L.editorCannotChangeSavedAsNew) }
        reportWhenSeen(reason == .readOnly ? L.editorReadOnlySavedAsNew : L.editorDeletedSavedAsNew)
    }

    /// Run an import or a restore, and remember which notes it left as ones that can't be typed in.
    func replacingNotes<Result>(_ replace: () async throws -> Result) async throws -> Result {
        guard let noteRepo else { throw AppStateError.notInitialised }
        let before = try noteRepo.editableIds()
        replacedHere.formUnion(before)
        defer { replacedHere.subtract((try? noteRepo.editableIds()) ?? before) }
        return try await replace()
    }

    /// The same for the name of a drawing's page. `text` puts it into the note's text, with `page` if that
    /// was only on the screen so far. `known` is the note as it was last read, for one that's gone for
    /// good. Returns the new note's id, and the new id of each of its files.
    func savePageNameInNewNote(
        of known: DecryptedNote, adding page: (png: Data, filename: String)?,
        text: (_ content: String, _ page: AttachmentRef?) -> String
    ) throws -> (noteId: String, newFileIds: [String: String], page: AttachmentRef?) {
        guard !isReKeying else { throw AppStateError.vaultBusy }
        guard let noteRepo, let attachmentRepo, let key = keyManager.masterKey else { throw AppStateError.notInitialised }
        let stored = try noteRepo.get(id: known.id, key: key)
        let note = stored ?? known
        var (newFileIds, added): ([String: String], AttachmentRef?) = ([:], nil)
        let made = try Self.withCopiedFiles(of: note, in: attachmentRepo, key: key) { attachments, newIds in
            newFileIds = newIds
            added = try page.map {
                try Self.storeEncryptedAttachment(
                    $0.png, filename: $0.filename, mimeType: DrawingFile.mimeType, key: key, in: attachmentRepo
                )
            }
            do {
                return try noteRepo.create(
                    content: NoteCombining.content(text(note.content, added), followingCopies: newIds), tags: note.tags,
                    copying: note, attachments: attachments + (added.map { [$0] } ?? []), key: key
                )
            } catch {
                if let added { try? attachmentRepo.deleteBlob(id: added.data) }
                throw error
            }
        }
        goOn(in: made, after: NoteEditorFields(note: note), newFileIds: newFileIds, because: stored?.deleted == false ? .readOnly : .deleted)
        return (made.id, newFileIds, added)
    }

    /// Add what was picked, pasted or dropped. One that can't go in doesn't stop
    /// the rest, and any copy made on the way in is gone when this returns.
    ///
    /// The 10 MB limit is here and not in `addAttachment`, which also finishes
    /// what the share extension staged: refusing that there would leave it staged
    /// for good, with no way to tell anyone.
    func addAttachments(_ incoming: [IncomingAttachment], to noteId: String) async -> AttachmentBatchResult {
        var result = AttachmentBatchResult()
        for item in incoming {
            defer { item.discard() }
            do {
                let data = try await Task.detached(priority: .userInitiated) { try item.read() }.value
                // Looked up after the read: the note may have been locked meanwhile.
                guard let note = displayedNote(id: noteId), !note.locked, !note.archived,
                      let added = try await addAttachmentOffMain(
                        to: noteId,
                        data: data,
                        filename: item.filename,
                        mimeType: item.mimeType
                      ) else {
                    result.failedCount += 1
                    continue
                }
                result.added.append(added)
            } catch AttachmentImportError.tooLarge {
                result.tooLarge.append(item.filename)
            } catch AttachmentImportError.empty {
                result.empty.append(item.filename)
            } catch {
                result.failedCount += 1
            }
        }
        return result
    }
}
