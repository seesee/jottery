import SwiftUI
import Testing

@testable import Jottery

/// What a person is told of notes that aren't in step with the account, and what their answers do.
@MainActor
@Suite(.lettingGo, .serialized)
struct AccountHealthTests {
    private typealias Quick = MadeUp.Quick

    private func app() async throws -> AccountApp { try await AccountApp(.inside()) }

    /// A note here with something unsent, and what the server has under its name doesn't open.
    private func withDamaged(_ text: String = "mine") async throws -> (app: AccountApp, id: String) {
        let app = try await app()
        let id = try app.device.note("first")
        try await app.device.synced()
        app.device.server.plant(WireItem(id: id), in: app.device.account)
        try await app.device.syncing()
        try app.device.edit(id, text)
        try await app.state.loadNotes()
        app.account.countOutOfStep()
        return (app, id)
    }

    private func only(_ app: AccountApp) throws -> UnverifiedItem {
        let items = try app.device.sync.unverifiedItems()
        #expect(items.count == 1)
        return try #require(items.first)
    }

    private func showHealth(_ app: AccountApp) throws -> ShownScreen {
        try ShownScreen(NavigationStack { VaultHealthView() }, app: app.state)
    }

    // MARK: - Fetching again

    @Test("Fetching again what still can't be verified changes nothing here, and isn't called a success")
    func stillDamaged() async throws {
        let (app, id) = try await withDamaged()
        let item = try only(app)
        #expect(await app.account.fetchAgain(item) == .healthNotFetched)
        #expect(try app.device.text(id) == "mine" && only(app) == item)
        // As long as nobody knows what it is, its changes stay here
        #expect(app.account.unsentNotes == [id])
    }

    @Test("Fetched again, a good copy is stored as a sync would: the text that was typed here isn't lost")
    func fetchedAgain() async throws {
        let (app, id) = try await withDamaged()
        try app.device.plant(id, "theirs", chain: [SealedDevice.hash("theirs")])
        #expect(await app.account.fetchAgain(try only(app)) == .healthFetched)
        #expect(try app.device.sync.unverifiedItems().isEmpty && app.account.unsentNotes.isEmpty)
        #expect(try app.device.text(id) == "mine")
        #expect(try app.device.conflict(id)?.serverContent == "theirs")
        #expect(app.state.pendingConflicts.map(\.id) == [id])
    }

    @Test("What is being typed counts when a copy is fetched again") func whileTyping() async throws {
        let (app, id) = try await withDamaged("first")
        var typed = try #require(app.state.displayedNote(id: id))
        typed.content = "typed"
        app.state.pendingEditorNote = typed
        try app.device.plant(id, "theirs", chain: [SealedDevice.hash("theirs")])
        #expect(await app.account.fetchAgain(try only(app)) == .healthFetched)
        #expect(try app.device.text(id) == "typed" || app.device.historyTexts(id).contains("typed"))
        #expect(try app.device.conflict(id)?.serverContent == "theirs")
    }

    @Test("Whether the server has no such item any more or only can't be reached is told apart", arguments: [true, false])
    func gone(isReached: Bool) async throws {
        let (app, id) = try await withDamaged()
        let item = try only(app)
        if isReached {
            app.device.server.vault(of: app.device.account) { $0.items["note \(id)"] = nil }
        } else {
            app.device.server.change { $0.before = { _ in .failure(.notConnectedToInternet) } }
        }
        #expect(await app.account.fetchAgain(item) == (isReached ? .healthNotOnServer : .healthNotFetched))
        #expect(try app.device.sync.unverifiedItems().isEmpty == isReached)
        #expect(try app.device.text(id) == "mine")
    }

    @Test("A file that the server had damaged is fetched again, and then shows") func aFile() async throws {
        let app = try await app()
        let other = try app.device.another()
        let file = try other.file("a picture")
        try other.note("with a picture", files: [file])
        try await other.synced()
        let good = try #require(app.device.server.vault(of: app.device.account).blobs[file.id])
        app.device.server.vault(of: app.device.account) { $0.blobs[file.id] = Data(count: good.count) }
        try await app.device.syncing()
        let item = try only(app)
        #expect(item.kind == HeldBackItem.file && item.id == file.id)
        #expect(await app.account.fetchAgain(item) == .healthNotFetched)
        #expect(try only(app).id == file.id)
        app.device.server.vault(of: app.device.account) { $0.blobs[file.id] = good }
        #expect(await app.account.fetchAgain(item) == .healthFetched)
        #expect(try app.device.fileText(file) == "a picture" && app.device.sync.unverifiedItems().isEmpty)
    }

