import Foundation
import Testing

@testable import Jottery

/// `lock()` and `wipeAllData()` each had their own list of what to clear, and
/// the lists had drifted (ios-12): a wipe left the note selection, the
/// account-key prompt and the Face ID offer's answer behind, so a new vault
/// made after a wipe was never offered Face ID.
@MainActor
struct SessionResetTests {

    private func makeUnlockedState() async throws -> (AppState, UserDefaults) {
        let state = try TestVaults.makeState()
        let defaults = try #require(UserDefaults(suiteName: "session-reset-tests-\(UUID().uuidString)"))
        state.defaults = defaults
        try await state.createVault(password: "notes-password-correct-horse")
        return (state, defaults)
    }

    private func inbox() throws -> URL {
        let root = FileManager.default.temporaryDirectory
            .appendingPathComponent("session-reset-tests-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(at: root, withIntermediateDirectories: true)
        return root
    }

    /// Everything a session leaves in memory, set to something.
    private func fill(_ state: AppState) throws {
        let note = try #require(try state.createNote(content: "a note"))
        let archived = try #require(try state.createNote(content: "archived"))
        try state.archiveNote(id: archived.id)
        state.selectedNoteId = note.id
        state.isSelectingNotes = true
        state.selectedNoteIds = [note.id]
        state.needsNotesPasswordForAccountKey = true
        state.accountKeyNotice = .passwordChangedElsewhere
        state.notesRemovedByServer = ["gone"]
        state.offersFaceID = true
        state.presentedSheet = .settings
        state.recentSearches.record("looked for")
        state.syncError = L.syncAttachmentsTooLarge("plan.png")
        state.syncStatusMessage = L.syncStatusUpToDate
    }

    /// What both must leave empty.
    private func expectNoSession(in state: AppState) {
        #expect(state.isLocked)
        #expect(state.keyManager.masterKey == nil)
        #expect(state.notes.isEmpty)
        #expect(state.archivedNotes.isEmpty)
        #expect(state.filteredNotes.isEmpty)
        #expect(state.savedSearches.isEmpty)
        #expect(state.pendingConflicts.isEmpty)
        #expect(state.inboxItems.isEmpty)
        #expect(state.selectedNoteId == nil)
        #expect(!state.isSelectingNotes)
        #expect(state.selectedNoteIds.isEmpty)
        #expect(!state.needsNotesPasswordForAccountKey)
        #expect(state.accountKeyNotice == nil)
        #expect(state.notesRemovedByServer.isEmpty)
        #expect(!state.offersFaceID)
        #expect(state.presentedSheet == nil)
        #expect(state.recentSearches.queries.isEmpty)
        #expect(state.syncError == nil)
        #expect(state.syncStatusMessage == nil)
    }

    @Test func lockingLeavesNothingOfTheSession() async throws {
        let (state, _) = try await makeUnlockedState()
        try fill(state)

        state.lock()

        expectNoSession(in: state)
    }

    @Test func wipingLeavesNothingOfTheSession() async throws {
        let (state, _) = try await makeUnlockedState()
        try fill(state)

        state.wipeAllData(sharedInboxRoot: try inbox())

        expectNoSession(in: state)
        #expect(state.searchQuery.isEmpty)
        #expect(state.isFirstLaunch)
    }

    /// "Not now" was an answer about the vault that's gone.
    @Test func aVaultMadeAfterAWipeIsOfferedFaceIDAgain() async throws {
        let (state, defaults) = try await makeUnlockedState()
        state.declineFaceID()
        #expect(defaults.bool(forKey: AppState.faceIDDeclinedKey))

        state.wipeAllData(sharedInboxRoot: try inbox())

        #expect(!defaults.bool(forKey: AppState.faceIDDeclinedKey))
        #expect(AppState.shouldOfferFaceID(
            isAvailable: true, isEnabled: false, wasDeclined: defaults.bool(forKey: AppState.faceIDDeclinedKey)
        ))
    }

    /// Locking is not a new vault: the answer stands.
    @Test func lockingKeepsTheAnswerToTheFaceIDOffer() async throws {
        let (state, defaults) = try await makeUnlockedState()
        state.declineFaceID()

        state.lock()

        #expect(defaults.bool(forKey: AppState.faceIDDeclinedKey))
    }

    /// A search is the user's, not the session's: it's still there after
    /// unlocking, as it always was. A wipe clears it.
    @Test func lockingKeepsWhatWasBeingSearchedFor() async throws {
        let (state, _) = try await makeUnlockedState()
        state.searchQuery = "groceries"

        state.lock()

        #expect(state.searchQuery == "groceries")
    }
}
