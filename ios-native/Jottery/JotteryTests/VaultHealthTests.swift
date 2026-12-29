import CryptoKit
import Foundation
import GRDB
import Testing

@testable import Jottery

/// A server that answers by route, so that each attachment can behave differently.
private final class HealthServer: URLProtocol, @unchecked Sendable {
    struct Reply {
        var status: Int
        var body: Data = Data()
    }

    nonisolated(unsafe) private static var replies: [String: Reply] = [:]
    nonisolated(unsafe) private static var requests: [(method: String, path: String, body: Data)] = []
    /// While set, requests are recorded and their replies wait for `release`.
    nonisolated(unsafe) private static var holding = false
    nonisolated(unsafe) private static var held: [HealthServer] = []
    private static let lock = NSLock()

    static func reset() {
        lock.withLock {
            replies = [:]
            requests = []
            holding = false
            held = []
        }
    }

    static func holdReplies() {
        lock.withLock { holding = true }
    }

    static func release() {
        let waiting = lock.withLock {
            holding = false
            defer { held = [] }
            return held
        }
        waiting.forEach { $0.answer() }
    }

    static func reply(_ method: String, _ path: String, status: Int, body: Data = Data()) {
        lock.withLock { replies["\(method) \(path)"] = Reply(status: status, body: body) }
    }

    static var requested: [(method: String, path: String, body: Data)] {
        lock.withLock { requests }
    }

    override class func canInit(with request: URLRequest) -> Bool { true }
    override class func canonicalRequest(for request: URLRequest) -> URLRequest { request }

    override func startLoading() {
        let method = request.httpMethod ?? "?"
        let path = request.url?.path ?? "?"
        let body = request.httpBody ?? request.httpBodyStream.map(Self.read) ?? Data()
        let isHeld = Self.lock.withLock {
            Self.requests.append((method, path, body))
            if Self.holding { Self.held.append(self) }
            return Self.holding
        }
        if !isHeld { answer() }
    }

    private func answer() {
        let route = "\(request.httpMethod ?? "?") \(request.url?.path ?? "?")"
        let reply = Self.lock.withLock { Self.replies[route] ?? Reply(status: 404) }
        let response = HTTPURLResponse(
            url: request.url!, statusCode: reply.status, httpVersion: "HTTP/1.1", headerFields: nil
        )!
        client?.urlProtocol(self, didReceive: response, cacheStoragePolicy: .notAllowed)
        client?.urlProtocol(self, didLoad: reply.body)
        client?.urlProtocolDidFinishLoading(self)
    }

    override func stopLoading() {}

    private static func read(_ stream: InputStream) -> Data {
        stream.open()
        defer { stream.close() }
        var data = Data()
        var buffer = [UInt8](repeating: 0, count: 4096)
        while stream.hasBytesAvailable {
            let count = stream.read(&buffer, maxLength: buffer.count)
            if count <= 0 { break }
            data.append(buffer, count: count)
        }
        return data
    }
}

private let blobPath = "/api/v1/sync/attachments/"

/// The vault health scan and what it can repair (R2-143, jottery-m3wg).
@MainActor
@Suite(.serialized)
struct VaultHealthTests {

    private func makeVault() async throws -> AppState {
        let state = try TestVaults.makeState()
        try await state.createVault(password: "vault-health-\(UUID().uuidString)")
        return state
    }

    private func makeClient() -> SyncClient {
        HealthServer.reset()
        let configuration = URLSessionConfiguration.ephemeral
        configuration.protocolClasses = [HealthServer.self]
        return SyncClient(
            endpoint: "https://notes.example.org",
            apiKey: "api-\(UUID().uuidString)",
            configuration: configuration
        )
    }

    private func scan(_ state: AppState) throws -> VaultHealthReport {
        try VaultHealthService.scan(
            noteRepo: #require(state.noteRepo),
            attachmentRepo: #require(state.attachmentRepo),
            key: #require(state.keyManager.masterKey)
        )
    }

    /// A note with an attachment, whose blob is then taken away if `keepBlob` is false.
    private func noteWithAttachment(
        in state: AppState,
        content: String = "A note with a file",
        keepBlob: Bool
    ) throws -> (note: DecryptedNote, ref: AttachmentRef) {
        let note = try #require(try state.createNote(content: content))
        try state.addAttachment(
            to: note.id, data: Data("file contents".utf8), filename: "hello.txt", mimeType: "text/plain"
        )
        let key = try #require(state.keyManager.masterKey)
        let stored = try #require(try state.noteRepo?.get(id: note.id, key: key))
        let ref = try #require(stored.attachments.first)
        if !keepBlob { try state.attachmentRepo?.deleteBlob(id: ref.data) }
        return (stored, ref)
    }

