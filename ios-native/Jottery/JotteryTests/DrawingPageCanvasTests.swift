import CryptoKit
import Foundation
import SwiftUI
import Testing
import UIKit

@testable import Jottery

/// Going from page to page of a Drawing note on the canvas. With a stand-in for the
/// drawing page where the order of things matters, and with the real one where what it
/// draws does.
@MainActor
@Suite(.serialized)
struct DrawingPageCanvasTests {

    // MARK: - Set-up

    private func makeState() throws -> AppState {
        let state = try TestVaults.makeState()
        state.keyManager.unlockWithKeyData(Data(repeating: 7, count: 32))
        state.isLocked = false
        state.holdBackgroundTime = { {} }
        let never = AsyncGate()
        state.waitOutErrorMessage = { _ in await never.wait() }
        return state
    }

    private func png(_ n: Int) -> Data { testPNG("drawing \(n)") }

    private func makeNote(_ files: [Data], in state: AppState) throws -> DrawingPages {
        let id = try #require(try state.createNote(syntaxLanguage: NoteType.drawing)).id
        var lines: [String] = []
        for (index, file) in files.enumerated() {
            let ref = try #require(try state.addAttachment(
                to: id, data: file, filename: "a.ink.png", mimeType: "image/png"
            ))
            lines.append(DrawingNoteText.pageLine(label: "P\(index + 1)", attachmentId: ref.id))
        }
        try state.editDrawingNote(id) { _, listed in (lines.joined(separator: "\n"), listed) }
        let pages = state.drawingPages(ofNote: id)
        pages.refresh()
        return pages
    }

    private func three(in state: AppState) throws -> DrawingPages {
        try makeNote([1, 2, 3].map(png), in: state)
    }

    private func open(
        _ index: Int, of pages: DrawingPages, in state: AppState
    ) async throws -> (session: DrawingSession, page: FakeDrawingPage) {
        await state.draw(on: pages.pages[index].id, of: pages)
        let session = try #require(state.openDrawing)
        let page = FakeDrawingPage(session)
        page.answer = { .unchanged(token: $0) }
        page.open()
        return (session, page)
    }

    private func files(of id: String, in state: AppState) throws -> [Data] {
        let note = try #require(try state.storedNote(id: id))
        let key = try #require(state.keyManager.masterKey)
        return try DrawingNoteText.read(note.content).pages.map { page in
            let ref = try #require(DrawingFile.attachment(page.attachmentId, in: note.attachments))
            let blob = try #require(try state.attachmentRepo?.getBlob(id: ref.data))
            return try CryptoService.decrypt(CryptoService.parseEncryptedJSON(String(decoding: blob, as: UTF8.self)), key: key)
        }
    }

    private func labels(of id: String, in state: AppState) throws -> [String] {
        DrawingNoteText.read(try #require(try state.storedNote(id: id)).content).pages.map(\.label)
    }

    /// How many points each stroke on each page has.
    private func inkedPoints(of id: String, in state: AppState) throws -> [[Int]] {
        try files(of: id, in: state).map { try InkInFile.read($0).strokes.map(\.points) }
    }

    /// What another device's save of a page does here.
    private func replace(_ index: Int, of pages: DrawingPages, with file: Data, in state: AppState) throws {
        let note = try #require(try state.storedNote(id: pages.noteId))
        _ = try state.replaceAttachment(
            in: note.id, attachmentId: note.attachments[index].id, data: file, filename: "a.ink.png", mimeType: "image/png"
        )
    }

    private func turned(_ session: DrawingSession, to index: Int) async {
        await waitUntil { !session.isTurning }
        #expect(session.pages?.current == index)
    }

    // MARK: - Turning the page

    @Test("moving to the next page saves this one first")
    func savesFirst() async throws {
        let state = try makeState()
        let pages = try three(in: state)
        let (session, page) = try await open(0, of: pages, in: state)
        page.draw(png(11))
        let first = session.token
        session.turn(.next)
        await turned(session, to: 1)

        #expect(try files(of: pages.noteId, in: state) == [11, 2, 3].map(png))
        #expect(page.opened.map(\.bytes) == [png(1), png(2)])
        #expect(page.askedOf.allSatisfy { $0 == first })
        #expect(page.requests.allSatisfy { $0 == .page })
        #expect(session.token != first)
        #expect(session.isOpen && !session.isDirty)

        // And back, to what it has now
        session.turn(.previous)
        await turned(session, to: 0)
        #expect(page.opened.last?.bytes == png(11))
        page.draw(png(12))
        await session.done()
        #expect(session.isClosed)
        #expect(try files(of: pages.noteId, in: state) == [12, 2, 3].map(png))
        #expect(try labels(of: pages.noteId, in: state) == ["P1", "P2", "P3"])
    }

    @Test func turningWithNothingDrawnWritesNothing() async throws {
        let state = try makeState()
        let pages = try three(in: state)
        let before = try TestVaults.snapshot(state)
        let (session, page) = try await open(0, of: pages, in: state)
        for index in [1, 2] {
            session.turn(.next)
            await turned(session, to: index)
        }
        // There's none after the last
        #expect(!session.canTurn(.next))
        session.turn(.next)
        await turned(session, to: 2)
        session.turn(.add)
        await turned(session, to: 3)
        #expect(page.opened.last?.bytes == nil)
        await session.done()
        #expect(try TestVaults.snapshot(state) == before)
        #expect(pages.pages.count == 3, "a blank page doesn't stay")
    }

    @Test("strokes drawn while the page turns stay on the page they were drawn on")
    func strokesWhileTurning() async throws {
        let state = try makeState()
        let pages = try three(in: state)
        let (session, page) = try await open(0, of: pages, in: state)
        page.draw(png(11))
        page.drawnAsItTurns = png(12)
        session.turn(.next)
        await turned(session, to: 1)

        #expect(try files(of: pages.noteId, in: state) == [12, 2, 3].map(png))
        #expect(page.opened.map(\.bytes) == [png(1), png(2), png(2)])
    }

    @Test("quick next-next-add saves each page to itself")
    func quick() async throws {
        let state = try makeState()
        let pages = try three(in: state)
        let (session, page) = try await open(0, of: pages, in: state)
        page.draw(png(11))
        session.turn(.next)
        session.turn(.next)
        session.turn(.add)
        await turned(session, to: 3)
        #expect(page.opened.map(\.bytes) == [png(1), png(2), png(3), nil])
        #expect(try files(of: pages.noteId, in: state) == [11, 2, 3].map(png))

        page.draw(png(4))
        session.turn(.previous)
        session.turn(.previous)
        await turned(session, to: 1)
        page.draw(png(12))
        await session.done()
        #expect(try files(of: pages.noteId, in: state) == [11, 12, 3, 4].map(png))
        #expect(try labels(of: pages.noteId, in: state) == ["P1", "P2", "P3", L.drawingPageLabel(4)])
    }

    @Test func doneInTheMiddleOfATurnSavesAndCloses() async throws {
        let state = try makeState()
        let pages = try three(in: state)
        let (session, page) = try await open(0, of: pages, in: state)
        page.draw(png(11))
        session.turn(.next)
        await session.done()
        #expect(session.isClosed)
        #expect(state.openDrawing == nil)
        #expect(try files(of: pages.noteId, in: state) == [11, 2, 3].map(png))
    }

    @Test("a failed save keeps me on the page with my strokes")
    func failedSave() async throws {
        let state = try makeState()
        let pages = try three(in: state)
        let (session, page) = try await open(0, of: pages, in: state)
        page.draw(png(11))
        state.isReKeying = true
        session.turn(.next)
        session.turn(.next)
        await turned(session, to: 0)

        #expect(session.errorMessage == L.inkSaveFailed)
        #expect(page.opened.count == 1)
        #expect(session.hasUnsaved)
        // The way out that leaves it
        session.cancel()
        #expect(session.question == .discard)
        session.question = nil

        state.isReKeying = false
        session.turn(.next)
        await turned(session, to: 1)
        #expect(try files(of: pages.noteId, in: state) == [11, 2, 3].map(png))
        #expect(session.errorMessage == nil)
    }

    @Test("lock on page two of three saves page two")
    func lock() async throws {
        let state = try makeState()
        let pages = try three(in: state)
        let (session, page) = try await open(0, of: pages, in: state)
        session.turn(.next)
        await turned(session, to: 1)
        page.draw(png(12))

        await state.requestLock()

        #expect(state.isLocked)
        #expect(session.isClosed)
        state.keyManager.unlockWithKeyData(Data(repeating: 7, count: 32))
        #expect(try files(of: pages.noteId, in: state) == [1, 12, 3].map(png))
        #expect(state.drawingPages(ofNote: pages.noteId).pages.map(\.label) == ["P1", "P2", "P3"])
    }

    /// It's asked of the page before, which has gone by the time that it hears.
    @Test func aLockAsThePageTurnsIsAnswered() async throws {
        let state = try makeState()
        let pages = try three(in: state)
        let (session, page) = try await open(0, of: pages, in: state)
        page.draw(png(11))
        session.turn(.next)
        await state.requestLock()
        #expect(state.isLocked)
        state.keyManager.unlockWithKeyData(Data(repeating: 7, count: 32))
        #expect(try files(of: pages.noteId, in: state) == [11, 2, 3].map(png))
    }

    @Test("a page that cannot be edited is not opened for drawing")
    func uneditable() async throws {
        let state = try makeState()
        let pages = try three(in: state)
        let (session, page) = try await open(0, of: pages, in: state)
        page.kinds = [png(2): .newer]
        page.draw(png(11))
        session.turn(.next)
        // Passed over, as is one whose file isn't here
        await turned(session, to: 2)
        #expect(session.isOpen)
        #expect(state.userErrorMessage == L.inkNewer)
        #expect(pages.pages.map(\.status) == [.drawing, .newer, .drawing])
        session.turn(.previous)
        await turned(session, to: 0)
        #expect(page.opened.map(\.bytes) == [png(1), png(2), png(3), png(11)])
        #expect(try files(of: pages.noteId, in: state) == [11, 2, 3].map(png))
    }

    @Test func ifNoOtherPageCanBeEditedItGoesBackToTheOneItLeft() async throws {
        let state = try makeState()
        let pages = try makeNote([1, 2].map(png), in: state)
        let (session, page) = try await open(0, of: pages, in: state)
        page.kinds = [png(2): .tooDetailed]
        session.turn(.next)
        await turned(session, to: 0)
        #expect(session.isOpen && !session.isClosed)
        #expect(!session.canTurn(.next))
        page.draw(png(11))
        await session.done()
        #expect(try files(of: pages.noteId, in: state) == [11, 2].map(png))
    }

    @Test func aPageWhoseFileIsNotHereIsPassedOver() async throws {
        let state = try makeState()
        let pages = try three(in: state)
        let note = try #require(try state.storedNote(id: pages.noteId))
        try #require(state.attachmentRepo).deleteBlob(id: note.attachments[1].data)
        let (session, page) = try await open(0, of: pages, in: state)
        session.turn(.next)
        await turned(session, to: 2)
        #expect(page.opened.map(\.bytes) == [png(1), png(3)])
    }

    // MARK: - The pen is down

    @Test("Done does not wait for the pen behind a page turn")
    func doneWithThePenDown() async throws {
        let state = try makeState()
        let pages = try three(in: state)
        let (session, page) = try await open(0, of: pages, in: state)
        page.draw(png(11))
        page.isPenDown = true
        session.turn(.next)
        await waitUntil { page.requests == [.page] }
        await session.done()
        #expect(session.isClosed)
        #expect(page.requests == [.page, .done])
        #expect(try files(of: pages.noteId, in: state) == [11, 2, 3].map(png))
    }

    /// Done waits for the note's new picture, which a phone can take a moment over. The
    /// turn that the pen was holding up mustn't go on behind it.
    @Test("a page turn that Done overtook goes no further")
    func doneEndsTheTurn() async throws {
        let state = try makeState()
        let gate = AsyncGate()
        state.pageThumbnails.willPrime = { await gate.wait() }
        state.attachmentThumbnails.willPrime = { await gate.wait() }
        let pages = try three(in: state)
        let (session, page) = try await open(0, of: pages, in: state)
        page.draw(png(11))
        page.isPenDown = true
        session.turn(.next)
        await waitUntil { page.requests == [.page] }
        let done = Task { await session.done() }
        await waitUntil { await gate.waitingCount > 0 }
        await waitUntil { !session.isTurning }
        #expect(page.requests == [.page, .done])
        #expect(page.opened.map(\.bytes) == [png(1)])
        #expect(!session.isClosed)
        await gate.open()
        await done.value
        #expect(session.isClosed)
        #expect(try files(of: pages.noteId, in: state) == [11, 2, 3].map(png))
    }

    @Test("a lock does not wait for the pen behind a page turn")
    func lockWithThePenDown() async throws {
        let state = try makeState()
        let pages = try three(in: state)
        let (session, page) = try await open(0, of: pages, in: state)
        page.draw(png(11))
        page.isPenDown = true
        session.turn(.next)
        await waitUntil { page.requests == [.page] }
        await state.requestLock()
        #expect(state.isLocked)
        #expect(page.requests.prefix(2) == [.page, .lock])
        state.keyManager.unlockWithKeyData(Data(repeating: 7, count: 32))
        #expect(try files(of: pages.noteId, in: state) == [11, 2, 3].map(png))
    }

    @Test func goingToTheBackgroundSavesAtOnceAndThePageTurnsAfterAll() async throws {
        let state = try makeState()
        let pages = try three(in: state)
        let (session, page) = try await open(0, of: pages, in: state)
        page.draw(png(11))
        page.isPenDown = true
        session.turn(.next)
        await waitUntil { page.requests == [.page] }
        let isSaved = await state.pendingSaves.runAll(limit: AppState.backgroundSaveLimit)
        #expect(isSaved)
        #expect(page.requests.prefix(2) == [.page, .background])
        await turned(session, to: 1)
        #expect(try files(of: pages.noteId, in: state) == [11, 2, 3].map(png))
    }

    // MARK: - The note changes meanwhile

    @Test("a page replaced elsewhere is shown as it is now if nothing on it is unsaved")
    func reloaded() async throws {
        let state = try makeState()
        let pages = try three(in: state)
        let (session, page) = try await open(1, of: pages, in: state)
        try replace(1, of: pages, with: png(22), in: state)
        pages.refresh()
        await waitUntil { page.opened.count == 2 }
        #expect(page.opened.last?.bytes == png(22))
        await turned(session, to: 1)

        page.draw(png(23))
        await session.done()
        #expect(try files(of: pages.noteId, in: state) == [1, 23, 3].map(png), "no extra page")
    }

    @Test("a page replaced elsewhere waits for unsaved strokes, which stay as a page")
    func notReloaded() async throws {
        let state = try makeState()
        let pages = try three(in: state)
        let (session, page) = try await open(1, of: pages, in: state)
        page.draw(png(12))
        try replace(1, of: pages, with: png(22), in: state)
        pages.refresh()
        for _ in 0..<20 { await Task.yield() }
        #expect(page.opened.count == 1)
        let isSaved = await session.save(.background)
        #expect(isSaved)
        #expect(try files(of: pages.noteId, in: state) == [1, 22, 12, 3].map(png))
        for _ in 0..<20 { await Task.yield() }
        #expect(page.opened.count == 1, "it goes on with the page that has them")
        #expect(pages.current == 2)
    }

    @Test func strokesDrawnAsAReplacedPageLoadsStay() async throws {
        let state = try makeState()
        let pages = try three(in: state)
        let (session, page) = try await open(1, of: pages, in: state)
        page.drawnAsItTurns = png(12)
        try replace(1, of: pages, with: png(22), in: state)
        pages.refresh()
        await waitUntil { page.opened.count == 2 }
        await turned(session, to: 2)
        #expect(session.isOpen)
        #expect(try files(of: pages.noteId, in: state) == [1, 22, 12, 3].map(png))
    }

    @Test func aReplacedPageWhoseFileIsNotHereYetIsLoadedOnceItIs() async throws {
        let state = try makeState()
        let pages = try three(in: state)
        let (session, page) = try await open(1, of: pages, in: state)
        try replace(1, of: pages, with: png(22), in: state)
        let ref = try #require(try state.storedNote(id: pages.noteId)).attachments[1]
        let store = try #require(state.attachmentRepo)
        let blob = try #require(try store.getBlob(id: ref.data))
        try store.deleteBlob(id: ref.data)
        pages.refresh()
        for _ in 0..<20 { await Task.yield() }
        #expect(page.opened.count == 1 && session.isOpen)

        try store.storeBlob(id: ref.data, mimeType: "image/png", size: 1, data: blob)
        pages.refresh()
        await waitUntil { page.opened.count == 2 }
        #expect(page.opened.last?.bytes == png(22))
    }

    @Test func aNoteLockedMeanwhileLeavesTheStrokesInANewOne() async throws {
        let state = try makeState()
        let pages = try three(in: state)
        let (session, page) = try await open(1, of: pages, in: state)
        page.draw(png(12))
        try state.toggleLock(id: pages.noteId)
        session.turn(.next)
        await turned(session, to: 1)
        #expect(page.opened.count == 1, "no other page can be drawn on")
        #expect(try files(of: pages.noteId, in: state) == [1, 2, 3].map(png))
        let made = try #require(state.notes.first { $0.id != pages.noteId })
        #expect(made.syntaxLanguage == NoteType.drawing)
        #expect(try files(of: made.id, in: state) == [png(12)])
        await session.done()
        #expect(session.isClosed)
    }

    @Test func aPageReplacedMeanwhileIsKeptBesideTheOther() async throws {
        let state = try makeState()
        let pages = try three(in: state)
        let (session, page) = try await open(1, of: pages, in: state)
        page.draw(png(12))
        // As a save from another device
        let note = try #require(try state.storedNote(id: pages.noteId))
        _ = try state.replaceAttachment(
            in: note.id, attachmentId: note.attachments[1].id, data: png(22), filename: "a.ink.png", mimeType: "image/png"
        )
        session.turn(.next)
        await turned(session, to: 3)
        #expect(try files(of: pages.noteId, in: state) == [1, 22, 12, 3].map(png))
        #expect(page.opened.last?.bytes == png(3))
    }

    // MARK: - What goes along

    @Test func toolsAndPaperGoToTheNextPage() async throws {
        let state = try makeState()
        let pages = try three(in: state)
        let (session, page) = try await open(2, of: pages, in: state)
        #expect(page.opened[0].isPage)
        #expect(page.opened[0].carry == nil && page.opened[0].paper == nil)
        let carry = Data("{\"tool\":\"pencil\"}".utf8)
        session.receive(.tools(token: session.token, carry: carry, paper: "grid"))
        session.receive(.tools(token: "another", carry: Data(), paper: "dots"))
        session.turn(.add)
        await turned(session, to: 3)
        #expect(page.opened[1].carry == carry)
        #expect(page.opened[1].paper == "grid")
        await session.done()

        // And to a page opened later
        let (_, later) = try await open(0, of: pages, in: state)
        #expect(later.opened[0].carry == carry)
    }

    @Test func theCanvasOfATextNoteHasNoPages() async throws {
        let state = try makeState()
        let id = try #require(try state.createNote(content: "text")).id
        state.insertDrawing(in: id, at: nil)
        let session = try #require(state.openDrawing)
        let page = FakeDrawingPage(session)
        page.open()
        #expect(!page.opened[0].isPage)
        session.receive(.overflow(token: session.token))
        session.turn(.add)
        #expect(!session.isTurning)
        #expect(!session.canTurn(.add))
    }

    /// Escape on a keyboard: a page has no Cancel, as what is on it is saved in any case.
    @Test func cancelSavesAPage() async throws {
        let state = try makeState()
        let pages = try three(in: state)
        let (session, page) = try await open(0, of: pages, in: state)
        page.draw(png(11))
        session.cancel()
        await waitUntil { session.isClosed }
        #expect(try files(of: pages.noteId, in: state) == [11, 2, 3].map(png))
    }

    @Test("closing the message leaves the way out")
    func cancelStays() async throws {
        let state = try makeState()
        let pages = try three(in: state)
        let (session, page) = try await open(0, of: pages, in: state)
        #expect(!session.offersCancel)
        page.draw(png(11))
        state.isReKeying = true
        _ = await session.save(.background)
        #expect(session.offersCancel)
        session.errorMessage = nil
        #expect(session.offersCancel)
        session.cancel()
        #expect(session.question == .discard)
        session.question = nil
        state.isReKeying = false
        _ = await session.save(.background)
        #expect(!session.offersCancel)
    }

    // MARK: - With the real page

    @Test("a stroke begun after an overflow keeps every point")
    func strokeAcrossAnOverflow() async throws {
        let state = try makeState()
        let id = try #require(try state.createDrawingNote()).id
        let pages = state.drawingPages(ofNote: id)
        await state.draw(on: pages.pages[0].id, of: pages)
        let session = try #require(state.openDrawing)
        let host = try await DrawingPageHost.show(session, in: state)
        defer { host.close() }

        try await host.strokeOffTheBottom(thenLongStroke: 0..<10)
        for start in stride(from: 10, to: 40, by: 5) {
            try await host.frames(5)
            try await host.longStroke(start..<start + 5)
        }
        #expect(pages.current == 0, "the page stays for as long as the pen is down")
        try await host.longStroke(40..<41)
        await waitUntil { pages.current == 1 && !session.isTurning }
        let points = try inkedPoints(of: id, in: state)
        #expect(points.map(\.last) == [41], "\(points)")
    }

    @Test("with the pen down on the real page, Done and a lock save at once", arguments: [false, true])
    func realPenDown(locks: Bool) async throws {
        let state = try makeState()
        let file = try #require(InkFixture.data("valid.ink.png"))
        let pages = try makeNote([file, file], in: state)
        await state.draw(on: pages.pages[0].id, of: pages)
        let session = try #require(state.openDrawing)
        let host = try await DrawingPageHost.show(session, in: state)
        defer { host.close() }

        try await host.longStroke(0..<20)
        await waitUntil { session.isDirty }
        session.turn(.next)
        try await host.frames(10)
        #expect(session.isTurning && pages.current == 0)
        if locks { await state.requestLock() } else { await session.done() }

        #expect(session.isClosed)
        state.keyManager.unlockWithKeyData(Data(repeating: 7, count: 32))
        let points = try inkedPoints(of: pages.noteId, in: state)
        #expect(points.map(\.count) == [4, 3])
        #expect((points[0].last ?? 0) >= 20)
    }

    @Test("a page replaced elsewhere is loaded while the canvas shows")
    func realReload() async throws {
        let state = try makeState()
        let file = try #require(InkFixture.data("valid.ink.png"))
        let pages = try makeNote([file, file], in: state)
        await state.draw(on: pages.pages[0].id, of: pages)
        let session = try #require(state.openDrawing)
        let host = try await DrawingPageHost.show(session, in: state)
        defer { host.close() }
        let before = session.token
        // Nobody but the canvas is there to hear of it
        try replace(0, of: pages, with: file, in: state)
        await waitUntil { session.token != before }
        #expect(session.token != before)
        #expect(session.isOpen && pages.current == 0)
        #expect(!pages.isReplaced)
    }

    @Test("writing off the bottom of the last page adds a page")
    func writingOn() async throws {
        let state = try makeState()
        let id = try #require(try state.createDrawingNote()).id
        let noon = try #require(Date(iso8601: "2026-12-27T12:00:00Z"))
        let pages = DrawingPages(appState: state, noteId: id, now: { noon })
        await state.draw(on: pages.pages[0].id, of: pages)
        let session = try #require(state.openDrawing)
        let host = try await DrawingPageHost.show(session, in: state)
        defer { host.close() }

        try await host.strokeOffTheBottom()
        await waitUntil { pages.current == 1 && !session.isTurning }
        #expect(pages.pages.map(\.status) == [.drawing, .new])
        #expect(try files(of: id, in: state).map { try InkInFile.read($0).strokes.count } == [1])

        try await host.stroke()
        await waitUntil { session.isDirty }
        try await host.stroke(at: 0.5)
        await session.done()
        #expect(session.isClosed)
        #expect(try files(of: id, in: state).map { try InkInFile.read($0).strokes.count } == [1, 2])
        #expect(try labels(of: id, in: state) == [DrawingPages.defaultTitle(on: noon), L.drawingPageLabel(2)])
    }

    @Test func turningToARealPageAndBackKeepsEveryStroke() async throws {
        let state = try makeState()
        let file = try #require(InkFixture.data("valid.ink.png"))
        let pages = try makeNote([file, file], in: state)
        await state.draw(on: pages.pages[0].id, of: pages)
        let session = try #require(state.openDrawing)
        let host = try await DrawingPageHost.show(session, in: state)
        defer { host.close() }
        #expect(try await host.run("document.querySelectorAll('.ink-done').length") == "0", "Done is in the app's own bar")

        // The pen is lifted only after the turn was asked for
        try await host.longStroke(0..<20)
        await waitUntil { session.isDirty }
        session.turn(.next)
        try await host.frames(10)
        try await host.longStroke(20..<41)
        await turned(session, to: 1)
        try await host.stroke()
        try await host.stroke(at: 0.5)
        await waitUntil { session.isDirty }
        session.turn(.previous)
        await turned(session, to: 0)
        await session.done()
        #expect(try files(of: pages.noteId, in: state).map { try InkInFile.read($0).strokes.count } == [4, 5])
        #expect(try inkedPoints(of: pages.noteId, in: state)[0].last == 41, "every point")
        #expect(try await host.run("document.querySelectorAll('.ink-surface').length") == "1")
    }
}
