import CryptoKit
import Foundation
import GRDB
import Testing

@testable import Jottery

/// A sync server that answers from a script and records what it's asked.
/// Scoped to this file, as swift-testing runs top-level suites concurrently.
private final class ScriptedServerProtocol: URLProtocol, @unchecked Sendable {

    struct Reply {
        var status = 200
        var body = Data("{}".utf8)
        var headers: [String: String] = [:]
    }

    nonisolated(unsafe) static var pullRequests: [SyncPullRequest] = []
    nonisolated(unsafe) static var pushRequests: [SyncPushRequest] = []
    /// Each pull takes the next one. When they run out, pulls get an empty page.
    nonisolated(unsafe) static var pullReplies: [Reply] = []
    /// Runs while each pull is out, before it's answered.
    nonisolated(unsafe) static var duringPull: () -> Void = {}
    nonisolated(unsafe) static var pushHandler: (SyncPushRequest) -> Reply = { acceptEverything($0) }
    /// The files the server has, by attachment id, and those it's been asked for.
    nonisolated(unsafe) static var attachments: [String: SyncAttachment] = [:]
    nonisolated(unsafe) static var attachmentRequests: [String] = []
    nonisolated(unsafe) static var inbox: [InboxItem] = []

    static func reset() {
        attachments = [:]
        attachmentRequests = []
        inbox = []
        pullRequests = []
        pushRequests = []
        pullReplies = []
        duringPull = {}
        pushHandler = { acceptEverything($0) }
    }

    static func acceptEverything(_ request: SyncPushRequest) -> Reply {
        let response = SyncPushResponse(
            accepted: request.notes.map { SyncAccepted(id: $0.id, serverVersion: 1, syncedAt: nil) },
            rejected: []
        )
        return Reply(body: (try? JSONEncoder().encode(response)) ?? Data())
    }

    override class func canInit(with request: URLRequest) -> Bool { true }
    override class func canonicalRequest(for request: URLRequest) -> URLRequest { request }

    override func startLoading() {
        let reply: Reply
        let path = request.url?.path ?? ""
        let body = request.httpBody ?? Self.read(request.httpBodyStream)
        if path.hasSuffix("sync/pull"), let pull = try? JSONDecoder().decode(SyncPullRequest.self, from: body) {
            Self.pullRequests.append(pull)
            Self.duringPull()
            reply = Self.pullReplies.isEmpty ? Self.emptyPage : Self.pullReplies.removeFirst()
        } else if path.hasSuffix("sync/push"), let push = try? JSONDecoder().decode(SyncPushRequest.self, from: body) {
            Self.pushRequests.append(push)
            reply = Self.pushHandler(push)
        } else if path.contains("sync/attachments/"), let id = request.url?.lastPathComponent {
            Self.attachmentRequests.append(id)
            let held = Self.attachments[id].flatMap { try? JSONEncoder().encode($0) }
            reply = held.map { Reply(body: $0) } ?? Reply(status: 404)
        } else if path.hasSuffix("/inbox") {
            reply = Reply(body: (try? JSONEncoder().encode(Self.inbox)) ?? Data())
        } else {
            reply = Reply(status: 404)
        }
        let response = HTTPURLResponse(
            url: request.url!, statusCode: reply.status, httpVersion: "HTTP/1.1", headerFields: reply.headers
        )!
        client?.urlProtocol(self, didReceive: response, cacheStoragePolicy: .notAllowed)
        client?.urlProtocol(self, didLoad: reply.body)
        client?.urlProtocolDidFinishLoading(self)
    }

    override func stopLoading() {}

