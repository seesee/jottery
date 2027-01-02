import CryptoKit
import Foundation
import SwiftUI
import Testing
import UIKit
import WebKit

@testable import Jottery

/// The real drawing page, on the screen the app shows it on, saving into a real vault.
@MainActor
@Suite(.serialized)
struct DrawingCanvasBridgeTests {

    private func makeState() throws -> AppState {
        let state = try TestVaults.makeState()
        state.keyManager.unlockWithKeyData(Data(repeating: 7, count: 32))
        state.isLocked = false
        state.holdBackgroundTime = { {} }
        let never = AsyncGate()
        state.waitOutErrorMessage = { _ in await never.wait() }
        return state
    }

    private func fixture(_ name: String) throws -> Data {
        try #require(InkFixture.data(name))
    }

    private func contents(of ref: AttachmentRef, in state: AppState) throws -> Data {
        let key = try #require(state.keyManager.masterKey)
        let blob = try #require(try state.attachmentRepo?.getBlob(id: ref.data))
        return try CryptoService.decrypt(CryptoService.parseEncryptedJSON(String(decoding: blob, as: UTF8.self)), key: key)
    }

    private func attachments(of id: String, in state: AppState) throws -> [AttachmentRef] {
        try #require(state.displayedNote(id: id)).attachments
    }

    private func newDrawing(in state: AppState) async throws -> (id: String, session: DrawingSession, host: DrawingPageHost) {
        let note = try #require(try state.createNote(content: "text"))
        state.insertDrawing(in: note.id, at: nil)
        let session = try #require(state.openDrawing)
        return (note.id, session, try await DrawingPageHost.show(session, in: state))
    }

