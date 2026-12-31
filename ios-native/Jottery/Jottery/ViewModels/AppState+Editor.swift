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

    /// Another device deleted the note that is typed in. The bin has it as it was, and what was
    /// typed since goes into a new note, with its tags and files. The user is told, and goes on there.
    func saveEditToGoneNote(_ edit: NoteEditorFields) throws {
        guard !isReKeying else { throw AppStateError.vaultBusy }
        guard let noteRepo, let attachmentRepo, let key = keyManager.masterKey else { throw AppStateError.notInitialised }
        if let made = editInNewNote, made.edit.noteId == edit.noteId, let note = displayedNote(id: made.id) {
            if edit == made.edit { return }
            var more = edit
            more.content = NoteCombining.content(edit.content, followingCopies: made.newFileIds)
            return try saveNote(more.applied(to: note))
        }
        let stored = try? noteRepo.get(id: edit.noteId, key: key)
        if let stored, !stored.deleted {
            // It's only the list that lacks it
            try noteRepo.update(edit.applied(to: stored), over: .another, key: key)
            return refreshNoteFromStore(id: edit.noteId)
        }

        let edited = stored.map(edit.applied)
        let content = edited?.content ?? edit.content
        guard !content.allSatisfy(\.isWhitespace) else { return }
        if let stored, stored.content.hasSameBytes(as: content), stored.tags == edit.tags { return }

        let files = try stored.map { try Self.copyFiles(of: $0, in: attachmentRepo, key: key) }
        let note = try noteRepo.create(
            content: NoteCombining.content(content, followingCopies: files?.newIds ?? [:]), tags: edit.tags, copying: edited,
            attachments: files?.attachments ?? [], syntaxLanguage: edit.syntaxLanguage, key: key
        )
        editInNewNote = (edit, note.id, files?.newIds ?? [:])
        changeLists { notes.insert(note, at: 0) }
        if selectedNoteId == edit.noteId { selectedNoteId = note.id }
        reportWhenSeen(L.editorDeletedSavedAsNew)
        scheduleAutoSync()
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
