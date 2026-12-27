import CryptoKit
import Foundation
import GRDB
import Testing
import UIKit

@testable import Jottery

@MainActor
struct AttachmentHistoryTests {

    private func makeUnlockedState() throws -> AppState {
        let state = try TestVaults.makeState()
        state.keyManager.unlockWithKeyData(Data(repeating: 7, count: 32))
        state.isLocked = false
        return state
    }

    private func raw(_ id: String, in state: AppState) throws -> NoteRecord {
        let noteRepo = try #require(state.noteRepo)
        return try #require(try noteRepo.getRaw(id: id))
    }

    private func attach(_ text: String, to id: String, in state: AppState) throws -> AttachmentRef {
        try #require(try state.addAttachment(
            to: id, data: Data(text.utf8), filename: "\(text).png", mimeType: "image/png"
        ))
    }

    /// As a push would leave it: nothing pending, and the server's version number.
    private func markSynced(_ id: String, version: Int, in state: AppState) throws {
        let hash = try raw(id, in: state).contentHash
        try #require(state.noteRepo).markSynced(
            id: id, syncedAt: Date().iso8601, serverVersion: version, pushedHash: hash
        )
    }

    private func expectEdit(from before: NoteRecord, to after: NoteRecord) throws {
        let chain = try JSONDecoder().decode([String].self, from: Data(#require(after.hashChain).utf8))
        #expect(after.contentHash != before.contentHash)
        #expect(after.parentHash == before.contentHash)
        #expect(chain.first == after.contentHash)
        #expect(chain.contains(try #require(before.contentHash)))
        #expect(after.syncHash == before.contentHash)
        #expect(after.needsSync)
    }

    @Test func addingAndRemovingAnAttachmentAdvanceTheHashChain() throws {
        let state = try makeUnlockedState()
        let note = try #require(try state.createNote(content: "hello", tags: ["a"]))
        try markSynced(note.id, version: 1, in: state)
        let created = try raw(note.id, in: state)

        let ref = try attach("one", to: note.id, in: state)
        let added = try raw(note.id, in: state)
        try expectEdit(from: created, to: added)

        try markSynced(note.id, version: 2, in: state)
        try state.removeAttachment(from: note.id, attachmentId: ref.id)
        try expectEdit(from: added, to: raw(note.id, in: state))
    }

    @Test func removingAnAttachmentKeepsABlobAVersionNeeds() throws {
        let state = try makeUnlockedState()
        let note = try #require(try state.createNote(content: "hello"))
        let ref = try attach("one", to: note.id, in: state)
        try state.keepCurrentVersion(ofNote: note.id)

        try state.removeAttachment(from: note.id, attachmentId: ref.id)

        #expect(try #require(state.attachmentRepo).hasBlob(id: ref.data))
    }

    @Test func removingAnAttachmentKeepsABlobAnotherNoteLists() throws {
        let state = try makeUnlockedState()
        let note = try #require(try state.createNote(content: "hello"))
        let other = try #require(try state.createNote(content: "other"))
        let ref = try attach("one", to: note.id, in: state)
        let key = try #require(state.keyManager.masterKey)
        try #require(state.noteRepo).addAttachment(noteId: other.id, ref: ref, key: key)
        let blobs = try #require(state.attachmentRepo)

        try state.removeAttachment(from: note.id, attachmentId: ref.id)
        #expect(try blobs.hasBlob(id: ref.data))

        try state.removeAttachment(from: other.id, attachmentId: ref.id)
        #expect(try !blobs.hasBlob(id: ref.data))
    }

    @Test func removingAnAttachmentDeletesABlobNothingNeeds() throws {
        let state = try makeUnlockedState()
        let note = try #require(try state.createNote(content: "hello"))
        let ref = try attach("one", to: note.id, in: state)

        try state.removeAttachment(from: note.id, attachmentId: ref.id)

        #expect(try !#require(state.attachmentRepo).hasBlob(id: ref.data))
    }

    /// Asked of the repository, since `AppState` looks for the attachment first.
    @Test func removingAnAttachmentTheNoteLacksChangesNothing() throws {
        let state = try makeUnlockedState()
        let note = try #require(try state.createNote(content: "hello"))
        let ref = try attach("one", to: note.id, in: state)
        try markSynced(note.id, version: 1, in: state)
        let before = try raw(note.id, in: state)
        let key = try #require(state.keyManager.masterKey)

        try #require(state.noteRepo).removeAttachment(
            noteId: note.id, attachmentId: UUID().uuidString, key: key
        )

        let after = try raw(note.id, in: state)
        #expect(!after.needsSync)
        #expect(after.contentHash == before.contentHash)
        #expect(after.hashChain == before.hashChain)
        #expect(after.modifiedAt == before.modifiedAt)
        #expect(after.attachments == before.attachments)
        #expect(try #require(state.attachmentRepo).hasBlob(id: ref.data))
    }

    /// Without tags, whose encryption differs each time, the hash can be
    /// computed again from what is stored.
    @Test func theHashCoversTheAttachmentList() throws {
        let state = try makeUnlockedState()
        let note = try #require(try state.createNote(content: "hello"))
        let ref = try attach("one", to: note.id, in: state)
        let stored = try raw(note.id, in: state)

        func hash(attachmentIds: [String]) -> String {
            HashChainService.computeContentHash(
                encryptedContent: stored.content,
                encryptedTags: [],
                attachmentIds: attachmentIds,
                pinned: stored.pinned,
                archived: stored.archived,
                locked: stored.locked,
                syntaxLanguage: stored.syntaxLanguage,
                wordWrap: stored.wordWrap,
                showPreview: stored.showPreview,
                color: stored.color
            )
        }
        let listed = try JSONDecoder().decode([AttachmentRef].self, from: Data(stored.attachments.utf8))

        #expect(listed.map(\.id) == [ref.id])
        #expect(stored.contentHash == hash(attachmentIds: listed.map(\.id)))
        #expect(stored.contentHash != hash(attachmentIds: []))
    }

    @Test func anAttachmentChangeDuringAPendingEditKeepsTheServersHash() throws {
        let state = try makeUnlockedState()
        var note = try #require(try state.createNote(content: "hello"))
        try markSynced(note.id, version: 1, in: state)
        let serverHash = try #require(try raw(note.id, in: state).contentHash)
        note.content = "hello again"
        try state.saveNote(note)
        let edited = try raw(note.id, in: state)
        let editedHash = try #require(edited.contentHash)
        #expect(edited.needsSync)
        #expect(edited.syncHash == serverHash)
        #expect(editedHash != serverHash)

        _ = try attach("one", to: note.id, in: state)

        let after = try raw(note.id, in: state)
        let chain = try JSONDecoder().decode([String].self, from: Data(#require(after.hashChain).utf8))
        #expect(after.contentHash != editedHash)
        #expect(after.syncHash == serverHash)
        #expect(after.parentHash == editedHash)
        #expect(chain.contains(serverHash))
        #expect(chain.contains(editedHash))
        #expect(after.needsSync)
    }

    // MARK: - What goes into history

    /// Whether a version is one only this device has, by its key.
    private func isDeviceLocal(_ version: NoteVersionRecord) -> Bool {
        version.versionKey.hasPrefix("\(version.noteId):local:")
    }

    private func history(of id: String, in state: AppState) throws -> [NoteVersionRecord] {
        try #require(state.versionRepo).getVersions(noteId: id)
    }

    @Test func twoUnsyncedStatesBothStayInHistory() throws {
        let state = try makeUnlockedState()
        var note = try #require(try state.createNote(content: "synced"))
        try markSynced(note.id, version: 3, in: state)
        var hashes: [String?] = []
        for text in ["one", "two"] {
            note.content = text
            try state.saveNote(note)
            hashes.append(try raw(note.id, in: state).contentHash)
            try state.keepCurrentVersion(ofNote: note.id)
        }

        let versions = try history(of: note.id, in: state)

        #expect(versions.map(\.contentHash) == hashes)
        #expect(versions.allSatisfy(isDeviceLocal))
        #expect(versions.map(\.version) == [3, 3])
        #expect(Set(versions.map(\.versionKey)).count == 2)
    }

    @Test func aSyncedStateIsKeptOnceUnderTheServersNumber() throws {
        let state = try makeUnlockedState()
        let note = try #require(try state.createNote(content: "synced"))
        try markSynced(note.id, version: 3, in: state)

        try state.keepCurrentVersion(ofNote: note.id)
        try state.keepCurrentVersion(ofNote: note.id)

        #expect(try history(of: note.id, in: state).map(\.versionKey) == ["\(note.id):3"])
    }

    /// A pulled version, or one an older build stored, can hold the number.
    @Test func aSyncedStateNeverReplacesAnotherVersionWithItsNumber() throws {
        let state = try makeUnlockedState()
        var note = try #require(try state.createNote(content: "first"))
        try markSynced(note.id, version: 3, in: state)
        try state.keepCurrentVersion(ofNote: note.id)
        let first = try #require(try history(of: note.id, in: state).first)
        note.content = "second"
        try state.saveNote(note)
        try markSynced(note.id, version: 3, in: state)

        try state.keepCurrentVersion(ofNote: note.id)

        let versions = try history(of: note.id, in: state)
        #expect(versions.count == 2)
        #expect(versions.first { $0.versionKey == first.versionKey }?.contentHash == first.contentHash)
        #expect(versions.filter(isDeviceLocal).count == 1)
    }

    /// Released builds changed a note's attachments without moving its hash on.
    @Test(arguments: [true, false])
    func aStaleHashDoesNotHideAStateFromHistory(needsSync: Bool) throws {
        let state = try makeUnlockedState()
        let note = try #require(try state.createNote(content: "hello"))
        let ref = try attach("one", to: note.id, in: state)
        try markSynced(note.id, version: 3, in: state)
        try state.keepCurrentVersion(ofNote: note.id)
        try TestVaults.execute(
            state, "UPDATE notes SET attachments = '[]', version = 4, needs_sync = ? WHERE id = ?", [needsSync, note.id]
        )

        try state.keepCurrentVersion(ofNote: note.id)
        try state.keepCurrentVersion(ofNote: note.id)

        let versions = try history(of: note.id, in: state)
        #expect(versions.count == 2)
        #expect(Set(versions.map(\.contentHash)).count == 1)
        let added = try #require(versions.first { $0.versionKey != "\(note.id):3" })
        #expect(added.attachments == "[]")
        #expect(isDeviceLocal(added))
        #expect(versions.contains { $0.attachments.contains(ref.id) })
    }

    /// Clients don't write their timestamps alike, so they're compared as times.
    @Test func historyIsInTheOrderItsStatesWereMade() throws {
        let state = try makeUnlockedState()
        let note = try #require(try state.createNote(content: "local"))
        try state.keepCurrentVersion(ofNote: note.id)
        try TestVaults.execute(state, "UPDATE note_versions SET created_at = '2026-01-01T12:00:00.500Z'", [])
        var pulled = try #require(try history(of: note.id, in: state).first)
        for (number, created) in [(8, "2026-01-01T14:00:00+01:00"), (9, "2026-01-01T12:00:00Z")] {
            pulled.versionKey = "\(note.id):\(number)"
            pulled.version = number
            pulled.createdAt = created
            try #require(state.versionRepo).insertIfAbsent(pulled)
        }

        #expect(try history(of: note.id, in: state).map(\.version) == [9, 0, 8])
    }

    @Test func aNoteDeletedForGoodTakesItsDeviceLocalVersionsWithIt() throws {
        let state = try makeUnlockedState()
        let note = try #require(try state.createNote(content: "hello"))
        let ref = try attach("one", to: note.id, in: state)
        try state.keepCurrentVersion(ofNote: note.id)
        try state.removeAttachment(from: note.id, attachmentId: ref.id)
        let blobs = try #require(state.attachmentRepo)
        #expect(try history(of: note.id, in: state).allSatisfy(isDeviceLocal))
        #expect(try blobs.hasBlob(id: ref.data))

        try state.permanentlyDeleteNote(id: note.id)

        #expect(try history(of: note.id, in: state).isEmpty)
        #expect(try !blobs.hasBlob(id: ref.data))
    }

    // MARK: - Restoring

    @Test func restoringAVersionBringsBackItsAttachmentsAndKeepsBothStates() async throws {
        let state = try makeUnlockedState()
        let note = try #require(try state.createNote(content: "first"))
        let ref = try attach("one", to: note.id, in: state)
        try markSynced(note.id, version: 3, in: state)
        try state.keepCurrentVersion(ofNote: note.id)
        let versions = try #require(state.versionRepo)
        let version = try #require(try versions.getVersions(noteId: note.id).first)
        try state.removeAttachment(from: note.id, attachmentId: ref.id)
        let later = try attach("two", to: note.id, in: state)
        let before = try raw(note.id, in: state)

        try await state.restoreVersion(noteId: note.id, version: version)

        let key = try #require(state.keyManager.masterKey)
        let restored = try #require(try state.noteRepo?.get(id: note.id, key: key))
        #expect(restored.content == "first")
        #expect(restored.attachments.map(\.id) == [ref.id])
        let after = try raw(note.id, in: state)
        #expect(after.attachments == version.attachments)
        #expect(after.contentHash != version.contentHash)
        #expect(after.parentHash == before.contentHash)
        #expect(after.syncHash == before.syncHash)
        #expect(after.needsSync)
        let history = try versions.getVersions(noteId: note.id)
        #expect(history.contains { $0.contentHash == version.contentHash })
        #expect(history.contains { $0.attachments.contains(later.id) })
        #expect(Set(history.map(\.versionKey)).count == history.count)
        #expect(try #require(state.attachmentRepo).hasBlob(id: later.data))
    }

    /// The state restored from here is one only this device has.
    @Test func aDeviceLocalVersionRestoresLikeAnyOther() async throws {
        let state = try makeUnlockedState()
        var note = try #require(try state.createNote(content: "never synced", tags: ["a", "b"]))
        let ref = try attach("one", to: note.id, in: state)
        try state.keepCurrentVersion(ofNote: note.id)
        let version = try #require(try history(of: note.id, in: state).first)
        #expect(isDeviceLocal(version))
        try state.removeAttachment(from: note.id, attachmentId: ref.id)
        note.content = "later"
        note.tags = []
        try state.saveNote(note)

        try await state.restoreVersion(noteId: note.id, version: version)

        let restored = try #require(state.displayedNote(id: note.id))
        #expect(restored.content == "never synced")
        #expect(restored.tags == ["a", "b"])
        #expect(restored.attachments.map(\.id) == [ref.id])
        #expect(try history(of: note.id, in: state).contains { $0.versionKey == version.versionKey })
    }

    /// Restoring an empty list instead would take the note's files away.
    @Test func aVersionWithAnUnreadableAttachmentListIsntRestored() async throws {
        let state = try makeUnlockedState()
        let note = try #require(try state.createNote(content: "hello"))
        _ = try attach("one", to: note.id, in: state)
        try state.keepCurrentVersion(ofNote: note.id)
        var version = try #require(try history(of: note.id, in: state).first)
        version.attachments = "not a list"
        let before = try TestVaults.snapshot(state)

        await #expect(throws: (any Error).self) {
            try await state.restoreVersion(noteId: note.id, version: version)
        }

        #expect(try TestVaults.snapshot(state) == before)
    }

    // MARK: - A device-local state the server then takes

    /// Sync the note's current state as a push would, and take its snapshot.
    private func acceptAsPushed(_ id: String, version: Int, in state: AppState) throws {
        try markSynced(id, version: version, in: state)
        try #require(state.versionRepo).createVersion(from: raw(id, in: state), reason: "sync")
    }

    /// Without it other devices would miss the state, and the server would have
    /// no text for it to merge from.
    @Test func aDeviceLocalStateTakesItsNumberOnceTheServerHasIt() throws {
        let state = try makeUnlockedState()
        let note = try #require(try state.createNote(content: "hello"))
        let ref = try attach("one", to: note.id, in: state)
        try state.keepCurrentVersion(ofNote: note.id)
        let local = try #require(try history(of: note.id, in: state).first)
        #expect(isDeviceLocal(local))

        try acceptAsPushed(note.id, version: 4, in: state)

        let versions = try history(of: note.id, in: state)
        #expect(versions.map(\.versionKey) == ["\(note.id):4"])
        let numbered = try #require(versions.first)
        #expect(numbered.version == 4)
        #expect(numbered.reason == "sync")
        #expect(numbered.contentHash == local.contentHash)
        #expect(numbered.content == local.content)
        #expect(numbered.createdAt == local.createdAt)
        #expect(numbered.attachments.contains(ref.id))
        let toPush = try #require(state.versionRepo).getVersionsToPush(noteId: note.id)
        #expect(toPush.map(\.contentHash) == [local.contentHash])
    }

    @Test func aDeviceLocalStateStaysAsItIsWhenItsNumberIsTaken() throws {
        let state = try makeUnlockedState()
        var note = try #require(try state.createNote(content: "first"))
        try acceptAsPushed(note.id, version: 4, in: state)
        note.content = "second"
        try state.saveNote(note)
        try state.keepCurrentVersion(ofNote: note.id)
        let before = try history(of: note.id, in: state)
        #expect(before.count == 2)

        try acceptAsPushed(note.id, version: 4, in: state)

        let after = try history(of: note.id, in: state)
        #expect(after.map(\.versionKey) == before.map(\.versionKey))
        #expect(after.map(\.contentHash) == before.map(\.contentHash))
    }

    // MARK: - How a version is listed

    @Test func onlyAVersionTheServerHasIsShownByNumber() throws {
        let state = try makeUnlockedState()
        var note = try #require(try state.createNote(content: "first"))
        try acceptAsPushed(note.id, version: 4, in: state)
        note.content = "second"
        try state.saveNote(note)
        try state.keepCurrentVersion(ofNote: note.id)

        let titles = try history(of: note.id, in: state).map(\.historyTitle)

        #expect(titles == [L.versionHistoryVersion(4), L.versionHistoryDeviceOnly])
    }

    @Test func versionsMadeInTheSameMinuteShowDifferentTimes() throws {
        let state = try makeUnlockedState()
        let note = try #require(try state.createNote(content: "first"))
        try state.keepCurrentVersion(ofNote: note.id)
        var version = try #require(try history(of: note.id, in: state).first)

        version.createdAt = "2026-01-01T12:00:05.000Z"
        let first = version.historyDate
        version.createdAt = "2026-01-01T12:00:41.000Z"

        #expect(version.historyDate != first)
    }

    // MARK: - Replacing

    private func replace(_ ref: AttachmentRef, with text: String, on id: String, in state: AppState) throws -> AttachmentRef {
        try state.replaceAttachment(
            in: id, attachmentId: ref.id, data: Data(text.utf8), filename: "\(text).png", mimeType: "image/png"
        )
    }

    private func storedAttachments(of id: String, in state: AppState) throws -> [AttachmentRef] {
        try JSONDecoder().decode([AttachmentRef].self, from: Data(raw(id, in: state).attachments.utf8))
    }

    private func storedAttachmentIds(of id: String, in state: AppState) throws -> [String] {
        try storedAttachments(of: id, in: state).map(\.id)
    }

    /// A synced note with two attachments, the first named twice in its text.
    private func noteWithDrawing(in state: AppState) throws -> (id: String, drawing: AttachmentRef, other: AttachmentRef) {
        var note = try #require(try state.createNote(content: "x"))
        let drawing = try attach("one", to: note.id, in: state)
        let other = try attach("other", to: note.id, in: state)
        note.content = "![a](attachment:\(drawing.id))\n![b](attachment:\(other.id))\n![a](attachment:\(drawing.id))"
        try state.saveNote(note)
        try markSynced(note.id, version: 3, in: state)
        return (note.id, drawing, other)
    }

    @Test func replacingAnAttachmentSwapsListTextAndHashTogether() throws {
        let state = try makeUnlockedState()
        let (id, old, other) = try noteWithDrawing(in: state)
        let blobs = try #require(state.attachmentRepo)
        try blobs.markUploaded(ids: [old.data, other.data])
        let before = try raw(id, in: state)

        let new = try replace(old, with: "two", on: id, in: state)

        let key = try #require(state.keyManager.masterKey)
        let note = try #require(try state.noteRepo?.get(id: id, key: key))
        #expect(new.id != old.id)
        #expect(new.filename == "two.png")
        #expect(note.attachments.map(\.id) == [new.id, other.id])
        #expect(note.content == "![a](attachment:\(new.id))\n![b](attachment:\(other.id))\n![a](attachment:\(new.id))")
        #expect(try storedAttachmentIds(of: id, in: state) == [new.id, other.id])
        let shown = try #require(state.displayedNote(id: id))
        #expect(shown.content == note.content)
        #expect(shown.attachments == note.attachments)
        #expect(try !raw(id, in: state).attachments.contains("two.png"))
        try expectEdit(from: before, to: raw(id, in: state))

        let sealed = try CryptoService.parseEncryptedJSON(
            String(decoding: #require(try blobs.getBlob(id: new.data)), as: UTF8.self)
        )
        #expect(try CryptoService.decrypt(sealed, key: key) == Data("two".utf8))
        #expect(try blobs.hasBlob(id: old.data))
        // Only the new one goes up with the next push.
        #expect(try blobs.getBlobToUpload(id: new.data) == blobs.getBlob(id: new.data))
        #expect(try blobs.uploadSizes(ids: [old.data, new.data, other.data]).keys.sorted() == [new.data])
        let version = try #require(try state.versionRepo?.getVersions(noteId: id).last)
        #expect(version.contentHash == before.contentHash)
        #expect(version.content == before.content)
        #expect(version.attachments == before.attachments)
    }

    @Test func everyDrawingReplacedBetweenSyncsStaysInHistory() throws {
        let state = try makeUnlockedState()
        let (id, first, _) = try noteWithDrawing(in: state)
        let second = try replace(first, with: "two", on: id, in: state)
        let third = try replace(second, with: "three", on: id, in: state)
        _ = try replace(third, with: "four", on: id, in: state)

        let history = try #require(state.versionRepo).getVersions(noteId: id)
        for ref in [first, second, third] {
            #expect(history.contains { $0.attachments.contains(ref.id) })
            #expect(try #require(state.attachmentRepo).hasBlob(id: ref.data))
        }
    }

    @Test func aStateAlreadyInHistoryIsNotSnapshottedAgain() throws {
        let state = try makeUnlockedState()
        let (id, old, _) = try noteWithDrawing(in: state)
        try state.keepCurrentVersion(ofNote: id)
        let versions = try #require(state.versionRepo)
        let count = try versions.getVersions(noteId: id).count

        _ = try replace(old, with: "two", on: id, in: state)

        #expect(try versions.getVersions(noteId: id).count == count)
    }

    @Test func aReplaceThatFailsChangesNothing() throws {
        let state = try makeUnlockedState()
        let (id, old, _) = try noteWithDrawing(in: state)
        try TestVaults.execute(state, """
            CREATE TRIGGER refuse BEFORE UPDATE ON notes BEGIN SELECT RAISE(ABORT, 'refused'); END
        """, [])
        let before = try TestVaults.snapshot(state)

        #expect(throws: DatabaseError.self) { try replace(old, with: "two", on: id, in: state) }

        #expect(try TestVaults.snapshot(state) == before)
    }

    @Test func replacingAnAttachmentTheNoteLacksChangesNothing() throws {
        let state = try makeUnlockedState()
        let (id, old, _) = try noteWithDrawing(in: state)
        _ = try replace(old, with: "two", on: id, in: state)
        let before = try TestVaults.snapshot(state)

        #expect(throws: NoteRepository.ReplaceAttachmentError.attachmentNotFound) {
            try replace(old, with: "stale", on: id, in: state)
        }

        #expect(try TestVaults.snapshot(state) == before)
    }

    @Test func twoReplacesBetweenSyncsKeepBothEarlierStates() throws {
        let state = try makeUnlockedState()
        let (id, first, _) = try noteWithDrawing(in: state)
        let earlier = try history(of: id, in: state)
        let synced = try raw(id, in: state)
        let second = try replace(first, with: "two", on: id, in: state)
        let unsynced = try raw(id, in: state)

        let third = try replace(second, with: "three", on: id, in: state)

        let versions = try history(of: id, in: state)
        let added = versions.filter { version in !earlier.contains { $0.versionKey == version.versionKey } }
        #expect(versions.count == earlier.count + 2)
        #expect(added.map(\.contentHash) == [synced.contentHash, unsynced.contentHash])
        #expect(added.map(\.attachments) == [synced.attachments, unsynced.attachments])
        #expect(added.map(\.content) == [synced.content, unsynced.content])
        #expect(added.first?.versionKey == "\(id):3")
        #expect(added.last.map(isDeviceLocal) == true)
        for version in earlier {
            #expect(versions.first { $0.versionKey == version.versionKey }?.contentHash == version.contentHash)
        }
        for ref in [first, second, third] {
            #expect(try #require(state.attachmentRepo).hasBlob(id: ref.data))
        }
    }

    @Test(arguments: [("locked", NoteRepository.ReplaceAttachmentError.noteLocked), ("deleted", .noteNotFound)])
    func replacingAnAttachmentOnALockedOrDeletedNoteChangesNothing(
        flag: String, error: NoteRepository.ReplaceAttachmentError
    ) throws {
        let state = try makeUnlockedState()
        let (id, old, _) = try noteWithDrawing(in: state)
        let notes = try #require(state.noteRepo)
        if flag == "locked" { try notes.toggleLock(id: id) } else { try notes.softDelete(id: id) }
        let before = try TestVaults.snapshot(state)

        #expect(throws: error) { try replace(old, with: "two", on: id, in: state) }

        #expect(try TestVaults.snapshot(state) == before)
    }

    /// As on the web. The caller has to put what was drawn somewhere else.
    @Test("an archived note's attachment is not replaced")
    func anArchivedNotesAttachmentIsNotReplaced() throws {
        let state = try makeUnlockedState()
        let (id, old, _) = try noteWithDrawing(in: state)
        try state.archiveNote(id: id)
        let before = try TestVaults.snapshot(state)

        #expect(throws: NoteRepository.ReplaceAttachmentError.noteArchived) {
            try replace(old, with: "two", on: id, in: state)
        }

        #expect(try TestVaults.snapshot(state) == before)
    }

    /// Ids from another client can be in either case, and a drawing's `parent`
    /// is always in lower case. The text, the thumbnail and unsaved text go by
    /// the id as the note has it, so those must follow too.
    @Test("a replace finds the attachment whatever the case of its id", arguments: [false, true])
    func aReplaceFindsTheAttachmentWhateverTheCaseOfItsId(storedInUpperCase: Bool) async throws {
        let state = try makeUnlockedState()
        state.attachmentThumbnails = AttachmentThumbnails()
        let (id, drawing, other) = try noteWithDrawing(in: state)
        var old = drawing
        if storedInUpperCase {
            let upper = old.id.uppercased()
            try TestVaults.execute(state, "UPDATE notes SET attachments = REPLACE(attachments, ?, ?) WHERE id = ?", [
                old.id, upper, id,
            ])
            old = AttachmentRef(id: upper, filename: old.filename, mimeType: old.mimeType, size: old.size, data: upper)
            let key = try #require(state.keyManager.masterKey)
            var note = try #require(try state.noteRepo?.get(id: id, key: key))
            note.content = "![a](attachment:\(upper))"
            try state.saveNote(note)
            try await state.loadNotes()
        }
        var staged = try #require(state.displayedNote(id: id))
        staged.content += "\nunsaved ![a](attachment:\(old.id))"
        state.pendingEditorNote = staged
        let bounds = CGRect(x: 0, y: 0, width: 4, height: 4)
        let picture = UIGraphicsImageRenderer(bounds: bounds).pngData { $0.fill(bounds) }
        _ = await state.attachmentThumbnails.image(for: old) { picture }
        try #require(state.attachmentThumbnails.cached(old.id) != nil)

        let asked = storedInUpperCase ? old.id.lowercased() : old.id.uppercased()
        let new = try state.replaceAttachment(
            in: id, attachmentId: asked, data: Data("two".utf8), filename: "two.png", mimeType: "image/png"
        )

        #expect(try storedAttachmentIds(of: id, in: state) == [new.id, other.id])
        let shown = try #require(state.displayedNote(id: id))
        #expect(shown.content.contains(new.id))
        #expect(!shown.content.contains(old.id))
        #expect(state.pendingEditorNote?.content == staged.content.replacingOccurrences(of: old.id, with: new.id))
        #expect(state.replacedAttachments(ofNote: id) == [old.id: new.id])
        #expect(state.attachmentThumbnails.cached(old.id) == nil)
    }

    @Test("of two attachments whose ids differ only in case, the exact one is replaced", arguments: [false, true])
    func theExactIdIsReplaced(upperCaseIsFirst: Bool) throws {
        let state = try makeUnlockedState()
        let note = try #require(try state.createNote(content: "x"))
        let lower = try attach("one", to: note.id, in: state)
        let upper = AttachmentRef(
            id: lower.id.uppercased(), filename: try #require(try storedAttachments(of: note.id, in: state).first).filename,
            mimeType: lower.mimeType, size: lower.size, data: lower.data
        )
        let stored = try storedAttachments(of: note.id, in: state)
        let both = upperCaseIsFirst ? [upper] + stored : stored + [upper]
        try TestVaults.execute(state, "UPDATE notes SET attachments = ? WHERE id = ?", [
            String(decoding: try JSONEncoder().encode(both), as: UTF8.self), note.id,
        ])

        let new = try replace(lower, with: "two", on: note.id, in: state)

        #expect(try storedAttachmentIds(of: note.id, in: state) == (upperCaseIsFirst ? [upper.id, new.id] : [new.id, upper.id]))
    }

    @Test(arguments: [AppStateError.vaultBusy, .notInitialised])
    func replacingAnAttachmentWithoutAUsableKeyChangesNothing(error: AppStateError) throws {
        let state = try makeUnlockedState()
        let (id, old, _) = try noteWithDrawing(in: state)
        if error == .vaultBusy { state.isReKeying = true } else { state.keyManager.lock() }
        let before = try TestVaults.snapshot(state)

        #expect(throws: error) { try replace(old, with: "two", on: id, in: state) }

        #expect(try TestVaults.snapshot(state) == before)
    }

    /// The trigger only refuses once the new blob is in the table, so this can't
    /// pass by failing early.
    @Test func aReplaceThatFailsPartWayLeavesNoBlobBehind() throws {
        let state = try makeUnlockedState()
        let (id, old, _) = try noteWithDrawing(in: state)
        let blobs = try #require(state.attachmentRepo)
        let before = try blobs.listBlobIds().sorted()
        try TestVaults.execute(state, """
            CREATE TRIGGER refuse BEFORE UPDATE ON notes
            WHEN (SELECT COUNT(*) FROM attachments) > \(before.count)
            BEGIN SELECT RAISE(ABORT, 'refused'); END
        """, [])

        #expect(throws: DatabaseError.self) { try replace(old, with: "two", on: id, in: state) }

        #expect(try blobs.listBlobIds().sorted() == before)
    }

    /// Locking writes the editor's staged text over the note.
    @Test func aReplaceKeepsUnsavedEditorTextAndItsNewId() throws {
        let state = try makeUnlockedState()
        let (id, old, other) = try noteWithDrawing(in: state)
        var staged = try #require(state.displayedNote(id: id))
        staged.content += "\nunsaved, and again ![a](attachment:\(old.id))"
        state.pendingEditorNote = staged

        let new = try replace(old, with: "two", on: id, in: state)

        let replaced = try raw(id, in: state)
        let shown = try #require(state.displayedNote(id: id))
        #expect(state.pendingEditorNote?.attachments == shown.attachments)

        state.lock()
        state.keyManager.unlockWithKeyData(Data(repeating: 7, count: 32))

        let key = try #require(state.keyManager.masterKey)
        let stored = try #require(try state.noteRepo?.get(id: id, key: key))
        #expect(stored.content == staged.content.replacingOccurrences(of: old.id, with: new.id))
        #expect(try storedAttachmentIds(of: id, in: state) == [new.id, other.id])
        let after = try raw(id, in: state)
        let chain = try JSONDecoder().decode([String].self, from: Data(#require(after.hashChain).utf8))
        #expect(after.contentHash != replaced.contentHash)
        #expect(after.parentHash == replaced.contentHash)
        #expect(after.syncHash == replaced.syncHash)
        #expect(chain.first == after.contentHash)
    }

    @Test func aReplaceLeavesAnotherNotesUnsavedTextAlone() throws {
        let state = try makeUnlockedState()
        let (id, old, _) = try noteWithDrawing(in: state)
        var other = try #require(try state.createNote(content: "other"))
        other.content = "names ![a](attachment:\(old.id))"
        state.pendingEditorNote = other

        _ = try replace(old, with: "two", on: id, in: state)

        #expect(state.pendingEditorNote?.content == other.content)
    }

    @Test func replacingAnAttachmentForgetsItsThumbnail() async throws {
        let state = try makeUnlockedState()
        state.attachmentThumbnails = AttachmentThumbnails()
        let (id, old, _) = try noteWithDrawing(in: state)
        let bounds = CGRect(x: 0, y: 0, width: 4, height: 4)
        let picture = UIGraphicsImageRenderer(bounds: bounds).pngData { $0.fill(bounds) }
        _ = await state.attachmentThumbnails.image(for: old) { picture }
        #expect(state.attachmentThumbnails.cached(old.id) != nil)

        let new = try replace(old, with: "two", on: id, in: state)

        #expect(state.attachmentThumbnails.cached(old.id) == nil)
        #expect(state.attachmentThumbnails.cached(new.id) == nil)
    }
}
