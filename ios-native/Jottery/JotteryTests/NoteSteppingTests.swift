import Foundation
import Testing

@testable import Jottery

/// Previous and next in the bar step through the list as it's shown.
@MainActor
struct NoteSteppingTests {

    private func makeUnlockedState() throws -> AppState {
        let dir = FileManager.default.temporaryDirectory
            .appendingPathComponent("jottery-stepping-tests-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        let state = AppState()
        try state.initialise(database: DatabaseManager(path: dir.appendingPathComponent("test.db").path))
        state.keyManager.unlockWithKeyData(Data(repeating: 7, count: 32))
        state.isLocked = false
        return state
    }

    /// Three notes, listed in the order a, b, c.
    private func makeList() throws -> (AppState, [String]) {
        let state = try makeUnlockedState()
        let notes = try ["a", "b", "c"].map { try #require(try state.createNote(content: $0)) }
        state.filteredNotes = notes
        return (state, notes.map(\.id))
    }

    @Test func inTheMiddleBothWaysAreOpen() throws {
        let (state, ids) = try makeList()
        state.selectedNoteId = ids[1]
        #expect(state.adjacentNoteId(-1) == ids[0])
        #expect(state.adjacentNoteId(1) == ids[2])
    }

    @Test func itStopsAtTheEnds() throws {
        let (state, ids) = try makeList()
        state.selectedNoteId = ids[0]
        #expect(state.adjacentNoteId(-1) == nil)
        state.selectedNoteId = ids[2]
        #expect(state.adjacentNoteId(1) == nil)
    }

    @Test func withNothingOpenThereIsNowhereToGo() throws {
        let (state, _) = try makeList()
        state.selectedNoteId = nil
        #expect(state.adjacentNoteId(-1) == nil)
        #expect(state.adjacentNoteId(1) == nil)
    }

    @Test func aNoteTheListDoesntShowHasNoNeighbours() throws {
        let (state, ids) = try makeList()
        state.filteredNotes.removeAll { $0.id == ids[1] }  // as a search would
        state.selectedNoteId = ids[1]
        #expect(state.adjacentNoteId(-1) == nil)
        #expect(state.adjacentNoteId(1) == nil)
    }

    @Test func steppingOpensTheNeighbour() throws {
        let (state, ids) = try makeList()
        state.selectedNoteId = ids[1]
        state.openAdjacentNote(1)
        #expect(state.selectedNoteId == ids[2])
        state.openAdjacentNote(1)
        #expect(state.selectedNoteId == ids[2])
    }

    @Test func steppingSavesTheEditInProgress() throws {
        let (state, ids) = try makeList()
        state.selectedNoteId = ids[1]
        var edited = try #require(state.displayedNote(id: ids[1]))
        edited.content = "b, edited"
        state.pendingEditorNote = edited

        state.openAdjacentNote(-1)

        #expect(state.selectedNoteId == ids[0])
        #expect(state.displayedNote(id: ids[1])?.content == "b, edited")
    }

    @Test func aNewNoteFromTheArchiveGoesBackToNotes() throws {
        let (state, _) = try makeList()
        state.showArchive = true

        state.createNoteFromBar()

        #expect(state.showArchive == false)
        let opened = try #require(state.selectedNoteId)
        #expect(state.notes.contains { $0.id == opened })
    }
}