    private static let emptyPage = Reply(body: Data(#"{"notes":[],"attachments":[],"versions":[]}"#.utf8))

    private static func read(_ stream: InputStream?) -> Data {
        guard let stream else { return Data() }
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

private func page(
    notes: [SyncNote] = [],
    deletions: [SyncDeletion]? = nil,
    attachments: [SyncAttachment] = [],
    syncedAt: String? = "2026-11-05T09:23:45.123456789+00:00",
    hasMore: Bool = false,
    nextCursor: String? = nil
) -> ScriptedServerProtocol.Reply {
    let response = SyncPullResponse(
        notes: notes, deletions: deletions, attachments: attachments, versions: [],
        syncedAt: syncedAt, hasMore: hasMore, nextCursor: nextCursor
    )
    return ScriptedServerProtocol.Reply(body: (try? JSONEncoder().encode(response)) ?? Data())
}

private extension ConflictResolutionStrategy {
    static let everyOne: [Self] = [.keepLocal, .keepServer, .keepBoth, .keepBothDrawings]

    /// Whether the note itself has the local side's text afterwards.
    var keepsLocalText: Bool {
        switch self {
        case .keepLocal, .keepBothDrawings: true
        case .keepServer, .keepBoth: false
        }
    }
}

/// The additions in docs/sync-protocol.md, against servers with and without them.
@Suite(.serialized)
struct SyncProtocolTests {

    private let key = SymmetricKey(data: Data(repeating: 7, count: 32))

    private struct Fixture {
        let db: DatabaseManager
        let repo: NoteRepository
        let syncRepo: SyncRepository
        let attachmentRepo: AttachmentRepository
        let versionRepo: VersionRepository
        let service: SyncService
    }

    private func makeFixture() throws -> Fixture {
        ScriptedServerProtocol.reset()
        let dir = FileManager.default.temporaryDirectory
            .appendingPathComponent("jottery-sync-protocol-tests-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        let db = try TestFolder.database(in: dir)
        let versionRepo = VersionRepository(db: db)
        let repo = NoteRepository(db: db, versionRepo: versionRepo)
        let syncRepo = SyncRepository(db: db)
        let attachmentRepo = AttachmentRepository(db: db)

        let configuration = URLSessionConfiguration.ephemeral
        configuration.protocolClasses = [ScriptedServerProtocol.self]
        let client = SyncClient(endpoint: "https://sync.example.test", apiKey: "device-key", configuration: configuration)
        return Fixture(
            db: db, repo: repo, syncRepo: syncRepo, attachmentRepo: attachmentRepo, versionRepo: versionRepo,
            service: SyncService(
                syncClient: client, noteRepo: repo, syncRepo: syncRepo, versionRepo: versionRepo,
                attachmentRepo: attachmentRepo, savedSearchRepo: SavedSearchRepository(db: db), key: key
            )
        )
    }

    /// A device's last sync, for one that isn't on its first, which sends every note.
    private let hasSyncedBefore = "2026-11-01T00:00:00Z"

    /// An unlocked app that syncs with the scripted server, and its parts.
    @MainActor private func makeSyncingState() throws -> (state: AppState, fixture: Fixture) {
        ScriptedServerProtocol.reset()
        let state = try TestVaults.makeState()
        state.keyManager.unlockWithKeyData(Data(repeating: 7, count: 32))
        state.isLocked = false
        let configuration = URLSessionConfiguration.ephemeral
        configuration.protocolClasses = [ScriptedServerProtocol.self]
        let client = SyncClient(endpoint: "https://sync.example.test", apiKey: "device-key", configuration: configuration)
        let fixture = Fixture(
            db: try #require(state.db), repo: try #require(state.noteRepo),
            syncRepo: try #require(state.syncRepo), attachmentRepo: try #require(state.attachmentRepo),
            versionRepo: try #require(state.versionRepo),
            service: SyncService(
                syncClient: client,
                noteRepo: try #require(state.noteRepo),
                syncRepo: try #require(state.syncRepo),
                versionRepo: try #require(state.versionRepo),
                attachmentRepo: try #require(state.attachmentRepo),
                savedSearchRepo: try #require(state.savedSearchRepo),
                key: try #require(state.keyManager.masterKey)
            )
        )
        state.syncClient = client
        state.syncService = fixture.service
        state.syncEnabled = true
        return (state, fixture)
    }

    private func remoteNote(
        id: String = UUID().uuidString,
        content: String = "from the server",
        ciphertext: String? = nil,
        tags: [String] = [],
        contentHash: String? = nil,
        parentHash: String? = nil,
        hashChain: [String]? = nil,
        modifiedAt: String = "2026-11-05T09:00:00Z",
        deleted: Bool = false,
        deletedAt: String? = nil,
        showPreview: Bool? = nil
    ) throws -> SyncNote {
        SyncNote(
            id: id, createdAt: "2026-01-01T00:00:00Z", modifiedAt: modifiedAt,
            content: try ciphertext ?? CryptoService.serializeEncryptedJSON(CryptoService.encryptText(content, key: key)),
            tags: tags, attachments: [], pinned: false, archived: false,
            deleted: deleted, deletedAt: deletedAt, version: 1, showPreview: showPreview,
            contentHash: contentHash, parentHash: parentHash, hashChain: hashChain
        )
    }

    private func synced(_ repo: NoteRepository, content: String = "local") throws -> NoteRecord {
        let note = try repo.create(content: content, key: key)
        try repo.markSynced(id: note.id, syncedAt: Date().iso8601)
        return try #require(try repo.getRaw(id: note.id))
    }

    // MARK: - The pull cursor

    @Test func aPageWithNoNotesDoesNotEndACursorPull() async throws {
        let fixture = try makeFixture()
        let note = try remoteNote()
        ScriptedServerProtocol.pullReplies = [
            page(hasMore: true, nextCursor: "c1"),          // all versions, say
            page(notes: [note], hasMore: false, nextCursor: "c2"),
        ]

        try await fixture.service.pull()

        #expect(ScriptedServerProtocol.pullRequests.map(\.cursor) == ["", "c1"])
        #expect(try fixture.repo.getRaw(id: note.id) != nil)
        #expect(try fixture.syncRepo.getMetadata()?.pullCursor == "c2")
    }

    /// The cursor has moved past the pages that arrived, so no later sync brings them. A
    /// save from the list's old copy would then overwrite the other device's edit.
    @Test(arguments: [false, true])
    @MainActor func whatArrivedBeforeASyncFailedIsInTheList(full: Bool) async throws {
        let (state, fixture) = try makeSyncingState()
        let service = fixture.service
        await service.setPostSyncHandler { [weak state] in await state?.handlePostSyncCompletion($0, from: service) }
        let old = try synced(fixture.repo, content: "old")
        try fixture.syncRepo.updateLastSync(at: hasSyncedBefore)
        try await state.loadNotes()
        let oldHash = try #require(old.contentHash)
        ScriptedServerProtocol.pullReplies = [
            page(notes: [try remoteNote(
                id: old.id, content: "edited elsewhere", contentHash: "new", parentHash: oldHash, hashChain: ["new", oldHash]
            )], hasMore: true, nextCursor: "c1"),
            .init(status: 500),
        ]

        if full { await state.forceFullSync() } else { await state.triggerSync() }

        #expect(state.notes.map(\.content) == ["edited elsewhere"])
        #expect(state.syncError != nil)
        #expect(state.lastSyncAt == nil, "it didn't finish")
    }

    @Test func theNextPullStartsFromTheStoredCursor() async throws {
        let fixture = try makeFixture()
        try fixture.syncRepo.updatePullCursor("stored")
        try fixture.syncRepo.updateLastSync(at: "2026-11-01T00:00:00Z")
        ScriptedServerProtocol.pullReplies = [page(nextCursor: "stored")]

        try await fixture.service.pull()

        let request = try #require(ScriptedServerProtocol.pullRequests.first)
        #expect(ScriptedServerProtocol.pullRequests.count == 1)
        #expect(request.cursor == "stored")
        #expect(request.lastSyncAt == "2026-11-01T00:00:00Z")
    }

    @Test func aPullStoppedPartwayKeepsTheLastAppliedCursor() async throws {
        let fixture = try makeFixture()
        try fixture.syncRepo.updatePullCursor("start")
        try fixture.syncRepo.updateLastSync(at: "2026-11-01T00:00:00Z")
        let applied = try remoteNote()
        ScriptedServerProtocol.pullReplies = [
            page(notes: [applied], hasMore: true, nextCursor: "c1"),
            .init(status: 500, body: Data("boom".utf8)),
        ]

        await #expect(throws: (any Error).self) { try await fixture.service.pull() }

        let metadata = try #require(try fixture.syncRepo.getMetadata())
        #expect(metadata.pullCursor == "c1")
        #expect(metadata.lastSyncAt == "2026-11-01T00:00:00Z")
        #expect(try fixture.repo.getRaw(id: applied.id) != nil)
    }

    /// Timestamp pulls can have skipped changes that nothing can detect, so the
    /// first time cursors work, everything is fetched once.
    @Test func theFirstPullWithCursorsStartsAgainFromTheTop() async throws {
        let fixture = try makeFixture()
        try fixture.syncRepo.updateLastSync(at: "2026-11-01T00:00:00Z")
        ScriptedServerProtocol.pullReplies = [
            page(nextCursor: "since-then"),
            page(nextCursor: "from-the-top"),
        ]

        try await fixture.service.pull()

        let requests = ScriptedServerProtocol.pullRequests
        #expect(requests.map(\.cursor) == ["", ""])
        #expect(requests.map(\.lastSyncAt) == ["2026-11-01T00:00:00Z", nil])
        #expect(try fixture.syncRepo.getMetadata()?.pullCursor == "from-the-top")
    }

    @Test func aFirstEverPullDoesNotPullTwice() async throws {
        let fixture = try makeFixture()
        ScriptedServerProtocol.pullReplies = [page(nextCursor: "c1")]

        try await fixture.service.pull()

        #expect(ScriptedServerProtocol.pullRequests.count == 1)
    }

    @Test func aServerThatNeverMovesItsCursorCantHoldThePullForEver() async throws {
        let fixture = try makeFixture()
        ScriptedServerProtocol.pullReplies = [
            page(hasMore: true, nextCursor: "stuck"),
            page(hasMore: true, nextCursor: "stuck"),
            page(hasMore: true, nextCursor: "stuck"),
        ]

        try await fixture.service.pull()

        #expect(ScriptedServerProtocol.pullRequests.count == 2)
    }

    @Test func aCursorThatIsntAShortAsciiStringIsNotKept() async throws {
        let fixture = try makeFixture()
        ScriptedServerProtocol.pullReplies = [page(nextCursor: String(repeating: "x", count: 1000))]

        try await fixture.service.pull()

        #expect(try fixture.syncRepo.getMetadata()?.pullCursor == nil)
    }

    // MARK: - An older server

    @Test func anOlderServerIsPagedByOffset() async throws {
        let fixture = try makeFixture()
        let notes = try (0..<2).map { _ in try remoteNote() }
        ScriptedServerProtocol.pullReplies = [
            page(notes: notes, hasMore: true),
            page(notes: [try remoteNote()], hasMore: false),
        ]

        try await fixture.service.pull()

        #expect(ScriptedServerProtocol.pullRequests.map(\.offset) == [0, 2])
        #expect(try fixture.syncRepo.getMetadata()?.pullCursor == nil)
    }

    /// An offset can't move past an empty page, so this keeps an older server
    /// from spinning. It's the only case where notes decide when to stop.
    @Test func anOlderServerSayingMoreWithNoNotesEndsThePull() async throws {
        let fixture = try makeFixture()
        ScriptedServerProtocol.pullReplies = [page(hasMore: true), page(hasMore: true)]

        try await fixture.service.pull()

        #expect(ScriptedServerProtocol.pullRequests.count == 1)
    }

    @Test func aServerThatLosesCursorSupportFallsBackToTimestamps() async throws {
        let fixture = try makeFixture()
        try fixture.syncRepo.updatePullCursor("stored")
        try fixture.syncRepo.updateLastSync(at: "2026-11-01T00:00:00Z")
        ScriptedServerProtocol.pullReplies = [page()]

        try await fixture.service.pull()

        let metadata = try #require(try fixture.syncRepo.getMetadata())
        #expect(metadata.pullCursor == nil)
        #expect(metadata.lastSyncAt != nil)
    }

    // MARK: - lastSyncAt comes from the server (jottery-xvp1)

    @Test func lastSyncAtIsTheServersTimeFromTheFirstPageWithAnOverlap() async throws {
        let fixture = try makeFixture()
        ScriptedServerProtocol.pullReplies = [
            page(syncedAt: "2026-11-05T10:00:00Z", hasMore: true, nextCursor: "c1"),
            page(syncedAt: "2026-11-05T11:00:00Z", nextCursor: "c2"),
        ]

        try await fixture.service.pull()

        let stored = try #require(try fixture.syncRepo.getMetadata()?.lastSyncAt)
        let expected = try #require(Date(iso8601: "2026-11-05T10:00:00Z")).addingTimeInterval(-SyncService.pullOverlap)
        #expect(Date(iso8601: stored) == expected)
    }

    @Test func aRustTimestampParses() {
        // What chrono's to_rfc3339() sends: nanoseconds and a numeric offset.
        #expect(Date(iso8601: "2026-11-05T09:23:45.123456789+00:00") != nil)
    }

    // MARK: - Applying a pulled note

    private func local(hash: String, parent: String? = nil, chain: [String] = [], needsSync: Bool) throws -> NoteRecord {
        var record = NoteRecord.new(encryptedContent: "{}", encryptedTags: "{}")
        record.contentHash = hash
        record.parentHash = parent
        record.hashChain = String(data: try JSONEncoder().encode(chain), encoding: .utf8)
        record.needsSync = needsSync
        return record
    }

    private func pulled(hash: String, parent: String? = nil, chain: [String] = [], of record: NoteRecord) throws -> SyncNote {
        try remoteNote(id: record.id, ciphertext: record.content, contentHash: hash, parentHash: parent, hashChain: chain)
    }

    @Test func aPendingEditIsKeptWhenTheSameNoteArrives() throws {
        let record = try local(hash: "a", chain: ["a"], needsSync: true)
        #expect(SyncService.action(forPulled: try pulled(hash: "a", of: record), local: record) == .keepLocal)
    }

    @Test func aPendingEditIsKeptWhenItsParentArrives() throws {
        let record = try local(hash: "b", parent: "a", chain: ["b", "a"], needsSync: true)
        #expect(SyncService.action(forPulled: try pulled(hash: "a", of: record), local: record) == .keepLocal)
    }

    @Test func aPendingEditIsKeptWhenAnOlderAncestorArrives() throws {
        let record = try local(hash: "c", parent: "b", chain: ["c", "b", "a"], needsSync: true)
        #expect(SyncService.action(forPulled: try pulled(hash: "a", of: record), local: record) == .keepLocal)
    }

    @Test func aPulledNoteBuiltOnTheEditReplacesIt() throws {
        let record = try local(hash: "b", parent: "a", chain: ["b", "a"], needsSync: true)
        let newer = try pulled(hash: "c", parent: "b", chain: ["c", "b", "a"], of: record)
        #expect(SyncService.action(forPulled: newer, local: record) == .take)
    }

    /// The doc calls this out: sharing an ancestor doesn't make it newer.
    @Test func sharingOnlyAnAncestorIsAConflict() throws {
        let record = try local(hash: "b", parent: "a", chain: ["b", "a"], needsSync: true)
        let other = try pulled(hash: "x", parent: "a", chain: ["x", "a"], of: record)
        #expect(SyncService.action(forPulled: other, local: record) == .conflict)
    }

    @Test func withNothingPendingTheServersNoteIsTaken() throws {
        let record = try local(hash: "b", parent: "a", chain: ["b", "a"], needsSync: false)
        let other = try pulled(hash: "x", parent: "a", chain: ["x", "a"], of: record)
        #expect(SyncService.action(forPulled: other, local: record) == .take)
    }

    /// Older notes have no hashes. A pending edit used to be overwritten here
    /// by any note that wasn't newer than it.
    @Test func aPendingEditOfANoteWithoutHashesIsNotOverwrittenByAnOlderCopy() throws {
        var record = NoteRecord.new(encryptedContent: "{}", encryptedTags: "{}")
        record.needsSync = true
        record.modifiedAt = "2026-11-05T10:00:00Z"
        let older = try remoteNote(id: record.id, modifiedAt: "2026-11-05T09:00:00Z")
        let newer = try remoteNote(id: record.id, modifiedAt: "2026-11-05T11:00:00+00:00")

        #expect(SyncService.action(forPulled: older, local: record) == .keepLocal)
        #expect(SyncService.action(forPulled: newer, local: record) == .conflict)
    }

    @Test func applyingAPageTwiceChangesNothingTheSecondTime() async throws {
        let fixture = try makeFixture()
        let note = try remoteNote(contentHash: "h", hashChain: ["h"])
        ScriptedServerProtocol.pullReplies = [page(notes: [note]), page(notes: [note])]

        let first = try await fixture.service.pull()
        let second = try await fixture.service.pull()

        #expect(first.updatedIds == [note.id])
        #expect(second.updatedIds.isEmpty)
    }

    // MARK: - Validating what arrives

    @Test func anInvalidNoteIsDroppedAndTheRestOfThePageApplied() async throws {
        let fixture = try makeFixture()
        let good = try remoteNote()
        let badId = try remoteNote(id: "../../etc/passwd")
        let badDate = try remoteNote(modifiedAt: "last tuesday")
        ScriptedServerProtocol.pullReplies = [page(notes: [badId, good, badDate], nextCursor: "c1")]

        let changes = try await fixture.service.pull()

        #expect(changes.updatedIds == [good.id])
        #expect(try fixture.syncRepo.getMetadata()?.pullCursor == "c1")
    }

    @Test func aMalformedNoteDoesNotLoseThePage() async throws {
        let fixture = try makeFixture()
        let good = try remoteNote()
        let body = String(decoding: try JSONEncoder().encode(good), as: UTF8.self)
        ScriptedServerProtocol.pullReplies = [.init(body: Data("""
            {"notes":[{"id":"no other fields"},\(body)],"attachments":[],"versions":[],"hasMore":false}
            """.utf8))]

        let changes = try await fixture.service.pull()

        #expect(changes.updatedIds == [good.id])
    }

    @Test func aDeletionWithABadIdIsIgnored() async throws {
        let fixture = try makeFixture()
        let record = try synced(fixture.repo)
        ScriptedServerProtocol.pullReplies = [page(deletions: [
            SyncDeletion(id: "not-a-uuid", deletedAt: "2026-11-05T09:00:00Z"),
            SyncDeletion(id: record.id, deletedAt: "not a date"),
        ])]

        try await fixture.service.pull()

        #expect(try fixture.repo.getRaw(id: record.id)?.deleted == false)
    }

    @Test func theServerCantMarkNotesItWasntSentAsSynced() async throws {
        let fixture = try makeFixture()
        let sent = try fixture.repo.create(content: "goes up", key: key)
        ScriptedServerProtocol.pushHandler = { _ in
            let response = SyncPushResponse(
                accepted: [SyncAccepted(id: UUID().uuidString), SyncAccepted(id: sent.id)], rejected: []
            )
            return .init(body: (try? JSONEncoder().encode(response)) ?? Data())
        }

        let changes = try await fixture.service.push()

        #expect(changes.updatedIds == [sent.id])
    }

    // MARK: - Authoritative attachments

    @Test func pushesSayTheirAttachmentListsAreComplete() async throws {
        let fixture = try makeFixture()
        _ = try fixture.repo.create(content: "a note", key: key)

        try await fixture.service.push()

        #expect(ScriptedServerProtocol.pushRequests.first?.attachmentsAuthoritative == true)
    }

    /// An unreadable list goes up empty, and must not delete anything.
    @Test func aListThatCantBeReadIsNotCalledComplete() async throws {
        let fixture = try makeFixture()
        let note = try fixture.repo.create(content: "a note", key: key)
        try await fixture.db.dbPool.write { db in
            try db.execute(sql: "UPDATE notes SET attachments = 'nonsense' WHERE id = ?", arguments: [note.id])
        }

        try await fixture.service.push()

        #expect(ScriptedServerProtocol.pushRequests.first?.attachmentsAuthoritative == nil)
    }

    // MARK: - Deletions

    @Test func aPermanentDeleteIsPushedWithNothingElsePending() async throws {
        let fixture = try makeFixture()
        let record = try synced(fixture.repo)

        try fixture.repo.permanentlyDelete(id: record.id)
        try await fixture.service.push()

        let sent = ScriptedServerProtocol.pushRequests.first?.deletions?.map(\.id)
        #expect(sent == [record.id])
    }

    /// `accepted` only ever lists notes, so waiting for the id there meant
    /// every deletion was sent again on every push.
    @Test func aDeletionIsSentOnce() async throws {
        let fixture = try makeFixture()
        let record = try synced(fixture.repo)
        try fixture.repo.permanentlyDelete(id: record.id)

        try await fixture.service.push()
        try await fixture.service.push()

        #expect(ScriptedServerProtocol.pushRequests.count == 1)
        #expect(try fixture.syncRepo.getPendingDeletions().isEmpty)
    }

    @Test func aDeletionTheServerRefusedIsNotSentAgain() async throws {
        let fixture = try makeFixture()
        let record = try synced(fixture.repo)
        try fixture.repo.permanentlyDelete(id: record.id)
        ScriptedServerProtocol.pushHandler = { _ in
            let response = SyncPushResponse(accepted: [], rejected: [], rejectedDeletions: [record.id])
            return .init(body: (try? JSONEncoder().encode(response)) ?? Data())
        }

        try await fixture.service.push()

        #expect(try fixture.syncRepo.getPendingDeletions().isEmpty)
    }

    @Test func aDeletionThatDidntReachTheServerIsKept() async throws {
        let fixture = try makeFixture()
        let record = try synced(fixture.repo)
        try fixture.repo.permanentlyDelete(id: record.id)
        ScriptedServerProtocol.pushHandler = { _ in .init(status: 500) }

        await #expect(throws: (any Error).self) { try await fixture.service.push() }

        #expect(try fixture.syncRepo.getPendingDeletions().map(\.id) == [record.id])
    }

    /// The server hasn't heard about the deletion yet, so a pull can still hold
    /// the note. Refused deletions come back after this, once they're cleared.
    @Test func aNoteDeletedHereIsNotBroughtBackBeforeTheServerHasDecided() async throws {
        let fixture = try makeFixture()
        let record = try synced(fixture.repo)
        try fixture.repo.permanentlyDelete(id: record.id)
        ScriptedServerProtocol.pullReplies = [page(notes: [try remoteNote(id: record.id)])]

        try await fixture.service.pull()

        #expect(try fixture.repo.getRaw(id: record.id) == nil)
    }

    @Test func permanentDeleteTakesItsVersionsAndUnsharedBlobsWithIt() async throws {
        let fixture = try makeFixture()
        let shared = UUID().uuidString, own = UUID().uuidString
        let refs = { (ids: [String]) in
            String(decoding: try JSONEncoder().encode(ids.map {
                AttachmentRef(id: $0, filename: "name", mimeType: "text/plain", size: 1, data: $0)
            }), as: UTF8.self)
        }
        for id in [shared, own] {
            try fixture.attachmentRepo.storeBlob(id: id, mimeType: "text/plain", size: 1, data: Data("x".utf8))
        }
        var going = try synced(fixture.repo)
        going.attachments = try refs([shared, own])
        try fixture.repo.updateRaw(going)
        try fixture.versionRepo.createVersion(from: going, reason: "sync")
        var staying = try synced(fixture.repo)
        staying.attachments = try refs([shared])
        try fixture.repo.updateRaw(staying)

        try fixture.repo.permanentlyDelete(id: going.id)

        #expect(try fixture.attachmentRepo.hasBlob(id: shared))
        #expect(try !fixture.attachmentRepo.hasBlob(id: own))
        #expect(try fixture.versionRepo.getVersions(noteId: going.id).isEmpty)
    }

    // MARK: - An untrusted server can't wipe a device (R2-069)

    @Test func aServerDeletionLeavesTheNoteInTheBin() async throws {
        let fixture = try makeFixture()
        let record = try synced(fixture.repo)
        ScriptedServerProtocol.pullReplies = [page(deletions: [
            SyncDeletion(id: record.id, deletedAt: "2026-11-05T09:00:00Z")
        ])]

        let changes = try await fixture.service.pull()

        #expect(changes.removedByServerIds == [record.id])
        #expect(changes.deletedIds == [record.id])
        #expect(try fixture.repo.getRaw(id: record.id)?.deleted == true)
    }

    @Test func aNoteAlreadyInTheBinIsNotCountedAsRemoved() async throws {
        let fixture = try makeFixture()
        let record = try synced(fixture.repo)
        try fixture.repo.softDelete(id: record.id)
        try fixture.repo.markSynced(id: record.id, syncedAt: Date().iso8601)
        ScriptedServerProtocol.pullReplies = [page(deletions: [
            SyncDeletion(id: record.id, deletedAt: "2026-11-05T09:00:00Z")
        ])]

        let changes = try await fixture.service.pull()

        #expect(changes.removedByServerIds.isEmpty)
    }

    /// A date from the server used to send a note straight past the bin.
    @Test func aBackdatedDeletionDoesntSkipTheBin() async throws {
        let fixture = try makeFixture()
        let record = try synced(fixture.repo)
        let note = try remoteNote(id: record.id, ciphertext: record.content, deleted: true, deletedAt: "2020-01-01T00:00:00Z")
        ScriptedServerProtocol.pullReplies = [page(notes: [note])]

        try await fixture.service.pull()
        let purged = try fixture.repo.purgeOldDeletedNotes()

        #expect(purged == 0)
        #expect(try fixture.repo.getRaw(id: record.id)?.deleted == true)
    }

    @Test func thePurgeUsesTheTimeTheNoteReachedTheBinHere() throws {
        let fixture = try makeFixture()
        let record = try synced(fixture.repo)
        try fixture.repo.softDelete(id: record.id)
        try fixture.repo.markSynced(id: record.id, syncedAt: Date().iso8601)

        #expect(try fixture.repo.purgeOldDeletedNotes(olderThan: 3600) == 0)
        #expect(try fixture.repo.purgeOldDeletedNotes(olderThan: -3600) == 1)
        #expect(try fixture.repo.getRaw(id: record.id) == nil)
    }

    @Test func thePurgeSkipsADeletionThatHasntBeenPushed() throws {
        let fixture = try makeFixture()
        let record = try synced(fixture.repo)
        try fixture.repo.softDelete(id: record.id)

        #expect(try fixture.repo.purgeOldDeletedNotes(olderThan: -3600) == 0)
    }

    /// An edit made elsewhere since the note was binned still has to win, so
    /// the deletion goes up with the time of the soft delete.
    @Test func aPurgedNoteIsDeletedEverywhereAsOfWhenItWasBinned() throws {
        let fixture = try makeFixture()
        let record = try synced(fixture.repo)
        try fixture.repo.softDelete(id: record.id)
        try fixture.repo.markSynced(id: record.id, syncedAt: Date().iso8601)
        let binnedAt = try #require(try fixture.repo.getRaw(id: record.id)?.deletedAt)

        try fixture.repo.purgeOldDeletedNotes(olderThan: -3600)

        let deletion = try #require(try fixture.syncRepo.getPendingDeletions().first)
        #expect(deletion.id == record.id)
        let (deleted, binned) = (try #require(Date(iso8601: deletion.deletedAt)), try #require(Date(iso8601: binnedAt)))
        #expect(deleted >= binned && deleted.timeIntervalSince(binned) < 0.01)
    }

    // MARK: - What can't be read

    /// Under another key, or damaged. It took the place of the only good copy, which was in no history, and nothing said so.
    @Test("A note is gone once the server sends a copy of it that can't be read", arguments: ["text", "tags"], [false, true])
    func aCopyThatCannotBeReadIsNotTaken(what: String, hasHashes: Bool) async throws {
        let fixture = try makeFixture()
        let id = try fixture.repo.create(content: "mine", tags: ["home"], key: key).id
        try fixture.repo.markSynced(id: id, syncedAt: Date().iso8601)
        if !hasHashes { try await fixture.db.dbPool.write { try $0.execute(sql: "UPDATE notes SET content_hash = NULL") } }
        let note = try #require(try fixture.repo.getRaw(id: id))
        let other = SymmetricKey(data: Data(repeating: 8, count: 32))
        let unreadable = try CryptoService.serializeEncryptedJSON(CryptoService.encryptText("\"theirs\"", key: other))
        func theirs(_ hash: String, isReadable: Bool) throws -> SyncNote {
            try remoteNote(
                id: note.id, content: "theirs", ciphertext: isReadable || what == "tags" ? nil : unreadable,
                tags: isReadable || what == "text" ? [] : [unreadable],
                contentHash: hasHashes ? hash : nil, parentHash: note.contentHash, hashChain: hasHashes ? [hash, note.contentHash!] : nil,
                modifiedAt: Date().iso8601
            )
        }

        ScriptedServerProtocol.pullReplies = [page(notes: [try theirs("h2", isReadable: false)])]
        let changes = try await fixture.service.sync()
        let kept = try #require(try fixture.repo.getRaw(id: note.id))
        #expect((kept.content, kept.tags) == (note.content, note.tags) && kept.contentHash == note.contentHash)
        #expect(changes.unreadableIds == [note.id])
        #expect(try fixture.syncRepo.unverifiedItems().map(\.id) == [note.id])

        // A later sync that brings nothing doesn't make it good
        #expect(try await fixture.service.sync().unreadableIds.isEmpty)
        #expect(try fixture.syncRepo.unverifiedItems().map(\.id) == [note.id])

        ScriptedServerProtocol.pullReplies = [page(notes: [try theirs("h3", isReadable: true)])]
        _ = try await fixture.service.sync()
        #expect(try fixture.repo.get(id: note.id, key: key)?.content == "theirs")
        #expect(try fixture.syncRepo.unverifiedItems().isEmpty)
    }

    /// If neither can be read there is nothing to keep, and the newer one may be for a key that comes back.
    @Test func aCopyThatCannotBeReadReplacesOneThatCannotEither() async throws {
        let fixture = try makeFixture()
        let note = try synced(fixture.repo)
        let other = SymmetricKey(data: Data(repeating: 8, count: 32))
        func unreadable(_ text: String) throws -> String {
            try CryptoService.serializeEncryptedJSON(CryptoService.encryptText(text, key: other))
        }
        let (mine, theirs) = (try unreadable("a"), try unreadable("b"))
        try await fixture.db.dbPool.write { try $0.execute(sql: "UPDATE notes SET content = ?", arguments: [mine]) }
        ScriptedServerProtocol.pullReplies = [page(notes: [try remoteNote(
            id: note.id, ciphertext: theirs, contentHash: "h2", parentHash: note.contentHash, hashChain: ["h2", note.contentHash!]
        )])]
        #expect(try await fixture.service.sync().unreadableIds.isEmpty)
        #expect(try fixture.repo.getRaw(id: note.id)?.content == theirs)
    }

    /// The pulled one counts as newer, and the list leaves out what it can't read.
    /// A move of the account sends what the server has, and there it was back.
    @Test("A saved search that is deleted or renamed while a sync sends it never goes up as it is now", arguments: [true, false])
    func aSearchThatChangesWhileItIsSent(isDeleted: Bool) async throws {
        let device = try SealedDevice.toUpgrade { _ in }
        let id = try device.search("first")
        device.once(before: { $0.name == "v1/sync/push" }) {
            if isDeleted { try device.searches.delete(id: id, key: SealedDevice.key) } else {
                try device.write { try $0.execute(sql: "UPDATE saved_searches SET display_order = 7, modified_at = ?, needs_sync = 1, version = version + 1 WHERE id = ?", arguments: ["2027-06-01T00:00:00.000Z", id]) }
            }
            return nil
        }
        _ = try await device.service.sync()
        #expect(try device.searches.listNeedingSync().map(\.id) == [id])
        _ = try await device.service.sync()
        #expect(try device.searches.listNeedingSync().isEmpty && device.count { $0.name == "v1/sync/push" } == 2)
    }

    @Test("A saved search disappears once the server sends a copy that can't be read", arguments: ["name", "query"])
    func aSearchThatCannotBeReadIsNotTaken(field: String) async throws {
        let fixture = try makeFixture()
        let searches = SavedSearchRepository(db: fixture.db)
        let own = try searches.create(name: "mine", query: "#a", key: key)
        let other = SymmetricKey(data: Data(repeating: 8, count: 32))
        func theirs(isReadable: Bool) throws -> ScriptedServerProtocol.Reply {
            func text(_ value: String, _ name: String) throws -> String {
                try CryptoService.serializeEncryptedJSON(CryptoService.encryptText(value, key: isReadable || name != field ? key : other))
            }
            let response = SyncPullResponse(notes: [], attachments: [], versions: [], savedSearches: [SyncSavedSearch(
                id: own.id, name: try text("theirs", "name"), query: try text("#b", "query"), order: 0,
                createdAt: "2026-01-01T00:00:00Z", modifiedAt: "2999-01-01T00:00:00Z", deleted: false, version: 2
            )], syncedAt: "2026-11-05T09:23:45Z", hasMore: false)
            return .init(body: try JSONEncoder().encode(response))
        }
        ScriptedServerProtocol.pullReplies = [try theirs(isReadable: false)]
        #expect(try await fixture.service.sync().unreadableIds == [own.id])
        #expect(try searches.listAll(key: key).map(\.name) == ["mine"])
        #expect(try fixture.syncRepo.unverifiedItems().map(\.id) == [own.id])

        ScriptedServerProtocol.pullReplies = [try theirs(isReadable: true)]
        _ = try await fixture.service.sync()
        #expect(try searches.listAll(key: key).map(\.name) == ["theirs"])
        #expect(try fixture.syncRepo.unverifiedItems().isEmpty)
    }

    /// The server takes no deletion from before the note's last change, and compares to the last digit. The note would be
    /// back in the bin for a month. Nor is one dated ahead of its time, or it would win over what is changed until then.
    @Test("A note that has been in the bin for a month comes back", arguments: [
        ("2026-03-01T10:00:00.123456Z", "2026-03-01T10:00:00.123456Z"), // as the TUI writes them
        ("2026-03-01T10:00:00.123Z", "2026-03-01T10:00:00.123999Z"),
        ("2026-03-01T10:00:00Z", "2026-03-01T12:00:00+01:00"),
        ("2026-03-01T10:00:00Z", "2026-03-02T10:00:00Z"), // changed in the bin
        (nil, "2026-03-01T10:00:00.123456Z"), ("some day", "2026-03-01T10:00:00Z"),
        ("2999-01-01T00:00:00Z", "2026-03-01T10:00:00Z"),
    ])
    func aPurgeIsNoOlderThanTheNotesLastChange(deletedAt: String?, modifiedAt: String) throws {
        let fixture = try makeFixture()
        let record = try synced(fixture.repo)
        try fixture.repo.softDelete(id: record.id)
        try fixture.repo.markSynced(id: record.id, syncedAt: Date().iso8601)
        try fixture.db.dbPool.write {
            try $0.execute(sql: "UPDATE notes SET deleted_at = ?, modified_at = ?", arguments: [deletedAt, modifiedAt])
        }
        try fixture.repo.purgeOldDeletedNotes(olderThan: -3600)

        let date = try #require(try fixture.syncRepo.getPendingDeletions().first?.deletedAt)
        let (deleted, modified) = (try #require(Date(iso8601: date)), try #require(Date(iso8601: modifiedAt)))
        // Past the whole millisecond that the change was in, whatever came after that
        #expect(deleted.timeIntervalSince(modified) > 0.0005 && deleted <= Date(), "\(date)")
        if deletedAt?.hasPrefix("2999") != true { #expect(deleted.timeIntervalSince(modified) < 24 * 60 * 60) }
    }

    // MARK: - One bad push doesn't stop the rest (jottery-cc81)

    @Test func aFailedPushStillPulls() async throws {
        let fixture = try makeFixture()
        _ = try fixture.repo.create(content: "stuck", key: key)
        let incoming = try remoteNote()
        ScriptedServerProtocol.pushHandler = { _ in .init(status: 500) }
        ScriptedServerProtocol.pullReplies = [page(notes: [incoming])]

        await #expect(throws: (any Error).self) { try await fixture.service.sync() }

        #expect(try fixture.repo.getRaw(id: incoming.id) != nil)
    }

    @Test func aNoteTheServerWontTakeDoesntHoldUpTheOthers() async throws {
        let fixture = try makeFixture()
        let tooBig = try fixture.repo.create(content: "far too big", key: key)
        let fine = try fixture.repo.create(content: "fine", key: key)
        ScriptedServerProtocol.pushHandler = { request in
            request.notes.contains { $0.id == tooBig.id }
                ? .init(status: 413)
                : ScriptedServerProtocol.acceptEverything(request)
        }

        try await fixture.service.push()

        #expect(await fixture.service.tooLarge == TooLargeToSync(notes: 1))

        #expect(try fixture.repo.getRaw(id: fine.id)?.needsSync == false)
        #expect(try fixture.repo.getRaw(id: tooBig.id)?.needsSync == true)
    }

    @Test func batchesStayUnderTheByteBudget() {
        let records = (0..<4).map { _ in NoteRecord.new(encryptedContent: "{}", encryptedTags: "{}") }

        let chunks = SyncService.chunked(records, size: 50, maxBytes: 100, bytes: { _ in 60 })

        #expect(chunks.map(\.count) == [1, 1, 1, 1])
        #expect(SyncService.chunked(records, size: 50, maxBytes: 130, bytes: { _ in 60 }).map(\.count) == [2, 2])
    }

    @Test func aBlobGoesUpOnceAndNotWithEveryEdit() async throws {
        let fixture = try makeFixture()
        var note = try fixture.repo.create(content: "with a file", key: key)
        let blobId = UUID().uuidString
        try fixture.attachmentRepo.storeBlob(id: blobId, mimeType: "text/plain", size: 1, data: Data("x".utf8))
        try fixture.repo.addAttachment(noteId: note.id, ref: AttachmentRef(
            id: blobId, filename: "name", mimeType: "text/plain", size: 1, data: blobId
        ), key: key)

        try await fixture.service.push()
        note.content = "edited"
        try fixture.repo.update(note, key: key)
        try await fixture.service.push()

        let sent = ScriptedServerProtocol.pushRequests.map(\.attachments.count)
        #expect(sent == [1, 0])
    }

    // MARK: - Blobs that don't fit with their note

    private func noteWithBlobs(_ fixture: Fixture, sizes: [Int]) throws -> (note: String, blobs: [String]) {
        let note = try fixture.repo.create(content: "pages", key: key)
        let ids = try sizes.map { size in
            let id = UUID().uuidString
            try fixture.attachmentRepo.storeBlob(id: id, mimeType: "image/png", size: size, data: Data(count: size))
            try fixture.repo.addAttachment(noteId: note.id, ref: AttachmentRef(
                id: id, filename: try AttachmentFilename.encrypted("plan.png", key: key),
                mimeType: "image/png", size: size, data: id
            ), key: key)
            return id
        }
        return (note.id, ids)
    }

    /// `failure` counts from one.
    private func limitPushes(to limit: Int, failingAt failure: Int? = nil) {
        ScriptedServerProtocol.pushHandler = { request in
            if ScriptedServerProtocol.pushRequests.count == failure { return .init(status: 500) }
            let bytes = request.attachments.reduce(0) { $0 + $1.data.utf8.count }
            return bytes > limit ? .init(status: 413) : ScriptedServerProtocol.acceptEverything(request)
        }
    }

    @Test func aNoteWhoseBlobsExceedTheLimitTogetherSyncs() async throws {
        let fixture = try makeFixture()
        let (note, blobs) = try noteWithBlobs(fixture, sizes: [1_600_000, 1_600_000, 1_600_000])
        limitPushes(to: 5 * 1024 * 1024)

        try await fixture.service.push()

        let sent = ScriptedServerProtocol.pushRequests
        #expect(sent.map(\.notes.count) == [1, 0, 0])
        #expect(sent[0].notes[0].attachments.map(\.id) == blobs)
        #expect(sent.map(\.attachmentsAuthoritative) == [true, nil, nil])
        #expect(Set(sent.flatMap(\.attachments).map(\.id)) == Set(blobs))
        #expect(try fixture.attachmentRepo.owedSizes().isEmpty)
        #expect(try fixture.repo.getRaw(id: note)?.needsSync == false)
    }

    @Test func aFailurePartWaySendsOnlyTheBlobsStillToGo() async throws {
        let fixture = try makeFixture()
        try fixture.syncRepo.updateLastSync(at: hasSyncedBefore)
        let (_, blobs) = try noteWithBlobs(fixture, sizes: [1_600_000, 1_600_000, 1_600_000])
        limitPushes(to: 5 * 1024 * 1024, failingAt: 2)
        await #expect(throws: (any Error).self) { try await fixture.service.push() }
        let first = Set(ScriptedServerProtocol.pushRequests[0].attachments.map(\.id))
        ScriptedServerProtocol.pushRequests = []
        limitPushes(to: 5 * 1024 * 1024)

        try await fixture.service.push()

        let sent = ScriptedServerProtocol.pushRequests
        #expect(sent.allSatisfy { $0.notes.isEmpty })
        #expect(Set(sent.flatMap(\.attachments).map(\.id)) == Set(blobs).subtracting(first))
    }

    @Test func blobPushesAreHalvedForALowerLimit() async throws {
        let fixture = try makeFixture()
        let (note, blobs) = try noteWithBlobs(fixture, sizes: [500_000, 500_000, 500_000])
        let limit = 1024 * 1024
        limitPushes(to: limit)

        try await fixture.service.push()

        let sent = ScriptedServerProtocol.pushRequests
        #expect(sent.prefix(2).map(\.notes.count) == [1, 1])
        #expect(sent.prefix(2).map(\.attachments.count) == [3, 0], "refused with its blobs, then sent without them")
        #expect(sent.dropFirst(2).allSatisfy { $0.notes.isEmpty })
        let accepted = sent.filter { $0.attachments.reduce(0) { $0 + $1.data.utf8.count } <= limit }
        #expect(accepted.flatMap(\.attachments).map(\.id) == blobs, "each once, in pushes under the limit")
        #expect(try fixture.attachmentRepo.owedSizes().isEmpty)
        #expect(try fixture.repo.getRaw(id: note)?.needsSync == false)
    }

    @Test func aBlobTheServerLostGoesAgain() async throws {
        let fixture = try makeFixture()
        let (note, blobs) = try noteWithBlobs(fixture, sizes: [16])
        try await fixture.service.push()
        var edited = try #require(try fixture.repo.get(id: note, key: key))
        edited.content = "edited"
        try fixture.repo.update(edited, key: key)
        ScriptedServerProtocol.pushHandler = { request in
            guard !request.notes.isEmpty else { return ScriptedServerProtocol.acceptEverything(request) }
            let response = SyncPushResponse(
                accepted: request.notes.map { SyncAccepted(id: $0.id) }, rejected: [],
                attachmentWarnings: [AttachmentWarning(noteId: note, attachmentIds: blobs + ["not-held-here"])]
            )
            return .init(body: (try? JSONEncoder().encode(response)) ?? Data())
        }

        try await fixture.service.push()

        let last = try #require(ScriptedServerProtocol.pushRequests.last)
        #expect(last.notes.isEmpty)
        #expect(last.attachments.map(\.id) == blobs)
        #expect(try fixture.attachmentRepo.owedSizes().isEmpty)
    }

    /// In a vault older than the column, every blob is marked unsent whether or
    /// not the server has it.
    @Test func aBlobOnlyMarkedUnsentIsNotOwed() async throws {
        let fixture = try makeFixture()
        try fixture.syncRepo.updateLastSync(at: hasSyncedBefore)
        let (old, blobs) = try noteWithBlobs(fixture, sizes: [16])
        try fixture.repo.markSynced(id: old, syncedAt: Date().iso8601)
        _ = try fixture.repo.create(content: "something to push", key: key)

        try await fixture.service.push()

        #expect(ScriptedServerProtocol.pushRequests.map(\.notes.count) == [1])
        #expect(ScriptedServerProtocol.pushRequests.flatMap(\.attachments).isEmpty)
        #expect(try fixture.attachmentRepo.getBlobToUpload(id: blobs[0]) != nil)
    }

    @Test func anOwedBlobThatHasGoneIsDropped() async throws {
        let fixture = try makeFixture()
        let (_, blobs) = try noteWithBlobs(fixture, sizes: [1_600_000, 1_600_000, 1_600_000])
        // The last goes while the one before it is on its way.
        ScriptedServerProtocol.pushHandler = { request in
            if request.notes.isEmpty { try? fixture.attachmentRepo.deleteBlob(id: blobs[2]) }
            return ScriptedServerProtocol.acceptEverything(request)
        }

        try await fixture.service.push()

        #expect(ScriptedServerProtocol.pushRequests.map { $0.attachments.map(\.id) } == [[blobs[0]], [blobs[1]]])
        #expect(try fixture.attachmentRepo.owedSizes().isEmpty)
    }

    @Test func aBinnedNotesBlobsWaitUntilItIsRestored() async throws {
        let fixture = try makeFixture()
        let (note, blobs) = try noteWithBlobs(fixture, sizes: [1_600_000, 1_600_000])
        limitPushes(to: 5 * 1024 * 1024, failingAt: 2)
        await #expect(throws: (any Error).self) { try await fixture.service.push() }
        ScriptedServerProtocol.pushRequests = []
        limitPushes(to: 5 * 1024 * 1024)

        try fixture.repo.softDelete(id: note)
        try await fixture.service.push()

        #expect(ScriptedServerProtocol.pushRequests.map(\.notes.count) == [1])
        #expect(ScriptedServerProtocol.pushRequests.flatMap(\.attachments).isEmpty)
        #expect(try fixture.attachmentRepo.owedSizes().map(\.id) == [blobs[1]])

        try fixture.repo.restore(id: note)
        try await fixture.service.push()

        #expect(ScriptedServerProtocol.pushRequests.flatMap(\.attachments).map(\.id) == [blobs[1]])
        #expect(try fixture.attachmentRepo.owedSizes().isEmpty)
    }

    /// A synced note with two blobs, the second still owed, and that one's id.
    private func noteOwingABlob(_ fixture: Fixture) async throws -> (note: String, owed: String) {
        let (note, blobs) = try noteWithBlobs(fixture, sizes: [1_600_000, 1_600_000])
        limitPushes(to: 5 * 1024 * 1024, failingAt: 2)
        await #expect(throws: (any Error).self) { try await fixture.service.push() }
        ScriptedServerProtocol.pushRequests = []
        limitPushes(to: 5 * 1024 * 1024)
        try #require(try fixture.attachmentRepo.owedSizes().map(\.id) == [blobs[1]])
        return (note, blobs[1])
    }

    /// The version made when the note was accepted lists it.
    @Test func anOwedBlobHistoryStillHoldsIsSent() async throws {
        let fixture = try makeFixture()
        let (note, owed) = try await noteOwingABlob(fixture)

        try fixture.repo.removeAttachment(noteId: note, attachmentId: owed, key: key)
        try await fixture.service.push()

        #expect(ScriptedServerProtocol.pushRequests.map(\.notes.count) == [1, 0])
        #expect(ScriptedServerProtocol.pushRequests.map { $0.attachments.map(\.id) } == [[], [owed]])
        #expect(try fixture.attachmentRepo.owedSizes().isEmpty)
    }

    /// Nor is one that only a version of this device's own lists.
    @Test(arguments: [true, false])
    func anOwedBlobNothingHoldsIsNotSent(isInALocalVersion: Bool) async throws {
        let fixture = try makeFixture()
        let (note, owed) = try await noteOwingABlob(fixture)

        try fixture.repo.removeAttachment(noteId: note, attachmentId: owed, key: key)
        try await fixture.db.dbPool.write { db in
            if isInALocalVersion {
                try db.execute(
                    sql: "UPDATE note_versions SET version_key = ? WHERE note_id = ?",
                    arguments: [NoteVersionRecord.deviceLocalKey(noteId: note), note]
                )
            } else {
                try db.execute(sql: "DELETE FROM note_versions WHERE note_id = ?", arguments: [note])
            }
        }
        try await fixture.service.push()

        #expect(try fixture.attachmentRepo.owedSizes().map(\.id) == [owed])
        #expect(ScriptedServerProtocol.pushRequests.map(\.notes.count) == [1])
        #expect(ScriptedServerProtocol.pushRequests.flatMap(\.attachments).isEmpty)
    }

    @Test func aBinnedNotesVersionHeldBlobWaits() async throws {
        let fixture = try makeFixture()
        let (note, owed) = try await noteOwingABlob(fixture)

        try fixture.repo.removeAttachment(noteId: note, attachmentId: owed, key: key)
        try fixture.repo.softDelete(id: note)
        try await fixture.service.push()

        #expect(ScriptedServerProtocol.pushRequests.map(\.notes.count) == [1])
        #expect(ScriptedServerProtocol.pushRequests.flatMap(\.attachments).isEmpty)
        #expect(try fixture.attachmentRepo.owedSizes().map(\.id) == [owed])

        try fixture.repo.restore(id: note)
        try await fixture.service.push()

        #expect(ScriptedServerProtocol.pushRequests.flatMap(\.attachments).map(\.id) == [owed])
        #expect(try fixture.attachmentRepo.owedSizes().isEmpty)
    }

    @Test func theQuotaPartWayThroughLeavesTheRestOwed() async throws {
        let fixture = try makeFixture()
        let (note, blobs) = try noteWithBlobs(fixture, sizes: [1_600_000, 1_600_000, 1_600_000])
        ScriptedServerProtocol.pushHandler = { request in
            ScriptedServerProtocol.pushRequests.count == 3
                ? .init(status: 507, body: Data(#"{"error":"x","code":"storage_quota_exceeded"}"#.utf8))
                : ScriptedServerProtocol.acceptEverything(request)
        }

        await #expect {
            try await fixture.service.sync()
        } throws: { error in
            if case SyncClientError.storageQuotaExceeded = error { return true }
            return false
        }

        #expect(try fixture.repo.getRaw(id: note)?.needsSync == false)
        #expect(try fixture.attachmentRepo.owedSizes().map(\.id) == [blobs[2]])
    }

    @Test func anAttachmentTooLargeOnItsOwnIsNamedAndTheRestSyncs() async throws {
        let fixture = try makeFixture()
        let (note, blobs) = try noteWithBlobs(fixture, sizes: [2_000_000, 16])
        let incoming = try remoteNote()
        ScriptedServerProtocol.pullReplies = [page(notes: [incoming])]
        limitPushes(to: 1024 * 1024)

        try await fixture.service.sync()

        #expect(await fixture.service.tooLarge == TooLargeToSync(attachments: ["plan.png"]))
        #expect(try fixture.repo.getRaw(id: note)?.needsSync == false)
        #expect(try fixture.attachmentRepo.owedSizes().map(\.id) == [blobs[0]])
        #expect(try fixture.repo.getRaw(id: incoming.id) != nil)
        #expect(TooLargeToSync(attachments: ["plan.png"]).message.contains("plan.png"))
    }

    /// Neither by itself nor with an edit to its note, but it's still named.
    @Test func aRefusedAttachmentIsNotUploadedAgainByTheSameService() async throws {
        let fixture = try makeFixture()
        try fixture.syncRepo.updateLastSync(at: hasSyncedBefore)
        let (note, blobs) = try noteWithBlobs(fixture, sizes: [2_000_000])
        limitPushes(to: 1024 * 1024)
        let refusal = TooLargeToSync(attachments: ["plan.png"])
        try await fixture.service.push()
        #expect(await fixture.service.tooLarge == refusal)
        ScriptedServerProtocol.pushRequests = []

        try await fixture.service.push()
        #expect(await fixture.service.tooLarge == refusal)
        #expect(ScriptedServerProtocol.pushRequests.isEmpty)

        var edited = try #require(try fixture.repo.get(id: note, key: key))
        edited.content = "edited"
        try fixture.repo.update(edited, key: key)
        try await fixture.service.push()

        #expect(await fixture.service.tooLarge == refusal)
        #expect(ScriptedServerProtocol.pushRequests.map(\.notes.count) == [1])
        #expect(ScriptedServerProtocol.pushRequests.flatMap(\.attachments).isEmpty)
        #expect(try fixture.attachmentRepo.owedSizes().map(\.id) == blobs)
    }

    @Test func aRefusedAttachmentOnlyHistoryHoldsIsRetriedWithoutAMessage() async throws {
        let fixture = try makeFixture()
        let (note, blobs) = try noteWithBlobs(fixture, sizes: [2_000_000])
        limitPushes(to: 1024 * 1024)
        try await fixture.service.push()
        #expect(await fixture.service.tooLarge == TooLargeToSync(attachments: ["plan.png"]))

        try fixture.repo.removeAttachment(noteId: note, attachmentId: blobs[0], key: key)
        try await fixture.service.sync()
        #expect(await fixture.service.tooLarge == nil)
        #expect(try fixture.attachmentRepo.owedSizes().map(\.id) == blobs)

        // Tried again, and refused again
        ScriptedServerProtocol.pushRequests = []
        try await fixture.service.forceFullSync()
        #expect(ScriptedServerProtocol.pushRequests.flatMap(\.attachments).map(\.id) == blobs)
        #expect(await fixture.service.tooLarge == nil)
        #expect(try fixture.attachmentRepo.owedSizes().map(\.id) == blobs)

        ScriptedServerProtocol.pushRequests = []
        limitPushes(to: 5 * 1024 * 1024)
        try await fixture.service.forceFullSync()
        #expect(ScriptedServerProtocol.pushRequests.flatMap(\.attachments).map(\.id) == blobs)
        #expect(try fixture.attachmentRepo.owedSizes().isEmpty)
    }

    @Test func aNoteTooLargeIsMentionedAlongWithTheAttachment() async throws {
        let fixture = try makeFixture()
        _ = try noteWithBlobs(fixture, sizes: [2_000_000])
        let tooBig = try fixture.repo.create(content: "far too big", key: key)
        ScriptedServerProtocol.pushHandler = { request in
            request.notes.contains { $0.id == tooBig.id } || request.attachments.contains { $0.data.utf8.count > 1024 }
                ? .init(status: 413)
                : ScriptedServerProtocol.acceptEverything(request)
        }

        try await fixture.service.push()

        #expect(await fixture.service.tooLarge == TooLargeToSync(attachments: ["plan.png"], notes: 1))
        #expect(
            TooLargeToSync(attachments: ["a.png", "b.png"], notes: 1).message
                == L.syncAttachmentsTooLarge("a.png, b.png") + "\n" + L.syncNotesTooLarge(1)
        )
    }

    /// The outcome of a sync that left something behind: it finished.
    @Test(arguments: [true, false])
    func somethingTooLargeDoesntReloadTheWholeVault(isAttachment: Bool) async throws {
        let fixture = try makeFixture()
        let fine = try fixture.repo.create(content: "fine", key: key)
        let tooLarge = try leaveSomethingBehind(fixture, isAttachment: isAttachment)

        let changes = try await fixture.service.sync()

        #expect(!changes.fullReloadRequired)
        #expect(changes.updatedIds == (isAttachment ? [fine.id, tooLarge] : [fine.id]))
    }

    @Test(arguments: [true, false])
    @MainActor func aFailingPullWinsOverSomethingTooLarge(isAttachment: Bool) async throws {
        let (state, fixture) = try makeSyncingState()
        _ = try leaveSomethingBehind(fixture, isAttachment: isAttachment)
        ScriptedServerProtocol.pullReplies = [.init(status: 503, headers: ["Retry-After": "90"])]
        let pauses = PauseLog()
        state.autoSyncPause = { await pauses.record($0) }

        await state.triggerSync()

        let error = try #require(state.syncError)
        try #require(error.hasPrefix(try #require(SyncClientError.serverBusy(retryAfter: 90).errorDescription)))
        await waitUntil { await !pauses.pauses.isEmpty }
        #expect(await pauses.pauses.first == .seconds(90))
        #expect(try await fixture.service.sync().wasSkipped, "the server said to wait")
        state.teardownSync()
    }

    @Test(arguments: [true, false], [true, false])
    @MainActor func somethingTooLargeDoesntHideConflictsOrTheInbox(isAttachment: Bool, full: Bool) async throws {
        let (state, fixture) = try makeSyncingState()
        _ = try leaveSomethingBehind(fixture, isAttachment: isAttachment)
        let disputed = try fixture.repo.create(content: "disputed", key: key)
        rejectAsConflict(disputed.id)
        ScriptedServerProtocol.inbox = [
            InboxItem(id: UUID().uuidString, content: "new", tags: [], createdAt: "2026-11-05T09:00:00Z"),
        ]

        if full { await state.forceFullSync() } else { await state.triggerSync() }

        try #require(state.pendingConflicts.map(\.id) == [disputed.id])
        await waitUntil { !state.inboxItems.isEmpty }
        #expect(state.inboxItems.count == 1)
        #expect(state.syncError == (isAttachment ? L.syncAttachmentsTooLarge("plan.png") : L.syncNotesTooLarge(1)))
        #expect(state.syncStatusMessage == nil, "or it would hide the message")
        #expect(state.lastSyncAt != nil)
        state.teardownSync()
    }

    /// The sync that was running carries on, with filenames and conflicting
    /// text to report, and nobody unlocked to report them to.
    @Test(arguments: [true, false], [true, false])
    @MainActor func aSyncThatOutlivesTheSessionReportsNothing(full: Bool, pullFails: Bool) async throws {
        let (state, fixture) = try makeSyncingState()
        _ = try leaveSomethingBehind(fixture, isAttachment: true)
        let disputed = try fixture.repo.create(content: "disputed", key: key)
        rejectAsConflict(disputed.id)
        if pullFails { ScriptedServerProtocol.pullReplies = [.init(status: 500)] }
        duringTheFirstPush { state.lock() }

        if full { await state.forceFullSync() } else { await state.triggerSync() }

        #expect(state.isLocked)
        #expect(!state.isSyncing)
        #expect(state.syncError == nil)
        #expect(state.syncStatusMessage == nil)
        #expect(state.pendingConflicts.isEmpty)
        // Or there would have been nothing to report.
        try #require(await fixture.service.tooLarge?.attachments == ["plan.png"])
        try #require(await fixture.service.pendingConflicts.map(\.id) == [disputed.id])
    }

    /// Disconnecting doesn't lock, so nothing else clears what it was showing.
    @Test(arguments: [true, false])
    @MainActor func aSyncThatOutlivesTheConnectionStopsShowingItself(full: Bool) async throws {
        let (state, fixture) = try makeSyncingState()
        _ = try fixture.repo.create(content: "to push", key: key)
        duringTheFirstPush { state.teardownSync() }

        if full { await state.forceFullSync() } else { await state.triggerSync() }

        #expect(!state.isSyncing)
        #expect(state.syncStatusMessage == nil)
        #expect(state.lastSyncAt == nil)
    }

    /// The new session loaded its list before the old sync stored this, and its
    /// own syncs start after it.
    @Test(arguments: [true, false], [true, false])
    @MainActor func whatAnAbandonedSyncPulledIsInTheNewSessionsList(full: Bool, stopsPartWay: Bool) async throws {
        let (state, fixture) = try makeSyncingState()
        await fixture.service.setPostSyncHandler { [weak state, service = fixture.service] changes in
            await state?.handlePostSyncCompletion(changes, from: service)
        }
        _ = try fixture.repo.create(content: "to push", key: key)
        let pulled = try remoteNote()
        ScriptedServerProtocol.pullReplies = [page(notes: [pulled], hasMore: stopsPartWay, nextCursor: "c1")]
            + (stopsPartWay ? [.init(status: 500)] : [])
        // Until the teardown cancels it, so that only the old sync is at work.
        state.autoSyncPause = { _ in try? await Task.sleep(for: .seconds(3600)) }
        try duringTheFirstPushStartANewSession(state)

        if full { await state.forceFullSync() } else { await state.triggerSync() }

        #expect(state.notes.contains { $0.id == pulled.id })
        #expect(state.syncError == nil)
        state.teardownSync()
    }

    /// The new session's own first sync was turned away while the old one ran.
    @Test(arguments: [true, false], [true, false])
    @MainActor func theNewSessionSyncsOnceAnAbandonedSyncEnds(full: Bool, oldSyncFails: Bool) async throws {
        let (state, fixture) = try makeSyncingState()
        _ = try fixture.repo.create(content: "to push", key: key)
        if oldSyncFails { ScriptedServerProtocol.pullReplies = [.init(status: 500)] }
        state.autoSyncPause = { _ in }
        try duringTheFirstPushStartANewSession(state)

        if full { await state.forceFullSync() } else { await state.triggerSync() }

        #expect(await waitUntil { state.lastSyncAt != nil && !state.isSyncing })
        #expect(ScriptedServerProtocol.pullRequests.count == 2)
        state.teardownSync()
    }

    /// Locks and unlocks, leaving the first sync running under the old service.
    @MainActor private func duringTheFirstPushStartANewSession(_ state: AppState) throws {
        let client = try #require(state.syncClient)
        let next = SyncService(
            syncClient: client,
            noteRepo: try #require(state.noteRepo),
            syncRepo: try #require(state.syncRepo),
            versionRepo: try #require(state.versionRepo),
            attachmentRepo: try #require(state.attachmentRepo),
            savedSearchRepo: try #require(state.savedSearchRepo),
            key: key
        )
        duringTheFirstPush {
            state.lock()
            state.keyManager.unlockWithKeyData(Data(repeating: 7, count: 32))
            state.isLocked = false
            state.syncClient = client
            state.syncService = next
            state.syncEnabled = true
        }
    }

    @Test @MainActor func whatASyncFoundIsNotReportedAfterALock() async throws {
        let (state, fixture) = try makeSyncingState()
        var changes = SyncChanges()
        changes.clockLooksWrong = true
        changes.removedByServerIds = Set((0..<20).map { _ in UUID().uuidString })
        state.lock()

        await state.handlePostSyncCompletion(changes, from: fixture.service)

        #expect(state.syncError == nil)
        #expect(state.notesRemovedByServer.isEmpty)
        #expect(state.lastSyncAt == nil)
    }

    /// Runs `action` on the main actor while the first push is with the server.
    private func duringTheFirstPush(_ action: @escaping @MainActor () -> Void) {
        let answer = ScriptedServerProtocol.pushHandler
        ScriptedServerProtocol.pushHandler = { request in
            if ScriptedServerProtocol.pushRequests.count == 1 {
                DispatchQueue.main.sync { MainActor.assumeIsolated(action) }
            }
            return answer(request)
        }
    }

    /// Everything else gets the answer it would have had. Like the other
    /// handlers, not made on the main actor, as the server isn't on it.
    private func rejectAsConflict(_ id: String) {
        let underLimit = ScriptedServerProtocol.pushHandler
        ScriptedServerProtocol.pushHandler = { request in
            let reply = underLimit(request)
            guard reply.status == 200, let note = request.notes.first(where: { $0.id == id }) else { return reply }
            let response = SyncPushResponse(
                accepted: request.notes.filter { $0.id != note.id }.map { SyncAccepted(id: $0.id) },
                rejected: [SyncRejected(
                    id: note.id, reason: "conflict", serverModifiedAt: "2026-11-05T09:00:00Z",
                    serverContent: note.content, serverTags: [], serverVersion: 9, serverAttachments: [],
                    serverPinned: false
                )]
            )
            return .init(body: (try? JSONEncoder().encode(response)) ?? Data())
        }
    }

    /// A note with an attachment the server won't take, or a note it won't.
    /// Returns the note's id.
    private func leaveSomethingBehind(_ fixture: Fixture, isAttachment: Bool) throws -> String {
        if isAttachment {
            let note = try noteWithBlobs(fixture, sizes: [2_000_000]).note
            limitPushes(to: 1024 * 1024)
            return note
        }
        let note = try fixture.repo.create(content: "far too big", key: key)
        ScriptedServerProtocol.pushHandler = { request in
            request.notes.contains { $0.id == note.id }
                ? .init(status: 413) : ScriptedServerProtocol.acceptEverything(request)
        }
        return note.id
    }

    @Test func aFullSyncTriesARefusedAttachmentAgain() async throws {
        let fixture = try makeFixture()
        _ = try noteWithBlobs(fixture, sizes: [2_000_000])
        limitPushes(to: 1024 * 1024)
        try await fixture.service.push()
        try #require(try fixture.attachmentRepo.owedSizes().count == 1)
        limitPushes(to: 5 * 1024 * 1024)

        try await fixture.service.forceFullSync()

        #expect(try fixture.attachmentRepo.owedSizes().isEmpty)
        #expect(await fixture.service.tooLarge == nil)
    }

    /// Its blob is over the budget by itself, so the first try goes without it.
    @Test func aNoteRefusedWithoutBlobsIsNotSentTwice() async throws {
        let fixture = try makeFixture()
        let (note, _) = try noteWithBlobs(fixture, sizes: [3_200_000])
        ScriptedServerProtocol.pushHandler = { _ in .init(status: 413) }

        try await fixture.service.push()

        #expect(ScriptedServerProtocol.pushRequests.map(\.attachments.count) == [0])
        #expect(try fixture.repo.getRaw(id: note)?.needsSync == true)
    }

    private func refuseLargeAttachmentsAndFailTheRest(status: Int) {
        ScriptedServerProtocol.pushHandler = { request in
            if request.attachments.map(\.data.utf8.count).contains(where: { $0 > 1024 }) { return .init(status: 413) }
            return request.attachments.isEmpty
                ? ScriptedServerProtocol.acceptEverything(request)
                : .init(status: status, body: Data(#"{"error":"x","code":"storage_quota_exceeded"}"#.utf8))
        }
    }

    /// Too large, then a failure or the quota on the push after it.
    @Test(arguments: [500, 507])
    @MainActor func anAttachmentRefusedBeforeAFailureIsStillNamed(status: Int) async throws {
        let (state, fixture) = try makeSyncingState()
        _ = try noteWithBlobs(fixture, sizes: [2_000_000, 16])
        refuseLargeAttachmentsAndFailTheRest(status: status)

        await state.triggerSync()

        let error = try #require(state.syncError)
        #expect(error.hasSuffix(L.syncAttachmentsTooLarge("plan.png")))
        #expect(!error.hasPrefix(L.syncAttachmentsTooLarge("plan.png")), "what went wrong comes first")
        #expect(try fixture.attachmentRepo.owedSizes().count == 2)
        state.teardownSync()
    }

    @Test func aPulledBlobIsNotSentBack() async throws {
        let fixture = try makeFixture()
        let blobId = UUID().uuidString
        var note = try remoteNote()
        note = SyncNote(
            id: note.id, createdAt: note.createdAt, modifiedAt: note.modifiedAt, content: note.content,
            tags: [], attachments: [AttachmentRef(id: blobId, filename: "name", mimeType: "text/plain", size: 1, data: blobId)],
            pinned: false, archived: false, deleted: false, version: 1
        )
        ScriptedServerProtocol.pullReplies = [page(
            notes: [note], attachments: [SyncAttachment(id: blobId, data: Data("x".utf8).base64EncodedString())]
        )]
        try await fixture.service.pull()

        #expect(try fixture.attachmentRepo.getBlob(id: blobId) != nil)
        #expect(try fixture.attachmentRepo.getBlobToUpload(id: blobId) == nil)
    }

    // MARK: - Status codes

    @Test func aRateLimitedSyncWaitsBeforeTryingAgain() async throws {
        let fixture = try makeFixture()
        _ = try fixture.repo.create(content: "a note", key: key)
        // The longest wait allowed, so it can't run out while the test looks.
        ScriptedServerProtocol.pushHandler = { _ in .init(status: 429, headers: ["Retry-After": "3600"]) }
        ScriptedServerProtocol.pullReplies = [.init(status: 429, headers: ["Retry-After": "3600"])]

        await #expect(throws: (any Error).self) { try await fixture.service.sync() }
        let requestsAfterFirstTry = ScriptedServerProtocol.pushRequests.count

        try await fixture.service.sync()

        #expect(ScriptedServerProtocol.pushRequests.count == requestsAfterFirstTry)
    }

    @Test func aBusyServerIsLeftAloneForAsLongAsItAsks() async throws {
        let fixture = try makeFixture()
        _ = try fixture.repo.create(content: "a note", key: key)
        ScriptedServerProtocol.pushHandler = { _ in .init(status: 503, headers: ["Retry-After": "3600"]) }
        ScriptedServerProtocol.pullReplies = [.init(status: 503, headers: ["Retry-After": "3600"])]

        await #expect(throws: (any Error).self) { try await fixture.service.sync() }
        let requests = ScriptedServerProtocol.pushRequests.count

        try await fixture.service.sync()

        #expect(ScriptedServerProtocol.pushRequests.count == requests)
    }

    @Test func aTimeoutCanBeTriedAgainAtOnce() async throws {
        let fixture = try makeFixture()
        let note = try fixture.repo.create(content: "a note", key: key)
        ScriptedServerProtocol.pushHandler = { _ in .init(status: 408) }

        await #expect {
            try await fixture.service.push()
        } throws: { error in
            if case SyncClientError.requestTimedOut = error { return true }
            return false
        }
        #expect(try fixture.repo.getRaw(id: note.id)?.needsSync == true)

        // Sending the same push twice is safe, and nothing holds it back.
        ScriptedServerProtocol.pushHandler = { ScriptedServerProtocol.acceptEverything($0) }
        try await fixture.service.sync()

        #expect(try fixture.repo.getRaw(id: note.id)?.needsSync == false)
    }

    /// Deleting is how the user makes room, so it has to get through.
    @Test func atTheStorageQuotaOnlyDeletionsGoUpAndTheUserIsTold() async throws {
        let fixture = try makeFixture()
        let gone = try synced(fixture.repo)
        try fixture.repo.permanentlyDelete(id: gone.id)
        let waiting = try fixture.repo.create(content: "waiting for room", key: key)
        _ = try SavedSearchRepository(db: fixture.db).create(name: "mine", query: "#a", key: key)
        let incoming = try remoteNote()
        ScriptedServerProtocol.pullReplies = [page(notes: [incoming])]
        ScriptedServerProtocol.pushHandler = { request in
            guard request.notes.isEmpty, request.savedSearches == nil else {
                return .init(status: 507, body: Data(#"{"error":"x","code":"storage_quota_exceeded"}"#.utf8))
            }
            return ScriptedServerProtocol.acceptEverything(request)
        }

        await #expect {
            try await fixture.service.sync()
        } throws: { error in
            if case SyncClientError.storageQuotaExceeded = error { return true }
            return false
        }

        #expect(try fixture.syncRepo.getPendingDeletions().isEmpty)
        #expect(try fixture.repo.getRaw(id: waiting.id)?.needsSync == true)
        #expect(ScriptedServerProtocol.pushRequests.filter { $0.savedSearches != nil }.isEmpty)
        #expect(try fixture.repo.getRaw(id: incoming.id) != nil)  // and it still receives
    }

    @Test func timeoutsAndBusyServersAreRetriedThenLeft() {
        #expect(SyncRetry.delay(after: SyncClientError.requestTimedOut, attempt: 0) == 5)
        #expect(SyncRetry.delay(after: SyncClientError.requestTimedOut, attempt: 2) == 20)
        #expect(SyncRetry.delay(after: SyncClientError.serverBusy(retryAfter: 90), attempt: 0) == 90)
        #expect(SyncRetry.delay(after: SyncClientError.rateLimited(retryAfter: 1), attempt: 1) == 10)
        #expect(SyncRetry.delay(after: SyncClientError.requestTimedOut, attempt: SyncRetry.maxAttempts) == nil)
    }

    @Test func aFullAccountIsntRetriedByItself() {
        #expect(SyncRetry.delay(after: SyncClientError.storageQuotaExceeded, attempt: 0) == nil)
        #expect(SyncRetry.delay(after: SyncClientError.accountDisabled, attempt: 0) == nil)
    }

    @Test func aDisabledAccountIsReportedAsThat() async throws {
        let fixture = try makeFixture()
        ScriptedServerProtocol.pullReplies = [.init(status: 403, body: Data(#"{"error":"Account deactivated"}"#.utf8))]

        await #expect {
            try await fixture.service.pull()
        } throws: { error in
            if case SyncClientError.accountDisabled = error { return true }
            return false
        }
    }

    // MARK: - Version history tags, in both forms (R2-063)

    private func versionTags(of tags: [String], fixture: Fixture, noteId: String) async throws -> [String] {
        let version = SyncNoteVersion(
            versionKey: "\(noteId):1", noteId: noteId, version: 1,
            createdAt: "2026-11-05T09:00:00Z", syncedAt: "2026-11-05T09:00:00Z",
            content: try CryptoService.serializeEncryptedJSON(CryptoService.encryptText("old text", key: key)),
            tags: tags, attachments: [], reason: "sync"
        )
        let response = SyncPullResponse(notes: [], attachments: [], versions: [version])
        ScriptedServerProtocol.pullReplies = [.init(body: try JSONEncoder().encode(response))]
        try await fixture.service.pull()

        let stored = try #require(try fixture.versionRepo.getVersions(noteId: noteId).first)
        return try CryptoService.decryptStringArray(CryptoService.parseEncryptedJSON(stored.tags), key: key)
    }

    /// Web and Android write one blob holding the whole array.
    @Test func aVersionFromTheWebKeepsAllItsTags() async throws {
        let fixture = try makeFixture()
        let blob = try CryptoService.serializeEncryptedJSON(CryptoService.encryptStringArray(["a", "b"], key: key))

        #expect(try await versionTags(of: [blob], fixture: fixture, noteId: UUID().uuidString) == ["a", "b"])
    }

    /// iOS and the TUI write one ciphertext per tag, which is the canonical form.
    @Test func aVersionWithATagPerEntryKeepsAllItsTags() async throws {
        let fixture = try makeFixture()
        let tags = try ["a", "b"].map { try CryptoService.encryptTagForSync($0, key: key) }

        #expect(try await versionTags(of: tags, fixture: fixture, noteId: UUID().uuidString) == ["a", "b"])
    }

    /// Storing it would leave a raw value in the vault, and fail on every load.
    @Test func aVersionWhoseTagsWontDecryptIsDropped() async throws {
        let fixture = try makeFixture()
        let noteId = UUID().uuidString
        let other = SymmetricKey(data: Data(repeating: 9, count: 32))
        let foreign = try CryptoService.serializeEncryptedJSON(CryptoService.encryptStringArray(["x"], key: other))
        let version = SyncNoteVersion(
            versionKey: "\(noteId):1", noteId: noteId, version: 1,
            createdAt: "2026-11-05T09:00:00Z", syncedAt: "2026-11-05T09:00:00Z",
            content: foreign, tags: [foreign], attachments: [], reason: "sync"
        )
        let response = SyncPullResponse(notes: [], attachments: [], versions: [version])
        ScriptedServerProtocol.pullReplies = [.init(body: try JSONEncoder().encode(response))]

        try await fixture.service.pull()

        #expect(try fixture.versionRepo.getVersions(noteId: noteId).isEmpty)
    }

    // MARK: - Versions that today's sync has no name for

    /// From a backup, or from when this device was in a sealed account. Any number made up
    /// for one could be another device's own, which would lose its version over it.
    @Test func onlyAVersionNamedByItsNumberIsSent() async throws {
        let fixture = try makeFixture()
        let note = try fixture.repo.create(content: "the note", key: key)
        let uuid = "77777777-7777-4777-8777-777777777777"
        let keys = ["\(note.id):2", uuid, "\(note.id):1", "\(note.id):9", "\(note.id):local:x", "\(uuid):2"]
        for (index, versionKey) in keys.enumerated() {
            let id = "file-\(index)"
            try fixture.attachmentRepo.storeBlob(id: id, mimeType: "text/plain", size: 1, data: Data("x".utf8), uploaded: true)
            try fixture.attachmentRepo.markOwed(ids: [id])
            try fixture.versionRepo.insertIfAbsent(NoteVersionRecord(
                versionKey: versionKey, noteId: note.id, version: index == 2 ? 1 : 2,
                createdAt: "2026-11-05T09:0\(index):00Z", syncedAt: "2026-11-05T09:00:00Z",
                content: try serverCopy(), tags: try CryptoService.serializeEncryptedJSON(CryptoService.encryptStringArray([], key: key)),
                attachments: String(decoding: try JSONEncoder().encode([
                    AttachmentRef(id: id, filename: "f", mimeType: "text/plain", size: 1, data: id),
                ]), as: UTF8.self),
                reason: "sync", contentHash: "hash-\(index)"
            ))
        }
        ScriptedServerProtocol.pushHandler = { ScriptedServerProtocol.acceptEverything($0) }
        // One that another device came to by itself, under the number that this one's have
        let theirs = SyncNoteVersion(
            versionKey: "\(note.id):3", noteId: note.id, version: 2, createdAt: "2026-11-05T09:30:00Z",
            syncedAt: "2026-11-05T09:30:00Z", content: try serverCopy(), tags: [], attachments: [], reason: "sync"
        )
        ScriptedServerProtocol.pullReplies = [.init(body: try JSONEncoder().encode(
            SyncPullResponse(notes: [], attachments: [], versions: [theirs])
        ))]

        try await fixture.service.sync()

        let sent = ScriptedServerProtocol.pushRequests
        #expect(sent.flatMap(\.versions).map(\.versionKey) == ["\(note.id):1", "\(note.id):2"])
        #expect(Set(sent.flatMap(\.attachments).map(\.id)) == ["file-0", "file-2"])
        let held = try fixture.versionRepo.getVersions(noteId: note.id)
        #expect(Set(held.map(\.versionKey)).isSuperset(of: keys + ["\(note.id):3"]))
        #expect(held.allSatisfy { !$0.sent })
    }

    // MARK: - Keep Server takes all of the server's copy (jottery-2xeq)

    private func conflict(on record: NoteRecord, archived: Bool?, locked: Bool?, color: String?) throws -> ConflictInfo {
        ConflictInfo(
            id: record.id,
            localContent: "local", localTags: [], localModifiedAt: record.modifiedAt, localAttachments: [],
            serverContent: "server", serverTags: [], serverModifiedAt: "2026-11-05T09:00:00Z",
            serverEncryptedContent: record.content, serverEncryptedTags: [],
            serverVersion: 7, serverAttachments: [], serverPinned: false,
            serverSyntaxLanguage: nil, serverWordWrap: nil, serverShowPreview: nil,
            serverContentHash: "server-hash", serverParentHash: nil, serverHashChain: ["server-hash"],
            serverArchived: archived, serverArchivedAt: archived == true ? "2026-11-05T09:00:00Z" : nil,
            serverLocked: locked, serverLockedAt: locked == true ? "2026-11-05T09:00:00Z" : nil,
            serverColor: color
        )
    }

    @Test(arguments: [ConflictResolutionStrategy.keepServer, .keepBoth])
    func resolvingForTheServerTakesItsFlags(strategy: ConflictResolutionStrategy) async throws {
        let fixture = try makeFixture()
        let record = try synced(fixture.repo)
        await fixture.service.addPendingConflictForTesting(
            try conflict(on: record, archived: true, locked: true, color: "red")
        )

        try await fixture.service.resolveConflict(noteId: record.id, strategy: strategy)

        let resolved = try #require(try fixture.repo.getRaw(id: record.id))
        #expect(resolved.archived)
        #expect(resolved.locked)
        #expect(resolved.color == "red")
    }

    @Test func anOlderServerThatSaysNothingLeavesTheFlagsAlone() async throws {
        let fixture = try makeFixture()
        var record = try synced(fixture.repo)
        record.color = "blue"
        record.locked = true
        try fixture.repo.updateRaw(record)
        await fixture.service.addPendingConflictForTesting(
            try conflict(on: record, archived: nil, locked: nil, color: nil)
        )

        try await fixture.service.resolveConflict(noteId: record.id, strategy: .keepServer)

        let resolved = try #require(try fixture.repo.getRaw(id: record.id))
        #expect(resolved.color == "blue")
        #expect(resolved.locked)
    }

    // MARK: - Notes the server skipped (checklist item 8)

    private func answer(
        skippedDeleted: [String]? = nil, errors: [String]? = nil
    ) -> ScriptedServerProtocol.Reply {
        var response = SyncPushResponse(accepted: [], rejected: [])
        response.skippedDeleted = skippedDeleted
        response.errors = errors
        return .init(body: (try? JSONEncoder().encode(response)) ?? Data())
    }

    /// A note whose edit is unsent, and from before it was deleted elsewhere.
    private func outrankedNote(_ fixture: Fixture) throws -> NoteRecord {
        let note = try fixture.repo.create(content: "edited before it was deleted elsewhere", key: key)
        var record = try #require(try fixture.repo.getRaw(id: note.id))
        record.modifiedAt = "2026-01-01T00:00:00.000Z"
        try fixture.repo.updateRaw(record)
        return record
    }

    @Test func aKeptNoteIsDatedAfterItsDeletionIfThisDevicesClockIsBehindIt() async throws {
        let fixture = try makeFixture()
        let edited = try outrankedNote(fixture)
        let deletedAt = Date().addingTimeInterval(2 * 3600).iso8601
        ScriptedServerProtocol.pushHandler = { self.answer(skippedDeleted: $0.notes.map(\.id)) }
        ScriptedServerProtocol.pullReplies = [page(
            deletions: [SyncDeletion(id: edited.id, deletedAt: deletedAt)], syncedAt: deletedAt
        )]

        try await fixture.service.sync()

        let kept = try #require(try fixture.repo.getRaw(id: edited.id))
        #expect(kept.needsSync)
        #expect(Date.isLater(kept.modifiedAt, than: deletedAt))
        let soonAfter = try #require(Date(iso8601: deletedAt)).addingTimeInterval(1).iso8601
        #expect(Date.isLater(soonAfter, than: kept.modifiedAt), "only just after")
    }

    /// The server's word on the time could be anything, and an honest server would
    /// refuse a note dated decades ahead.
    @Test func aKeptNoteIsNeverDatedMoreThanADayAheadWhateverTheServerSays() async throws {
        let fixture = try makeFixture()
        let edited = try outrankedNote(fixture)
        ScriptedServerProtocol.pushHandler = { self.answer(skippedDeleted: $0.notes.map(\.id)) }
        ScriptedServerProtocol.pullReplies = [page(
            deletions: [SyncDeletion(id: edited.id, deletedAt: "2098-01-01T11:00:00Z")], syncedAt: "2098-01-01T12:00:00Z"
        )]

        try await fixture.service.sync()

        let kept = try #require(try fixture.repo.getRaw(id: edited.id))
        #expect(kept.needsSync)
        #expect(!Date.isLater(kept.modifiedAt, than: Date().addingTimeInterval(24 * 3600).iso8601))
    }

    /// A note as a backup holds it, restored into a vault that has never synced.
    private func restoredNote(_ fixture: Fixture, deleted: Bool = false) throws -> NoteRecord {
        let source = try makeFixture()
        let note = try source.repo.create(content: "in the backup", key: key)
        if deleted { try source.repo.softDelete(id: note.id) }
        var record = try #require(try source.repo.getRaw(id: note.id))
        record.modifiedAt = "2026-01-01T00:00:00.000Z"
        #expect(record.needsSync)
        _ = try fixture.repo.restore([record])
        return record
    }

    @Test func aRestoredNoteDeletedForGoodSinceTheBackupGoesToTheBin() async throws {
        let fixture = try makeFixture()
        let note = try restoredNote(fixture)
        ScriptedServerProtocol.pushHandler = { self.answer(skippedDeleted: $0.notes.map(\.id)) }
        ScriptedServerProtocol.pullReplies = [
            page(deletions: [SyncDeletion(id: note.id, deletedAt: "2026-01-01T01:00:00Z")]),
        ]

        try await fixture.service.sync()

        let stored = try #require(try fixture.repo.getRaw(id: note.id))
        #expect(stored.deleted)
        #expect(!stored.needsSync)
        #expect(stored.modifiedAt == note.modifiedAt)
        let requests = ScriptedServerProtocol.pushRequests.count
        try await fixture.service.sync()
        #expect(ScriptedServerProtocol.pushRequests.count == requests)
    }

    @Test(arguments: [false, true])
    func aRestoredNoteTheServerNeverHadIsUploaded(deleted: Bool) async throws {
        let fixture = try makeFixture()
        let note = try restoredNote(fixture, deleted: deleted)
        #expect(try fixture.repo.countUnsynced() == (deleted ? 0 : 1), "wiping would still lose it")
        ScriptedServerProtocol.pushHandler = { ScriptedServerProtocol.acceptEverything($0) }

        try await fixture.service.sync()

        #expect(ScriptedServerProtocol.pushRequests.flatMap(\.notes).map(\.id) == [note.id])
        #expect(try fixture.repo.getRaw(id: note.id)?.deleted == deleted)
        #expect(try fixture.repo.countUnsynced() == 0)

        try await fixture.service.sync()
        #expect(ScriptedServerProtocol.pushRequests.count == 1)
    }

    @Test func aNoteEditedAfterARestoreOutlastsItsDeletion() async throws {
        let fixture = try makeFixture()
        let note = try restoredNote(fixture)
        try fixture.repo.archive(id: note.id)
        let edited = try #require(try fixture.repo.getRaw(id: note.id))
        let deletedAt = Date().addingTimeInterval(60).iso8601
        ScriptedServerProtocol.pushHandler = { self.answer(skippedDeleted: $0.notes.map(\.id)) }
        ScriptedServerProtocol.pullReplies = [
            page(deletions: [SyncDeletion(id: note.id, deletedAt: deletedAt)], syncedAt: deletedAt),
        ]

        try await fixture.service.sync()

        let stored = try #require(try fixture.repo.getRaw(id: note.id))
        #expect(!stored.deleted)
        #expect(stored.archived)
        #expect(stored.needsSync)
        #expect(Date.isLater(stored.modifiedAt, than: edited.modifiedAt))
    }

    /// The first sync sends the whole vault once, so what didn't arrive is marked.
    @Test func aNoteTheFirstSyncCouldNotDeliverGoesWithTheNext() async throws {
        let fixture = try makeFixture()
        let note = try restoredNote(fixture)
        ScriptedServerProtocol.pushHandler = { _ in self.answer(errors: ["busy"]) }
        try await fixture.service.sync()
        #expect(try fixture.repo.getRaw(id: note.id)?.needsSync == true)

        ScriptedServerProtocol.pushHandler = { ScriptedServerProtocol.acceptEverything($0) }
        try await fixture.service.sync()

        #expect(ScriptedServerProtocol.pushRequests.last?.notes.map(\.id) == [note.id])
        #expect(try fixture.repo.getRaw(id: note.id)?.needsSync == false)
    }

    private func refusal(of note: NoteRecord, serverChain: [String]) throws -> ScriptedServerProtocol.Reply {
        let theirs = try remoteNote(content: "the server's")
        let response = SyncPushResponse(accepted: [], rejected: [SyncRejected(
            id: note.id, reason: "conflict", serverModifiedAt: theirs.modifiedAt,
            serverContent: theirs.content, serverTags: [], serverVersion: 3, serverAttachments: [], serverPinned: false,
            serverContentHash: "server-hash", serverHashChain: serverChain
        )])
        return .init(body: try JSONEncoder().encode(response))
    }

    /// The server's copy grew out of the one here, and nothing here is unsent.
    @Test func aRestoredNoteTheServerHasANewerCopyOfIsNoConflict() async throws {
        let fixture = try makeFixture()
        let note = try restoredNote(fixture)
        let hash = try #require(note.contentHash)
        let refused = try refusal(of: note, serverChain: ["server-hash", hash])
        ScriptedServerProtocol.pushHandler = { _ in refused }
        ScriptedServerProtocol.pullReplies = [page(notes: [try remoteNote(
            id: note.id, contentHash: "server-hash", parentHash: hash, hashChain: ["server-hash", hash]
        )])]

        try await fixture.service.sync()

        #expect(await fixture.service.pendingConflicts.isEmpty)
        let stored = try #require(try fixture.repo.getRaw(id: note.id))
        #expect(stored.contentHash == "server-hash")
        #expect(!stored.needsSync)
    }

    /// The backup can hold an edit that never got to the server.
    @Test func aRestoredNoteThatDivergedFromTheServersIsAConflict() async throws {
        let fixture = try makeFixture()
        let note = try restoredNote(fixture)
        let refused = try refusal(of: note, serverChain: ["server-hash", "older"])
        ScriptedServerProtocol.pushHandler = { _ in refused }

        try await fixture.service.sync()

        #expect(await fixture.service.pendingConflicts.map(\.id) == [note.id])
        let stored = try #require(try fixture.repo.getRaw(id: note.id))
        #expect(stored.content == note.content)
        #expect(stored.needsSync, "or a later pull would overwrite it")
    }

    /// The server lets any edit beat such a deletion, and refuses a note dated after it.
    @Test func aKeptNoteIsNotDatedAfterADeletionTheServerWouldNotBelieve() async throws {
        let fixture = try makeFixture()
        let edited = try outrankedNote(fixture)
        ScriptedServerProtocol.pushHandler = { self.answer(skippedDeleted: $0.notes.map(\.id)) }
        ScriptedServerProtocol.pullReplies = [page(
            deletions: [SyncDeletion(id: edited.id, deletedAt: "2101-01-02T13:00:00Z")], syncedAt: "2101-01-01T12:00:00Z"
        )]

        try await fixture.service.sync()

        let kept = try #require(try fixture.repo.getRaw(id: edited.id))
        #expect(Date.isLater("2101-01-01T12:00:01Z", than: kept.modifiedAt))
    }

    @Test(arguments: ConflictResolutionStrategy.everyOne)
    func resolvingAConflictOverADeletedNoteDatesItAfterTheDeletion(strategy: ConflictResolutionStrategy) async throws {
        let fixture = try makeFixture()
        let record = try outrankedNote(fixture)
        await fixture.service.addPendingConflictForTesting(
            try conflict(on: record, archived: nil, locked: nil, color: nil)
        )
        let deletedAt = Date().addingTimeInterval(2 * 3600).iso8601
        ScriptedServerProtocol.pullReplies = [page(
            deletions: [SyncDeletion(id: record.id, deletedAt: deletedAt)], syncedAt: deletedAt
        )]
        try await fixture.service.pull()

        try await fixture.service.resolveConflict(noteId: record.id, strategy: strategy)

        let kept = try #require(try fixture.repo.getRaw(id: record.id))
        #expect(!kept.deleted)
        #expect(kept.needsSync)
        #expect(Date.isLater(kept.modifiedAt, than: deletedAt))
    }

    /// The server takes back only a note modified later than its deletion.
    @Test func aNoteWithUnsentChangesRefusedAsDeletedIsSentAgainAndComesBack() async throws {
        let fixture = try makeFixture()
        let edited = try outrankedNote(fixture)
        let deletedAt = "2026-01-01T01:00:00Z"
        ScriptedServerProtocol.pushHandler = { self.answer(skippedDeleted: $0.notes.map(\.id)) }
        ScriptedServerProtocol.pullReplies = [page(deletions: [SyncDeletion(id: edited.id, deletedAt: deletedAt)])]

        let changes = try await fixture.service.sync()

        let kept = try #require(try fixture.repo.getRaw(id: edited.id))
        #expect(!kept.deleted)
        #expect(kept.needsSync)
        #expect(kept.content == edited.content)
        #expect(Date.isLater(kept.modifiedAt, than: deletedAt))
        #expect(!changes.deletedIds.contains(edited.id))
        #expect(changes.updatedIds.contains(edited.id), "the list shows its date")

        ScriptedServerProtocol.pushHandler = { ScriptedServerProtocol.acceptEverything($0) }
        try await fixture.service.sync()

        let sent = try #require(ScriptedServerProtocol.pushRequests.last?.notes.first)
        #expect(sent.id == edited.id)
        #expect(Date.isLater(sent.modifiedAt, than: deletedAt))
        let record = try #require(try fixture.repo.getRaw(id: edited.id))
        #expect(!record.deleted)
        #expect(!record.needsSync)

        // An ordinary note from here on.
        let requests = ScriptedServerProtocol.pushRequests.count
        try await fixture.service.sync()
        #expect(ScriptedServerProtocol.pushRequests.count == requests)
    }

    /// As when an older server skipped the push without saying so.
    @Test func aDeletionInAPullDatesTheNoteItKeepsToComeBack() async throws {
        let fixture = try makeFixture()
        let edited = try outrankedNote(fixture)
        let deletedAt = "2026-01-01T01:00:00Z"
        ScriptedServerProtocol.pullReplies = [page(deletions: [SyncDeletion(id: edited.id, deletedAt: deletedAt)])]

        try await fixture.service.pull()

        let kept = try #require(try fixture.repo.getRaw(id: edited.id))
        #expect(!kept.deleted)
        #expect(kept.needsSync)
        #expect(Date.isLater(kept.modifiedAt, than: deletedAt))
    }

    @Test func anEditLaterThanTheDeletionKeepsItsDate() async throws {
        let fixture = try makeFixture()
        let edited = try outrankedNote(fixture)
        ScriptedServerProtocol.pullReplies = [page(deletions: [SyncDeletion(id: edited.id, deletedAt: "2025-12-31T00:00:00Z")])]

        try await fixture.service.pull()

        #expect(try fixture.repo.getRaw(id: edited.id)?.modifiedAt == edited.modifiedAt)
    }

    @Test func aBinnedNoteWithAnUnsentEditStaysInTheBinAndGoesAgain() async throws {
        let fixture = try makeFixture()
        let edited = try outrankedNote(fixture)
        try fixture.repo.softDelete(id: edited.id)
        let binned = try #require(try fixture.repo.getRaw(id: edited.id))
        ScriptedServerProtocol.pushHandler = { self.answer(skippedDeleted: $0.notes.map(\.id)) }

        try await fixture.service.sync()

        let kept = try #require(try fixture.repo.getRaw(id: edited.id))
        #expect(kept.deleted)
        #expect(kept.needsSync)
        #expect(kept.modifiedAt >= binned.modifiedAt)
    }

    @Test func aNoteWithNothingUnsentThatTheServerReportsDeletedIsRemoved() async throws {
        let fixture = try makeFixture()
        let record = try synced(fixture.repo)
        ScriptedServerProtocol.pullReplies = [page(deletions: [SyncDeletion(id: record.id, deletedAt: "2999-01-01T00:00:00Z")])]

        let changes = try await fixture.service.sync()

        #expect(try #require(try fixture.repo.getRaw(id: record.id)).deleted)
        #expect(changes.removedByServerIds.contains(record.id))
    }

    @Test func aChangeMadeWhileAPullThatDeletesTheNoteWasInFlightIsKept() async throws {
        let fixture = try makeFixture()
        var note = try fixture.repo.create(content: "in agreement", key: key)
        try fixture.repo.markSynced(id: note.id, syncedAt: Date().iso8601)
        note.content = "edited while the pull was out"
        let (repo, key, edit) = (fixture.repo, key, note)
        ScriptedServerProtocol.duringPull = { try? repo.update(edit, key: key) }
        ScriptedServerProtocol.pullReplies = [page(deletions: [SyncDeletion(id: note.id, deletedAt: "2999-01-01T00:00:00Z")])]

        try await fixture.service.sync()

        let record = try #require(try fixture.repo.getRaw(id: note.id))
        #expect(!record.deleted)
        #expect(record.needsSync)
    }

    @Test func aNoteEditedSinceItWasSentIsKeptAndSentAgain() async throws {
        let fixture = try makeFixture()
        let note = try fixture.repo.create(content: "first edit", key: key)
        let repo = fixture.repo
        ScriptedServerProtocol.pushHandler = { request in
            if var record = try? repo.getRaw(id: note.id) {
                record.modifiedAt = Date(timeIntervalSinceNow: 5).iso8601
                try? repo.updateRaw(record)
            }
            return self.answer(skippedDeleted: request.notes.map(\.id))
        }

        let changes = try await fixture.service.sync()

        let record = try #require(try fixture.repo.getRaw(id: note.id))
        #expect(!record.deleted, "this edit is later than the deletion, so it brings the note back")
        #expect(record.needsSync)
        #expect(!changes.removedByServerIds.contains(note.id))
    }

    /// An answer is the server's word on a note, whatever else the response names.
    @Test func aNoteTheServerAnsweredForIsntBinnedForBeingNamedAsWell() async throws {
        let fixture = try makeFixture()
        let note = try fixture.repo.create(content: "accepted and named", key: key)
        ScriptedServerProtocol.pushHandler = { request in
            var response = SyncPushResponse(accepted: request.notes.map { SyncAccepted(id: $0.id) }, rejected: [])
            response.skippedDeleted = request.notes.map(\.id)
            return .init(body: (try? JSONEncoder().encode(response)) ?? Data())
        }

        let changes = try await fixture.service.sync()

        #expect(try #require(try fixture.repo.getRaw(id: note.id)).deleted == false)
        #expect(!changes.removedByServerIds.contains(note.id))
    }

    /// Every batch after the first would get the same answer.
    @Test func theQuotaStopsTheBatchesStillToGo() async throws {
        let fixture = try makeFixture()
        for index in 0...SyncService.pushChunkSize {
            _ = try fixture.repo.create(content: "note \(index)", key: key)
        }
        ScriptedServerProtocol.pushHandler = { _ in
            .init(status: 507, body: Data(#"{"error":"x","code":"storage_quota_exceeded"}"#.utf8))
        }

        await #expect {
            try await fixture.service.sync()
        } throws: { error in
            if case SyncClientError.storageQuotaExceeded = error { return true }
            return false
        }

        #expect(ScriptedServerProtocol.pushRequests.count == 1)
    }

    /// With nothing scheduled, the device would stay quiet until the next edit.
    @Test @MainActor func aBusyServerIsAskedAgainAfterTheWaitItNamed() async throws {
        let (state, _) = try makeSyncingState()
        _ = try state.createNote(content: "waiting to go up")
        let pauses = PauseLog()
        state.autoSyncPause = { await pauses.record($0) }
        ScriptedServerProtocol.pushHandler = { _ in .init(status: 503, headers: ["Retry-After": "90"]) }

        await state.triggerSync()

        await waitUntil { await !pauses.pauses.isEmpty }
        #expect(await pauses.pauses.first == .seconds(90))
        state.teardownSync()
    }

    /// A hostile or broken server doesn't get to silence a device for days.
    @Test func aWaitOverAnHourIsCutToAnHour() async throws {
        let fixture = try makeFixture()
        _ = try fixture.repo.create(content: "a note", key: key)
        ScriptedServerProtocol.pushHandler = { _ in .init(status: 503, headers: ["Retry-After": "999999"]) }

        await #expect {
            try await fixture.service.sync()
        } throws: { error in
            if case SyncClientError.serverBusy(let wait) = error { return wait == 3600 }
            return false
        }
    }

    @Test func theServerCantSkipANoteItWasntSent() async throws {
        let fixture = try makeFixture()
        try fixture.syncRepo.updateLastSync(at: hasSyncedBefore)
        let bystander = try synced(fixture.repo)
        _ = try fixture.repo.create(content: "the only note pushed", key: key)
        ScriptedServerProtocol.pushHandler = { _ in self.answer(skippedDeleted: [bystander.id]) }

        try await fixture.service.sync()

        #expect(try #require(try fixture.repo.getRaw(id: bystander.id)).deleted == false)
    }

    @Test func aNoteInConflictIsLeftForTheUserToDecide() async throws {
        let fixture = try makeFixture()
        let record = try synced(fixture.repo)
        var edited = record
        edited.needsSync = true
        try fixture.repo.updateRaw(edited)
        await fixture.service.addPendingConflictForTesting(try conflict(on: record, archived: nil, locked: nil, color: nil))
        ScriptedServerProtocol.pushHandler = { self.answer(skippedDeleted: $0.notes.map(\.id)) }

        try await fixture.service.sync()

        #expect(try #require(try fixture.repo.getRaw(id: record.id)).deleted == false)
    }

    @Test func aNoteAlreadyInTheBinIsNoLongerSent() async throws {
        let fixture = try makeFixture()
        let note = try synced(fixture.repo, content: "binned here, deleted for good elsewhere")
        try fixture.repo.softDelete(id: note.id)
        ScriptedServerProtocol.pushHandler = { self.answer(skippedDeleted: $0.notes.map(\.id)) }

        let changes = try await fixture.service.sync()

        let record = try #require(try fixture.repo.getRaw(id: note.id))
        #expect(record.deleted)
        #expect(!record.needsSync)
        #expect(!changes.removedByServerIds.contains(note.id), "it wasn't in use")
    }

    // MARK: - A server that keeps deleting (R2-069, R2-168)

    /// The web's hold had this hole: a note held in the bin counted as not live, so
    /// the same deletions sent again deleted it from there. Nothing a server says
    /// may take a note out of the bin, however often it says it.
    @Test func aRepeatedDeletionCantTakeANoteOutOfTheBin() async throws {
        let fixture = try makeFixture()
        let records = try (0..<12).map { _ in try synced(fixture.repo) }
        let deletions = records.map { SyncDeletion(id: $0.id, deletedAt: "2000-01-01T00:00:00Z") }
        ScriptedServerProtocol.pullReplies = (0..<4).map { _ in page(deletions: deletions) }

        let first = try await fixture.service.pull()
        #expect(first.removedByServerIds.count == 12)
        let binnedAt = try records.map { try fixture.repo.getRaw(id: $0.id)?.localDeletedAt }

        for _ in 0..<3 {
            let again = try await fixture.service.pull()
            #expect(again.removedByServerIds.isEmpty, "already in the bin, so not removed again")
        }

        for (record, time) in zip(records, binnedAt) {
            let stored = try #require(try fixture.repo.getRaw(id: record.id))
            #expect(stored.deleted)
            #expect(stored.localDeletedAt == time, "repeating it can't move the purge")
        }
        #expect(try fixture.repo.purgeOldDeletedNotes() == 0)
        #expect(try records.allSatisfy { try fixture.repo.getRaw(id: $0.id) != nil })
    }

    /// Every way a server can put a note in the bin, with the oldest date it can.
    @Test func aDeletionDatedLongAgoNeverPurgesSooner() async throws {
        let fixture = try makeFixture()
        let tombstoned = try synced(fixture.repo)
        let pulled = try synced(fixture.repo)
        let skipped = try synced(fixture.repo, content: "binned here, then deleted elsewhere")
        try fixture.repo.softDelete(id: skipped.id)
        let longAgo = "2000-01-01T00:00:00Z"
        ScriptedServerProtocol.pushHandler = { self.answer(skippedDeleted: $0.notes.map(\.id)) }
        ScriptedServerProtocol.pullReplies = [page(
            notes: [try remoteNote(id: pulled.id, ciphertext: pulled.content, deleted: true, deletedAt: longAgo)],
            deletions: [SyncDeletion(id: tombstoned.id, deletedAt: longAgo)]
        )]

        try await fixture.service.sync()

        #expect(try fixture.repo.purgeOldDeletedNotes() == 0)
        for id in [tombstoned.id, pulled.id, skipped.id] {
            #expect(try fixture.repo.getRaw(id: id)?.deleted == true)
        }
    }

    @Test func keepServerWithADateLongAgoDoesntPurgeSooner() async throws {
        let fixture = try makeFixture()
        let note = try fixture.repo.create(content: "kept in the bin, for now", key: key)
        refuse(deleted: true, deletedAt: "2000-01-01T00:00:00Z")
        try await fixture.service.sync()

        try await fixture.service.resolveConflict(noteId: note.id, strategy: .keepServer)

        #expect(try fixture.repo.purgeOldDeletedNotes() == 0)
        #expect(try fixture.repo.getRaw(id: note.id) != nil)
    }

    // MARK: - A server copy that's in the bin

    private func rejection(of note: SyncNote, deleted: Bool? = nil, deletedAt: String? = nil) -> SyncRejected {
        SyncRejected(
            id: note.id, reason: "conflict", serverModifiedAt: "2026-11-05T09:00:00Z",
            serverContent: note.content, serverTags: [], serverVersion: 9, serverAttachments: [],
            serverPinned: false, serverDeleted: deleted, serverDeletedAt: deletedAt,
            serverContentHash: "server-hash", serverHashChain: ["server-hash"]
        )
    }

    private func refuse(deleted: Bool?, deletedAt: String? = nil) {
        ScriptedServerProtocol.pushHandler = { request in
            let rejected = request.notes.map { self.rejection(of: $0, deleted: deleted, deletedAt: deletedAt) }
            let response = SyncPushResponse(accepted: [], rejected: rejected)
            return .init(body: (try? JSONEncoder().encode(response)) ?? Data())
        }
    }

    /// Later pulls skip a note whose hash matches, so taking the server's copy
    /// without its place in the bin would leave the two different for good.
    @Test func keepServerTakesTheServersBin() async throws {
        let fixture = try makeFixture()
        let note = try fixture.repo.create(content: "edited while it sat in the bin elsewhere", key: key)
        refuse(deleted: true, deletedAt: "2026-11-05T09:00:00Z")

        try await fixture.service.sync()
        try await fixture.service.resolveConflict(noteId: note.id, strategy: .keepServer)

        let record = try #require(try fixture.repo.getRaw(id: note.id))
        #expect(record.deleted)
        #expect(record.deletedAt == "2026-11-05T09:00:00Z")
        #expect(record.localDeletedAt != nil, "or the purge wouldn't know when it arrived")
    }

    @Test func anOlderServerThatDoesntSayLeavesTheNoteWhereItIs() async throws {
        let fixture = try makeFixture()
        let note = try fixture.repo.create(content: "conflict with an older server", key: key)
        refuse(deleted: nil)

        try await fixture.service.sync()
        try await fixture.service.resolveConflict(noteId: note.id, strategy: .keepServer)

        #expect(try #require(try fixture.repo.getRaw(id: note.id)).deleted == false)
    }

    @Test func keepServerBringsANoteOutOfTheBinIfTheServersCopyIsLive() async throws {
        let fixture = try makeFixture()
        let note = try fixture.repo.create(content: "binned here, live there", key: key)
        try fixture.repo.softDelete(id: note.id)
        refuse(deleted: false)

        try await fixture.service.sync()
        try await fixture.service.resolveConflict(noteId: note.id, strategy: .keepServer)

        let record = try #require(try fixture.repo.getRaw(id: note.id))
        #expect(!record.deleted)
        #expect(record.deletedAt == nil)
        #expect(record.localDeletedAt == nil)
    }

    // MARK: - A clock that's badly wrong

    /// Well before any note made by these tests.
    private let serverLongAgo = "2020-01-01T00:00:00Z"

    @Test func aNoteDatedFarAheadOfTheServerWarnsAboutTheClock() async throws {
        let fixture = try makeFixture()
        let note = try fixture.repo.create(content: "dated by a clock years ahead", key: key)
        ScriptedServerProtocol.pushHandler = { _ in self.answer(errors: ["note: modifiedAt is more than 24 hours ahead"]) }
        ScriptedServerProtocol.pullReplies = [page(syncedAt: serverLongAgo)]

        let changes = try await fixture.service.sync()

        #expect(changes.clockLooksWrong)
        #expect(try #require(try fixture.repo.getRaw(id: note.id)).needsSync, "it goes up once the clock is right")
    }

    /// The server's clock is the judge: the device's own is the one in doubt.
    @Test func aNoteWithinADayOfTheServerIsNotBlamedOnTheClock() async throws {
        let fixture = try makeFixture()
        _ = try fixture.repo.create(content: "skipped for some other reason", key: key)
        ScriptedServerProtocol.pushHandler = { _ in self.answer(errors: ["something else"]) }
        ScriptedServerProtocol.pullReplies = [page(syncedAt: Date(timeIntervalSinceNow: -3_600).iso8601)]

        let changes = try await fixture.service.sync()

        #expect(!changes.clockLooksWrong)
    }

    @Test func aNoteTheServerAnsweredForIsNotBlamedOnTheClock() async throws {
        let fixture = try makeFixture()
        _ = try fixture.repo.create(content: "accepted, whatever its date", key: key)
        ScriptedServerProtocol.pullReplies = [page(syncedAt: serverLongAgo)]

        let changes = try await fixture.service.sync()

        #expect(!changes.clockLooksWrong)
    }

    @Test func aNoteSkippedAsDeletedIsNotBlamedOnTheClock() async throws {
        let fixture = try makeFixture()
        _ = try fixture.repo.create(content: "deleted elsewhere", key: key)
        ScriptedServerProtocol.pushHandler = { self.answer(skippedDeleted: $0.notes.map(\.id)) }
        ScriptedServerProtocol.pullReplies = [page(syncedAt: serverLongAgo)]

        let changes = try await fixture.service.sync()

        #expect(!changes.clockLooksWrong)
    }

    @Test func aPullThatGivesNoServerTimeWarnsOfNothing() async throws {
        let fixture = try makeFixture()
        _ = try fixture.repo.create(content: "no time to judge it by", key: key)
        ScriptedServerProtocol.pushHandler = { _ in self.answer(errors: ["skipped"]) }
        ScriptedServerProtocol.pullReplies = [page(syncedAt: nil)]

        let changes = try await fixture.service.sync()

        #expect(!changes.clockLooksWrong)
    }

    /// A search is all that request holds, so an error means one was skipped.
    /// Nothing says which, and sending them all again is harmless.
    @Test func aSavedSearchTheServerSkippedStaysQueuedAndWarnsAboutTheClock() async throws {
        let fixture = try makeFixture()
        let searches = SavedSearchRepository(db: fixture.db)
        let search = try searches.create(name: "Dated ahead", query: "#clock", key: key)
        ScriptedServerProtocol.pushHandler = { _ in self.answer(errors: ["search: modifiedAt is more than 24 hours ahead"]) }
        ScriptedServerProtocol.pullReplies = [page(syncedAt: serverLongAgo)]

        let changes = try await fixture.service.sync()

        #expect(changes.clockLooksWrong)
        #expect(try searches.listNeedingSync().map(\.id) == [search.id])
    }

    // MARK: - Pulling a note with a conflict waiting (web wave 2)

    /// A conflict is an unsent edit: this copy may be the only one of it.
    @Test func aPullLeavesTheLocalSideOfAConflictAlone() async throws {
        let fixture = try makeFixture()
        let record = try synced(fixture.repo)
        await fixture.service.addPendingConflictForTesting(try conflict(on: record, archived: nil, locked: nil, color: nil))
        ScriptedServerProtocol.pullReplies = [page(notes: [
            try remoteNote(id: record.id, content: "newer on the server", contentHash: "newer-hash"),
        ])]

        try await fixture.service.pull()

        #expect(try #require(try fixture.repo.getRaw(id: record.id)).content == record.content)
    }

    /// The push's refusal leaves the edit queued, so that a device that has lost the
    /// conflict finds it again instead of overwriting the edit.
    @Test func aRefusedPushStaysAnUnsentEdit() async throws {
        let fixture = try makeFixture()
        let note = try fixture.repo.create(content: "refused by the server", key: key)
        ScriptedServerProtocol.pushHandler = { request in
            let response = SyncPushResponse(accepted: [], rejected: request.notes.map { self.rejection(of: $0) })
            return .init(body: (try? JSONEncoder().encode(response)) ?? Data())
        }

        try await fixture.service.sync()

        #expect(try #require(try fixture.repo.getRaw(id: note.id)).needsSync)
    }

    /// Keep Server has to take the server as it is now. The cursor has moved past
    /// this note, so a copy passed over here would never arrive again.
    @Test func aConflictShowsTheNewestServerCopy() async throws {
        let fixture = try makeFixture()
        let record = try synced(fixture.repo)
        var edited = record
        edited.needsSync = true
        try fixture.repo.updateRaw(edited)
        await fixture.service.addPendingConflictForTesting(try conflict(on: record, archived: nil, locked: nil, color: nil))
        ScriptedServerProtocol.pullReplies = [page(notes: [
            try remoteNote(id: record.id, content: "newest on the server", contentHash: "newest-hash"),
        ])]

        try await fixture.service.pull()

        let waiting = await fixture.service.pendingConflicts
        #expect(waiting.count == 1)
        #expect(waiting.first?.serverContent == "newest on the server")
        #expect(waiting.first?.serverContentHash == "newest-hash")

        try await fixture.service.resolveConflict(noteId: record.id, strategy: .keepServer)

        let resolved = try #require(try fixture.repo.get(id: record.id, key: key))
        #expect(resolved.content == "newest on the server")
    }

    // MARK: - A side of a conflict that won't decrypt (R2-071)

    /// Text the server could send, encrypted with some other key.
    private func undecryptable() throws -> String {
        let other = SymmetricKey(data: Data(repeating: 9, count: 32))
        return try CryptoService.serializeEncryptedJSON(CryptoService.encryptText("not for this key", key: other))
    }

    private func refuseWith(
        serverContent: String, serverTags: [String] = [], serverAttachments: [AttachmentRef] = [],
        serverLanguage: String? = nil, serverChain: [String]? = ["server-hash"], ancestorContent: String? = nil
    ) {
        ScriptedServerProtocol.pushHandler = { request in
            let rejected = request.notes.map { note in
                SyncRejected(
                    id: note.id, reason: "conflict", serverModifiedAt: "2026-11-05T09:00:00Z",
                    serverContent: serverContent, serverTags: serverTags, serverVersion: 9,
                    serverAttachments: serverAttachments, serverPinned: false, serverSyntaxLanguage: serverLanguage,
                    serverContentHash: "server-hash", serverHashChain: serverChain, ancestorContent: ancestorContent
                )
            }
            return .init(body: (try? JSONEncoder().encode(SyncPushResponse(accepted: [], rejected: rejected))) ?? Data())
        }
    }

    @Test(arguments: [ConflictResolutionStrategy.keepServer, .keepBoth, .keepBothDrawings])
    func aServerCopyThatWontDecryptCantBeTaken(strategy: ConflictResolutionStrategy) async throws {
        let fixture = try makeFixture()
        let note = try fixture.repo.create(content: "the only readable copy", key: key)
        refuseWith(serverContent: try undecryptable())

        try await fixture.service.sync()

        let waiting = try #require(await fixture.service.pendingConflicts.first)
        #expect(waiting.serverUnreadable)
        await #expect(throws: ConflictResolutionError.unreadable) {
            try await fixture.service.resolveConflict(noteId: note.id, strategy: strategy)
        }

        let kept = try #require(try fixture.repo.get(id: note.id, key: key))
        #expect(kept.content == "the only readable copy")
        #expect(await fixture.service.pendingConflicts.count == 1, "the conflict stays until it can be settled")
    }

    @Test func plaintextFromTheServerIsNotTakenForANote() async throws {
        let fixture = try makeFixture()
        let note = try fixture.repo.create(content: "the only readable copy", key: key)
        refuseWith(serverContent: "plaintext chosen by the server")

        try await fixture.service.sync()

        let waiting = try #require(await fixture.service.pendingConflicts.first)
        #expect(waiting.serverUnreadable)
        #expect(waiting.serverContent.isEmpty, "never shown as if it were the server's version")
        await #expect(throws: ConflictResolutionError.unreadable) {
            try await fixture.service.resolveConflict(noteId: note.id, strategy: .keepBoth)
        }
    }

    @Test func aServerCopyThatWontDecryptCanStillBeOverruled() async throws {
        let fixture = try makeFixture()
        let note = try fixture.repo.create(content: "kept over a copy nobody can read", key: key)
        refuseWith(serverContent: try undecryptable())
        try await fixture.service.sync()

        try await fixture.service.resolveConflict(noteId: note.id, strategy: .keepLocal)

        let record = try #require(try fixture.repo.getRaw(id: note.id))
        #expect(record.needsSync)
        #expect(await fixture.service.pendingConflicts.isEmpty)
    }

    /// Keep Both copies the local side, so a local side that can't be read would
    /// become an empty note while the original is overwritten.
    @Test func aLocalCopyThatWontDecryptCantBeKeptAsWell() async throws {
        let fixture = try makeFixture()
        let note = try fixture.repo.create(content: "soon unreadable", key: key)
        var record = try #require(try fixture.repo.getRaw(id: note.id))
        record.content = try undecryptable()
        try fixture.repo.updateRaw(record)
        let serverCopy = try CryptoService.serializeEncryptedJSON(CryptoService.encryptText("the server's copy", key: key))
        refuseWith(serverContent: serverCopy)

        try await fixture.service.sync()

        let waiting = try #require(await fixture.service.pendingConflicts.first)
        #expect(waiting.localUnreadable)
        await #expect(throws: ConflictResolutionError.unreadable) {
            try await fixture.service.resolveConflict(noteId: note.id, strategy: .keepBoth)
        }
        #expect(try fixture.repo.getRaw(id: note.id)?.content == record.content)

        try await fixture.service.resolveConflict(noteId: note.id, strategy: .keepServer)
        #expect(try fixture.repo.get(id: note.id, key: key)?.content == "the server's copy")
        #expect(
            try fixture.versionRepo.getVersions(noteId: note.id).allSatisfy { $0.content != record.content },
            "a version nobody can open would stop the vault moving to another key"
        )
    }

    /// Keep Both writes two notes. Stopping between them must not leave the
    /// original overwritten with the local side nowhere.
    @Test func keepBothWritesBothNotesOrNeither() async throws {
        let fixture = try makeFixture()
        let note = try fixture.repo.create(content: "the local side", key: key)
        let attachment = try attach("a file", named: "file.txt", to: note.id, in: fixture)
        let serverCopy = try CryptoService.serializeEncryptedJSON(CryptoService.encryptText("the server's copy", key: key))
        refuseWith(serverContent: serverCopy)
        try await fixture.service.sync()
        // Fails the second of the two writes: the duplicate is a new row.
        try await fixture.db.dbPool.write { db in
            try db.execute(sql: """
                CREATE TRIGGER no_new_notes BEFORE INSERT ON notes
                WHEN NOT EXISTS (SELECT 1 FROM notes WHERE id = NEW.id)
                BEGIN SELECT RAISE(ABORT, 'no new notes'); END
            """)
        }

        await #expect(throws: (any Error).self) {
            try await fixture.service.resolveConflict(noteId: note.id, strategy: .keepBoth)
        }

        #expect(try fixture.repo.get(id: note.id, key: key)?.content == "the local side")
        #expect(try fixture.attachmentRepo.listBlobIds() == [attachment.id], "no copied file is left behind")
        #expect(await fixture.service.pendingConflicts.count == 1)
    }

    // MARK: - Keep Both after the note has changed again

    private func serverCopy(_ content: String = "the server's copy") throws -> String {
        try CryptoService.serializeEncryptedJSON(CryptoService.encryptText(content, key: key))
    }

    /// A stored attachment, as `AppState.addAttachment` would make it.
    private func attach(_ data: String, named filename: String, to noteId: String, in fixture: Fixture) throws -> AttachmentRef {
        let id = CryptoService.generateUUID()
        let blob = Data(data.utf8)
        try fixture.attachmentRepo.storeBlob(id: id, mimeType: "text/plain", size: blob.count, data: blob)
        let ref = AttachmentRef(
            id: id, filename: try AttachmentFilename.encrypted(filename, key: key),
            mimeType: "text/plain", size: blob.count, data: id
        )
        try fixture.repo.addAttachment(noteId: noteId, ref: ref, key: key)
        return ref
    }

    /// The conflict holds the note as it was when the push was refused. What was
    /// typed after that is in the note alone, and the server's copy replaces it.
    @Test func keepBothCopiesTextAndTagsChangedAfterTheConflict() async throws {
        let fixture = try makeFixture()
        var note = try fixture.repo.create(content: "as pushed", tags: ["old"], key: key)
        refuseWith(serverContent: try serverCopy())
        try await fixture.service.sync()
        note.content = "typed after the conflict"
        note.tags = ["old", "new"]
        note.color = "red"
        try fixture.repo.update(note, key: key)

        try await fixture.service.resolveConflict(noteId: note.id, strategy: .keepBoth)

        let notes = try fixture.repo.listActive(key: key)
        #expect(notes.count == 2)
        let copy = try #require(notes.first { $0.id != note.id })
        #expect(copy.content == "typed after the conflict")
        #expect(copy.tags == ["old", "new"])
        #expect(copy.color == "red")
        #expect(copy.needsSync)
        let original = try #require(notes.first { $0.id == note.id })
        #expect(original.content == "the server's copy")
        #expect(!original.needsSync)
    }

    @Test func keepBothCopiesAttachmentsChangedAfterTheConflict() async throws {
        let fixture = try makeFixture()
        var note = try fixture.repo.create(content: "as pushed", key: key)
        let removed = try attach("removed later", named: "old.txt", to: note.id, in: fixture)
        refuseWith(serverContent: try serverCopy())
        try await fixture.service.sync()
        try fixture.repo.removeAttachment(noteId: note.id, attachmentId: removed.id, key: key)
        let added = try attach("added later", named: "new.txt", to: note.id, in: fixture)
        note.content = "see ![new](attachment:\(added.id))"
        try fixture.repo.update(note, key: key)

        try await fixture.service.resolveConflict(noteId: note.id, strategy: .keepBoth)

        let copy = try #require(try fixture.repo.listActive(key: key).first { $0.id != note.id })
        #expect(copy.attachments.map(\.filename) == ["new.txt"])
        let copied = try #require(copy.attachments.first)
        #expect(copied.id != added.id)
        #expect(copy.content == "see ![new](attachment:\(copied.id))")
        #expect(try fixture.attachmentRepo.getBlob(id: copied.data) == Data("added later".utf8))
        #expect(try fixture.repo.get(id: note.id, key: key)?.attachments.isEmpty == true)
    }

    /// Binning the note doesn't outrank asking for both: the copy is a note in
    /// use, and holds what the note said when it was binned.
    @Test func keepBothCopiesANoteBinnedAfterTheConflict() async throws {
        let fixture = try makeFixture()
        var note = try fixture.repo.create(content: "as pushed", key: key)
        refuseWith(serverContent: try serverCopy())
        try await fixture.service.sync()
        note.content = "typed, then binned"
        try fixture.repo.update(note, key: key)
        try fixture.repo.softDelete(id: note.id)

        try await fixture.service.resolveConflict(noteId: note.id, strategy: .keepBoth)

        let copy = try #require(try fixture.repo.listActive(key: key).first { $0.id != note.id })
        #expect(copy.content == "typed, then binned")
        #expect(try fixture.repo.get(id: note.id, key: key)?.content == "the server's copy")
    }

    /// The copy of a locked note can be edited, as a duplicate's can.
    @Test func keepBothCopiesANoteLockedAfterTheConflict() async throws {
        let fixture = try makeFixture()
        var note = try fixture.repo.create(content: "as pushed", key: key)
        refuseWith(serverContent: try serverCopy())
        try await fixture.service.sync()
        note.content = "typed, then locked"
        try fixture.repo.update(note, key: key)
        try fixture.repo.toggleLock(id: note.id)

        try await fixture.service.resolveConflict(noteId: note.id, strategy: .keepBoth)

        let copy = try #require(try fixture.repo.listActive(key: key).first { $0.id != note.id })
        #expect(copy.content == "typed, then locked")
        #expect(!copy.locked)
    }

    /// The snapshot can be read, but it isn't what the note says now, so taking it
    /// instead would lose the rest without a word.
    @Test func keepBothStopsWhenTheNoteCanNoLongerBeRead() async throws {
        let fixture = try makeFixture()
        let note = try fixture.repo.create(content: "as pushed", key: key)
        refuseWith(serverContent: try serverCopy())
        try await fixture.service.sync()
        var record = try #require(try fixture.repo.getRaw(id: note.id))
        record.content = try undecryptable()
        try fixture.repo.updateRaw(record)

        await #expect(throws: ConflictResolutionError.unreadable) {
            try await fixture.service.resolveConflict(noteId: note.id, strategy: .keepBoth)
        }

        #expect(try fixture.repo.getRaw(id: note.id)?.content == record.content)
        #expect(await fixture.service.pendingConflicts.count == 1)
    }

    /// An edit whose save failed is only in memory. Left there, it isn't in the
    /// copy, and the next lock writes it over the server's version.
    @Test @MainActor func keepBothCopiesAnEditTheEditorCouldNotSave() async throws {
        ScriptedServerProtocol.reset()
        let state = try TestVaults.makeState()
        state.keyManager.unlockWithKeyData(Data(repeating: 7, count: 32))
        state.isLocked = false
        var note = try #require(try state.createNote(content: "as pushed"))
        let repo = try #require(state.noteRepo)
        let service = try scriptedService(for: state)
        state.syncService = service
        refuseWith(serverContent: try serverCopy())
        try await service.sync()
        note.content = "not saved yet"
        state.pendingEditorNote = note

        try await state.resolveConflict(noteId: note.id, strategy: .keepBoth)
        state.flushPendingEditorNote()

        let copy = try #require(try repo.listActive(key: key).first { $0.id != note.id })
        #expect(copy.content == "not saved yet")
        #expect(try repo.get(id: note.id, key: key)?.content == "the server's copy")
    }

    /// If it still can't be saved, nothing is resolved and the edit stays staged.
    @Test @MainActor func keepBothWaitsForAnEditThatStillCannotBeSaved() async throws {
        ScriptedServerProtocol.reset()
        let state = try TestVaults.makeState()
        state.keyManager.unlockWithKeyData(Data(repeating: 7, count: 32))
        state.isLocked = false
        var note = try #require(try state.createNote(content: "as pushed"))
        let service = try scriptedService(for: state)
        state.syncService = service
        refuseWith(serverContent: try serverCopy())
        try await service.sync()
        note.content = "not saved yet"
        state.pendingEditorNote = note
        try await state.db?.dbPool.write { db in
            try db.execute(sql: "CREATE TRIGGER no_writes BEFORE UPDATE ON notes BEGIN SELECT RAISE(ABORT, 'disk full'); END")
        }

        await #expect(throws: ConflictResolutionError.unsavedEdit) {
            try await state.resolveConflict(noteId: note.id, strategy: .keepBoth)
        }

        #expect(state.pendingEditorNote?.content == "not saved yet")
        #expect(await service.pendingConflicts.count == 1)
    }

    /// The copy is where the local side goes, so the edit goes there, whatever has
    /// become of the original since it was typed (jottery-agrr).
    @Test(arguments: NoLongerEditable.allCases)
    @MainActor func keepBothCopiesAnUnsavedEditToANoteThatCantTakeIt(now: NoLongerEditable) async throws {
        let (state, note, server) = try await stateWithAConflict()
        let repo = try #require(state.noteRepo)
        let versionRepo = try #require(state.versionRepo)
        switch now {
        case .locked: try repo.toggleLock(id: note.id)
        case .archived: try repo.archive(id: note.id)
        case .binned: try repo.softDelete(id: note.id)
        case .deletedForGood: try repo.permanentlyDelete(id: note.id)
        }
        try await state.loadNotes()
        var staged = note
        staged.content = "not saved yet"
        staged.tags = ["staged"]
        state.pendingEditorNote = staged

        try await state.resolveConflict(noteId: note.id, strategy: .keepBoth)

        #expect(state.pendingEditorNote == nil)
        #expect(state.flushPendingEditorNote(), "nothing is held either")
        state.lock()
        let copy = try #require(try repo.listActive(key: key).first { $0.id != note.id })
        #expect(copy.content == "not saved yet")
        #expect(copy.tags == ["staged"])
        #expect(!copy.locked)
        try expectServerVersion(repo.getRaw(id: note.id), content: server, returning: now == .deletedForGood)
        #expect(try onlyVersion(saying: "as pushed", of: note.id, in: versionRepo).isDeviceLocal, "what the edit replaced")
    }

    // MARK: - Keep Server leaves the local side in history

    /// The one version holding this text. Encrypted afresh or not, it's the text
    /// that must be there, once.
    private func onlyVersion(
        saying text: String, of noteId: String, in versionRepo: VersionRepository
    ) throws -> NoteVersionRecord {
        let matching = try versionRepo.getVersions(noteId: noteId).filter {
            try CryptoService.decryptText(CryptoService.parseEncryptedJSON($0.content), key: key) == text
        }
        #expect(matching.count == 1)
        return try #require(matching.first)
    }

    /// A locked note takes no edit, so what was typed is in a new one, and the note as it was.
    private func expectInNewNote(
        _ text: String, insteadOf id: String, saying old: String, in repo: NoteRepository,
        at location: SourceLocation = #_sourceLocation
    ) throws {
        let notes = try repo.listActive(key: key)
        #expect(notes.filter { $0.id == id }.map(\.content) == [old], sourceLocation: location)
        #expect(notes.filter { $0.content == text }.map(\.locked) == [false], sourceLocation: location)
    }

    /// The note is the server's version and nothing else, with nothing to push
    /// unless it's `returning` from having been deleted for good.
    private func expectServerVersion(_ record: NoteRecord?, content: String, returning: Bool = false) throws {
        let record = try #require(record)
        #expect(record.content == content)
        #expect(record.contentHash == "server-hash")
        #expect(record.parentHash == nil)
        #expect(record.hashChain == #"["server-hash"]"#)
        #expect(record.syncHash == "server-hash")
        #expect(record.version == 9)
        #expect(record.needsSync == returning)
    }

    @Test func keepServerPutsTheLocalSideInHistory() async throws {
        let fixture = try makeFixture()
        let note = try fixture.repo.create(content: "the local side", tags: ["mine"], key: key)
        let attachment = try attach("a file", named: "file.txt", to: note.id, in: fixture)
        let server = try serverCopy()
        refuseWith(serverContent: server)
        try await fixture.service.sync()

        try await fixture.service.resolveConflict(noteId: note.id, strategy: .keepServer)

        try expectServerVersion(fixture.repo.getRaw(id: note.id), content: server)
        let kept = try onlyVersion(saying: "the local side", of: note.id, in: fixture.versionRepo)
        #expect(kept.isDeviceLocal)
        #expect(kept.reason == "pre-overwrite")

        try fixture.repo.restoreVersion(kept, noteId: note.id, fetchedBlobs: [:], key: key)
        let restored = try #require(try fixture.repo.get(id: note.id, key: key))
        #expect(restored.content == "the local side")
        #expect(restored.tags == ["mine"])
        #expect(restored.attachments.map(\.id) == [attachment.id])
        #expect(restored.needsSync)
    }

    /// The conflict screen shows the note as it was when the push was refused, so
    /// what came after is what the user is least likely to know they're discarding.
    @Test func keepServerPutsWhatChangedAfterTheConflictInHistory() async throws {
        let fixture = try makeFixture()
        var note = try fixture.repo.create(content: "as pushed", tags: ["old"], key: key)
        let server = try serverCopy()
        refuseWith(serverContent: server)
        try await fixture.service.sync()
        note.content = "typed after the conflict"
        note.tags = ["old", "new"]
        try fixture.repo.update(note, key: key)
        let added = try attach("added later", named: "new.txt", to: note.id, in: fixture)
        // Another note with the same file, whose deletion looks for anything
        // still using it.
        let other = try fixture.repo.create(content: "shares the file", key: key)
        try fixture.repo.addAttachment(noteId: other.id, ref: added, key: key)

        try await fixture.service.resolveConflict(noteId: note.id, strategy: .keepServer)
        try fixture.repo.permanentlyDelete(id: other.id)

        try expectServerVersion(fixture.repo.getRaw(id: note.id), content: server)
        let kept = try onlyVersion(saying: "typed after the conflict", of: note.id, in: fixture.versionRepo)
        #expect(kept.isDeviceLocal)
        #expect(try fixture.attachmentRepo.getBlob(id: added.data) == Data("added later".utf8))
        try fixture.repo.restoreVersion(kept, noteId: note.id, fetchedBlobs: [:], key: key)
        let restored = try #require(try fixture.repo.get(id: note.id, key: key))
        #expect(restored.tags == ["old", "new"])
        #expect(restored.attachments.map(\.id) == [added.id])
    }

    @Test func theLocalSideKeptByKeepServerIsNeverPushed() async throws {
        let fixture = try makeFixture()
        let note = try fixture.repo.create(content: "the local side", key: key)
        refuseWith(serverContent: try serverCopy())
        try await fixture.service.sync()
        try await fixture.service.resolveConflict(noteId: note.id, strategy: .keepServer)
        let kept = try onlyVersion(saying: "the local side", of: note.id, in: fixture.versionRepo)
        ScriptedServerProtocol.reset()

        var edited = try #require(try fixture.repo.get(id: note.id, key: key))
        edited.content = "the next edit"
        try fixture.repo.update(edited, key: key)
        try await fixture.service.sync()

        let versions = ScriptedServerProtocol.pushRequests.flatMap(\.versions)
        #expect(versions.map(\.versionKey) == ["\(note.id):9"], "only the server's own version")
        #expect(!versions.contains { $0.content == kept.content })
    }

    @Test func keepServerAddsNothingForAStateAlreadyInHistory() async throws {
        let fixture = try makeFixture()
        let note = try fixture.repo.create(content: "the local side", key: key)
        refuseWith(serverContent: try serverCopy())
        try await fixture.service.sync()
        try fixture.versionRepo.createVersion(from: #require(try fixture.repo.getRaw(id: note.id)), reason: "pre-restore")

        try await fixture.service.resolveConflict(noteId: note.id, strategy: .keepServer)

        let kept = try onlyVersion(saying: "the local side", of: note.id, in: fixture.versionRepo)
        #expect(kept.reason == "pre-restore")
        #expect(try fixture.versionRepo.getVersions(noteId: note.id).count == 2, "that and the server's")
    }

    /// History and the server's version are written together: if the note can't be
    /// replaced, there's no version of it as if it had been.
    @Test func keepServerWritesTheVersionAndTheNoteOrNeither() async throws {
        let fixture = try makeFixture()
        let note = try fixture.repo.create(content: "the local side", key: key)
        refuseWith(serverContent: try serverCopy())
        try await fixture.service.sync()
        try await fixture.db.dbPool.write { db in
            try db.execute(sql: "CREATE TRIGGER no_writes BEFORE UPDATE ON notes BEGIN SELECT RAISE(ABORT, 'disk full'); END")
        }

        await #expect(throws: (any Error).self) {
            try await fixture.service.resolveConflict(noteId: note.id, strategy: .keepServer)
        }

        #expect(try fixture.repo.get(id: note.id, key: key)?.content == "the local side")
        #expect(try fixture.versionRepo.getVersions(noteId: note.id).isEmpty)
        #expect(await fixture.service.pendingConflicts.count == 1)
    }

    /// Neither the bin nor the lock is a reason to lose what the note said.
    @Test(arguments: [true, false])
    func keepServerKeepsANoteBinnedOrLockedAfterTheConflict(binned: Bool) async throws {
        let fixture = try makeFixture()
        var note = try fixture.repo.create(content: "as pushed", key: key)
        let server = try serverCopy()
        refuseWith(serverContent: server)
        try await fixture.service.sync()
        note.content = "typed after the conflict"
        try fixture.repo.update(note, key: key)
        if binned {
            try fixture.repo.softDelete(id: note.id)
        } else {
            try fixture.repo.toggleLock(id: note.id)
        }

        try await fixture.service.resolveConflict(noteId: note.id, strategy: .keepServer)

        try expectServerVersion(fixture.repo.getRaw(id: note.id), content: server)
        _ = try onlyVersion(saying: "typed after the conflict", of: note.id, in: fixture.versionRepo)
    }

    /// Its history went with it, so the conflict's snapshot is all there is.
    @Test func keepServerKeepsTheSnapshotOfANoteDeletedForGood() async throws {
        let fixture = try makeFixture()
        let note = try fixture.repo.create(content: "as pushed", tags: ["mine"], key: key)
        let server = try serverCopy()
        refuseWith(serverContent: server)
        try await fixture.service.sync()
        try fixture.repo.permanentlyDelete(id: note.id)

        try await fixture.service.resolveConflict(noteId: note.id, strategy: .keepServer)

        try expectServerVersion(fixture.repo.getRaw(id: note.id), content: server, returning: true)
        let kept = try onlyVersion(saying: "as pushed", of: note.id, in: fixture.versionRepo)
        #expect(kept.isDeviceLocal)
    }

    /// As for Keep Both: the snapshot can be read, but isn't what the note says now.
    @Test func keepServerStopsWhenTheNoteCanNoLongerBeRead() async throws {
        let fixture = try makeFixture()
        let note = try fixture.repo.create(content: "as pushed", key: key)
        refuseWith(serverContent: try serverCopy())
        try await fixture.service.sync()
        var record = try #require(try fixture.repo.getRaw(id: note.id))
        record.content = try undecryptable()
        try fixture.repo.updateRaw(record)

        await #expect(throws: ConflictResolutionError.unreadable) {
            try await fixture.service.resolveConflict(noteId: note.id, strategy: .keepServer)
        }

        #expect(try fixture.repo.getRaw(id: note.id)?.content == record.content)
        #expect(await fixture.service.pendingConflicts.count == 1)
    }

    @Test @MainActor func keepServerKeepsAnEditTheEditorCouldNotSave() async throws {
        let (state, note, server) = try await stateWithAConflict()
        var staged = note
        staged.content = "not saved yet"
        state.pendingEditorNote = staged

        try await state.resolveConflict(noteId: note.id, strategy: .keepServer)
        state.flushPendingEditorNote()
        let repo = try #require(state.noteRepo)
        let versionRepo = try #require(state.versionRepo)
        state.lock()

        try expectServerVersion(repo.getRaw(id: note.id), content: server)
        #expect(try onlyVersion(saying: "not saved yet", of: note.id, in: versionRepo).isDeviceLocal)
    }

    @Test @MainActor func keepServerWaitsForAnEditThatStillCannotBeSaved() async throws {
        let (state, note, _) = try await stateWithAConflict()
        var staged = note
        staged.content = "not saved yet"
        state.pendingEditorNote = staged
        try await state.db?.dbPool.write { db in
            try db.execute(sql: "CREATE TRIGGER no_writes BEFORE UPDATE ON notes BEGIN SELECT RAISE(ABORT, 'disk full'); END")
        }

        await #expect(throws: ConflictResolutionError.unsavedEdit) {
            try await state.resolveConflict(noteId: note.id, strategy: .keepServer)
        }

        #expect(state.pendingEditorNote?.content == "not saved yet")
        #expect(await state.syncService?.pendingConflicts.count == 1)
    }

    enum NoLongerEditable: CaseIterable { case locked, archived, binned, deletedForGood }

    /// The edit can't go on the note any more, but it's still the user's text.
    @Test(arguments: NoLongerEditable.allCases)
    @MainActor func keepServerKeepsAnUnsavedEditToANoteThatCantTakeIt(now: NoLongerEditable) async throws {
        let (state, note, server) = try await stateWithAConflict()
        let repo = try #require(state.noteRepo)
        let versionRepo = try #require(state.versionRepo)
        switch now {
        case .locked: try repo.toggleLock(id: note.id)
        case .archived: try repo.archive(id: note.id)
        case .binned: try repo.softDelete(id: note.id)
        case .deletedForGood: try repo.permanentlyDelete(id: note.id)
        }
        try await state.loadNotes()
        var staged = note
        staged.content = "not saved yet"
        staged.tags = ["staged"]
        state.pendingEditorNote = staged

        try await state.resolveConflict(noteId: note.id, strategy: .keepServer)

        #expect(state.pendingEditorNote == nil)
        state.lock()
        try expectServerVersion(repo.getRaw(id: note.id), content: server, returning: now == .deletedForGood)
        _ = try onlyVersion(saying: "as pushed", of: note.id, in: versionRepo)
        let kept = try onlyVersion(saying: "not saved yet", of: note.id, in: versionRepo)
        #expect(kept.isDeviceLocal)
        try repo.restoreVersion(kept, noteId: note.id, fetchedBlobs: [:], key: key)
        #expect(try repo.get(id: note.id, key: key)?.tags == ["staged"])
    }

    /// The list can show a conflict that's no longer stored, which a new service
    /// has then never heard of.
    @Test(arguments: [false, true], ConflictResolutionStrategy.everyOne)
    @MainActor func aConflictTheServiceDoesntHoldChangesNothing(
        locked: Bool, strategy: ConflictResolutionStrategy
    ) async throws {
        let (state, note, _) = try await stateWithAConflict()
        let repo = try #require(state.noteRepo)
        let versionRepo = try #require(state.versionRepo)
        state.pendingConflicts = try #require(await state.syncService?.pendingConflicts)
        try TestVaults.execute(state, "DELETE FROM note_sync_metadata", [])
        state.syncService = try scriptedService(for: state)
        if locked {
            try repo.toggleLock(id: note.id)
            try await state.loadNotes()
        }
        var staged = note
        staged.content = "not saved yet"
        state.pendingEditorNote = staged
        let before = try #require(try repo.getRaw(id: note.id))
        ScriptedServerProtocol.reset()

        try await state.resolveConflict(noteId: note.id, strategy: strategy)

        let after = try #require(try repo.getRaw(id: note.id))
        #expect(after.content == before.content)
        #expect(after.modifiedAt == before.modifiedAt)
        #expect(try repo.listActive(key: key).count == 1)
        #expect(try versionRepo.getVersions(noteId: note.id).isEmpty)
        #expect(state.pendingEditorNote?.content == "not saved yet")
        #expect(state.pendingConflicts.isEmpty)

        #expect(state.flushPendingEditorNote())
        if locked {
            try expectInNewNote("not saved yet", insteadOf: note.id, saying: "as pushed", in: repo)
        } else {
            #expect(try repo.get(id: note.id, key: key)?.content == "not saved yet")
        }
    }

    /// The lock saves whatever is still staged, so nothing may be by then.
    @Test @MainActor func lockingWhileKeepServerResolvesDoesntUndoIt() async throws {
        let (state, note, server) = try await stateWithAConflict()
        let repo = try #require(state.noteRepo)
        let versionRepo = try #require(state.versionRepo)
        state.pendingConflicts = try #require(await state.syncService?.pendingConflicts)
        try repo.toggleLock(id: note.id)
        try await state.loadNotes()
        var staged = note
        staged.content = "not saved yet"
        state.pendingEditorNote = staged
        // Queued on the main thread as the resolution commits, so it runs ahead of
        // what `resolveConflict` does once the service has answered.
        try await state.db?.dbPool.writeWithoutTransaction { db in
            db.afterNextTransaction { _ in
                DispatchQueue.main.async { MainActor.assumeIsolated { state.lock() } }
            }
        }

        try await state.resolveConflict(noteId: note.id, strategy: .keepServer)

        #expect(state.isLocked)
        try expectServerVersion(repo.getRaw(id: note.id), content: server)
        _ = try onlyVersion(saying: "not saved yet", of: note.id, in: versionRepo)
        #expect(state.pendingEditorNote == nil)
        #expect(state.pendingConflicts.isEmpty, "nothing decrypted comes back after the lock")
    }

    @Test @MainActor func anEditHandedToAFailedKeepServerIsStillSavedLater() async throws {
        let (state, note, _) = try await stateWithAConflict()
        let repo = try #require(state.noteRepo)
        try repo.toggleLock(id: note.id)
        try await state.loadNotes()
        var staged = note
        staged.content = "not saved yet"
        state.pendingEditorNote = staged
        try await state.db?.dbPool.write { db in
            try db.execute(sql: "CREATE TRIGGER no_writes BEFORE UPDATE ON notes BEGIN SELECT RAISE(ABORT, 'disk full'); END")
        }

        await #expect(throws: (any Error).self) {
            try await state.resolveConflict(noteId: note.id, strategy: .keepServer)
        }
        #expect(await state.syncService?.pendingConflicts.count == 1)
        // Typing in another note afterwards takes the one place for a staged edit.
        var other = try #require(try state.createNote(content: "another note"))
        other.content = "typed in another note"
        state.pendingEditorNote = other
        try allowNoteUpdates(in: state)
        state.lock()

        try expectInNewNote("not saved yet", insteadOf: note.id, saying: "as pushed", in: repo)
        #expect(try repo.get(id: other.id, key: key)?.content == "typed in another note")
    }

    /// The service that could resolve them has gone.
    @Test @MainActor func endingSyncForgetsItsConflicts() async throws {
        let (state, _, _) = try await stateWithAConflict()
        state.pendingConflicts = try #require(await state.syncService?.pendingConflicts)
        #expect(!state.pendingConflicts.isEmpty)

        state.teardownSync()

        #expect(state.pendingConflicts.isEmpty)
    }

    // MARK: - Keep Mine leaves the server's side in history

    /// An attachment as another device would have made it: this one has the
    /// reference and not the file.
    private func attachmentElsewhere(_ data: String, named filename: String) throws -> (ref: AttachmentRef, blob: Data) {
        try AttachmentRepository.seal(Data(data.utf8), filename: filename, mimeType: "text/plain", key: key)
    }

    /// `record` is `before`, set to go up over the server's version 9.
    private func expectLocalVersion(_ record: NoteRecord?, as before: NoteRecord) throws {
        let record = try #require(record)
        #expect(record.content == before.content)
        #expect(record.tags == before.tags)
        #expect(record.attachments == before.attachments)
        #expect(!Date.isLater(before.modifiedAt, than: record.modifiedAt), "dated when it was chosen")
        #expect(record.pinned == before.pinned)
        #expect(record.contentHash == before.contentHash)
        #expect(record.parentHash == "server-hash")
        #expect(record.syncHash == "server-hash")
        #expect(record.version == 10)
        #expect(record.needsSync)
        let localHash = try #require(before.contentHash)
        let earlier = try JSONDecoder().decode([String].self, from: Data(#require(before.hashChain).utf8))
        let chain = try JSONDecoder().decode([String].self, from: Data(#require(record.hashChain).utf8))
        #expect(chain == [localHash, "server-hash"] + earlier.filter { $0 != localHash })
    }

    private func acceptAsVersion(_ version: Int) {
        ScriptedServerProtocol.reset()
        ScriptedServerProtocol.pushHandler = { request in
            let accepted = request.notes.map { SyncAccepted(id: $0.id, serverVersion: version, syncedAt: nil) }
            return .init(body: (try? JSONEncoder().encode(SyncPushResponse(accepted: accepted, rejected: []))) ?? Data())
        }
    }

    @Test func keepMinePutsTheServersSideInHistory() async throws {
        let fixture = try makeFixture()
        let note = try fixture.repo.create(content: "the local side", tags: ["mine"], key: key)
        let mine = try attach("a file", named: "mine.txt", to: note.id, in: fixture)
        let theirs = try attachmentElsewhere("another", named: "theirs.txt").ref
        let server = try serverCopy()
        refuseWith(
            serverContent: server, serverTags: [try CryptoService.encryptTagForSync("theirs", key: key)],
            serverAttachments: [theirs]
        )
        try await fixture.service.sync()
        let before = try #require(try fixture.repo.getRaw(id: note.id))

        try await fixture.service.resolveConflict(noteId: note.id, strategy: .keepLocal)

        try expectLocalVersion(fixture.repo.getRaw(id: note.id), as: before)
        let kept = try onlyVersion(saying: "the server's copy", of: note.id, in: fixture.versionRepo)
        #expect(kept.versionKey == "\(note.id):9", "the server has this state, under this number")
        #expect(kept.version == 9)
        #expect(kept.content == server)
        #expect(kept.contentHash == "server-hash")
        #expect(kept.createdAt == "2026-11-05T09:00:00Z", "when the server's side was written, not the local one")
        #expect(kept.reason == "pre-overwrite")

        try fixture.repo.restoreVersion(kept, noteId: note.id, fetchedBlobs: [:], key: key)
        let restored = try #require(try fixture.repo.get(id: note.id, key: key))
        #expect(restored.content == "the server's copy")
        #expect(restored.tags == ["theirs"])
        #expect(restored.attachments.map(\.id) == [theirs.id])
        #expect(mine.id != theirs.id)
    }

    /// The server keeps no version of a note it overwrites, so it goes up with
    /// the push that does it, for the other devices to have too.
    @Test func theServersSideKeptByKeepMineGoesUpWithTheNote() async throws {
        let fixture = try makeFixture()
        let note = try fixture.repo.create(content: "the local side", key: key)
        let theirs = try attachmentElsewhere("another", named: "theirs.txt").ref
        let server = try serverCopy()
        refuseWith(serverContent: server, serverAttachments: [theirs])
        try await fixture.service.sync()
        try await fixture.service.resolveConflict(noteId: note.id, strategy: .keepLocal)
        acceptAsVersion(10)

        try await fixture.service.sync()

        let push = try #require(ScriptedServerProtocol.pushRequests.first)
        #expect(push.notes.map(\.id) == [note.id])
        #expect(push.versions.map(\.versionKey) == ["\(note.id):9"])
        let sent = try #require(push.versions.first)
        #expect(sent.content == server)
        #expect(sent.contentHash == "server-hash")
        #expect(sent.attachments.map(\.id) == [theirs.id], "or the server would let the file go")
        #expect(try fixture.repo.getRaw(id: note.id)?.needsSync == false)
        #expect(try fixture.versionRepo.getVersions(noteId: note.id).map(\.versionKey).sorted()
            == ["\(note.id):10", "\(note.id):9"])
    }

    /// Clients number their versions apart, so 9 can be something else here. That
    /// one stays, and the server's side is this device's alone.
    @Test func keepMineNeverReplacesAnotherVersionWithTheServersNumber() async throws {
        let fixture = try makeFixture()
        let note = try fixture.repo.create(content: "the local side", key: key)
        refuseWith(serverContent: try serverCopy())
        try await fixture.service.sync()
        var other = try #require(try fixture.repo.getRaw(id: note.id))
        other.content = try serverCopy("something else")
        other.contentHash = "other-hash"
        other.version = 9
        other.needsSync = false
        try fixture.versionRepo.createVersion(from: other, reason: "manual-sync")

        try await fixture.service.resolveConflict(noteId: note.id, strategy: .keepLocal)

        let held = try onlyVersion(saying: "something else", of: note.id, in: fixture.versionRepo)
        #expect(held.versionKey == "\(note.id):9")
        #expect(held.contentHash == "other-hash")
        #expect(try onlyVersion(saying: "the server's copy", of: note.id, in: fixture.versionRepo).isDeviceLocal)
        acceptAsVersion(10)
        try await fixture.service.sync()
        let sent = ScriptedServerProtocol.pushRequests.flatMap(\.versions)
        #expect(sent.map(\.contentHash) == ["other-hash"])
    }

    /// A pulled note comes with the number of the state it was made from, which
    /// this device has as that state.
    @Test func keepMineAfterAPulledConflictKeepsTheSharedVersionToo() async throws {
        let fixture = try makeFixture()
        let created = try fixture.repo.create(content: "what both started from", key: key)
        try fixture.repo.markSynced(id: created.id, syncedAt: Date().iso8601, serverVersion: 1)
        let base = try #require(try fixture.repo.getRaw(id: created.id))
        try fixture.versionRepo.createVersion(from: base, reason: "sync")
        var note = try #require(try fixture.repo.get(id: base.id, key: key))
        note.content = "the local side"
        try fixture.repo.update(note, key: key)
        let baseHash = try #require(base.contentHash)
        ScriptedServerProtocol.pullReplies = [page(notes: [try remoteNote(
            id: base.id, content: "the server's copy", contentHash: "server-hash",
            parentHash: baseHash, hashChain: ["server-hash", baseHash]
        )])]
        try await fixture.service.pull()
        #expect(await fixture.service.pendingConflicts.first?.serverVersion == base.version)

        try await fixture.service.resolveConflict(noteId: base.id, strategy: .keepLocal)

        #expect(try fixture.repo.get(id: base.id, key: key)?.content == "the local side")
        #expect(try !onlyVersion(saying: "what both started from", of: base.id, in: fixture.versionRepo).isDeviceLocal)
        #expect(try onlyVersion(saying: "the server's copy", of: base.id, in: fixture.versionRepo).isDeviceLocal)
    }

    @Test func keepMineAddsNothingForAServerStateAlreadyInHistory() async throws {
        let fixture = try makeFixture()
        let note = try fixture.repo.create(content: "the local side", key: key)
        let server = try serverCopy()
        refuseWith(serverContent: server)
        try await fixture.service.sync()
        var held = try #require(try fixture.repo.getRaw(id: note.id))
        held.content = server
        held.contentHash = "server-hash"
        held.version = 9
        held.needsSync = false
        try fixture.versionRepo.createVersion(from: held, reason: "sync")

        try await fixture.service.resolveConflict(noteId: note.id, strategy: .keepLocal)

        let kept = try onlyVersion(saying: "the server's copy", of: note.id, in: fixture.versionRepo)
        #expect(kept.reason == "sync")
        #expect(try fixture.versionRepo.getVersions(noteId: note.id).count == 1)
    }

    /// A file this device lacks is no reason to stop, nor to fetch it: that's for
    /// when the version is restored.
    @Test @MainActor func keepMineLeavesTheServersFileToBeFetchedOnRestore() async throws {
        let theirs = try attachmentElsewhere("another", named: "theirs.txt")
        let (state, note, _) = try await stateWithAConflict(serverAttachments: [theirs.ref])
        let versionRepo = try #require(state.versionRepo)
        let attachmentRepo = try #require(state.attachmentRepo)
        acceptAsVersion(10)
        ScriptedServerProtocol.attachments[theirs.ref.id] = SyncAttachment(
            id: theirs.ref.id, data: theirs.blob.base64EncodedString()
        )

        try await state.resolveConflict(noteId: note.id, strategy: .keepLocal)

        #expect(ScriptedServerProtocol.attachmentRequests.isEmpty)
        let kept = try onlyVersion(saying: "the server's copy", of: note.id, in: versionRepo)
        state.syncClient = scriptedClient()
        try await state.restoreVersion(noteId: note.id, version: kept)
        #expect(ScriptedServerProtocol.attachmentRequests == [theirs.ref.id])
        #expect(try attachmentRepo.getBlob(id: theirs.ref.data) == theirs.blob)
        #expect(state.displayedNote(id: note.id)?.attachments.map(\.id) == [theirs.ref.id])
    }

    @Test(arguments: [true, false])
    func keepMineKeepsWhatChangedAfterTheConflict(typed: Bool) async throws {
        let fixture = try makeFixture()
        var note = try fixture.repo.create(content: "as pushed", tags: ["old"], key: key)
        refuseWith(serverContent: try serverCopy())
        try await fixture.service.sync()
        if typed {
            note.content = "typed after the conflict"
            try fixture.repo.update(note, key: key)
            _ = try attach("added later", named: "new.txt", to: note.id, in: fixture)
        } else {
            try fixture.repo.togglePin(id: note.id)
        }
        let before = try #require(try fixture.repo.getRaw(id: note.id))

        try await fixture.service.resolveConflict(noteId: note.id, strategy: .keepLocal)

        try expectLocalVersion(fixture.repo.getRaw(id: note.id), as: before)
        _ = try onlyVersion(saying: "the server's copy", of: note.id, in: fixture.versionRepo)
        acceptAsVersion(10)
        try await fixture.service.sync()
        let sent = try #require(ScriptedServerProtocol.pushRequests.first?.notes.first)
        #expect(sent.content == before.content)
        #expect(sent.pinned == !typed)
        #expect(sent.attachments.count == (typed ? 1 : 0))
    }

    @Test func keepMineWritesTheVersionAndTheNoteOrNeither() async throws {
        let fixture = try makeFixture()
        let note = try fixture.repo.create(content: "the local side", key: key)
        refuseWith(serverContent: try serverCopy())
        try await fixture.service.sync()
        try await fixture.db.dbPool.write { db in
            try db.execute(sql: "CREATE TRIGGER no_history BEFORE INSERT ON note_versions BEGIN SELECT RAISE(ABORT, 'disk full'); END")
        }

        await #expect(throws: (any Error).self) {
            try await fixture.service.resolveConflict(noteId: note.id, strategy: .keepLocal)
        }

        #expect(try fixture.repo.getRaw(id: note.id)?.parentHash != "server-hash", "nothing's set to overwrite the server's copy")
        #expect(await fixture.service.pendingConflicts.count == 1)
    }

    /// A version nobody can open would stop the vault moving to another key.
    @Test func keepMineKeepsNoVersionOfAServerCopyThatWontDecrypt() async throws {
        let fixture = try makeFixture()
        let note = try fixture.repo.create(content: "the local side", key: key)
        refuseWith(serverContent: try undecryptable())
        try await fixture.service.sync()
        let before = try #require(try fixture.repo.getRaw(id: note.id))

        try await fixture.service.resolveConflict(noteId: note.id, strategy: .keepLocal)

        try expectLocalVersion(fixture.repo.getRaw(id: note.id), as: before)
        #expect(try fixture.versionRepo.getVersions(noteId: note.id).isEmpty)
    }

    /// What's staged is the user's own side, so it's what goes up.
    @Test @MainActor func keepMinePushesAnEditTheEditorCouldNotSave() async throws {
        let (state, note, _) = try await stateWithAConflict()
        let repo = try #require(state.noteRepo)
        try await state.loadNotes()
        var staged = note
        staged.content = "not saved yet"
        state.pendingEditorNote = staged
        acceptAsVersion(10)

        try await state.resolveConflict(noteId: note.id, strategy: .keepLocal)

        #expect(state.pendingEditorNote == nil)
        #expect(try repo.get(id: note.id, key: key)?.content == "not saved yet")
        try await state.syncService?.sync()
        let sent = try #require(ScriptedServerProtocol.pushRequests.first?.notes.first)
        #expect(try CryptoService.decryptText(CryptoService.parseEncryptedJSON(sent.content), key: key) == "not saved yet")
        #expect(sent.parentHash == "server-hash")
    }

    @Test @MainActor func keepMineWaitsForAnEditThatStillCannotBeSaved() async throws {
        let (state, note, _) = try await stateWithAConflict()
        var staged = note
        staged.content = "not saved yet"
        state.pendingEditorNote = staged
        try await failNoteUpdates(in: state)

        await #expect(throws: ConflictResolutionError.unsavedEdit) {
            try await state.resolveConflict(noteId: note.id, strategy: .keepLocal)
        }

        #expect(state.pendingEditorNote?.content == "not saved yet")
        #expect(await state.syncService?.pendingConflicts.count == 1)
    }

    @Test(arguments: NoLongerEditable.allCases)
    @MainActor func keepMineTakesAnUnsavedEditToANoteTheEditorCantSave(now: NoLongerEditable) async throws {
        let (state, note, _) = try await stateWithAConflict()
        let repo = try #require(state.noteRepo)
        let versionRepo = try #require(state.versionRepo)
        switch now {
        case .locked: try repo.toggleLock(id: note.id)
        case .archived: try repo.archive(id: note.id)
        case .binned: try repo.softDelete(id: note.id)
        case .deletedForGood: try repo.permanentlyDelete(id: note.id)
        }
        try await state.loadNotes()
        var staged = note
        staged.content = "not saved yet"
        staged.tags = ["staged"]
        state.pendingEditorNote = staged

        try await state.resolveConflict(noteId: note.id, strategy: .keepLocal)

        #expect(state.pendingEditorNote == nil)
        state.lock()
        let kept = try #require(try repo.get(id: note.id, key: key))
        #expect(kept.content == "not saved yet")
        #expect(kept.tags == ["staged"])
        #expect(kept.locked == (now == .locked))
        #expect(kept.archived == (now == .archived))
        #expect(kept.deleted == (now == .binned))
        let record = try #require(try repo.getRaw(id: note.id))
        #expect(record.needsSync)
        #expect(record.parentHash == "server-hash")
        #expect(record.version == 10)
        let chain = try JSONDecoder().decode([String].self, from: Data(#require(record.hashChain).utf8))
        #expect(chain.first == record.contentHash)
        #expect(chain.dropFirst().first == "server-hash")
        _ = try onlyVersion(saying: "the server's copy", of: note.id, in: versionRepo)
        #expect(try onlyVersion(saying: "as pushed", of: note.id, in: versionRepo).isDeviceLocal, "what the edit replaced")
    }

    /// As for Keep Server and Keep Both: the snapshot can be read, but the note
    /// can't, and it would go up over a copy that can.
    @Test func keepMineStopsWhenTheNoteCanNoLongerBeRead() async throws {
        let fixture = try makeFixture()
        let note = try fixture.repo.create(content: "as pushed", key: key)
        refuseWith(serverContent: try serverCopy())
        try await fixture.service.sync()
        var record = try #require(try fixture.repo.getRaw(id: note.id))
        record.content = try undecryptable()
        try fixture.repo.updateRaw(record)

        await #expect(throws: ConflictResolutionError.unreadable) {
            try await fixture.service.resolveConflict(noteId: note.id, strategy: .keepLocal)
        }

        let after = try #require(try fixture.repo.getRaw(id: note.id))
        #expect(after.content == record.content)
        #expect(after.parentHash == record.parentHash)
        #expect(try fixture.versionRepo.getVersions(noteId: note.id).isEmpty)
        #expect(await fixture.service.pendingConflicts.count == 1)
    }

    // MARK: - A note deleted for good after the conflict was found (jottery-5q0x)

    /// What a real server does with the note `id`, by "How a note is accepted" and
    /// "An edit beats an older deletion" in docs/sync-protocol.md.
    private final class ServerNote: @unchecked Sendable {
        let id: String
        var note: SyncNote?
        var tombstone: String?
        /// Each time the note or its deletion is sent, in order.
        var log: [String] = []
        /// An older server doesn't say which notes it skipped.
        var reportsSkipped = true

        init(_ note: SyncNote) {
            id = note.id
            self.note = note
        }

        func answer(_ request: SyncPushRequest) -> ScriptedServerProtocol.Reply {
            var accepted = request.notes.filter { $0.id != id }
            var rejected: [SyncRejected] = []
            var skipped: [String] = []
            for pushed in request.notes where pushed.id == id {
                log.append("note")
                if let deletedAt = tombstone, !Date.isLater(pushed.modifiedAt, than: deletedAt) {
                    skipped.append(id)
                    continue
                }
                if let held = note {
                    let builds = if let hash = held.contentHash, pushed.contentHash != nil, pushed.parentHash != nil {
                        [pushed.parentHash, pushed.contentHash].contains(hash) || pushed.hashChain?.contains(hash) == true
                    } else {
                        !Date.isLater(held.modifiedAt, than: pushed.modifiedAt)
                    }
                    guard builds else {
                        rejected.append(SyncRejected(
                            id: id, reason: "conflict", serverModifiedAt: held.modifiedAt,
                            serverContent: held.content, serverTags: held.tags, serverVersion: held.version,
                            serverAttachments: [], serverPinned: false,
                            serverDeleted: held.deleted, serverDeletedAt: held.deletedAt,
                            serverContentHash: held.contentHash, serverHashChain: held.hashChain
                        ))
                        continue
                    }
                }
                tombstone = nil
                note = pushed
                accepted.append(pushed)
            }
            for deletion in request.deletions ?? [] where deletion.id == id {
                log.append("deletion")
                guard let held = note, !Date.isLater(held.modifiedAt, than: deletion.deletedAt) else { continue }
                note = nil
                tombstone = deletion.deletedAt
            }
            var response = SyncPushResponse(
                accepted: accepted.map { SyncAccepted(id: $0.id, serverVersion: $0.version, syncedAt: nil) },
                rejected: rejected
            )
            response.skippedDeleted = reportsSkipped ? skipped : nil
            return .init(body: (try? JSONEncoder().encode(response)) ?? Data())
        }
    }

    /// Whether the deletion was still queued when the user chose, or the server
    /// had already carried it out.
    enum DeletionState: CaseIterable { case queued, sent }

    /// The choice comes after the deletion, and all three are to keep the note.
    @Test(arguments: ConflictResolutionStrategy.everyOne, DeletionState.allCases)
    func resolvingAConflictKeepsANoteDeletedForGood(
        strategy: ConflictResolutionStrategy, deletion: DeletionState
    ) async throws {
        let fixture = try makeFixture()
        var record = try #require(try fixture.repo.getRaw(id: fixture.repo.create(content: "mine", key: key).id))
        record.modifiedAt = "2026-11-05T08:00:00Z"
        try fixture.repo.updateRaw(record)
        let server = ServerNote(try remoteNote(
            id: record.id, content: "theirs", contentHash: "server-hash", hashChain: ["server-hash"]
        ))
        ScriptedServerProtocol.pushHandler = { server.answer($0) }
        try await fixture.service.sync()
        #expect(await fixture.service.pendingConflicts.count == 1)
        try fixture.repo.permanentlyDelete(id: record.id, deletedAt: "2026-11-05T10:00:00Z")
        if deletion == .sent {
            try await fixture.service.sync()
            #expect(server.note == nil)
        }
        server.log = []

        try await fixture.service.resolveConflict(noteId: record.id, strategy: strategy)
        try await fixture.service.sync()
        try await fixture.service.sync()

        try await expectKept(on: server, in: fixture, saying: strategy.keepsLocalText ? "mine" : "theirs")
    }

    /// The note is in use here and on the server, saying `expected`, after going
    /// up once.
    private func expectKept(on server: ServerNote, in fixture: Fixture, saying expected: String) async throws {
        #expect(server.log == ["note"], "once, and no deletion after it")
        let kept = try #require(try fixture.repo.getRaw(id: server.id))
        #expect(!kept.deleted)
        #expect(!kept.needsSync)
        #expect(try fixture.repo.decrypt(kept, key: key).content == expected)
        #expect(await fixture.service.pendingConflicts.isEmpty)
        let queued = try await fixture.db.dbPool.read { try Int.fetchOne($0, sql: "SELECT COUNT(*) FROM note_deletions") }
        #expect(queued == 0)
        let sent = try #require(server.note)
        #expect(!sent.deleted)
        #expect(sent.contentHash != nil)
        #expect(try CryptoService.decryptText(CryptoService.parseEncryptedJSON(sent.content), key: key) == expected)
    }

    // MARK: - A note another device deleted for good while its conflict waited (jottery-kdtc)

    private static let deletedElsewhereAt = "2026-11-05T10:00:00Z"

    /// How this device hears of the deletion before the user chooses, if it does.
    enum DeletionNews: CaseIterable { case push, pull, none }

    /// A conflict between "mine" and "theirs", then the note deleted for good by
    /// another device, at a time later than either side.
    private func conflictThenDeletedElsewhere(
        news: DeletionNews, contentHash: String? = "server-hash", binned: Bool = false
    ) async throws -> (Fixture, ServerNote) {
        let fixture = try makeFixture()
        var record = try #require(try fixture.repo.getRaw(id: fixture.repo.create(content: "mine", key: key).id))
        record.modifiedAt = "2026-11-05T08:00:00Z"
        try fixture.repo.updateRaw(record)
        let server = ServerNote(try remoteNote(
            id: record.id, content: "theirs", contentHash: contentHash, hashChain: contentHash.map { [$0] },
            deleted: binned, deletedAt: binned ? "2026-11-05T09:00:00Z" : nil
        ))
        ScriptedServerProtocol.pushHandler = { server.answer($0) }
        try await fixture.service.sync()
        #expect(await fixture.service.pendingConflicts.count == 1)

        server.note = nil
        server.tombstone = Self.deletedElsewhereAt
        if news != .none {
            server.reportsSkipped = news == .push
            if news == .pull { ScriptedServerProtocol.pullReplies = [deletionPage(server.id)] }
            try await fixture.service.sync()
            #expect(await fixture.service.pendingConflicts.count == 1, "still the user's to decide")
            #expect(try fixture.repo.getRaw(id: record.id)?.deleted == false)
        }
        server.log = []
        return (fixture, server)
    }

    private func deletionPage(_ id: String) -> ScriptedServerProtocol.Reply {
        page(deletions: [SyncDeletion(id: id, deletedAt: Self.deletedElsewhereAt)])
    }

    /// The conflict screen shows both sides and doesn't mention the deletion, so
    /// every choice is to keep a note.
    @Test(arguments: ConflictResolutionStrategy.everyOne, [DeletionNews.push, .pull])
    func resolvingAConflictKeepsANoteAnotherDeviceDeleted(
        strategy: ConflictResolutionStrategy, news: DeletionNews
    ) async throws {
        let (fixture, server) = try await conflictThenDeletedElsewhere(news: news)

        try await fixture.service.resolveConflict(noteId: server.id, strategy: strategy)
        try await fixture.service.sync()
        try await fixture.service.sync()

        try await expectKept(on: server, in: fixture, saying: strategy.keepsLocalText ? "mine" : "theirs")
        #expect(Date.isLater(try #require(server.note).modifiedAt, than: Self.deletedElsewhereAt))
        let copies = try fixture.repo.listActive(key: key).filter { $0.id != server.id }
        #expect(copies.map(\.content) == (strategy == .keepBoth ? ["mine"] : []))
    }

    /// The deletion is only heard of after the app was closed and opened again.
    @Test(arguments: [DeletionNews.push, .pull])
    func aNoteWithAWaitingConflictOutlivesARelaunchAndADeletionElsewhere(news: DeletionNews) async throws {
        let (fixture, server) = try await conflictThenDeletedElsewhere(news: .none)
        server.reportsSkipped = news == .push
        if news == .pull { ScriptedServerProtocol.pullReplies = [deletionPage(server.id)] }
        let relaunched = SyncService(
            syncClient: scriptedClient(), noteRepo: fixture.repo, syncRepo: fixture.syncRepo,
            versionRepo: fixture.versionRepo, attachmentRepo: fixture.attachmentRepo,
            savedSearchRepo: SavedSearchRepository(db: fixture.db), key: key
        )

        try await relaunched.sync()
        try await relaunched.sync()

        let kept = try #require(try fixture.repo.getRaw(id: server.id))
        #expect(!kept.deleted)
        #expect(try fixture.repo.decrypt(kept, key: key).content == "mine")
        #expect(await relaunched.pendingConflicts.map(\.id) == [server.id], "still the user's to decide")

        try await relaunched.resolveConflict(noteId: server.id, strategy: .keepLocal)
        try await relaunched.sync()

        #expect(server.note?.contentHash == kept.contentHash, "and the other devices get it back")
    }

    /// With the server's copy gone, it takes an edit later than the deletion without
    /// asking. The user hadn't chosen yet, so what the conflict held stays in history.
    @Test func theServersTextStaysInHistoryWhenADeletionSettlesItsConflict() async throws {
        let (fixture, server) = try await conflictThenDeletedElsewhere(news: .none)
        server.tombstone = "2026-11-05T07:00:00Z"

        try await fixture.service.sync()
        let accepted = try #require(server.note)
        ScriptedServerProtocol.pullReplies = [page(notes: [accepted])]
        try await fixture.service.sync()

        #expect(await fixture.service.pendingConflicts.isEmpty, "both sides would say the same")
        #expect(try fixture.repo.get(id: server.id, key: key)?.content == "mine")
        let history = try fixture.versionRepo.getVersions(noteId: server.id).map {
            try CryptoService.decryptText(CryptoService.parseEncryptedJSON($0.content), key: key)
        }
        #expect(history.contains("theirs"))
    }

    /// Keep Mine always sends the note, so it needn't have heard.
    @Test func keepMineOutlivesADeletionThisDeviceHasNotHeardOf() async throws {
        let (fixture, server) = try await conflictThenDeletedElsewhere(news: .none)
        let hash = try fixture.repo.getRaw(id: server.id)?.contentHash

        try await fixture.service.resolveConflict(noteId: server.id, strategy: .keepLocal)
        try await fixture.service.sync()

        try await expectKept(on: server, in: fixture, saying: "mine")
        #expect(server.note?.contentHash == hash)
    }

    /// Keep Server and Keep Both send nothing then, and the deletion arrives as it
    /// would for any synced note: it goes to the bin, where it can be restored.
    @Test(arguments: [ConflictResolutionStrategy.keepServer, .keepBoth])
    func aDeletionHeardOfAfterTheChoiceIsAnOrdinaryOne(strategy: ConflictResolutionStrategy) async throws {
        let (fixture, server) = try await conflictThenDeletedElsewhere(news: .none)

        try await fixture.service.resolveConflict(noteId: server.id, strategy: strategy)
        ScriptedServerProtocol.pullReplies = [deletionPage(server.id)]
        let changes = try await fixture.service.sync()

        #expect(server.log.isEmpty)
        #expect(changes.removedByServerIds == [server.id])
        #expect(try fixture.repo.getRaw(id: server.id)?.deleted == true)
    }

    /// Another device brought the note back, so the server has its side again.
    @Test(arguments: [ConflictResolutionStrategy.keepServer, .keepBoth])
    func aNoteTheServerHasAgainIsNotSent(strategy: ConflictResolutionStrategy) async throws {
        let (fixture, server) = try await conflictThenDeletedElsewhere(news: .pull)
        let back = try remoteNote(
            id: server.id, content: "theirs", contentHash: "server-hash", hashChain: ["server-hash"],
            modifiedAt: "2026-11-05T11:00:00Z"
        )
        server.note = back
        server.tombstone = nil
        ScriptedServerProtocol.pullReplies = [page(notes: [back])]
        try await fixture.service.sync()
        server.log = []

        try await fixture.service.resolveConflict(noteId: server.id, strategy: strategy)
        try await fixture.service.sync()

        #expect(server.log.isEmpty)
        #expect(try fixture.repo.getRaw(id: server.id)?.needsSync == false)
    }

    /// The server's side was in the bin already. Taking it puts the note in the bin
    /// here, which is no reason to put it back in everyone else's.
    @Test func keepServerDoesNotBringBackANoteThatWasInTheBin() async throws {
        let (fixture, server) = try await conflictThenDeletedElsewhere(news: .push, binned: true)

        try await fixture.service.resolveConflict(noteId: server.id, strategy: .keepServer)
        try await fixture.service.sync()

        #expect(server.log.isEmpty)
        #expect(server.note == nil)
        #expect(try fixture.repo.getRaw(id: server.id)?.deleted == true)
    }

    /// Without a hash on its copy the server goes by times, and used to refuse the
    /// kept note as older every time.
    @Test func keepMineSettlesAConflictWithACopyThatHasNoHash() async throws {
        let (fixture, server) = try await conflictThenDeletedElsewhere(news: .none, contentHash: nil)
        server.note = try remoteNote(id: server.id, content: "theirs")
        server.tombstone = nil

        try await fixture.service.resolveConflict(noteId: server.id, strategy: .keepLocal)
        try await fixture.service.sync()

        try await expectKept(on: server, in: fixture, saying: "mine")
    }

    /// All or nothing: a resolution that fails leaves the deletion queued.
    @Test(arguments: ConflictResolutionStrategy.everyOne)
    func aFailedResolutionLeavesTheDeletionQueued(strategy: ConflictResolutionStrategy) async throws {
        let fixture = try makeFixture()
        let note = try fixture.repo.create(content: "mine", key: key)
        refuseWith(serverContent: try serverCopy())
        try await fixture.service.sync()
        try fixture.repo.permanentlyDelete(id: note.id)
        try await fixture.db.dbPool.write { db in
            try db.execute(sql: "CREATE TRIGGER no_new_notes BEFORE INSERT ON notes BEGIN SELECT RAISE(ABORT, 'disk full'); END")
        }

        await #expect(throws: (any Error).self) {
            try await fixture.service.resolveConflict(noteId: note.id, strategy: strategy)
        }

        #expect(try fixture.syncRepo.getPendingDeletions().map(\.id) == [note.id])
        #expect(await fixture.service.pendingConflicts.count == 1)
    }

    // MARK: - Keep both drawings: Keep Mine, with the server's changes to the pages

    /// The first case of docs/drawing-merge-fixture.json whose name starts so.
    private func mergeCase(_ name: String) throws -> DrawingMergeFixture.Merge {
        try #require(DrawingMergeFixture.file?.merge.first { $0.name.hasPrefix(name) })
    }

    private static let redrawnOnBoth = "a page redrawn on both"
    private static let redrawnAndAddedTo = "the last page redrawn on both and a page added below it on the server"
    private static let redrawnInATextNote = "a text note with a drawing redrawn on both, with text above and below it"

    /// A file with this id, as either device would have made it.
    private func drawing(_ id: String, named filename: String = "Drawing 2026-01-02.ink.png") throws -> AttachmentRef {
        AttachmentRef(
            id: id, filename: try AttachmentFilename.encrypted(filename, key: key),
            mimeType: "image/png", size: 1, data: id
        )
    }

    /// The drawings that a text has as pages.
    private func drawings(in text: String) throws -> [AttachmentRef] {
        try DrawingNoteText.read(text).pages.map { try drawing($0.attachmentId) }
    }

    /// The server has refused `sides.local`, and has `sides.server`.
    private func refuse(_ sides: DrawingMergeFixture.Merge, language: String) throws {
        refuseWith(
            serverContent: try serverCopy(sides.server), serverAttachments: try drawings(in: sides.server),
            serverLanguage: language, ancestorContent: try sides.ancestor.map(serverCopy)
        )
    }

    private func conflict(
        over sides: DrawingMergeFixture.Merge, language: String, in fixture: Fixture
    ) async throws -> DecryptedNote {
        let note = try fixture.repo.create(
            content: sides.local, tags: ["mine"], attachments: drawings(in: sides.local),
            syntaxLanguage: language, key: key
        )
        try refuse(sides, language: language)
        try await fixture.service.sync()
        return note
    }

    private func attachmentIds(_ record: NoteRecord) throws -> [String] {
        try JSONDecoder().decode([AttachmentRef].self, from: Data(record.attachments.utf8)).map(\.id)
    }

    private func isExactly(_ text: String?, _ expected: String) -> Bool {
        text?.unicodeScalars.elementsEqual(expected.unicodeScalars) == true
    }

    @Test(arguments: [
        (redrawnOnBoth, NoteType.drawing), (redrawnAndAddedTo, NoteType.drawing), (redrawnInATextNote, "markdown"),
    ])
    func bothDrawingsAreKeptInTheOneNote(name: String, language: String) async throws {
        let fixture = try makeFixture()
        let sides = try mergeCase(name)
        let note = try await conflict(over: sides, language: language, in: fixture)
        #expect(await fixture.service.pendingConflicts.first?.offersBothDrawings == true)

        try await fixture.service.resolveConflict(noteId: note.id, strategy: .keepBothDrawings)

        let notes = try fixture.repo.listActive(key: key)
        #expect(notes.map(\.id) == [note.id])
        let merged = try #require(notes.first)
        #expect(isExactly(merged.content, sides.expected), "gave \(merged.content.debugDescription)")
        #expect(merged.syntaxLanguage == language)
        #expect(merged.tags == ["mine"])
        let mine = try drawings(in: sides.local).map(\.id)
        let theirs = try drawings(in: sides.server).map(\.id).filter { !mine.contains($0) }
        #expect(merged.attachments.map(\.id) == mine + theirs)
        #expect(merged.attachments.allSatisfy(DrawingFile.isDrawing), "and their names can still be read")
        #expect(await fixture.service.pendingConflicts.isEmpty)
    }

    /// The server takes it as the next state after its own.
    @Test func theNoteWithBothDrawingsGoesUpOverTheServers() async throws {
        let fixture = try makeFixture()
        let sides = try mergeCase(Self.redrawnOnBoth)
        let note = try await conflict(over: sides, language: NoteType.drawing, in: fixture)
        let before = try #require(try fixture.repo.getRaw(id: note.id))

        try await fixture.service.resolveConflict(noteId: note.id, strategy: .keepBothDrawings)

        let record = try #require(try fixture.repo.getRaw(id: note.id))
        #expect(record.needsSync)
        #expect(record.version == 10)
        #expect(record.parentHash == "server-hash")
        #expect(record.syncHash == "server-hash")
        #expect(!Date.isLater(before.modifiedAt, than: record.modifiedAt))
        let hash = try #require(record.contentHash)
        #expect(hash != before.contentHash, "it's neither side's text")
        let chain = try JSONDecoder().decode([String].self, from: Data(#require(record.hashChain).utf8))
        #expect(chain == [hash, "server-hash", try #require(before.contentHash)])

        acceptAsVersion(10)
        try await fixture.service.sync()
        let sent = try #require(ScriptedServerProtocol.pushRequests.first?.notes.first)
        #expect(isExactly(
            try CryptoService.decryptText(CryptoService.parseEncryptedJSON(sent.content), key: key), sides.expected
        ))
        #expect(sent.contentHash == hash)
        #expect(sent.parentHash == "server-hash")
        #expect(try sent.attachments.map(\.id) == attachmentIds(record))
        #expect(try fixture.repo.getRaw(id: note.id)?.needsSync == false)
    }

    @Test(arguments: [ConflictResolutionStrategy.keepLocal, .keepBothDrawings])
    func theServersDrawingsAreInHistoryAsKeepMineLeavesThem(strategy: ConflictResolutionStrategy) async throws {
        let fixture = try makeFixture()
        let sides = try mergeCase(Self.redrawnOnBoth)
        let note = try await conflict(over: sides, language: NoteType.drawing, in: fixture)

        try await fixture.service.resolveConflict(noteId: note.id, strategy: strategy)

        #expect(try fixture.versionRepo.getVersions(noteId: note.id).count == 1)
        let kept = try onlyVersion(saying: sides.server, of: note.id, in: fixture.versionRepo)
        #expect(kept.versionKey == "\(note.id):9")
        #expect(kept.version == 9)
        #expect(kept.contentHash == "server-hash")
        #expect(kept.createdAt == "2026-11-05T09:00:00Z")
        #expect(kept.reason == "pre-overwrite")
        #expect(try JSONDecoder().decode([AttachmentRef].self, from: Data(kept.attachments.utf8)).map(\.id)
            == drawings(in: sides.server).map(\.id))
    }

    /// The conflict holds the note as it was when the push was refused.
    @Test func aPageDrawnAfterTheConflictIsKeptToo() async throws {
        let fixture = try makeFixture()
        let sides = try mergeCase(Self.redrawnOnBoth)
        var note = try await conflict(over: sides, language: NoteType.drawing, in: fixture)
        let later = try drawing("d085716c-a384-4cd5-81e7-73c496cf8588")
        try fixture.repo.addAttachment(noteId: note.id, ref: later, key: key)
        let line = "\n" + DrawingNoteText.pageLine(label: "Four", attachmentId: later.id)
        note.content += line
        note.color = "red"
        try fixture.repo.update(note, key: key)

        try await fixture.service.resolveConflict(noteId: note.id, strategy: .keepBothDrawings)

        let merged = try #require(try fixture.repo.get(id: note.id, key: key))
        #expect(isExactly(merged.content, sides.expected + line))
        #expect(merged.attachments.map(\.id).contains(later.id))
        #expect(merged.color == "red")
    }

    /// Every page is a drawing if either side is a Drawing note, whatever its file is called.
    @Test(arguments: [(NoteType.drawing, "markdown"), ("markdown", NoteType.drawing)])
    func oneSideThatIsADrawingMakesEveryPageOne(local: String, server: String) async throws {
        let fixture = try makeFixture()
        let sides = try mergeCase(Self.redrawnOnBoth)
        let note = try fixture.repo.create(
            content: sides.local,
            attachments: DrawingNoteText.read(sides.local).pages.map { try drawing($0.attachmentId, named: "photo.png") },
            syntaxLanguage: local, key: key
        )
        refuseWith(
            serverContent: try serverCopy(sides.server),
            serverAttachments: try DrawingNoteText.read(sides.server).pages.map { try drawing($0.attachmentId, named: "photo.png") },
            serverLanguage: server, ancestorContent: try serverCopy(#require(sides.ancestor))
        )
        try await fixture.service.sync()

        try await fixture.service.resolveConflict(noteId: note.id, strategy: .keepBothDrawings)

        #expect(isExactly(try fixture.repo.get(id: note.id, key: key)?.content, sides.expected))
    }

    /// In a text note only a file with a drawing's name is one. A name that isn't
    /// encrypted with this key says nothing, as the server could have written it.
    @Test func aFileWhoseNameCannotBeReadIsNotADrawing() async throws {
        let fixture = try makeFixture()
        let ids = ["6f1e0a52-3c1d-4b6e-9a70-0c5d2f7b8e11", "7a2f1b63-4d2e-4c7f-8b81-1d6e308c9f22", "8b302c74-5e3f-4d80-9c92-2e7f419da033"]
        let mine = try drawing(ids[0])
        let otherKey = SymmetricKey(data: Data(repeating: 9, count: 32))
        var unreadable = try drawing(ids[1])
        unreadable.filename = try AttachmentFilename.encrypted("a.ink.png", key: otherKey)
        var plain = try drawing(ids[2])
        plain.filename = "b.ink.png"
        let lines = ids.map { DrawingNoteText.pageLine(label: "One", attachmentId: $0) }
        let note = try fixture.repo.create(
            content: lines[0], attachments: [mine], syntaxLanguage: "markdown", key: key
        )
        refuseWith(
            serverContent: try serverCopy(lines.joined(separator: "\n")),
            serverAttachments: [mine, unreadable, plain], serverLanguage: "markdown"
        )
        try await fixture.service.sync()
        #expect(await fixture.service.pendingConflicts.first?.offersBothDrawings == false)

        try await fixture.service.resolveConflict(noteId: note.id, strategy: .keepBothDrawings)

        let merged = try #require(try fixture.repo.getRaw(id: note.id))
        #expect(isExactly(try fixture.repo.decrypt(merged, key: key).content, lines[0]))
        #expect(try attachmentIds(merged) == ids, "its line is text, but the file stays")
    }

    @Test func bothDrawingsAreOfferedOnlyIfTheSidesHaveDifferentOnes() async throws {
        let fixture = try makeFixture()
        let sides = try mergeCase(Self.redrawnOnBoth)
        _ = try fixture.repo.create(
            content: sides.server, attachments: drawings(in: sides.server), syntaxLanguage: NoteType.drawing, key: key
        )
        try refuse(sides, language: NoteType.drawing)
        try await fixture.service.sync()

        let waiting = try #require(await fixture.service.pendingConflicts.first)
        #expect(!waiting.offersBothDrawings)
        #expect(waiting.allows(.keepBothDrawings))
    }

    @Test func aConflictFoundByAPullOffersBothDrawings() async throws {
        let fixture = try makeFixture()
        let sides = try mergeCase(Self.redrawnOnBoth)
        let note = try fixture.repo.create(
            content: sides.local, attachments: drawings(in: sides.local), syntaxLanguage: NoteType.drawing, key: key
        )
        ScriptedServerProtocol.pullReplies = [page(notes: [
            try remoteNote(id: note.id, content: sides.server, contentHash: "server-hash"),
        ])]

        try await fixture.service.pull()

        #expect(await fixture.service.pendingConflicts.first?.offersBothDrawings == true)
        // A pull brings no ancestor, so no page of either side is taken for a deleted one
        try await fixture.service.resolveConflict(noteId: note.id, strategy: .keepBothDrawings)
        let added = DrawingNoteText.read(sides.server).pages[1]
        #expect(isExactly(
            try fixture.repo.get(id: note.id, key: key)?.content,
            sides.local + "\n" + DrawingNoteText.pageLine(label: added.label, attachmentId: added.attachmentId)
        ))
    }

    @Test(arguments: [true, false])
    func bothDrawingsAreNotKeptIfTheLocalSideCannotBeRead(knownAtOnce: Bool) async throws {
        let fixture = try makeFixture()
        let sides = try mergeCase(Self.redrawnOnBoth)
        let note = try fixture.repo.create(content: sides.local, syntaxLanguage: NoteType.drawing, key: key)
        func damage() throws {
            var record = try #require(try fixture.repo.getRaw(id: note.id))
            record.content = try undecryptable()
            try fixture.repo.updateRaw(record)
        }
        try refuse(sides, language: NoteType.drawing)
        if knownAtOnce { try damage() }
        try await fixture.service.sync()
        if !knownAtOnce { try damage() }
        let before = try #require(try fixture.repo.getRaw(id: note.id))
        #expect(await fixture.service.pendingConflicts.first?.offersBothDrawings == !knownAtOnce)
        #expect(await fixture.service.pendingConflicts.first?.allows(.keepBothDrawings) == !knownAtOnce)

        await #expect(throws: ConflictResolutionError.unreadable) {
            try await fixture.service.resolveConflict(noteId: note.id, strategy: .keepBothDrawings)
        }

        let after = try #require(try fixture.repo.getRaw(id: note.id))
        #expect(after.content == before.content)
        #expect(after.modifiedAt == before.modifiedAt)
        #expect(after.parentHash == before.parentHash)
        #expect(try fixture.versionRepo.getVersions(noteId: note.id).isEmpty)
        #expect(await fixture.service.pendingConflicts.count == 1)
    }

