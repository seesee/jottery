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
    var errorMessage: String?
    var question: CancelQuestion?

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
    /// Asked of the page one at a time: it takes an answer to one file for an answer
    /// to the next if they cross.
    @ObservationIgnored private var requests: [(reason: SaveReason, answer: CheckedContinuation<Bool, Never>)] = []
    @ObservationIgnored private var isAsking = false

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
        case .dirty(_, let dirty): isDirty = dirty
        // A file nobody asked for isn't stored
        case .saved(_, let bytes) where isAsking: answer(store(bytes))
        case .unchanged where isAsking:
            errorMessage = nil
            answer(true)
        case .saveFailed(_, let isTooLarge) where isAsking:
            errorMessage = isTooLarge ? L.inkTooLarge : L.inkSaveFailed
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
        guard !isClosed, phase == .drawing else { return true }
        return await withCheckedContinuation { continuation in
            requests.append((reason, continuation))
            askNext()
        }
    }

    private func askNext() {
        guard !isAsking, let next = requests.first else { return }
        isAsking = true
        page?.requestSave(token: token, reason: next.reason)
    }

    private func answer(_ saved: Bool) {
        isAsking = false
        guard !requests.isEmpty else { return }
        requests.removeFirst().answer.resume(returning: saved)
        askNext()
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
    @ObservationIgnored private var steps: [(step: Step, addsIfLast: Bool)] = []
    @ObservationIgnored private var turning: Task<Void, Never>?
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
        steps.append((step, addingIfLast))
        guard !isTurning else { return }
        isTurning = true
        turning = Task {
            while !steps.isEmpty, !isClosed {
                let next = steps.removeFirst()
                if await !take(next.step, addingIfLast: next.addsIfLast) { steps = [] }
            }
            isTurning = false
            turning = nil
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

    private func open(_ id: String) async -> Outcome {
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
            guard !isClosed else { return .failed }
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
            if isAsking, let waiting = requests.first { page?.requestSave(token: token, reason: waiting.reason) }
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
        return true
    }

    // MARK: - Done and Cancel

    func done() async {
        guard !isSaving, !isClosed, question == nil else { return }
        isSaving = true
        steps = []
        // A page that never answers mustn't keep the user here
        let saved = await appState.pendingSaves.within(AppState.lastSaveLimit) {
            await self.turning?.value
            return await self.save(.done)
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
            } else if errorMessage != nil {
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
        waiting.forEach { $0.answer.resume(returning: savedAll) }
        turn?.answer.resume(returning: .closed)
        turn = nil
        steps = []
        if appState.openDrawing === self { appState.openDrawing = nil }
        pages?.closePage()
    }
}
