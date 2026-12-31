import SwiftUI
import Testing
import UIKit
import WebKit

@testable import Jottery

// The real editor in a window, for tests that type into it.

@Observable
final class EditorPresence {
    var isShown = true
    /// Set once SwiftUI has taken the editor away, which is what saves it.
    var didDisappear = false
}

/// Lets SwiftUI catch up. Several short sleeps rather than one long one: each
/// needs the main actor back, so a stalled actor can't use up the whole wait
/// before the run loop has turned.
private func settle() async {
    for _ in 0..<6 {
        try? await Task.sleep(for: .milliseconds(50))
    }
}

private struct EditorHost: View {
    let appState: AppState
    /// Without one, the note that is selected, as in the app.
    let noteId: String?
    let presence: EditorPresence

    var body: some View {
        Group {
            if presence.isShown, let id = noteId ?? appState.selectedNoteId, let note = appState.displayedNote(id: id) {
                NoteEditorView(note: note)
                    .onDisappear { presence.didDisappear = true }
            }
        }
        .environment(appState)
    }
}

@MainActor
struct OpenEditor {
    let window: UIWindow
    let presence: EditorPresence

    /// Types into the real text view, as the keyboard would, once the editor
    /// has the note's text and takes input, which is when a person could.
    func typeText(_ text: String) async throws {
        await waitUntil { editorView(in: window)?.isEditable == true }
        try await typeTextAtOnce(text)
    }

    /// Types without waiting for the note's text to reach the text view.
    func typeTextAtOnce(_ text: String) async throws {
        // Layout can take a moment while other tests share the main thread.
        await waitUntil { firstTextInput(in: window) != nil }
        let textView = try #require(firstTextInput(in: window))
        textView.becomeFirstResponder()
        await waitUntil { textView.isFirstResponder }
        let before = shownText
        (textView as? UIKeyInput)?.insertText(text)
        await waitUntil { shownText != before }
        await settle()
    }

    /// Types in this very turn, before the views have heard of what else has happened in it.
    func typeTextInThisTurn(_ text: String) throws {
        try #require(firstTextInput(in: window) as? UIKeyInput).insertText(text)
    }

    /// Puts `text` in place of all there is, as Select All and Paste would.
    func replaceAll(with text: String) throws {
        let input = try #require(firstTextInput(in: window) as? UITextInput)
        let all = try #require(input.textRange(from: input.beginningOfDocument, to: input.endOfDocument))
        input.replace(all, withText: text)
    }

    /// What the text view holds.
    var shownText: String? {
        guard let input = firstTextInput(in: window) as? UITextInput,
              let all = input.textRange(from: input.beginningOfDocument, to: input.endOfDocument) else {
            return nil
        }
        return input.text(in: all)
    }

    /// The page of a calc or outliner note.
    var webView: WKWebView? { webView(in: window) }

    func pageShows(_ text: String) async -> Bool {
        guard let webView else { return false }
        return await withCheckedContinuation { continuation in
            webView.evaluateJavaScript("document.body.innerText") { shown, _ in
                continuation.resume(returning: (shown as? String)?.contains(text) == true)
            }
        }
    }

    private func webView(in view: UIView) -> WKWebView? {
        if let webView = view as? WKWebView { return webView }
        return view.subviews.lazy.compactMap { webView(in: $0) }.first
    }

    /// Waits for a change from outside to reach the text view.
    func waitToShow(_ text: String) async {
        await waitUntil { shownText == text }
    }

    private func editorView(in view: UIView) -> EditorTextView? {
        if let editor = view as? EditorTextView { return editor }
        return view.subviews.lazy.compactMap { editorView(in: $0) }.first
    }

    private func firstTextInput(in view: UIView) -> UIView? {
        if view is UITextInput, !(view is UITextField) { return view }
        return view.subviews.lazy.compactMap { firstTextInput(in: $0) }.first
    }

    /// Leaving the note is what saves anything the editor thinks has changed.
    func leave() async {
        presence.isShown = false
        await waitUntil { presence.didDisappear }
        window.isHidden = true
    }
}

@MainActor
func openEditor(_ noteId: String?, in state: AppState) async -> OpenEditor {
    let presence = EditorPresence()
    // Attached to the app's scene: without one, nothing lays out.
    let scene = UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }.first
    let window = scene.map { UIWindow(windowScene: $0) } ?? UIWindow(frame: UIScreen.main.bounds)
    window.rootViewController = UIHostingController(
        rootView: EditorHost(appState: state, noteId: noteId, presence: presence)
    )
    window.makeKeyAndVisible()
    let editor = OpenEditor(window: window, presence: presence)
    await waitUntil { editor.shownText != nil || editor.webView != nil }
    return editor
}
