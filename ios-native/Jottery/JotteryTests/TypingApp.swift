import Foundation
import GRDB
import Testing

@testable import Jottery

/// The app for tests in which someone types while a sync stores something.
@MainActor
enum TypingApp {
    /// An unlocked app with a note, which the server has. It may have joined a sealed account.
    static func app(joined: Bool, _ text: String = "start") async throws -> (state: AppState, id: String) {
        let state = try TestVaults.makeState()
        state.keyManager.unlockWithKeyData(SealedDevice.key.withUnsafeBytes { Data($0) })
        state.isLocked = false
        if joined {
            try SyncRepository(db: #require(state.db)).beginAccount(userId: MadeUp.userId)
            try SyncRepository(db: #require(state.db)).join(
                syncKey: ChangeVault.syncKey, generation: 1, keyId: ChangeVault.syncKeys.keyId,
                keyUpdatedAt: nil, key: SealedDevice.key
            )
        }
        var note = try #require(try state.createNote(content: text, tags: ["one"]))
        note.showPreview = false
        try state.saveNote(note)
        try TestVaults.execute(state, "UPDATE notes SET needs_sync = 0, sync_hash = content_hash", [])
        try await state.loadNotes()
        return (state, note.id)
    }

    /// The app on a device that syncs with the fake server.
    static func app(on device: SealedDevice) async throws -> AppState {
        let state = AppState()
        try state.initialise(database: device.db)
        state.keyManager.unlockWithKeyData(SealedDevice.key.withUnsafeBytes { Data($0) })
        state.isLocked = false
        state.syncService = device.service
        try await state.loadNotes()
        return state
    }
}
