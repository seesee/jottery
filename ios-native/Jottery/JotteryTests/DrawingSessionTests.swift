import CryptoKit
import Foundation
import Testing

@testable import Jottery

/// A drawing on the canvas, with a page that answers as told: what the user is told
/// and asked, and that a page can't have anything stored that wasn't asked for.
@MainActor
struct DrawingSessionTests {

    private func makeState() throws -> AppState {
        let state = try TestVaults.makeState()
        state.keyManager.unlockWithKeyData(Data(repeating: 7, count: 32))
        state.isLocked = false
        let never = AsyncGate()
        state.waitOutErrorMessage = { _ in await never.wait() }
        return state
    }

    private func noteWithDrawing(in state: AppState) throws -> (id: String, drawing: AttachmentRef) {
        let note = try #require(try state.createNote(content: "text"))
        let drawing = try #require(try state.addAttachment(
            to: note.id, data: testPNG("one"), filename: "a.ink.png", mimeType: "image/png"
        ))
        return (note.id, drawing)
    }

    private func edit(_ ref: AttachmentRef, of id: String, in state: AppState) async throws -> (DrawingSession, FakeDrawingPage) {
        await state.editDrawing(ref.id, in: id)
        let session = try #require(state.openDrawing)
        return (session, FakeDrawingPage(session))
    }

    private func ids(of id: String, in state: AppState) throws -> [String] {
        try #require(state.displayedNote(id: id)).attachments.map(\.id)
    }

    // MARK: - Opening

    @Test func aDrawingOpensWithItsFile() async throws {
        let state = try makeState()
        let (id, ref) = try noteWithDrawing(in: state)
        let (session, page) = try await edit(ref, of: id, in: state)
        #expect(!session.isOpen)
        page.open()

        #expect(session.isOpen)
        #expect(page.opened.map(\.bytes) == [testPNG("one")])
        #expect(page.opened.map(\.parentId) == [ref.id])

        // A page that says it's ready again would have what is drawn replaced
        session.receive(.ready)
        #expect(page.opened.count == 1)
    }

    @Test func aDrawingNotOnThisDeviceDoesNotOpen() async throws {
        let state = try makeState()
        let (id, ref) = try noteWithDrawing(in: state)
        try #require(state.attachmentRepo).deleteBlob(id: ref.data)

        await state.editDrawing(ref.id, in: id)
        #expect(state.openDrawing == nil)
        #expect(state.userErrorMessage == L.inkNotSynced)

        // It's looked for again each time, as it may have come since
        let key = try #require(state.keyManager.masterKey)
        let blob = try AttachmentRepository.seal(testPNG("one"), filename: "a", mimeType: "image/png", key: key).blob
        try #require(state.attachmentRepo).storeBlob(id: ref.data, mimeType: "image/png", size: 1, data: blob)
        await state.editDrawing(ref.id, in: id)
        #expect(state.openDrawing != nil)
    }

    @Test func aReadOnlyNoteOpensNoCanvas() async throws {
        let state = try makeState()
        let (id, ref) = try noteWithDrawing(in: state)
        try state.toggleLock(id: id)
        await state.editDrawing(ref.id, in: id)
        state.insertDrawing(in: id, at: nil)
        #expect(state.openDrawing == nil)

        try state.toggleLock(id: id)
        try state.archiveNote(id: id)
        await state.editDrawing(ref.id, in: id)
        state.insertDrawing(in: id, at: nil)
        #expect(state.openDrawing == nil)
    }

    @Test(arguments: [DrawingMessage.Kind.newer, .tooDetailed, .plain])
    func aFileThatCannotBeEditedClosesTheCanvas(kind: DrawingMessage.Kind) async throws {
        let state = try makeState()
        let (id, ref) = try noteWithDrawing(in: state)
        let before = try TestVaults.snapshot(state)
        let (session, page) = try await edit(ref, of: id, in: state)

        page.open(as: kind)

        #expect(session.isClosed)
        #expect(state.openDrawing == nil)
        #expect(state.userErrorMessage == [.newer: L.inkNewer, .tooDetailed: L.inkTooDetailed, .plain: L.inkOnlyPicture][kind])
        #expect(state.offersEditing(ref) == (kind != .plain))
        #expect(try TestVaults.snapshot(state) == before)
    }

    // MARK: - Done

    @Test func doneSavesAndCloses() async throws {
        let state = try makeState()
        let (id, ref) = try noteWithDrawing(in: state)
        let (session, page) = try await edit(ref, of: id, in: state)
        page.open()
        page.draw(testPNG("two"))

        session.receive(.done(token: session.token))
        await waitUntil { session.isClosed }

        let now = try ids(of: id, in: state)
        #expect(now.count == 1 && now != [ref.id])
        #expect(page.requests == [.done])
        #expect(page.outcomes == now)
    }

    @Test(arguments: ["the file is too large", "the page fails", "it cannot be stored", "it is not a picture"])
    func doneStaysOpenWhenItFails(because reason: String) async throws {
        let state = try makeState()
        let (id, ref) = try noteWithDrawing(in: state)
        let (session, page) = try await edit(ref, of: id, in: state)
        page.open()
        page.draw(testPNG("two"))
        var expected = L.inkSaveFailed
        switch reason {
        case "the file is too large":
            page.answer = { .saveFailed(token: $0, isTooLarge: true) }
            expected = L.inkTooLarge
        case "the page fails": page.answer = { .saveFailed(token: $0, isTooLarge: false) }
        case "it cannot be stored": state.isReKeying = true
        default: page.answer = { .saved(token: $0, bytes: Data("<html>".utf8).base64EncodedString()) }
        }

        await session.done()

        #expect(!session.isClosed)
        #expect(!session.isSaving)
        #expect(session.errorMessage == expected)
        #expect(try ids(of: id, in: state) == [ref.id])
        #expect(page.outcomes == (reason.hasPrefix("it") ? [nil] : []))

        // And it can be tried again
        state.isReKeying = false
        page.draw(testPNG("two"))
        await session.done()
        #expect(session.isClosed)
        #expect(try ids(of: id, in: state) != [ref.id])
    }

    /// The page was only slower than the limit, as on a phone that is very busy.
    @Test("a second Done after the limit loses the drawing, saves it twice, or never closes")
    func doneAgainAfterTheLimit() async throws {
        let state = try makeState()
        let (id, ref) = try noteWithDrawing(in: state)
        let (session, page) = try await edit(ref, of: id, in: state)
        page.open()
        page.draw(testPNG("two"))
        page.answer = nil
        state.pendingSaves.pause = { _ in }
        await session.done()
        #expect(!session.isClosed && session.isDirty && session.errorMessage == L.inkSaveFailed)
        #expect(try ids(of: id, in: state) == [ref.id])

        let limitIsUp = AsyncGate()
        state.pendingSaves.pause = { _ in await limitIsUp.wait() }
        let again = Task { await session.done() }
        await waitUntil { await limitIsUp.waitingCount == 1 }
        session.receive(.saved(token: session.token, bytes: testPNG("two").base64EncodedString()))
        await again.value
        #expect(session.isClosed && session.errorMessage == nil)
        let saved = try ids(of: id, in: state)
        #expect(saved.count == 1 && saved != [ref.id])
        await limitIsUp.open()
    }

    @Test func aPageThatNeverAnswersDoneLeavesTheUserAWayOut() async throws {
        let state = try makeState()
        let limitIsUp = AsyncGate()
        state.pendingSaves.pause = { _ in await limitIsUp.wait() }
        let (id, ref) = try noteWithDrawing(in: state)
        let (session, page) = try await edit(ref, of: id, in: state)
        page.open()
        page.draw(testPNG("two"))
        page.answer = nil

        let done = Task { await session.done() }
        await waitUntil { await limitIsUp.waitingCount == 1 }
        await waitUntil { !page.requests.isEmpty }
        #expect(session.isSaving)
        await limitIsUp.open()
        await done.value

        #expect(!session.isSaving)
        #expect(session.errorMessage == L.inkSaveFailed)

        // If the file comes after all, it's kept
        session.receive(.saved(token: session.token, bytes: testPNG("two").base64EncodedString()))
        #expect(try ids(of: id, in: state) != [ref.id])
        #expect(session.errorMessage == nil)
    }

    // MARK: - Cancel

    @Test func cancelAsksOnlyIfSomethingWouldBeLost() async throws {
        let state = try makeState()
        let (id, ref) = try noteWithDrawing(in: state)
        let before = try TestVaults.snapshot(state)
        let (session, page) = try await edit(ref, of: id, in: state)
        page.open()
        page.draw(testPNG("two"))

        session.receive(.cancel(token: session.token))
        #expect(session.question == .discard)
        #expect(!session.isClosed)

        session.leaveAsItWas()
        #expect(session.isClosed)
        #expect(try TestVaults.snapshot(state) == before)
    }

    @Test func cancelTakesBackWhatWasSavedInTheBackground() async throws {
        let state = try makeState()
        let (id, ref) = try noteWithDrawing(in: state)
        let (session, page) = try await edit(ref, of: id, in: state)
        page.open()
        page.draw(testPNG("two"))
        #expect(await session.save(.background))

        session.cancel()
        #expect(session.question == .restore)
        session.leaveAsItWas()

        #expect(session.isClosed)
        let restored = try #require(state.displayedNote(id: id)?.attachments.first)
        let blob = try #require(try state.attachmentRepo?.getBlob(id: restored.data))
        let sealed = try CryptoService.parseEncryptedJSON(String(decoding: blob, as: UTF8.self))
        #expect(try CryptoService.decrypt(sealed, key: #require(state.keyManager.masterKey)) == testPNG("one"))

        state.insertDrawing(in: id, at: nil)
        let new = try #require(state.openDrawing)
        let newPage = FakeDrawingPage(new)
        newPage.open()
        newPage.draw(testPNG("three"))
        #expect(await new.save(.background))
        #expect(try ids(of: id, in: state).count == 2)
        new.cancel()
        #expect(new.question == .remove)
        new.leaveAsItWas()
        #expect(try ids(of: id, in: state) == [restored.id])
        #expect(state.displayedNote(id: id)?.content == "text")
    }

    @Test func whatCannotBeTakenBackIsSaidAndStays() async throws {
        let state = try makeState()
        let (id, ref) = try noteWithDrawing(in: state)
        let (session, page) = try await edit(ref, of: id, in: state)
        page.open()
        page.draw(testPNG("two"))
        #expect(await session.save(.background))
        try state.toggleLock(id: id)

        session.cancel()
        session.leaveAsItWas()

        #expect(!session.isClosed)
        #expect(session.errorMessage == L.inkRevertFailed)
    }

    @Test func keepingWhatWasSavedSavesTheRestToo() async throws {
        let state = try makeState()
        let (id, ref) = try noteWithDrawing(in: state)
        let (session, page) = try await edit(ref, of: id, in: state)
        page.open()
        page.draw(testPNG("two"))
        #expect(await session.save(.background))
        page.draw(testPNG("three"))

        session.cancel()
        session.keepSaved()
        await waitUntil { session.isClosed }

        #expect(page.requests == [.background, .done])
        #expect(page.outcomes.count == 2)
        #expect(try ids(of: id, in: state) == [try #require(page.outcomes.last ?? nil)])
    }

    // MARK: - What a page can't do

    @Test func messagesThatWereNotAskedForDoNothing() async throws {
        let state = try makeState()
        let (id, ref) = try noteWithDrawing(in: state)
        let before = try TestVaults.snapshot(state)
        let (session, page) = try await edit(ref, of: id, in: state)
        let bytes = testPNG("theirs").base64EncodedString()
        session.receive(.saved(token: session.token, bytes: bytes))
        page.open()

        session.receive(.saved(token: session.token, bytes: bytes))
        session.receive(.unchanged(token: session.token))
        session.receive(.saveFailed(token: session.token, isTooLarge: true))
        session.receive(.opened(token: session.token, kind: .plain))
        for message in [DrawingMessage.done(token: "x"), .cancel(token: "x"), .dirty(token: "x", true)] {
            session.receive(message)
        }
        #expect(!session.isDirty)
        #expect(!session.isClosed)

        // One with another token while a save is waited for
        page.answer = nil
        async let saved = session.save(.background)
        await waitUntil { !page.requests.isEmpty }
        session.receive(.saved(token: "x", bytes: bytes))
        session.receive(.unchanged(token: "x"))
        #expect(try TestVaults.snapshot(state) == before)
        session.receive(.unchanged(token: session.token))
        #expect(await saved)

        session.close()
        session.receive(.saved(token: session.token, bytes: bytes))
        #expect(try TestVaults.snapshot(state) == before)
    }

    @Test(arguments: [
        #""text""#, "7", "{}", "[]", #"{"type":"saved"}"#, #"{"type":"saved","token":"a"}"#,
        #"{"type":"saved","token":"a","bytes":7}"#, #"{"type":"opened","token":"a","kind":"script"}"#,
        #"{"type":"dirty","token":"a","dirty":"yes"}"#, #"{"type":"openLink","token":"a"}"#, #"{"type":"done","token":1}"#,
    ])
    func anythingElseIsNoMessage(json: String) throws {
        let body = try JSONSerialization.jsonObject(with: Data(json.utf8), options: .fragmentsAllowed)
        #expect(DrawingMessage(body) == nil)
    }

    @Test func theSameFileTwiceIsStoredOnce() async throws {
        let state = try makeState()
        let (id, ref) = try noteWithDrawing(in: state)
        let (session, page) = try await edit(ref, of: id, in: state)
        page.open()
        page.draw(testPNG("two"))
        #expect(await session.save(.background))
        let first = try ids(of: id, in: state)
        page.draw(testPNG("two"))
        #expect(await session.save(.lock))

        #expect(try ids(of: id, in: state) == first)
        #expect(page.outcomes == [first.first, first.first])
    }

    /// The page would take the answer to one file for the answer to the next.
    @Test func onlyOneSaveIsAskedForAtATime() async throws {
        let state = try makeState()
        let (id, ref) = try noteWithDrawing(in: state)
        let (session, page) = try await edit(ref, of: id, in: state)
        page.open()
        page.draw(testPNG("two"))
        page.answer = nil

        async let first = session.save(.background)
        async let second = session.save(.lock)
        await waitUntil { !page.requests.isEmpty }
        #expect(page.requests.count == 1)
        session.receive(.saved(token: session.token, bytes: testPNG("two").base64EncodedString()))

        #expect(await first)
        #expect(await second)
        #expect(page.requests.count == 2)
        #expect(page.outcomes.count == 1)
    }

    // MARK: - The page dies

    @Test func aPageThatDiesWithStrokesOnItSaysTheyAreGone() async throws {
        let state = try makeState()
        let (id, ref) = try noteWithDrawing(in: state)
        let (session, page) = try await edit(ref, of: id, in: state)
        page.open()
        page.draw(testPNG("two"))
        page.answer = nil
        async let saving = session.save(.lock)
        await waitUntil { !page.requests.isEmpty }

        session.pageDied()

        #expect(await !saving)
        #expect(session.isClosed)
        #expect(state.openDrawing == nil)
        #expect(state.userErrorMessage == L.inkLostOnLock)
    }

    @Test func aPageThatDiesWithNothingUnsavedJustCloses() async throws {
        let state = try makeState()
        let (id, ref) = try noteWithDrawing(in: state)
        let (session, page) = try await edit(ref, of: id, in: state)
        page.open()
        page.draw(testPNG("two"))
        #expect(await session.save(.background))

        session.pageDied()

        #expect(session.isClosed)
        #expect(state.userErrorMessage == nil)
    }

    /// The page had handed it over, so it's still here.
    @Test func aFileThatCouldNotBeStoredIsTriedOnceMoreWhenThePageDies() async throws {
        let state = try makeState()
        let (id, ref) = try noteWithDrawing(in: state)
        let (session, page) = try await edit(ref, of: id, in: state)
        page.open()
        page.draw(testPNG("two"))
        state.isReKeying = true
        await session.done()
        #expect(try ids(of: id, in: state) == [ref.id])
        state.isReKeying = false

        session.pageDied()

        #expect(try ids(of: id, in: state) != [ref.id])
    }
}