    private func markSynced(_ state: AppState, _ id: String) throws {
        try TestVaults.execute(state, "UPDATE notes SET needs_sync = 0 WHERE id = ?", [id])
    }

    private func serverBlob(_ plaintext: String, key: SymmetricKey) throws -> Data {
        let encrypted = try CryptoService.encrypt(Data(plaintext.utf8), key: key)
        return Data(try CryptoService.serializeEncryptedJSON(encrypted).utf8)
    }

    private func jsonBody(id: String, data: String) -> Data {
        Data(#"{"id":"\#(id)","data":"\#(data)"}"#.utf8)
    }

    // MARK: - Scanning

    @Test func aHealthyVaultReportsNothing() async throws {
        let state = try await makeVault()
        _ = try state.createNote(content: "Fine")
        _ = try noteWithAttachment(in: state, keepBlob: true)

        let report = try scan(state)

        #expect(report.notesChecked == 2)
        #expect(report.isHealthy)
    }

    @Test func aNoteUnderAnotherKeyIsReportedWithoutItsContent() async throws {
        let state = try await makeVault()
        let note = try #require(try state.createNote(content: "Fine"))
        let foreign = try TestVaults.foreignCiphertext()
        try TestVaults.execute(state, "UPDATE notes SET content = ? WHERE id = ?", [foreign, note.id])

        let report = try scan(state)

        #expect(report.unreadableNotes.map(\.id) == [note.id])
        #expect(!report.isHealthy)
    }

    /// D3: stored plaintext that was never encrypted is unreadable too. It's
    /// not a note that happens to decrypt to itself.
    @Test func plaintextWhereCiphertextBelongsIsUnreadable() async throws {
        let state = try await makeVault()
        let note = try #require(try state.createNote(content: "Fine"))
        try TestVaults.execute(state, "UPDATE notes SET content = 'not encrypted at all' WHERE id = ?", [note.id])

        #expect(try scan(state).unreadableNotes.map(\.id) == [note.id])
    }

    @Test func unreadableTagsMakeTheNoteUnreadable() async throws {
        let state = try await makeVault()
        let note = try #require(try state.createNote(content: "Fine", tags: ["a"]))
        let foreign = try TestVaults.foreignCiphertext()
        try TestVaults.execute(state, "UPDATE notes SET tags = ? WHERE id = ?", [foreign, note.id])

        #expect(try scan(state).unreadableNotes.map(\.id) == [note.id])
    }

    /// The list and the bin both skip what they can't read, so a note in the
    /// bin or the archive can't be reached any other way.
    @Test func notesInTheBinAndArchiveAreScannedToo() async throws {
        let state = try await makeVault()
        let foreign = try TestVaults.foreignCiphertext()
        let binned = try #require(try state.createNote(content: "Binned"))
        let archived = try #require(try state.createNote(content: "Archived"))
        try state.deleteNote(id: binned.id)
        try state.archiveNote(id: archived.id)
        try TestVaults.execute(state, "UPDATE notes SET content = ? WHERE id IN (?, ?)", [foreign, binned.id, archived.id])

        let report = try scan(state)

        #expect(Set(report.unreadableNotes.map(\.id)) == [binned.id, archived.id])
        #expect(report.unreadableNotes.first { $0.id == binned.id }?.inBin == true)
        #expect(report.unreadableNotes.first { $0.id == archived.id }?.inBin == false)
    }

    @Test func aMissingBlobIsReportedWithItsNoteAndFilename() async throws {
        let state = try await makeVault()
        let (note, ref) = try noteWithAttachment(in: state, content: "My holiday\nphotos", keepBlob: false)

        let missing = try #require(try scan(state).missingAttachments.first)

        #expect(missing.attachmentId == ref.id)
        #expect(missing.noteId == note.id)
        #expect(missing.noteTitle == "My holiday")
        #expect(missing.filename == "hello.txt")
    }

    /// Unreadable means no title, and never the ciphertext where a title would be.
    @Test func aMissingBlobOnAnUnreadableNoteHasNoTitle() async throws {
        let state = try await makeVault()
        let (note, _) = try noteWithAttachment(in: state, keepBlob: false)
        let foreign = try TestVaults.foreignCiphertext()
        try TestVaults.execute(state, "UPDATE notes SET content = ? WHERE id = ?", [foreign, note.id])

        let report = try scan(state)

        #expect(report.missingAttachments.count == 1)
        #expect(report.missingAttachments.first?.noteTitle == nil)
        #expect(report.unreadableNotes.map(\.id) == [note.id])
    }

    @Test func aNoteInTheBinDoesntCountForMissingBlobs() async throws {
        let state = try await makeVault()
        let (note, _) = try noteWithAttachment(in: state, keepBlob: false)
        try state.deleteNote(id: note.id)

        #expect(try scan(state).missingAttachments.isEmpty)
    }

    @Test func anAttachmentSharedByTwoNotesIsReportedOnce() async throws {
        let state = try await makeVault()
        let (_, ref) = try noteWithAttachment(in: state, keepBlob: false)
        let other = try #require(try state.createNote(content: "Shares the file"))
        let key = try #require(state.keyManager.masterKey)
        try state.noteRepo?.addAttachment(noteId: other.id, ref: ref, key: key)

        #expect(try scan(state).missingAttachments.count == 1)
    }

    @Test func aScanStopsWhenCancelled() async throws {
        let state = try await makeVault()
        _ = try state.createNote(content: "Fine")
        let noteRepo = try #require(state.noteRepo)
        let attachmentRepo = try #require(state.attachmentRepo)
        let key = try #require(state.keyManager.masterKey)

        let task = Task.detached {
            withUnsafeCurrentTask { $0?.cancel() }
            return try VaultHealthService.scan(noteRepo: noteRepo, attachmentRepo: attachmentRepo, key: key)
        }

        await #expect(throws: CancellationError.self) { try await task.value }
    }

    // MARK: - Repairing from the server

    private func repair(_ state: AppState, client: SyncClient) async throws -> (VaultHealthReport.MissingAttachment, VaultHealthService.RepairResult) {
        let missing = try #require(try scan(state).missingAttachments.first)
        let result = await VaultHealthService.repair(
            missing,
            client: client,
            attachmentRepo: try #require(state.attachmentRepo),
            key: try #require(state.keyManager.masterKey)
        )
        return (missing, result)
    }

    @Test func aBlobFromTheServerIsStoredAndOpens() async throws {
        let state = try await makeVault()
        let key = try #require(state.keyManager.masterKey)
        let (_, ref) = try noteWithAttachment(in: state, keepBlob: false)
        let client = makeClient()
        let blob = try serverBlob("file contents", key: key)
        HealthServer.reply("GET", blobPath + ref.id, status: 200, body: jsonBody(id: ref.id, data: blob.base64EncodedString()))

        let (_, result) = try await repair(state, client: client)

        #expect(result == .repaired)
        #expect(try state.attachmentRepo?.getBlob(id: ref.data) == blob)
        #expect(try scan(state).isHealthy)
    }

    /// It came from the server, so there's no call to send it back.
    @Test func aRepairedBlobIsMarkedAsOnTheServer() async throws {
        let state = try await makeVault()
        let key = try #require(state.keyManager.masterKey)
        let (_, ref) = try noteWithAttachment(in: state, keepBlob: false)
        let client = makeClient()
        let blob = try serverBlob("file contents", key: key)
        HealthServer.reply("GET", blobPath + ref.id, status: 200, body: jsonBody(id: ref.id, data: blob.base64EncodedString()))

        _ = try await repair(state, client: client)

        #expect(try state.attachmentRepo?.getBlobToUpload(id: ref.data) == nil)
    }

    @Test func aBlobUnderAnotherKeyIsNeverStored() async throws {
        let state = try await makeVault()
        let (_, ref) = try noteWithAttachment(in: state, keepBlob: false)
        let client = makeClient()
        let blob = try serverBlob("planted", key: SymmetricKey(size: .bits256))
        HealthServer.reply("GET", blobPath + ref.id, status: 200, body: jsonBody(id: ref.id, data: blob.base64EncodedString()))

        let (_, result) = try await repair(state, client: client)

        #expect(result == .unreadable)
        #expect(try state.attachmentRepo?.hasBlob(id: ref.data) == false)
    }

    /// D3: the server can't get plaintext into the vault by not encrypting it.
    @Test func plaintextFromTheServerIsNeverStored() async throws {
        let state = try await makeVault()
        let (_, ref) = try noteWithAttachment(in: state, keepBlob: false)
        let client = makeClient()
        let plaintext = Data("<script>planted</script>".utf8).base64EncodedString()
        HealthServer.reply("GET", blobPath + ref.id, status: 200, body: jsonBody(id: ref.id, data: plaintext))

        let (_, result) = try await repair(state, client: client)

        #expect(result == .unreadable)
        #expect(try state.attachmentRepo?.hasBlob(id: ref.data) == false)
    }

    @Test func invalidBase64IsNeverStored() async throws {
        let state = try await makeVault()
        let (_, ref) = try noteWithAttachment(in: state, keepBlob: false)
        let client = makeClient()
        HealthServer.reply("GET", blobPath + ref.id, status: 200, body: jsonBody(id: ref.id, data: "%%%not base64%%%"))

        let (_, result) = try await repair(state, client: client)

        #expect(result == .unreadable)
        #expect(try state.attachmentRepo?.hasBlob(id: ref.data) == false)
    }

    /// Valid ciphertext answering to the wrong id is a different attachment.
    @Test func aBlobForAnotherAttachmentIsNeverStored() async throws {
        let state = try await makeVault()
        let key = try #require(state.keyManager.masterKey)
        let (_, ref) = try noteWithAttachment(in: state, keepBlob: false)
        let client = makeClient()
        let blob = try serverBlob("someone else's", key: key)
        HealthServer.reply(
            "GET", blobPath + ref.id, status: 200,
            body: jsonBody(id: UUID().uuidString.lowercased(), data: blob.base64EncodedString())
        )

        let (_, result) = try await repair(state, client: client)

        #expect(result == .unreadable)
        #expect(try state.attachmentRepo?.hasBlob(id: ref.data) == false)
    }

    @Test func aResponseThatIsntAnAttachmentIsAFailure() async throws {
        let state = try await makeVault()
        let (_, ref) = try noteWithAttachment(in: state, keepBlob: false)
        let client = makeClient()
        HealthServer.reply("GET", blobPath + ref.id, status: 200, body: Data("[1,2,3]".utf8))

        let (_, result) = try await repair(state, client: client)

        #expect(result == .failed)
        #expect(try state.attachmentRepo?.hasBlob(id: ref.data) == false)
    }

    @Test func aBlobTheServerDoesntHaveSaysSo() async throws {
        let state = try await makeVault()
        _ = try noteWithAttachment(in: state, keepBlob: false)
        let client = makeClient()

        let (_, result) = try await repair(state, client: client)

        #expect(result == .notOnServer)
    }

    @Test func aServerErrorIsAFailureNotNotOnServer() async throws {
        let state = try await makeVault()
        let (_, ref) = try noteWithAttachment(in: state, keepBlob: false)
        let client = makeClient()
        HealthServer.reply("GET", blobPath + ref.id, status: 500)

        let (_, result) = try await repair(state, client: client)

        #expect(result == .failed)
    }

    /// An id from a note goes in a URL, and notes come from the server.
    @Test func anIdThatIsntOneIsNeverRequested() async throws {
        let state = try await makeVault()
        let client = makeClient()
        let missing = VaultHealthReport.MissingAttachment(
            attachmentId: "../../user/account", blobId: "../../user/account",
            noteId: UUID().uuidString, noteTitle: nil, filename: "x", mimeType: "text/plain", size: 1
        )

        let result = await VaultHealthService.repair(
            missing,
            client: client,
            attachmentRepo: try #require(state.attachmentRepo),
            key: try #require(state.keyManager.masterKey)
        )

        #expect(result == .unreadable)
        #expect(HealthServer.requested.isEmpty)
    }

    // MARK: - What the server has lost (jottery-m3wg)

    private func serverCheck(_ state: AppState, client: SyncClient) async throws -> [VaultHealthReport.HeldAttachment] {
        try await VaultHealthService.missingFromServer(try scan(state).heldAttachments, client: client)
    }

    /// The case the push warnings can't reach: synced, unedited, and its blob
    /// lost by the server.
    @Test func aBlobTheServerLostIsFoundForAStableNote() async throws {
        let state = try await makeVault()
        let (note, ref) = try noteWithAttachment(in: state, keepBlob: true)
        try markSynced(state, note.id)
        let client = makeClient()
        HealthServer.reply("HEAD", blobPath + ref.id, status: 404)

        let lost = try await serverCheck(state, client: client)

        #expect(lost.map(\.attachmentId) == [ref.id])
    }

    @Test func aBlobTheServerHasIsNotReported() async throws {
        let state = try await makeVault()
        let (note, ref) = try noteWithAttachment(in: state, keepBlob: true)
        try markSynced(state, note.id)
        let client = makeClient()
        HealthServer.reply("HEAD", blobPath + ref.id, status: 200)

        #expect(try await serverCheck(state, client: client).isEmpty)
    }

    /// Asking must not download anything: a vault can be far larger than memory.
    @Test func checkingDownloadsNoBlobs() async throws {
        let state = try await makeVault()
        let (note, ref) = try noteWithAttachment(in: state, keepBlob: true)
        try markSynced(state, note.id)
        let client = makeClient()
        HealthServer.reply("HEAD", blobPath + ref.id, status: 200)

        _ = try await serverCheck(state, client: client)

        #expect(HealthServer.requested.map(\.method) == ["HEAD"])
    }

    /// A note that hasn't been pushed yet takes its blob with it when it goes.
    @Test func aNoteStillWaitingToSyncIsLeftToTheNextPush() async throws {
        let state = try await makeVault()
        _ = try noteWithAttachment(in: state, keepBlob: true)
        let client = makeClient()

        #expect(try await serverCheck(state, client: client).isEmpty)
        #expect(HealthServer.requested.isEmpty)
    }

    /// Not knowing isn't the same as missing. A server having a bad moment
    /// mustn't look like one that has lost everything.
    @Test func aServerErrorStopsTheCheck() async throws {
        let state = try await makeVault()
        let (note, ref) = try noteWithAttachment(in: state, keepBlob: true)
        try markSynced(state, note.id)
        let client = makeClient()
        HealthServer.reply("HEAD", blobPath + ref.id, status: 500)

        await #expect(throws: (any Error).self) {
            try await serverCheck(state, client: client)
        }
    }

