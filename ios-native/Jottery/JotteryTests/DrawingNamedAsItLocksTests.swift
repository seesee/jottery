import CryptoKit
import Foundation
import GRDB
import SwiftUI
import Testing
import UIKit

@testable import Jottery

/// Another device locks, archives or deletes a Drawing note while someone names one of its pages here.
/// The name goes into a new note, like any text typed then, whether or not this device has joined a
/// sealed account.
@MainActor
@Suite(.serialized)
struct DrawingNamedAsItLocksTests {
    enum Way: String, CaseIterable { case locked, archived, deleted }

    private let key = SealedDevice.key

    /// An unlocked app with a drawing of pages One and Two, which the server has.
    private func app(joined: Bool = true, pages: [String] = ["One", "Two"]) async throws -> (state: AppState, id: String) {
        let (state, id) = try await TypingApp.app(joined: joined)
        let never = AsyncGate()
        state.waitOutErrorMessage = { _ in await never.wait() }
        var lines: [String] = []
        for label in pages {
            let ref = try #require(try state.addAttachment(to: id, data: testPNG(label), filename: "a.ink.png", mimeType: "image/png"))
            lines.append(DrawingNoteText.pageLine(label: label, attachmentId: ref.id))
        }
        try state.editDrawingNote(id) { _, listed in (lines.joined(separator: "\n"), listed) }
        try TestVaults.execute(state, "UPDATE notes SET syntax_language = 'drawing', needs_sync = 0, sync_hash = content_hash", [])
        try TestVaults.execute(state, "UPDATE attachments SET uploaded = 1", [])
        try await state.loadNotes()
        return (state, id)
    }

    /// What a sync stores, before the list has been told.
    private func arrives(_ way: Way, _ id: String, with text: String? = nil, _ state: AppState) throws {
        try TestVaults.execute(state, """
            UPDATE notes SET \(way.rawValue) = 1, \(way.rawValue)_at = '2026-06-01T12:00:00.000Z', content_hash = 'theirs',
                sync_hash = 'theirs', hash_chain = '["theirs"]', needs_sync = 0, content = ifnull(?, content),
                modified_at = '2099-01-01T00:00:00.000Z', version = version + 1 WHERE id = ?
            """, [try text.map { try ChangeVault.sealed($0) }, id])
    }

    private func isHeard(_ id: String, _ state: AppState) async {
        await state.applySyncChanges(SyncChanges(updatedIds: [id], fullReloadRequired: true))
        state.drawingPages(ofNote: id).refresh()
    }

    private func stored(_ id: String, _ state: AppState) throws -> DecryptedNote {
        try #require(try state.storedNote(id: id))
    }

    private func row(_ id: String, _ state: AppState) throws -> Row? {
        try #require(state.db).dbPool.read { try Row.fetchOne($0, sql: "SELECT * FROM notes WHERE id = ?", arguments: [id]) }
    }

    private func labels(_ note: DecryptedNote) -> [String] { DrawingNoteText.read(note.content).pages.map(\.label) }

    private func files(_ note: DecryptedNote, _ state: AppState) throws -> [Data?] {
        try DrawingNoteText.read(note.content).pages.map { page in
            guard let ref = DrawingFile.attachment(page.attachmentId, in: note.attachments),
                  let blob = try state.attachmentRepo?.getBlob(id: ref.data) else { return nil }
            return try CryptoService.decrypt(CryptoService.parseEncryptedJSON(String(decoding: blob, as: UTF8.self)), key: key)
        }
    }

    private func blobCount(_ state: AppState) throws -> Int? {
        try #require(state.db).dbPool.read { try Int.fetchOne($0, sql: "SELECT count(*) FROM attachments") }
    }

