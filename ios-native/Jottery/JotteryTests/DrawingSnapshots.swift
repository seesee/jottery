import Foundation
import SwiftUI
import Testing
import UIKit

@testable import Jottery

/// Pictures of the canvas and the ways in to it, to look at. Run with
/// `TEST_RUNNER_INK_SHOTS=<folder>` in xcodebuild's environment; skipped otherwise.
@MainActor
@Suite(.serialized, .enabled(if: ProcessInfo.processInfo.environment["INK_SHOTS"] != nil))
struct DrawingSnapshots {
    private static let phone = CGSize(width: 402, height: 874)
    private static let small = CGSize(width: 375, height: 667)

    private func makeState() throws -> AppState {
        let state = try TestVaults.makeState()
        state.keyManager.unlockWithKeyData(Data(repeating: 7, count: 32))
        state.isLocked = false
        state.isFirstLaunch = false
        state.holdBackgroundTime = { {} }
        let never = AsyncGate()
        state.waitOutErrorMessage = { _ in await never.wait() }
        return state
    }

    private func shoot(_ window: UIWindow, _ name: String) throws {
        window.layoutIfNeeded()
        let image = UIGraphicsImageRenderer(bounds: window.bounds).image { _ in
            window.drawHierarchy(in: window.bounds, afterScreenUpdates: true)
        }
        let path = try #require(ProcessInfo.processInfo.environment["INK_SHOTS"])
        let folder = URL(fileURLWithPath: path)
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        let png = try #require(image.pngData())
        try png.write(to: folder.appendingPathComponent("\(name).png"))
    }

    private func findEditor(in view: UIView) -> EditorTextView? {
        view as? EditorTextView ?? view.subviews.lazy.compactMap { findEditor(in: $0) }.first
    }

    /// Until what the page was told has been drawn.
    private func settle(_ host: DrawingPageHost) async throws {
        try await host.run("(() => { window.frames2 = 0; const f = () => { if (++frames2 < 6) requestAnimationFrame(f) }; f() })()")
        await waitUntil { (try? await host.run("frames2 >= 6")) == "true" }
    }

    @Test(arguments: [false, true])
    func theCanvas(isDark: Bool) async throws {
        let state = try makeState()
        let note = try #require(try state.createNote(content: "text"))
        let file = try #require(InkFixture.data("valid.ink.png"))
        let ref = try #require(try state.addAttachment(
            to: note.id, data: file, filename: "a.ink.png", mimeType: "image/png"
        ))
        await state.editDrawing(ref.id, in: note.id)
        let session = try #require(state.openDrawing)
        let host = try await DrawingPageHost.show(session, in: state)
        defer { host.close() }
        let theme = isDark ? "dark" : "light"
        host.window.overrideUserInterfaceStyle = isDark ? .dark : .light

        let sizes = [("portrait", Self.phone), ("small", Self.small),
                     ("landscape", CGSize(width: Self.phone.height, height: Self.phone.width))]
        for (name, size) in sizes {
            host.window.frame = CGRect(origin: .zero, size: size)
            host.window.layoutIfNeeded()
            await waitUntil { (try? await host.run("innerWidth")) == "\(Int(size.width))" }
            try await host.stroke(at: 0.4)
            try await settle(host)
            try shoot(host.window, "canvas-\(name)-\(theme)")
        }

        host.window.frame = CGRect(origin: .zero, size: Self.phone)
        session.errorMessage = L.inkSaveFailed
        try await settle(host)
        try shoot(host.window, "canvas-error-\(theme)")
        session.errorMessage = nil
        session.cancel()
        await waitUntil { host.window.rootViewController?.presentedViewController != nil }
        try await settle(host)
        try shoot(host.window, "canvas-cancel-\(theme)")
    }

    @Test(arguments: [true, false])
    func theNote(showsPreview: Bool) async throws {
        let state = try makeState()
        var note = try #require(try state.createNote(content: "# Garden plan"))
        note.syntaxLanguage = "markdown"
        note.showPreview = showsPreview
        try state.saveNote(note)
        // A real one: a fixture's picture is a single pixel
        state.insertDrawing(in: note.id, at: nil)
        let session = try #require(state.openDrawing)
        let canvas = try await DrawingPageHost.show(session, in: state)
        try await canvas.stroke()
        try await canvas.stroke(at: 0.4)
        await waitUntil { session.isDirty }
        await session.done()
        #expect(session.isClosed)
        canvas.close()
        let shown = try #require(state.displayedNote(id: note.id))
        let window = try DrawingPageHost.window(showing: UIHostingController(rootView: NavigationStack {
            NoteEditorView(note: shown)
        }.environment(state)))
        defer { window.isHidden = true }
        window.frame = CGRect(origin: .zero, size: Self.phone)
        let name = showsPreview ? "preview" : "editor"
        if !showsPreview {
            await waitUntil { (findEditor(in: window)?.text.contains("ink.png")) == true }
        } else {
            await waitUntil { DrawingPageHost.findWebView(in: window) != nil }
            let host = DrawingPageHost(window: window, webView: try #require(DrawingPageHost.findWebView(in: window)))
            await waitUntil { (try? await host.run("document.querySelectorAll('.edit-drawing').length")) == "1" }
            try await settle(host)
        }
        try shoot(window, "note-\(name)")
    }
}