    /// The conflict doesn't say what type the local side was, and as text it would show
    /// its pages as lines.
    @Test func aDrawingThatHasGoneComesBackAsOne() async throws {
        let fixture = try makeFixture()
        let sides = try mergeCase(Self.redrawnOnBoth)
        let note = try await conflict(over: sides, language: NoteType.drawing, in: fixture)
        try fixture.repo.permanentlyDelete(id: note.id)

        try await fixture.service.resolveConflict(noteId: note.id, strategy: .keepBothDrawings)

        let back = try #require(try fixture.repo.get(id: note.id, key: key))
        #expect(isExactly(back.content, sides.expected))
        #expect(back.syntaxLanguage == NoteType.drawing)
        #expect(back.needsSync)
        #expect(try fixture.syncRepo.getPendingDeletions().isEmpty)
    }

    /// A Drawing note with the local side of `sides`, whose files are here, in an
    /// unlocked app whose push the server has refused.
    @MainActor private func stateWithAConflict(
        over sides: DrawingMergeFixture.Merge
    ) async throws -> (AppState, DecryptedNote) {
        ScriptedServerProtocol.reset()
        let state = try TestVaults.makeState()
        state.keyManager.unlockWithKeyData(Data(repeating: 7, count: 32))
        state.isLocked = false
        let created = try #require(try state.createNote(content: sides.local, syntaxLanguage: NoteType.drawing))
        for ref in try drawings(in: sides.local) {
            try #require(state.attachmentRepo).storeBlob(
                id: ref.data, mimeType: ref.mimeType, size: ref.size, data: try blob(of: ref.id)
            )
            try #require(state.noteRepo).addAttachment(noteId: created.id, ref: ref, key: key)
        }
        try await state.loadNotes()
        let service = try scriptedService(for: state)
        state.syncService = service
        try refuse(sides, language: NoteType.drawing)
        try await service.sync()
        return (state, try #require(state.displayedNote(id: created.id)))
    }