    /// There's one new note, which can be edited and has these pages, and the user has been told once.
    @discardableResult
    private func expectNewNote(
        _ pages: [String], _ pictures: [String], because way: Way, besides id: String, in state: AppState,
        at location: SourceLocation = #_sourceLocation
    ) throws -> DecryptedNote {
        let others = (state.notes + state.archivedNotes).filter { $0.id != id }
        #expect(others.count == 1, sourceLocation: location)
        let made = try stored(#require(others.first, sourceLocation: location).id, state)
        #expect(!made.locked && !made.archived && !made.deleted && made.tags == ["one"], sourceLocation: location)
        #expect(made.syntaxLanguage == NoteType.drawing && labels(made) == pages, sourceLocation: location)
        #expect(try files(made, state) == pictures.map(testPNG), sourceLocation: location)
        let expected = way == .deleted ? L.editorDeletedSavedAsNew : L.editorReadOnlySavedAsNew
        #expect(state.userErrorMessage == expected, sourceLocation: location)
        return made
    }

    // MARK: - The name alone

    @Test(arguments: [true, false], Way.allCases)
    func aNameGoesIntoANewNote(joined: Bool, way: Way) async throws {
        for (index, hasHeard) in [(0, false), (0, true), (1, false), (1, true)] {
            let (state, id) = try await app(joined: joined)
            state.selectedNoteId = id
            let pages = state.drawingPages(ofNote: id)
            pages.typeName("Shed", forPage: pages.pages[index].id)
            try arrives(way, id, state)
            let arrived = try row(id, state)
            if hasHeard { await isHeard(id, state) }
            #expect(pages.saveName() && pages.saveName() && !pages.hasUnsavedName)
            await isHeard(id, state)
            let made = try expectNewNote(index == 0 ? ["Shed", "Two"] : ["One", "Shed"], ["One", "Two"], because: way, besides: id, in: state)
            #expect(try state.selectedNoteId == made.id && row(id, state) == arrived)
            #expect(Set(made.attachments.map(\.id)).isDisjoint(with: try stored(id, state).attachments.map(\.id)))
        }
    }

    /// The note is known to be locked, and the field hasn't gone yet.
    @Test func aKeyStruckAsTheFieldGoesCountsToo() async throws {
        let (state, id) = try await app()
        let pages = state.drawingPages(ofNote: id)
        let page = pages.pages[0].id
        pages.typeName("She", forPage: page)
        try arrives(.locked, id, state)
        await isHeard(id, state)
        pages.typeName("Shed", forPage: page)
        #expect(!pages.hasUnsavedName)
        try expectNewNote(["Shed", "Two"], ["One", "Two"], because: .locked, besides: id, in: state)
        // And after the note was made
        pages.typeName("Shed 2", forPage: page)
        try expectNewNote(["Shed 2", "Two"], ["One", "Two"], because: .locked, besides: id, in: state)
    }

    @Test(arguments: Way.allCases) func theAppLocksBeforeTheNameIsSaved(way: Way) async throws {
        let (state, id) = try await app()
        let pages = state.drawingPages(ofNote: id)
        pages.typeName("Shed", forPage: pages.pages[1].id)
        try arrives(way, id, state)
        await state.requestLock()
        #expect(state.isLocked && state.userErrorMessage == nil)
        state.keyManager.unlockWithKeyData(key.withUnsafeBytes { Data($0) })
        state.isLocked = false
        try await state.loadNotes()
        let made = try #require(state.notes.first { $0.id != id })
        #expect(labels(made) == ["One", "Shed"] && state.notes.count == (way == .locked ? 2 : 1))
    }

    /// A page that is only on the screen so far.
    @Test(arguments: [false, true]) func theNameOfABlankPageToo(hasHeard: Bool) async throws {
        let (state, id) = try await app()
        let pages = state.drawingPages(ofNote: id)
        let blank = pages.addPage()
        pages.typeName("Shed", forPage: pages.pages[blank].id)
        try arrives(.locked, id, state)
        if hasHeard { await isHeard(id, state) }
        #expect(pages.saveName())
        await isHeard(id, state)
        let made = try #require(state.notes.first { $0.id != id })
        #expect(state.notes.count == 2 && labels(made) == ["One", "Two", "Shed"])
        #expect(try files(made, state) == [testPNG("One"), testPNG("Two"), DrawingFile.blank()])
        #expect(state.userErrorMessage == L.editorReadOnlySavedAsNew)
    }

    /// Nobody has the note any more, but for what is on the screen.
    @Test func aNoteThatIsGoneForGood() async throws {
        let (state, id) = try await app()
        let pages = state.drawingPages(ofNote: id)
        pages.typeName("Shed", forPage: pages.pages[0].id)
        try TestVaults.execute(state, "DELETE FROM notes WHERE id = ?", [id])
        #expect(pages.saveName())
        let made = try #require(state.notes.first { $0.id != id })
        #expect(try labels(stored(made.id, state)) == ["Shed", "Two"] && state.userErrorMessage == L.editorDeletedSavedAsNew)
    }

    /// There's no page for the name to go to, nor a field to keep it in.
    @Test(arguments: [true, false], ["Shed", "  "])
    func aNameForAPageThatIsGoneIsNotDroppedInSilence(hasHeard: Bool, name: String) async throws {
        let (state, id) = try await app()
        let pages = state.drawingPages(ofNote: id)
        pages.typeName(name, forPage: pages.pages[1].id)
        let left = try #require(try stored(id, state).content.components(separatedBy: "\n").first)
        try TestVaults.execute(state, "UPDATE notes SET content = ? WHERE id = ?", [try ChangeVault.sealed(left), id])
        if hasHeard { await isHeard(id, state) }
        #expect(pages.saveName() && !pages.hasUnsavedName)
        #expect(state.userErrorMessage == (name == "Shed" ? L.drawingNameNotSaved : nil))
        #expect(try labels(stored(id, state)) == ["One"] && state.notes.count == 1)
    }

    @Test(arguments: Way.allCases) func noNewNoteIfTheNameIsThereOrEmpty(way: Way) async throws {
        for (name, hasHeard) in [("Shed", false), ("Shed", true), ("  ", false), ("  ", true)] {
            let (state, id) = try await app()
            let pages = state.drawingPages(ofNote: id)
            pages.typeName(name, forPage: pages.pages[0].id)
            // The same name was given there
            let renamed = DrawingNoteText.renaming(
                try stored(id, state).content, attachmentId: try #require(pages.pages[0].attachmentId), label: "Shed"
            )
            try arrives(way, id, with: renamed, state)
            if hasHeard { await isHeard(id, state) }
            let arrived = try row(id, state)
            #expect(pages.saveName() && !pages.hasUnsavedName)
            await isHeard(id, state)
            #expect((state.notes + state.archivedNotes).filter { $0.id != id }.isEmpty && state.userErrorMessage == nil)
            #expect(try row(id, state) == arrived && state.noteRepo?.listActive(key: key).filter { $0.id != id }.isEmpty == true)
        }
    }

    /// It stays in the field, and leaves nothing behind.
    @Test func aNewNoteThatCannotBeMadeYetIsMadeLater() async throws {
        let (state, id) = try await app()
        let pages = state.drawingPages(ofNote: id)
        pages.typeName("Shed", forPage: pages.pages[0].id)
        try arrives(.locked, id, state)
        let before = try blobCount(state)
        try TestVaults.execute(state, "CREATE TRIGGER no_notes BEFORE INSERT ON notes BEGIN SELECT RAISE(ABORT, 'disk full'); END", [])
        #expect(!pages.saveName() && !pages.saveName() && pages.hasUnsavedName)
        #expect(state.userErrorMessage == L.errorCouldntSaveNote)
        #expect(try blobCount(state) == before)
        try TestVaults.execute(state, "DROP TRIGGER no_notes", [])
        #expect(pages.saveName())
        try expectNewNote(["Shed", "Two"], ["One", "Two"], because: .locked, besides: id, in: state)
    }

    // MARK: - With what else goes into a new note

    /// Two names, or a name and a tag, are in one new note.
    @Test func whatIsTypedBesideItGoesIntoTheSameNote() async throws {
        let (state, id) = try await app()
        let pages = state.drawingPages(ofNote: id)
        let (one, two) = (pages.pages[0].id, pages.pages[1].id)
        var tagged = try #require(state.displayedNote(id: id))
        tagged.tags = ["one", "two"]
        state.pendingEditorNote = tagged
        pages.typeName("Shed", forPage: one)
        try arrives(.locked, id, state)
        #expect(pages.saveName())
        await isHeard(id, state)
        pages.typeName("Roof", forPage: two)
        let made = try #require(state.notes.first { $0.id != id })
        #expect(state.notes.count == 2 && labels(made) == ["Shed", "Roof"] && made.tags == ["one", "two"])
    }

    @Test func aTagAndTheNameOfABlankPageAreInOneNote() async throws {
        let (state, id) = try await app()
        let pages = state.drawingPages(ofNote: id)
        var tagged = try #require(state.displayedNote(id: id))
        tagged.tags = ["one", "two"]
        state.pendingEditorNote = tagged
        let blank = pages.addPage()
        pages.typeName("Shed", forPage: pages.pages[blank].id)
        try arrives(.locked, id, state)
        #expect(pages.saveName())
        let made = try #require(state.notes.first { $0.id != id })
        #expect(state.notes.count == 2 && labels(made) == ["One", "Two", "Shed"] && made.tags == ["one", "two"])
    }

    /// Unlocked again, the old note is the one to change.
    @Test func afterAnUnlockTheNameGoesIntoTheNoteItself() async throws {
        let (state, id) = try await app()
        let pages = state.drawingPages(ofNote: id)
        let page = pages.pages[0].id
        pages.typeName("Shed", forPage: page)
        try arrives(.locked, id, state)
        #expect(pages.saveName())
        await isHeard(id, state)
        try TestVaults.execute(state, "UPDATE notes SET locked = 0, locked_at = NULL WHERE id = ?", [id])
        await isHeard(id, state)
        pages.typeName("Roof", forPage: page)
        #expect(try pages.saveName() && labels(stored(id, state)) == ["Roof", "Two"] && state.notes.count == 2)
    }

    /// What is drawn on a page and its name are in one new note, whichever is saved first.
    @Test(arguments: Way.allCases, [true, false]) func strokesAndANameGoIntoOneNote(way: Way, strokesFirst: Bool) async throws {
        for index in [0, 1] {
            let (state, id) = try await app()
            let pages = state.drawingPages(ofNote: id)
            let target = try #require(pages.target(for: index))
            pages.typeName("Shed", forPage: pages.pages[index].id)
            try arrives(way, id, state)
            let arrived = try row(id, state)
            if strokesFirst {
                guard case .newNote = try target.save(testPNG("drawn")) else { Issue.record("No new note"); return }
                #expect(pages.saveName() && state.userErrorMessage == nil)
                await isHeard(id, state)
                let made = try #require((state.notes + state.archivedNotes).first { $0.id != id })
                #expect(labels(made) == ["Shed"])
                #expect(try files(made, state) == [testPNG("drawn")])
            } else {
                #expect(pages.saveName())
                // It isn't one more new note, so the user isn't told again
                #expect(try target.save(testPNG("drawn")) == .same)
                await isHeard(id, state)
                let drawn = index == 0 ? ["drawn", "Two"] : ["One", "drawn"]
                try expectNewNote(index == 0 ? ["Shed", "Two"] : ["One", "Shed"], drawn, because: way, besides: id, in: state)
            }
            // They go on there
            #expect(try target.save(testPNG("more")) == .same)
            #expect((state.notes + state.archivedNotes).filter { $0.id != id }.count == 1)
            #expect(try row(id, state) == arrived)
        }
    }

    /// It comes down right after the last look at the note, before the name of a new page is written.
    @Test(arguments: Way.allCases) func whatHappenedAtTheLastMomentIsSaid(way: Way) async throws {
        let (state, id) = try await app()
        let pages = state.drawingPages(ofNote: id)
        let blank = pages.addPage()
        pages.typeName("Shed", forPage: pages.pages[blank].id)
        pages.onFollow = {
            pages.onFollow = nil
            do { try self.arrives(way, id, state) } catch { Issue.record(error) }
        }
        #expect(pages.saveName() && !pages.hasUnsavedName)
        await isHeard(id, state)
        let made = try #require((state.notes + state.archivedNotes).first { $0.id != id })
        #expect(labels(made) == ["Shed"])
        #expect(state.userErrorMessage == (way == .deleted ? L.editorDeletedSavedAsNew : L.editorReadOnlySavedAsNew))
    }

    /// What was drawn on one page is in a note of its own by the time another one is named.
    @Test(arguments: Way.allCases) func aNameGoesWhereItsPageWasDrawn(way: Way) async throws {
        let (state, id) = try await app()
        let pages = state.drawingPages(ofNote: id)
        let (one, two) = (pages.pages[0].id, pages.pages[1].id)
        let target = try #require(pages.target(for: 0))
        try arrives(way, id, state)
        guard case .newNote(let drawn) = try target.save(testPNG("drawn")) else { Issue.record("No new note"); return }
        pages.typeName("Roof", forPage: two)
        #expect(pages.saveName())
        pages.typeName("Shed", forPage: one)
        #expect(pages.saveName())
        await isHeard(id, state)
        let there = try stored(drawn, state)
        #expect(try labels(there) == ["Shed"] && files(there, state) == [testPNG("drawn")])
        let other = try #require((state.notes + state.archivedNotes).first { $0.id != id && $0.id != drawn })
        #expect(state.notes.count + state.archivedNotes.count == (way == .deleted ? 2 : 3) && labels(other) == ["One", "Roof"])
        // And more strokes go there too
        #expect(try target.save(testPNG("more")) == .same)
        #expect(try files(stored(drawn, state), state) == [testPNG("more")])
    }

    enum OwnAct: CaseIterable, Sendable { case locks, archives, deletes, archivesMany, deletesMany }

    /// The person's own act on the note saves the name in it first, and says nothing.
    @Test(arguments: OwnAct.allCases) func aNameIsSavedBeforeTheNoteGoes(act: OwnAct) async throws {
        let (state, id) = try await app()
        let pages = state.drawingPages(ofNote: id)
        pages.typeName("Shed", forPage: pages.pages[0].id)
        switch act {
        case .locks: try state.toggleLock(id: id)
        case .archives: try state.archiveNote(id: id)
        case .deletes: try state.deleteNote(id: id)
        case .archivesMany: try await state.archiveNotes(ids: [id])
        case .deletesMany: try await state.deleteNotes(ids: [id])
        }
        pages.refresh()
        #expect(pages.saveName() && !pages.hasUnsavedName)
        #expect(try labels(stored(id, state)) == ["Shed", "Two"] && state.userErrorMessage == nil)
        #expect((state.notes + state.archivedNotes).allSatisfy { $0.id == id })
    }

    // MARK: - In the field

    private struct Editor: View {
        @Environment(AppState.self) private var appState

        var body: some View {
            if let id = appState.selectedNoteId, let note = appState.displayedNote(id: id) {
                NoteEditorView(note: note)
            }
        }
    }

    private func field(_ text: String, in view: UIView) -> UITextField? {
        if let field = view as? UITextField, field.text == text { return field }
        return view.subviews.lazy.compactMap { self.field(text, in: $0) }.first
    }

    @Test(arguments: Way.allCases) func whatIsTypedInTheFieldGoesIntoANewNote(way: Way) async throws {
        let (state, id) = try await app()
        state.selectedNoteId = id
        let window = try DrawingPageHost.window(showing: UIHostingController(rootView: Editor().environment(state)))
        defer {
            window.isHidden = true
            window.rootViewController = nil
        }
        await waitUntil { field("One", in: window) != nil }
        let name = try #require(field("One", in: window))
        #expect(name.becomeFirstResponder())
        name.insertText(" more")
        await waitUntil { state.drawingPages(ofNote: id).hasUnsavedName }
        try arrives(way, id, state)
        await state.applySyncChanges(SyncChanges(updatedIds: [id], fullReloadRequired: true))
        await waitUntil { (state.notes + state.archivedNotes).contains { $0.id != id } }
        try expectNewNote(["One more", "Two"], ["One", "Two"], because: way, besides: id, in: state)
    }
}
