import SwiftUI
import Testing
import UIKit

@testable import Jottery

/// A Drawing note in the editor, by what VoiceOver finds there.
@MainActor
@Suite(.serialized)
struct DrawingNoteViewTests {

    private struct Editor: View {
        @Environment(AppState.self) private var appState
        let id: String

        var body: some View {
            if let note = appState.displayedNote(id: id) {
                NavigationStack { NoteEditorView(note: note) }
            }
        }
    }

    private struct Shown {
        let state: AppState
        let window: UIWindow

        @MainActor func close() {
            window.isHidden = true
            window.rootViewController = nil
        }

        @MainActor var labels: [String] {
            Accessibility.elements(in: window).compactMap(\.accessibilityLabel)
        }

        @MainActor func element(_ label: String) -> NSObject? {
            Accessibility.elements(in: window).first { $0.accessibilityLabel == label }
        }
    }

    /// A note with these pages, by label, and one without a file for each of `missing`.
    private func show(
        _ labels: [String], missing: Set<String> = [], text: String = "", change: (AppState, String) throws -> Void = { _, _ in }
    ) async throws -> Shown {
        Accessibility.turnOn()
        let state = try TestVaults.makeState()
        state.keyManager.unlockWithKeyData(Data(repeating: 7, count: 32))
        state.isLocked = false
        let id = try #require(try state.createNote(syntaxLanguage: NoteType.drawing)).id
        var lines: [String] = []
        for label in labels {
            let ref = try #require(try state.addAttachment(
                to: id, data: testPNG(label), filename: "a.ink.png", mimeType: "image/png"
            ))
            lines.append(DrawingNoteText.pageLine(label: label, attachmentId: ref.id))
            if missing.contains(label) { try state.attachmentRepo?.deleteBlob(id: ref.data) }
        }
        if !text.isEmpty { lines.append(text) }
        try state.editDrawingNote(id) { _, listed in (lines.joined(separator: "\n"), listed) }
        try change(state, id)
        let window = try DrawingPageHost.window(showing: UIHostingController(rootView: Editor(id: id).environment(state)))
        return Shown(state: state, window: window)
    }

    @Test("the pages are shown in order, by number and name")
    func order() async throws {
        let shown = try await show(["One", "Two", "Three"])
        defer { shown.close() }
        let expected = ["One", "Two", "Three"].enumerated().map { "\(L.drawingPageOf($0 + 1, 3)), \($1)" }
        await waitUntil { shown.labels.contains(expected[2]) }
        #expect(shown.labels.filter(expected.contains) == expected)
        #expect(shown.labels.contains(L.drawingAddPage))
        #expect(shown.element(expected[0])?.accessibilityTraits.contains(.button) == true)
        #expect(!shown.labels.contains(L.drawingOtherText))
        // They aren't listed again below
        #expect(!shown.labels.contains { $0.contains("a.ink.png") })
    }

    @Test("a page whose file is missing says so")
    func missing() async throws {
        let shown = try await show(["One", "Two"], missing: ["Two"], text: "words")
        defer { shown.close() }
        let label = "\(L.drawingPageOf(2, 2)), Two"
        await waitUntil { shown.element(label) != nil }
        #expect(shown.element(label)?.accessibilityValue == L.inkNotSynced)
        #expect(shown.element("\(L.drawingPageOf(1, 2)), One")?.accessibilityValue != L.inkNotSynced)
        #expect(shown.labels.contains(L.drawingOtherText))
    }

    @Test("a read-only note shows its pages and no controls")
    func readOnly() async throws {
        let shown = try await show(["One", "Two"]) { state, id in try state.toggleLock(id: id) }
        defer { shown.close() }
        let label = "\(L.drawingPageOf(1, 2)), One"
        await waitUntil { shown.element(label) != nil }
        #expect(shown.element(label) != nil)
        #expect(!shown.labels.contains(L.drawingAddPage))
        #expect(shown.element(label)?.accessibilityCustomActions?.isEmpty != false)
    }

    @Test func aReadOnlyNoteIsNotToldToChangeItsType() async throws {
        let shown = try await show(["One"], text: "words") { state, id in try state.toggleLock(id: id) }
        defer { shown.close() }
        await waitUntil { shown.element("\(L.drawingPageOf(1, 1)), One") != nil }
        #expect(!shown.labels.contains(L.drawingOtherText))
        #expect(shown.labels.contains(L.drawingOtherTextReadOnly))
    }

    @Test("a page is opened on the canvas by its button")
    func opening() async throws {
        let shown = try await show(["One", "Two"])
        defer { shown.close() }
        let label = "\(L.drawingPageOf(2, 2)), Two"
        await waitUntil { shown.element(label) != nil }
        #expect(shown.element(label)?.accessibilityActivate() == true)
        await waitUntil { shown.state.openDrawing != nil }
        #expect(shown.state.openDrawing?.pages?.current == 1)
        shown.state.openDrawing?.close()
    }
}

/// What VoiceOver would find in a window.
@MainActor
enum Accessibility {
    /// SwiftUI makes its elements only while something asks for them.
    static func turnOn() {
        guard let library = dlopen("/usr/lib/libAccessibility.dylib", RTLD_NOW),
              let symbol = dlsym(library, "_AXSSetAutomationEnabled") else { return }
        typealias SetEnabled = @convention(c) (Int32) -> Void
        unsafeBitCast(symbol, to: SetEnabled.self)(1)
    }

    static func elements(in root: NSObject) -> [NSObject] {
        if root.isAccessibilityElement { return [root] }
        if (root as? UIView)?.isHidden == true || root.accessibilityElementsHidden { return [] }
        let children: [NSObject]
        if let listed = root.accessibilityElements as? [NSObject], !listed.isEmpty {
            children = listed
        } else {
            children = (root as? UIView)?.subviews ?? []
        }
        return children.flatMap(elements)
    }
}
