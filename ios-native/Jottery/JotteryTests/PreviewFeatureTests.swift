import CryptoKit
import ImageIO
import SwiftUI
import Testing
import UIKit
import WebKit

@testable import Jottery

/// Runs the real bundles, as `MarkdownPreviewSecurityTests` does.
@MainActor
@Suite(.serialized)
struct PreviewFeatureTests {

    private let noteId = "11111111-2222-4333-8444-555555555555"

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

        func wait(until script: String) async throws {
            // An exception only means the page isn't there yet: it may be reloading.
            let succeeded = await waitUntil { (try? await text(script)) == "true" }
            if !succeeded { Issue.record("Timed out waiting for: \(script)") }
        }
    }

    private func findWebView(in view: UIView) -> WKWebView? {
        if let webView = view as? WKWebView { return webView }
        return view.subviews.lazy.compactMap { findWebView(in: $0) }.first
    }

    private func host(_ view: some View, until script: String) async throws -> Hosted {
        let scene = try #require(UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }.first)
        let window = UIWindow(windowScene: scene)
        window.rootViewController = UIHostingController(rootView: view)
        window.makeKeyAndVisible()
        await waitUntil { findWebView(in: window) != nil }
        let hosted = Hosted(window: window, webView: try #require(findWebView(in: window)))
        try await hosted.wait(until: script)
        return hosted
    }

    private func preview(_ content: String, onOpenNote: ((String) -> Void)? = nil) async throws -> Hosted {
        try await host(
            MarkdownPreviewView(
                content: content,
                noteTitles: [noteId: "A Note [With] Brackets"],
                onOpenNote: onOpenNote
            ),
            until: "document.getElementById('content') !== null && document.getElementById('content').childElementCount > 0"
        )
    }

    // MARK: - Note links (R2-136)

    @Test func aTitleInDoubleBracketsBecomesALink() async throws {
        let titled = "22222222-3333-4444-8555-666666666666"
        let page = try await host(
            MarkdownPreviewView(content: "See [[shopping list]] for more.", noteTitles: [titled: "Shopping List"]),
            until: "document.querySelector('.note-link') !== null"
        )
        defer { page.window.isHidden = true }

        #expect(try await page.text("document.querySelector('.note-link').dataset.noteId") == titled)
        #expect(try await page.text("document.querySelector('.note-link').textContent") == "Shopping List")
    }

    @Test func aLinkFromTheWebsCopyLinkShowsTheNotesTitle() async throws {
        let page = try await preview("Go to [](link:\(noteId)).")
        defer { page.window.isHidden = true }

        let link = "document.querySelector('.note-link[data-note-id]')"
        #expect(try await page.text("\(link).textContent") == "A Note [With] Brackets")
    }

    @Test func aLinkByIdAndOneWithItsOwnTextBothWork() async throws {
        let page = try await preview("[[\(noteId)]] and [[\(noteId)|over here]]")
        defer { page.window.isHidden = true }

        #expect(try await page.text("document.querySelectorAll('.note-link[data-note-id]').length") == "2")
        #expect(try await page.text("document.querySelectorAll('.note-link[data-note-id]')[1].textContent") == "over here")
    }

    @Test func tappingALinkOpensTheNote() async throws {
        var opened: [String] = []
        let page = try await preview("[](link:\(noteId))", onOpenNote: { opened.append($0) })
        defer { page.window.isHidden = true }

        _ = try await page.text("document.querySelector('.note-link[data-note-id]').click()")
        await waitUntil { !opened.isEmpty }

        #expect(opened == [noteId])
    }

    /// The bridge is reachable from anything that ever runs in the page.
    @Test func anIdThatIsntOneGoesNowhere() async throws {
        var opened: [String] = []
        let page = try await preview("text", onOpenNote: { opened.append($0) })
        defer { page.window.isHidden = true }

        let post = "window.webkit.messageHandlers.bridge.postMessage"
        _ = try await page.text("\(post)({type: 'openNote', id: '../../etc/passwd'})")
        _ = try await page.text("\(post)({type: 'openNote', id: '\(noteId)'})")
        await waitUntil { !opened.isEmpty }

        #expect(opened == [noteId])
    }

    @Test func aNoteThatDoesntExistIsShownAsMissing() async throws {
        let page = try await preview("[[No Such Note]]")
        defer { page.window.isHidden = true }

        #expect(try await page.text("document.querySelector('.note-link.missing').textContent") == "No Such Note")
        #expect(try await page.text("document.querySelectorAll('.note-link[data-note-id]').length") == "0")
    }

    @Test func aLinkInCodeStaysAsWritten() async throws {
        let page = try await preview("`[[\(noteId)]]`")
        defer { page.window.isHidden = true }

        #expect(try await page.text("document.querySelectorAll('.note-link').length") == "0")
        #expect(try await page.text("document.querySelector('code').textContent") == "[[\(noteId)]]")
    }

    @Test func aMissingNoteIsReported() throws {
        let state = try TestVaults.makeState()
        state.keyManager.unlockWithKeyData(Data(repeating: 7, count: 32))

        state.openLinkedNote(id: noteId)

        #expect(state.userErrorMessage == L.previewNoteNotFound)
        #expect(state.selectedNoteId == nil)
    }

    @Test func aNoteFoundInTheArchiveIsOpened() throws {
        let state = try TestVaults.makeState()
        state.keyManager.unlockWithKeyData(Data(repeating: 7, count: 32))
        let note = try #require(try state.createNote(content: "stored"))
        try state.archiveNote(id: note.id)

        state.openLinkedNote(id: note.id)

        #expect(state.selectedNoteId == note.id)
    }

    @Test func titlesAreOnlyHandedOverForContentWithLinks() throws {
        let state = try TestVaults.makeState()
        state.keyManager.unlockWithKeyData(Data(repeating: 7, count: 32))
        let note = try #require(try state.createNote(content: "My Title"))

        #expect(state.noteTitles(linkedFrom: "no links here").isEmpty)
        #expect(state.noteTitles(linkedFrom: "see [[My Title]]") == [note.id: "My Title"])
        #expect(state.noteTitles(linkedFrom: "[](link:\(note.id))") == [note.id: "My Title"])
    }

    /// A link names a note by its whole title, without its markdown (parity-02):
    /// a title past 80 characters, or in bold, used to be unreachable.
    @Test func linksGoByTheWholeTitle() throws {
        let state = try TestVaults.makeState()
        state.keyManager.unlockWithKeyData(Data(repeating: 7, count: 32))
        let long = String(repeating: "word ", count: 20) + "end"
        let longNote = try #require(try state.createNote(content: long))
        let boldNote = try #require(try state.createNote(content: "**Shopping**\nmilk"))

        let titles = state.noteTitles(linkedFrom: "[[Shopping]]")

        #expect(titles[longNote.id] == long)
        #expect(titles[boldNote.id] == "Shopping")
    }

    // MARK: - Images (jottery-c6jk)

    private func ref(_ id: String) -> AttachmentRef {
        AttachmentRef(id: id, filename: "a", mimeType: "image/png", size: 1, data: id)
    }

    /// Any prefix used to match, down to one letter, so a note could pull in
    /// whichever attachment came first.
    @Test func anAttachmentHasToBeNamedInFull() {
        let attachment = ref(noteId)

        #expect(PreviewAttachments.find(noteId, in: [attachment])?.id == noteId)
        #expect(PreviewAttachments.find(noteId.replacingOccurrences(of: "-", with: ""), in: [attachment])?.id == noteId)
        #expect(PreviewAttachments.find("1111", in: [attachment]) == nil)
        #expect(PreviewAttachments.find("", in: [attachment]) == nil)
    }

    private func noisyImage(side: Int) throws -> Data {
        let format = UIGraphicsImageRendererFormat()
        format.scale = 1
        format.opaque = true
        let image = UIGraphicsImageRenderer(size: CGSize(width: side, height: side), format: format).image { context in
            for x in stride(from: 0, to: side, by: 8) {
                for y in stride(from: 0, to: side, by: 8) {
                    UIColor(hue: .random(in: 0...1), saturation: 1, brightness: 1, alpha: 1).setFill()
                    context.fill(CGRect(x: x, y: y, width: 8, height: 8))
                }
            }
        }
        return try #require(image.pngData())
    }

    @Test func aLargeImageIsScaledDownForThePreview() throws {
        let data = try noisyImage(side: 3000)
        #expect(data.count > PreviewAttachments.scaleAboveBytes)

        let url = PreviewAttachments.dataURL(for: data, mimeType: "image/png")

        let encoded = try #require(url.components(separatedBy: "base64,").last)
        let bytes = try #require(Data(base64Encoded: encoded))
        let scaled = try #require(UIImage(data: bytes))
        #expect(max(scaled.size.width, scaled.size.height) * scaled.scale <= CGFloat(PreviewAttachments.maxImagePixels))
    }

    @Test func aSmallImageGoesThroughAsItIs() throws {
        let data = try noisyImage(side: 16)

        #expect(PreviewAttachments.dataURL(for: data, mimeType: "image/png")
            == "data:image/png;base64,\(data.base64EncodedString())")
    }

    @Test func aHostileMimeTypeDoesntReachTheDataURL() {
        let url = PreviewAttachments.dataURL(for: Data([1]), mimeType: "image/png;\"><script>")

        #expect(url.hasPrefix("data:application/octet-stream;base64,"))
    }

    // MARK: - Drawings

    /// A note with a drawing and a picture, and the ids asked to be edited.
    private func previewWithDrawing(
        editable: Bool, extra: String = "", onEdit: @escaping (String) -> Void = { _ in }
    ) async throws -> (hosted: Hosted, drawing: AttachmentRef) {
        let state = try TestVaults.makeState()
        state.keyManager.unlockWithKeyData(Data(repeating: 7, count: 32))
        state.isLocked = false
        let id = try #require(try state.createNote(content: "x")).id
        let png = UIGraphicsImageRenderer(size: CGSize(width: 200, height: 100)).pngData { _ in }
        let drawing = try #require(try state.addAttachment(to: id, data: png, filename: "a.ink.png", mimeType: "image/png"))
        let photo = try #require(try state.addAttachment(to: id, data: png, filename: "b.png", mimeType: "image/png"))
        let hosted = try await host(
            MarkdownPreviewView(
                content: "![a](attachment:\(drawing.id))\n\n![b](attachment:\(photo.id))\n\n\(extra)",
                attachments: [drawing, photo], attachmentRepo: state.attachmentRepo, encryptionKey: state.keyManager.masterKey,
                editableDrawings: editable ? [drawing.id] : [], onEditDrawing: onEdit
            ),
            until: "document.querySelectorAll('#content img[src^=\"data:\"]').length === 2"
        )
        return (hosted, drawing)
    }

    @Test func aDrawingHasAnEditButtonThatNamesIt() async throws {
        var edited: [String] = []
        // A note's own markup can't make one
        let (preview, drawing) = try await previewWithDrawing(
            editable: true, extra: "<button class=\"edit-drawing\">x</button>"
        ) { edited.append($0) }
        defer { preview.window.isHidden = true }

        #expect(try await preview.text("document.querySelectorAll('button').length") == "1")
        #expect(try await preview.text("document.querySelector('.drawing img').alt") == "a")
        #expect(try await preview.text("document.querySelector('.edit-drawing').getAttribute('aria-label')") == L.inkEdit)
        #expect(try await preview.text("document.querySelector('.edit-drawing').getBoundingClientRect().width >= 44") == "true")

        _ = try await preview.text("document.querySelector('.edit-drawing').click()")
        await waitUntil { !edited.isEmpty }
        #expect(edited == [drawing.id])
    }

    @Test func aDrawingThatCannotBeEditedHasNoButton() async throws {
        var edited: [String] = []
        let (preview, drawing) = try await previewWithDrawing(editable: false) { edited.append($0) }
        defer { preview.window.isHidden = true }

        #expect(try await preview.text("document.querySelectorAll('button').length") == "0")
        // Nor does asking for it anyway get anywhere
        _ = try await preview.text(
            "window.webkit.messageHandlers.bridge.postMessage({type:'editDrawing',id:'\(drawing.id)'})"
        )
        _ = try await preview.text("1")
        #expect(edited.isEmpty)
    }

    @Test func thePreviewComesBackAfterItsProcessDies() async throws {
        let page = try await preview("# Still here")
        defer { page.window.isHidden = true }

        page.webView.navigationDelegate?.webViewWebContentProcessDidTerminate?(page.webView)

        try await page.wait(until: "document.getElementById('content') !== null && document.querySelector('#content h1') !== null")
        #expect(try await page.text("document.querySelector('#content h1').textContent") == "Still here")
    }

    // MARK: - Locked calc and outliner notes (jottery-dnxs)

    private func editor(_ bundle: String, content: Binding<String>, readOnly: Bool, until script: String) async throws -> Hosted {
        try await host(
            WebEditorView(bundleName: bundle, content: content, isReadOnly: readOnly),
            until: script
        )
    }

    private func constant(_ text: String, onChange: @escaping (String) -> Void = { _ in }) -> Binding<String> {
        Binding(get: { text }, set: onChange)
    }

    @Test func aLockedCalcNoteCantBeTypedIn() async throws {
        let page = try await editor("calc", content: constant("1 + 1"), readOnly: true, until: "document.querySelector('.cm-content') !== null")
        defer { page.window.isHidden = true }

        try await page.wait(until: "document.querySelector('.cm-content').contentEditable === 'false'")
    }

    @Test func anUnlockedCalcNoteCanBe() async throws {
        let page = try await editor("calc", content: constant("1 + 1"), readOnly: false, until: "document.querySelector('.cm-content') !== null")
        defer { page.window.isHidden = true }

        try await page.wait(until: "document.querySelector('.cm-content').contentEditable === 'true'")
    }

    @Test func aLockedOutlinerNoteCantBeTypedInOrDragged() async throws {
        let page = try await editor("outliner", content: constant("- one"), readOnly: true, until: "document.querySelector('.outliner-content') !== null")
        defer { page.window.isHidden = true }

        #expect(try await page.text("document.querySelector('.outliner-content').contentEditable") == "false")
        #expect(try await page.text("document.querySelector('.outliner-row').draggable") == "false")
    }

    @Test func anUnlockedOutlinerNoteCanBe() async throws {
        let page = try await editor("outliner", content: constant("- one"), readOnly: false, until: "document.querySelector('.outliner-content') !== null")
        defer { page.window.isHidden = true }

        #expect(try await page.text("document.querySelector('.outliner-content').contentEditable") == "true")
    }

    /// Typed as another device locks the note, it was dropped without a word. A locked page sends
    /// nothing by itself, so this was on its way, and it goes into a new note: `NoteLockedWhileTypingTests`.
    @Test func whatWasOnItsWayAsTheEditorLockedIsHandedOn() async throws {
        var changes: [String] = []
        let page = try await editor(
            "calc", content: constant("1 + 1", onChange: { changes.append($0) }), readOnly: true,
            until: "document.querySelector('.cm-content') !== null"
        )
        defer { page.window.isHidden = true }

        _ = try await page.text("window.webkit.messageHandlers.bridge.postMessage({type: 'contentChanged', content: 'typed'})")
        // A round trip through the page, which comes after the message.
        _ = try await page.text("1")

        #expect(changes == ["typed"])
    }
}