    /// Something between here and the server may not do HEAD.
    @Test func aServerWithoutHeadIsAskedWithGet() async throws {
        let state = try await makeVault()
        let key = try #require(state.keyManager.masterKey)
        let (note, ref) = try noteWithAttachment(in: state, keepBlob: true)
        try markSynced(state, note.id)
        let client = makeClient()
        HealthServer.reply("HEAD", blobPath + ref.id, status: 405)
        let blob = try serverBlob("file contents", key: key)
        HealthServer.reply("GET", blobPath + ref.id, status: 200, body: jsonBody(id: ref.id, data: blob.base64EncodedString()))

        #expect(try await serverCheck(state, client: client).isEmpty)
    }

    private func reupload(_ state: AppState, _ held: VaultHealthReport.HeldAttachment, client: SyncClient) async throws -> VaultHealthService.UploadResult {
        await VaultHealthService.reupload(
            held,
            client: client,
            attachmentRepo: try #require(state.attachmentRepo),
            key: try #require(state.keyManager.masterKey)
        )
    }

    private func acceptedPushBody() -> Data {
        Data(#"{"accepted":[],"rejected":[],"errors":[],"rejectedDeletions":[]}"#.utf8)
    }

    @Test func aLostBlobGoesBackInAnAttachmentsOnlyPush() async throws {
        let state = try await makeVault()
        let (note, ref) = try noteWithAttachment(in: state, keepBlob: true)
        try markSynced(state, note.id)
        let held = try #require(try scan(state).heldAttachments.first)
        let client = makeClient()
        HealthServer.reply("POST", "/api/v1/sync/push", status: 200, body: acceptedPushBody())
        HealthServer.reply("HEAD", blobPath + ref.id, status: 200)

        let result = try await reupload(state, held, client: client)

        #expect(result == .uploaded)
        let push = try #require(HealthServer.requested.first { $0.method == "POST" })
        let request = try JSONDecoder().decode(SyncPushRequest.self, from: push.body)
        #expect(request.notes.isEmpty)
        #expect(request.versions.isEmpty)
        #expect(request.attachments.map(\.id) == [ref.id])
        let blob = try #require(try state.attachmentRepo?.getBlob(id: ref.data))
        #expect(request.attachments.first?.data == blob.base64EncodedString())
        #expect(try state.attachmentRepo?.getBlobToUpload(id: ref.data) == nil)
    }

    /// The server ignores a blob it can't place, without an error, so only
    /// asking again shows whether it's there.
    @Test func aBlobTheServerDidntKeepIsNotCalledRepaired() async throws {
        let state = try await makeVault()
        let (note, ref) = try noteWithAttachment(in: state, keepBlob: true)
        try markSynced(state, note.id)
        let held = try #require(try scan(state).heldAttachments.first)
        let client = makeClient()
        HealthServer.reply("POST", "/api/v1/sync/push", status: 200, body: acceptedPushBody())
        HealthServer.reply("HEAD", blobPath + ref.id, status: 404)

        #expect(try await reupload(state, held, client: client) == .notKept)
    }

    /// A blob that's damaged here is no use to anyone, and overwriting nothing
    /// with it would hide that it needs replacing.
    @Test func aBlobThatDoesntOpenHereIsNotUploaded() async throws {
        let state = try await makeVault()
        let (note, ref) = try noteWithAttachment(in: state, keepBlob: true)
        try markSynced(state, note.id)
        try state.attachmentRepo?.updateBlobData(id: ref.data, data: Data("damaged".utf8))
        let held = try #require(try scan(state).heldAttachments.first)
        let client = makeClient()

        #expect(try await reupload(state, held, client: client) == .unreadable)
        #expect(HealthServer.requested.isEmpty)
    }

    @Test func aRefusedPushIsAFailure() async throws {
        let state = try await makeVault()
        let (note, _) = try noteWithAttachment(in: state, keepBlob: true)
        try markSynced(state, note.id)
        let held = try #require(try scan(state).heldAttachments.first)
        let client = makeClient()
        HealthServer.reply("POST", "/api/v1/sync/push", status: 413)

        #expect(try await reupload(state, held, client: client) == .failed)
    }

    // MARK: - The screen's model

    @Test func theModelScansAndCounts() async throws {
        let state = try await makeVault()
        _ = try noteWithAttachment(in: state, keepBlob: false)
        let model = VaultHealthModel()

        await model.scan(appState: state)

        #expect(model.report?.missingAttachments.count == 1)
        #expect(!model.isScanning)
        #expect(model.errorMessage == nil)
    }

    /// Deleting goes through the usual path, so other devices hear about it.
    @Test func deletingAnUnreadableNoteRemovesItAndTellsOtherDevices() async throws {
        let state = try await makeVault()
        let note = try #require(try state.createNote(content: "Fine"))
        let foreign = try TestVaults.foreignCiphertext()
        try TestVaults.execute(state, "UPDATE notes SET content = ? WHERE id = ?", [foreign, note.id])
        let model = VaultHealthModel()
        await model.scan(appState: state)

        model.deleteUnreadableNote(id: note.id, appState: state)

        #expect(model.report?.unreadableNotes.isEmpty == true)
        #expect(try state.noteRepo?.getRaw(id: note.id) == nil)
        let deletions = try #require(try state.syncRepo?.getPendingDeletions())
        #expect(deletions.map(\.id) == [note.id])
    }

    @Test func aRepairedAttachmentLeavesTheListAndOneThatFailedStays() async throws {
        let state = try await makeVault()
        let key = try #require(state.keyManager.masterKey)
        let (_, good) = try noteWithAttachment(in: state, content: "Good", keepBlob: false)
        let (_, gone) = try noteWithAttachment(in: state, content: "Gone", keepBlob: false)
        state.syncClient = makeClient()
        let blob = try serverBlob("file contents", key: key)
        HealthServer.reply("GET", blobPath + good.id, status: 200, body: jsonBody(id: good.id, data: blob.base64EncodedString()))
        let model = VaultHealthModel()
        await model.scan(appState: state)

        await model.repairMissing(appState: state)

        #expect(model.report?.missingAttachments.map(\.attachmentId) == [gone.id])
        #expect(model.repairResults[gone.id] == .notOnServer)
    }

    @Test func nothingRepairsWithoutASyncClient() async throws {
        let state = try await makeVault()
        _ = try noteWithAttachment(in: state, keepBlob: false)
        let model = VaultHealthModel()
        await model.scan(appState: state)

        await model.repairMissing(appState: state)

        #expect(model.report?.missingAttachments.count == 1)
        #expect(model.repairResults.isEmpty)
    }

    // MARK: - Looking at a version whose files aren't here

    @Test func aPictureOfAVersionIsFetchedAndStoredAndNothingElseChanges() async throws {
        let state = try await makeVault()
        let key = try #require(state.keyManager.masterKey)
        let (_, _, refs) = try versionWithMissingFiles(in: state)
        state.syncClient = makeClient()
        let blob = try serverBlob("from the server", key: key)
        HealthServer.reply("GET", blobPath + refs[0].id, status: 200,
                           body: jsonBody(id: refs[0].id, data: blob.base64EncodedString()))
        let before = try TestVaults.snapshot(state)

        #expect(await state.fetchVersionPicture(refs[0]) == .here)

        #expect(try state.attachmentRepo?.getBlob(id: refs[0].data) == blob)
        #expect(try state.attachmentRepo?.getBlobToUpload(id: refs[0].data) == nil, "the server has it")
        let after = try TestVaults.snapshot(state)
        #expect(after["notes"] == before["notes"])
        #expect(after["note_versions"] == before["note_versions"])

        #expect(await state.fetchVersionPicture(refs[0]) == .here)
        #expect(HealthServer.requested.count == 1, "it's here, so nobody is asked")
    }

    @Test(arguments: [(404, VersionPictureState.notOnServer), (500, .unreachable), (401, .unreachable), (200, .unreachable)])
    func aPictureThatCannotBeHadSaysWhy(status: Int, expected: VersionPictureState) async throws {
        let state = try await makeVault()
        let (_, _, refs) = try versionWithMissingFiles(in: state)
        state.syncClient = makeClient()
        // At 200, one that doesn't open under this vault's key
        HealthServer.reply("GET", blobPath + refs[0].id, status: status, body: jsonBody(id: refs[0].id, data: "eA=="))
        let before = try TestVaults.snapshot(state)

        #expect(await state.fetchVersionPicture(refs[0]) == expected)
        #expect(try TestVaults.snapshot(state) == before)
    }

    @Test func aPictureCannotBeReachedWithoutSync() async throws {
        let state = try await makeVault()
        let (_, _, refs) = try versionWithMissingFiles(in: state)
        #expect(await state.fetchVersionPicture(refs[0]) == .unreachable)
    }

    @Test func aPictureThatComesAfterALockIsNotStored() async throws {
        let state = try await makeVault()
        let key = try #require(state.keyManager.masterKey)
        let (_, _, refs) = try versionWithMissingFiles(in: state)
        state.syncClient = makeClient()
        let blob = try serverBlob("from the server", key: key)
        HealthServer.reply("GET", blobPath + refs[0].id, status: 200,
                           body: jsonBody(id: refs[0].id, data: blob.base64EncodedString()))
        HealthServer.holdReplies()
        let before = try TestVaults.snapshot(state)

        let fetch = Task { await state.fetchVersionPicture(refs[0]) }
        await waitUntil { !HealthServer.requested.isEmpty }
        state.lock()
        HealthServer.release()

        #expect(await fetch.value == .unreachable)
        #expect(try TestVaults.snapshot(state) == before)
    }

    // MARK: - Restoring a version whose files aren't here

    /// A note whose only version names two files, neither on this device. The last
    /// `removing` of them aren't on the note now either.
    private func versionWithMissingFiles(
        in state: AppState, removing: Int = 2
    ) throws -> (noteId: String, version: NoteVersionRecord, refs: [AttachmentRef]) {
        let (note, first) = try noteWithAttachment(in: state, keepBlob: true)
        let second = try #require(try state.addAttachment(
            to: note.id, data: Data("second".utf8), filename: "second.txt", mimeType: "text/plain"
        ))
        try state.keepCurrentVersion(ofNote: note.id)
        let version = try #require(try state.versionRepo?.getVersions(noteId: note.id).last)
        for ref in [first, second].suffix(removing) {
            try state.removeAttachment(from: note.id, attachmentId: ref.id)
        }
        for ref in [first, second] {
            try state.attachmentRepo?.deleteBlob(id: ref.data)
        }
        return (note.id, version, [first, second])
    }

    @Test func restoringAVersionFetchesItsMissingFiles() async throws {
        let state = try await makeVault()
        let key = try #require(state.keyManager.masterKey)
        let (noteId, version, refs) = try versionWithMissingFiles(in: state)
        state.syncClient = makeClient()
        let blob = try serverBlob("from the server", key: key)
        for ref in refs {
            HealthServer.reply("GET", blobPath + ref.id, status: 200,
                               body: jsonBody(id: ref.id, data: blob.base64EncodedString()))
        }

        try await state.restoreVersion(noteId: noteId, version: version)

        let restored = try #require(try state.noteRepo?.get(id: noteId, key: key))
        #expect(restored.attachments.map(\.id) == refs.map(\.id))
        for ref in refs {
            #expect(try state.attachmentRepo?.getBlob(id: ref.data) == blob)
            #expect(try state.attachmentRepo?.getBlobToUpload(id: ref.data) == nil)
        }
    }

    @Test func aRestoreMissingOneFileChangesNothing() async throws {
        let state = try await makeVault()
        let key = try #require(state.keyManager.masterKey)
        let (noteId, version, refs) = try versionWithMissingFiles(in: state)
        state.syncClient = makeClient()
        let blob = try serverBlob("from the server", key: key)
        HealthServer.reply("GET", blobPath + refs[0].id, status: 200,
                           body: jsonBody(id: refs[0].id, data: blob.base64EncodedString()))
        let before = try TestVaults.snapshot(state)

        await #expect(throws: AppStateError.versionAttachmentUnavailable(filename: "second.txt")) {
            try await state.restoreVersion(noteId: noteId, version: version)
        }

        #expect(try TestVaults.snapshot(state) == before)
    }

    /// Refusing would keep every earlier text out of reach for good, and the note
    /// is no worse off for the restore.
    @Test func aRestoreIsntRefusedOverAFileTheNoteAlreadyLacks() async throws {
        let state = try await makeVault()
        let key = try #require(state.keyManager.masterKey)
        var (note, ref) = try noteWithAttachment(in: state, content: "earlier", keepBlob: false)
        try state.keepCurrentVersion(ofNote: note.id)
        let version = try #require(try state.versionRepo?.getVersions(noteId: note.id).last)
        note.content = "later"
        try state.saveNote(note)
        state.syncClient = makeClient()

        try await state.restoreVersion(noteId: note.id, version: version)

        let restored = try #require(try state.noteRepo?.get(id: note.id, key: key))
        #expect(restored.content == "earlier")
        #expect(restored.attachments.map(\.id) == [ref.id])
        #expect(HealthServer.requested.map(\.path) == [blobPath + ref.id], "it's still asked for")
        #expect(try state.attachmentRepo?.hasBlob(id: ref.data) == false)
    }

    /// The message names the file that stands in the way, not the one before it.
    @Test func aRestoreIsRefusedOverAMissingFileOnlyTheVersionLists() async throws {
        let state = try await makeVault()
        let (noteId, version, refs) = try versionWithMissingFiles(in: state, removing: 1)
        state.syncClient = makeClient()
        let before = try TestVaults.snapshot(state)

        await #expect(throws: AppStateError.versionAttachmentUnavailable(filename: "second.txt")) {
            try await state.restoreVersion(noteId: noteId, version: version)
        }

        #expect(try TestVaults.snapshot(state) == before)
        #expect(HealthServer.requested.map(\.path) == refs.map { blobPath + $0.id })
    }

    @Test func aRestoreWithNoServerToAskChangesNothing() async throws {
        let state = try await makeVault()
        let (noteId, version, _) = try versionWithMissingFiles(in: state)
        let before = try TestVaults.snapshot(state)

        await #expect(throws: AppStateError.versionAttachmentUnavailable(filename: "hello.txt")) {
            try await state.restoreVersion(noteId: noteId, version: version)
        }

        #expect(try TestVaults.snapshot(state) == before)
    }

    /// Whatever the fetch was started under is gone, so what it brought back
    /// can't be stored.
    @Test(arguments: [false, true])
    func aRestoreInterruptedByAReKeyChangesNothing(reKeyFinishes: Bool) async throws {
        let password = "vault-health-correct-horse"
        let state = try TestVaults.makeState()
        try await state.createVault(password: password)
        let key = try #require(state.keyManager.masterKey)
        let (noteId, version, refs) = try versionWithMissingFiles(in: state)
        state.syncClient = makeClient()
        let blob = try serverBlob("from the server", key: key)
        for ref in refs {
            HealthServer.reply("GET", blobPath + ref.id, status: 200,
                               body: jsonBody(id: ref.id, data: blob.base64EncodedString()))
        }
        HealthServer.holdReplies()

        let restore = Task { try await state.restoreVersion(noteId: noteId, version: version) }
        await waitUntil { !HealthServer.requested.isEmpty }
        if reKeyFinishes {
            try await state.switchVaultToMasterKey(CryptoService.generateMasterKey(), notesPassword: password)
        } else {
            state.isReKeying = true
        }
        let before = try TestVaults.snapshot(state)
        HealthServer.release()

        await #expect(throws: AppStateError.vaultBusy) { try await restore.value }
        #expect(try TestVaults.snapshot(state) == before)
    }

    @Test func aRestoreDuringAReKeyAsksTheServerForNothing() async throws {
        let state = try await makeVault()
        let (noteId, version, _) = try versionWithMissingFiles(in: state)
        state.syncClient = makeClient()
        state.isReKeying = true

        await #expect(throws: AppStateError.vaultBusy) {
            try await state.restoreVersion(noteId: noteId, version: version)
        }

        #expect(HealthServer.requested.isEmpty)
    }

    /// The sheet would close as if the restore had worked.
    @Test func aRestoreOfANoteDeletedMeanwhileSaysSo() async throws {
        let state = try await makeVault()
        let key = try #require(state.keyManager.masterKey)
        let (noteId, version, refs) = try versionWithMissingFiles(in: state)
        state.syncClient = makeClient()
        let blob = try serverBlob("from the server", key: key)
        for ref in refs {
            HealthServer.reply("GET", blobPath + ref.id, status: 200,
                               body: jsonBody(id: ref.id, data: blob.base64EncodedString()))
        }
        HealthServer.holdReplies()

        let restore = Task { try await state.restoreVersion(noteId: noteId, version: version) }
        await waitUntil { !HealthServer.requested.isEmpty }
        try state.permanentlyDeleteNote(id: noteId)
        let before = try TestVaults.snapshot(state)
        HealthServer.release()

        await #expect(throws: AppStateError.noteNotFound) { try await restore.value }
        #expect(try TestVaults.snapshot(state) == before)
    }
}
