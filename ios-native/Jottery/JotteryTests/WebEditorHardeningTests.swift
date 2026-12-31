import SwiftUI
import Testing
import UIKit
import WebKit

@testable import Jottery

/// The calc and outliner editors show note text in a web view with a bridge that
/// can replace the note. A note can come from sync, a share or an import, so the
/// pages get the same second layer as the preview: a policy that lets nothing but
/// their own script run, nowhere to navigate, nothing kept. These run the real
/// bundles, and check that the editors still edit.
@MainActor
@Suite(.serialized)
struct WebEditorHardeningTests {

    /// What the editor is bound to, so a test can see what typing did.
    private final class Note {
        var content: String
        init(_ content: String) { self.content = content }
        var binding: Binding<String> {
            Binding(get: { self.content }, set: { self.content = $0 })
        }
    }

    @MainActor
    private struct Hosted {
        let window: UIWindow
        let webView: WKWebView

        func text(_ expression: String) async throws -> String {
            try await withCheckedThrowingContinuation { continuation in
                webView.evaluateJavaScript("String(\(expression))") { result, error in
                    if let error {
                        continuation.resume(throwing: error)
                    } else {
                        continuation.resume(returning: result as? String ?? "")
                    }
                }
            }
        }

        func wait(until script: String) async {
            let succeeded = await waitUntil { (try? await text(script)) == "true" }
            if !succeeded { Issue.record("Timed out waiting for: \(script)") }
        }
    }

    private func findWebView(in view: UIView) -> WKWebView? {
        if let webView = view as? WKWebView { return webView }
        return view.subviews.lazy.compactMap { findWebView(in: $0) }.first
    }

