import CryptoKit
import Foundation
import SwiftUI
import Testing
import UIKit
import WebKit

@testable import Jottery

/// How often a preview looks for a file that isn't there, and when it stops.
@MainActor
struct PreviewAttachmentLoaderTests {

    /// The files, none of which is here, and how often they were asked for. The first
    /// look waits for the gate.
    private actor Files {
        let gate = AsyncGate()
        private(set) var reads: [String] = []
        /// Far more than there should be. Then it finds one, which ends a loop.
        private static let limit = 50
        private let found: Data

        init(found: Data) { self.found = found }

        func read(_ id: String) async -> Data? {
            reads.append(id)
            if reads.count == 1 { await gate.wait() }
            return reads.count > Self.limit ? found : nil
        }
    }

    private let key = SymmetricKey(size: .bits256)
    private let webView = WKWebView()

    private func loader(for ids: [String]) throws -> (PreviewAttachmentLoader, Files) {
        let (_, blob) = try AttachmentRepository.seal(testPNG("x"), filename: "x", mimeType: "image/png", key: key)
        let files = Files(found: blob)
        let loader = PreviewAttachmentLoader()
        loader.repo = try #require(try TestVaults.makeState().attachmentRepo)
        loader.key = key
        loader.attachments = ids.map {
            AttachmentRef(id: $0, filename: "a.png", mimeType: "image/png", size: 1, data: $0, thumbnailData: nil)
        }
        loader.readFile = { _, id in await files.read(id) }
        return (loader, files)
    }

    @Test("a sync that ends while files are looked for is one more look at each")
    func syncingMeanwhile() async throws {
        let (loader, files) = try loader(for: ["a", "b"])
        loader.load("a", into: webView)
        loader.load("b", into: webView)
        await waitUntil { await files.gate.waitingCount == 1 }
        loader.loadMissing(into: webView)
        await files.gate.open()
        await loader.settled()
        #expect(await files.reads.sorted() == ["a", "a", "b", "b"])

        loader.loadMissing(into: webView)
        await loader.settled()
        #expect(await files.reads.count == 6)
    }

    @Test("a sync that is heard of twice doesn't start a loop")
    func syncingTwice() async throws {
        let (loader, files) = try loader(for: ["a", "b"])
        await files.gate.open()
        loader.load("a", into: webView)
        loader.load("b", into: webView)
        await loader.settled()
        loader.loadMissing(into: webView)
        loader.loadMissing(into: webView)
        await loader.settled()
        #expect(await files.reads.count == 6)
    }

    @Test("one whose preview has gone looks for nothing more, and lets go of the key")
    func stopping() async throws {
        let (loader, files) = try loader(for: ["a", "b"])
        loader.load("a", into: webView)
        loader.load("b", into: webView)
        await waitUntil { await files.gate.waitingCount == 1 }
        loader.loadMissing(into: webView)
        loader.stop()
        #expect(loader.key == nil && loader.repo == nil && loader.lastDrawing == nil)
        await files.gate.open()
        await loader.settled()
        loader.loadMissing(into: webView)
        await loader.settled()
        #expect(await files.reads == ["a"])
    }

    @Test("looking for a file doesn't keep the loader")
    func lettingGo() async throws {
        var made: (loader: PreviewAttachmentLoader, files: Files)? = try loader(for: ["a", "b"])
        let files = try #require(made?.files)
        weak let loader = made?.loader
        loader?.load("a", into: webView)
        loader?.load("b", into: webView)
        await waitUntil { await files.gate.waitingCount == 1 }
        made = nil
        #expect(loader == nil)
        await files.gate.open()
    }

    /// A note in preview, as the app shows it: gone while the vault is locked.
    private struct Editor: View {
        @Environment(AppState.self) private var appState
        let id: String

        var body: some View {
            if !appState.isLocked, let note = appState.displayedNote(id: id) {
                NavigationStack { NoteEditorView(note: note) }
            }
        }
    }

    @Test("a lock ends the looking, and the key goes with the preview")
    func locking() async throws {
        let state = try TestVaults.makeState()
        state.attachmentThumbnails = AttachmentThumbnails()
        state.keyManager.unlockWithKeyData(Data(repeating: 7, count: 32))
        state.isLocked = false
        let id = try #require(try state.createNote(syntaxLanguage: "markdown")).id
        for _ in 0..<2 {
            let ref = try #require(try state.addAttachment(
                to: id, data: testPNG("x"), filename: "a.png", mimeType: "image/png"
            ))
            var note = try #require(state.displayedNote(id: id))
            note.content += AttachmentMarkdown.reference(to: ref) + "\n\n"
            note.showPreview = true
            try state.saveNote(note)
        }
        let window = try DrawingPageHost.window(showing: UIHostingController(rootView: Editor(id: id).environment(state)))
        defer { window.isHidden = true }
        window.layoutIfNeeded()
        let shown = try #require(DrawingPageHost.findWebView(in: window))
        let coordinator = try #require(shown.navigationDelegate as? MarkdownPreviewView.Coordinator)
        let loader = coordinator.loader
        let files = Files(found: Data())
        loader.readFile = { _, id in await files.read(id) }
        await waitUntil { await files.gate.waitingCount == 1 }

        state.lock()
        loader.loadMissing(into: shown)
        await files.gate.open()
        await loader.settled()
        #expect(await files.reads.count == 1)

        await waitUntil { loader.key == nil }
        #expect(loader.key == nil)
        #expect(coordinator.parent.encryptionKey == nil)
    }
}
