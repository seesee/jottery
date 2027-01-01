import SwiftUI
import Testing
import UIKit
import WebKit

@testable import Jottery

/// The canvas as `MainView` presents it, among everything else that view presents.
/// Whatever comes up, what is drawn stays: SwiftUI closes a full-screen cover without
/// a word to make room for an alert.
@MainActor
@Suite(.serialized)
struct DrawingPresentationTests {

    @MainActor
    private struct Opened {
        let state: AppState
        let noteId: String
        let window: UIWindow

        var top: UIViewController? {
            var controller = window.rootViewController
            while let next = controller?.presentedViewController { controller = next }
            return controller
        }

        /// The canvas on the screen, if there is one.
        var canvas: WKWebView? {
            window.rootViewController?.presentedViewController.flatMap { DrawingPageHost.findWebView(in: $0.view) }
        }

        func close() {
            window.isHidden = true
            window.rootViewController = nil
        }

        /// Open a new drawing, once the canvas is there to draw on.
        func draw() async throws -> (session: DrawingSession, page: DrawingPageHost) {
            state.insertDrawing(in: noteId, at: nil)
            let session = try #require(state.openDrawing)
            await waitUntil { session.isOpen && canvas?.window != nil }
            let page = DrawingPageHost(window: window, webView: try #require(canvas))
            await page.canMakePictures()
            return (session, page)
        }

        func attachmentCount() -> Int? { state.displayedNote(id: noteId)?.attachments.count }
    }

    /// Sees the view that it is in leave the screen. The canvas can be back within a
    /// frame or two, and a look every so often would miss that it had gone.
    private final class Departure: UIView {
        private(set) var hasHappened = false

        override func didMoveToWindow() {
            super.didMoveToWindow()
            if window == nil { hasHappened = true }
        }
    }

    private func openMainView() async throws -> Opened {
        let state = try TestVaults.makeState()
        state.keyManager.unlockWithKeyData(Data(repeating: 7, count: 32))
        state.isLocked = false
        state.isFirstLaunch = false
        state.holdBackgroundTime = { {} }
        let id = try #require(try state.createNote(content: "text")).id
        state.selectedNoteId = nil
        let window = try DrawingPageHost.window(showing: UIHostingController(rootView: MainView().environment(state)))
        return Opened(state: state, noteId: id, window: window)
    }

    enum Alert: CaseIterable, Sendable {
        case passwordForAccountKey, merge, removedByServer, faceID, notice

        @MainActor func raise(in state: AppState) {
            switch self {
            case .passwordForAccountKey: state.needsNotesPasswordForAccountKey = true
            case .merge: state.pendingAccountKeyMerge = PendingAccountKeyMerge(accountKey: Data(), notesPassword: "x")
            case .removedByServer: state.notesRemovedByServer = ["x"]
            case .faceID: state.offersFaceID = true
            case .notice: state.accountKeyNotice = .passwordMatchesAccount
            }
        }
    }

    @Test(arguments: Alert.allCases)
    func anAlertWaitsForTheDrawingToClose(alert: Alert) async throws {
        let opened = try await openMainView()
        defer { opened.close() }
        let (session, page) = try await opened.draw()
        try await page.stroke()
        await waitUntil { session.isDirty }

        alert.raise(in: opened.state)
        // Long enough for an alert to have come up
        try await page.frames(90)

        #expect(opened.canvas === page.webView)
        #expect(!(opened.top is UIAlertController))
        #expect(opened.state.openDrawing === session)

        await session.done()
        #expect(session.isClosed)
        #expect(opened.attachmentCount() == 1)
        await waitUntil { opened.top is UIAlertController }
        #expect(opened.top is UIAlertController, "it waited, and wasn't dropped")
    }

    /// Something that nobody thought of takes the canvas off the screen.
    @Test(arguments: ["a sheet", "UIKit"])
    func aCanvasThatIsTakenAwayComesBackWithItsStrokes(by what: String) async throws {
        let opened = try await openMainView()
        defer { opened.close() }
        let (session, page) = try await opened.draw()
        try await page.stroke()
        await waitUntil { session.isDirty }
        let departure = Departure()
        page.webView.addSubview(departure)

        if what == "UIKit" {
            opened.window.rootViewController?.dismiss(animated: false)
        } else {
            opened.state.presentedSheet = .settings
        }
        #expect(await waitUntil { departure.hasHappened })
        if what != "UIKit" { opened.state.presentedSheet = nil }

        await waitUntil { opened.canvas === page.webView }
        #expect(opened.canvas === page.webView)
        #expect(opened.state.openDrawing === session)
        #expect(session.isDirty)
        await session.done()
        #expect(session.isClosed)
        #expect(opened.attachmentCount() == 1)
    }

    @Test(arguments: ["a sheet", "UIKit"])
    func aDrawingOpenedUnderASheetDoesNotBlockTheNext(sheet: String) async throws {
        let opened = try await openMainView()
        defer { opened.close() }
        let controller = UIViewController()
        if sheet == "UIKit" {
            opened.window.rootViewController?.present(controller, animated: false)
        } else {
            opened.state.presentedSheet = .settings
        }
        await waitUntil { opened.window.rootViewController?.presentedViewController != nil }

        opened.state.insertDrawing(in: opened.noteId, at: nil)
        // Either it takes the sheet's place, or it's given up
        await waitUntil { opened.state.openDrawing == nil || opened.canvas != nil }
        #expect(opened.state.openDrawing == nil || opened.canvas != nil)
        opened.state.openDrawing?.close()

        opened.state.presentedSheet = nil
        if sheet == "UIKit" { controller.dismiss(animated: false) }
        await waitUntil { opened.window.rootViewController?.presentedViewController == nil }
        let (session, _) = try await opened.draw()
        #expect(session.isOpen)
    }

    /// The insets of the notch and the home indicator come after the page has opened.
    @Test func aDrawingOpensAtTheTopOfItsPage() async throws {
        let opened = try await openMainView()
        defer { opened.close() }
        let (_, page) = try await opened.draw()
        try await page.frames(30)

        let bottom = try await page.paperBottom()
        let whole = try await page.wholePaperHeight()
        #expect(abs(bottom - whole) < 3, "the paper ends at \(bottom), and is \(whole) high")
    }
}
