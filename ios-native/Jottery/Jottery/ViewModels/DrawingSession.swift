import Foundation

/// What the drawing page can be told (`webview-bundles/src/bridge.ts`).
@MainActor
protocol DrawingPage: AnyObject {
    var isOnScreen: Bool { get }
    func open(_ opening: DrawingOpening)
    func requestSave(token: String, reason: DrawingSession.SaveReason)
    /// The answers to the file it sent last.
    func stored(token: String, parentId: String)
    func storeFailed(token: String)
    /// Its session is over: let go of everything.
    func close()
}

/// What the drawing page is to show.
struct DrawingOpening: Equatable {
    let token: String
    /// Nil for a new drawing.
    let bytes: Data?
    let parentId: String?
    /// Whether it's a page of a Drawing note, which has a bar of its own. It may be opened
    /// while the page before has strokes that aren't saved, and then isn't: see `busy`.
    var isPage = false
    /// For a new drawing, the paper of the page before.
    var paper: String?
    /// The tools as another page was left with, as it described them.
    var carry: Data?
}

/// What the drawing page says.
enum DrawingMessage: Equatable {
    enum Kind: String {
        case drawing, newer, tooDetailed, plain, new
    }

    case ready
    case opened(token: String, kind: Kind)
    case dirty(token: String, Bool)
    /// The file in base64, unchecked.
    case saved(token: String, bytes: String)
    case unchanged(token: String)
    case saveFailed(token: String, isTooLarge: Bool)
    case done(token: String)
    case cancel(token: String)
    /// Something was written on past the bottom of the page.
    case overflow(token: String)
    /// What the next page is to be opened with. `carry` is the page's own JSON.
    case tools(token: String, carry: Data, paper: String)
    /// The page with this token wasn't opened: the one before has unsaved strokes.
    case busy(token: String)

    /// Nil for anything else a page might send.
    init?(_ body: Any) {
        guard let body = body as? [String: Any], let type = body["type"] as? String else { return nil }
        if type == "ready" {
            self = .ready
            return
        }
        guard let token = body["token"] as? String else { return nil }
        switch type {
        case "opened":
            guard let kind = (body["kind"] as? String).flatMap(Kind.init) else { return nil }
            self = .opened(token: token, kind: kind)
        case "dirty":
            guard let dirty = body["dirty"] as? Bool else { return nil }
            self = .dirty(token: token, dirty)
        case "saved":
            guard let bytes = body["bytes"] as? String else { return nil }
            self = .saved(token: token, bytes: bytes)
        case "unchanged": self = .unchanged(token: token)
        case "saveFailed": self = .saveFailed(token: token, isTooLarge: body["error"] as? String == "tooLarge")
        case "done": self = .done(token: token)
        case "cancel": self = .cancel(token: token)
        case "overflow": self = .overflow(token: token)
        case "busy": self = .busy(token: token)
        case "tools":
            guard let paper = body["paper"] as? String, let carry = body["carry"] as? [String: Any],
                  JSONSerialization.isValidJSONObject(carry),
                  let json = try? JSONSerialization.data(withJSONObject: carry, options: .sortedKeys) else { return nil }
            self = .tools(token: token, carry: json, paper: paper)
        default: return nil
        }
    }

    var token: String? {
        switch self {
        case .ready: nil
        case .opened(let token, _), .dirty(let token, _), .saved(let token, _), .unchanged(let token),
             .saveFailed(let token, _), .done(let token), .cancel(let token), .overflow(let token),
             .tools(let token, _, _), .busy(let token): token
        }
    }
}

/// A drawing while it's on the canvas: what the page says, what is stored, and when
/// the canvas may close. The page draws and makes the file, `OpenDrawing` decides
/// where that goes, and the screen shows what is here.
@MainActor @Observable
final class DrawingSession: Identifiable {

    enum SaveReason: String { case done, background, lock, page }

    /// What to ask before Cancel leaves everything as it was: whether to discard what
    /// was never saved, to remove a new drawing that the note got meanwhile, or to go
    /// back to the one it had.
    enum CancelQuestion { case discard, remove, restore }

    private enum Phase { case starting, opening, drawing }

