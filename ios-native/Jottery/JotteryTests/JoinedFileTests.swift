import CryptoKit
import Foundation
import GRDB
import Testing

@testable import Jottery

/// The files that the app itself asks for, outside a sync: for the vault's health, to restore a
/// version and to look at one. Once joined, version 1 of the protocol has none of them.
@Suite(.lettingGo) @MainActor
struct JoinedFileTests {
    private let key = SealedDevice.key

    /// The app over a device that has everything, but not the bytes of the note's file.
    private func app(_ change: (SealedDevice, AttachmentRef) throws -> Void = { _, _ in }) async throws
        -> (state: AppState, device: SealedDevice, ref: AttachmentRef, id: String) {
        let device = try SealedDevice()
        // Kept under another name than it has on the server
        let kept = try device.file("a file")
        let ref = AttachmentRef(id: UUID().uuidString.lowercased(), filename: kept.filename, mimeType: kept.mimeType, size: kept.size, data: kept.data)
        let id = try device.note("text", files: [ref])
        try await device.synced()
        try device.write { try $0.execute(sql: "DELETE FROM attachments") }
        try change(device, ref)
        let state = AppState()
        try state.initialise(database: device.db)
        state.keyManager.unlockWithKeyData(key.withUnsafeBytes { Data($0) })
        state.isLocked = false
        state.syncClient = SyncClient(
            endpoint: device.account.endpoint, apiKey: device.account.apiKey, configuration: device.server.configuration
        )
        state.syncService = device.service
        try await state.loadNotes()
        return (state, device, ref, id)
    }

    /// No request of version 1 but the one for its status.
    private func onlyVersion2(_ device: SealedDevice) -> Bool {
        device.server.requests.allSatisfy { !$0.path.contains("sync/attachments") && $0.name != "v1/sync/push" }
    }

    @Test func vaultHealthFetchesAMissingFile() async throws {
        let (state, device, ref, _) = try await app()
        let model = VaultHealthModel()
        await model.scan(appState: state)
        #expect(model.report?.missingAttachments.map(\.attachmentId) == [ref.id])
        await model.repairMissing(appState: state)
        #expect(model.repairResults[ref.id] == .repaired)
        #expect(try device.fileText(ref) == "a file" && device.files.getBlobToUpload(id: ref.data) == nil)
        #expect(onlyVersion2(device))
    }

    @Test(arguments: ["gone", "bad", "failing"])
    func vaultHealthSaysWhyItCannotFetchOne(what: String) async throws {
        let (state, device, ref, _) = try await app { device, ref in
            device.server.vault(of: device.account) { $0.blobs[ref.id] = what == "gone" ? nil : Data(count: 100) }
            if what == "failing" { device.server.change { $0.before = { $0.path.contains("blobs") ? .status(500) : nil } } }
        }
        let model = VaultHealthModel()
        await model.scan(appState: state)
        await model.repairMissing(appState: state)
        #expect(model.repairResults[ref.id] == ["gone": .notOnServer, "bad": .unreadable, "failing": .failed][what])
        #expect(try device.files.listBlobIds().isEmpty)
    }

    @Test func vaultHealthSendsWhatTheServerHasLost() async throws {
        let (state, device, ref, _) = try await app { device, ref in
            let blob = try CryptoService.serializeEncryptedJSON(CryptoService.encrypt(Data("a file".utf8), key: SealedDevice.key))
            try device.files.storeBlob(id: ref.data, mimeType: "text/plain", size: 6, data: Data(blob.utf8), uploaded: true)
        }
        let model = VaultHealthModel()
        await model.scan(appState: state)
        await model.checkServer(appState: state)
        #expect(model.missingFromServer?.isEmpty == true)

        device.server.vault(of: device.account) { $0.blobs = [:] }
        await model.checkServer(appState: state)
        #expect(model.missingFromServer?.map(\.attachmentId) == [ref.id])
        await model.reuploadMissing(appState: state)
        #expect(model.uploadResults[ref.id] == .uploaded && model.missingFromServer?.isEmpty == true)
        let blob = try #require(device.server.vault(of: device.account).blobs[ref.id])
        #expect(try String(decoding: device.items.keys.openBlob(id: ref.id, blob), as: UTF8.self) == "a file")
        #expect(onlyVersion2(device))
    }

    @Test func aVersionIsRestoredWithItsFile() async throws {
        let (state, device, ref, id) = try await app()
        try device.write { try $0.execute(sql: "UPDATE notes SET attachments = '[]'") }
        let version = try #require(try device.history(id).first)
        try await state.restoreVersion(noteId: id, version: version)
        #expect(try device.fileText(ref) == "a file" && device.files.getBlobToUpload(id: ref.data) == nil)
        #expect(try device.stored(id)?.needsSync == true)
        #expect(onlyVersion2(device))
    }

    @Test func aPictureOfAVersionIsFetched() async throws {
        let (state, device, ref, _) = try await app()
        #expect(await state.fetchVersionPicture(ref) == .here)
        #expect(try device.fileText(ref) == "a file")
        device.server.vault(of: device.account) { $0.blobs = [:] }
        try device.write { try $0.execute(sql: "DELETE FROM attachments") }
        #expect(await state.fetchVersionPicture(ref) == .notOnServer)
        #expect(onlyVersion2(device))
    }

    /// It came from an account that this device has left by the time that it's here. The file is as
    /// good as ever, but no server is known to have it.
    @Test func aFileFromAnAccountThatWasLeftCountsAsUnsent() async throws {
        let (state, device, ref, _) = try await app()
        device.server.change { $0.after = { request, _ in
            if request.path.contains("blobs") { try? device.sync.leave() }
            return nil
        } }
        #expect(await state.fetchVersionPicture(ref) == .here)
        #expect(try device.files.getBlobToUpload(id: ref.data) != nil)
    }
}
