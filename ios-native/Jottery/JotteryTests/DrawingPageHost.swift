import Foundation
import SwiftUI
import Testing
import UIKit
import WebKit

@testable import Jottery

/// The shipped drawing page in a window of its own, for tests.
@MainActor
struct DrawingPageHost {
    let window: UIWindow
    let webView: WKWebView

    static func window(showing controller: UIViewController) throws -> UIWindow {
        let scene = try #require(UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }.first)
        let window = UIWindow(windowScene: scene)
        window.rootViewController = controller
        window.makeKeyAndVisible()
        return window
    }

    static func findWebView(in view: UIView) -> WKWebView? {
        if let webView = view as? WKWebView { return webView }
        return view.subviews.lazy.compactMap { findWebView(in: $0) }.first
    }

    /// As the app shows it, for `session`. Returns once there's a canvas, or it closed.
    static func show(_ session: DrawingSession, in state: AppState) async throws -> DrawingPageHost {
        let window = try window(showing: UIHostingController(
            rootView: DrawingCanvasScreen(session: session).environment(state)
        ))
        await waitUntil { findWebView(in: window) != nil }
        let host = DrawingPageHost(window: window, webView: try #require(findWebView(in: window)))
        if await !waitUntil({ session.isOpen || session.isClosed }) { Issue.record("The page never opened") }
        // The room for the home indicator comes some 50 ms later, and moves the paper: a
        // stroke that is under way then has a step in it
        let bottom = window.safeAreaInsets.bottom
        await waitUntil {
            if session.isClosed { return true }
            let below = "innerHeight - document.getElementById('canvas').getBoundingClientRect().bottom"
            return (try? await host.run("Math.abs(\(below) - \(bottom)) < 1")) == "true"
        }
        if !session.isClosed { await host.canMakePictures() }
        return host
    }

    /// Waits until WebKit can turn a canvas into a picture, which its GPU process does. On a slow machine, where that has
    /// only just been started for the first page, it can leave WebKit without an answer for 15 seconds. The canvas then has
    /// no picture to give, and the app rightly says that the drawing couldn't be saved and can be tried again.
    func canMakePictures() async {
        let isMade = await waitUntil {
            let made = try? await webView.callAsyncJavaScript("""
            const canvas = document.createElement('canvas');
            canvas.width = canvas.height = 400;
            canvas.getContext('2d').fillRect(0, 0, 400, 400);
            const picture = await new Promise(resolve => canvas.toBlob(resolve, 'image/png'));
            canvas.width = 0;
            return picture !== null;
            """, contentWorld: .page)
            return made as? Bool == true
        }
        if !isMade { Issue.record("WebKit never made a picture") }
    }

    func close() {
        window.isHidden = true
        window.rootViewController = nil
    }

    @discardableResult
    func run(_ script: String) async throws -> String {
        try await withCheckedThrowingContinuation { continuation in
            webView.evaluateJavaScript("String(\(script))") { result, error in
                if let error {
                    continuation.resume(throwing: error)
                } else {
                    continuation.resume(returning: result as? String ?? "")
                }
            }
        }
    }

    /// Waits until this many frames have been drawn. Ends early if the page is taken off
    /// the screen, as none comes after that.
    func frames(_ count: Int = 3) async throws {
        try await run("(() => { window.drawn = 0; const f = () => { if (++drawn < \(count)) requestAnimationFrame(f) }; requestAnimationFrame(f) })()")
        await waitUntil {
            if webView.window == nil { return true }
            return (try? await run("drawn >= \(count)")) == "true"
        }
    }

    /// Whether the canvas shows paper there, in points from its top left. What is
    /// beside the page is transparent or grey.
    func hasPaper(x: String, y: String) async throws -> Bool {
        try await run("""
        (() => {
          const canvas = document.querySelector('canvas'), box = canvas.getBoundingClientRect();
          const { width: w, height: h } = box;
          const at = [Math.floor((\(x)) * canvas.width / w), Math.floor((\(y)) * canvas.height / h)];
          return canvas.getContext('2d').getImageData(...at, 1, 1).data.every(part => part > 250);
        })()
        """) == "true"
    }

    /// Where the paper ends, in points from the top of the canvas.
    func paperBottom() async throws -> Double {
        let text = try await run("""
        (() => {
          const canvas = document.querySelector('canvas'), context = canvas.getContext('2d');
          const column = context.getImageData(canvas.width - 6, 0, 1, canvas.height).data;
          let last = 0;
          for (let y = 0; y < canvas.height; y++) {
            if (column.slice(4 * y, 4 * y + 4).every(part => part > 250)) last = y + 1;
          }
          return last * canvas.getBoundingClientRect().height / canvas.height;
        })()
        """)
        return try #require(Double(text))
    }

    /// How high the page is when it's as wide as the canvas.
    func wholePaperHeight() async throws -> Double {
        try #require(Double(try await run("document.querySelector('canvas').getBoundingClientRect().width * 1.414")))
    }

    /// Runs a script that draws, and returns false as long as the canvas isn't laid out.
    /// When the insets change, its box has its new size a moment before the page hears of
    /// it, and a stroke in between lands elsewhere. So the check is in the same script.
    private func onceLaidOut(_ script: String) async throws {
        try await run("""
        window.isLaidOut = (canvas, box) =>
          box.width > 0 && Math.abs(canvas.height / box.height - canvas.width / box.width) < 0.05
        """)
        let hasRun = await waitUntil { (try? await run(script)) == "true" }
        try #require(hasRun, "The canvas was never laid out")
    }

    /// Writes on with a pen past the bottom of the paper, which is as wide as the canvas.
    func strokeOffTheBottom() async throws {
        try await onceLaidOut(Self.offTheBottom)
    }

    /// The same, with the pen down again for part of a `longStroke` before the app can
    /// have heard of it.
    func strokeOffTheBottom(thenLongStroke range: Range<Int>) async throws {
        try await onceLaidOut("\(Self.offTheBottom) && \(Self.long(range))")
    }

    /// A stroke of 41 points, of which this draws those in `range`. The pen comes down
    /// with the first and lifts with the last.
    func longStroke(_ range: Range<Int>) async throws {
        try await onceLaidOut(Self.long(range))
    }

    private static let offTheBottom = """
        (() => {
          const canvas = document.querySelector('.ink-top');
          const box = canvas.getBoundingClientRect();
          if (!isLaidOut(canvas, box)) return false;
          const bottom = box.top + box.width * 1.414;
          const send = (type, y, buttons) => canvas.dispatchEvent(new PointerEvent(type, {
            pointerId: 1, pointerType: 'pen', isPrimary: true, bubbles: true, cancelable: true,
            clientX: box.left + box.width / 2, clientY: y,
            button: type === 'pointermove' ? -1 : 0, buttons, pressure: buttons ? 0.5 : 0,
          }));
          send('pointerdown', bottom - 60, 1);
          for (let y = bottom - 50; y <= bottom + 40; y += 10) send('pointermove', y, 1);
          send('pointerup', bottom + 40, 0);
          return true;
        })()
        """

    private static func long(_ range: Range<Int>) -> String {
        """
        (() => {
          const canvas = document.querySelector('.ink-top');
          const box = canvas.getBoundingClientRect();
          if (!isLaidOut(canvas, box)) return false;
          for (let i = \(range.lowerBound); i < \(range.upperBound); i++) {
            const isLast = i === 40;
            const type = i === 0 ? 'pointerdown' : isLast ? 'pointerup' : 'pointermove';
            canvas.dispatchEvent(new PointerEvent(type, {
              pointerId: 1, pointerType: 'pen', isPrimary: true, bubbles: true, cancelable: true,
              clientX: box.left + 40 + i * 6, clientY: box.top + 100 + (i % 2) * 12,
              button: type === 'pointermove' ? -1 : 0, buttons: isLast ? 0 : 1, pressure: isLast ? 0 : 0.5,
            }));
          }
          return true;
        })()
        """
    }

    /// Draws with a pen. Without lifting it, the stroke is still in progress.
    func stroke(at y: Double = 0.3, lifting: Bool = true) async throws {
        try await onceLaidOut("""
        (() => {
          const canvas = document.querySelector('.ink-top');
          const box = canvas.getBoundingClientRect();
          if (!isLaidOut(canvas, box)) return false;
          const send = (type, x, y, buttons) => canvas.dispatchEvent(new PointerEvent(type, {
            pointerId: 1, pointerType: 'pen', isPrimary: true, bubbles: true, cancelable: true,
            clientX: box.left + box.width * x, clientY: box.top + box.height * y,
            button: type === 'pointermove' ? -1 : 0, buttons, pressure: buttons ? 0.5 : 0,
          }));
          send('pointerdown', 0.3, \(y), 1);
          for (let i = 1; i <= 10; i++) send('pointermove', 0.3 + i * 0.03, \(y) + (i % 3) * 0.02, 1);
          if (\(lifting)) send('pointerup', 0.6, \(y) + 0.02, 0);
          return true;
        })()
        """)
    }
}

/// The page with nothing behind it: what it's told is up to the test, and what it says
/// is kept.
@MainActor
final class RawDrawingPage: NSObject, WKScriptMessageHandler {
    let host: DrawingPageHost
    private(set) var messages: [DrawingMessage] = []
    /// It also speaks of them when a pen first touches it, as fingers don't draw then.
    var leavesOutTools = false