    let id = UUID()
    /// Names what is on the canvas to the page. A message with another is about one closed since.
    @ObservationIgnored private(set) var token = UUID().uuidString
    private var phase = Phase.starting
    /// Whether the canvas is there. Until then, only the screen can offer a way out.
    var isOpen: Bool { phase == .drawing }
    private(set) var isClosed = false
    /// While Done saves. Nothing may be drawn meanwhile.
    private(set) var isSaving = false
    /// Done has saved and is only waiting for the note's picture. A page turn that was
    /// under way stops here: it would put another page on a canvas that is about to go.
    private var isLeaving = false
    var errorMessage: String?
    var question: CancelQuestion?
    /// Whether a page of a note has a Cancel: only where a save has failed.
    var offersCancel: Bool { couldNotSave || errorMessage != nil }
    private var couldNotSave = false

    /// Kept here and not only by the screen, which SwiftUI can take away for something
    /// else to show. What is drawn is in the page, and shows again with it.
    @ObservationIgnored var page: (any DrawingPage)?
    /// Whether the canvas is on the screen, or on its way there or off it.
    var isOnScreen: Bool { page?.isOnScreen ?? false }
    /// What would be lost if the canvas went now.
    var hasUnsaved: Bool { isDirty || unstored != nil }
    @ObservationIgnored private let appState: AppState
    @ObservationIgnored private var drawing: OpenDrawing
    /// Of the Drawing note, if it is one.
    @ObservationIgnored let pages: DrawingPages?
    /// The file as it was opened. Nil for a new drawing.
    @ObservationIgnored private var opening: Data?
    @ObservationIgnored private var registration: PendingSaves.Cancellation?

    /// The page's last word on whether it has something unsaved, a stroke in
    /// progress included.
    @ObservationIgnored private(set) var isDirty = false
    @ObservationIgnored private var hasStored = false
    @ObservationIgnored private var lastStored: Data?
    /// A file the page made that couldn't be stored.
    @ObservationIgnored private var unstored: Data?
    /// Asked of the page one at a time, and answered in that order. Only a save for another
    /// page may wait there for the pen to be lifted, so one that can't wait is asked for
    /// beside it, and ends the stroke.
    @ObservationIgnored private var requests: [(reason: SaveReason, answer: CheckedContinuation<Bool, Never>)] = []
    /// How many of them the page has been asked for.
    @ObservationIgnored private var asked = 0
    private var isAsking: Bool { asked > 0 }

    convenience init(appState: AppState, noteId: String, attachment: AttachmentRef?, bytes: Data?, insertAt: Int?) {
        self.init(
            appState: appState, pages: nil,
            target: OpenDrawing(appState: appState, noteId: noteId, opened: attachment, insertAt: insertAt),
            bytes: bytes
        )
    }

    /// `pages` are those of a Drawing note, if `target` is one of them.
    init(appState: AppState, pages: DrawingPages?, target: OpenDrawing, bytes: Data?) {
        self.appState = appState
        self.pages = pages
        opening = bytes
        drawing = target
        registration = appState.pendingSaves.register { [weak self] in
            guard let self else { return true }
            return await self.save(self.appState.isLocking ? .lock : .background)
        }
        pages?.onFollow = { [weak self] in self?.reloadIfReplaced() }
    }

    private var isNew: Bool { opening == nil }

    // MARK: - From the page

    func receive(_ message: DrawingMessage) {
        guard !isClosed else { return }
        if message == .ready {
            // Again would replace what is drawn
            guard phase == .starting else { return }
            phase = .opening
            page?.open(asOpening(token: token, bytes: opening, of: drawing))
            return
        }
        if let turn, message.token == turn.token {
            switch message {
            case .opened(_, let kind):
                self.turn = nil
                // At once, as what the page says next is about this one
                turn.answer.resume(returning: turned(to: turn, as: kind) ? .opened : .notEditable)
            case .busy:
                self.turn = nil
                turn.answer.resume(returning: .busy)
            default: break
            }
            return
        }
        guard message.token == token else { return }

        switch message {
        case .ready: break
        case .opened(_, let kind): opened(as: kind)
        case .dirty(_, let dirty):
            isDirty = dirty
            reloadIfReplaced()
        // A file nobody asked for isn't stored
        case .saved(_, let bytes) where isAsking: answer(store(bytes))
        case .unchanged where isAsking:
            errorMessage = nil
            couldNotSave = false
            answer(true)
        case .saveFailed(_, let isTooLarge) where isAsking:
            errorMessage = isTooLarge ? L.inkTooLarge : L.inkSaveFailed
            couldNotSave = true
            answer(false)
        case .overflow: turn(.next, addingIfLast: true)
        case .tools(_, let carry, let paper):
            pages?.carry = carry
            pages?.paper = paper
        case .saved, .unchanged, .saveFailed, .busy: break
        case .done: Task { await done() }
        case .cancel: cancel()
        }
    }

