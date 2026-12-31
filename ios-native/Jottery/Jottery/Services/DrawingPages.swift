import Foundation

/// The pages of a Drawing note, and every change made to them. Kept out of the views,
/// as this is where a page could be lost: they only show what is here. The web's
/// `src/lib/utils/drawingPages.ts`.
///
/// The note's text is what counts. `follow` reads it whenever it changes, from here or
/// from elsewhere, and finds the pages known so far in it again.
///
/// Every change is made to the note as it is stored then, from start to end without a
/// pause on the main actor, so no two can cross.
@MainActor @Observable
final class DrawingPages {

    struct Page: Identifiable, Equatable {
        enum Status {
            /// Taken for one if its file is there. Only the canvas can tell.
            case drawing
            case newer, tooDetailed, plain
            /// Its file isn't on this device, or not in the note.
            case missing
            /// Only on the screen, until something is drawn on it.
            case new
        }

        /// The same for as long as the vault is open, whatever is drawn.
        let id: String
        fileprivate(set) var attachmentId: String?
        fileprivate(set) var label: String
        fileprivate(set) var status: Status

        var isNew: Bool { status == .new }
        var canBeDrawnOn: Bool { status == .drawing || status == .new }
    }

    /// The page on the canvas.
    fileprivate final class Shown {
        /// Of its page, which may be gone from the note.
        var id: String
        /// What it was opened from, or is saved as since.
        var attachmentId: String?
        var label: String
        /// The ids of the pages before it, the nearest first.
        var previous: [String]
        /// Where it's saved, for as long as the canvas holds on to that.
        weak var target: OpenDrawing?

        init(page: Page, previous: [String]) {
            id = page.id
            attachmentId = page.attachmentId
            label = page.label
            self.previous = previous
        }
    }

    let noteId: String
    private(set) var pages: [Page] = []
    /// Whether the note has text that isn't a page.
    private(set) var hasOtherText = false
    /// For a note that is locked or archived. A page opened before can still be saved.
    private(set) var isReadOnly = false

    /// Goes up whenever the note is read again, which is when to try once more for a
    /// picture that couldn't be read.
    private(set) var timesRead = 0

    @ObservationIgnored private let appState: AppState
    @ObservationIgnored private let now: () -> Date
    @ObservationIgnored private var attachments: [AttachmentRef] = []
    private var currentId = ""
    @ObservationIgnored private var shown: Shown?
    /// The blank page shown in place of none.
    @ObservationIgnored private var placeholder = ""
    /// By the id of an attachment made for a page, the id of that page.
    @ObservationIgnored private var made: [String: String] = [:]
    /// The note as it was last read.
    @ObservationIgnored private var lastRead: DecryptedNote?
    /// By page, where it is in a new note, made as this one couldn't be changed any more: the note, and
    /// the page's attachment there.
    @ObservationIgnored private var elsewhere: [String: (noteId: String, attachmentId: String)] = [:]
    /// A page's name as it's being typed, until it's saved.
    private var typed: (page: String, name: String)?
    @ObservationIgnored private var registration: PendingSaves.Cancellation?

    init(appState: AppState, noteId: String, now: @escaping () -> Date = Date.init) {
        self.appState = appState
        self.noteId = noteId
        self.now = now
        refresh()
        arrange(pages, currentIndex: 0)
    }

    var current: Int { index(of: currentId) ?? 0 }

    func index(of pageId: String) -> Int? {
        pages.firstIndex { $0.id == pageId }
    }

    /// Whether the note has something else now where the open page was. What is unsaved
    /// can still be saved, as an extra page. After that, go on with `pageToShow()`.
    var isReplaced: Bool {
        guard let shown else { return false }
        guard let page = page(shown.id) else { return true }
        let attachmentId = shown.target.map { $0.attachment?.id } ?? shown.attachmentId
        return page.attachmentId?.lowercased() != attachmentId?.lowercased() || isNeedless(page)
    }

