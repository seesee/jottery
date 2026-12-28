import Foundation

@testable import Jottery

/// Stands in for the drawing page. It answers when the test says, or never.
@MainActor
final class FakeDrawingPage: DrawingPage {
    private unowned let session: DrawingSession
    let isOnScreen = true
    private(set) var opened: [(bytes: Data?, parentId: String?)] = []
    private(set) var requests: [DrawingSession.SaveReason] = []
    /// What it was told about its files: the id each was stored under, or nil.
    private(set) var outcomes: [String?] = []
    /// How it answers a request to save, by the token it was asked with.
    var answer: ((String) -> DrawingMessage?)?

    init(_ session: DrawingSession) {
        self.session = session
        session.page = self
    }

    /// Load, and take the drawing for what `kind` says.
    func open(as kind: DrawingMessage.Kind? = nil) {
        session.receive(.ready)
        let isNew = opened.last?.bytes == nil
        session.receive(.opened(token: session.token, kind: kind ?? (isNew ? .new : .drawing)))
    }

    /// Something is drawn, and `png` is the file that has it.
    func draw(_ png: Data) {
        session.receive(.dirty(token: session.token, true))
        answer = { .saved(token: $0, bytes: png.base64EncodedString()) }
    }

    func open(token: String, bytes: Data?, parentId: String?) {
        opened.append((bytes, parentId))
    }

    func requestSave(token: String, reason: DrawingSession.SaveReason) {
        requests.append(reason)
        if let message = answer?(token) { session.receive(message) }
    }

    func stored(token: String, parentId: String) {
        outcomes.append(parentId)
        answer = { .unchanged(token: $0) }
        session.receive(.dirty(token: token, false))
    }

    func storeFailed(token: String) {
        outcomes.append(nil)
    }

    func close() {}
}

/// The start of a PNG, and something to tell it by.
func testPNG(_ text: String) -> Data {
    Data([0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A]) + Data(text.utf8)
}