    private func opened(as kind: DrawingMessage.Kind) {
        guard phase == .opening else { return }
        if isEditable(kind, isNew: isNew) {
            phase = .drawing
        } else {
            remember(kind, of: drawing.attachment)
            close()
        }
    }

    private func isEditable(_ kind: DrawingMessage.Kind, isNew: Bool) -> Bool {
        kind == (isNew ? .new : .drawing)
    }

    /// That a file can't be edited, and why. The user is told.
    private func remember(_ kind: DrawingMessage.Kind, of attachment: AttachmentRef?) {
        switch kind {
        case .newer:
            if let attachment { appState.closedDrawings[attachment.id] = .newer }
            appState.reportWhenSeen(L.inkNewer)
        case .tooDetailed:
            if let attachment { appState.closedDrawings[attachment.id] = .tooDetailed }
            appState.reportWhenSeen(L.inkTooDetailed)
        case .plain, .new, .drawing:
            if let attachment { appState.notDrawings.insert(attachment.id) }
            appState.reportWhenSeen(L.inkOnlyPicture)
        }
    }

    private func asOpening(token: String, bytes: Data?, of drawing: OpenDrawing) -> DrawingOpening {
        DrawingOpening(
            token: token, bytes: bytes, parentId: drawing.attachment?.id,
            isPage: pages != nil, paper: pages?.paper, carry: pages?.carry
        )
    }

    /// The page went away, usually for using too much memory, with whatever it hadn't
    /// handed over. The canvas closes: it couldn't show what was lost.
    func pageDied() {
        guard !isClosed else { return }
        let hadUnsaved = isDirty
        if let unstored { _ = store(unstored) }
        if hadUnsaved { appState.reportWhenSeen(L.inkLostOnLock) }
        close(savedAll: !hadUnsaved)
    }

    // MARK: - Saving

    /// Have what is drawn stored, unless it is already. False if that failed: then
    /// it's still on the canvas, which says why.
    func save(_ reason: SaveReason) async -> Bool {
        guard !isClosed, !isLeaving, phase == .drawing else { return true }
        return await withCheckedContinuation { continuation in
            requests.append((reason, continuation))
            askNext()
        }
    }

    private func askNext() {
        while asked < requests.count,
              asked == 0 || (asked == 1 && requests[0].reason == .page && requests[1].reason != .page) {
            asked += 1
            page?.requestSave(token: token, reason: requests[asked - 1].reason)
        }
    }

    private func answer(_ saved: Bool) {
        guard asked > 0, !requests.isEmpty else { return }
        asked -= 1
        requests.removeFirst().answer.resume(returning: saved)
        askNext()
        reloadIfReplaced()
    }

    private func store(_ base64: String) -> Bool {
        do {
            return store(try DrawingFile.decode(base64))
        } catch {
            return couldNotStore(error)
        }
    }

    private func store(_ png: Data) -> Bool {
        if png == lastStored, let attachment = drawing.attachment {
            page?.stored(token: token, parentId: attachment.id)
            return true
        }
        do {
            let savedAs = try drawing.save(png)
            lastStored = png
            unstored = nil
            hasStored = true
            errorMessage = nil
            couldNotSave = false
            if let attachment = drawing.attachment { page?.stored(token: token, parentId: attachment.id) }
            switch savedAs {
            case .same: break
            case .separate: appState.reportWhenSeen(L.inkKeptSeparate)
            case .newNote: appState.reportWhenSeen(L.inkKeptInNewNote)
            }
            return true
        } catch {
            unstored = png
            return couldNotStore(error)
        }
    }

    private func couldNotStore(_ error: any Error) -> Bool {
        Log.debug("[Drawing] not stored: \(error)")
        page?.storeFailed(token: token)
        couldNotSave = true
        errorMessage = switch error {
        case DrawingFile.Refusal.tooLarge: L.inkTooLarge
        case is NoteRepository.ReplaceAttachmentError: L.inkNoteChanged
        default: L.inkSaveFailed
        }
        return false
    }

    // MARK: - Turning the page

    enum Step { case previous, next, add }

    private enum TurnAnswer {
        case opened, notEditable
        /// There are strokes on the page before that aren't saved, so it stays.
        case busy
        case closed
    }