    /// The page to go on with once the open one is replaced. A blank one that stood for none goes.
    func pageToShow() -> Int {
        if let page = page(currentId), isNeedless(page) {
            pages.removeAll { $0.id == page.id }
            currentId = pages[0].id
        }
        return current
    }

    // MARK: - Drawing on a page

    /// The tools and the paper as the canvas was left with, for the next page.
    @ObservationIgnored var carry: Data?
    @ObservationIgnored var paper: String?

    /// A page that is about to be on the canvas.
    struct Opening {
        fileprivate let shown: Shown
        let target: OpenDrawing
    }

    /// Where what is drawn on a page is to be saved, or nil if it can't be drawn on. It's
    /// the open page from then on, until another is, or `closePage()`.
    func target(for index: Int) -> OpenDrawing? {
        guard let opening = opening(of: index) else { return nil }
        show(opening)
        return opening.target
    }

    /// The canvas shows this one now.
    func show(_ opening: Opening) {
        shown = opening.shown
        currentId = opening.shown.id
    }

    /// The same as `target(for:)`, but the page on the canvas is still the open one.
    func opening(of index: Int) -> Opening? {
        guard !isReadOnly, pages.indices.contains(index), pages[index].canBeDrawnOn else { return nil }
        let page = pages[index]
        let attachment = attachment(of: page)
        guard page.isNew || attachment != nil else { return nil }

        let shown = Shown(page: page, previous: idsBefore(page.id))
        let target = OpenDrawing(
            appState: appState, noteId: noteId, opened: attachment, insertAt: nil, now: now,
            page: OpenDrawing.PageRules(
                listed: attachments,
                follow: { self.follow($0) },
                nameAsListed: { try self.writeId(asListed: $0) },
                insert: { self.insert(shown, in: $0, attachmentId: $1, beside: $2) },
                label: { shown.label.isEmpty ? Self.defaultTitle(on: self.now()) : shown.label },
                elsewhere: { self.placeElsewhere(ofPage: shown.id) },
                isElsewhere: { self.elsewhere[shown.id] = ($0, $1) }
            )
        )
        shown.target = target
        return Opening(shown: shown, target: target)
    }

    func attachment(of page: Page) -> AttachmentRef? {
        page.attachmentId.flatMap { DrawingFile.attachment($0, in: attachments) }
    }

    /// Called whenever the note has been read again.
    @ObservationIgnored var onFollow: (() -> Void)?

    /// The canvas has closed. Blank pages go, unless one is being given a name.
    func closePage() {
        shown = nil
        onFollow = nil
        refresh()
        arrange(pages.filter { !$0.isNew || typed?.page == $0.id })
    }

    // MARK: - Changing the pages

    /// A blank page at the end. One that is there already will do. Returns its index.
    @discardableResult
    func addPage() -> Int {
        guard !isReadOnly else { return current }
        if pages.last?.isNew != true { pages.append(blankPage()) }
        return pages.count - 1
    }

    /// Take a page and its file out of the note. History keeps both.
    func removePage(at index: Int) throws {
        let page = try pageToChange(index)
        if typed?.page == page.id { stopTyping() }
        let opened = shown
        // Or it would seem to have been removed from elsewhere
        if opened?.id == page.id { shown = nil }
        guard let attachmentId = page.attachmentId else {
            arrange(pages.filter { $0.id != page.id })
            return
        }
        do {
            try change { content, listed in
                let content = DrawingNoteText.removing(content, attachmentId: attachmentId)
                let isShownStill = content.lowercased().contains("attachment:\(attachmentId.lowercased())")
                return (content, listed.filter { isShownStill || $0.id.lowercased() != attachmentId.lowercased() })
            }
        } catch {
            shown = opened
            throw error
        }
    }

    func movePage(from: Int, to: Int) throws {
        let page = try pageToChange(from)
        var order = pages
        order.remove(at: from)
        order.insert(page, at: min(max(0, to), order.count))
        let before = pages
        // First, as a new page has no other place than the one here
        pages = order
        guard let attachmentId = page.attachmentId else { return }

        let index = order.prefix { $0.id != page.id }.count { !$0.isNew }
        do {
            try change { content, listed in
                (DrawingNoteText.moving(content, attachmentId: attachmentId, toIndex: index), listed)
            }
        } catch {
            pages = before
            throw error
        }
    }