    // MARK: - On the screen

    @Test("What can't be verified is listed with its note and the reason, and goes over the server's only after a question")
    func replaces() async throws {
        let (app, id) = try await withDamaged()
        let screen = try showHealth(app)
        defer { screen.close() }
        await screen.shows(.healthUnverifiedTitle, .healthUnverifiedUnreadable, .healthUnverifiedHint)
        #expect(screen.texts.contains { $0.contains("mine") } && !screen.texts.contains(L.healthAllGood))
        try await screen.presses(.healthReplace)
        await screen.shows(.healthReplaceTitle, .healthReplaceMessage)
        #expect(try !only(app).isReplaced)
        try await screen.answers(L.account(.healthReplace))
        await screen.shows(.healthReplaced)
        // The server still has the other
        #expect(!screen.texts.contains(L.healthAllGood))
        #expect(app.account.unsentNotes.isEmpty)
        try await app.device.synced()
        #expect(try app.device.textOnServer(id) == "mine")
    }

    @Test("Only what this device has a copy of can go in the server's place") func whatCanBeReplaced() async throws {
        let app = try await app()
        let id = try app.device.note("has versions")
        try await app.device.synced()
        app.device.server.plant(WireItem(kind: "version", noteId: id), in: app.device.account)
        try await app.device.syncing()
        try await app.state.loadNotes()
        let row = try #require(app.account.health()?.unverified.first)
        #expect(row.title == "has versions" && row.item != nil && !row.canReplace)
    }

    @Test("What the server doesn't take is listed by the reason, and a note it lost is named") func heldAndLost() async throws {
        let app = try await app()
        let ids = try ["one", "two"].map { try app.device.note($0) }
        try app.device.write { db in
            for id in ids {
                try HeldBackItem(kind: "note", id: id, token: "t", reason: "tooLarge", heldAt: "2026-05-01T00:00:00.000Z").insert(db)
            }
        }
        try await app.state.loadNotes()
        var outcome = SealedSyncOutcome()
        outcome.lostByServer = [ids[1]]
        app.account.hasSynced(outcome)
        let health = try #require(app.account.health())
        #expect(health.held.map(\.reason) == [.healthHeldTooLarge] && health.held.first?.rows.count == 2)
        #expect(health.lost.map(\.title) == ["two"] && !health.isEmpty)
        let screen = try showHealth(app)
        defer { screen.close() }
        await screen.shows(.healthHeldTitle, .healthHeldTooLarge, .healthHeldHint)
    }

    @Test("An open note whose changes can't go up says so, and leads to where that is settled") func unsent() async throws {
        let (app, id) = try await withDamaged()
        let note = try #require(app.state.displayedNote(id: id))
        let screen = try ShownScreen(NavigationStack { NoteEditorView(note: note) }, app: app.state)
        defer { screen.close() }
        await screen.shows(.noteUnsent)
        try await screen.presses(.noteSettle)
        #expect(app.state.presentedSheet?.id == AppSheet.vaultHealth.id)
        // Settled, it's gone from the note
        #expect(app.account.replace(try only(app)) == .healthReplaced)
        await screen.shows("nothing of it any more") { !$0.says(.noteUnsent) }
    }

    // MARK: - Conflicts

    /// "mine" here, and "theirs" on the server.
    private func inConflict() async throws -> (app: AccountApp, other: SealedDevice, id: String) {
        let app = try await app()
        let id = try app.device.note("first")
        try await app.device.synced()
        let other = try app.device.another()
        try await other.synced()
        try other.edit(id, "theirs")
        try await other.synced()
        try app.device.edit(id, "mine")
        try await app.device.synced()
        try await app.state.loadNotes()
        await app.state.showWaitingConflicts(of: app.device.service)
        #expect(app.state.pendingConflicts.map(\.id) == [id])
        return (app, other, id)
    }

    private struct Conflict: View {
        @Environment(AppState.self) private var appState
        @State var last: ConflictInfo