    /// The file of a drawing, as it's stored and synced.
    private func blob(of id: String) throws -> Data {
        try AttachmentRepository.seal(testPNG(id), filename: "a", mimeType: "image/png", key: key).blob
    }

    /// What's staged is part of the user's own side, as for Keep Mine.
    @Test @MainActor func bothDrawingsAreKeptWithAnEditTheEditorCouldNotSave() async throws {
        let sides = try mergeCase(Self.redrawnOnBoth)
        let (state, note) = try await stateWithAConflict(over: sides)
        let repo = try #require(state.noteRepo)
        var staged = note
        staged.content = "not saved yet\n" + note.content
        staged.tags = ["staged"]
        // The note can't take it any more, so it can only go with the resolution
        try repo.toggleLock(id: note.id)
        try await state.loadNotes()
        state.pendingEditorNote = staged
        acceptAsVersion(10)

        try await state.resolveConflict(noteId: note.id, strategy: .keepBothDrawings)

        #expect(state.pendingEditorNote == nil)
        let merged = try #require(try repo.get(id: note.id, key: key))
        #expect(isExactly(merged.content, "not saved yet\n" + sides.expected))
        #expect(merged.tags == ["staged"])
        let versionRepo = try #require(state.versionRepo)
        #expect(try onlyVersion(saying: sides.local, of: note.id, in: versionRepo).isDeviceLocal, "what the edit replaced")
        _ = try onlyVersion(saying: sides.server, of: note.id, in: versionRepo)
    }

