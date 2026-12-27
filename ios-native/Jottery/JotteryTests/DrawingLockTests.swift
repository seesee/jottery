import CryptoKit
import Foundation
import SwiftUI
import Testing
import UIKit

@testable import Jottery

/// A drawing becomes a file only when its page is asked, which takes a while, and a
/// lock wipes the key it would be stored with. So whatever locks the app or sends it
/// away has it saved first, but is never stopped by it.
@MainActor
@Suite(.serialized)
struct DrawingLockTests {

    private static let password = "a password for tests"

    private func makeState() async throws -> AppState {
        let state = try await TestVaults.makeLegacyVault(password: Self.password)
        state.isFirstLaunch = false
        // A message stays, however long the machine takes.
        let never = AsyncGate()
        state.waitOutErrorMessage = { _ in await never.wait() }
        state.holdBackgroundTime = { {} }
        return state
    }

    /// A note with an empty canvas open on it.
    private func openCanvas(in state: AppState) throws -> (noteId: String, session: DrawingSession, page: FakeDrawingPage) {
        let note = try #require(try state.createNote(content: "text"))
        state.insertDrawing(in: note.id, at: nil)
        let session = try #require(state.openDrawing)
        let page = FakeDrawingPage(session)
        page.open()
        return (note.id, session, page)
    }

    private func attachments(of id: String, in state: AppState) throws -> [AttachmentRef] {
        let record = try #require(try state.noteRepo?.getRaw(id: id))
        return try JSONDecoder().decode([AttachmentRef].self, from: Data(record.attachments.utf8))
    }

    @Test("lock waits for the canvas to save")
    func lockWaits() async throws {
        let state = try await makeState()
        let (id, session, page) = try openCanvas(in: state)
        page.draw(testPNG("one"))
        page.answer = nil

        let locking = Task { await state.requestLock() }
        await waitUntil { !page.requests.isEmpty }

        #expect(page.requests == [.lock])
        #expect(state.isLocking)
        #expect(!state.isLocked)
        #expect(state.keyManager.masterKey != nil)

        session.receive(.saved(token: session.token, bytes: testPNG("one").base64EncodedString()))
        await locking.value

        #expect(state.isLocked)
        #expect(!state.isLocking)
        #expect(state.keyManager.masterKey == nil)
        #expect(state.openDrawing == nil)
        #expect(session.isClosed)
        #expect(try attachments(of: id, in: state).count == 1)

        try await state.unlock(password: Self.password)
        #expect(state.userErrorMessage == nil)
        #expect(state.displayedNote(id: id)?.content.contains("attachment:") == true)
    }

    /// As when iOS has already suspended the page of a canvas nobody has touched.
    @Test(arguments: [false, true])
    func onlyALossIsReportedAsOne(isDrawnOn: Bool) async throws {
        let state = try await makeState()
        state.pendingSaves.pause = { _ in }
        let (_, _, page) = try openCanvas(in: state)
        if isDrawnOn { page.draw(testPNG("one")) }
        page.answer = nil

        await state.requestLock()
        #expect(state.isLocked)
        try await state.unlock(password: Self.password)

        #expect(state.userErrorMessage == (isDrawnOn ? L.inkLostOnLock : nil))
    }

    @Test("a canvas that never answers does not stop the lock")
    func lockGoesAhead() async throws {
        let state = try await makeState()
        let (limitIsUp, pauses) = (AsyncGate(), PauseLog())
        state.pendingSaves.pause = { await pauses.record($0); await limitIsUp.wait() }
        let (id, session, page) = try openCanvas(in: state)
        page.draw(testPNG("one"))
        page.answer = nil

        let locking = Task { await state.requestLock() }
        await waitUntil { await limitIsUp.waitingCount == 1 }
        await waitUntil { !page.requests.isEmpty }
        #expect(!state.isLocked)
        await limitIsUp.open()
        await locking.value

        #expect(state.isLocked)
        #expect(state.keyManager.masterKey == nil)
        #expect(await pauses.pauses == [.seconds(30)])

        // An answer that comes after all changes nothing
        let before = try TestVaults.snapshot(state)
        session.receive(.saved(token: session.token, bytes: testPNG("one").base64EncodedString()))
        #expect(try TestVaults.snapshot(state) == before)
        #expect(try attachments(of: id, in: state).isEmpty)
    }

    @Test("what could not be saved is reported after unlocking")
    func reportedAfterUnlocking() async throws {
        let state = try await makeState()
        let (_, _, page) = try openCanvas(in: state)
        page.draw(testPNG("one"))
        page.answer = { .saveFailed(token: $0, isTooLarge: true) }

        await state.requestLock()
        #expect(state.isLocked)
        #expect(state.userErrorMessage == nil)

        try await state.unlock(password: Self.password)
        #expect(state.userErrorMessage == L.inkLostOnLock)
    }

    /// The drawing isn't where the user would look for it, and a message shown as
    /// the app locks is gone before they can read it.
    @Test func whereItWentIsReportedAfterUnlocking() async throws {
        let state = try await makeState()
        let (id, _, page) = try openCanvas(in: state)
        page.draw(testPNG("one"))
        try state.toggleLock(id: id)

        await state.requestLock()
        #expect(state.userErrorMessage == nil)

        try await state.unlock(password: Self.password)
        #expect(state.userErrorMessage == L.inkKeptInNewNote)
        #expect(state.notes.count == 2)
    }

