import SwiftUI
import UIKit
import WebKit

/// The drawing page (`webview-bundles/src/draw`) in a web view. It carries messages
/// between the page and a `DrawingSession`, and decides nothing itself.
///
/// Hardened as `WebEditorView` is: a drawing can come from the server.
struct DrawingCanvasView: UIViewRepresentable {
    let session: DrawingSession

    @Environment(\.colorScheme) private var colorScheme

    static var bundleURL: URL? {
        Bundle.main.url(forResource: "draw", withExtension: "html")
    }

    /// The session's own page if it has one: this view is a new one after something
    /// took the canvas off the screen.
    func makeCoordinator() -> Coordinator {
        session.page as? Coordinator ?? Coordinator(session: session)
    }

    func makeUIView(context: Context) -> WKWebView {
        if let webView = context.coordinator.webView { return webView }

        let contentController = WKUserContentController()
        contentController.add(context.coordinator, name: "bridge")

        let config = WKWebViewConfiguration()
        config.userContentController = contentController
        // Nothing a drawing does may outlive the canvas, or reach another's.
        config.websiteDataStore = .nonPersistent()

        let webView = WKWebView(frame: .zero, configuration: config)
        webView.isOpaque = false
        webView.backgroundColor = .clear
        webView.navigationDelegate = context.coordinator
        // Every touch is for the page, which scrolls and zooms its paper itself. It
        // also keeps clear of the notch itself, so nothing is to be inset twice.
        webView.allowsLinkPreview = false
        webView.allowsBackForwardNavigationGestures = false
        webView.scrollView.backgroundColor = .clear
        webView.scrollView.isScrollEnabled = false
        webView.scrollView.bounces = false
        webView.scrollView.pinchGestureRecognizer?.isEnabled = false
        webView.scrollView.contentInsetAdjustmentBehavior = .never

        // A double tap on the Pencil, or a squeeze, changes the tool
        let pencil = UIPencilInteraction()
        pencil.delegate = context.coordinator
        webView.addInteraction(pencil)

        context.coordinator.webView = webView
        context.coordinator.isDark = colorScheme == .dark
        session.page = context.coordinator

        // A single file, so it needs to read nothing else from the app.
        if let url = Self.bundleURL {
            webView.loadFileURL(url, allowingReadAccessTo: url)
        }
        return webView
    }

    func updateUIView(_ webView: WKWebView, context: Context) {
        context.coordinator.setTheme(isDark: colorScheme == .dark)
    }

    // MARK: - Coordinator

    @MainActor
    final class Coordinator: NSObject, WKScriptMessageHandler, WKNavigationDelegate, UIPencilInteractionDelegate,
        DrawingPage {
        private let session: DrawingSession
        /// It holds this in turn, until `close()`.
        fileprivate(set) var webView: WKWebView?
        var isDark = false
        private var isReady = false

        init(session: DrawingSession) {
            self.session = session
        }

        // MARK: From the page

        func userContentController(
            _ userContentController: WKUserContentController,
            didReceive message: WKScriptMessage
        ) {
            guard message.frameInfo.isMainFrame, let message = DrawingMessage(message.body) else { return }
            if message == .ready { isReady = true }
            session.receive(message)
        }

        func webViewWebContentProcessDidTerminate(_ webView: WKWebView) {
            session.pageDied()
        }

        /// The first load of the bundle, and nothing else: no link, script or dropped
        /// file may take the page away, with what is drawn on it.
        func webView(
            _ webView: WKWebView,
            decidePolicyFor navigationAction: WKNavigationAction,
            decisionHandler: @escaping @MainActor @Sendable (WKNavigationActionPolicy) -> Void
        ) {
            let allowed = !isReady && WebEditorView.allowsNavigation(
                navigationAction.navigationType,
                to: navigationAction.request.url,
                bundle: DrawingCanvasView.bundleURL,
                isMainFrame: navigationAction.targetFrame?.isMainFrame ?? false
            )
            decisionHandler(allowed ? .allow : .cancel)
        }

        // MARK: To the page

        var isOnScreen: Bool { webView?.window != nil }

        func close() {
            webView?.configuration.userContentController.removeScriptMessageHandler(forName: "bridge")
            webView = nil
        }

        func setTheme(isDark: Bool) {
            guard isDark != self.isDark else { return }
            self.isDark = isDark
            if isReady, let webView { callJS(webView, "bridge.setTheme(\(isDark))") }
        }

        func open(_ opening: DrawingOpening) {
            call("open", [
                "token": opening.token,
                "bytes": opening.bytes?.base64EncodedString() ?? NSNull(),
                "parentId": opening.parentId ?? NSNull(),
                "isPage": opening.isPage,
                "paper": opening.paper ?? NSNull(),
                "carry": opening.carry.flatMap { try? JSONSerialization.jsonObject(with: $0) } ?? NSNull(),
                "labels": L.inkPageLabels,
                "locale": Locale.current.identifier(.bcp47),
                "dark": isDark,
                "readOnly": false,
                // The system has it on once a Pencil was paired, and off where there's
                // none. Then a finger draws, unless the user says otherwise.
                "touchOnly": !UIPencilInteraction.prefersPencilOnlyDrawing,
            ])
        }

        func requestSave(token: String, reason: DrawingSession.SaveReason) {
            call("requestSave", ["token": token, "reason": reason.rawValue])
        }

        func stored(token: String, parentId: String) {
            call("stored", ["token": token, "parentId": parentId])
        }

        func storeFailed(token: String) {
            call("storeFailed", ["token": token])
        }

        // MARK: The Pencil

        /// Before iOS 17.5, which calls the one below.
        func pencilInteractionDidTap(_ interaction: UIPencilInteraction) {
            pencil(PencilSwitch(UIPencilInteraction.preferredTapAction))
        }

        @available(iOS 17.5, *)
        func pencilInteraction(_ interaction: UIPencilInteraction, didReceiveTap tap: UIPencilInteraction.Tap) {
            pencil(PencilSwitch(UIPencilInteraction.preferredTapAction))
        }

        @available(iOS 17.5, *)
        func pencilInteraction(_ interaction: UIPencilInteraction, didReceiveSqueeze squeeze: UIPencilInteraction.Squeeze) {
            // Once, as the fingers let go
            guard squeeze.phase == .ended else { return }
            pencil(PencilSwitch(UIPencilInteraction.preferredSqueezeAction))
        }

        /// The page keeps to its tool while a stroke is being drawn.
        func pencil(_ change: PencilSwitch?) {
            guard let change, isReady else { return }
            call("switchTool", ["to": change.rawValue])
        }

        /// As JSON, so that nothing in the argument can be taken for script.
        private func call(_ function: String, _ argument: [String: Any]) {
            guard let webView, let data = try? JSONSerialization.data(withJSONObject: argument) else { return }
            callJS(webView, "bridge.\(function)(\(String(decoding: data, as: UTF8.self)))")
        }
    }
}

/// What a double tap on the Pencil, or a squeeze, does on the canvas.
enum PencilSwitch: String {
    /// To the eraser, or from an eraser back to what was in the hand.
    case eraser
    /// To the tool before this one.
    case previous

    /// What the user chose in Settings, as far as the canvas has it. The canvas has no
    /// palette to bring up, so those choices switch to the eraser too. Nil if the Pencil
    /// is to do nothing here: it is off, or the system runs a shortcut with it.
    init?(_ action: UIPencilPreferredAction) {
        if #available(iOS 17.5, *), action == .runSystemShortcut { return nil }
        switch action {
        case .ignore: return nil
        case .switchPrevious: self = .previous
        default: self = .eraser
        }
    }
}