    /// An empty label changes nothing: the first page's is the name of the note. A new
    /// page is stored with its name, still blank: that's worth keeping even if nothing
    /// is ever drawn.
    func renamePage(at index: Int, label: String) throws {
        let page = try pageToChange(index)
        let label = label.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !label.isEmpty, label != page.label else { return }
        guard let attachmentId = page.attachmentId else {
            try storeBlank(page.id, named: label)
            return
        }
        try change { content, listed in
            (DrawingNoteText.renaming(content, attachmentId: attachmentId, label: label), listed)
        }
    }

    private func storeBlank(_ id: String, named label: String) throws {
        // The note may have been locked since
        refresh()
        guard let index = index(of: id) else { throw NoteRepository.ReplaceAttachmentError.attachmentNotFound }
        guard try pageToChange(index).isNew else { return try renamePage(at: index, label: label) }
        let blank = try DrawingFile.blank()
        // First, as the note is read again on the way
        pages[index].label = label
        do {
            // What is drawn on the canvas goes to the same place later
            let onCanvas = shown.flatMap { $0.id == id ? $0.target : nil }
            let saved = try (onCanvas ?? opening(of: index)?.target)?.save(blank)
            // Locked at the last moment, or deleted
            if case .newNote = saved {
                let isDeleted = (try? appState.storedNote(id: noteId))?.deleted ?? true
                appState.reportWhenSeen(isDeleted ? L.editorDeletedSavedAsNew : L.editorReadOnlySavedAsNew)
            }
        } catch {
            if let index = self.index(of: id), pages[index].isNew { pages[index].label = "" }
            throw error
        }
    }

    // MARK: - A name being typed

    /// What to show in the field for a page's name.
    func name(ofPage id: String) -> String {
        if let typed, typed.page == id { return typed.name }
        return page(id)?.label ?? ""
    }

    /// Keep what is typed, to be saved with `saveName()`, or before the vault locks. If the note can't be
    /// changed any more, the field is about to go, so it's saved now.
    func typeName(_ name: String, forPage id: String) {
        defer { if isReadOnly { saveName() } }
        if let typed, typed.page != id { saveName() }
        typed = (id, name)
        if registration == nil {
            registration = appState.pendingSaves.register { [weak self] in self?.saveName() ?? true }
        }
    }

