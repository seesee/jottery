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

    // MARK: - With the list hidden

    // The list view used to be what refreshed the list as shown, when the number
    // of notes changed. Hidden, it isn't there to, and previous and next go by it.

    @Test func aNewNoteIsInTheListWithoutTheListViewsHelp() throws {
        let state = try makeUnlockedState()
        let first = try #require(try state.createNote(content: "first"))
        let second = try #require(try state.createNote(content: "second"))

        #expect(Set(state.filteredNotes.map(\.id)) == [first.id, second.id])
        #expect(state.adjacentNoteId(-1) != nil || state.adjacentNoteId(1) != nil)
    }

    @Test func aDeletedNoteLeavesTheListWithoutTheListViewsHelp() throws {
        let state = try makeUnlockedState()
        let kept = try #require(try state.createNote(content: "kept"))
        let gone = try #require(try state.createNote(content: "gone"))

        try state.deleteNote(id: gone.id)

        #expect(state.filteredNotes.map(\.id) == [kept.id])
    }

    @Test func anArchivedNoteLeavesTheListWithoutTheListViewsHelp() throws {
        let state = try makeUnlockedState()
        let kept = try #require(try state.createNote(content: "kept"))
        let archived = try #require(try state.createNote(content: "archived"))

        try state.archiveNote(id: archived.id)

        #expect(state.filteredNotes.map(\.id) == [kept.id])
    }

    @Test func aDuplicateIsInTheListWithoutTheListViewsHelp() throws {
        let state = try makeUnlockedState()
        let original = try #require(try state.createNote(content: "original"))

        try state.duplicateNote(id: original.id)

        #expect(state.filteredNotes.count == 2)
    }

    // MARK: - Select mode

    // Held here, not by the list view, which is rebuilt when a wide screen turns
    // narrow or back (folding, a resized window).

    @Test func selectModeAndWhatIsSelectedOutliveTheListView() throws {
        let state = try makeUnlockedState()
        let note = try #require(try state.createNote(content: "one"))

        state.isSelectingNotes = true
        state.selectedNoteIds = [note.id]

        #expect(state.isSelectingNotes)
        #expect(state.selectedNoteIds == [note.id])
    }

    @Test func endingSelectModeForgetsWhatWasSelected() throws {
        let state = try makeUnlockedState()
        state.isSelectingNotes = true
        state.selectedNoteIds = ["a", "b"]

        state.endSelectingNotes()

        #expect(state.isSelectingNotes == false)
        #expect(state.selectedNoteIds.isEmpty)
    }

    @Test func lockingEndsSelectMode() throws {
        let state = try makeUnlockedState()
        state.isSelectingNotes = true
        state.selectedNoteIds = ["a"]

        state.lock()

        #expect(state.isSelectingNotes == false)
        #expect(state.selectedNoteIds.isEmpty)
    }
}