    /// Resolving neither waits for the file nor drops the page. The next pull brings it,
    /// as the server sends a note again once it has been pushed.
    @Test @MainActor func aPageWhoseFileIsNotHereIsListedAndItsFileComesWithAPull() async throws {
        let sides = try mergeCase(Self.redrawnOnBoth)
        let (state, note) = try await stateWithAConflict(over: sides)
        let theirs = DrawingNoteText.read(sides.server).pages[1].attachmentId
        acceptAsVersion(10)

        try await state.resolveConflict(noteId: note.id, strategy: .keepBothDrawings)

        #expect(ScriptedServerProtocol.attachmentRequests.isEmpty)
        let shown = DrawingPages(appState: state, noteId: note.id)
        #expect(shown.pages.map(\.label) == ["One", "Two", "Two", "Three"])
        #expect(shown.pages.map(\.status) == [.drawing, .drawing, .missing, .drawing])
        #expect(shown.pages[2].attachmentId == theirs)
        #expect(shown.pages[2].status.message == L.inkNotSynced)

        let service = try #require(state.syncService)
        try await service.sync()
        let push = try #require(ScriptedServerProtocol.pushRequests.first { !$0.notes.isEmpty })
        let sent = try #require(push.notes.first)
        #expect(sent.attachments.map(\.id).contains(theirs))
        #expect(!push.attachments.map(\.id).contains(theirs), "there's nothing here to send")

        ScriptedServerProtocol.pullReplies = [
            page(notes: [sent], attachments: [SyncAttachment(id: theirs, data: try blob(of: theirs).base64EncodedString())]),
        ]
        try await service.sync()
        #expect(ScriptedServerProtocol.pullRequests.last?.knownAttachmentIds.contains(theirs) == false)
        shown.refresh()
        #expect(shown.pages.map(\.status) == [.drawing, .drawing, .drawing, .drawing])
    }