    static func load() async throws -> RawDrawingPage {
        let controller = UIViewController()
        let page = RawDrawingPage(window: try DrawingPageHost.window(showing: controller), controller: controller)
        let url = try #require(DrawingCanvasView.bundleURL)
        page.host.webView.loadFileURL(url, allowingReadAccessTo: url)
        await waitUntil { page.messages == [.ready] }
        // Before the wait, or what the page says by itself meanwhile would never be noticed
        page.messages = []
        await page.host.canMakePictures()
        return page
    }

    private init(window: UIWindow, controller: UIViewController) {
        let webView = WKWebView(frame: UIScreen.main.bounds)
        controller.view.addSubview(webView)
        host = DrawingPageHost(window: window, webView: webView)
        super.init()
        webView.configuration.userContentController.add(self, name: "bridge")
    }

    func close() {
        host.webView.configuration.userContentController.removeScriptMessageHandler(forName: "bridge")
        host.close()
    }

    func userContentController(_ controller: WKUserContentController, didReceive message: WKScriptMessage) {
        if let message = DrawingMessage(message.body) {
            if leavesOutTools, case .tools = message { return }
            messages.append(message)
        } else {
            Issue.record("The app doesn't know this message: \(message.body)")
        }
    }

    /// The next `count` messages, once they've come.
    func next(_ count: Int = 1) async -> [DrawingMessage] {
        await waitUntil { messages.count >= count }
        defer { messages.removeAll() }
        return messages
    }

