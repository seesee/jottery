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

    // MARK: - The note changes meanwhile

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

    // MARK: - With the real page

    @Test("writing off the bottom of the last page adds a page")
    func writingOn() async throws {
        let state = try makeState()
        let id = try #require(try state.createDrawingNote()).id
        let pages = state.drawingPages(ofNote: id)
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
        #expect(try labels(of: id, in: state) == [DrawingPages.defaultTitle(on: Date()), L.drawingPageLabel(2)])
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

        // Not lifted yet
        try await host.stroke(lifting: false)
        await waitUntil { session.isDirty }
        session.turn(.next)
        await turned(session, to: 1)
        try await host.stroke()
        try await host.stroke(at: 0.5)
        await waitUntil { session.isDirty }
        session.turn(.previous)
        await turned(session, to: 0)
        await session.done()
        #expect(try files(of: pages.noteId, in: state).map { try InkInFile.read($0).strokes.count } == [4, 5])
        #expect(try await host.run("document.querySelectorAll('.ink-surface').length") == "1")
    }
}
