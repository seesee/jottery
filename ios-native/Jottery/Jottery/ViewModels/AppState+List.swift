import SwiftUI

/// What the note list needs beyond the plain note operations in `AppState`.
extension AppState {

    // MARK: - The Editor's Unsaved Edits

    /// Save an edit the editor is still holding for any of these notes, for an
    /// action that's about to read the note or take it away. Its debounced save
    /// would come too late: a note that has since been archived takes no more. Returns
    /// false if the edit couldn't be saved, which the user has been told, and the action
    /// shouldn't go ahead.
    @discardableResult
    func saveEditorEdits(toNotes ids: Set<String>) -> Bool {
        guard let pending = pendingEditorNote, ids.contains(pending.id) else { return true }
        return saveEditorEdit(NoteEditorFields(note: pending))
    }

    /// The same for the name of a drawing's page too, before the person's own act takes these notes away,
    /// or locks them. Afterwards, what was typed would seem to be for a note that was changed elsewhere,
    /// and go into a new one.
    func saveOpenEdits(toNotes ids: Set<String>) -> Bool {
        ids.allSatisfy { drawingPages[$0]?.saveName() ?? true } && saveEditorEdits(toNotes: ids)
    }

    /// An edit staged for a note that has since been locked, archived or deleted,
    /// which `saveEditorEdits` would make a new note of.
    func editNoteCannotTake(id: String) -> NoteEditorFields? {
        guard let pending = pendingEditorNote, pending.id == id else { return nil }
        if let latest = displayedNote(id: id), !latest.locked, !latest.archived { return nil }
        return NoteEditorFields(note: pending)
    }

    // MARK: - Previous and Next

    /// The note `offset` places from the open one in the list as shown, with its
    /// search, order and archive. Nil at either end, with nothing open, and when
    /// the open note isn't in the list (a search has left it out).
    func adjacentNoteId(_ offset: Int) -> String? {
        guard let id = selectedNoteId,
              let index = filteredNotes.firstIndex(where: { $0.id == id }) else { return nil }
        let target = index + offset
        guard filteredNotes.indices.contains(target) else { return nil }
        return filteredNotes[target].id
    }

    /// Open that note, saving what the editor holds first, as picking it in the
    /// list would.
    func openAdjacentNote(_ offset: Int) {
        guard let current = selectedNoteId, let target = adjacentNoteId(offset) else { return }
        guard saveEditorEdits(toNotes: [current]) else { return }
        selectedNoteId = target
    }

    // MARK: - New Note from the Bar

    /// The bar's new note is there whatever the list shows. From the archive it
    /// goes back to the notes, where the new one is.
    func createNoteFromBar() {
        createFromBar { try createNote() }
    }

    func createDrawingFromBar() {
        createFromBar { try createDrawingNote() }
    }

    private func createFromBar(_ create: () throws -> DecryptedNote?) {
        if showArchive {
            showArchive = false
            scheduleSearch()
        }
        do {
            _ = try create()
        } catch {
            reportError(L.errorCouldntCreateNote)
        }
    }

    // MARK: - Combining Notes

    /// Make one note from these, oldest first, send them to the bin and open the
    /// new one. Notes that can't be changed are left out, as `NoteCombining` says.
    /// Returns the new note's id.
    @discardableResult
    func combineNotes(ids: Set<String>, mergeTags: Bool) async throws -> String? {
        guard !isReKeying else { throw AppStateError.vaultBusy }
        guard let noteRepo, let key = keyManager.masterKey else { return nil }
        guard saveOpenEdits(toNotes: ids) else { return nil }

        let selected = NoteCombining.combinable((notes + archivedNotes).filter { ids.contains($0.id) })
        guard selected.count >= 2 else { throw NoteCombining.Failure.tooFewNotes }

        let combinedId = try await Task.detached(priority: .userInitiated) {
            try noteRepo.combine(selected, mergeTags: mergeTags, key: key)
        }.value

        try await loadNotes()
        selectedNoteId = combinedId
        scheduleAutoSync()
        return combinedId
    }

    // MARK: - Importing

    /// Bring the lists up to date once the import sheet has gone. A failure here
    /// leaves the list out of date, so it's reported rather than ignored.
    func reloadAfterImport() async {
        do {
            try await loadNotes()
        } catch {
            reportError(error.localizedDescription)
        }
    }

    // MARK: - Saved Searches

    func updateSavedSearch(id: String, name: String, query: String) throws {
        guard !isReKeying else { throw AppStateError.vaultBusy }
        guard let savedSearchRepo, let key = keyManager.masterKey else { return }
        try savedSearchRepo.update(id: id, name: name, query: query, key: key)
        if let index = savedSearches.firstIndex(where: { $0.id == id }) {
            savedSearches[index].name = name
            savedSearches[index].query = query
        }
        scheduleAutoSync()
    }

    /// What a list's `onMove` hands over.
    func moveSavedSearches(fromOffsets source: IndexSet, toOffset destination: Int) throws {
        guard let savedSearchRepo else { return }
        var moved = savedSearches
        moved.move(fromOffsets: source, toOffset: destination)
        savedSearches = try savedSearchRepo.reorder(moved, key: keyManager.masterKey)
        scheduleAutoSync()
    }

    // MARK: - Searching

    /// Remember the current search, once it's been used: submitted, or a result
    /// opened. Filtering as each letter goes in doesn't count.
    func recordRecentSearch() {
        recentSearches.record(searchQuery)
    }

    /// Show the notes with this tag, in whichever view is showing.
    func browse(tag: String) {
        searchQuery = SearchSuggestions.query(forTag: tag)
    }

    /// Change between the notes and the archive, leaving the search as it is.
    func toggleArchiveView() {
        showArchive.toggle()
        selectedNoteId = nil
    }

    // MARK: - Keyboard Commands

    /// Whether there's a vault open to act on.
    var acceptsCommands: Bool {
        !isLocked && !isFirstLaunch && openDrawing == nil
    }

    /// The note a keyboard command acts on: the open one.
    var commandNote: DecryptedNote? {
        guard acceptsCommands else { return nil }
        return selectedNoteId.flatMap(displayedNote(id:))
    }

    /// Go to the search field, from wherever the user is. The list holds it, and
    /// isn't on screen while a phone shows a note or an iPad hides the sidebar.
    func focusSearch() {
        guard acceptsCommands else { return }
        listRevealRequests += 1
        searchFocused = true
    }
}