    /// If another device has locked, archived or deleted the note since, the name goes into a new one.
    /// False if it couldn't be saved, which the user is told. It's still in the field then.
    @discardableResult
    func saveName() -> Bool {
        guard let typed else { return true }
        do {
            do {
                if let index = index(of: typed.page) { try renamePage(at: index, label: typed.name) }
                // Or it's only now that this hears of it
                guard index(of: typed.page) != nil else { throw NoteRepository.ReplaceAttachmentError.attachmentNotFound }
            } catch let error as NoteRepository.ReplaceAttachmentError where error != .attachmentNotFound {
                try saveNameInNewNote(typed.name, ofPage: typed.page)
            }
        } catch NoteRepository.ReplaceAttachmentError.attachmentNotFound {
            // The page is gone, so there will be no other time
            if !typed.name.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
                appState.reportWhenSeen(L.drawingNameNotSaved)
            }
        } catch {
            Log.debug("[Drawing] page not renamed: \(error)")
            appState.reportWhenSeen(L.errorCouldntSaveNote)
            return false
        }
        stopTyping()
        return true
    }

    private func saveNameInNewNote(_ name: String, ofPage id: String) throws {
        // What else was typed goes first, into the same one
        guard appState.saveEditorEdits(toNotes: [noteId]) else { throw OpenDrawing.Failure.textNotSaved }
        refresh()
        guard let index = index(of: id), let lastRead else { throw NoteRepository.ReplaceAttachmentError.attachmentNotFound }
        // It may have been unlocked again
        if !isReadOnly, try appState.storedNote(id: noteId) != nil { return try renamePage(at: index, label: name) }
        let page = pages[index]
        let label = name.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !label.isEmpty, label != page.label else { return }

        let new = try appState.editInNewNote.flatMap { made in
            try made.edit.noteId == noteId && isEditable(made.id) ? (id: made.id, newFileIds: made.newFileIds) : nil
        }
        if let new { arePages(in: new.id, newFileIds: new.newFileIds) }
        if let there = placeElsewhere(ofPage: id) {
            return try appState.editDrawingNote(there.noteId) { content, listed in
                (DrawingNoteText.renaming(content, attachmentId: there.attachment.id, label: label), listed)
            }
        }
        if let attachmentId = page.attachmentId {
            let made = try appState.savePageNameInNewNote(of: lastRead, adding: nil) { content, _ in
                DrawingNoteText.renaming(content, attachmentId: attachmentId, label: label)
            }
            return arePages(in: made.noteId, newFileIds: made.newFileIds)
        }
        let blank = (png: try DrawingFile.blank(), filename: DrawingFile.newName(on: now(), calendar: .current))
        if let new {
            let added = try appState.addDrawing(blank.png, named: blank.filename, to: new.id) { content, _, page in
                DrawingNoteText.appending(content, label: label, attachmentId: page.id)
            }.added
            elsewhere[id] = (new.id, added.id)
            return
        }
        let named = Shown(page: page, previous: idsBefore(id))
        named.label = label
        let made = try appState.savePageNameInNewNote(of: lastRead, adding: blank) { content, new in
            new.map { self.insert(named, in: content, attachmentId: $0.id, beside: nil) } ?? content
        }
        arePages(in: made.noteId, newFileIds: made.newFileIds)
        elsewhere[id] = made.page.map { (made.noteId, $0.id) }
    }

    /// A new note has all these pages, but for those that are only on the screen. One that was drawn on has
    /// its strokes in a note of its own, and stays there.
    private func arePages(in noteId: String, newFileIds: [String: String]) {
        for page in pages {
            guard let id = page.attachmentId, placeElsewhere(ofPage: page.id) == nil else { continue }
            elsewhere[page.id] = (noteId, newFileIds[id] ?? id)
        }
    }

    private func isEditable(_ noteId: String) throws -> Bool {
        try appState.storedNote(id: noteId).map { !$0.deleted && !$0.locked && !$0.archived } ?? false
    }

    /// Nil if the page is in no other note, or that can't be changed any more either.
    private func placeElsewhere(ofPage id: String) -> (noteId: String, attachment: AttachmentRef)? {
        guard let place = elsewhere[id], let note = try? appState.storedNote(id: place.noteId),
              !note.deleted, !note.locked, !note.archived else { return nil }
        let attachmentId = appState.replacedAttachments(ofNote: note.id)[place.attachmentId] ?? place.attachmentId
        return DrawingFile.attachment(attachmentId, in: note.attachments).map { (note.id, $0) }
    }

    private func stopTyping() {
        typed = nil
        registration?.cancel()
        registration = nil
    }

    /// Whether anything here would be missed if the note were taken for a blank one.
    var hasUnsavedName: Bool { typed != nil }

    // MARK: - Following the note

    /// Read the note again, as stored.
    func refresh() {
        timesRead += 1
        guard let note = (try? appState.storedNote(id: noteId)) ?? appState.displayedNote(id: noteId) else { return }
        follow(note)
    }

    /// The note is this now.
    func follow(_ note: DecryptedNote) {
        guard note.id == noteId else { return }
        lastRead = note
        isReadOnly = note.locked || note.archived || note.deleted
        if !isReadOnly { elsewhere = [:] }

        let before = pages
        let currentIndex = current
        let read = DrawingNoteText.read(note.content)
        hasOtherText = read.hasOtherText

        var known: [String: [Page]] = [:]
        for page in before {
            guard let id = page.attachmentId else { continue }
            known[successor(of: id, in: note), default: []].append(page)
        }

        attachments = note.attachments
        let refs = read.pages.map { DrawingFile.attachment($0.attachmentId, in: attachments) }
        let here = appState.heldFiles(among: refs.compactMap { $0?.data })
        let stored = zip(read.pages, refs).map { line, ref in
            var page = page(for: line.attachmentId.lowercased(), known: &known, before: before)
            page.attachmentId = ref?.id ?? line.attachmentId
            page.label = line.label
            page.status = status(of: ref, here: here)
            return page
        }

        // New pages stay behind the page they were behind
        var pages = stored
        for (index, page) in before.enumerated() where page.isNew && !pages.contains(where: { $0.id == page.id }) {
            let previous = before[..<index].reversed().lazy
                .compactMap { other in pages.firstIndex { $0.id == other.id } }.first
            let place = previous.map { $0 + 1 } ?? (page.id == placeholder ? pages.count : 0)
            pages.insert(page, at: place)
        }
        // One that stood for none isn't needed now, unless it is being drawn on
        if pages.count > 1 {
            pages.removeAll { $0.id == placeholder && $0.isNew && $0.label.isEmpty && $0.id != shown?.id && $0.id != typed?.page }
        }
        arrange(pages, currentIndex: currentIndex)

        if let shown, let page = page(shown.id) {
            if let saved = shown.target?.attachment { shown.attachmentId = saved.id }
            shown.label = page.label
            shown.previous = idsBefore(page.id)
        }
        onFollow?()
    }

    /// The page that a line of the note stands for: one that was known, one that was new
    /// and is saved now, or another.
    private func page(for id: String, known: inout [String: [Page]], before: [Page]) -> Page {
        if var pages = known[id], !pages.isEmpty {
            defer { known[id] = pages }
            return pages.removeFirst()
        }
        let madeFor = made[id]
        let source = before.first { $0.id == madeFor }
        if let source, source.isNew { return source }

        let page = Page(id: UUID().uuidString, label: "", status: .drawing)
        // The open page was put beside the one that had taken its place: go on there
        if let madeFor, let shown, shown.id == madeFor {
            if currentId == madeFor || source == nil { currentId = page.id }
            shown.id = page.id
        }
        made[id] = nil
        return page
    }

    /// The id, in lower case, of the attachment that has taken the place of another, or
    /// the same if none has.
    private func successor(of attachmentId: String, in note: DecryptedNote) -> String {
        let id = attachmentId.lowercased()
        // This one is known for sure, unless it was put beside another
        if let shown, shown.target?.isElsewhere != true, let saved = shown.target?.attachment?.id.lowercased(),
           shown.attachmentId?.lowercased() == id, saved != id, made[saved] == nil { return saved }
        guard DrawingFile.attachment(id, in: note.attachments) == nil,
              let old = DrawingFile.attachment(attachmentId, in: attachments) else { return id }
        return DrawingText.successor(
            of: old.id, listedIn: attachments, now: note.attachments, content: note.content
        )?.id.lowercased() ?? id
    }

    private func status(of ref: AttachmentRef?, here: Set<String>) -> Page.Status {
        guard let ref, here.contains(ref.data) else { return .missing }
        if appState.notDrawings.contains(ref.id) { return .plain }
        return appState.closedDrawings[ref.id] ?? .drawing
    }

    // MARK: - The pages on the screen

    private func page(_ id: String) -> Page? {
        pages.first { $0.id == id }
    }

    private func idsBefore(_ id: String) -> [String] {
        pages.prefix { $0.id != id }.map(\.id).reversed()
    }

    private func blankPage() -> Page {
        Page(id: UUID().uuidString, label: "", status: .new)
    }

    /// Whether a page stands for none in a note that has some.
    private func isNeedless(_ page: Page) -> Bool {
        page.id == placeholder && page.isNew && page.label.isEmpty && pages.count > 1
    }

    /// Show these pages, or a blank one if there are none, and stay where we were.
    private func arrange(_ arranged: [Page], currentIndex: Int? = nil) {
        let currentIndex = currentIndex ?? current
        var arranged = arranged
        if arranged.isEmpty {
            let blank = blankPage()
            placeholder = blank.id
            arranged = [blank]
        }
        if pages != arranged { pages = arranged }
        if index(of: currentId) == nil { currentId = arranged[min(currentIndex, arranged.count - 1)].id }
    }

    private func pageToChange(_ index: Int) throws -> Page {
        guard !isReadOnly else { throw NoteRepository.ReplaceAttachmentError.noteLocked }
        guard pages.indices.contains(index) else { throw NoteRepository.ReplaceAttachmentError.attachmentNotFound }
        return pages[index]
    }

    // MARK: - The note

    /// The note's text with the open page added to it, where it is on the screen.
    private func insert(_ shown: Shown, in content: String, attachmentId: String, beside: String?) -> String {
        made[attachmentId.lowercased()] = shown.id
        let ids = DrawingNoteText.read(content).pages.map { $0.attachmentId.lowercased() }
        let before = [beside] + shown.previous.map { page($0)?.attachmentId }
        let previous = before.lazy.compactMap { $0 }.compactMap { ids.lastIndex(of: $0.lowercased()) }.first
        let index = previous.map { $0 + 1 } ?? (shown.id == placeholder ? ids.count : 0)

        let label = !shown.label.isEmpty ? shown.label
            : ids.isEmpty ? Self.defaultTitle(on: now()) : L.drawingPageLabel(index + 1)
        return DrawingNoteText.moving(
            DrawingNoteText.appending(content, label: label, attachmentId: attachmentId),
            attachmentId: attachmentId, toIndex: index
        )
    }

    /// Saving finds the reference to the old file by its id as the note lists it. One
    /// written otherwise, as in capitals, would be left behind.
    private func writeId(asListed attachmentId: String) throws {
        func isOther(_ line: DrawingPageLine) -> Bool {
            line.attachmentId != attachmentId && line.attachmentId.lowercased() == attachmentId.lowercased()
        }
        guard let note = try appState.storedNote(id: noteId),
              DrawingNoteText.read(note.content).pages.contains(where: isOther) else { return }
        try change { content, listed in
            let written = Set(DrawingNoteText.read(content).pages.filter(isOther).map(\.attachmentId))
            return (written.reduce(content) {
                $0.replacingOccurrences(of: "attachment:\($1)", with: "attachment:\(attachmentId)")
            }, listed)
        }
    }

    /// Change the note in one write, with the note as it was kept in its history.
    private func change(
        _ edit: @escaping (_ content: String, _ listed: [AttachmentRef]) -> (content: String, attachments: [AttachmentRef])
    ) throws {
        guard appState.saveEditorEdits(toNotes: [noteId]) else { throw OpenDrawing.Failure.textNotSaved }
        guard let note = try appState.storedNote(id: noteId) else {
            throw NoteRepository.ReplaceAttachmentError.noteNotFound
        }
        let edited = edit(note.content, note.attachments)
        if edited.content != note.content || edited.attachments != note.attachments {
            try appState.editDrawingNote(noteId, edit)
        }
        refresh()
    }

    // MARK: - Names

    /// What the first page is called, and so the note, until the user says otherwise.
    static func defaultTitle(on date: Date) -> String {
        let language = Bundle.main.preferredLocalizations.first.map(Locale.init(identifier:)) ?? .current
        return L.drawingDefaultTitle(dayInTitle(date, locale: language))
    }

    /// As the web client has it, so with the Gregorian year whatever calendar the device uses.
    static func dayInTitle(_ date: Date, locale: Locale) -> String {
        let formatter = DateFormatter()
        formatter.locale = locale
        formatter.calendar = Calendar(identifier: .gregorian)
        formatter.dateStyle = .medium
        formatter.timeStyle = .none
        return formatter.string(from: date)
    }
}

extension DrawingPages.Page.Status {
    /// Why a page can't be drawn on, if it can't.
    var message: String? {
        switch self {
        case .drawing, .new: nil
        case .newer: L.inkNewer
        case .tooDetailed: L.inkTooDetailed
        case .plain: L.inkOnlyPicture
        case .missing: L.inkNotSynced
        }
    }
}