    /// The page asked for, until the canvas has it.
    @ObservationIgnored private var turn: Turn?
    private struct Turn {
        let token: String
        let next: DrawingPages.Opening
        let bytes: Data?
        let answer: CheckedContinuation<TurnAnswer, Never>
    }
    private enum Move {
        case step(Step, addsIfLast: Bool)
        /// To what the page is now, in place of what it was.
        case reload
    }
    @ObservationIgnored private var moves: [Move] = []
    private(set) var isTurning = false

    /// Whether there is such a page. Those that can't be drawn on are passed over.
    func canTurn(_ step: Step) -> Bool {
        guard let pages, !pages.isReadOnly else { return false }
        return step == .add || nextPage(step, from: pages.current) != nil
    }

    private func nextPage(_ step: Step, from index: Int) -> Int? {
        guard let pages else { return nil }
        let isThere = { pages.pages[$0].canBeDrawnOn }
        return step == .previous
            ? pages.pages.indices.last { $0 < index && isThere($0) }
            : pages.pages.indices.first { $0 > index && isThere($0) }
    }

    /// Go to another page, once this one is saved. Those asked for meanwhile come after.
    func turn(_ step: Step, addingIfLast: Bool = false) {
        guard pages != nil, isOpen || isTurning, !isSaving, !isClosed, question == nil else { return }
        move(.step(step, addsIfLast: addingIfLast))
    }

    private func move(_ move: Move) {
        moves.append(move)
        guard !isTurning else { return }
        isTurning = true
        Task {
            var isDone = true
            while !moves.isEmpty, !isClosed {
                isDone = switch moves.removeFirst() {
                case .step(let step, let addsIfLast): await take(step, addingIfLast: addsIfLast)
                case .reload: await reload()
                }
                if !isDone { moves = [] }
            }
            isTurning = false
            // What failed would only fail again
            if isDone { reloadIfReplaced() }
        }
    }

    /// If the open page is another now, as after a sync, show that. Not while anything on
    /// the canvas is unsaved: that is saved as a page of its own, and stays on the canvas.
    private func reloadIfReplaced() {
        guard isOpen, !isClosed, !isTurning, !isSaving, !isAsking, question == nil, !hasUnsaved,
              pageToReload != nil else { return }
        move(.reload)
    }

    /// The id of the page to show in place of the open one. Nil if that's still the same,
    /// or while the file of the other isn't here.
    private var pageToReload: String? {
        guard let pages, !pages.isReadOnly, pages.isReplaced else { return nil }
        let page = pages.pages[pages.pageToShow()]
        return page.canBeDrawnOn ? page.id : nil
    }

    /// False if the canvas stays as it is.
    private func reload() async -> Bool {
        guard await save(.page), !isClosed else { return false }
        guard let id = pageToReload else { return true }
        // Strokes made as it loads are saved beside the other, so then there's nothing to show
        switch await open(id, while: { self.pageToReload == id }) {
        case .opened: return true
        case .failed: return false
        case .passedOver:
            // It turned out that it can't be drawn on, and the canvas is empty
            if phase != .drawing, !isClosed { close() }
            return false
        }
    }

    /// False if it stays on this page, with whatever is to be said about that.
    private func take(_ step: Step, addingIfLast: Bool) async -> Bool {
        guard let pages, await save(.page), !isClosed else { return false }
        pages.refresh()
        let left = pages.pages[pages.current].id
        var from = pages.current
        var tried: Set<String> = []

        while !isClosed {
            var target = step == .add ? nil : nextPage(step, from: from)
            if target == nil, step == .add || addingIfLast, !pages.isReadOnly { target = pages.addPage() }
            guard let target else { break }
            let id = pages.pages[target].id
            if id == left, phase == .drawing { return true }
            guard tried.insert(id).inserted else { break }
            switch await open(id) {
            case .opened: return true
            case .failed: return false
            case .passedOver: from = pages.index(of: id) ?? target
            }
        }
        guard !isClosed, phase != .drawing else { return false }
        // Nothing to go on with, and the page we left has gone from the canvas. It's saved.
        if case .opened = await open(left) { return false }
        if !isClosed { close() }
        return false
    }

    private enum Outcome {
        case opened
        /// It can't be drawn on.
        case passedOver
        /// The page on the canvas couldn't be saved, and is still there.
        case failed
    }

