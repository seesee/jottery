import Foundation

/// Where a drawing went: into its own place, beside the one that has taken that, or
/// into a note made for it, as its own can't be changed any more.
enum SavedAs: Equatable {
    case same
    case separate
    case newNote(String)
}

/// A drawing on the canvas, and where it is saved. Whatever became of its note or of
/// the attachment it was opened from, what was drawn is kept somewhere. The web's
/// `OpenDrawing` (`src/lib/utils/drawingFlow.ts`).
@MainActor
final class OpenDrawing {

    enum Failure: Error {
        /// What was typed in the note couldn't be saved, so neither can the drawing be.
        case textNotSaved
    }

    /// What differs for a page of a Drawing note, which isn't an image somewhere in a text.
    struct PageRules {
        /// The attachments that the page was found among.
        let listed: [AttachmentRef]
        /// The note is this now: before it's changed, and after.
        let follow: (DecryptedNote) -> Void
        /// Have the text name this attachment as the note lists it.
        let nameAsListed: (_ attachmentId: String) throws -> Void
        /// The text with the page added. `beside` is the page it had been opened from,
        /// or what has taken that one's place.
        let insert: (_ content: String, _ attachmentId: String, _ beside: String?) -> String
        /// What it's called in a note of its own.
        let label: () -> String
        /// The new note that has the page already, as its name couldn't be saved in this one, and what it
        /// is there.
        let elsewhere: () -> (noteId: String, attachment: AttachmentRef)?
        /// The page is in that note now, as this.
        let isElsewhere: (_ noteId: String, _ attachmentId: String) -> Void
    }

    /// How often to look at a note again that keeps changing.
    private static let attempts = 5

    /// What it was saved as last, or opened from. Nil for a new one.
    private(set) var attachment: AttachmentRef?
    private let appState: AppState
    private let now: () -> Date
    private var noteId: String
    /// The note as it was when the canvas opened, or after the last save.
    private var listed: [AttachmentRef]
    private let openedText: String
    private let openedTags: [String]
    /// Where the cursor was, in UTF-16 units of `openedText`.
    private let insertAt: Int?
    private let page: PageRules?
    /// Whether its note is one made for it, and not the one it was opened in.
    private(set) var isElsewhere = false
    /// If the note got it from here, and not only another in its place: the text
    /// before and after.
    private var added: (before: String, after: String, id: String)?

    init(
        appState: AppState, noteId: String, opened: AttachmentRef?, insertAt: Int?,
        now: @escaping () -> Date = Date.init, page: PageRules? = nil
    ) {
        self.appState = appState
        self.noteId = noteId
        self.insertAt = insertAt
        self.now = now
        self.page = page
        attachment = opened
        // What is typed but not yet saved is what the user sees.
        let note = appState.displayedNote(id: noteId)
        let typed = appState.pendingEditorNote.flatMap { $0.id == noteId ? $0 : nil }
        listed = page?.listed ?? note?.attachments ?? []
        openedText = (typed ?? note)?.content ?? ""
        openedTags = (typed ?? note)?.tags ?? []
    }

    // MARK: - Saving

    /// Store a file the page made. If this throws, nothing was changed but that
    /// unsaved text may have been saved.
    func save(_ png: Data) throws -> SavedAs {
        try DrawingFile.check(png)
        return try whileTheNoteChanges { try trySave(png) }
    }

    /// The note can change between a look at it and the write, as a sync writes
    /// from elsewhere. Then it's worth looking again.
    private func whileTheNoteChanges<T>(_ attempt: () throws -> T) throws -> T {
        for _ in 1..<Self.attempts {
            do { return try attempt() } catch is NoteRepository.ReplaceAttachmentError {}
        }
        return try attempt()
    }