    // MARK: - An edit handed to a resolution that fails

    @MainActor private func failNoteUpdates(in state: AppState) async throws {
        try await state.db?.dbPool.write { db in
            try db.execute(sql: "CREATE TRIGGER no_writes BEFORE UPDATE ON notes BEGIN SELECT RAISE(ABORT, 'disk full'); END")
        }
    }

    @MainActor private func allowNoteUpdates(in state: AppState) throws {
        try state.db?.dbPool.write { try $0.execute(sql: "DROP TRIGGER no_writes") }
    }

    /// A conflict on a locked note with an edit staged, whose resolution fails
    /// just as the user types in another note.
    @MainActor private func failWhileTypingElsewhere(
        _ strategy: ConflictResolutionStrategy, recovering: Bool
    ) async throws -> (AppState, noteId: String, otherId: String) {
        let (state, note, _) = try await stateWithAConflict()
        var other = try #require(try state.createNote(content: "another note"))
        other.content = "typed in another note"
        let typedElsewhere = other
        try #require(state.noteRepo).toggleLock(id: note.id)
        try await state.loadNotes()
        var staged = note
        staged.content = "not saved yet"
        state.pendingEditorNote = staged
        try await failNoteUpdates(in: state)
        // Queued on the main thread as the write fails, so it runs ahead of what
        // `resolveConflict` does about it.
        try await state.db?.dbPool.writeWithoutTransaction { db in
            db.afterNextTransaction(onCommit: { _ in }, onRollback: { _ in
                DispatchQueue.main.async {
                    MainActor.assumeIsolated {
                        state.pendingEditorNote = typedElsewhere
                        if recovering { try? self.allowNoteUpdates(in: state) }
                    }
                }
            })
        }

        await #expect(throws: (any Error).self) {
            try await state.resolveConflict(noteId: note.id, strategy: strategy)
        }