    /// The editor for `bundle`, once it has drawn `note`.
    private func host(_ bundle: String, _ note: Note, isReadOnly: Bool = false) async throws -> Hosted {
        let scene = try #require(UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }.first)
        let window = UIWindow(windowScene: scene)
        window.rootViewController = UIHostingController(
            rootView: WebEditorView(bundleName: bundle, content: note.binding, isReadOnly: isReadOnly)
        )
        window.makeKeyAndVisible()

        await waitUntil { findWebView(in: window) != nil }
        let hosted = Hosted(window: window, webView: try #require(findWebView(in: window)))
        let drawn = bundle == "calc"
            ? "document.querySelector('.cm-content') !== null && document.querySelector('.cm-content').innerText.trim() !== ''"
            : "document.querySelectorAll('.outliner-row').length > 0"
        await hosted.wait(until: drawn)
        return hosted
    }

    private static let starts = ["calc": "1 + 1", "outliner": "- first\n- second"]

    // MARK: - The pages

    @Test(arguments: ["calc", "outliner"])
    func thePageHasAContentSecurityPolicy(bundle: String) async throws {
        let editor = try await host(bundle, Note(try #require(Self.starts[bundle])))
        defer { editor.window.isHidden = true }

        let policy = try await editor.text(
            "document.querySelector('meta[http-equiv=\"Content-Security-Policy\"]')?.content ?? ''"
        )
        #expect(policy.contains("default-src 'none'"))
        #expect(policy.contains("script-src 'sha256-"))
        #expect(policy.contains("base-uri 'none'"))
        #expect(policy.contains("form-action 'none'"))
        #expect(!policy.contains("unsafe-eval"))
        #expect(!policy.contains("connect-src"), "nothing may be fetched: it falls to default-src")
    }

    /// As if note text had reached the page as markup. The script that is
    /// allowed runs after the refused ones, so its mark shows they had their turn.
    @Test(arguments: ["calc", "outliner"])
    func thePolicyStopsScriptThePageDidNotShipWith(bundle: String) async throws {
        let editor = try await host(bundle, Note(try #require(Self.starts[bundle])))
        defer { editor.window.isHidden = true }

        _ = try await editor.text("""
        (() => {
            const script = document.createElement('script');
            script.textContent = 'window.pwned = 1';
            document.body.appendChild(script);
            const holder = document.createElement('div');
            holder.innerHTML = '<img src="data:," onerror="window.pwned = 2">';
            document.body.appendChild(holder);
            const link = document.createElement('a');
            link.href = 'javascript:void(window.pwned = 3)';
            document.body.appendChild(link);
            link.click();
            window.checked = true;
        })()
        """)
        await editor.wait(until: "window.checked === true && document.querySelector('img') !== null && document.querySelector('img').complete")

        #expect(try await editor.text("window.pwned === undefined") == "true")
    }

    // MARK: - The web view

    @Test(arguments: ["calc", "outliner"])
    func nothingThePageStoresIsKept(bundle: String) async throws {
        let editor = try await host(bundle, Note(try #require(Self.starts[bundle])))
        defer { editor.window.isHidden = true }

        #expect(!editor.webView.configuration.websiteDataStore.isPersistent)
    }

    /// The rule the navigation delegate asks. WebKit's own action and frame
    /// objects can't be made by a test, so the delegate's three lines that read
    /// them are not run here.
    @Test(arguments: ["calc", "outliner"])
    func thePageCanOnlyBeItself(bundle: String) throws {
        let page = try #require(Bundle.main.url(forResource: bundle, withExtension: "html"))
        let other = try #require(Bundle.main.url(forResource: "preview", withExtension: "html"))
        let remote = try #require(URL(string: "https://example.com/collect?note=text"))
        func allows(_ type: WKNavigationType, _ url: URL?, main: Bool = true) -> Bool {
            WebEditorView.allowsNavigation(type, to: url, bundle: page, isMainFrame: main)
        }

        #expect(allows(.other, page))
        #expect(allows(.reload, page))

        #expect(!allows(.other, remote))
        #expect(!allows(.linkActivated, remote))
        #expect(!allows(.linkActivated, page))
        #expect(!allows(.formSubmitted, remote))
        #expect(!allows(.other, other))
        #expect(!allows(.other, URL(string: "about:blank")))
        #expect(!allows(.other, nil))
        #expect(!allows(.other, page, main: false), "a frame, or a new window")
    }

    /// Only the page itself may replace the note.
    @Test func aMessageFromAnotherFrameIsIgnored() async throws {
        let note = Note("- first")
        let editor = try await host("outliner", note)
        defer { editor.window.isHidden = true }
        let coordinator = try #require(editor.webView.navigationDelegate as? WebEditorView.Coordinator)
        let replaced = ["type": "contentChanged", "content": "- replaced"]

        coordinator.receive(replaced, fromMainFrame: false)
        #expect(note.content == "- first")

        coordinator.receive(replaced, fromMainFrame: true)
        #expect(note.content == "- replaced")
    }

    /// What was typed as the note was locked elsewhere is on its way when the editor turns read-only.
    @Test func aMessageThatWasOnItsWayStillCounts() async throws {
        let note = Note("- first")
        let editor = try await host("outliner", note, isReadOnly: true)
        defer { editor.window.isHidden = true }
        let coordinator = try #require(editor.webView.navigationDelegate as? WebEditorView.Coordinator)
        coordinator.receive(["type": "contentChanged", "content": "- first, typed"], fromMainFrame: true)
        #expect(note.content == "- first, typed")
    }

    // MARK: - Still editors

    @Test func theOutlinerStillDrawsAndTakesTyping() async throws {
        let note = Note("- first\n- second")
        let editor = try await host("outliner", note)
        defer { editor.window.isHidden = true }

        #expect(try await editor.text("document.querySelectorAll('.outliner-row').length") == "2")
        #expect(try await editor.text("document.body.innerText.includes('second')") == "true")
        #expect(try await editor.text("getComputedStyle(document.querySelector('.outliner-row')).display") == "flex",
                "its stylesheet applied")

        _ = try await editor.text("""
        (() => {
            const field = document.querySelector('.outliner-content');
            field.focus();
            return document.execCommand('insertText', false, 'typed ');
        })()
        """)
        let arrived = await waitUntil { note.content.contains("typed") }
        #expect(arrived)
        #expect(note.content.contains("second"))
    }

    @Test func theCalcEditorStillWorksOutAndTakesTyping() async throws {
        let note = Note("40 + 2")
        let editor = try await host("calc", note)
        defer { editor.window.isHidden = true }

        await editor.wait(until: "document.querySelectorAll('.cm-calc-result').length === 1")
        #expect(try await editor.text("document.body.innerText.includes('42')") == "true")
        #expect(try await editor.text("getComputedStyle(document.querySelector('.cm-content')).whiteSpace") != "normal",
                "the editor's stylesheet applied")

        _ = try await editor.text("""
        (() => {
            document.querySelector('.cm-content').focus();
            return document.execCommand('insertText', false, '100 + ');
        })()
        """)
        let arrived = await waitUntil { note.content.contains("100 + ") }
        #expect(arrived)
        await editor.wait(until: "document.body.innerText.includes('142')")
    }

    @Test func aReadOnlyEditorStillShowsTheNote() async throws {
        let note = Note("- first\n- second")
        let editor = try await host("outliner", note, isReadOnly: true)
        defer { editor.window.isHidden = true }

        #expect(try await editor.text("document.querySelectorAll('.outliner-row').length") == "2")
        #expect(note.content == "- first\n- second")
    }
}
