import CryptoKit
import Foundation

/// Drawings in notes: opening one on the canvas, and what a saved one does to a note.
extension AppState {

    /// How long a vault stays open for a last save, which needs no network. As on the web.
    static let lastSaveLimit: Duration = .seconds(30)
    /// The same with the app in the background, where iOS allows about 30 seconds.
    static let backgroundSaveLimit: Duration = .seconds(25)

    // MARK: - Opening

    /// Whether to offer to edit this attachment. Not one that turned out to be only a picture.
    func offersEditing(_ ref: AttachmentRef) -> Bool {
        DrawingFile.isDrawing(ref) && !notDrawings.contains(ref.id)
    }

    private func canDraw(in note: DecryptedNote?) -> Bool {
        guard let note, openDrawing == nil, !isLocked, !isLocking else { return false }
        return !note.locked && !note.archived
    }

    /// Open an empty canvas. The note gets a drawing once something is drawn and
    /// saved, at `offset` (in UTF-16 units) in its text, or at the end.
    func insertDrawing(in noteId: String, at offset: Int?) {
        guard canDraw(in: displayedNote(id: noteId)) else { return }
        openDrawing = DrawingSession(appState: self, noteId: noteId, attachment: nil, bytes: nil, insertAt: offset)
    }

    /// Open one of a note's drawings. If its file isn't on this device, say so: a
    /// drawing that was never seen can't be saved over.
    func editDrawing(_ attachmentId: String, in noteId: String) async {
        func listed() -> AttachmentRef? {
            guard let note = displayedNote(id: noteId), canDraw(in: note) else { return nil }
            return DrawingFile.attachment(attachmentId, in: note.attachments)
        }
        guard let ref = listed(), offersEditing(ref), let attachmentRepo, let key = keyManager.masterKey else { return }

        let blobId = ref.data
        let file: Result<Data?, any Error> = await Task.detached(priority: .userInitiated) {
            Result {
                try attachmentRepo.getBlob(id: blobId).map {
                    try CryptoService.decrypt(
                        CryptoService.parseEncryptedJSON(String(decoding: $0, as: UTF8.self)), key: key
                    )
                }
            }
        }.value

        // Reading it takes a moment, in which any of this may have changed.
        guard listed() == ref else { return }
        switch file {
        case .success(let bytes?) where bytes.count <= DrawingFile.maxBytesToOpen:
            openDrawing = DrawingSession(
                appState: self, noteId: noteId, attachment: ref, bytes: bytes, insertAt: nil
            )
        case .success(.some):
            notDrawings.insert(ref.id)
            reportError(L.inkOnlyPicture)
        case .success(nil): reportError(L.inkNotSynced)
        case .failure(let error):
            Log.debug("[Drawing] not opened: \(error)")
            reportError(L.attachmentsDecryptFailed)
        }
    }

    // MARK: - Storing

    private func drawingStore() throws -> (notes: NoteRepository, attachments: AttachmentRepository, key: SymmetricKey) {
        guard !isReKeying else { throw AppStateError.vaultBusy }
        guard let noteRepo, let attachmentRepo, let key = keyManager.masterKey else { throw AppStateError.notInitialised }
        return (noteRepo, attachmentRepo, key)
    }

    /// The note as it's stored, which a sync may have changed before any list has heard.
    func storedNote(id: String) throws -> DecryptedNote? {
        let store = try drawingStore()
        return try store.notes.get(id: id, key: store.key)
    }

    /// Add a drawing to a note and to its text, in one write. `text` gets the text and
    /// the attachments as they are then, and the new one, its name in the clear.
    func addDrawing(
        _ png: Data, named filename: String, to noteId: String,
        text: (_ content: String, _ listed: [AttachmentRef], _ new: AttachmentRef) -> String
    ) throws -> (added: AttachmentRef, before: String, after: String) {
        let store = try drawingStore()
        let sealed = try AttachmentRepository.seal(
            png, filename: filename, mimeType: DrawingFile.mimeType, key: store.key
        )
        var added = sealed.ref
        added.filename = filename

        let note = try store.notes.get(id: noteId, key: store.key)
        var (before, after) = ("", "")
        try store.notes.editTextAndAttachments(noteId: noteId, storing: sealed, key: store.key) { content, listed in
            before = content
            after = text(content, listed, added)
            return (after, listed + [sealed.ref])
        }
        textBeforeDrawing[noteId] = note.map(NoteEditorFields.init(note:))
        refreshNoteFromStore(id: noteId)
        return (added, before, after)
    }

    /// Take a drawing out of a note and its text, in one write. History keeps it.
    func removeDrawing(_ attachmentId: String, from noteId: String, text: (_ content: String) -> String) throws {
        let store = try drawingStore()
        let note = try store.notes.get(id: noteId, key: store.key)
        try store.notes.editTextAndAttachments(noteId: noteId, key: store.key) { content, listed in
            (text(content), listed.filter { $0.id != attachmentId })
        }
        attachmentThumbnails.remove(attachmentId)
        textBeforeDrawing[noteId] = note.map(NoteEditorFields.init(note:))
        refreshNoteFromStore(id: noteId)
    }

    /// Make a note that holds only a drawing. It isn't opened: the user is elsewhere.
    func createNote(
        forDrawing png: Data, named filename: String, tags: [String]
    ) throws -> (noteId: String, attachment: AttachmentRef) {
        let store = try drawingStore()
        let ref = try Self.storeEncryptedAttachment(
            png, filename: filename, mimeType: DrawingFile.mimeType, key: store.key, in: store.attachments
        )
        var shown = ref
        shown.filename = filename
        do {
            let note = try store.notes.create(
                content: AttachmentMarkdown.reference(to: shown), tags: tags, attachments: [ref],
                syntaxLanguage: "markdown", key: store.key
            )
            changeLists { notes.insert(note, at: 0) }
            scheduleAutoSync()
            return (note.id, shown)
        } catch {
            try? store.attachments.deleteBlob(id: ref.data)
            throw error
        }
    }
}