    private func open(_ id: String, while isWanted: () -> Bool = { true }) async -> Outcome {
        guard let pages else { return .failed }
        while !isClosed {
            guard let index = pages.index(of: id), let next = pages.opening(of: index) else { return .passedOver }
            let attachment = next.target.attachment
            var bytes: Data?
            if let attachment {
                switch await appState.readDrawing(attachment) {
                case .success(let read): bytes = read
                case .failure(let problem):
                    appState.reportWhenSeen(problem.message)
                    pages.refresh()
                    // Or it would be tried again and again
                    return .passedOver
                }
            }
            // What was drawn while it was read belongs to the page before
            guard await save(.page) else { return .failed }
            guard !isClosed, !isLeaving, isWanted() else { return .failed }
            // The note may have changed meanwhile
            pages.refresh()
            guard let index = pages.index(of: id),
                  pages.pages[index].attachmentId?.lowercased() == attachment?.id.lowercased() else { continue }

            switch await put(next, bytes) {
            case .closed: return .failed
            case .busy: continue
            case .opened: return .opened
            case .notEditable: return .passedOver
            }
        }
        return .failed
    }

    private func put(_ next: DrawingPages.Opening, _ bytes: Data?) async -> TurnAnswer {
        guard let page else { return .closed }
        return await withCheckedContinuation { continuation in
            let turn = Turn(token: UUID().uuidString, next: next, bytes: bytes, answer: continuation)
            self.turn = turn
            page.open(asOpening(token: turn.token, bytes: bytes, of: next.target))
        }
    }

    /// The canvas has another page now, or none if that can't be edited, which returns false.
    private func turned(to turn: Turn, as kind: DrawingMessage.Kind) -> Bool {
        token = turn.token
        isDirty = false
        // Of the page before, which was gone by the time it heard
        defer {
            for reason in requests.prefix(asked).map(\.reason) { page?.requestSave(token: token, reason: reason) }
        }
        guard isEditable(kind, isNew: turn.bytes == nil) else {
            phase = .opening
            remember(kind, of: turn.next.target.attachment)
            pages?.refresh()
            return false
        }
        pages?.show(turn.next)
        drawing = turn.next.target
        opening = turn.bytes
        phase = .drawing
        hasStored = false
        lastStored = nil
        unstored = nil
        errorMessage = nil
        couldNotSave = false
        return true
    }

    // MARK: - Done and Cancel

    func done() async {
        guard !isSaving, !isClosed, question == nil else { return }
        isSaving = true
        // One that is being turned to isn't waited for: that may be waiting for the pen
        moves = []
        // A page that never answers mustn't keep the user here
        let saved = await appState.pendingSaves.within(AppState.lastSaveLimit) { await self.save(.done) }
        // The note is seen as the canvas goes, and is to have the new picture by then
        if saved, !isClosed {
            isLeaving = true
            await appState.finishPictures()
            isLeaving = false
        }
        isSaving = false
        guard !isClosed else { return }
        if saved {
            close()
        } else if errorMessage == nil {
            errorMessage = L.inkSaveFailed
        }
    }

    func cancel() {
        guard !isSaving, !isClosed, question == nil else { return }
        if pages != nil {
            // What is on a page is saved in any case, unless that can't be done
            if phase != .drawing {
                close()
            } else if offersCancel {
                if hasUnsaved { question = .discard } else { close() }
            } else {
                Task { await done() }
            }
            return
        }
        if hasStored {
            question = isNew ? .remove : .restore
        } else if isDirty {
            question = .discard
        } else {
            close()
        }
    }

    /// The answer to the question was yes: leave everything as it was before the
    /// canvas opened.
    func leaveAsItWas() {
        question = nil
        guard !isClosed else { return }
        // Asked again, as a save may have ended behind the question
        if hasStored, pages == nil {
            do {
                try drawing.takeBack(opening)
            } catch {
                Log.debug("[Drawing] not taken back: \(error)")
                errorMessage = L.inkRevertFailed
                return
            }
        }
        close()
    }

    /// The answer was to leave the drawing in the note, with all that was drawn.
    func keepSaved() {
        question = nil
        Task { await done() }
    }

    /// Off the screen, with nothing more to be stored.
    func close(savedAll: Bool = true) {
        guard !isClosed else { return }
        isClosed = true
        registration?.cancel()
        page?.close()
        page = nil
        let waiting = requests
        requests = []
        asked = 0
        waiting.forEach { $0.answer.resume(returning: savedAll) }
        turn?.answer.resume(returning: .closed)
        turn = nil
        moves = []
        if appState.openDrawing === self { appState.openDrawing = nil }
        pages?.closePage()
    }
}