        var body: some View {
            NavigationStack { ConflictDetailView(conflict: appState.pendingConflicts.first ?? last) }
        }
    }

    private func show(_ app: AccountApp) throws -> ShownScreen {
        try ShownScreen(Conflict(last: #require(app.state.pendingConflicts.first)), app: app.state)
    }

    @Test("A note that was deleted on the other side says so, and nobody is offered to keep both") func aDeletion() async throws {
        let (app, other, id) = try await inConflict()
        try other.notes.permanentlyDelete(id: id, key: SealedDevice.key)
        try await other.synced()
        try await app.device.synced()
        await app.state.showWaitingConflicts(of: app.device.service)
        let screen = try show(app)
        defer { screen.close() }
        await screen.shows(.conflictAcceptDeletion)
        #expect(!screen.buttons.contains(L.conflictKeepBoth) && !screen.buttons.contains(L.conflictKeepServer))
        let conflict = try #require(app.state.pendingConflicts.first)
        let side = try ShownScreen(
            NavigationStack { ConflictDetailView(conflict: conflict, showing: .server) }, app: app.state
        )
        await side.shows(.conflictDeleted)
        #expect(!side.texts.contains { $0.contains("theirs") }, "what there was before is no side of it any more")
        side.close()
        try await screen.presses(.conflictAcceptDeletion)
        await waitUntil { app.state.pendingConflicts.isEmpty }
        // As a deletion that is pulled: by way of the bin, where the text still is
        #expect(try app.device.stored(id)?.deleted ?? true)
    }

    @Test("An answer to a conflict that has changed meanwhile isn't carried out, and the new state is shown", arguments: [true, false])
    func changed(hasHeard: Bool) async throws {
        let (app, other, id) = try await inConflict()
        let seen = try #require(app.state.pendingConflicts.first)
        let screen = try hasHeard
            ? show(app) : ShownScreen(NavigationStack { ConflictDetailView(conflict: seen) }, app: app.state)
        defer { screen.close() }
        await screen.shows("the choice") { $0.buttons.contains(L.conflictKeepServer) }
        try other.edit(id, "theirs, later")
        try await other.synced()
        try await app.device.synced()
        if hasHeard {
            await app.state.showWaitingConflicts(of: app.device.service)
        } else {
            try screen.press(L.conflictKeepServer)
        }
        await screen.shows(.conflictChanged)
        #expect(try app.device.text(id) == "mine")
        #expect(app.state.pendingConflicts.first?.serverContent == "theirs, later")
        #expect(!screen.buttons.contains(L.conflictKeepServer), "not before it has been read")
    }

    @Test("A double tap answers a conflict once") func aDoubleTap() async throws {
        let (app, _, id) = try await inConflict()
        let screen = try show(app)
        defer { screen.close() }
        await screen.shows("the choice") { $0.buttons.contains(L.conflictKeepBoth) }
        try screen.press(L.conflictKeepBoth)
        try screen.press(L.conflictKeepBoth)
        await waitUntil { app.state.pendingConflicts.isEmpty }
        #expect(try app.device.notes.listActive(key: SealedDevice.key).map(\.content).sorted() == ["mine", "theirs"])
        #expect(try app.device.text(id) == "theirs")
        #expect(!screen.says(.conflictOver))
    }

    // MARK: - Late text

    @Test("An edit that waited for the unlock, and went only into the history, is said to be there", arguments: [true, false])
    func lateText(isJoined: Bool) async throws {
        let app = try await isJoined ? app() : AccountApp(.before(vaultsPassword: Quick.password))
        let id = try app.device.note("first")
        try await app.state.loadNotes()
        var fields = NoteEditorFields(note: try #require(app.state.displayedNote(id: id)))
        fields.content = "typed at the last moment"
        app.state.lock()
        #expect(!app.state.saveEditorEdit(fields))
        try app.device.edit(id, "changed elsewhere")
        try await app.state.unlock(password: Quick.password)
        #expect(try app.device.text(id) == "changed elsewhere")
        #expect(try app.device.historyTexts(id).contains("typed at the last moment"))
        // With today's servers the app says what it says today
        #expect((app.state.userErrorMessage == L.account(.lateHistory)) == isJoined)
    }
}
