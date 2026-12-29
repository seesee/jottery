import CryptoKit
import Foundation

/// The drawing that was stored last in a text note, decrypted, for a preview to show
/// without reading it back. Previews hold on to this and never to the bytes, so that a
/// lock takes them from everywhere.
@MainActor
final class LastDrawing {
    private var held: (id: String, png: Data)?

    func png(of id: String) -> Data? { held?.id == id ? held?.png : nil }

    func hold(_ png: Data, id: String) { held = (id, png) }

    /// Let go of it, or only if it's this one.
    func clear(id: String? = nil) {
        if id == nil || held?.id == id { held = nil }
    }
}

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
        guard let ref = listed(), offersEditing(ref) else { return }

        let file = await readDrawing(ref)
        // Reading it takes a moment, in which any of this may have changed.
        guard listed() == ref else { return }
        switch file {
        case .success(let bytes):
            openDrawing = DrawingSession(
                appState: self, noteId: noteId, attachment: ref, bytes: bytes, insertAt: nil
            )
        case .failure(let problem): reportError(problem.message)
        }
    }

    /// Why a drawing's file can't go on the canvas.
    enum UnreadableDrawing: Error {
        case notHere, tooLong, failed

        var message: String {
            switch self {
            case .notHere: L.inkNotSynced
            case .tooLong: L.inkOnlyPicture
            case .failed: L.attachmentsDecryptFailed
            }
        }
    }

    /// Read a drawing's file off the main actor. One that is too long to be a drawing is
    /// remembered as none.
    func readDrawing(_ ref: AttachmentRef) async -> Result<Data, UnreadableDrawing> {
        guard let attachmentRepo, let key = keyManager.masterKey else { return .failure(.failed) }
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
        switch file {
        case .success(let bytes?) where bytes.count <= DrawingFile.maxBytesToOpen: return .success(bytes)
        case .success(.some):
            notDrawings.insert(ref.id)
            return .failure(.tooLong)
        case .success(nil): return .failure(.notHere)
        case .failure(let error):
            Log.debug("[Drawing] not read: \(error)")
            return .failure(.failed)
        }
    }

    // MARK: - Drawing notes

    /// The pages of a note, the same ones for as long as the vault is open: a page that
    /// has only a name so far is nowhere else.
    func drawingPages(ofNote id: String) -> DrawingPages {
        if let pages = drawingPages[id] { return pages }
        let pages = DrawingPages(appState: self, noteId: id)
        drawingPages[id] = pages
        return pages
    }

    /// Open a page of a Drawing note on the canvas, or say why not.
    func draw(on pageId: String, of pages: DrawingPages) async {
        guard canDraw(in: displayedNote(id: pages.noteId)) else { return }
        pages.saveName()
        pages.refresh()
        func page() -> DrawingPages.Page? {
            pages.index(of: pageId).map { pages.pages[$0] }
        }
        guard let asked = page() else { return }
        if let problem = asked.status.message {
            reportError(problem)
            return
        }

        var bytes: Data?
        if let ref = pages.attachment(of: asked) {
            switch await readDrawing(ref) {
            case .success(let read): bytes = read
            case .failure(let problem):
                pages.refresh()
                reportError(problem.message)
                return
            }
        }
        // Reading it takes a moment, in which any of this may have changed.
        guard canDraw(in: displayedNote(id: pages.noteId)), let index = pages.index(of: pageId),
              pages.pages[index].attachmentId == asked.attachmentId,
              let target = pages.target(for: index) else { return }
        openDrawing = DrawingSession(appState: self, pages: pages, target: target, bytes: bytes)
    }

    /// Those of these files that are on this device.
    func heldFiles(among ids: [String]) -> Set<String> {
        guard let attachmentRepo else { return [] }
        do {
            return try attachmentRepo.heldBlobs(among: ids)
        } catch {
            Log.debug("[Drawing] couldn't look for files: \(error)")
            return []
        }
    }

    /// Change the text and files of a Drawing note in one write. History keeps it as it was.
    func editDrawingNote(
        _ noteId: String,
        _ change: (_ content: String, _ listed: [AttachmentRef]) -> (content: String, attachments: [AttachmentRef])
    ) throws {
        let store = try drawingStore()
        try store.notes.editTextAndAttachments(noteId: noteId, key: store.key, change)
        refreshNoteFromStore(id: noteId)
    }

    /// Make a Drawing note and open it. One that is still blank will do.
    func createDrawingNote() throws -> DecryptedNote? {
        guard !isReKeying else { throw AppStateError.vaultBusy }
        func isBlank(_ note: DecryptedNote) -> Bool {
            note.syntaxLanguage == NoteType.drawing && !note.deleted && !note.locked && !note.archived
                && note.tags.isEmpty && note.attachments.isEmpty && note.content.allSatisfy(\.isWhitespace)
                && drawingPages[note.id]?.hasUnsavedName != true
        }
        for listed in notes where isBlank(listed) && pendingEditorNote?.id != listed.id {
            // As it is now, which the list may not have heard of
            guard let note = try storedNote(id: listed.id), isBlank(note) else { continue }
            selectedNoteId = note.id
            return note
        }
        return try createNote(syntaxLanguage: NoteType.drawing)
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
        primePictures(of: added, png: png, in: noteId)
        refreshNoteFromStore(id: noteId)
        return (added, before, after)
    }

    /// Have the pictures of a drawing made from the file that was just stored. The user is
    /// about to look at them, and reading it back can take a while with a sync under way.
    /// Called before the note is shown with the new attachment.
    func primePictures(of new: AttachmentRef, png: Data, in noteId: String) {
        if displayedNote(id: noteId)?.syntaxLanguage == NoteType.drawing {
            pageThumbnails.prime(new, with: png)
        } else {
            attachmentThumbnails.prime(new, with: png)
            lastDrawing.hold(png, id: new.id)
        }
    }

    /// Wait until the pictures of what was just stored are ready to be shown.
    func finishPictures() async {
        await pageThumbnails.finishPriming()
        await attachmentThumbnails.finishPriming()
    }

    /// Take a drawing out of a note and its text, in one write. History keeps it.
    func removeDrawing(_ attachmentId: String, from noteId: String, text: (_ content: String) -> String) throws {
        let store = try drawingStore()
        let note = try store.notes.get(id: noteId, key: store.key)
        try store.notes.editTextAndAttachments(noteId: noteId, key: store.key) { content, listed in
            (text(content), listed.filter { $0.id != attachmentId })
        }
        attachmentThumbnails.remove(attachmentId)
        lastDrawing.clear(id: attachmentId)
        textBeforeDrawing[noteId] = note.map(NoteEditorFields.init(note:))
        refreshNoteFromStore(id: noteId)
    }

    /// Make a note that holds only a drawing. It isn't opened: the user is elsewhere.
    func createNote(
        forDrawing png: Data, named filename: String, tags: [String], type: String,
        text: (_ new: AttachmentRef) -> String
    ) throws -> (noteId: String, attachment: AttachmentRef) {
        let store = try drawingStore()
        let ref = try Self.storeEncryptedAttachment(
            png, filename: filename, mimeType: DrawingFile.mimeType, key: store.key, in: store.attachments
        )
        var shown = ref
        shown.filename = filename
        do {
            let note = try store.notes.create(
                content: text(shown), tags: tags, attachments: [ref], syntaxLanguage: type, key: store.key
            )
            changeLists { notes.insert(note, at: 0) }
            primePictures(of: shown, png: png, in: note.id)
            scheduleAutoSync()
            return (note.id, shown)
        } catch {
            try? store.attachments.deleteBlob(id: ref.data)
            throw error
        }
    }
}