    private func edit(
        _ file: Data, in state: AppState
    ) async throws -> (id: String, ref: AttachmentRef, session: DrawingSession, host: DrawingPageHost) {
        let note = try #require(try state.createNote(content: "text"))
        let ref = try #require(try state.addAttachment(
            to: note.id, data: file, filename: "a.ink.png", mimeType: "image/png"
        ))
        await state.editDrawing(ref.id, in: note.id)
        let session = try #require(state.openDrawing)
        return (note.id, ref, session, try await DrawingPageHost.show(session, in: state))
    }

    // MARK: - Drawing

    @Test("a new drawing opens ready and clean")
    func opensClean() async throws {
        let state = try makeState()
        let before = try state.createNote(content: "other")
        let (id, session, host) = try await newDrawing(in: state)
        defer { host.close() }

        #expect(session.isOpen)
        #expect(!session.isDirty)
        #expect(try await host.run("document.querySelectorAll('.ink-surface').length") == "1")
        // Its words are the app's own
        #expect(try await host.run("document.querySelector('.ink-done').textContent.trim() || document.querySelector('.ink-done').ariaLabel") == L.inkPageLabels["done"])

        await session.done()
        #expect(session.isClosed)
        #expect(try attachments(of: id, in: state).isEmpty)
        #expect(state.displayedNote(id: id)?.content == "text")
        #expect(before != nil)
    }

    @Test("a stroke makes it dirty and Done returns a PNG that reads back with one stroke")
    func oneStroke() async throws {
        let state = try makeState()
        let (id, session, host) = try await newDrawing(in: state)
        defer { host.close() }

        try await host.stroke()
        await waitUntil { session.isDirty }
        #expect(session.isDirty)
        try await host.run("document.querySelector('.ink-done').click()")
        await waitUntil { session.isClosed }

        #expect(session.isClosed)
        #expect(state.openDrawing == nil)
        let ref = try #require(try attachments(of: id, in: state).first)
        let file = try contents(of: ref, in: state)
        #expect(UIImage(data: file) != nil)
        let ink = try InkInFile.read(file)
        #expect(ink.strokes.count == 1)
        #expect(ink.parent == nil)
        #expect(state.displayedNote(id: id)?.content == "text\n\n\(AttachmentMarkdown.reference(to: ref))")
    }

    @Test("an existing drawing round-trips with its parent set")
    func existingDrawing() async throws {
        let state = try makeState()
        let original = try fixture("valid.ink.png")
        let (id, ref, session, host) = try await edit(original, in: state)
        defer { host.close() }

        try await host.stroke()
        await waitUntil { session.isDirty }
        #expect(await session.save(.background))

        let new = try #require(try attachments(of: id, in: state).first)
        let ink = try InkInFile.read(contents(of: new, in: state))
        #expect(new.id != ref.id)
        #expect(ink.strokes.count == 4)
        #expect(ink.strokes.prefix(3).map(\.id) == (try InkInFile.read(original)).strokes.map(\.id))
        #expect(ink.parent == ref.id)
        await waitUntil { !session.isDirty }
        #expect(!session.isDirty, "the page heard that it was stored")

        // The next one is an edit of what was just stored
        try await host.stroke(at: 0.6)
        await waitUntil { session.isDirty }
        #expect(await session.save(.done))
        let last = try #require(try attachments(of: id, in: state).first)
        #expect(try InkInFile.read(contents(of: last, in: state)).parent == new.id)
    }

    @Test("a newer file reports newer and is not editable")
    func newerFile() async throws {
        let state = try makeState()
        let (id, ref, session, host) = try await edit(try fixture("newer-version.ink.png"), in: state)
        defer { host.close() }

        #expect(session.isClosed)
        #expect(!session.isOpen)
        #expect(state.userErrorMessage == L.inkNewer)
        #expect(try await host.run("document.querySelectorAll('.ink-surface').length") == "0")
        #expect(try attachments(of: id, in: state).map(\.id) == [ref.id])
    }

    // MARK: - Saving as the app goes

    /// A key wiped before the file is there would lose the stroke.
    @Test func aLockKeepsAStrokeInProgress() async throws {
        let state = try makeState()
        let (id, session, host) = try await newDrawing(in: state)
        defer { host.close() }
        try await host.stroke(lifting: false)
        await waitUntil { session.isDirty }

        await state.requestLock()

        #expect(state.isLocked)
        state.keyManager.unlockWithKeyData(Data(repeating: 7, count: 32))
        let key = try #require(state.keyManager.masterKey)
        let note = try #require(try state.noteRepo?.get(id: id, key: key))
        let ref = try #require(note.attachments.first)
        #expect(try InkInFile.read(contents(of: ref, in: state)).strokes.count == 1)
        #expect(note.content.contains("attachment:\(ref.id)"))
    }

    /// WebKit gives none if its GPU process doesn't answer for 15 seconds, as on a device that is very busy.
    @Test("a drawing of which no picture can be made is lost, or the second Done doesn't save it")
    func noPicture() async throws {
        let state = try makeState()
        let (id, session, host) = try await newDrawing(in: state)
        defer { host.close() }
        try await host.stroke()
        await waitUntil { session.isDirty }
        try await host.run("""
        (() => {
          const made = HTMLCanvasElement.prototype.toBlob;
          HTMLCanvasElement.prototype.toBlob = function (done) { HTMLCanvasElement.prototype.toBlob = made; done(null) };
        })()
        """)

        await session.done()
        #expect(!session.isClosed && session.isDirty && session.offersCancel)
        #expect(session.errorMessage == L.inkSaveFailed)
        #expect(try attachments(of: id, in: state).isEmpty)

        await session.done()
        #expect(session.isClosed)
        let ref = try #require(try attachments(of: id, in: state).first)
        #expect(try InkInFile.read(contents(of: ref, in: state)).strokes.count == 1)
    }

    @Test func aFailedStoreLeavesTheStrokesOnThePage() async throws {
        let state = try makeState()
        let (id, session, host) = try await newDrawing(in: state)
        defer { host.close() }
        try await host.stroke()
        await waitUntil { session.isDirty }

        state.isReKeying = true
        await session.done()
        #expect(!session.isClosed)
        #expect(session.errorMessage == L.inkSaveFailed)
        state.isReKeying = false
        await session.done()

        #expect(session.isClosed)
        let ref = try #require(try attachments(of: id, in: state).first)
        #expect(try InkInFile.read(contents(of: ref, in: state)).strokes.count == 1)
    }

    @Test func theAppShowsTheCanvasAndALockTakesItAway() async throws {
        let state = try makeState()
        state.isFirstLaunch = false
        let id = try #require(try state.createNote(content: "text")).id
        let window = try DrawingPageHost.window(showing: UIHostingController(rootView: MainView().environment(state)))
        defer { window.isHidden = true }
        func canvas() -> UIViewController? { window.rootViewController?.presentedViewController }

        state.insertDrawing(in: id, at: nil)
        let session = try #require(state.openDrawing)
        await waitUntil { session.isOpen }
        #expect(canvas() != nil)
        await state.requestLock()

        #expect(state.isLocked)
        await waitUntil { canvas() == nil }
        #expect(canvas() == nil)
    }

    // MARK: - The page by itself

    /// The page once took the answer to one save for the answer to the last, and
    /// counted what was drawn in between as stored.
    @Test("answers are matched to saves in order")
    func answersInOrder() async throws {
        let page = try await RawDrawingPage.load()
        defer { page.close() }
        let id = "11111111-2222-4333-8444-555555555555"
        try await page.open("a", bytes: nil)
        #expect(await page.next() == [.opened(token: "a", kind: .new)])
        func strokes(_ message: DrawingMessage?) throws -> Int {
            guard case .saved(_, let bytes) = message else {
                Issue.record("not a file: \(String(describing: message))")
                return -1
            }
            return try InkInFile.read(DrawingFile.decode(bytes)).strokes.count
        }

        try await page.host.stroke()
        try await page.host.run("bridge.requestSave({token:'a',reason:'background'})")
        #expect(try strokes(await page.next(2).last) == 1)
        try await page.host.stroke(at: 0.6)
        try await page.host.run("bridge.requestSave({token:'a',reason:'lock'})")
        #expect(try strokes(await page.next().last) == 2)

        // The first is stored; the second stroke isn't yet.
        try await page.host.run("bridge.stored({token:'a',parentId:'\(id)'})")
        try await page.host.run("bridge.storeFailed({token:'a'})")
        try await page.host.run("bridge.requestSave({token:'a',reason:'done'})")
        let third = await page.next()
        #expect(third.count == 1, "nothing said that it's all stored")
        #expect(try strokes(third.last) == 2)

        try await page.host.run("bridge.stored({token:'a',parentId:'\(id)'})")
        #expect(await page.next() == [.dirty(token: "a", false)])
        try await page.host.run("bridge.requestSave({token:'a',reason:'done'})")
        #expect(await page.next() == [.unchanged(token: "a")])
    }

    // MARK: - Pages of a note

    @Test("a stroke past the bottom says so once")
    func overflow() async throws {
        let page = try await RawDrawingPage.load()
        defer { page.close() }
        try await page.open("a", bytes: nil)
        _ = await page.next()
        try await page.host.stroke()
        #expect(await page.next() == [.dirty(token: "a", true)])

        try await page.host.strokeOffTheBottom()
        #expect(await page.next() == [.overflow(token: "a")])
        try await page.host.strokeOffTheBottom()
        try await page.host.run("bridge.requestSave({token:'a',reason:'page'})")
        let answers = await page.next()
        #expect(answers.count == 1, "and not again")
        guard case .saved(_, let bytes) = answers.first else {
            Issue.record("\(answers)")
            return
        }
        #expect(try InkInFile.read(DrawingFile.decode(bytes)).strokes.count == 3)
    }

    @Test("the pen and its style carry to the next page")
    func carry() async throws {
        let page = try await RawDrawingPage.load()
        defer { page.close() }
        func tools(_ messages: [DrawingMessage]) throws -> String {
            guard case .tools(_, let carry, _) = try #require(messages.last) else {
                Issue.record("\(messages)")
                return "null"
            }
            return String(decoding: carry, as: UTF8.self)
        }
        func isChosen(_ tool: String) async throws -> Bool {
            try await page.host.run("document.querySelector('[aria-label=\"\(tool)\"]').getAttribute('aria-pressed')") == "true"
        }
        try await page.open("a", bytes: nil, isPage: true)
        let first = await page.next(2)
        #expect(first.first == .opened(token: "a", kind: .new))
        #expect(try tools(first).contains("\"tool\":\"pen\""))
        try await page.host.run("document.querySelector('[aria-label=\"pencil\"]').click()")
        let pencil = try tools(await page.next())
        #expect(pencil.contains("\"tool\":\"pencil\""))

        try await page.open("b", bytes: nil, isPage: true, carry: pencil)
        #expect(await page.next() == [.opened(token: "b", kind: .new)], "nothing has changed")
        #expect(try await isChosen("pencil"))

        let styled = """
        {"tool":"pencil","fingerDraws":false,"styles":{"pen":{"colour":"#123456","width":77,"opacity":100}}}
        """
        try await page.open("c", bytes: nil, isPage: true, carry: styled)
        let third = try tools(await page.next(2))
        #expect(third.contains("#123456") && third.contains("77") && third.contains("\"fingerDraws\":false"))

        // What isn't a tool or a style is passed over
        let odd = "{tool:'hammer',fingerDraws:3,styles:{pen:{colour:7},pencil:null,shade:{colour:'x',width:-1,opacity:9}}}"
        for carry in [odd, "7", "[]", "{styles:4}"] {
            try await page.open("d", bytes: nil, isPage: true, carry: carry)
            #expect(await page.next().first == .opened(token: "d", kind: .new))
            // Its own message about the tools, if any
            try await page.host.frames()
            _ = page.takeMessages()
        }
    }

    @Test("a new page takes the paper of the one before")
    func paper() async throws {
        let page = try await RawDrawingPage.load()
        defer { page.close() }
        page.leavesOutTools = true
        for (paper, expected) in [("grid", "grid"), ("cardboard", "plain")] {
            try await page.open(paper, bytes: nil, isPage: true, paper: paper)
            _ = await page.next()
            try await page.host.stroke()
            #expect(await page.next() == [.dirty(token: paper, true)])
            try await page.host.run("bridge.requestSave({token:'\(paper)',reason:'page'})")
            guard case .saved(_, let bytes) = await page.next().first else {
                Issue.record("not saved")
                return
            }
            #expect(try InkInFile.read(DrawingFile.decode(bytes)).page.paper == expected)
            try await page.host.run("bridge.stored({token:'\(paper)',parentId:'11111111-2222-4333-8444-555555555555'})")
            _ = await page.next()
        }
    }

    /// The last way for a stroke to be lost, or to go on the wrong page.
    @Test("a page with unsaved strokes stays until they are saved")
    func unsavedStrokesStay() async throws {
        let page = try await RawDrawingPage.load()
        defer { page.close() }
        page.leavesOutTools = true
        try await page.open("a", bytes: nil, isPage: true)
        _ = await page.next()
        try await page.host.stroke(lifting: false)
        #expect(await page.next() == [.dirty(token: "a", true)])

        try await page.open("b", bytes: nil, isPage: true)
        try await page.host.frames()
        #expect(page.messages.isEmpty, "the stroke is still being drawn")
        try await page.host.run("""
        document.querySelector('.ink-top').dispatchEvent(new PointerEvent('pointerup', {
          pointerId: 1, pointerType: 'pen', isPrimary: true, bubbles: true, clientX: 200, clientY: 400,
        }))
        """)
        #expect(await page.next() == [.busy(token: "b")])

        try await page.host.run("bridge.requestSave({token:'a',reason:'page'})")
        guard case .saved("a", let bytes) = await page.next().first else {
            Issue.record("not saved")
            return
        }
        #expect(try InkInFile.read(DrawingFile.decode(bytes)).strokes.count == 1)
        // Nobody has stored it yet
        try await page.open("b", bytes: nil, isPage: true)
        #expect(await page.next() == [.busy(token: "b")])
        try await page.host.run("bridge.stored({token:'a',parentId:'11111111-2222-4333-8444-555555555555'})")
        _ = await page.next()
        try await page.open("b", bytes: nil, isPage: true)
        #expect(await page.next() == [.opened(token: "b", kind: .new)])
    }

    /// Makes the canvas shorter or longer, as insets that come late do.
    private func setInset(_ height: Int, on page: DrawingPageHost) async throws {
        try await page.run("document.getElementById('toolbar-frame').style.paddingTop = '\(height)px'")
        await waitUntil {
            (try? await page.run("""
            Math.abs(document.querySelector('canvas').height / devicePixelRatio - \
            document.getElementById('canvas').clientHeight) < 1
            """)) == "true"
        }
        try await page.frames()
    }

    /// The middle of the page once stayed in place, which put its top under the toolbar.
    @Test func thePageStaysFittedUntilTheUserMovesIt() async throws {
        let page = try await RawDrawingPage.load()
        defer { page.close() }
        let host = page.host
        host.webView.frame = CGRect(x: 0, y: 0, width: 402, height: 874)
        await waitUntil { (try? await host.run("innerWidth")) == "402" }
        try await page.open("a", bytes: nil)
        _ = await page.next()
        let whole = try await host.wholePaperHeight()

        try await setInset(100, on: host)
        #expect(abs(try await host.paperBottom() - whole) < 3)

        // Turned on its side, the page is as wide as the canvas again
        host.webView.frame = CGRect(x: 0, y: 0, width: 874, height: 402)
        await waitUntil { (try? await host.run("document.querySelector('canvas').getBoundingClientRect().width")) == "874" }
        try await setInset(20, on: host)
        #expect(try await host.hasPaper(x: "4", y: "4"))
        #expect(try await host.hasPaper(x: "w - 4", y: "4"))
        host.webView.frame = CGRect(x: 0, y: 0, width: 402, height: 874)
        await waitUntil { (try? await host.run("document.querySelector('canvas').getBoundingClientRect().width")) == "402" }
        try await setInset(60, on: host)
        #expect(abs(try await host.paperBottom() - whole) < 3)

        // Scrolled a little, it stays so
        try await host.run("""
        document.querySelector('.ink-top').dispatchEvent(new WheelEvent('wheel', {
          deltaY: 120, clientX: 200, clientY: 400, bubbles: true, cancelable: true,
        }))
        """)
        try await setInset(80, on: host)
        try await setInset(60, on: host)
        #expect(try await host.paperBottom() < whole - 60)

        // Until it is fitted again
        try await host.run("document.querySelector('[aria-label=\"fit\"]').click()")
        try await setInset(100, on: host)
        #expect(abs(try await host.paperBottom() - whole) < 3)
    }

    @Test("a stale token is ignored")
    func staleToken() async throws {
        let page = try await RawDrawingPage.load()
        defer { page.close() }
        try await page.open("old", bytes: nil)
        _ = await page.next()
        try await page.open("new", bytes: nil)
        _ = await page.next()
        try await page.host.stroke()
        #expect(await page.next() == [.dirty(token: "new", true)])

        try await page.host.run("bridge.requestSave({token:'old',reason:'done'})")
        try await page.host.run("bridge.stored({token:'old',parentId:'11111111-2222-4333-8444-555555555555'})")
        try await page.host.run("bridge.requestSave({token:'new',reason:'done'})")

        let answers = await page.next()
        #expect(answers.count == 1)
        #expect(answers.first?.token == "new")
        guard case .saved = answers.first else {
            Issue.record("\(answers)")
            return
        }
    }

    @Test("hostile bytes report plain and do not crash")
    func hostileBytes() async throws {
        let page = try await RawDrawingPage.load()
        defer { page.close() }
        let html = Data("<html><script>window.pwned = 1</script>".utf8)
        for bytes in [Data(), html, testPNG("cut short"), testPNG("") + Data(count: 3_000_000)] {
            try await page.open("a", bytes: bytes)
            #expect(await page.next() == [.opened(token: "a", kind: .plain)])
        }
        try await page.host.run(
            "bridge.open({token:'b',bytes:'A'.repeat(50000000),parentId:null,labels:{},locale:'x',dark:false,readOnly:false,touchOnly:true})"
        )
        #expect(await page.next() == [.opened(token: "b", kind: .plain)])
        #expect(try await page.host.run("window.pwned") == "undefined")
    }

    /// Nor is a file that long sent to the page.
    @Test func aHugeFileIsAPictureWithoutAskingThePage() async throws {
        let state = try makeState()
        let note = try #require(try state.createNote(content: "text"))
        let ref = try #require(try state.addAttachment(
            to: note.id, data: Data(count: DrawingFile.maxBytesToOpen + 1), filename: "a.ink.png", mimeType: "image/png"
        ))

        await state.editDrawing(ref.id, in: note.id)

        #expect(state.openDrawing == nil)
        #expect(!state.offersEditing(ref))
        #expect(state.userErrorMessage == L.inkOnlyPicture)
    }

    // MARK: - Hardening

    @Test("the page has no network and cannot navigate")
    func noNetwork() async throws {
        let state = try makeState()
        let (_, session, host) = try await newDrawing(in: state)
        defer { host.close() }
        let policy = try await host.run("document.querySelector('meta[http-equiv=\"Content-Security-Policy\"]').content")
        #expect(policy.contains("default-src 'none'"))
        #expect(policy.contains("script-src 'sha256-"))
        #expect(!policy.contains("img-src") && !policy.contains("connect-src") && !policy.contains("unsafe-eval"))

        try await host.run("""
        (() => {
          window.refused = [];
          addEventListener('securitypolicyviolation', event => refused.push(event.violatedDirective));
          fetch('https://jottery.invalid/').catch(() => {});
          const image = new Image();
          image.src = 'https://jottery.invalid/a.png';
          const script = document.createElement('script');
          script.textContent = 'window.pwned = 1';
          document.body.append(script);
        })()
        """)
        await waitUntil { (try? await host.run("refused.length >= 3")) == "true" }
        #expect(try await host.run("refused.length") == "3")
        #expect(try await host.run("window.pwned") == "undefined")

        for script in [
            "location.href = 'https://jottery.invalid/'", "location.reload()", "window.open('https://jottery.invalid/')",
        ] {
            _ = try? await host.run(script)
        }
        // Each was put to the delegate before this comes back, or the page would be gone
        try await host.stroke()
        await waitUntil { session.isDirty }
        #expect(session.isDirty)
        #expect(host.webView.url?.lastPathComponent == "draw.html")
        #expect(!host.webView.isLoading)
    }

    // MARK: - The Pencil's double tap and squeeze

    @Test("the Pencil switches to the eraser and back to what was in the hand")
    func pencilSwitchesToTheEraser() async throws {
        let page = try await RawDrawingPage.load()
        defer { page.close() }
        func tool() async throws -> String { try self.tool(await page.next()) }
        try await page.open("a", bytes: nil, isPage: true)
        _ = await page.next(2)

        try await page.host.run("bridge.switchTool({to:'eraser'})")
        #expect(try await tool() == "eraser")
        #expect(try await page.host.run("document.querySelector('[aria-label=\"eraser\"]').getAttribute('aria-pressed')") == "true")
        try await page.host.run("bridge.switchTool({to:'eraser'})")
        #expect(try await tool() == "pen")

        try await page.host.run("document.querySelector('[aria-label=\"pencil\"]').click()")
        #expect(try await tool() == "pencil")
        try await page.host.run("bridge.switchTool({to:'eraser'})")
        #expect(try await tool() == "eraser")
        try await page.host.run("bridge.switchTool({to:'eraser'})")
        #expect(try await tool() == "pencil")
    }

    @Test("the Pencil switches to the tool before, for those who chose that in Settings")
    func pencilSwitchesToTheToolBefore() async throws {
        let page = try await RawDrawingPage.load()
        defer { page.close() }
        func tool() async throws -> String { try self.tool(await page.next()) }
        try await page.open("a", bytes: nil, isPage: true)
        _ = await page.next(2)

        // Nothing was in the hand before the pen
        try await page.host.run("bridge.switchTool({to:'previous'})")
        try await page.host.run("document.querySelector('[aria-label=\"pencil\"]').click()")
        #expect(try await tool() == "pencil")
        try await page.host.run("bridge.switchTool({to:'previous'})")
        #expect(try await tool() == "pen")
        try await page.host.run("bridge.switchTool({to:'previous'})")
        #expect(try await tool() == "pencil")
    }

    @Test("a page left on an eraser gives the pen, and what isn't a switch changes nothing")
    func pencilSwitchWithNothingToGoBackTo() async throws {
        let page = try await RawDrawingPage.load()
        defer { page.close() }
        try await page.open("a", bytes: nil, isPage: true, carry: "{tool:'area-eraser'}")
        _ = await page.next(2)
        for odd in ["{to:'hammer'}", "7", "null", "{}"] {
            try await page.host.run("bridge.switchTool(\(odd))")
        }
        try await page.host.frames()
        #expect(page.takeMessages().isEmpty)

        try await page.host.run("bridge.switchTool({to:'eraser'})")
        #expect(try tool(await page.next()) == "pen")
        // And back to the eraser it was, not the other
        try await page.host.run("bridge.switchTool({to:'eraser'})")
        #expect(try tool(await page.next()) == "area-eraser")
    }

    @Test("the next page knows what was in the hand on the one before")
    func pencilMemoryCarries() async throws {
        let page = try await RawDrawingPage.load()
        defer { page.close() }
        try await page.open("a", bytes: nil, isPage: true)
        _ = await page.next(2)
        try await page.host.run("document.querySelector('[aria-label=\"pencil\"]').click()")
        _ = await page.next()
        try await page.host.run("bridge.switchTool({to:'eraser'})")
        let left = await page.next()
        #expect(try tool(left) == "eraser")
        guard case .tools(_, let carry, _) = try #require(left.last) else { return }

        try await page.open("b", bytes: nil, isPage: true, carry: String(decoding: carry, as: UTF8.self))
        #expect(await page.next() == [.opened(token: "b", kind: .new)], "nothing has changed")
        try await page.host.run("bridge.switchTool({to:'eraser'})")
        #expect(try tool(await page.next()) == "pencil")
        try await page.host.run("bridge.switchTool({to:'previous'})")
        #expect(try tool(await page.next()) == "eraser")

        // What isn't a tool, or is the wrong kind of one, is passed over
        try await page.open("c", bytes: nil, isPage: true, carry: "{tool:'eraser',before:'hammer',drawsWith:'eraser',erasesWith:7}")
        _ = await page.next(2)
        try await page.host.run("bridge.switchTool({to:'previous'})")
        try await page.host.frames()
        #expect(page.takeMessages().isEmpty)
        try await page.host.run("bridge.switchTool({to:'eraser'})")
        #expect(try tool(await page.next()) == "pen")
    }

    /// The tool that the page says is in the hand, in the last of its messages.
    private func tool(_ messages: [DrawingMessage]) throws -> String {
        guard case .tools(_, let carry, _) = try #require(messages.last) else {
            Issue.record("\(messages)")
            return "none"
        }
        let object = try #require(try JSONSerialization.jsonObject(with: carry) as? [String: Any])
        return try #require(object["tool"] as? String)
    }

    @Test("a stroke in progress keeps its tool")
    func pencilSwitchMidStroke() async throws {
        let state = try makeState()
        let (_, session, host) = try await newDrawing(in: state)
        defer { host.close() }
        try await host.stroke(lifting: false)
        try await host.run("bridge.switchTool({to:'eraser'})")
        try await host.frames()
        #expect(try await isPressed("pen", on: host))
        #expect(try await !isPressed("eraser", on: host))
        #expect(session.isOpen)
    }

    @Test func theSystemsChoiceDecidesWhatThePencilDoes() {
        #expect(PencilSwitch(.ignore) == nil)
        #expect(PencilSwitch(.switchPrevious) == .previous)
        // What the app has no counterpart for does what the canvas says it does
        #expect(PencilSwitch(.switchEraser) == .eraser)
        #expect(PencilSwitch(.showColorPalette) == .eraser)
        #expect(PencilSwitch(.showInkAttributes) == .eraser)
        if #available(iOS 17.5, *) {
            #expect(PencilSwitch(.showContextualPalette) == .eraser)
            // The system runs it, and may not even say so
            #expect(PencilSwitch(.runSystemShortcut) == nil)
        }
    }

    @Test func theCanvasListensToThePencil() async throws {
        let state = try makeState()
        let (_, session, host) = try await newDrawing(in: state)
        defer { host.close() }
        let coordinator = try #require(session.page as? DrawingCanvasView.Coordinator)
        let pencil = try #require(host.webView.interactions.compactMap { $0 as? UIPencilInteraction }.first)
        #expect(pencil.delegate === coordinator)
        #expect(host.webView.interactions.filter { $0 is UIPencilInteraction }.count == 1)

        coordinator.pencil(.eraser)
        #expect(await waitUntil { (try? await isPressed("eraser", on: host)) == true })
        coordinator.pencil(.eraser)
        #expect(await waitUntil { (try? await isPressed("pen", on: host)) == true })
        coordinator.pencil(nil)
        try await host.frames()
        #expect(try await isPressed("pen", on: host))
    }

    /// Whether the toolbar shows a tool, by its name in `L.inkPageLabels`, as the one in the hand.
    private func isPressed(_ tool: String, on host: DrawingPageHost) async throws -> Bool {
        let label = try #require(L.inkPageLabels[tool])
        let name = String(decoding: try JSONSerialization.data(withJSONObject: [label]), as: UTF8.self)
        return try await host.run("""
        [...document.querySelectorAll('[aria-pressed]')].find(e => e.getAttribute('aria-label') === \(name)[0])\
        ?.getAttribute('aria-pressed')
        """) == "true"
    }

    @Test func theWebViewLeavesEveryGestureToThePage() async throws {
        let state = try makeState()
        let (_, _, host) = try await newDrawing(in: state)
        defer { host.close() }

        #expect(!host.webView.configuration.websiteDataStore.isPersistent)
        #expect(!host.webView.scrollView.isScrollEnabled)
        #expect(!host.webView.scrollView.bounces)
        #expect(!host.webView.allowsBackForwardNavigationGestures)
        #expect(!host.webView.allowsLinkPreview)
        #expect(host.webView.scrollView.contentInsetAdjustmentBehavior == .never)
        #expect(try await host.run("getComputedStyle(document.body).webkitUserSelect") == "none")
        #expect(try await host.run("""
        (() => {
          const input = document.createElement('input');
          document.body.append(input);
          const value = getComputedStyle(input).webkitUserSelect;
          input.remove();
          return value;
        })()
        """) == "text")
    }
}