    /// What has come so far.
    func takeMessages() -> [DrawingMessage] {
        defer { messages.removeAll() }
        return messages
    }

    func open(
        _ token: String, bytes: Data?, isPage: Bool = false, paper: String? = nil, carry: String = "null"
    ) async throws {
        let base64 = bytes.map { "'\($0.base64EncodedString())'" } ?? "null"
        try await host.run("""
        bridge.open({token:'\(token)',bytes:\(base64),parentId:null,labels:{},locale:'en-GB',dark:false,\
        readOnly:false,touchOnly:true,isPage:\(isPage),paper:\(paper.map { "'\($0)'" } ?? "null"),carry:\(carry)})
        """)
    }
}

/// The strokes in a drawing's file, read here and not by the page (docs/ink-format.md).
struct InkInFile: Decodable {
    struct Stroke: Decodable {
        let id: String
        let pts: [Int]
        var points: Int { pts.count / 4 }
    }
    struct Page: Decodable { let paper: String }
    let page: Page
    let strokes: [Stroke]
    let parent: String?

    static func read(_ png: Data) throws -> InkInFile {
        let bytes = [UInt8](png)
        var position = 8
        while position + 8 <= bytes.count {
            let length = bytes[position..<position + 4].reduce(0) { $0 << 8 | Int($1) }
            let start = position + 8
            if bytes[position + 4..<start].elementsEqual("joIK".utf8) {
                // A version byte, then a zlib stream, whose two-byte header Foundation doesn't take
                let deflated = Data(bytes[start + 3..<start + length])
                let json = try (deflated as NSData).decompressed(using: .zlib)
                return try JSONDecoder().decode(InkInFile.self, from: json as Data)
            }
            position = start + length + 4
        }
        throw CocoaError(.fileReadCorruptFile)
    }
}