    @Test("backgrounding saves the open drawing")
    func backgroundingSaves() async throws {
        let state = try await makeState()
        var (held, released) = (0, 0)
        state.holdBackgroundTime = {
            held += 1
            return { released += 1 }
        }
        let (id, session, page) = try openCanvas(in: state)
        page.draw(testPNG("one"))
        page.answer = nil

        state.handleScenePhaseChange(.background)
        await waitUntil { !page.requests.isEmpty }
        #expect(page.requests == [.background])
        #expect(held == 1)
        #expect(released == 0)

        session.receive(.saved(token: session.token, bytes: testPNG("one").base64EncodedString()))
        await waitUntil { released == 1 }

        #expect(released == 1)
        #expect(try attachments(of: id, in: state).count == 1)
        #expect(!session.isClosed, "the user goes on drawing when they come back")
        #expect(!state.isLocked)
    }

    /// The web process can be suspended before it has made the file, so it's asked as
    /// soon as the app stops being active. On the way back it isn't asked again.
    @Test func leavingTheScreenAsksForASaveAtOnce() async throws {
        let state = try await makeState()
        let (id, _, page) = try openCanvas(in: state)
        page.draw(testPNG("one"))

        state.handleScenePhaseChange(.inactive)
        await waitUntil { !page.requests.isEmpty }
        #expect(try attachments(of: id, in: state).count == 1)

        state.handleScenePhaseChange(.background)
        await waitUntil { page.requests.count == 2 }
        state.handleScenePhaseChange(.inactive)
        state.handleScenePhaseChange(.active)
        #expect(await state.pendingSaves.runAll(limit: .seconds(30)))
        #expect(page.requests.count == 3)
        #expect(try attachments(of: id, in: state).count == 1)
    }

    /// With the app in the background there's nobody to read it.
    @Test func whereItWentIsReportedOnComingBack() async throws {
        let state = try await makeState()
        let (id, _, page) = try openCanvas(in: state)
        page.draw(testPNG("one"))
        try state.toggleLock(id: id)

        state.handleScenePhaseChange(.background)
        await waitUntil { state.notes.count == 2 }
        #expect(state.userErrorMessage == nil)

        state.handleScenePhaseChange(.active)
        #expect(state.userErrorMessage == L.inkKeptInNewNote)
    }

    @Test("a lock with nothing pending is immediate")
    func immediateLock() async throws {
        let state = try await makeState()
        state.holdBackgroundTime = {
            Issue.record("asked for time to save nothing")
            return {}
        }

        state.startLock()

        #expect(state.isLocked)
        #expect(!state.isLocking)
        state.handleScenePhaseChange(.background)
    }

    @Test func aClosedCanvasNoLongerHoldsUpALock() async throws {
        let state = try await makeState()
        let (_, session, page) = try openCanvas(in: state)
        session.cancel()
        #expect(session.isClosed)

        state.startLock()

        #expect(state.isLocked)
        #expect(page.requests.isEmpty)
    }

    // MARK: - What locks the app

    @Test func theAutoLockTimerWaitsToo() async throws {
        let state = try await makeState()
        let (id, _, page) = try openCanvas(in: state)
        page.draw(testPNG("one"))

        state.keyManager.onAutoLock?()
        #expect(!state.isLocked)
        // It goes on firing until the app is locked
        state.keyManager.onAutoLock?()
        await waitUntil { state.isLocked }

        #expect(page.requests == [.lock])
        #expect(try attachments(of: id, in: state).count == 1)
    }

    /// The cover must stay until the lock is done, or the drawing would show.
    @Test func aReturnPastTheTimeoutStaysCoveredUntilItIsSaved() async throws {
        let state = try await makeState()
        let (id, session, page) = try openCanvas(in: state)
        page.draw(testPNG("one"))
        page.answer = nil
        state.keyManager.autoLockTimeout = 60
        let scene = try #require(UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }.first)
        let cover = PrivacyCoverController(appState: state)
        cover.coverIfNeeded(scene)
        #expect(cover.coverWindow(for: scene) != nil)
        state.backgroundedAt = .now - .seconds(120)

        cover.lift(from: scene)
        state.handleScenePhaseChange(.active)
        await waitUntil { !page.requests.isEmpty }

        #expect(!state.isLocked)
        #expect(cover.coverWindow(for: scene) != nil)

        session.receive(.saved(token: session.token, bytes: testPNG("one").base64EncodedString()))
        await waitUntil { cover.coverWindow(for: scene) == nil }
        #expect(state.isLocked)
        #expect(cover.coverWindow(for: scene) == nil)
        #expect(try attachments(of: id, in: state).count == 1)
    }

    // MARK: - The registry

    @Test func everySaveIsRunAndOneThatFailsIsTold() async {
        let saves = PendingSaves()
        var run: [String] = []
        let first = saves.register { run.append("a"); return false }
        _ = saves.register { run.append("b"); return true }

        #expect(await !saves.runAll(limit: .seconds(30)))
        #expect(run.sorted() == ["a", "b"])

        first.cancel()
        first.cancel()
        #expect(await saves.runAll(limit: .seconds(30)))
        #expect(run.sorted() == ["a", "b", "b"])
        #expect(!saves.isEmpty)
    }
}