    private func trySave(_ png: Data) throws -> SavedAs {
        guard let note = try currentNote(), !note.deleted, !note.locked, !note.archived else {
            return try saveInNewNote(png)
        }
        if !isElsewhere { page?.follow(note) }
        if let current = stillListed(in: note) {
            if !isElsewhere { try page?.nameAsListed(current.id) }
            attachment = try appState.replaceAttachment(
                in: noteId, attachmentId: current.id, data: png, filename: current.filename,
                mimeType: DrawingFile.mimeType
            )
            settle()
            return .same
        }

        let replaced = attachment
        let result = try appState.addDrawing(png, named: newName(), to: noteId) { content, nowListed, new in
            if let page {
                let successor = replaced.flatMap {
                    DrawingText.successor(of: $0.id, listedIn: listed, now: nowListed, content: content)
                }
                return page.insert(content, new.id, (successor ?? replaced)?.id)
            }
            let markdown = AttachmentMarkdown.reference(to: new)
            guard let replaced else {
                return DrawingText.inserting(markdown, at: insertAt, of: openedText, in: content)
            }
            let successor = DrawingText.successor(of: replaced.id, listedIn: listed, now: nowListed, content: content)
            return DrawingText.inserting(markdown, below: (successor ?? replaced).id, in: content)
        }
        added = (result.before, result.after, result.added.id)
        attachment = result.added
        settle()
        return replaced == nil ? .same : .separate
    }

    private func saveInNewNote(_ png: Data) throws -> SavedAs {
        if let there = page?.elsewhere() {
            (noteId, attachment, isElsewhere) = (there.noteId, there.attachment, true)
            return try trySave(png)
        }
        let tags = try appState.storedNote(id: noteId)?.tags ?? openedTags
        let made = try appState.createNote(
            forDrawing: png, named: newName(), tags: tags,
            type: page == nil ? NoteType.fallback : NoteType.drawing
        ) { new in
            page.map { DrawingNoteText.pageLine(label: $0.label(), attachmentId: new.id) }
                ?? AttachmentMarkdown.reference(to: new)
        }
        noteId = made.noteId
        isElsewhere = true
        added = ("", AttachmentMarkdown.reference(to: made.attachment), made.attachment.id)
        attachment = made.attachment
        settle()
        return .newNote(made.noteId)
    }

    private func newName() -> String {
        DrawingFile.newName(on: now(), calendar: .current)
    }

    /// The note as stored, once what the editor holds is in it. One that can't be
    /// changed any more isn't: that would undo the lock.
    private func currentNote() throws -> DecryptedNote? {
        let note = try appState.storedNote(id: noteId)
        guard let note, !isElsewhere, !note.deleted, !note.locked, !note.archived,
              appState.pendingEditorNote?.id == noteId else { return note }
        guard appState.saveEditorEdits(toNotes: [noteId]) else { throw Failure.textNotSaved }
        return try appState.storedNote(id: noteId)
    }

    /// The attachment as the note lists it, if it still does. Ids are the same in any case.
    private func stillListed(in note: DecryptedNote) -> AttachmentRef? {
        attachment.flatMap { DrawingFile.attachment($0.id, in: note.attachments) }
    }

    private func settle() {
        guard let note = appState.displayedNote(id: noteId) else { return }
        listed = note.attachments
        if !isElsewhere {
            page?.follow(note)
        } else if let attachment {
            page?.isElsewhere(noteId, attachment.id)
        }
    }

    // MARK: - Taking it back

    /// Have the note as if the canvas had never been opened: what was saved since goes,
    /// in whatever way it had been saved. `opening` is the file as it was opened, nil
    /// for a new drawing. History keeps what is taken back.
    func takeBack(_ opening: Data?) throws {
        try whileTheNoteChanges { try tryTakeBack(opening) }
    }

    private func tryTakeBack(_ opening: Data?) throws {
        // Someone else may have removed or replaced it
        guard let note = try currentNote(), !note.deleted, let current = stillListed(in: note) else { return }
        guard !note.locked else { throw NoteRepository.ReplaceAttachmentError.noteLocked }
        guard !note.archived else { throw NoteRepository.ReplaceAttachmentError.noteArchived }

        guard let added else {
            guard let opening else { return }
            attachment = try appState.replaceAttachment(
                in: noteId, attachmentId: current.id, data: opening, filename: current.filename,
                mimeType: DrawingFile.mimeType
            )
            settle()
            return
        }

        func without(_ content: String) -> String {
            content == added.after.replacingOccurrences(of: added.id, with: current.id)
                ? added.before : DrawingText.removingImage(of: current.id, from: content)
        }
        let isEmpty = without(note.content).allSatisfy(\.isWhitespace) && note.attachments.count == 1
        if isElsewhere, isEmpty {
            try appState.deleteNote(id: noteId)
        } else {
            try appState.removeDrawing(current.id, from: noteId, text: without)
        }
        attachment = nil
        settle()
    }
}
