import CryptoKit
import Foundation
import GRDB
import Testing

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
}