        #expect(state.pendingEditorNote?.content == "typed in another note")
        return (state, note.id, other.id)
    }

    @Test(arguments: ConflictResolutionStrategy.everyOne)
    @MainActor func anEditHandedToAFailedResolutionIsSavedIfAnotherIsStaged(
        strategy: ConflictResolutionStrategy
    ) async throws {
        let (state, noteId, otherId) = try await failWhileTypingElsewhere(strategy, recovering: true)
        let repo = try #require(state.noteRepo)

        try expectInNewNote("not saved yet", insteadOf: noteId, saying: "as pushed", in: repo)
        #expect(state.notes.contains { $0.content == "not saved yet" })
        #expect(try repo.get(id: noteId, key: key)?.locked == true)
        state.lock()
        #expect(try repo.get(id: otherId, key: key)?.content == "typed in another note")
    }

    @Test(arguments: ConflictResolutionStrategy.everyOne)
    @MainActor func anEditHandedToAFailedResolutionWaitsUntilItCanBeSaved(
        strategy: ConflictResolutionStrategy
    ) async throws {
        let (state, noteId, otherId) = try await failWhileTypingElsewhere(strategy, recovering: false)
        let repo = try #require(state.noteRepo)
        #expect(!state.flushPendingEditorNote())
        try allowNoteUpdates(in: state)

        #expect(state.flushPendingEditorNote())

        try expectInNewNote("not saved yet", insteadOf: noteId, saying: "as pushed", in: repo)
        #expect(try repo.get(id: otherId, key: key)?.content == "typed in another note")
    }

    @Test @MainActor func anEditThatWentIntoANewNoteOutlivesTheNextResolution() async throws {
        let (state, noteId, otherId) = try await failWhileTypingElsewhere(.keepServer, recovering: false)
        let repo = try #require(state.noteRepo)
        try allowNoteUpdates(in: state)

        try await state.resolveConflict(noteId: noteId, strategy: .keepServer)
        state.lock()

        try expectInNewNote("not saved yet", insteadOf: noteId, saying: "the server's copy", in: repo)
        #expect(try repo.get(id: otherId, key: key)?.content == "typed in another note")
    }

    /// A conflict, and an edit of its note that couldn't be saved, "not saved yet". The database works again.
    @MainActor private func stateWithAWaitingEdit() async throws -> (AppState, DecryptedNote) {
        let (state, note, _) = try await stateWithAConflict()
        try await state.loadNotes()
        var edit = note
        edit.content = "not saved yet"
        let hash = try #require(state.noteRepo).getRaw(id: note.id)?.contentHash
        state.waitingEdits = [AppState.WaitingEdit(note: edit, baseHash: hash, heldAt: "2026-11-05T09:00:00Z")]
        return (state, note)
    }

    /// Text typed since is newer, saved or not, so it stays on the note.
    @Test(arguments: [true, false], [true, false])
    @MainActor func aWaitingEditGoesIntoHistoryIfTheNoteHasNewerText(saved: Bool, locking: Bool) async throws {
        let (state, note) = try await stateWithAWaitingEdit()
        let repo = try #require(state.noteRepo)
        let versionRepo = try #require(state.versionRepo)
        var newer = try #require(state.displayedNote(id: note.id))
        newer.content = "typed after that"
        if saved {
            try state.saveNote(newer)
        } else {
            state.pendingEditorNote = newer
        }

        if locking {
            state.lock()
        } else {
            try await state.resolveConflict(noteId: note.id, strategy: .keepLocal)
        }

        #expect(try repo.get(id: note.id, key: key)?.content == "typed after that")
        #expect(try onlyVersion(saying: "not saved yet", of: note.id, in: versionRepo).isDeviceLocal)
        #expect(state.pendingEditorNote == nil)
    }

    /// Keep Server is how a note that can't be read is repaired, so an edit that
    /// can't be put on it mustn't be in the way.
    @Test @MainActor func aWaitingEditDoesntStopANoteNobodyCanReadBeingRepaired() async throws {
        let (state, note) = try await stateWithAWaitingEdit()
        let repo = try #require(state.noteRepo)
        let versionRepo = try #require(state.versionRepo)
        let service = try #require(state.syncService)
        var record = try #require(try repo.getRaw(id: note.id))
        record.content = try undecryptable()
        try repo.updateRaw(record)
        ScriptedServerProtocol.pullReplies = [page(notes: [
            try remoteNote(id: note.id, content: "newest on the server", contentHash: "newest-hash"),
        ])]
        try await service.pull()
        #expect(await service.pendingConflicts.first?.localUnreadable == true)
        await #expect(throws: ConflictResolutionError.unreadable) {
            try await state.resolveConflict(noteId: note.id, strategy: .keepBoth)
        }

        try await state.resolveConflict(noteId: note.id, strategy: .keepServer)
        state.lock()

        #expect(try repo.get(id: note.id, key: key)?.content == "newest on the server")
        #expect(try onlyVersion(saying: "not saved yet", of: note.id, in: versionRepo).isDeviceLocal)
    }

    /// An edit to a note that can't be read, handed to a resolution that failed.
    /// The note has the hash the server's copy has, as when only the text here was
    /// damaged. `hash` nil is a note from before hashes.
    @MainActor private func stateWithAnEditToAnUnreadableNote(
        hash: String?
    ) async throws -> (AppState, noteId: String) {
        let (state, note, _) = try await stateWithAConflict()
        let repo = try #require(state.noteRepo)
        var record = try #require(try repo.getRaw(id: note.id))
        record.content = try undecryptable()
        record.contentHash = hash
        try repo.updateRaw(record)
        let service = try #require(state.syncService)
        // The conflict's server side is damaged as well, so that Keep Mine is
        // allowed: it gets as far as the edit and fails to write.
        ScriptedServerProtocol.pullReplies = [page(notes: [
            try remoteNote(id: note.id, ciphertext: undecryptable(), contentHash: "damaged-hash"),
        ])]
        try await service.pull()
        try await state.loadNotes()
        var staged = note
        staged.content = "not saved yet"
        state.pendingEditorNote = staged
        try await failNoteUpdates(in: state)
        await #expect(throws: (any Error).self) {
            try await state.resolveConflict(noteId: note.id, strategy: .keepLocal)
        }
        try allowNoteUpdates(in: state)
        #expect(state.pendingEditorNote == nil)
        return (state, note.id)
    }

    /// Held in memory until the note is repaired, it would go if the app did.
    @Test @MainActor func anEditToANoteNobodyCanReadGoesStraightIntoHistory() async throws {
        let (state, noteId) = try await stateWithAnEditToAnUnreadableNote(hash: "newest-hash")

        #expect(state.waitingEdits.isEmpty)
        #expect(try onlyVersion(saying: "not saved yet", of: noteId, in: #require(state.versionRepo)).isDeviceLocal)
        // `VaultReKeyService` stops at anything it can't read, so nothing else may
        // have gone in with it.
        #expect(try #require(state.versionRepo).getVersions(noteId: noteId).count == 1)
    }

    /// The hash is no sign that nothing has happened: the repair leaves it as it
    /// was, and the user chose the server's text.
    @Test(arguments: ["newest-hash", nil])
    @MainActor func anEditHeldForANoteKeepServerRepairsStaysOffIt(hash: String?) async throws {
        let (state, noteId) = try await stateWithAnEditToAnUnreadableNote(hash: hash)
        let repo = try #require(state.noteRepo)
        ScriptedServerProtocol.pullReplies = [page(notes: [
            try remoteNote(id: noteId, content: "newest on the server", contentHash: hash),
        ])]
        try await #require(state.syncService).pull()

        try await state.resolveConflict(noteId: noteId, strategy: .keepServer)
        state.lock()

        #expect(try repo.get(id: noteId, key: key)?.content == "newest on the server")
        #expect(try repo.getRaw(id: noteId)?.needsSync == false)
        #expect(try onlyVersion(saying: "not saved yet", of: noteId, in: #require(state.versionRepo)).isDeviceLocal)
    }

    /// An edit another attempt at the same conflict couldn't save, held just as this
    /// one goes through. The user chose after typing it.
    @Test(arguments: [ConflictResolutionStrategy.keepLocal, .keepServer, .keepBothDrawings])
    @MainActor func anEditHeldWhileItsConflictWasResolvedStaysOffTheNote(
        strategy: ConflictResolutionStrategy
    ) async throws {
        let (state, note, _) = try await stateWithAConflict()
        let repo = try #require(state.noteRepo)
        let hash = strategy == .keepServer ? "server-hash" : try repo.getRaw(id: note.id)?.contentHash
        var edit = note
        edit.content = "not saved yet"
        let held = AppState.WaitingEdit(note: edit, baseHash: hash, heldAt: "2026-11-05T09:00:00Z")
        // Queued on the main thread as the resolution commits, so it runs ahead of
        // what `resolveConflict` does once the service has answered.
        try await state.db?.dbPool.writeWithoutTransaction { db in
            db.afterNextTransaction { _ in
                DispatchQueue.main.async { MainActor.assumeIsolated { state.waitingEdits.append(held) } }
            }
        }

        try await state.resolveConflict(noteId: note.id, strategy: strategy)

        #expect(state.waitingEdits.isEmpty)
        let expected = strategy == .keepServer ? "the server's copy" : "as pushed"
        #expect(try repo.get(id: note.id, key: key)?.content == expected)
        _ = try onlyVersion(saying: "not saved yet", of: note.id, in: #require(state.versionRepo))
    }

    /// Two notes without a hash aren't known to be the same.
    @Test @MainActor func anEditHeldForANoteWithoutAHashGoesIntoHistory() throws {
        let (state, noteId) = try stateWithTwoWaitingEdits(hashed: false)
        let repo = try #require(state.noteRepo)
        state.waitingEdits.removeFirst()

        state.lock()

        #expect(try repo.get(id: noteId, key: key)?.content == "as saved")
        _ = try onlyVersion(saying: "newer", of: noteId, in: #require(state.versionRepo))
        #expect(state.waitingEdits.isEmpty)
    }

    /// If the older one went on the note while the newer couldn't, the newer would
    /// find the note changed next time and go into history, behind older text.
    @Test @MainActor func twoWaitingEditsNeverSwapOrder() async throws {
        let (state, noteId) = try stateWithTwoWaitingEdits()
        let repo = try #require(state.noteRepo)
        let versionRepo = try #require(state.versionRepo)
        // Only the newer edit is red.
        try await state.db?.dbPool.write { db in
            try db.execute(sql: """
                CREATE TRIGGER no_red BEFORE UPDATE ON notes WHEN NEW.color = 'red'
                BEGIN SELECT RAISE(ABORT, 'disk full'); END
            """)
        }

        #expect(!state.flushPendingEditorNote())

        #expect(state.waitingEdits.map(\.note.content) == ["older", "newer"])
        #expect(try repo.get(id: noteId, key: key)?.content == "as saved")
        try await state.db?.dbPool.write { try $0.execute(sql: "DROP TRIGGER no_red") }

        #expect(state.flushPendingEditorNote())

        #expect(try repo.get(id: noteId, key: key)?.content == "newer")
        _ = try onlyVersion(saying: "older", of: noteId, in: versionRepo)
        _ = try onlyVersion(saying: "as saved", of: noteId, in: versionRepo)
    }

    /// An unlocked app with a note, "as saved", and two edits held for it, "older"
    /// and "newer", since it was as it is now.
    @MainActor private func stateWithTwoWaitingEdits(hashed: Bool = true) throws -> (AppState, noteId: String) {
        let state = try TestVaults.makeState()
        state.keyManager.unlockWithKeyData(Data(repeating: 7, count: 32))
        state.isLocked = false
        var edit = try #require(try state.createNote(content: "as saved"))
        let repo = try #require(state.noteRepo)
        var stored = try #require(try repo.getRaw(id: edit.id))
        if !hashed {
            stored.contentHash = nil
            try repo.updateRaw(stored)
        }
        let base = stored.contentHash
        edit.content = "older"
        state.waitingEdits.append(.init(note: edit, baseHash: base, heldAt: "2026-11-05T09:00:00Z"))
        edit.content = "newer"
        edit.color = "red"
        state.waitingEdits.append(.init(note: edit, baseHash: base, heldAt: "2026-11-05T10:00:00Z"))
        return (state, edit.id)
    }

    /// There's no note to put it on, and it's still the user's text.
    @Test @MainActor func anEditHandedToAFailedResolutionOfANoteDeletedForGoodBecomesANote() async throws {
        let (state, note, _) = try await stateWithAConflict()
        let repo = try #require(state.noteRepo)
        try repo.permanentlyDelete(id: note.id)
        try await state.loadNotes()
        var staged = note
        staged.content = "not saved yet"
        staged.tags = ["staged"]
        state.pendingEditorNote = staged
        try await state.db?.dbPool.write { db in
            try db.execute(sql: "CREATE TRIGGER no_new_notes BEFORE INSERT ON notes BEGIN SELECT RAISE(ABORT, 'disk full'); END")
        }
        await #expect(throws: (any Error).self) {
            try await state.resolveConflict(noteId: note.id, strategy: .keepLocal)
        }
        try await state.db?.dbPool.write { try $0.execute(sql: "DROP TRIGGER no_new_notes") }

        state.lock()

        let kept = try repo.listActive(key: key)
        #expect(kept.map(\.content) == ["not saved yet"])
        #expect(kept.first?.tags == ["staged"])
    }

    /// An unlocked app holding a note, "as pushed", that the server has refused.
    @MainActor private func stateWithAConflict(
        serverAttachments: [AttachmentRef] = []
    ) async throws -> (AppState, DecryptedNote, server: String) {
        ScriptedServerProtocol.reset()
        let state = try TestVaults.makeState()
        state.keyManager.unlockWithKeyData(Data(repeating: 7, count: 32))
        state.isLocked = false
        let note = try #require(try state.createNote(content: "as pushed"))
        let service = try scriptedService(for: state)
        state.syncService = service
        let server = try serverCopy()
        refuseWith(serverContent: server, serverAttachments: serverAttachments)
        try await service.sync()
        return (state, note, server)
    }

    private func scriptedClient() -> SyncClient {
        let configuration = URLSessionConfiguration.ephemeral
        configuration.protocolClasses = [ScriptedServerProtocol.self]
        return SyncClient(endpoint: "https://sync.example.test", apiKey: "device-key", configuration: configuration)
    }

    @MainActor private func scriptedService(for state: AppState) throws -> SyncService {
        SyncService(
            syncClient: scriptedClient(),
            noteRepo: try #require(state.noteRepo),
            syncRepo: try #require(state.syncRepo),
            versionRepo: try #require(state.versionRepo),
            attachmentRepo: try #require(state.attachmentRepo),
            savedSearchRepo: try #require(state.savedSearchRepo),
            key: try #require(state.keyManager.masterKey)
        )
    }

    // MARK: - Version keys collide across devices (R2-076)

    /// A key is only unique per client, so a pulled version with the same key can
    /// be someone else's revision. This device's own must survive that.
    @Test func aPulledVersionNeverReplacesOneThisDeviceHolds() async throws {
        let fixture = try makeFixture()
        let record = try synced(fixture.repo)
        try fixture.versionRepo.createVersion(from: record, reason: "manual")
        let mine = try #require(try fixture.versionRepo.getVersions(noteId: record.id).first)
        let response = SyncPullResponse(
            notes: [], deletions: nil, attachments: [],
            versions: [SyncNoteVersion(
                versionKey: mine.versionKey, noteId: record.id, version: mine.version,
                createdAt: mine.createdAt, syncedAt: "2026-11-05T09:00:00Z",
                content: "a different device's revision", tags: [], attachments: [],
                syntaxLanguage: "markdown", wordWrap: true, showPreview: false, reason: "sync"
            )],
            syncedAt: "2026-11-05T09:23:45Z", hasMore: false, nextCursor: nil
        )
        ScriptedServerProtocol.pullReplies = [.init(body: try JSONEncoder().encode(response))]

        try await fixture.service.pull()

        let kept = try #require(try fixture.versionRepo.getVersions(noteId: record.id).first)
        #expect(kept.content == mine.content)
    }

    // MARK: - Versions only this device has

    /// A state the server never had has no server number, so sending it would
    /// put it under one that belongs to something else.
    @Test func deviceLocalVersionsAreNeverPushedAndOutliveASync() async throws {
        let fixture = try makeFixture()
        let note = try fixture.repo.create(content: "first", key: key)
        try fixture.repo.markSynced(id: note.id, syncedAt: Date().iso8601, serverVersion: 1)
        try fixture.versionRepo.createVersion(from: #require(try fixture.repo.getRaw(id: note.id)), reason: "sync")
        var edited = try #require(try fixture.repo.get(id: note.id, key: key))
        for text in ["one", "two"] {
            edited.content = text
            try fixture.repo.update(edited, key: key)
            try fixture.versionRepo.createVersion(
                from: #require(try fixture.repo.getRaw(id: note.id)), reason: "pre-restore"
            )
        }
        edited.content = "three"
        try fixture.repo.update(edited, key: key)
        let local = try fixture.versionRepo.getVersions(noteId: note.id).filter { $0.reason == "pre-restore" }
        #expect(local.count == 2)

        ScriptedServerProtocol.pushHandler = { request in
            let response = SyncPushResponse(
                accepted: request.notes.map { SyncAccepted(id: $0.id, serverVersion: 2, syncedAt: nil) }, rejected: []
            )
            return .init(body: (try? JSONEncoder().encode(response)) ?? Data())
        }
        let pulled = SyncPullResponse(
            notes: [], deletions: nil, attachments: [],
            versions: [SyncNoteVersion(
                versionKey: "\(note.id):3", noteId: note.id, version: 3,
                createdAt: "2026-11-05T09:00:00Z", syncedAt: "2026-11-05T09:00:00Z",
                content: "from another device", tags: [], attachments: [],
                syntaxLanguage: "markdown", wordWrap: true, showPreview: false, reason: "sync"
            )],
            syncedAt: "2026-11-05T09:23:45Z", hasMore: false, nextCursor: nil
        )
        ScriptedServerProtocol.pullReplies = [.init(body: try JSONEncoder().encode(pulled))]
        try await fixture.service.sync()

        #expect(ScriptedServerProtocol.pushRequests.flatMap(\.versions).map(\.versionKey) == ["\(note.id):1"])
        let after = try fixture.versionRepo.getVersions(noteId: note.id)
        for version in local {
            let kept = try #require(after.first { $0.versionKey == version.versionKey })
            #expect(kept.content == version.content)
            #expect(kept.version == version.version)
        }
        #expect(Set(after.map(\.versionKey)).subtracting(local.map(\.versionKey))
            == ["\(note.id):1", "\(note.id):2", "\(note.id):3"])
    }

    // MARK: - A sync that didn't run (jottery-bp2j)

    @Test func aSyncThatDidntRunSaysSo() async throws {
        let fixture = try makeFixture()
        ScriptedServerProtocol.pushHandler = { _ in .init(status: 429, body: Data(#"{"retryAfter":600}"#.utf8)) }
        _ = try fixture.repo.create(content: "waiting", key: key)
        await #expect(throws: (any Error).self) { try await fixture.service.sync() }

        let changes = try await fixture.service.sync()

        #expect(changes.wasSkipped)
    }

    @Test func aSyncThatRanSaysSoEvenWithNothingToDo() async throws {
        let fixture = try makeFixture()

        let changes = try await fixture.service.sync()

        #expect(!changes.wasSkipped)
    }

    // MARK: - A note edited many times between syncs (R2-060)

    @Test func theServersHashStaysInTheChainHoweverManyEditsThereAre() throws {
        let fixture = try makeFixture()
        let record = try synced(fixture.repo)
        let serverHash = try #require(record.contentHash)
        var note = try #require(try fixture.repo.get(id: record.id, key: key))

        for edit in 0..<(CryptoService.maxHashChainLength + 10) {
            note.content = "edit \(edit)"
            try fixture.repo.update(note, key: key)
        }

        let chainJSON = try #require(try fixture.repo.getRaw(id: record.id)?.hashChain)
        let chain = try JSONDecoder().decode([String].self, from: Data(chainJSON.utf8))
        #expect(chain.contains(serverHash))
        #expect(chain.count <= CryptoService.maxHashChainLength)
    }

    // MARK: - Inbox notes keep their preview off (R2-069)

    @Test func theServerCantTurnOnThePreviewOfANoteFromTheInbox() async throws {
        let fixture = try makeFixture()
        var record = try synced(fixture.repo)
        record.fromInbox = true
        try fixture.repo.updateRaw(record)
        let note = try remoteNote(id: record.id, ciphertext: record.content, showPreview: true)
        ScriptedServerProtocol.pullReplies = [page(notes: [note])]

        try await fixture.service.pull()

        #expect(try fixture.repo.getRaw(id: record.id)?.showPreview == false)
    }

    // MARK: - A waiting conflict outlives the app

    /// The app closed and opened again: another service, on the same database.
    private func relaunch(_ fixture: Fixture, key: SymmetricKey? = nil) -> SyncService {
        SyncService(
            syncClient: scriptedClient(), noteRepo: fixture.repo, syncRepo: fixture.syncRepo,
            versionRepo: fixture.versionRepo, attachmentRepo: fixture.attachmentRepo,
            savedSearchRepo: SavedSearchRepository(db: fixture.db), key: key ?? self.key
        )
    }

    private func storedConflicts(_ fixture: Fixture) throws -> [String] {
        try fixture.db.dbPool.read {
            try String.fetchAll($0, sql: "SELECT conflict_data FROM note_sync_metadata WHERE conflict_data IS NOT NULL")
        }
    }

    private func tagForSync(_ tag: String) throws -> String { try CryptoService.encryptTagForSync(tag, key: key) }

    @Test func aConflictSurvivesARelaunchWhole() async throws {
        let fixture = try makeFixture()
        let note = try fixture.repo.create(content: "as pushed", tags: ["mine"], key: key)
        let attachment = try attach("a file", named: "file.txt", to: note.id, in: fixture)
        refuseWith(
            serverContent: try serverCopy(), serverTags: [try tagForSync("theirs")], serverAttachments: [attachment],
            serverLanguage: "swift", ancestorContent: try serverCopy("where both began")
        )
        try await fixture.service.sync()
        let before = try #require(await fixture.service.pendingConflicts.first)

        let after = try #require(await relaunch(fixture).pendingConflicts.first)

        #expect(after.localContent == "as pushed")
        #expect(after.localTags == ["mine"])
        #expect(after.localAttachments == [attachment])
        #expect(after.localModifiedAt == before.localModifiedAt)
        #expect(after.serverContent == "the server's copy")
        #expect(after.serverTags == ["theirs"])
        #expect(after.serverEncryptedContent == before.serverEncryptedContent)
        #expect(after.serverEncryptedTags == before.serverEncryptedTags)
        #expect(after.serverAttachments == [attachment])
        #expect(after.serverModifiedAt == before.serverModifiedAt)
        #expect(after.serverVersion == 9)
        #expect(after.serverSyntaxLanguage == "swift")
        #expect(after.serverContentHash == "server-hash")
        #expect(after.serverHashChain == ["server-hash"])
        #expect(after.ancestor?.content == "where both began")
        #expect(!after.localUnreadable && !after.serverUnreadable)
        let raw = try #require(try fixture.repo.getRaw(id: note.id))
        #expect(try fixture.repo.isUnsent(raw))
    }

    /// The body of the server's copy can hold what this client doesn't know.
    @Test func aConflictKeepsFieldsThisClientDoesNotKnow() async throws {
        let fixture = try makeFixture()
        let record = try synced(fixture.repo)
        var waiting = try conflict(on: record, archived: nil, locked: nil, color: nil)
        waiting.serverExtra = ["reminder": .string("tomorrow")]
        waiting.serverCreatedAt = "2026-10-01T00:00:00Z"
        waiting.serverDeletedForGoodAt = "2026-11-06T00:00:00Z"
        await fixture.service.addPendingConflictForTesting(waiting)

        let relaunched = relaunch(fixture)
        let after = try #require(await relaunched.pendingConflicts.first)
        #expect(after.serverExtra == ["reminder": .string("tomorrow")])
        #expect(after.serverCreatedAt == "2026-10-01T00:00:00Z")
        #expect(after.serverDeletedForGoodAt == "2026-11-06T00:00:00Z")

        try await relaunched.resolveConflict(noteId: record.id, strategy: .keepServer)
        #expect(try ExtraFields.open(fixture.repo.getRaw(id: record.id)?.extra, key: key) == ["reminder": .string("tomorrow")])
    }

    @Test func aStoredConflictIsEncrypted() async throws {
        let fixture = try makeFixture()
        _ = try fixture.repo.create(content: "as pushed", tags: ["mine"], key: key)
        refuseWith(serverContent: try serverCopy())
        try await fixture.service.sync()

        let stored = try #require(try storedConflicts(fixture).first)

        for text in ["as pushed", "mine", "the server's copy", "server-hash"] { #expect(!stored.contains(text)) }
        #expect(try CryptoService.parseEncryptedJSON(stored).iv.isEmpty == false)
        // With another key, there's only that the note waits for the user
        let shown = try #require(await relaunch(fixture, key: SymmetricKey(size: .bits256)).pendingConflicts.first)
        #expect(shown.serverUnreadable && shown.localUnreadable)
        #expect(shown.serverContent.isEmpty && shown.localContent.isEmpty && shown.serverTags.isEmpty && shown.localTags.isEmpty)
        #expect(try storedConflicts(fixture) == [stored], "one that can't be read isn't thrown away")
    }

    /// The note can be edited while its conflict waits, and the app closed then.
    @Test func aRelaunchedConflictShowsTheNoteAsItIsNow() async throws {
        let fixture = try makeFixture()
        var note = try fixture.repo.create(content: "as pushed", key: key)
        refuseWith(serverContent: try serverCopy())
        try await fixture.service.sync()
        note.content = "typed after the conflict"
        try fixture.repo.update(note, key: key)

        #expect(await relaunch(fixture).pendingConflicts.first?.localContent == "typed after the conflict")
    }

    @Test(arguments: ConflictResolutionStrategy.everyOne)
    func aConflictSettledAfterARelaunchStaysSettled(strategy: ConflictResolutionStrategy) async throws {
        let fixture = try makeFixture()
        let note = try fixture.repo.create(content: "as pushed", key: key)
        let server = try serverCopy()
        refuseWith(serverContent: server)
        try await fixture.service.sync()
        let relaunched = relaunch(fixture)

        #expect(try await relaunched.resolveConflict(noteId: note.id, strategy: strategy))

        #expect(await relaunched.pendingConflicts.isEmpty)
        #expect(await relaunch(fixture).pendingConflicts.isEmpty)
        #expect(try storedConflicts(fixture).isEmpty)
        let kept = try #require(try fixture.repo.get(id: note.id, key: key))
        #expect(kept.content == (strategy.keepsLocalText ? "as pushed" : "the server's copy"))
        #expect(try fixture.repo.listActive(key: key).count == (strategy == .keepBoth ? 2 : 1))
    }

    @Test func aResolutionThatFailsLeavesTheConflictStored() async throws {
        let fixture = try makeFixture()
        let note = try fixture.repo.create(content: "as pushed", key: key)
        refuseWith(serverContent: try serverCopy())
        try await fixture.service.sync()
        try await fixture.db.dbPool.write { db in
            try db.execute(sql: "CREATE TRIGGER no_writes BEFORE UPDATE ON notes BEGIN SELECT RAISE(ABORT, 'disk full'); END")
        }

        await #expect(throws: (any Error).self) {
            try await fixture.service.resolveConflict(noteId: note.id, strategy: .keepServer)
        }

        #expect(await relaunch(fixture).pendingConflicts.map(\.id) == [note.id])
    }

    @Test func aConflictGoesWithItsNote() async throws {
        let fixture = try makeFixture()
        let note = try fixture.repo.create(content: "as pushed", key: key)
        refuseWith(serverContent: try serverCopy())
        try await fixture.service.sync()

        try fixture.repo.permanentlyDelete(id: note.id)

        #expect(try storedConflicts(fixture).isEmpty)
        #expect(await relaunch(fixture).pendingConflicts.isEmpty)
    }

    /// What a pull changes about a waiting conflict is kept too.
    @Test func theNewestServerCopySurvivesARelaunch() async throws {
        let fixture = try makeFixture()
        let note = try fixture.repo.create(content: "as pushed", key: key)
        refuseWith(serverContent: try serverCopy())
        ScriptedServerProtocol.pullReplies = [page(notes: [
            try remoteNote(id: note.id, content: "newest on the server", contentHash: "newest-hash", hashChain: ["newest-hash"]),
        ])]
        try await fixture.service.sync()

        let relaunched = relaunch(fixture)

        #expect(await relaunched.pendingConflicts.map(\.serverContentHash) == ["newest-hash"])
        try await relaunched.resolveConflict(noteId: note.id, strategy: .keepServer)
        #expect(try fixture.repo.get(id: note.id, key: key)?.content == "newest on the server")
    }

    /// The deletion may never be listed again, and the choice has to outlast it.
    @Test(arguments: [DeletionNews.push, .pull])
    func newsOfADeletionSurvivesARelaunch(news: DeletionNews) async throws {
        let (fixture, server) = try await conflictThenDeletedElsewhere(news: news)

        let relaunched = relaunch(fixture)

        #expect(await relaunched.pendingConflicts.first?.serverDeletedForGoodAt != nil)
        try await relaunched.resolveConflict(noteId: server.id, strategy: .keepServer)
        try await relaunched.sync()
        #expect(server.note != nil, "the note chosen goes back up")
    }

    @Test func anAcceptedNoteHasNoConflictAfterARelaunch() async throws {
        let (fixture, server) = try await conflictThenDeletedElsewhere(news: .none)
        server.tombstone = "2026-11-05T07:00:00Z"

        try await fixture.service.sync()

        #expect(server.note != nil)
        #expect(await relaunch(fixture).pendingConflicts.isEmpty)
        #expect(try storedConflicts(fixture).isEmpty)
    }

    enum Unloaded: CaseIterable { case unreadable, storedLater }

    /// A conflict over `noteId` that `service` doesn't have in memory.
    private func storeUnloaded(_ how: Unloaded, over record: NoteRecord, for service: SyncService, in fixture: Fixture) async throws {
        #expect(await service.pendingConflicts.isEmpty)
        let waiting = try conflict(on: record, archived: nil, locked: nil, color: nil)
        let holder = how == .unreadable ? SymmetricKey(size: .bits256) : key
        try ConflictRepository(db: fixture.db).save(waiting, key: holder)
        #expect(try storedConflicts(fixture).count == 1)
    }

    /// Left behind, it would keep the note unsent for good.
    @Test(arguments: Unloaded.allCases)
    func anAcceptedNoteHasNoStoredConflict(how: Unloaded) async throws {
        let fixture = try makeFixture()
        let note = try fixture.repo.create(content: "mine", key: key)
        let record = try #require(try fixture.repo.getRaw(id: note.id))
        try await storeUnloaded(how, over: record, for: fixture.service, in: fixture)

        try await fixture.service.sync()

        #expect(try storedConflicts(fixture).isEmpty)
        #expect(try !fixture.repo.isUnsent(#require(try fixture.repo.getRaw(id: note.id))))
        #expect(await relaunch(fixture).pendingConflicts.isEmpty)
        // It may be the last copy of the server's side
        let reasons = try fixture.versionRepo.getVersions(noteId: note.id).map(\.reason)
        #expect(reasons.contains("pre-overwrite") == (how == .storedLater))
    }

    @Test(arguments: Unloaded.allCases)
    func aNoteReplacedByAPullHasNoStoredConflict(how: Unloaded) async throws {
        let fixture = try makeFixture()
        let record = try synced(fixture.repo)
        try fixture.syncRepo.updateLastSync(at: hasSyncedBefore)
        try await storeUnloaded(how, over: record, for: fixture.service, in: fixture)
        ScriptedServerProtocol.pullReplies = [page(notes: [try remoteNote(id: record.id, contentHash: "newer")])]

        try await fixture.service.sync()

        #expect(try fixture.repo.getRaw(id: record.id)?.contentHash == "newer")
        #expect(try storedConflicts(fixture).isEmpty)
    }

    /// The note and its conflict change together: here, neither.
    @Test func acceptingANoteAndEndingItsConflictIsOneTransaction() async throws {
        let fixture = try makeFixture()
        let note = try fixture.repo.create(content: "mine", key: key)
        let record = try #require(try fixture.repo.getRaw(id: note.id))
        try await storeUnloaded(.unreadable, over: record, for: fixture.service, in: fixture)
        try execute("CREATE TRIGGER stop BEFORE DELETE ON note_sync_metadata BEGIN SELECT RAISE(ABORT, 'disk full'); END", in: fixture)

        try await fixture.service.sync()

        #expect(try fixture.repo.getRaw(id: note.id)?.needsSync == true)
        #expect(try storedConflicts(fixture).count == 1)
    }

    /// Synchronous, so GRDB's blocking `write` is used rather than its async overload.
    private func execute(_ sql: String, in fixture: Fixture) throws {
        try fixture.db.dbPool.write { try $0.execute(sql: sql) }
    }

    /// Do `work` while the server keeps a request waiting for its answer.
    private static func whileWaiting(_ work: @escaping @Sendable () async throws -> Void) {
        let done = DispatchSemaphore(value: 0)
        Task.detached {
            do { try await work() } catch { Issue.record(error) }
            done.signal()
        }
        done.wait()
    }

    enum LateNews: CaseIterable { case sameCopy, newerCopy, deletion }

    /// The app locked during a sync and was opened again: the first service is still
    /// at it, with the conflict in memory that the user settles in the second.
    @Test(arguments: LateNews.allCases, [ConflictResolutionStrategy.keepLocal, .keepServer])
    func aStoppedServiceDoesNotBringBackASettledConflict(news: LateNews, strategy: ConflictResolutionStrategy) async throws {
        let fixture = try makeFixture()
        let note = try fixture.repo.create(content: "as pushed", key: key)
        refuseWith(serverContent: try serverCopy())
        try await fixture.service.sync()
        #expect(await fixture.service.pendingConflicts.count == 1)

        let old = fixture.service
        let new = relaunch(fixture)
        ScriptedServerProtocol.duringPull = {
            ScriptedServerProtocol.duringPull = {}
            Self.whileWaiting {
                await old.stop()
                let settled = try await new.resolveConflict(noteId: note.id, strategy: strategy)
                #expect(settled)
            }
        }
        let reply: ScriptedServerProtocol.Reply
        switch news {
        case .sameCopy:
            reply = page(notes: [try remoteNote(
                id: note.id, ciphertext: try serverCopy(), contentHash: "server-hash", hashChain: ["server-hash"]
            )])
        case .newerCopy:
            reply = page(notes: [try remoteNote(
                id: note.id, content: "newest", contentHash: "newest-hash", parentHash: "server-hash",
                hashChain: ["newest-hash", "server-hash"]
            )])
        case .deletion:
            reply = page(deletions: [SyncDeletion(id: note.id, deletedAt: "2026-11-05T10:00:00Z")])
        }
        ScriptedServerProtocol.pullReplies = [reply]
        try await old.sync()

        // The news counts for the note as it was settled
        let stored = try #require(try fixture.repo.get(id: note.id, key: key))
        switch (news, strategy) {
        case (.newerCopy, .keepLocal):
            #expect(stored.content == "as pushed")
            #expect(await relaunch(fixture).pendingConflicts.map(\.serverContentHash) == ["newest-hash"], "another conflict")
            return
        case (.newerCopy, _): #expect(stored.content == "newest")
        case (_, .keepLocal): #expect(stored.content == "as pushed" && !stored.deleted)
        case (.deletion, _): #expect(stored.deleted)
        default: #expect(stored.content == "the server's copy")
        }
        #expect(try storedConflicts(fixture).isEmpty)
        #expect(await old.pendingConflicts.isEmpty)
        #expect(await relaunch(fixture).pendingConflicts.isEmpty)
    }

    /// The same with a refusal that arrives after the other service had its own. Taking
    /// the server's side leaves the note's date alone, and moves its hash.
    @Test(arguments: [ConflictResolutionStrategy.keepLocal, .keepServer, .keepBoth])
    func aStoppedServiceDoesNotStoreALateRefusal(strategy: ConflictResolutionStrategy) async throws {
        let fixture = try makeFixture()
        let note = try fixture.repo.create(content: "as pushed", key: key)
        refuseWith(serverContent: try serverCopy(), serverChain: nil)
        let refuse = ScriptedServerProtocol.pushHandler
        let old = fixture.service
        let new = relaunch(fixture)
        let found = try conflict(
            on: #require(try fixture.repo.getRaw(id: note.id)), archived: nil, locked: nil, color: nil
        )
        ScriptedServerProtocol.pushHandler = { request in
            ScriptedServerProtocol.pushHandler = refuse
            Self.whileWaiting {
                await old.stop()
                await new.addPendingConflictForTesting(found)
                let settled = try await new.resolveConflict(noteId: note.id, strategy: strategy)
                #expect(settled)
            }
            return refuse(request)
        }

        try await old.sync()

        #expect(try storedConflicts(fixture).isEmpty)
        let record = try #require(try fixture.repo.getRaw(id: note.id))
        if strategy.keepsLocalText {
            #expect(record.needsSync, "it goes up with the next sync")
            #expect(record.parentHash == "server-hash")
        } else {
            #expect(!record.needsSync, "it's what the server has")
            #expect(record.contentHash == "server-hash")
        }
    }

    // MARK: - A backup of a vault that had never synced

    /// By the time it's restored, the first device may have synced, and others changed
    /// what it sent. The backup knows of none of that.
    @Test func aBackupFromBeforeTheFirstSyncBringsNothingBack() async throws {
        let source = try makeFixture()
        let deleted = try source.repo.create(content: "deleted since", key: key)
        let edited = try source.repo.create(content: "edited since", key: key)
        let hash = try #require(try source.repo.getRaw(id: edited.id)?.contentHash)
        let url = try backup(source)

        let fixture = try makeFixture()
        try restore(url, into: fixture)
        let chain = ["server-hash", hash]
        let theirs = try remoteNote(
            id: edited.id, content: "as edited there", contentHash: "server-hash", parentHash: hash, hashChain: chain
        )
        ScriptedServerProtocol.pushHandler = { request in
            var response = SyncPushResponse(accepted: [], rejected: [SyncRejected(
                id: edited.id, reason: "conflict", serverModifiedAt: theirs.modifiedAt, serverContent: theirs.content,
                serverTags: [], serverVersion: 3, serverAttachments: [], serverPinned: false,
                serverContentHash: "server-hash", serverHashChain: chain
            )])
            response.skippedDeleted = [deleted.id]
            return .init(body: (try? JSONEncoder().encode(response)) ?? Data())
        }
        ScriptedServerProtocol.pullReplies = [
            page(notes: [theirs], deletions: [SyncDeletion(id: deleted.id, deletedAt: Date().iso8601)]),
        ]

        try await fixture.service.sync()

        #expect(await fixture.service.pendingConflicts.isEmpty)
        #expect(try fixture.repo.get(id: deleted.id, key: key)?.deleted == true)
        #expect(try fixture.repo.get(id: edited.id, key: key)?.content == "as edited there")
        #expect(try fixture.repo.listNeedingSync().isEmpty)
    }

    /// An edit that no server has is all there is of it.
    @Test func anUnsentEditInABackupIsStillAnEdit() async throws {
        let source = try makeFixture()
        let deleted = try synced(source.repo, content: "edited here, deleted there")
        let edited = try synced(source.repo, content: "edited on both")
        for record in [deleted, edited] {
            var note = try #require(try source.repo.get(id: record.id, key: key))
            note.content += ", as edited here"
            try source.repo.update(note, key: key)
        }
        let url = try backup(source)

        let fixture = try makeFixture()
        try restore(url, into: fixture)
        ScriptedServerProtocol.pushHandler = { _ in self.answer(skippedDeleted: [deleted.id]) }
        ScriptedServerProtocol.pullReplies = [page(
            notes: [try remoteNote(id: edited.id, contentHash: "server-hash", hashChain: ["server-hash"])],
            deletions: [SyncDeletion(id: deleted.id, deletedAt: "2026-11-05T10:00:00Z")]
        )]

        try await fixture.service.sync()

        #expect(try fixture.repo.get(id: deleted.id, key: key)?.deleted == false)
        #expect(try fixture.repo.getRaw(id: deleted.id)?.needsSync == true)
        #expect(await fixture.service.pendingConflicts.map(\.id) == [edited.id])
        #expect(try fixture.repo.get(id: edited.id, key: key)?.content == "edited on both, as edited here")
    }

    private func historyTexts(_ id: String, in fixture: Fixture) throws -> [String] {
        try fixture.versionRepo.getVersions(noteId: id).map {
            try CryptoService.decryptText(CryptoService.parseEncryptedJSON($0.content), key: key)
        }
    }

    /// The same note on two devices: its state here, which the server has, and in the backup of another
    /// device, which has edited it since. `known` puts a version into that one's history.
    private func restoreOver(
        _ text: String, knowing known: (NoteRecord, Fixture) throws -> Void
    ) throws -> (fixture: Fixture, id: String) {
        let source = try makeFixture()
        let here = try synced(source.repo, content: text)
        var later = here
        later.content = try serverCopy("later")
        (later.contentHash, later.version, later.modifiedAt) = ("later", 9, "2030-01-01T00:00:00.000Z")
        try source.repo.insertOrReplace(later)
        try known(here, source)
        let url = try backup(source)

        let fixture = try makeFixture()
        try fixture.repo.insertOrReplace(here)
        try restore(url, into: fixture)
        #expect(try fixture.repo.get(id: here.id, key: key)?.content == "later")
        return (fixture, here.id)
    }

    @Test func whatARestoreReplacedIsKeptOnceIfTheBackupHasItToo() throws {
        let (fixture, id) = try restoreOver("here") { here, source in
            try source.versionRepo.createVersion(from: here, reason: "sync")
        }
        #expect(try historyTexts(id, in: fixture) == ["here"])
        #expect(try fixture.versionRepo.getVersions(noteId: id).map(\.isDeviceLocal) == [false])
    }

    /// Another device's version can have the number that the note has here.
    @Test func whatARestoreReplacedTakesNoVersionsNumber() throws {
        let (fixture, id) = try restoreOver("here") { here, source in
            var other = here
            (other.content, other.contentHash) = (try serverCopy("in the backup's history"), "other")
            try source.versionRepo.createVersion(from: other, reason: "sync")
        }
        #expect(try historyTexts(id, in: fixture).sorted() == ["here", "in the backup's history"])
    }

    /// The question stays, about what is in the note now, and with it the server's text.
    @Test func aRestoreOverAConflictLosesNeitherSide() async throws {
        let fixture = try makeFixture()
        let record = try synced(fixture.repo, content: "before")
        try fixture.syncRepo.updateLastSync(at: hasSyncedBefore)
        var note = try #require(try fixture.repo.get(id: record.id, key: key))
        note.content = "mine"
        try fixture.repo.update(note, key: key)
        var waiting = try conflict(on: #require(try fixture.repo.getRaw(id: record.id)), archived: nil, locked: nil, color: nil)
        waiting.serverEncryptedContent = try serverCopy("theirs")
        await fixture.service.addPendingConflictForTesting(waiting)

        var backedUp = record
        backedUp.content = try serverCopy("from the backup")
        (backedUp.contentHash, backedUp.modifiedAt) = ("backup", "2030-01-01T00:00:00.000Z")
        #expect(try fixture.repo.restore([backedUp], key: key).restored == 1)

        #expect(try historyTexts(record.id, in: fixture) == ["before", "mine"])
        let relaunched = relaunch(fixture)
        let conflict = try #require(await relaunched.pendingConflicts.first)
        #expect(conflict.localContent == "from the backup" && conflict.serverContent == "theirs")
        try await relaunched.resolveConflict(noteId: record.id, strategy: .keepLocal)
        #expect(try fixture.repo.get(id: record.id, key: key)?.content == "from the backup")
        #expect(Set(try historyTexts(record.id, in: fixture)) == ["before", "mine", "theirs"])
    }

    private func backup(_ fixture: Fixture) throws -> URL {
        try EncryptionRepository(db: fixture.db).store(EncryptionMetadata(
            salt: "", iterations: 1_000, createdAt: "2026-01-01T00:00:00Z", algorithm: "AES-256-GCM"
        ))
        let url = FileManager.default.temporaryDirectory
            .appendingPathComponent("jottery-sync-\(UUID().uuidString).jottery-backup")
        try BackupService.writeBackup(
            to: url, noteRepo: fixture.repo, attachmentRepo: fixture.attachmentRepo,
            savedSearchRepo: SavedSearchRepository(db: fixture.db), encryptionRepo: EncryptionRepository(db: fixture.db),
            key: key
        )
        return url
    }

    /// Into a vault with the same key, which a file with no salt says nothing of.
    private func restore(_ url: URL, into fixture: Fixture) throws {
        let result = try BackupService.restoreBackup(
            from: url, password: "", noteRepo: fixture.repo, versionRepo: fixture.versionRepo,
            attachmentRepo: fixture.attachmentRepo, savedSearchRepo: SavedSearchRepository(db: fixture.db), currentKey: key
        )
        #expect(result.skipped == 0)
    }

    // MARK: - The unknown fields of an attachment

    private let unknown: BodyExtra = ["reminder": .string("tomorrow")]

    /// A note with a file that has fields this client doesn't know.
    private func noteWithUnknownFields(in fixture: Fixture) throws -> (record: NoteRecord, ref: AttachmentRef) {
        let note = try fixture.repo.create(content: "with a file", key: key)
        var ref = try attach("a file", named: "file.txt", to: note.id, in: fixture)
        ref.extra = try ExtraFields.seal(unknown, key: key)
        var record = try #require(try fixture.repo.getRaw(id: note.id))
        record.attachments = String(decoding: try JSONEncoder().encode([ref]), as: UTF8.self)
        try fixture.repo.updateRaw(record)
        return (record, ref)
    }

    private func extras(_ json: String?) throws -> [BodyExtra] {
        try JSONDecoder().decode([AttachmentRef].self, from: Data(#require(json).utf8))
            .map { try ExtraFields.open($0.extra, key: key) }
    }

    @Test func aPushNeverHoldsUnknownFields() async throws {
        let fixture = try makeFixture()
        let (record, ref) = try noteWithUnknownFields(in: fixture)
        var sent = record
        sent.version = 3
        sent.needsSync = false
        try fixture.versionRepo.createVersion(from: sent, reason: "sync")

        try await fixture.service.sync()

        let request = try #require(ScriptedServerProtocol.pushRequests.first)
        #expect(request.notes.flatMap(\.attachments).map(\.id) == [ref.id])
        #expect(request.versions.flatMap(\.attachments).map(\.id) == [ref.id])
        let bytes = String(decoding: try JSONEncoder().encode(request), as: UTF8.self)
        #expect(!bytes.contains("extra"))
        #expect(try extras(fixture.repo.getRaw(id: record.id)?.attachments) == [unknown], "kept here")
    }

    /// Only a sealed body can vouch for them.
    @Test func aServerCantAddUnknownFields() async throws {
        let fixture = try makeFixture()
        var (ref, _) = try attachmentElsewhere("theirs", named: "theirs.txt")
        ref.extra = try ExtraFields.seal(unknown, key: key)
        let base = try remoteNote()
        let note = SyncNote(
            id: base.id, createdAt: base.createdAt, modifiedAt: base.modifiedAt, content: base.content, tags: [],
            attachments: [ref], pinned: false, archived: false, deleted: false, version: 1
        )
        let version = SyncNoteVersion(
            versionKey: "\(base.id):1", noteId: base.id, version: 1, createdAt: base.createdAt, syncedAt: base.modifiedAt,
            content: base.content, tags: [], attachments: [ref], reason: "sync"
        )
        let refused = try synced(fixture.repo)
        try fixture.repo.markNeedingSync(ids: [refused.id])
        let pulled = try synced(fixture.repo)
        try fixture.syncRepo.updateLastSync(at: hasSyncedBefore)
        refuseWith(serverContent: try serverCopy(), serverAttachments: [ref])
        // Marked during the pull, so that the pull finds the conflict
        ScriptedServerProtocol.duringPull = { try? fixture.repo.markNeedingSync(ids: [pulled.id]) }
        let diverged = SyncNote(
            id: pulled.id, createdAt: base.createdAt, modifiedAt: "2099-01-01T00:00:00Z", content: base.content, tags: [],
            attachments: [ref], pinned: false, archived: false, deleted: false, version: 4, contentHash: "other",
            hashChain: ["other"]
        )
        let answer = SyncPullResponse(
            notes: [note, diverged], attachments: [], versions: [version], syncedAt: "2026-11-05T09:23:45Z"
        )
        ScriptedServerProtocol.pullReplies = [.init(body: try JSONEncoder().encode(answer))]

        try await fixture.service.sync()

        #expect(try extras(fixture.repo.getRaw(id: note.id)?.attachments) == [[:]])
        #expect(try extras(fixture.versionRepo.getVersions(noteId: note.id).first?.attachments) == [[:]])
        let conflicts = await fixture.service.pendingConflicts
        #expect(Set(conflicts.map(\.id)) == [refused.id, pulled.id])
        #expect(conflicts.flatMap(\.serverAttachments).map(\.id) == [ref.id, ref.id])
        #expect(conflicts.flatMap(\.serverAttachments).allSatisfy { $0.extra == nil })
    }

    @Test func keepBothGivesTheCopyTheUnknownFieldsToo() async throws {
        let fixture = try makeFixture()
        let (record, ref) = try noteWithUnknownFields(in: fixture)
        refuseWith(serverContent: try serverCopy())
        try await fixture.service.sync()

        try await fixture.service.resolveConflict(noteId: record.id, strategy: .keepBoth)

        let copy = try #require(try fixture.repo.listActive(key: key).first { $0.id != record.id })
        let raw = try fixture.repo.getRaw(id: copy.id)
        #expect(copy.attachments.map(\.id) != [ref.id])
        #expect(try extras(raw?.attachments) == [unknown])
    }

    /// They are shown as soon as sync is set up, the server reachable or not.
    @Test @MainActor func waitingConflictsShowWithoutASync() async throws {
        let (state, note, _) = try await stateWithAConflict()
        state.teardownSync()
        #expect(state.pendingConflicts.isEmpty)
        let service = try scriptedService(for: state)
        state.syncService = service

        await state.showWaitingConflicts(of: service)

        #expect(state.pendingConflicts.map(\.id) == [note.id])

        // Not once it has locked, or for a service that has gone
        state.lock()
        await state.showWaitingConflicts(of: service)
        #expect(state.pendingConflicts.isEmpty)
    }

    /// The server's side is under the master key, as a pulled note is.
    @Test @MainActor func aWaitingConflictFollowsTheMasterKey() async throws {
        let password = "notes-password-correct-horse"
        ScriptedServerProtocol.reset()
        let state = try TestVaults.makeState()
        try await state.createVault(password: password)
        let oldKey = try #require(state.keyManager.masterKey)
        let note = try #require(try state.createNote(content: "as pushed"))
        let theirs = try CryptoService.serializeEncryptedJSON(CryptoService.encryptText("the server's copy", key: oldKey))
        let name = try AttachmentFilename.encrypted("theirs.txt", key: oldKey)
        refuseWith(
            serverContent: theirs, serverTags: [try CryptoService.encryptTagForSync("theirs", key: oldKey)],
            serverAttachments: [AttachmentRef(id: "file", filename: name, mimeType: "text/plain", size: 1, data: "file")]
        )
        state.syncService = try scriptedService(for: state)
        try await state.syncService?.sync()
        // Under sealed sync, either side's files can have fields this client doesn't know
        var waiting = try #require(await state.syncService?.pendingConflicts.first)
        waiting.serverAttachments[0].extra = try ExtraFields.seal(unknown, key: oldKey)
        try ConflictRepository(db: #require(state.db)).save(waiting, key: oldKey)

        try await state.switchVaultToMasterKey(CryptoService.generateMasterKey(), notesPassword: password)
        let newKey = try #require(state.keyManager.masterKey)
        let service = try scriptedService(for: state)

        let after = try #require(await service.pendingConflicts.first)
        #expect(after.localContent == "as pushed")
        #expect(after.serverContent == "the server's copy")
        #expect(after.serverTags == ["theirs"])
        #expect(!after.serverUnreadable)
        #expect(AttachmentFilename.display(stored: try #require(after.serverAttachments.first).filename, key: newKey) == "theirs.txt")
        #expect(try ExtraFields.open(after.serverAttachments.first?.extra, key: newKey) == unknown)
        try await service.resolveConflict(noteId: note.id, strategy: .keepServer)
        let kept = try #require(try state.noteRepo?.get(id: note.id, key: newKey))
        #expect(kept.content == "the server's copy")
        #expect(kept.tags == ["theirs"])
    }
}
