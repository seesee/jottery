import Foundation

/// What the drawing page can be told (`webview-bundles/src/bridge.ts`).
@MainActor
protocol DrawingPage: AnyObject {
    var isOnScreen: Bool { get }
    /// `bytes` is nil for a new drawing.
    func open(token: String, bytes: Data?, parentId: String?)
    func requestSave(token: String, reason: DrawingSession.SaveReason)
    /// The answers to the file it sent last.
    func stored(token: String, parentId: String)
    func storeFailed(token: String)
    /// Its session is over: let go of everything.
    func close()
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
        default: return nil
        }
    }

    var token: String? {
        switch self {
        case .ready: nil
        case .opened(let token, _), .dirty(let token, _), .saved(let token, _), .unchanged(let token),
             .saveFailed(let token, _), .done(let token), .cancel(let token): token
        }
    }
}

/// A drawing while it's on the canvas: what the page says, what is stored, and when
/// the canvas may close. The page draws and makes the file, `OpenDrawing` decides
/// where that goes, and the screen shows what is here.
@MainActor @Observable
final class DrawingSession: Identifiable {

    enum SaveReason: String { case done, background, lock }

    /// What to ask before Cancel leaves everything as it was: whether to discard what
    /// was never saved, to remove a new drawing that the note got meanwhile, or to go
    /// back to the one it had.
    enum CancelQuestion { case discard, remove, restore }

    private enum Phase { case starting, opening, drawing }

    /// Names this drawing to the page. A message with another is about one closed since.
    let token = UUID().uuidString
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
    @ObservationIgnored private let drawing: OpenDrawing
    /// Of the Drawing note, if it is one.
    @ObservationIgnored let pages: DrawingPages?
    /// The file as it was opened. Nil for a new drawing.
    @ObservationIgnored private let opening: Data?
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
            page?.open(token: token, bytes: opening, parentId: drawing.attachment?.id)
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
        case .saved, .unchanged, .saveFailed: break
        case .done: Task { await done() }
        case .cancel: cancel()
        }
    }

    private func opened(as kind: DrawingMessage.Kind) {
        guard phase == .opening else { return }
        switch kind {
        case .new where isNew, .drawing where !isNew:
            phase = .drawing
            return
        case .newer:
            if let attachment = drawing.attachment { appState.closedDrawings[attachment.id] = .newer }
            appState.reportWhenSeen(L.inkNewer)
        case .tooDetailed:
            if let attachment = drawing.attachment { appState.closedDrawings[attachment.id] = .tooDetailed }
            appState.reportWhenSeen(L.inkTooDetailed)
        case .plain, .new, .drawing:
            if let attachment = drawing.attachment { appState.notDrawings.insert(attachment.id) }
            appState.reportWhenSeen(L.inkOnlyPicture)
        }
        close()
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

    // MARK: - Done and Cancel

    func done() async {
        guard !isSaving, !isClosed, question == nil else { return }
        isSaving = true
        // A page that never answers mustn't keep the user here
        let saved = await appState.pendingSaves.within(AppState.lastSaveLimit) { await self.save(.done) }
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
        if hasStored {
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
        if appState.openDrawing === self { appState.openDrawing = nil }
        pages?.closePage()
    }
}
