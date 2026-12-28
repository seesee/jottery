import Observation
import SwiftUI
import Testing
import UIKit
import WebKit

@testable import Jottery

/// Whether each picture of a drawing in the app is the drawing as it is now, once the
/// canvas over it has saved. By the colours on the screen: every version of a drawing
/// here is one colour from edge to edge.
///
/// In the other suite so that they take turns: with a canvas presented in two windows at
/// once, one of them may never come up.
extension DrawingPresentationTests {
@MainActor
@Suite(.serialized)
struct DrawingPreviewRefreshTests {

    enum Place: CaseIterable, Sendable {
        case drawingNote, preview, attachmentList
    }

    @MainActor
    private struct Opened {
        let state: AppState
        let place: Place
        let noteId: String
        let window: UIWindow

        func close() {
            window.isHidden = true
            window.rootViewController = nil
        }

        var note: DecryptedNote? { state.displayedNote(id: noteId) }

        /// Whether the screen has a patch of this colour: for the preview, one larger than
        /// the thumbnail in the list below it.
        func shows(_ colour: InkColour) -> Bool {
            guard window.rootViewController?.presentedViewController == nil else { return false }
            let format = UIGraphicsImageRendererFormat()
            format.scale = 1
            let image = UIGraphicsImageRenderer(bounds: window.bounds, format: format).image { _ in
                window.drawHierarchy(in: window.bounds, afterScreenUpdates: true)
            }
            return colour.count(in: image) > (place == .preview ? 10_000 : 200)
        }

        /// Whether the picture of the note's first drawing is ready to be shown.
        var hasPicture: Bool {
            let thumbnails = place == .drawingNote ? state.pageThumbnails : state.attachmentThumbnails
            return note?.attachments.first.map { thumbnails.cached($0.id) != nil } ?? false
        }

        /// Open the drawing on the canvas, with a page behind it that says what the test says.
        func edit(_ index: Int = 0) async throws -> (session: DrawingSession, page: FakeDrawingPage) {
            let note = try #require(note)
            if note.syntaxLanguage == NoteType.drawing {
                let pages = state.drawingPages(ofNote: noteId)
                await state.draw(on: pages.pages[index].id, of: pages)
            } else if note.attachments.isEmpty {
                state.insertDrawing(in: noteId, at: nil)
            } else {
                await state.editDrawing(note.attachments[index].id, in: noteId)
            }
            let session = try #require(state.openDrawing)
            await waitUntil { session.isOpen && session.isOnScreen }
            #expect(session.isOpen)
            let real = session.page
            let fake = FakeDrawingPage(session)
            // It answers for every page but the first, which is open already
            fake.open(DrawingOpening(token: session.token, bytes: nil, parentId: nil))
            real?.close()
            return (session, fake)
        }
    }

    private func open(
        _ place: Place, _ colours: [InkColour], beforeShowing change: (AppState, AttachmentRef) throws -> Void = { _, _ in }
    ) async throws -> Opened {
        let state = try TestVaults.makeState()
        state.keyManager.unlockWithKeyData(Data(repeating: 7, count: 32))
        state.isLocked = false
        state.isFirstLaunch = false
        state.holdBackgroundTime = { {} }
        // Its own: other suites' vaults lock while this runs, and clear the shared one
        state.attachmentThumbnails = AttachmentThumbnails()
        let type = place == .drawingNote ? NoteType.drawing : "markdown"
        let id = try #require(try state.createNote(syntaxLanguage: type)).id
        var lines: [String] = []
        for colour in colours {
            let ref = try #require(try state.addAttachment(
                to: id, data: try colour.drawing(), filename: "a.ink.png", mimeType: "image/png"
            ))
            try change(state, ref)
            lines.append(DrawingNoteText.pageLine(label: "a", attachmentId: ref.id))
        }
        try state.editDrawingNote(id) { _, listed in (lines.joined(separator: "\n"), listed) }
        if place == .preview {
            var note = try #require(state.displayedNote(id: id))
            note.showPreview = true
            try state.saveNote(note)
        }
        state.selectedNoteId = id
        let window = try DrawingPageHost.window(showing: UIHostingController(rootView: MainView().environment(state)))
        return Opened(state: state, place: place, noteId: id, window: window)
    }

    @Test("closing the canvas shows what was saved last", arguments: Place.allCases)
    func closing(place: Place) async throws {
        let opened = try await open(place, [.red])
        defer { opened.close() }
        #expect(await soon { opened.shows(.red) })

        let (session, page) = try await opened.edit()
        page.draw(try InkColour.blue.drawing())
        await session.done()
        #expect(session.isClosed)
        #expect(await soon { opened.shows(.blue) })
        #expect(!opened.shows(.red))

        // Again, with saves while the canvas stays open
        let (again, next) = try await opened.edit()
        next.draw(try InkColour.yellow.drawing())
        #expect(await again.save(.background))
        next.draw(try InkColour.green.drawing())
        #expect(await again.save(.background))
        await again.done()
        #expect(await soon { opened.shows(.green) })
        #expect(!opened.shows(.blue) && !opened.shows(.yellow))
    }

    @Test("pages saved by turning them show as they are now")
    func turning() async throws {
        let opened = try await open(.drawingNote, [.red, .yellow])
        defer { opened.close() }
        #expect(await soon { opened.shows(.red) && opened.shows(.yellow) })
        let (session, page) = try await opened.edit()
        page.draw(try InkColour.blue.drawing())
        session.turn(.next)
        await waitUntil { !session.isTurning }
        page.draw(try InkColour.green.drawing())
        await session.done()
        #expect(await soon { opened.shows(.blue) && opened.shows(.green) })
        #expect(!opened.shows(.red) && !opened.shows(.yellow))
    }

    /// Not a moment later, when the page could be seen as it was before, or blank.
    @Test("the picture is there as the canvas closes", arguments: [Place.drawingNote, .attachmentList], [false, true])
    func thereAsItCloses(place: Place, isFirst: Bool) async throws {
        let opened = try await open(place, isFirst ? [] : [.red])
        defer { opened.close() }
        let state = opened.state
        if !isFirst { #expect(await soon { opened.shows(.red) }) }
        let (session, page) = try await opened.edit()
        page.draw(try InkColour.blue.drawing())

        let gate = AsyncGate()
        for thumbnails in [state.pageThumbnails, state.attachmentThumbnails] {
            thumbnails.willPrime = { await gate.wait() }
        }
        var wasThere: Bool?
        withObservationTracking { _ = state.openDrawing } onChange: {
            MainActor.assumeIsolated { wasThere = opened.hasPicture }
        }
        let closing = Task { await session.done() }
        await waitUntil { await gate.waitingCount == 1 }
        // Plenty of chances to close without it
        for _ in 0..<200 { await Task.yield() }
        #expect(!session.isClosed)
        await gate.open()
        await closing.value
        #expect(session.isClosed)
        #expect(wasThere == true)

        await waitUntil { opened.window.rootViewController?.presentedViewController == nil }
        #expect(opened.shows(.blue), "the first time that the note can be seen")
    }

    /// Its own note was locked meanwhile, so it's saved in one made for it.
    @Test(arguments: [Place.drawingNote, .attachmentList])
    func aDrawingInANoteMadeForItHasItsPicture(place: Place) async throws {
        let opened = try await open(place, [.red])
        defer { opened.close() }
        let state = opened.state
        let (session, page) = try await opened.edit()
        try state.toggleLock(id: opened.noteId)
        page.draw(try InkColour.blue.drawing())
        await session.done()
        let made = try #require(state.notes.first { $0.id != opened.noteId })
        let ref = try #require(made.attachments.first)
        let thumbnails = place == .drawingNote ? state.pageThumbnails : state.attachmentThumbnails
        #expect(thumbnails.cached(ref.id) != nil)
    }

    /// The file is in the app's hands as it's stored. Reading it back can take a phone
    /// seconds, and until then the page would be blank, or as it was before.
    @Test("the new picture doesn't wait for others to be read", arguments: [Place.drawingNote, .attachmentList])
    func notWaiting(place: Place) async throws {
        let opened = try await open(place, [.red])
        defer { opened.close() }
        #expect(await soon { opened.shows(.red) })
        let gate = AsyncGate()
        defer { Task { await gate.open() } }
        let other = AttachmentRef(id: "other", filename: "x", mimeType: "image/png", size: 1, data: "x", thumbnailData: nil)
        let thumbnails = place == .drawingNote ? opened.state.pageThumbnails : opened.state.attachmentThumbnails
        Task { _ = await thumbnails.image(for: other) { await gate.wait(); return nil } }
        await waitUntil { await gate.waitingCount == 1 }

        let (session, page) = try await opened.edit()
        page.draw(try InkColour.blue.drawing())
        await session.done()
        #expect(await soon { opened.shows(.blue) })
        #expect(!opened.shows(.red))
        #expect(await gate.waitingCount == 1)
    }

    @Test("a saved drawing shows even if its file can't be read back", arguments: Place.allCases)
    func notReadingBack(place: Place) async throws {
        let opened = try await open(place, [.red])
        defer { opened.close() }
        #expect(await soon { opened.shows(.red) })
        let old = try #require(opened.note?.attachments.first)
        let (session, page) = try await opened.edit()
        page.draw(try InkColour.blue.drawing())
        #expect(await session.save(.background))
        let new = try #require(opened.note?.attachments.first)
        try spoil(new, in: opened.state)
        await session.done()
        #expect(await soon { opened.shows(.blue) })
        #expect(opened.state.pageThumbnails.cached(old.id) == nil)
        #expect(opened.state.attachmentThumbnails.cached(old.id) == nil)
    }

    @Test func aNewPageShowsWhatWasDrawnOnIt() async throws {
        let opened = try await open(.drawingNote, [])
        defer { opened.close() }
        let (session, page) = try await opened.edit()
        page.draw(try InkColour.blue.drawing())
        #expect(await session.save(.background))
        try spoil(try #require(opened.note?.attachments.first), in: opened.state)
        await session.done()
        #expect(await soon { opened.shows(.blue) })
    }

    /// As when the database is busy.
    @Test("a file that couldn't be read is read again after a sync", arguments: Place.allCases)
    func readingAgain(place: Place) async throws {
        var file: Data?
        let opened = try await open(place, [.red]) { state, ref in
            file = try state.attachmentRepo?.getBlob(id: ref.data)
            try spoil(ref, in: state)
        }
        defer { opened.close() }
        let state = opened.state
        let ref = try #require(opened.note?.attachments.first)
        // The preview has the list below it, which tries at the same time
        let thumbnails = place == .drawingNote ? state.pageThumbnails : state.attachmentThumbnails
        // The second is the try that follows at once
        #expect(await soon { thumbnails.unread[ref.id] == 2 })
        if place == .preview { try await previewHasAsked(for: ref.id, in: opened) }
        #expect(!opened.shows(.red))

        try write(try #require(file), to: ref, in: state)
        state.lastSyncAt = Date(timeIntervalSince1970: 1)
        #expect(await soon { opened.shows(.red) })
        // In the preview the picture and the list's thumbnail are read separately, so one
        // can be showing before the other has finished
        #expect(await soon { thumbnails.unread[ref.id] == nil })
    }

    /// Have a file read as something that doesn't decrypt.
    private func spoil(_ ref: AttachmentRef, in state: AppState) throws {
        try write(Data("spoiled".utf8), to: ref, in: state)
    }

    private func write(_ data: Data, to ref: AttachmentRef, in state: AppState) throws {
        try TestVaults.execute(state, "UPDATE attachments SET data = ? WHERE id = ?", [data, ref.data])
    }

    /// Until the page that is there now has asked for the picture.
    private func previewHasAsked(for id: String, in opened: Opened) async throws {
        await waitUntil {
            guard let web = DrawingPageHost.findWebView(in: opened.window) else { return false }
            let page = DrawingPageHost(window: opened.window, webView: web)
            return (try? await page.run("document.querySelector('img').dataset.attachmentId")) == id
        }
        let web = try #require(DrawingPageHost.findWebView(in: opened.window))
        try await DrawingPageHost(window: opened.window, webView: web).frames(30)
    }

    /// Another device replaced the drawing: a note that names a new file, which the server
    /// may only have later (docs/sync-protocol.md).
    @Test("a drawing changed elsewhere shows as it is now", arguments: Place.allCases, [false, true])
    func syncing(place: Place, fileComesLater: Bool) async throws {
        let opened = try await open(place, [.red])
        defer { opened.close() }
        #expect(await soon { opened.shows(.red) })
        let state = opened.state
        let old = try #require(opened.note?.attachments.first)
        let key = try #require(state.keyManager.masterKey)
        let (new, _) = try #require(state.noteRepo).replaceAttachment(
            noteId: opened.noteId, attachmentId: old.id, data: try InkColour.blue.drawing(),
            filename: "a.ink.png", mimeType: "image/png", key: key
        )
        let blob = try #require(try state.attachmentRepo?.getBlob(id: new.data))
        if fileComesLater { try state.attachmentRepo?.deleteBlob(id: new.data) }
        await state.applySyncChanges(SyncChanges(updatedIds: [opened.noteId]))
        state.lastSyncAt = Date(timeIntervalSince1970: 1)
        if fileComesLater {
            #expect(await soon { !opened.shows(.red) })
            if place == .preview { try await previewHasAsked(for: new.id, in: opened) }
            try state.attachmentRepo?.storeBlob(
                id: new.data, mimeType: "image/png", size: new.size, data: blob, uploaded: true
            )
            state.lastSyncAt = Date(timeIntervalSince1970: 2)
        }
        #expect(await soon { opened.shows(.blue) })
        #expect(!opened.shows(.red))
    }

    /// Often enough for a slow machine, but not for as long as `waitUntil` tries: each
    /// look at the screen takes a while.
    private func soon(_ condition: () -> Bool) async -> Bool {
        for _ in 0..<3000 {
            if condition() { return true }
            try? await Task.sleep(for: .milliseconds(20))
        }
        return condition()
    }
}
}

/// A drawing that is all one colour.
enum InkColour: Sendable {
    case red, yellow, green, blue

    private var rgb: (UInt8, UInt8, UInt8) {
        switch self {
        case .red: (230, 20, 20)
        case .yellow: (230, 220, 20)
        case .green: (20, 200, 20)
        case .blue: (20, 20, 230)
        }
    }

    /// A picture of this colour, with the ink of a real drawing in it.
    @MainActor func drawing() throws -> Data {
        let (r, g, b) = rgb
        let size = CGSize(width: 300, height: 424)
        let format = UIGraphicsImageRendererFormat()
        format.scale = 1
        format.preferredRange = .standard
        let picture = UIGraphicsImageRenderer(size: size, format: format).pngData { context in
            UIColor(red: CGFloat(r) / 255, green: CGFloat(g) / 255, blue: CGFloat(b) / 255, alpha: 1).setFill()
            context.fill(CGRect(origin: .zero, size: size))
        }
        let real = try #require(InkFixture.data("valid.ink.png"))
        let ink = try #require(Self.chunk("joIK", in: real))
        // After the signature and the header
        return picture.prefix(33) + ink + picture.dropFirst(33)
    }

    private static func chunk(_ type: String, in png: Data) -> Data? {
        let bytes = [UInt8](png)
        var position = 8
        while position + 8 <= bytes.count {
            let length = bytes[position..<position + 4].reduce(0) { $0 << 8 | Int($1) }
            let end = position + 12 + length
            if bytes[position + 4..<position + 8].elementsEqual(type.utf8) { return Data(bytes[position..<end]) }
            position = end
        }
        return nil
    }

    func count(in image: UIImage) -> Int {
        guard let cgImage = image.cgImage else { return 0 }
        let (width, height) = (cgImage.width, cgImage.height)
        var pixels = [UInt8](repeating: 0, count: width * height * 4)
        guard let context = CGContext(
            data: &pixels, width: width, height: height, bitsPerComponent: 8, bytesPerRow: width * 4,
            space: CGColorSpace(name: CGColorSpace.sRGB)!, bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue
        ) else { return 0 }
        context.draw(cgImage, in: CGRect(x: 0, y: 0, width: width, height: height))
        let (r, g, b) = rgb
        return stride(from: 0, to: pixels.count, by: 4).count {
            abs(Int(pixels[$0]) - Int(r)) < 25 && abs(Int(pixels[$0 + 1]) - Int(g)) < 25 && abs(Int(pixels[$0 + 2]) - Int(b)) < 25
        }
    }
}
