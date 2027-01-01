import CryptoKit
import Foundation
import GRDB

/// Orchestrates push/pull sync cycles with the server.
actor SyncService {

    private let syncClient: SyncClient
    private let noteRepo: NoteRepository
    private let syncRepo: SyncRepository
    private let versionRepo: VersionRepository
    private let attachmentRepo: AttachmentRepository
    private let savedSearchRepo: SavedSearchRepository
    private let conflictRepo: ConflictRepository
    private let key: SymmetricKey
    /// What `syncClient` is for.
    private let connection: Int
    private let sseClient: SSEClient

    private(set) var isSyncing = false
    private(set) var lastSyncAt: String?
    private(set) var lastError: String?
    /// The conflicts waiting for the user, also from before the app was last closed.
    /// Changed only through `hold` and `endConflict`, which store the change.
    private(set) lazy var pendingConflicts: [ConflictInfo] = storedConflicts()

    /// Notes with nothing unsent that a first sync sends anyway, and that the server
    /// hasn't accounted for yet.
    private var undelivered: Set<String> = []
    private var postSyncHandler: (@Sendable (SyncChanges) async -> Void)?
    private var failureHandler: (@Sendable (any Error) async -> Void)?
    /// Set when the server said to wait. No sync starts until then.
    private var retryNotBefore: Date?
    /// The times on whatever the last push sent and heard nothing back about.
    private var unansweredTimes: [String] = []
    /// The server's clock, from the last pull.
    private var lastServerTime: Date?
    /// What the last pull stored, also if it failed after that.
    private var lastPulled = SyncChanges()
    /// Blobs the server refused by themselves, by the id they're stored under.
    /// They stay owed, but sending one again would only waste the upload, so
    /// that waits for a full sync, or the next service: the next unlock or launch.
    private var refusedBlobs = Set<String>()
    /// What the last push left behind for being too large, if anything. Not an
    /// error: that push, and the sync it was part of, can still have finished.
    private(set) var tooLarge: TooLargeToSync?

    // For a device that has joined a sealed account, which runs `SealedSync` instead
    // of everything under "Push" and "Pull"

    private var surroundings: SealedSurroundings
    private let absentFiles = AbsentFiles()
    /// The one that is running.
    private var sealedSync: SealedSync?
    /// Ends the move that is running.
    private var move: MoveStopper?
    /// What came of the last one.
    private(set) var sealedOutcome: SealedSyncOutcome?

    /// - Parameters:
    ///   - sseClient: replaces the live-updates listener. Only used by tests, which
    ///     need to reach it once the service has gone.
    ///   - surroundings: only for tests.
    init(syncClient: SyncClient, noteRepo: NoteRepository, syncRepo: SyncRepository, versionRepo: VersionRepository, attachmentRepo: AttachmentRepository, savedSearchRepo: SavedSearchRepository, key: SymmetricKey, sseClient: SSEClient? = nil, surroundings: SealedSurroundings = SealedSurroundings()) {
        self.syncClient = syncClient
        self.noteRepo = noteRepo
        self.syncRepo = syncRepo
        self.versionRepo = versionRepo
        self.attachmentRepo = attachmentRepo
        self.savedSearchRepo = savedSearchRepo
        self.conflictRepo = ConflictRepository(db: noteRepo.db)
        self.key = key
        connection = syncRepo.db.syncTurns.connection
        self.sseClient = sseClient ?? SSEClient(syncClient: syncClient)
        self.surroundings = surroundings
    }

    /// Set a handler called after SSE-triggered syncs complete.
    func setPostSyncHandler(_ handler: @escaping @Sendable (SyncChanges) async -> Void) {
        postSyncHandler = handler
    }

    /// Hear of a sync that failed and that nobody waits for, as the live updates began it.
    func setFailureHandler(_ handler: @escaping @Sendable (any Error) async -> Void) { failureHandler = handler }

    /// Set what saves text that is typed and not yet saved. Only a sealed sync calls it, before
    /// it decides about what a server has.
    func setUnsavedTextHandler(_ handler: @escaping @Sendable () async -> Void) {
        surroundings.saveUnsavedText = handler
    }

    // MARK: - Full Sync

    /// Run a full push-then-pull sync cycle. Returns the combined set of note
    /// ids the cycle touched so callers can refresh incrementally instead of
    /// reloading the whole vault.
    ///
    /// A push that fails doesn't stop the pull: otherwise one note the server
    /// refuses would keep this device from receiving anything. Its error is
    /// thrown once the pull is done.
    @discardableResult
    func sync() async throws -> SyncChanges {
        guard !isSyncing, !isShutDown else { return .skipped }
        if let retryNotBefore, Date() < retryNotBefore { return .skipped }
        isSyncing = true
        lastError = nil
        lastPulled = SyncChanges()

        defer { endTurn() }

        do {
            return try await syncInTurn()
        } catch {
            noteFailure(error)
            throw error
        }
    }

    /// The caller sees to it that no other sync runs.
    private func syncInTurn() async throws -> SyncChanges {
        if let changes = try await syncRepo.unlessJoined(syncToday) { changes } else { try await syncSealed() }
    }

    /// Version 1's, for a device that hasn't joined a sealed account.
    private func syncToday() async throws -> SyncChanges {
        await uploadPendingWrappedKey()
        var (changes, pushError) = await pushCapturingFailure()
        do {
            changes.merge(try await pull())
        } catch {
            await reportStoredBeforeFailure()
            throw pushError ?? error
        }
        changes.clockLooksWrong = clockLooksWrong
        try await finalise()
        await postSyncHandler?(changes)
        if let pushError { throw pushError }
        return changes
    }

    /// The first sync after setting up, with a word before each part of it. It
    /// waits for one that is running, as that may have begun before all was set up. Throws
    /// `CancellationError` if the service has been stopped by then.
    func syncAfterSetUp(_ isStarting: @Sendable (SetUpStep) async -> Void) async throws {
        await isStarting(.push)
        while isSyncing { try await Task.sleep(for: .milliseconds(50)) }
        guard !isShutDown else { throw CancellationError() }
        isSyncing = true
        defer { endTurn() }

        let today: Void? = try await syncRepo.unlessJoined {
            _ = try await push()
            await isStarting(.pull)
            _ = try await pull()
            await isStarting(.finish)
            try await finalise()
        }
        if today == nil {
            _ = try await syncSealed()
            await isStarting(.finish)
        }
    }

    enum SetUpStep: Sendable { case push, pull, finish }

    // MARK: - Sealed Sync

    /// `SealedSync`, for a device that has joined a sealed account. The caller sees to it that
    /// no other sync runs.
    private func syncSealed(pullsAll: Bool = false) async throws -> SyncChanges {
        let outcome = try await runSealed(pullsAll: pullsAll)
        if let error = outcome.error { throw error }
        return outcome.changes
    }

    private func sealedSync(hasPulled: @escaping @Sendable (Int, Int) -> Void = { _, _ in }) async throws -> SealedSync {
        guard let apiKey = await syncClient.apiKey else { throw SealedSyncStop.revoked }
        let endpoint = await syncClient.endpoint
        guard !isShutDown else { throw SealedSyncStop.locked }
        var surroundings = surroundings
        surroundings.hasStored = { [weak self] in await self?.handOver($0, hasNewConflicts: $1) }
        surroundings.hasPulled = hasPulled
        return try SealedSync(
            db: noteRepo.db, key: key, endpoint: endpoint, apiKey: apiKey, surroundings: surroundings, absentFiles: absentFiles
        )
    }

    private func runSealed(
        pullsAll: Bool = false, hasPulled: @escaping @Sendable (Int, Int) -> Void = { _, _ in }
    ) async throws -> SealedSyncOutcome {
        let sync = try await sealedSync(hasPulled: hasPulled)
        sealedSync = sync
        let outcome = await sync.run(pullsAll: pullsAll)
        sealedSync = nil
        sealedOutcome = outcome
        tooLarge = findTooLarge(heldBack: outcome.heldBack)
        if let wait = outcome.requestedWait { retryNotBefore = Date().addingTimeInterval(wait) }
        guard outcome.error == nil else { return outcome }

        // The stored one belongs to version 1's sync
        lastSyncAt = surroundings.now().iso8601
        await postSyncHandler?(.none)
        return outcome
    }

    /// Ask for one item again that couldn't be verified, in the turn of a sync. Nil if one is running.
    func fetchAgain(_ item: UnverifiedItem) async -> FetchedAgain? {
        guard !isSyncing else { return nil }
        guard !isShutDown, retryNotBefore.map({ $0 <= Date() }) ?? true else { return .failed }
        isSyncing = true
        defer { endTurn() }
        guard let sync = try? await sealedSync() else { return .failed }
        sealedSync = sync
        defer { sealedSync = nil }
        return await sync.fetchAgain(item)
    }

    /// So often the account can be given another key meanwhile, all of which the password opens, or this vault
    /// another password.
    private static let joinTries = 3

    /// Join the sealed account that this device is connected to, or go on with that. `password` is the one that
    /// the account's key is wrapped with. It needn't be this vault's: that stays as it is, and this device then
    /// remembers that the two differ. It isn't kept. If a sync is running, this does nothing and says so.
    func join(password: String? = nil, watch: JoinWatch = JoinWatch()) async -> SealedJoinAnswer {
        await join(by: .password(password), watch)
    }

    /// Join with the key that this device has given the account: its first one, or that of a move. With this
    /// vault's `password`, the server is first given the key under that, if it has it under an earlier one of
    /// this device's. Without it, that is left to what the change of the password has stored, or the two are
    /// taken to differ: for a key whose password on the server nobody here knows.
    func joinWithOwnKey(password: String? = nil, watch: JoinWatch = JoinWatch()) async -> SealedJoinAnswer {
        await join(by: .ownKey(password: password), watch)
    }

    private func join(by means: SealedJoiner.Means, _ watch: JoinWatch) async -> SealedJoinAnswer {
        let isIn = { [syncRepo] in (try? syncRepo.isJoined()) == true }
        guard !isShutDown else { return .stopped(.sync(.locked), isIn: isIn(), sync: nil) }
        guard !isSyncing else { return .syncIsRunning(isIn: isIn()) }
        if let wait = retryNotBefore?.timeIntervalSinceNow, wait > 0 {
            return .stopped(.sync(.busy(retryAfter: wait)), isIn: isIn(), sync: nil)
        }
        isSyncing = true
        lastError = nil
        defer { endTurn() }
        return await joinInTurn(by: means, watch)
    }

    private func joinInTurn(by means: SealedJoiner.Means, _ watch: JoinWatch = JoinWatch()) async -> SealedJoinAnswer {
        let isIn = { [syncRepo] in (try? syncRepo.isJoined()) == true }
        do {
            for tries in 1...Self.joinTries {
                // A new one each time, as the password and the key that it was made with can be others by now
                let vault = try await sealedVault()
                let joiner = SealedJoiner(vault: vault, passes: surroundings.passes)
                guard try joiner.hasUser() else { return .stopped(.unknownUser, isIn: isIn(), sync: nil) }
                let standing = try await vault.readSituation()
                if standing.situation != .current || !joiner.canReadKey() {
                    do {
                        switch try await joiner.enter(by: means, standing) {
                        case nil: break
                        case .needsPassword(let hasOwnKey): return .needsPassword(hasOwnKey: hasOwnKey, isIn: isIn())
                        // For the key before this one it was right
                        case .wrongPassword(let hasOwnKey):
                            return tries > 1 && isIn() ? .needsPassword(hasOwnKey: hasOwnKey, isIn: true)
                                : .wrongPassword(hasOwnKey: hasOwnKey, isIn: isIn())
                        case .stopped(let stop): return .stopped(stop, isIn: isIn(), sync: nil)
                        }
                    } catch is VaultLockChanged {
                        continue
                    } catch is SealedJoiner.KeyIsAnother {
                        continue
                    }
                }
                await watch.hasEntered()
                let outcome = try await runSealed(hasPulled: watch.hasPulled)
                if outcome.stop == .needsKey, tries < Self.joinTries { continue }
                if outcome.stop == .needsKey {
                    let hasOwnKey = (try? await vault.readSituation()).flatMap(joiner.ownKey) != nil
                    return .needsPassword(hasOwnKey: hasOwnKey, isIn: isIn())
                }
                return try answer(after: outcome)
            }
            return .stopped(.sync(.moving), isIn: isIn(), sync: nil)
        } catch is SyncIsRunning {
            return .syncIsRunning(isIn: isIn())
        } catch {
            noteFailure(error)
            return .stopped(SealedJoinStop(error), isIn: isIn(), sync: nil)
        }
    }

    private func answer(after outcome: SealedSyncOutcome) throws -> SealedJoinAnswer {
        if let error = outcome.error { noteFailure(error) }
        let isIn = try syncRepo.isJoined()
        guard try isIn && !syncRepo.isComparing() else {
            let stop = outcome.error.map(SealedJoinStop.init) ?? .sync(.left)
            return .stopped(stop, isIn: isIn, sync: outcome)
        }
        return .joined(outcome, passwordDiffers: try syncRepo.keyMark() == .changedElsewhere)
    }

    // MARK: - Moving an account

    /// Move the account that this device is connected to, or go on with that: see `MoveOptions` and `MoveResult`.
    /// Call it again after whatever it says, with what it asks for. It holds the turn of a sync all the while, so
    /// if one is running, this does nothing and says so. Cancelling the task that waits for it is `stopMove`.
    func runMove(_ options: MoveOptions) async -> MoveOutcome {
        func ends(_ result: MoveResult) -> MoveOutcome { MoveOutcome(result: result, copiedNoteIds: []) }
        return await inMovesTurn(options, isBusy: ends(.syncIsRunning), stopped: { ends(.stopped($0, mayBeDone: false)) }) { await $0.run() }
    }

    /// End a move and delete its copy, or what is left of it here. `moveId` is as `SyncRepository.moveRecord` has it. A
    /// `runMove` that is under way has to be stopped first. This can be stopped too, and says as that does when it waits.
    func giveUpMove(_ moveId: String, onWaiting: @escaping @Sendable (TimeInterval?) -> Void = { _ in }) async -> GiveUpResult {
        let none = MoveOptions(purpose: .upgrade, password: "", onWaiting: onWaiting)
        return await inMovesTurn(none, isBusy: .syncIsRunning, stopped: { .stopped($0) }) { await $0.giveUp(moveId) }
    }

    /// The person's stop. Nothing is given up. A commit that has been sent is waited for, as what came of it has
    /// to be known.
    func stopMove() { move?.stop(.person) }

    private func inMovesTurn<Result: Sendable>(
        _ options: MoveOptions, isBusy: Result, stopped: (MoveStop) -> Result, _ run: @escaping @Sendable (SealedMove) async -> Result
    ) async -> Result {
        guard !isShutDown else { return stopped(.sync(.locked)) }
        guard !isSyncing else { return isBusy }
        if let wait = retryNotBefore?.timeIntervalSinceNow, wait > 0 { return stopped(.sync(.busy(retryAfter: wait))) }
        isSyncing = true
        lastError = nil
        defer { endTurn() }

        guard let apiKey = await syncClient.apiKey else { return stopped(.sync(.revoked)) }
        let endpoint = await syncClient.endpoint
        guard !isShutDown else { return stopped(.sync(.locked)) }
        let moving = SealedMove(SealedMove.Around(
            db: syncRepo.db, key: key, endpoint: endpoint, apiKey: apiKey, surroundings: surroundings,
            finishPasswordChange: { [weak self] in await self?.uploadPendingWrappedKey() },
            sync: { [weak self] in _ = try? await self?.syncInTurn() },
            join: { [weak self] in await self?.joinInTurn(by: $0) ?? .stopped(.sync(.locked), isIn: false, sync: nil) },
            hasCopied: { [weak self] in await self?.handOver(SyncChanges(updatedIds: Set($0)), hasNewConflicts: false) }
        ), options)
        move = moving.stopper
        defer { move = nil }
        // By itself, as whoever waits for it may go: then it's stopped as it has to be, and not in the middle of a commit
        let running = Task { await run(moving) }
        return await withTaskCancellationHandler { await running.value } onCancel: { moving.stopper.stop(.person) }
    }

    /// Where this device's account stands, and its key, joined or not. It asks the server nothing by itself.
    func sealedVault() async throws -> SealedVaultService {
        guard let apiKey = await syncClient.apiKey else { throw SealedSyncStop.revoked }
        let endpoint = await syncClient.endpoint
        guard !isShutDown else { throw SealedSyncStop.locked }
        return SealedVaultService(
            db: syncRepo.db, key: key,
            client: SealedClient(endpoint: endpoint, apiKey: apiKey, configuration: surroundings.configuration)
        )
    }

    /// The account's files, for what asks for one outside a sync.
    func sealedFiles() async throws -> SealedFiles {
        guard let apiKey = await syncClient.apiKey else { throw SealedSyncStop.revoked }
        let endpoint = await syncClient.endpoint
        guard !isShutDown else { throw SealedSyncStop.locked }
        let (joining, keys) = try syncRepo.joinedAccount(key: key)
        return SealedFiles(
            client: SealedClient(
                endpoint: endpoint, apiKey: apiKey, generation: joining.generation, keys: keys,
                configuration: surroundings.configuration
            ),
            joining: joining
        )
    }

    /// As `findTooLarge(notes:)`, going by what is held back.
    private func findTooLarge(heldBack: [HeldBackItem]) -> TooLargeToSync? {
        let items = heldBack.filter { $0.reason == HeldBackItem.tooLarge }
        let files = Set(items.filter { $0.kind == HeldBackItem.file }.map(\.id))
        let onNotes = files.isEmpty ? [] : (try? attachmentRepo.liveReferences(includingHistory: false)) ?? []
        var seen = Set<String>()
        let names = onNotes.filter { files.contains($0.id) && seen.insert($0.id).inserted }
            .map { AttachmentFilename.display(stored: $0.filename, key: key) }
        let notes = items.count { $0.kind == NoteRecord.kind }
        return names.isEmpty && notes == 0 ? nil : TooLargeToSync(attachments: names, notes: notes)
    }

    /// What a sealed sync has stored so far, which may be all that there will be of it.
    private func handOver(_ changes: SyncChanges, hasNewConflicts: Bool) async {
        if hasNewConflicts || !pendingConflicts.isEmpty { reloadConflicts() }
        var changes = changes
        changes.isFromFailedSync = true
        changes.hasNewConflicts = hasNewConflicts
        await postSyncHandler?(changes)
    }

    /// Hand over what a pull stored before it failed. The cursor is past those
    /// pages, so no later sync would: the list would keep the old copies, and a
    /// save from one would overwrite the edit that arrived. Nothing is handed over
    /// if nothing arrived, as reloading the vault whenever the device is offline
    /// would cost a lot.
    private func reportStoredBeforeFailure() async {
        guard !lastPulled.isEmpty else { return }
        var stored = lastPulled
        stored.isFromFailedSync = true
        await postSyncHandler?(stored)
    }

    /// A push that throws has still marked earlier batches synced, without
    /// reporting which, so the caller is told to reload.
    private func pushCapturingFailure() async -> (SyncChanges, Error?) {
        do {
            return (try await push(), nil)
        } catch {
            return (.fullReload, error)
        }
    }

    /// What `ask` gets, an answer or an error, unless this device has left the account meanwhile, or
    /// begun with it again. The app lets go of a sync that still waits, and what that one is told is
    /// about nothing that is here: this then throws `CancellationError`. Nothing more is asked either.
    private func whileConnected<Answer>(_ ask: () async throws -> Answer) async throws -> Answer {
        guard syncRepo.isStill(connection) else { throw CancellationError() }
        let answer: Result<Answer, Error>
        do { answer = .success(try await ask()) } catch { answer = .failure(error) }
        guard syncRepo.isStill(connection) else { throw CancellationError() }
        return try answer.get()
    }

    /// How far ahead of its clock the server lets a time be (docs/sync-protocol.md).
    private static let clockTolerance: TimeInterval = 24 * 60 * 60

    /// The server skips anything dated over a day ahead of it, and says so only
    /// in `errors`, which aren't for parsing. So this looks at what it answered
    /// nothing about and compares those times with the server's clock, because
    /// the device's own clock is the one in doubt.
    private var clockLooksWrong: Bool {
        guard let limit = lastServerTime?.addingTimeInterval(Self.clockTolerance) else { return false }
        return unansweredTimes.contains { time in
            Date(iso8601: time).map { $0 > limit } ?? false
        }
    }

    private func noteFailure(_ error: Error) {
        lastError = error.localizedDescription
        if let wait = (error as? SyncClientError)?.requestedWait ?? (error as? SealedSyncStop)?.requestedWait {
            retryNotBefore = Date().addingTimeInterval(wait)
        }
    }

    /// A key a password change left waiting. Failing here isn't a failed sync:
    /// it stays queued, and the rest of the cycle doesn't need it.
    private func uploadPendingWrappedKey() async {
        do {
            try await EnvelopeService.flushPendingWrappedKey(syncClient: syncClient, syncRepo: syncRepo)
        } catch {
            Log.debug("[Sync] couldn't upload the wrapped key a password change left waiting: \(error)")
        }
    }

    /// Note the time of the last completed pull. Called after push + pull.
    func finalise() async throws {
        lastSyncAt = try syncRepo.getMetadata()?.lastSyncAt
    }

    // MARK: - Push

    /// Notes per push request. Large pending batches (e.g. after being
    /// offline for days) are split into sequential chunks of this size —
    /// each chunk's acceptances are durably marked (`markSynced`) before the
    /// next chunk is sent, so a connection that drops mid-batch only loses
    /// the unsent tail instead of the whole push (jottery-l9dt).
    static let pushChunkSize = 50

    /// Most bytes of notes and blobs per push request. The server's per-request
    /// upload limit defaults to 5 MB, and a push over it fails with nothing
    /// written. A limit set lower than this is handled by `push()` splitting
    /// the batch when it's refused.
    static let pushByteBudget = 4 * 1024 * 1024

    /// Pure chunking arithmetic, split out for testability: split `records`
    /// into consecutive groups of at most `size` records and `maxBytes` bytes,
    /// preserving order. A record over `maxBytes` gets a group to itself.
    static func chunked(
        _ records: [NoteRecord],
        size: Int,
        maxBytes: Int = .max,
        bytes: (NoteRecord) -> Int = { _ in 0 }
    ) -> [[NoteRecord]] {
        guard !records.isEmpty else { return [] }
        guard size > 0 else { return [records] }
        var chunks: [[NoteRecord]] = []
        var current: [NoteRecord] = []
        var currentBytes = 0
        for record in records {
            let recordBytes = bytes(record)
            if !current.isEmpty, current.count >= size || currentBytes + recordBytes > maxBytes {
                chunks.append(current)
                current = []
                currentBytes = 0
            }
            current.append(record)
            currentBytes += recordBytes
        }
        chunks.append(current)
        return chunks
    }

    /// Roughly what pushing `record` adds to a request, as the server counts it.
    private func pushBytes(of record: NoteRecord) -> Int {
        let blobIds = Self.decodeAttachments(record.attachments).map(\.data)
        let blobSizes = (try? attachmentRepo.uploadSizes(ids: blobIds)) ?? [:]
        return record.content.utf8.count + record.tags.utf8.count
            + blobSizes.values.reduce(0) { $0 + Self.base64Length($1) }
    }

    /// Whether every record's attachment list could be read, and so is safe
    /// to call complete. An unreadable one goes up as an empty list, and the
    /// server mustn't take that to mean the attachments are gone.
    private static func attachmentListsAreComplete(_ records: [NoteRecord]) -> Bool {
        records.allSatisfy {
            (try? JSONDecoder().decode([AttachmentRef].self, from: Data($0.attachments.utf8))) != nil
        }
    }

    /// Build sync-format notes for a batch of records (the full push set or
    /// a single chunk of it).
    private func buildSyncNotes(for records: [NoteRecord]) -> [SyncNote] {
        records.map { record in
            // Decrypt tags from single blob, then encrypt each tag individually
            // for the sync format (web expects individually encrypted tags).
            let tagsArray: [String] = Self.storageTagsToSyncTags(record.tags, key: key)

            let attachments = Self.decodeAttachments(record.attachments).withoutExtra

            let hashChain: [String]?
            if let chainStr = record.hashChain, let data = chainStr.data(using: .utf8) {
                hashChain = try? JSONDecoder().decode([String].self, from: data)
            } else {
                hashChain = nil
            }

            return SyncNote(
                id: record.id,
                createdAt: record.createdAt,
                modifiedAt: record.modifiedAt,
                content: record.content,
                tags: tagsArray,
                attachments: attachments,
                pinned: record.pinned,
                archived: record.archived,
                archivedAt: record.archivedAt,
                locked: record.locked,
                lockedAt: record.lockedAt,
                deleted: record.deleted,
                deletedAt: record.deletedAt,
                version: record.version,
                wordWrap: record.wordWrap,
                syntaxLanguage: record.syntaxLanguage,
                showPreview: record.showPreview,
                color: record.color,
                contentHash: record.contentHash,
                parentHash: record.parentHash,
                hashChain: hashChain
            )
        }
    }

    /// Gather version snapshots for a batch of records.
    private func buildSyncVersions(for records: [NoteRecord]) throws -> [SyncNoteVersion] {
        var syncVersions: [SyncNoteVersion] = []
        for record in records {
            let versions = try versionRepo.getVersionsToPush(noteId: record.id)
            for ver in versions {
                // Convert storage-format tags to sync-format for the version
                let verSyncTags = Self.storageTagsToSyncTags(ver.tags, key: key)
                syncVersions.append(SyncNoteVersion(
                    versionKey: ver.versionKey,
                    noteId: ver.noteId,
                    version: ver.version,
                    createdAt: ver.createdAt,
                    syncedAt: ver.syncedAt,
                    content: ver.content,
                    tags: verSyncTags,
                    attachments: Self.decodeAttachments(ver.attachments).withoutExtra,
                    syntaxLanguage: ver.syntaxLanguage,
                    wordWrap: ver.wordWrap,
                    showPreview: ver.showPreview,
                    color: ver.color,
                    reason: ver.reason,
                    contentHash: ver.contentHash,
                    parentHash: ver.parentHash
                ))
            }
        }
        return syncVersions
    }

    /// Gather the blobs a batch of notes needs to send (deduplicated within the
    /// batch). Only blobs the server isn't known to hold: sending them all on
    /// every edit could put a note over the server's limit for good. A blob it
    /// lost anyway comes back through `attachmentWarnings`.
    ///
    /// Blobs that would take the push past `budget` are `deferred`, named by
    /// the id they're stored under: the note goes without them, and
    /// `pushOwedBlobs` sends them afterwards.
    /// Use ref.id as the SyncAttachment ID — the server's attachments_data.id
    /// is a FK to attachments_meta.id, so they must match.
    private func buildSyncAttachments(
        for notes: [SyncNote], budget: Int
    ) throws -> (blobs: [SyncAttachment], deferred: Set<String>) {
        let sizes = try attachmentRepo.uploadSizes(ids: notes.flatMap { $0.attachments.map(\.data) })
        guard !sizes.isEmpty else { return ([], []) }
        let owed = Set(try attachmentRepo.owedSizes().map(\.id))

        var blobs: [SyncAttachment] = []
        var deferred = Set<String>()
        var seen = Set<String>()
        var bytes = 0
        for note in notes {
            for ref in note.attachments {
                // A blob that's missing here too is no reason to hold the
                // note back: the server warns if it has no copy either.
                guard seen.insert(ref.id).inserted, let size = sizes[ref.data].map(Self.base64Length) else { continue }
                // An owed blob isn't sent for a note in the bin (see `sendableOwedBlobs`).
                if bytes + size > budget || refusedBlobs.contains(ref.data)
                    || (note.deleted && owed.contains(ref.data)) {
                    deferred.insert(ref.data)
                    continue
                }
                do {
                    guard let data = try attachmentRepo.getBlobToUpload(id: ref.data) else { continue }
                    blobs.append(SyncAttachment(id: ref.id, data: data.base64EncodedString()))
                    bytes += size
                } catch {
                    Log.debug("[Sync] push: attachment \(ref.id) (note \(note.id)) could not be read (\(error)) — pushing note without it")
                }
            }
        }
        return (blobs, deferred)
    }

    /// What `bytes` come to in a request.
    private static func base64Length(_ bytes: Int) -> Int {
        (bytes + 2) / 3 * 4
    }

    /// Owed blobs that a note outside the bin, or its history, still refers to.
    /// Checked when they're about to go, because a note can lose an attachment in
    /// more ways than a push: an edit, a pull or a resolved conflict. A note in
    /// the bin still owes its blobs, in case it's restored.
    private func sendableOwedBlobs() throws -> [(ref: AttachmentRef, bytes: Int)] {
        let owed = try attachmentRepo.owedSizes()
        guard !owed.isEmpty else { return [] }
        let live = Dictionary(
            try attachmentRepo.liveReferences().map { ($0.data, $0) }, uniquingKeysWith: { first, _ in first }
        )
        return owed.compactMap { blob in live[blob.id].map { (ref: $0, bytes: Self.base64Length(blob.bytes)) } }
    }

    /// Send the blobs that didn't fit with their notes, or that the server has
    /// lost, in pushes of their own. No client is told the server's limit, so a
    /// push refused as too large is tried again at half its size.
    ///
    /// Blobs refused even alone go into `refusedBlobs`. They stay owed, in case
    /// the limit is raised.
    private func pushOwedBlobs() async throws {
        var queue = try sendableOwedBlobs().filter { !refusedBlobs.contains($0.ref.data) }
        var budget = Self.pushByteBudget

        while !queue.isEmpty {
            var group: [(ref: AttachmentRef, bytes: Int)] = []
            var blobs: [SyncAttachment] = []
            var bytes = 0
            while let next = queue.first, group.isEmpty || bytes + next.bytes <= budget {
                queue.removeFirst()
                // Gone since the queue was read, so there's nothing to send.
                guard let data = try attachmentRepo.getBlobToUpload(id: next.ref.data) else { continue }
                group.append(next)
                blobs.append(SyncAttachment(id: next.ref.id, data: data.base64EncodedString()))
                bytes += next.bytes
            }
            guard !group.isEmpty else { break }

            do {
                let request = SyncPushRequest(notes: [], attachments: blobs, versions: [])
                _ = try await whileConnected { try await syncClient.push(request) }
                try attachmentRepo.markUploaded(ids: group.map(\.ref.data))
                Log.debug("[Sync] push: sent \(group.count) attachment(s) by themselves")
            } catch SyncClientError.httpError(let status, _) where status == 413 {
                if group.count > 1 {
                    budget = bytes / 2
                    queue.insert(contentsOf: group, at: 0)
                } else {
                    Log.debug("[Sync] push: attachment \(group[0].ref.id) is over the server's limit — leaving it behind")
                    refusedBlobs.insert(group[0].ref.data)
                }
            }
        }
    }

    /// What the server won't take for its size, by the names the user knows.
    /// Attachments of a note in the bin aren't mentioned, as none is due to go,
    /// nor are those only history holds: the user has already taken them off.
    private func findTooLarge(notes: Int) -> TooLargeToSync? {
        let blobs = refusedBlobs.isEmpty ? [] : (try? sendableOwedBlobs()) ?? []
        let onNotes = blobs.isEmpty
            ? [] : Set(((try? attachmentRepo.liveReferences(includingHistory: false)) ?? []).map(\.data))
        let names = blobs.filter { refusedBlobs.contains($0.ref.data) && onNotes.contains($0.ref.data) }
            .map { AttachmentFilename.display(stored: $0.ref.filename, key: key) }
        return names.isEmpty && notes == 0 ? nil : TooLargeToSync(attachments: names, notes: notes)
    }

    /// Push locally-changed notes/attachments/versions/deletions/saved
    /// searches to the server. Returns the set of note ids this push wrote
    /// to locally (accepted notes get `markSynced` — new `syncedAt`/version —
    /// even though content is unchanged) so callers can refresh incrementally.
    ///
    /// The first sync with an account sends every note, whether or not anything in
    /// it is unsent. Later ones send `listNeedingSync()`.
    ///
    /// Sends the notes in sequential batches limited by note count
    /// and bytes (versions ride with their note, and so do the blobs that
    /// fit). Each batch's response is fully processed — `markSynced`, version
    /// snapshots, owed blobs, conflict queuing — before the next batch
    /// is sent, so a mid-batch network failure leaves already-accepted
    /// batches durably marked instead of losing the whole push. A failed
    /// batch throws and aborts the rest, except that one the server says is
    /// too large is split, so a note it can't take is left behind and the
    /// others still go. `tooLarge` then says what was. Deletions and saved
    /// searches go in requests of their own, so they don't wait for a note to
    /// change. Blobs still owed go last, once the notes they belong to are there.
    @discardableResult
    func push() async throws -> SyncChanges {
        var changes = SyncChanges()
        guard try !syncRepo.isJoined() else { return changes }
        unansweredTimes = []
        // Not marked for it, though: a mark says there's an edit, which outlasts a
        // deletion made elsewhere, and these may have come out of a backup.
        let settled = try syncRepo.getMetadata()?.lastSyncAt == nil ? noteRepo.listSettled() : []
        undelivered = Set(settled.map(\.id))
        let records = try noteRepo.listNeedingSync() + settled
        let deletions = try syncRepo.getPendingDeletions()
        let savedSearchRecords = try savedSearchRepo.listNeedingSync()
        Log.debug("[Sync] push: \(records.count) notes, \(deletions.count) deletions, \(savedSearchRecords.count) saved searches")
        guard try !records.isEmpty || !deletions.isEmpty || !savedSearchRecords.isEmpty
            || !sendableOwedBlobs().isEmpty else {
            tooLarge = nil
            return changes
        }

        // Guard against clobbering an edit made while the push was in
        // flight: markSynced only clears needs_sync if modified_at still
        // matches the snapshot that was actually pushed (captured here,
        // before any chunk is sent).
        let pushed = Dictionary(uniqueKeysWithValues: records.map { ($0.id, $0) })

        let bytesById = Dictionary(uniqueKeysWithValues: records.map { ($0.id, pushBytes(of: $0)) })
        var queue = Self.chunked(
            records, size: Self.pushChunkSize, maxBytes: Self.pushByteBudget, bytes: { bytesById[$0.id] ?? 0 }
        )
        var notesTooLarge = 0
        var quotaReached = false
        // Also when something later fails: these were still refused.
        defer { tooLarge = findTooLarge(notes: notesTooLarge) }

        while !queue.isEmpty, !quotaReached {
            let batch = queue.removeFirst()
            do {
                try await pushBatch(batch, pushed: pushed, changes: &changes)
            } catch SyncClientError.httpError(let status, _) where status == 413 {
                if batch.count > 1 {
                    let middle = batch.count / 2
                    queue.insert(contentsOf: [Array(batch[..<middle]), Array(batch[middle...])], at: 0)
                } else {
                    Log.debug("[Sync] push: note \(batch[0].id) is over the server's limit — leaving it behind")
                    notesTooLarge += 1
                }
            } catch SyncClientError.storageQuotaExceeded {
                quotaReached = true
            }
        }

        // A push that only deletes works at the quota too, which is how the
        // user makes room, so deletions go up on their own.
        if !deletions.isEmpty {
            try await pushDeletions(deletions)
        }
        if !savedSearchRecords.isEmpty, !quotaReached {
            try await pushSavedSearches(savedSearchRecords)
        }
        if !quotaReached {
            do {
                try await pushOwedBlobs()
            } catch SyncClientError.storageQuotaExceeded {
                quotaReached = true
            }
        }

        try syncRepo.updateLastPush(at: Date().iso8601, ifStill: connection)
        if quotaReached { throw SyncClientError.storageQuotaExceeded }
        return changes
    }

    /// Send one batch of notes and act on what the server says about it. Blobs
    /// that don't fit in `blobBudget` alongside the notes are owed once the
    /// server has accepted their note. A single note too large with its blobs
    /// goes without them.
    private func pushBatch(
        _ batch: [NoteRecord],
        blobBudget: Int = SyncService.pushByteBudget,
        pushed: [String: NoteRecord],
        changes: inout SyncChanges
    ) async throws {
        let syncNotes = buildSyncNotes(for: batch)
        let (blobs, deferred) = try buildSyncAttachments(
            for: syncNotes, budget: blobBudget - syncNotes.reduce(0) { $0 + $1.content.utf8.count }
        )
        let sentBlobs = Set(blobs.map(\.id))
        let request = SyncPushRequest(
            notes: syncNotes,
            attachments: blobs,
            versions: try buildSyncVersions(for: batch),
            attachmentsAuthoritative: Self.attachmentListsAreComplete(batch) ? true : nil
        )

        let response: SyncPushResponse
        do {
            response = try await whileConnected { try await syncClient.push(request) }
        } catch SyncClientError.httpError(let status, _) where status == 413 && batch.count == 1 && !blobs.isEmpty {
            return try await pushBatch(batch, blobBudget: 0, pushed: pushed, changes: &changes)
        }
        Log.debug("[Sync] push: \(syncNotes.count) notes: accepted=\(response.accepted.count), rejected=\(response.rejected.count), errors=\(response.errors ?? [])")
        let now = Date().iso8601

        // Mark accepted notes as synced and create version snapshots. The server
        // only gets to speak for notes this batch actually sent.
        let inBatch = Set(batch.map(\.id))
        var acceptedRefs: [String: [AttachmentRef]] = [:]
        for accepted in response.accepted where inBatch.contains(accepted.id) {
            do {
                let sent = pushed[accepted.id]
                let refs = Self.decodeAttachments(sent?.attachments ?? "[]")
                acceptedRefs[accepted.id] = refs
                // First, so that a note never counts as synced with a blob forgotten.
                try attachmentRepo.markOwed(ids: refs.map(\.data).filter(deferred.contains))
                try settleConflict(id: accepted.id, syncedAt: now)
                try noteRepo.markSynced(
                    id: accepted.id,
                    syncedAt: accepted.syncedAt.flatMap { SyncValidation.isTimestamp($0) ? $0 : nil } ?? now,
                    serverVersion: accepted.serverVersion,
                    ifModifiedAt: sent?.modifiedAt,
                    pushedHash: sent?.contentHash
                )
                changes.updatedIds.insert(accepted.id)
                if var taken = sent {
                    taken.version = accepted.serverVersion ?? taken.version
                    try versionRepo.createVersion(ofTaken: taken, key: key)
                }
            } catch {
                Log.debug("[Sync] push: failed to mark accepted note \(accepted.id): \(error)")
            }
        }
        try syncRepo.clearUnreadable(kind: NoteRecord.kind, ids: Array(acceptedRefs.keys))
        // A blob for a note that wasn't accepted is ignored by the server.
        try attachmentRepo.markUploaded(
            ids: acceptedRefs.values.joined().filter { sentBlobs.contains($0.id) }.map(\.data)
        )

        // The server has these notes but not all their blobs, whether deferred
        // above or lost since. Any this device holds are owed.
        for warning in response.attachmentWarnings ?? [] {
            let missing = (acceptedRefs[warning.noteId] ?? []).filter { warning.attachmentIds.contains($0.id) }
            Log.debug("[Sync] push: server has no data for \(warning.attachmentIds.count) attachment(s) of note \(warning.noteId)")
            try attachmentRepo.markOwed(ids: missing.map(\.data))
        }

        // Handle rejected (conflicts) — queue for user resolution
        for rejected in response.rejected where inBatch.contains(rejected.id) {
            // One whose other side can't be read has a chance of one that can
            guard !pendingConflicts.contains(where: { $0.id == rejected.id && !$0.serverUnreadable }),
                  let record = try noteRepo.getRaw(id: rejected.id) else { continue }
            // Once this service has been stopped, the change can be the user settling
            // this very conflict in the next one. The note's next push says. Taking the
            // server's side moves the hash and not the date, and a flag the date alone.
            if isShutDown, let sent = pushed[rejected.id],
               record.modifiedAt != sent.modifiedAt || record.contentHash != sent.contentHash { continue }

            if !record.needsSync {
                // Sent only because this is the first sync. If the server's copy grew
                // out of this one, the pull brings it. If not, this one can hold an
                // edit from before a backup, and has to last as long as any other.
                if let hash = record.contentHash, rejected.serverHashChain?.contains(hash) == true { continue }
                try noteRepo.markNeedingSync(ids: [rejected.id], key: key)
            }

            // Decrypt local content for display
            let local = Self.decryptNoteForDisplay(
                content: record.content, tags: record.tags, key: key
            )

            // Decrypt server content for display (tags are in sync format)
            let server = Self.decryptServerNoteForDisplay(
                content: rejected.serverContent, syncTags: rejected.serverTags, key: key
            )

            var conflict = ConflictInfo(
                id: rejected.id,
                localContent: local?.content ?? "",
                localTags: local?.tags ?? [],
                localModifiedAt: record.modifiedAt,
                localAttachments: Self.decodeAttachments(record.attachments),
                serverContent: server?.content ?? "",
                serverTags: server?.tags ?? [],
                serverModifiedAt: rejected.serverModifiedAt,
                serverEncryptedContent: rejected.serverContent,
                serverEncryptedTags: rejected.serverTags,
                serverVersion: rejected.serverVersion,
                serverAttachments: rejected.serverAttachments.withoutExtra,
                serverPinned: rejected.serverPinned,
                serverSyntaxLanguage: rejected.serverSyntaxLanguage,
                serverWordWrap: rejected.serverWordWrap,
                serverShowPreview: rejected.serverShowPreview,
                serverContentHash: rejected.serverContentHash,
                serverParentHash: rejected.serverParentHash,
                serverHashChain: rejected.serverHashChain,
                serverArchived: rejected.serverArchived,
                serverArchivedAt: rejected.serverArchivedAt,
                serverLocked: rejected.serverLocked,
                serverLockedAt: rejected.serverLockedAt,
                serverColor: rejected.serverColor,
                serverDeleted: rejected.serverDeleted,
                serverDeletedAt: rejected.serverDeletedAt,
                ancestor: ConflictAncestor.decrypted(
                    content: rejected.ancestorContent, tags: rejected.ancestorTags, key: key
                ),
                localUnreadable: local == nil,
                serverUnreadable: server == nil
            )
            conflict.offersBothDrawings = offersBothDrawings(conflict, over: record)
            try hold(conflict)
        }

        try applySkippedNotes(in: response, batch: batch, changes: &changes)
    }

    /// Act on the notes the server left out of `accepted` and `rejected`. Only
    /// what this batch sent counts: the server can't name other notes here.
    private func applySkippedNotes(
        in response: SyncPushResponse,
        batch: [NoteRecord],
        changes: inout SyncChanges
    ) throws {
        let answered = Set(response.accepted.map(\.id)).union(response.rejected.map(\.id))
        let deletedElsewhere = Set(response.skippedDeleted ?? []).subtracting(answered)
        undelivered.subtract(answered.union(deletedElsewhere).intersection(batch.map(\.id)))

        for record in batch where !answered.contains(record.id) {
            guard deletedElsewhere.contains(record.id) else {
                unansweredTimes += [
                    record.createdAt, record.modifiedAt, record.deletedAt, record.archivedAt, record.lockedAt,
                ].compactMap { $0 }
                continue
            }
            // When it was deleted isn't given, but what was sent wasn't later.
            try applyDeletion(of: record.id, at: record.modifiedAt, serverTime: nil, changes: &changes)
        }
    }

    /// Act on the server saying a note was deleted for good, at `deletedAt` or
    /// later. One with unsent changes stays, and goes up again.
    private func applyDeletion(
        of id: String, at statedTime: String, serverTime: Date?, changes: inout SyncChanges
    ) throws {
        // The server lets any edit beat a deletion it doesn't believe, over a day
        // ahead of its clock, and refuses a note dated after one. So its own time
        // stands in for that.
        var deletedAt = statedTime
        let latest = (serverTime ?? Date()).addingTimeInterval(Self.clockTolerance)
        if let stated = Date(iso8601: statedTime), stated > latest {
            deletedAt = (serverTime ?? Date()).iso8601
        }

        // A conflict is an edit the user hasn't decided about yet. The deletion may
        // not be listed again, so it's noted, and resolving the conflict dates the note.
        if var waiting = pendingConflicts.first(where: { $0.id == id }) {
            waiting.serverDeletedForGoodAt = deletedAt
            try hold(waiting)
        }
        switch try noteRepo.applyServerDeletion(id: id) {
        case .movedToBin:
            changes.deletedIds.insert(id)
            changes.removedByServerIds.insert(id)
        case .keptLocalEdit:
            Log.debug("[Sync] kept note \(id): its unsent change outranks a deletion elsewhere")
            guard !pendingConflicts.contains(where: { $0.id == id }) else { return }
            let date = Date.toOutlast(deletedAt)
            try noteRepo.rewrite(id: id) { stored, db in
                // Only an edit later than the deletion brings the note back.
                guard let stored, !Date.isLater(stored.modifiedAt, than: deletedAt) else { return [] }
                changes.updatedIds.insert(id)
                return [try bringingBack(stored, at: date, in: db)]
            }
        case .nothingToDo:
            break
        }
    }

    /// Send pending deletions.
    ///
    /// A deletion is done with once the server has answered, whatever it said.
    /// One it refused (`rejectedDeletions`, absent on an older server) lost to a
    /// newer edit, and the note comes back through a normal pull. Sending it
    /// again would only re-announce the note to every device on every push.
    private func pushDeletions(_ deletions: [(id: String, deletedAt: String)]) async throws {
        let request = SyncPushRequest(
            notes: [],
            attachments: [],
            versions: [],
            deletions: deletions.map { SyncDeletion(id: $0.id, deletedAt: $0.deletedAt) }
        )
        let response = try await whileConnected { try await syncClient.push(request) }
        if let refused = response.rejectedDeletions, !refused.isEmpty {
            Log.debug("[Sync] push: \(refused.count) deletion(s) refused: the notes have newer edits")
        }
        try syncRepo.clearDeletions(ids: deletions.map(\.id))
        try syncRepo.clearUnreadable(kind: NoteRecord.kind, ids: deletions.map(\.id))
    }

    private func pushSavedSearches(_ records: [SavedSearchRepository.SavedSearchRecord]) async throws {
        let syncSavedSearches = records.map { record in
            SyncSavedSearch(
                id: record.id,
                name: record.name,
                query: record.query,
                order: record.displayOrder,
                createdAt: record.createdAt,
                modifiedAt: record.modifiedAt,
                deleted: record.deleted,
                deletedAt: record.deletedAt,
                version: record.version
            )
        }
        let request = SyncPushRequest(notes: [], attachments: [], versions: [], savedSearches: syncSavedSearches)
        let response = try await whileConnected { try await syncClient.push(request) }

        // Searches are all this request holds, so an error means one was skipped.
        // Nothing says which, and sending them all again is harmless.
        if let errors = response.errors, !errors.isEmpty {
            Log.debug("[Sync] push: the server skipped saved searches: \(errors.count)")
            unansweredTimes += records.map(\.modifiedAt)
            return
        }

        let now = Date().iso8601
        try syncRepo.clearUnreadable(kind: SavedSearchRepository.SavedSearchRecord.kind, ids: records.map(\.id))
        for record in records {
            do {
                try savedSearchRepo.markSynced(id: record.id, syncedAt: now)
            } catch {
                Log.debug("[Sync] push: failed to mark saved search \(record.id) synced: \(error)")
            }
        }
    }

    // MARK: - Pull

    /// Changes per pull request.
    static let pullPageSize = 100

    /// A server that keeps saying there's more is stopped here. No real pull
    /// comes anywhere near this.
    static let maxPullPages = 100_000

    /// How far `lastSyncAt` is set back from the server's time. Only used if the
    /// server can't do cursors: a change stamped just before that time but
    /// committed just after would otherwise be missed. Applying is idempotent,
    /// so receiving something twice is harmless.
    static let pullOverlap: TimeInterval = 120

    /// Pull remote changes and apply them locally. Returns the set of note
    /// ids this pull wrote or removed, plus `fullReloadRequired` for any
    /// write this method can't attribute to a specific id (decrypt/DB
    /// failures, saved-search changes) — the conservative, always-correct
    /// fallback for `AppState.applySyncChanges`.
    @discardableResult
    func pull() async throws -> SyncChanges {
        guard try !syncRepo.isJoined() else { return .none }
        let metadata = try syncRepo.getMetadata()
        return try await runPull(
            cursor: metadata?.pullCursor ?? "",
            lastSyncAt: metadata?.lastSyncAt,
            knownAttachmentIds: try attachmentRepo.listBlobIds(),
            // Pulling by timestamp can have skipped changes without anyone
            // knowing, so the first time cursors work, start from the top.
            fullPullIfCursorsWork: metadata?.pullCursor == nil && metadata?.lastSyncAt != nil
        )
    }

    /// Pull every page, against a server with or without cursors: one with
    /// them answers with `nextCursor` and ignores `offset`, and an older one
    /// ignores `cursor` and goes by `offset`. Checked on every response, since
    /// a server can be rolled back or replaced.
    ///
    /// The cursor is saved after its page is applied, so a pull that stops
    /// partway picks up from there. `lastSyncAt` is saved once the pull is
    /// finished, with the time from the first page: the server's clock, and
    /// from before anything that arrived during the pull.
    private func runPull(
        cursor: String,
        lastSyncAt: String?,
        knownAttachmentIds: [String],
        fullPullIfCursorsWork: Bool
    ) async throws -> SyncChanges {
        var changes = SyncChanges()
        lastPulled = changes
        defer { lastPulled = changes }
        var request = SyncPullRequest(
            cursor: cursor,
            lastSyncAt: lastSyncAt,
            knownNoteIds: [],
            knownAttachmentIds: knownAttachmentIds,
            limit: Self.pullPageSize,
            offset: 0
        )
        var fullPullPending = fullPullIfCursorsWork
        var startedAt: Date?
        let pendingDeletions = Set(try syncRepo.getPendingDeletions().map(\.id))
        lastServerTime = nil

        for _ in 0..<Self.maxPullPages {
            let requestedAt = Date()
            let page = SyncValidation.sanitised(try await whileConnected { try await syncClient.pull(request) })
            try apply(page, skipping: pendingDeletions, changes: &changes)
            let serverTime = page.syncedAt.flatMap { Date(iso8601: $0) }
            lastServerTime = lastServerTime ?? serverTime
            startedAt = startedAt ?? serverTime ?? requestedAt

            let hasMore = page.hasMore ?? false
            if let nextCursor = SyncValidation.opaqueToken(page.nextCursor) {
                if fullPullPending {
                    fullPullPending = false
                    request.cursor = ""
                    request.lastSyncAt = nil
                    startedAt = nil
                    continue
                }
                try syncRepo.updatePullCursor(nextCursor, ifStill: connection)
                let advanced = nextCursor != request.cursor
                request.cursor = nextCursor
                // Only `hasMore` decides: a page can hold no notes at all and
                // still have more behind it. A cursor that doesn't move would
                // fetch the same page for ever.
                guard hasMore, advanced else { break }
            } else {
                try syncRepo.updatePullCursor(nil, ifStill: connection)
                let received = page.receivedNoteCount ?? page.notes.count
                request.offset = (request.offset ?? 0) + received
                // An older server pages by notes, so an empty page can't move on.
                guard hasMore, received > 0 else { break }
            }
        }

        let overlapped = (startedAt ?? Date()).addingTimeInterval(-Self.pullOverlap)
        // The next sync isn't a first one, and only sends what's queued.
        try noteRepo.markNeedingSync(ids: undelivered, key: key)
        undelivered = []
        try syncRepo.updateLastSync(at: overlapped.iso8601, ifStill: connection)
        try syncRepo.updateLastPull(at: Date().iso8601, ifStill: connection)
        return changes
    }

    /// Apply one validated page. Anything can arrive twice, so every step is
    /// idempotent. An entry that can't be used is skipped and the rest applied,
    /// but a database error stops the pull, so that the cursor doesn't move
    /// past a change that wasn't saved.
    private func apply(_ page: SyncPullResponse, skipping pendingDeletions: Set<String>, changes: inout SyncChanges) throws {
        let now = Date().iso8601

        // Process pulled notes and build attachment metadata lookup
        var attachmentMetadata: [String: AttachmentRef] = [:]
        for syncNote in page.notes {
            // Deleted here and not pushed yet: the server decides that one, and
            // if it refuses, the note comes back on a later pull.
            guard !pendingDeletions.contains(syncNote.id) else { continue }
            undelivered.remove(syncNote.id)
            guard isReadable(syncNote) || canTake(unreadable: syncNote) else {
                try syncRepo.recordUnreadable(kind: NoteRecord.kind, id: syncNote.id)
                changes.unreadableIds.insert(syncNote.id)
                continue
            }
            do {
                try processNote(syncNote, syncedAt: now, changes: &changes)
                // Index attachment refs by their blob ID (ref.data)
                for ref in syncNote.attachments {
                    attachmentMetadata[ref.data] = ref
                }
            } catch let error as DatabaseError {
                throw error
            } catch {
                Log.debug("[Sync] pull: failed to process note \(syncNote.id): \(error)")
                // Unclear whether processNote wrote before throwing —
                // don't risk a stale row, fall back to a full reload.
                changes.fullReloadRequired = true
            }
        }

        let readable = page.notes.map(\.id).filter { !changes.unreadableIds.contains($0) }
        try syncRepo.clearUnreadable(kind: NoteRecord.kind, ids: readable + (page.deletions ?? []).map(\.id))

        // Store pulled attachment blobs
        for syncAttachment in page.attachments {
            guard let blobData = Data(base64Encoded: syncAttachment.data) else { continue }
            let ref = attachmentMetadata[syncAttachment.id]
            try attachmentRepo.storeBlob(
                id: syncAttachment.id,
                mimeType: ref?.mimeType ?? "application/octet-stream",
                size: ref?.size ?? blobData.count,
                data: blobData,
                uploaded: true
            )
        }

        // Process deletions
        let serverTime = page.syncedAt.flatMap { Date(iso8601: $0) }
        for deletion in page.deletions ?? [] {
            undelivered.remove(deletion.id)
            try applyDeletion(of: deletion.id, at: deletion.deletedAt, serverTime: serverTime, changes: &changes)
        }

        // Store pulled version snapshots
        for syncVersion in page.versions {
            do {
                // Never over one this device holds. A version key is only unique
                // per client, so a match can be someone else's revision, and the
                // server keeps whichever it heard first (R2-076).
                try versionRepo.insertIfAbsent(NoteVersionRecord(
                    versionKey: syncVersion.versionKey,
                    noteId: syncVersion.noteId,
                    version: syncVersion.version,
                    createdAt: syncVersion.createdAt,
                    syncedAt: syncVersion.syncedAt,
                    content: syncVersion.content,
                    tags: try Self.syncTagsToStorageTags(syncVersion.tags, key: key),
                    attachments: Self.encodeAttachments(syncVersion.attachments.withoutExtra),
                    syntaxLanguage: syncVersion.syntaxLanguage,
                    wordWrap: syncVersion.wordWrap,
                    showPreview: syncVersion.showPreview,
                    color: syncVersion.color,
                    reason: syncVersion.reason,
                    contentHash: syncVersion.contentHash,
                    parentHash: syncVersion.parentHash
                ))
            } catch let error as DatabaseError {
                throw error
            } catch {
                Log.debug("[Sync] pull: failed to store version \(syncVersion.versionKey): \(error)")
            }
        }

        // Process pulled saved searches. AppState.applySyncChanges only
        // refreshes the notes/archivedNotes lists, not `savedSearches` —
        // any saved-search change this pull carries needs the full
        // loadNotes() fallback to actually reach the UI.
        if let savedSearches = page.savedSearches, !savedSearches.isEmpty {
            changes.fullReloadRequired = true
            let kind = SavedSearchRepository.SavedSearchRecord.kind
            for remote in savedSearches {
                // The list leaves out one that can't be read, so nobody would see what became of the one here
                guard remote.deleted || canRead(remote.name) && canRead(remote.query) else {
                    try syncRepo.recordUnreadable(kind: kind, id: remote.id)
                    changes.unreadableIds.insert(remote.id)
                    continue
                }
                try syncRepo.clearUnreadable(kind: kind, ids: [remote.id])
                try savedSearchRepo.insertOrReplace(record: SavedSearchRepository.SavedSearchRecord(
                    id: remote.id,
                    name: remote.name,
                    query: remote.query,
                    displayOrder: remote.order,
                    createdAt: remote.createdAt,
                    modifiedAt: remote.modifiedAt,
                    syncedAt: now,
                    deleted: remote.deleted,
                    deletedAt: remote.deletedAt,
                    version: remote.version,
                    needsSync: false
                ))
            }
        }
    }

    private func canRead(_ text: String) -> Bool {
        (try? CryptoService.decryptText(CryptoService.parseEncryptedJSON(text), key: key)) != nil
    }

    private func isReadable(_ note: SyncNote) -> Bool { canRead(note.content) && note.tags.allSatisfy(canRead) }

    /// Whether a copy that can't be read, which may be under another key, or damaged, can be dealt with as any other:
    /// not if it would go over a good one, which may be in no history. That one stays, and the next copy that can be
    /// read is taken. A conflict is for the user, and says what can't be read.
    private func canTake(unreadable note: SyncNote) -> Bool {
        guard !pendingConflicts.contains(where: { $0.id == note.id }) else { return true }
        // With tags that don't open there's no row to be made of it
        guard let local = try? noteRepo.getRaw(id: note.id) else { return note.tags.allSatisfy(canRead) }
        switch Self.action(forPulled: note, local: local) {
        case .take: return !canRead(local.content) && note.tags.allSatisfy(canRead)
        case .keepLocal, .conflict: return true
        }
    }

    /// Build a NoteRecord from a SyncNote for local storage.
    ///
    /// Older builds could send filenames in plaintext. Those are encrypted on
    /// the way in, and the note queued for a push so the server's copy is
    /// replaced too. (A name is also made safe to use whenever it's read: see
    /// `AttachmentFilename`.)
    ///
    /// `local` is the row being replaced, for what only this device knows.
    private func buildNoteRecord(from syncNote: SyncNote, syncedAt: String, local: NoteRecord?) throws -> NoteRecord {
        let tagsString = try Self.syncTagsToStorageTags(syncNote.tags, key: key)
        let attachments = try AttachmentFilename.encryptingPlaintext(in: syncNote.attachments.withoutExtra, key: key)
        let attachmentsJSON = try JSONEncoder().encode(attachments.refs)
        let attachmentsString = String(data: attachmentsJSON, encoding: .utf8) ?? "[]"

        let hashChainStr: String?
        if let chain = syncNote.hashChain {
            hashChainStr = String(data: try JSONEncoder().encode(chain), encoding: .utf8)
        } else {
            hashChainStr = nil
        }

        return NoteRecord(
            id: syncNote.id,
            createdAt: syncNote.createdAt,
            modifiedAt: syncNote.modifiedAt,
            syncedAt: syncedAt,
            content: syncNote.content,
            tags: tagsString,
            attachments: attachmentsString,
            pinned: syncNote.pinned,
            archived: syncNote.archived,
            archivedAt: syncNote.archivedAt,
            locked: syncNote.locked ?? false,
            lockedAt: syncNote.lockedAt,
            deleted: syncNote.deleted,
            deletedAt: syncNote.deletedAt,
            version: syncNote.version,
            wordWrap: syncNote.wordWrap ?? true,
            syntaxLanguage: syncNote.syntaxLanguage ?? "markdown",
            // A note from the inbox was written by anyone with the inbox token,
            // and the server could otherwise switch its preview on.
            showPreview: local?.fromInbox == true ? false : syncNote.showPreview ?? false,
            color: syncNote.color,
            contentHash: syncNote.contentHash,
            parentHash: syncNote.parentHash,
            hashChain: hashChainStr,
            needsSync: attachments.changed,
            syncHash: syncNote.contentHash,
            // `deletedAt` is the server's to set: the purge goes by this instead.
            localDeletedAt: syncNote.deleted ? local?.localDeletedAt ?? syncedAt : nil,
            fromInbox: local?.fromInbox ?? false
        )
    }

    /// Build a ConflictInfo for a pull-side conflict.
    private func buildPullConflictInfo(localRecord: NoteRecord, syncNote: SyncNote) -> ConflictInfo {
        let local = Self.decryptNoteForDisplay(
            content: localRecord.content, tags: localRecord.tags, key: key
        )
        let server = Self.decryptServerNoteForDisplay(
            content: syncNote.content, syncTags: syncNote.tags, key: key
        )

        var conflict = ConflictInfo(
            id: syncNote.id,
            localContent: local?.content ?? "",
            localTags: local?.tags ?? [],
            localModifiedAt: localRecord.modifiedAt,
            localAttachments: Self.decodeAttachments(localRecord.attachments),
            serverContent: server?.content ?? "",
            serverTags: server?.tags ?? [],
            serverModifiedAt: syncNote.modifiedAt,
            serverEncryptedContent: syncNote.content,
            serverEncryptedTags: syncNote.tags,
            serverVersion: syncNote.version,
            serverAttachments: syncNote.attachments.withoutExtra,
            serverPinned: syncNote.pinned,
            serverSyntaxLanguage: syncNote.syntaxLanguage,
            serverWordWrap: syncNote.wordWrap,
            serverShowPreview: syncNote.showPreview,
            serverContentHash: syncNote.contentHash,
            serverParentHash: syncNote.parentHash,
            serverHashChain: syncNote.hashChain,
            serverArchived: syncNote.archived,
            serverArchivedAt: syncNote.archivedAt,
            serverLocked: syncNote.locked,
            serverLockedAt: syncNote.lockedAt,
            serverColor: syncNote.color,
            serverDeleted: syncNote.deleted,
            serverDeletedAt: syncNote.deletedAt,
            localUnreadable: local == nil,
            serverUnreadable: server == nil
        )
        conflict.offersBothDrawings = offersBothDrawings(conflict, over: localRecord)
        return conflict
    }

    /// Process a single note from a pull response. Any pull can deliver a note
    /// the client already has, so this has to be idempotent, and it must never
    /// overwrite a local edit that hasn't been pushed. See "Applying a pulled
    /// note" in docs/sync-protocol.md, which this follows.
    ///
    /// Every branch that writes a record inserts `syncNote.id` into
    /// `changes.updatedIds` — the conflict-detection branches (which only
    /// add to `pendingConflicts`) deliberately don't, since `resolveConflict`
    /// triggers its own full reload once the user resolves them.
    private func processNote(_ syncNote: SyncNote, syncedAt: String, changes: inout SyncChanges) throws {
        // A conflict counts as an edit that hasn't been sent, so the note here
        // stays as it is: it may be the only copy of the local side. The conflict
        // moves on to the newest server copy, though, because the pull won't
        // deliver this one again, and Keep Server has to take what's there now.
        if var waiting = pendingConflicts.first(where: { $0.id == syncNote.id }) {
            waiting.serverDeletedForGoodAt = nil
            if syncNote.contentHash != waiting.serverContentHash || waiting.serverUnreadable,
               let localRecord = try noteRepo.getRaw(id: syncNote.id) {
                waiting = buildPullConflictInfo(localRecord: localRecord, syncNote: syncNote)
            }
            // If it was settled meanwhile, this is a pulled note like any other
            if try hold(waiting) { return }
        }

        func take(replacing local: NoteRecord?) throws {
            try noteRepo.insertOrReplace(buildNoteRecord(from: syncNote, syncedAt: syncedAt, local: local))
            changes.updatedIds.insert(syncNote.id)
        }

        // Check for existing local note
        guard let localRecord = try noteRepo.getRaw(id: syncNote.id) else {
            // New note from server — no conflict
            try take(replacing: nil)
            return
        }

        switch Self.action(forPulled: syncNote, local: localRecord) {
        case .take:
            try take(replacing: localRecord)
        case .keepLocal:
            break
        case .conflict:
            try hold(buildPullConflictInfo(localRecord: localRecord, syncNote: syncNote))
        }
    }

    enum PulledNoteAction: Equatable {
        case take
        case keepLocal
        case conflict
    }

    /// What to do with a pulled note the client already has.
    static func action(forPulled remote: SyncNote, local: NoteRecord) -> PulledNoteAction {
        guard let remoteHash = remote.contentHash, let localHash = local.contentHash else {
            // Notes from before hash chains: only the timestamps can say.
            guard local.needsSync else { return .take }
            return Date.isLater(remote.modifiedAt, than: local.modifiedAt) ? .conflict : .keepLocal
        }

        // Same hash. The notes usually match, but not always: see
        // `differsDespiteEqualHash`. A local change waiting to go up wins, and
        // the next push carries it.
        if localHash == remoteHash {
            return !local.needsSync && differsDespiteEqualHash(local: local, remote: remote) ? .take : .keepLocal
        }

        guard local.needsSync else { return .take }

        // Older than the local edit, which has already seen it.
        if local.parentHash == remoteHash || decodeHashChain(local.hashChain).contains(remoteHash) {
            return .keepLocal
        }

        // Newer, and includes the local edit.
        if remote.parentHash == localHash || (remote.hashChain ?? []).contains(localHash) {
            return .take
        }

        // Diverged, even if the chains share an ancestor.
        return .conflict
    }

    private static func decodeHashChain(_ json: String?) -> [String] {
        guard let json else { return [] }
        return (try? JSONDecoder().decode([String].self, from: Data(json.utf8))) ?? []
    }

    /// Whether a note with the same content hash as the local one really is a
    /// different note. Delete, archive, pin, lock and attachment changes don't
    /// recompute the hash on every client, and older web clients restore a
    /// version without doing so, yet the server stores them all. Comparing
    /// hashes alone left those changes stuck on the device that made them,
    /// until a later edit elsewhere undid them. The hash covers the ciphertext,
    /// so different ciphertext can't be the same content.
    private static func differsDespiteEqualHash(local: NoteRecord, remote: SyncNote) -> Bool {
        local.content != remote.content
            || local.pinned != remote.pinned
            || local.archived != remote.archived
            || local.locked != (remote.locked ?? local.locked)
            || local.deleted != remote.deleted
            || Set(decodeAttachments(local.attachments).map(\.id)) != Set(remote.attachments.map(\.id))
    }

    // MARK: - Waiting Conflicts

    /// What an earlier launch, or the last service, left waiting. The note may have
    /// been edited since, so the local side is taken from it as it is now. The
    /// server's is opened again too: after a change of key it may be readable now.
    private func storedConflicts() -> [ConflictInfo] {
        do {
            return try conflictRepo.waiting(key: key).map { stored, note in
                var conflict = stored
                let local = Self.decryptNoteForDisplay(content: note.content, tags: note.tags, key: key)
                conflict.localContent = local?.content ?? ""
                conflict.localTags = local?.tags ?? []
                conflict.localModifiedAt = note.modifiedAt
                conflict.localAttachments = Self.decodeAttachments(note.attachments)
                conflict.localUnreadable = local == nil
                let server = Self.decryptServerNoteForDisplay(
                    content: conflict.serverEncryptedContent, syncTags: conflict.serverEncryptedTags, key: key
                )
                conflict.serverContent = server?.content ?? ""
                conflict.serverTags = server?.tags ?? []
                conflict.serverUnreadable = server == nil
                conflict.offersBothDrawings = offersBothDrawings(conflict, over: note)
                return conflict
            }
        } catch {
            // Their notes are still marked as changed, so the next push finds them.
            Log.debug("[Sync] The stored conflicts can't be read: \(error)")
            return []
        }
    }

    /// After something else has stored conflicts. One whose note has gone is only in
    /// memory, and can still be settled there.
    private func reloadConflicts() {
        let stored = storedConflicts()
        let kept = pendingConflicts.filter { waiting in
            guard !stored.contains(where: { $0.id == waiting.id }) else { return false }
            guard case .success(nil) = Result(catching: { try noteRepo.getRaw(id: waiting.id) }) else { return false }
            return true
        }
        pendingConflicts = stored + kept
    }

    /// Add `conflict` to those waiting, or put it in place of the one for its note.
    ///
    /// Returns false if that one has been settled meanwhile, and forgets it. A service
    /// that was stopped during a sync finishes it, while the user settles the conflict
    /// in the one that came after.
    @discardableResult
    private func hold(_ conflict: ConflictInfo) throws -> Bool {
        let index = pendingConflicts.firstIndex { $0.id == conflict.id }
        guard try conflictRepo.save(conflict, isKnown: index != nil, key: key) else {
            pendingConflicts.removeAll { $0.id == conflict.id }
            return false
        }
        if let index {
            pendingConflicts[index] = conflict
        } else {
            pendingConflicts.append(conflict)
        }
        return true
    }

    /// `NoteRepository.rewrite`, with the note's conflict ending in the same
    /// transaction.
    private func endConflict(
        over id: String, _ changes: (NoteRecord?, Database) throws -> [NoteRecord]
    ) throws {
        try noteRepo.rewrite(id: id) { stored, db in
            let records = try changes(stored, db)
            try ConflictRepository.remove(noteId: id, in: db)
            return records
        }
        pendingConflicts.removeAll { $0.id == id }
    }

    // MARK: - Conflict Resolution

    /// Resolve a conflict with the given strategy. `unsavedEdit` is an edit the
    /// editor can't save to the note any more. It's part of the local side: Keep
    /// Mine and Keep Both Drawings put it on the note, Keep Both in the copy and
    /// Keep Server in history.
    /// Returns false, having done nothing, if there's no such conflict here.
    ///
    /// Joined, it's settled only if the server's side is still that of `shown`, the conflict
    /// as the user saw it, or a choice would be made of a text that nobody has seen. If it
    /// isn't, this throws `changed`, and the one to show is among those pending.
    @discardableResult
    func resolveConflict(
        noteId: String, strategy: ConflictResolutionStrategy, unsavedEdit: NoteEditorFields? = nil,
        shown: ConflictInfo? = nil
    ) throws -> Bool {
        guard let conflict = pendingConflicts.first(where: { $0.id == noteId }) else { return false }
        guard conflict.allows(strategy) else { throw ConflictResolutionError.unreadable }
        do {
            try settle(conflict, strategy, unsavedEdit: unsavedEdit, shown: shown ?? conflict)
        } catch ConflictResolutionError.changed {
            reloadConflicts()
            throw ConflictResolutionError.changed
        }
        return true
    }

    private func settle(
        _ conflict: ConflictInfo, _ strategy: ConflictResolutionStrategy, unsavedEdit: NoteEditorFields?, shown: ConflictInfo
    ) throws {
        let noteId = conflict.id
        let now = Date().iso8601
        let date = Date.toOutlast(conflict.serverDeletedForGoodAt)

        switch strategy {
        case .keepLocal, .keepBothDrawings:
            // The server keeps no version of a note it overwrites, so its side goes
            // into history here. In one transaction, as for Keep Both.
            let fallback = try snapshotRecord(noteId: noteId, conflict: conflict)
            try endConflict(over: noteId) { stored, db in
                let record = stored ?? fallback
                let isJoined = try SyncRepository.isJoined(in: db)
                if isJoined {
                    try requireAsShown(conflict, shown, over: stored, in: db)
                    if conflict.serverDeletedForGoodAt != nil {
                        return [try outliving(conflict, record, unsavedEdit: unsavedEdit, over: stored, at: date, in: db)]
                    }
                }
                try Self.keepServerSideInHistory(of: conflict, over: record, syncedAt: now, key: key, in: db)
                var local = try localSide(record, unsavedEdit: unsavedEdit, conflict: conflict, in: db)
                if strategy == .keepBothDrawings {
                    // The snapshot doesn't have the type, and as text a Drawing note
                    // would show its pages as lines.
                    if stored == nil { local.syntaxLanguage = conflict.serverSyntaxLanguage ?? local.syntaxLanguage }
                    local = try withDrawingsOfBothSides(local, conflict: conflict)
                    if !isJoined { try noteRepo.stampEdit(&local, key: key) }
                }
                if isJoined {
                    try requireReadable(local)
                    local.version = conflict.serverVersion.oneMoreOrMost
                    return [try noteRepo.settled(local, over: stored, onto: conflict, at: date, key: key, in: db)]
                }
                if stored == nil { local = try bringingBack(local, at: date, in: db) }
                // The choice is an edit made now. With its old time the note would
                // lose to a deletion on another device, or to a server copy that
                // has no hash to compare.
                local.modifiedAt = date
                return [Self.rebasing(local, onto: conflict)]
            }

        case .keepServer:
            // What's replaced goes into history first: the note as it stands, as
            // the conflict screen showed only the older snapshot. In one
            // transaction, as for Keep Both.
            let fallback = try snapshotRecord(noteId: noteId, conflict: conflict)
            try endConflict(over: noteId) { stored, db in
                let record = stored ?? fallback
                let isJoined = try SyncRepository.isJoined(in: db)
                if isJoined {
                    try requireAsShown(conflict, shown, over: stored, in: db)
                    if conflict.serverDeletedForGoodAt != nil {
                        return [try takingDeletion(conflict, record, unsavedEdit: unsavedEdit, over: stored, at: date, in: db)]
                    }
                }
                try keepInHistory(record, unsavedEdit: unsavedEdit, conflict: conflict, in: db)
                let updated = try Self.applyingServerCopy(from: conflict, to: record, syncedAt: now, key: key, in: db)
                try VersionRepository.createVersion(from: updated, reason: "sync-conflict-resolved", key: key, in: db)
                if isJoined {
                    try requireReadable(updated)
                    return [try takingServerSide(updated, of: conflict, over: stored, at: date, in: db)]
                }
                let isGone = stored == nil || Self.isGoneFromServer(updated, conflict: conflict)
                return [isGone ? try bringingBack(updated, at: date, in: db) : updated]
            }

        case .keepBoth:
            // The copy is made from the note as it stands, not from the conflict's
            // snapshot of it: whatever was typed, tagged or attached since is
            // nowhere else, and the server's version is about to replace it. One
            // transaction, so no edit can land between reading the note and
            // replacing it, and it's both notes and the copied files or nothing.
            let fallback = try snapshotRecord(noteId: noteId, conflict: conflict)
            try endConflict(over: noteId) { stored, db in
                let record = stored ?? fallback
                let isJoined = try SyncRepository.isJoined(in: db)
                if isJoined {
                    try requireAsShown(conflict, shown, over: stored, in: db)
                    // There's no second note to make of a deletion
                    if conflict.serverDeletedForGoodAt != nil {
                        return [try outliving(conflict, record, unsavedEdit: unsavedEdit, over: stored, at: date, in: db)]
                    }
                }
                let local = try localSide(record, unsavedEdit: unsavedEdit, conflict: conflict, in: db)
                let updated = try Self.applyingServerCopy(from: conflict, to: record, syncedAt: now, key: key, in: db)
                if isJoined {
                    try requireReadable(local)
                    try requireReadable(updated)
                    var copy = try Self.copyOfLocalSide(local, key: key, in: db)
                    copy.extra = local.extra
                    try NoteRepository.giveFirstToken(&copy, in: db)
                    return [try noteRepo.settled(updated, over: stored, onto: conflict, at: date, key: key, in: db), copy]
                }
                let isGone = stored == nil || Self.isGoneFromServer(updated, conflict: conflict)
                return [
                    isGone ? try bringingBack(updated, at: date, in: db) : updated,
                    try Self.copyOfLocalSide(local, key: key, in: db),
                ]
            }
        }
    }

    // MARK: Joined

    /// The conflict is still the one that is stored, and the one that was shown. One whose note
    /// has gone is only in memory.
    private func requireAsShown(
        _ conflict: ConflictInfo, _ shown: ConflictInfo, over stored: NoteRecord?, in db: Database
    ) throws {
        let waiting = stored == nil ? conflict : try ConflictRepository.shown(noteId: conflict.id, key: key, in: db)
        guard shown.serverSide == conflict.serverSide, waiting?.serverSide == conflict.serverSide else {
            throw ConflictResolutionError.changed
        }
    }

    private func requireReadable(_ note: NoteRecord) throws {
        do {
            try SealedItems.requireReadable(note, key: key)
        } catch {
            throw ConflictResolutionError.unreadable
        }
    }

    /// `record`, this side of `conflict`, to be sent over the deletion that is the other. A
    /// deletion is no empty note, so nothing of it goes into history or into a copy.
    private func outliving(
        _ conflict: ConflictInfo, _ record: NoteRecord, unsavedEdit: NoteEditorFields?, over stored: NoteRecord?,
        at date: String, in db: Database
    ) throws -> NoteRecord {
        var local = try localSide(record, unsavedEdit: unsavedEdit, conflict: conflict, in: db)
        try requireReadable(local)
        local.version = local.version.oneMoreOrMost
        return try noteRepo.settled(local, over: stored, onto: conflict, at: date, key: key, in: db)
    }

    /// The user agrees to the deletion that is the other side of `conflict`. It's carried out as
    /// a pulled one is, by way of the bin, with this side's text: a deletion has none. If it
    /// isn't what this account's server has, it's a change of this device, and goes up.
    private func takingDeletion(
        _ conflict: ConflictInfo, _ record: NoteRecord, unsavedEdit: NoteEditorFields?, over stored: NoteRecord?,
        at date: String, in db: Database
    ) throws -> NoteRecord {
        var held = try localSide(record, unsavedEdit: unsavedEdit, conflict: conflict, in: db)
        let now = Date().iso8601
        if !held.deleted { (held.deleted, held.deletedAt, held.localDeletedAt) = (true, now, now) }
        guard try conflict.holdsServerSideWhole(in: db) else {
            try requireReadable(held)
            return try noteRepo.settled(held, over: stored, onto: conflict, at: date, key: key, in: db)
        }
        if stored == nil { try SyncRepository.cancelDeletion(id: held.id, in: db) }
        try held.accept(token: conflict.serverContentHash, chain: conflict.repairedServerChain, at: now)
        held.parentHash = conflict.serverParentHash
        held.deletedElsewhere = true
        return held
    }

    /// `record`, the local side, with what the server did to the note's drawings applied
    /// to it, as docs/drawing-merge-fixture.json has it. A drawing that only the server
    /// has is listed though its file isn't here: the next pull brings that, as the
    /// server sends a note's files again once the note has been pushed.
    private func withDrawingsOfBothSides(_ record: NoteRecord, conflict: ConflictInfo) throws -> NoteRecord {
        guard !conflict.serverUnreadable,
              let local = Self.decryptNoteForDisplay(content: record.content, tags: record.tags, key: key) else {
            throw ConflictResolutionError.unreadable
        }
        let listed = Self.decodeAttachments(record.attachments)
        let drawingIds = drawingIds(attachments: listed, language: record.syntaxLanguage, conflict: conflict)
        let text = DrawingMerge.text(
            local: local.content, server: conflict.serverContent, ancestor: conflict.ancestor?.content,
            drawingIds: drawingIds
        )
        let keptIds = DrawingMerge.attachmentIds(
            merged: text, local: local.content, server: conflict.serverContent,
            localIds: listed.map(\.id), serverIds: conflict.serverAttachments.map(\.id), drawingIds: drawingIds
        )
        // One that both sides have is the local one
        let attachments = keptIds.compactMap { DrawingFile.attachment($0, in: listed + conflict.serverAttachments) }

        var merged = record
        merged.content = try CryptoService.serializeEncryptedJSON(CryptoService.encryptText(text, key: key))
        merged.attachments = Self.encodeAttachments(attachments)
        return merged
    }

    /// The ids that are drawings in the two sides of a conflict, the local one having
    /// these attachments and this type (rule 3 of docs/drawing-merge-fixture.json).
    private func drawingIds(
        attachments: [AttachmentRef], language: String, conflict: ConflictInfo
    ) -> DrawingMerge.DrawingIds {
        guard language != NoteType.drawing, conflict.serverSyntaxLanguage != NoteType.drawing else { return .all }
        var (drawings, others) = ([String](), [String]())
        for ref in attachments + conflict.serverAttachments {
            if isNamedAsDrawing(ref) { drawings.append(ref.id) } else { others.append(ref.id) }
        }
        return .only(DrawingMerge.drawingIds(
            ancestor: conflict.ancestor?.content, drawings: drawings, others: others
        ))
    }

    /// Whether an attachment, as stored, is named as a drawing. A name that won't decrypt
    /// makes it none, so that its lines are left alone as text.
    private func isNamedAsDrawing(_ ref: AttachmentRef) -> Bool {
        guard let name = try? CryptoService.decryptText(CryptoService.parseEncryptedJSON(ref.filename), key: key) else {
            return false
        }
        var named = ref
        named.filename = name
        return DrawingFile.isDrawing(named)
    }

    /// Whether keeping the drawings of both sides is worth offering for a conflict just
    /// found with `record`.
    private func offersBothDrawings(_ conflict: ConflictInfo, over record: NoteRecord) -> Bool {
        conflict.allows(.keepBothDrawings) && DrawingMerge.differ(
            local: conflict.localContent, server: conflict.serverContent,
            drawingIds: drawingIds(
                attachments: conflict.localAttachments, language: record.syntaxLanguage, conflict: conflict
            )
        )
    }

    /// Whether the server has nothing to match `updated`, its own side of
    /// `conflict`, because another device has deleted the note for good since. The
    /// user was shown a note and chose to keep it, so it has to go up again. Not if
    /// that side was in the bin, though: it's in the bin here now, and needn't go
    /// back into every other device's.
    private static func isGoneFromServer(_ updated: NoteRecord, conflict: ConflictInfo) -> Bool {
        conflict.serverDeletedForGoodAt != nil && !updated.deleted
    }

    /// Joined, for Keep Server: `updated`, which is the server's side of `conflict`, with
    /// the server's token. It gets none of its own and has nothing to send, or two devices
    /// that both choose this would be in conflict again, over the same text.
    ///
    /// All that only if the conflict says that this is what this account's server has, and
    /// all of it. Otherwise it's settled like any other choice, and goes up.
    private func takingServerSide(
        _ updated: NoteRecord, of conflict: ConflictInfo, over stored: NoteRecord?, at date: String, in db: Database
    ) throws -> NoteRecord {
        guard try conflict.holdsServerSideWhole(in: db) else {
            return try noteRepo.settled(updated, over: stored, onto: conflict, at: date, key: key, in: db)
        }
        // This device's own deletion of the note may be what the server has by now, whether or
        // not its answer has come. Built on both, the note outlives either.
        let hasOwnDeletion = try stored == nil
            && DeletionRecord.fetchOne(db, key: ["kind": NoteRecord.kind, "id": updated.id]) != nil
        guard hasOwnDeletion else { return updated }
        return try noteRepo.settled(updated, over: nil, onto: conflict, at: date, key: key, in: db)
    }

    /// `record` set to outlast its own deletion: the note had been deleted for good
    /// here or on another device, and choosing a side of its conflict since then,
    /// or an unsent change to it, brings it back. A deletion still queued here is
    /// taken off the queue. The server may have carried it out already, though, and
    /// only an edit later than that brings the note back there, so it goes up with
    /// `date`, from `Date.toOutlast`, whichever side it is.
    private func bringingBack(_ record: NoteRecord, at date: String, in db: Database) throws -> NoteRecord {
        try SyncRepository.cancelDeletion(id: record.id, in: db)
        var updated = record
        // The conflict's snapshot has no hash, and without one the server could
        // only compare times.
        if updated.contentHash == nil { try noteRepo.stampEdit(&updated, key: key) }
        updated.modifiedAt = date
        updated.needsSync = true
        return updated
    }

    /// `record` set to go up over the server's side of `conflict`. With the
    /// server's hash as its parent, the server takes it as the next state.
    private static func rebasing(_ record: NoteRecord, onto conflict: ConflictInfo) -> NoteRecord {
        var updated = record
        updated.needsSync = true
        updated.version = conflict.serverVersion.oneMoreOrMost
        updated.parentHash = conflict.serverContentHash
        updated.syncHash = conflict.serverContentHash
        // The local hash, the server's, then both histories.
        let hashes = [record.contentHash, conflict.serverContentHash].compactMap { $0 }
            + decodeHashChain(record.hashChain) + (conflict.serverHashChain ?? [])
        var seen = Set<String>()
        let chain = hashes.filter { seen.insert($0).inserted }.prefix(CryptoService.maxHashChainLength)
        updated.hashChain = String(data: (try? JSONEncoder().encode(Array(chain))) ?? Data("[]".utf8), encoding: .utf8)
        return updated
    }

    /// End a waiting conflict over a note the server has now accepted: its own side
    /// was deleted for good meanwhile, and the note here is later than that. There's
    /// nothing left to choose between, but the user hadn't chosen yet, and this may be
    /// the last copy of the server's side, so it goes into history. One that can't be
    /// read has nothing to keep, and `markSynced` removes it.
    private func settleConflict(id: String, syncedAt: String) throws {
        guard let conflict = try pendingConflicts.first(where: { $0.id == id })
            ?? conflictRepo.stored(noteId: id, key: key) else { return }
        try endConflict(over: id) { stored, db in
            if let stored {
                try Self.keepServerSideInHistory(of: conflict, over: stored, syncedAt: syncedAt, key: key, in: db)
            }
            return []
        }
    }

    /// Put the server's side into history, before Keep Mine is pushed over it.
    /// It's a state the server has, so it goes under the server's number and up
    /// with the note, for the other devices to have as well. If this device has
    /// something else under that number, it's kept here alone. That's usual if a
    /// pull found the conflict: a pulled note has the number its writer pushed it
    /// with, which is that of the state before.
    static func keepServerSideInHistory(
        of conflict: ConflictInfo, over record: NoteRecord, syncedAt: String, key: SymmetricKey, in db: Database
    ) throws {
        // A version nobody can open would only stop `VaultReKeyService`.
        guard !conflict.serverUnreadable else { return }
        var server = try applyingServerCopy(from: conflict, to: record, syncedAt: syncedAt, key: key, in: db)
        server.modifiedAt = SyncValidation.isTimestamp(conflict.serverModifiedAt) ? conflict.serverModifiedAt : syncedAt
        try VersionRepository.createVersion(from: server, reason: "pre-overwrite", key: key, in: db)
    }

    /// `record` as the server has it. Later pulls skip a note whose hash matches,
    /// so anything left out here would stay different for good. Joined, that's its dates
    /// and its whole chain as well, and what it leaves out is stored as a pull would. Only
    /// the preview is then the note's own, as every device has its own and no body has it.
    static func applyingServerCopy(
        from conflict: ConflictInfo, to record: NoteRecord, syncedAt: String, key: SymmetricKey, in db: Database
    ) throws -> NoteRecord {
        var updated = record
        updated.content = conflict.serverEncryptedContent
        updated.tags = try Self.syncTagsToStorageTags(conflict.serverEncryptedTags, key: key)
        updated.attachments = Self.encodeAttachments(conflict.serverAttachments)
        updated.version = conflict.serverVersion
        updated.pinned = conflict.serverPinned
        // An older server's conflicts don't carry these. One that sends
        // `serverArchived` sends the rest, and no colour then means none.
        if let archived = conflict.serverArchived {
            updated.archived = archived
            updated.archivedAt = conflict.serverArchivedAt
            updated.color = conflict.serverColor
        }
        if let locked = conflict.serverLocked {
            updated.locked = locked
            updated.lockedAt = conflict.serverLockedAt
        }
        if let deleted = conflict.serverDeleted {
            updated.deleted = deleted
            updated.deletedAt = deleted ? conflict.serverDeletedAt ?? syncedAt : nil
            updated.localDeletedAt = deleted ? updated.localDeletedAt ?? syncedAt : nil
        }
        updated.syntaxLanguage = conflict.serverSyntaxLanguage ?? updated.syntaxLanguage
        updated.wordWrap = conflict.serverWordWrap ?? updated.wordWrap
        updated.showPreview = conflict.serverShowPreview ?? updated.showPreview
        updated.contentHash = conflict.serverContentHash
        updated.parentHash = conflict.serverParentHash
        updated.syncHash = conflict.serverContentHash
        if let chain = conflict.serverHashChain {
            updated.hashChain = String(data: (try? JSONEncoder().encode(chain)) ?? Data("[]".utf8), encoding: .utf8)
        }
        updated.needsSync = false
        (updated.onlyBinned, updated.lackedToken) = (false, nil)
        updated.deletedElsewhere = false
        updated.extra = try ExtraFields.seal(conflict.serverExtra ?? [:], key: key)
        updated.syncedAt = syncedAt
        if try SyncRepository.isJoined(in: db) {
            updated.hashChain = try NoteRecord.encoded(conflict.repairedServerChain)
            updated.syntaxLanguage = conflict.serverSyntaxLanguage ?? "markdown"
            updated.wordWrap = conflict.serverWordWrap ?? true
            updated.color = conflict.serverColor
            if updated.deleted { updated.deletedAt = conflict.serverDeletedAt }
            if let createdAt = conflict.serverCreatedAt, SyncValidation.isTimestamp(createdAt) {
                updated.createdAt = createdAt
            }
            if SyncValidation.isTimestamp(conflict.serverModifiedAt) { updated.modifiedAt = conflict.serverModifiedAt }
        }
        return updated
    }

    /// What the note says now, or nil if it can't be read and the conflict screen
    /// said so. If it has become unreadable since, the user doesn't know: throws.
    private func readableLocalSide(
        _ record: NoteRecord, conflict: ConflictInfo
    ) throws -> (content: String, tags: [String])? {
        let local = Self.decryptNoteForDisplay(content: record.content, tags: record.tags, key: key)
        guard local != nil || conflict.localUnreadable else { throw ConflictResolutionError.unreadable }
        return local
    }

    /// The local side to keep: `record`, with the unsaved edit made to it. What
    /// the edit replaces goes into the note's history.
    private func localSide(
        _ record: NoteRecord, unsavedEdit: NoteEditorFields?, conflict: ConflictInfo, in db: Database
    ) throws -> NoteRecord {
        let local = try readableLocalSide(record, conflict: conflict)
        guard let unsavedEdit else { return record }
        if local != nil {
            try VersionRepository.createVersion(from: record, reason: "pre-overwrite", key: key, in: db)
        }
        return try noteRepo.editing(record, with: unsavedEdit, key: key, in: db) ?? record
    }

    /// Put the local side into history, before Keep Server replaces it.
    private func keepInHistory(
        _ record: NoteRecord, unsavedEdit: NoteEditorFields?, conflict: ConflictInfo, in db: Database
    ) throws {
        // If it can't be read, Keep Server is the way to repair the note. A version
        // nobody can open would only stop `VaultReKeyService`, which needs to read
        // them all.
        let local = try readableLocalSide(record, conflict: conflict)
        if local != nil {
            try VersionRepository.createVersion(from: record, reason: "pre-overwrite", key: key, in: db)
        }

        // Joined, `editing` says whether it's any different.
        guard let unsavedEdit, try SyncRepository.isJoined(in: db)
            || unsavedEdit.content != local?.content || unsavedEdit.tags != local?.tags else { return }
        guard let edited = try noteRepo.editing(record, with: unsavedEdit, key: key, in: db) else { return }
        try VersionRepository.createVersion(from: edited, reason: "pre-overwrite", key: key, in: db)
    }

    /// A new note holding what `record` says, for Keep Both. Its attachments are
    /// its own copies where there is a blob to copy, and its text names those.
    private static func copyOfLocalSide(_ record: NoteRecord, key: SymmetricKey, in db: Database) throws -> NoteRecord {
        guard let local = decryptNoteForDisplay(content: record.content, tags: record.tags, key: key) else {
            throw ConflictResolutionError.unreadable
        }
        let originals = decodeAttachments(record.attachments)
        let copies = try copyAttachments(originals, in: db)
        let newIds = Dictionary(
            zip(originals.map(\.id), copies.map(\.id)),
            uniquingKeysWith: { first, _ in first }
        )

        let content = NoteCombining.content(local.content, followingCopies: newIds)
        var copy = NoteRecord.new(
            encryptedContent: try CryptoService.serializeEncryptedJSON(CryptoService.encryptText(content, key: key)),
            encryptedTags: try CryptoService.serializeEncryptedJSON(CryptoService.encryptStringArray(local.tags, key: key))
        )
        copy.pinned = record.pinned
        copy.syntaxLanguage = record.syntaxLanguage
        copy.wordWrap = record.wordWrap
        copy.showPreview = record.showPreview
        copy.color = record.color
        copy.attachments = encodeAttachments(copies)
        return copy
    }

    /// The local side as it was when the conflict was found, as a note row, for
    /// when the note itself has gone since: the user's choice still stands.
    private func snapshotRecord(noteId: String, conflict: ConflictInfo) throws -> NoteRecord {
        let encContent = try CryptoService.encryptText(conflict.localContent, key: key)
        let encTags = try CryptoService.encryptStringArray(conflict.localTags, key: key)
        var recreated = NoteRecord.new(
            encryptedContent: try CryptoService.serializeEncryptedJSON(encContent),
            encryptedTags: try CryptoService.serializeEncryptedJSON(encTags)
        )
        recreated.id = noteId
        recreated.modifiedAt = conflict.localModifiedAt
        recreated.attachments = Self.encodeAttachments(conflict.localAttachments)
        return recreated
    }

    #if DEBUG
    /// Test-only hook: inject a conflict without running an actual sync cycle.
    func addPendingConflictForTesting(_ conflict: ConflictInfo) {
        try? hold(conflict)
    }
    #endif

    // MARK: - Decryption Helpers

    /// Decrypt storage-format content and tags for display.
    static func decryptNoteForDisplay(content: String, tags: String, key: SymmetricKey) -> (content: String, tags: [String])? {
        do {
            let encContent = try CryptoService.parseEncryptedJSON(content)
            let plainContent = try CryptoService.decryptText(encContent, key: key)
            let encTags = try CryptoService.parseEncryptedJSON(tags)
            let tagsText = try CryptoService.decryptText(encTags, key: key)
            let plainTags: [String]
            if tagsText.isEmpty {
                plainTags = []
            } else if tagsText.hasPrefix("[") {
                plainTags = (try? JSONDecoder().decode([String].self, from: Data(tagsText.utf8))) ?? []
            } else {
                plainTags = tagsText.split(separator: ",").map { String($0).trimmingCharacters(in: .whitespaces) }
            }
            return (plainContent, plainTags)
        } catch {
            return nil
        }
    }

    /// Decrypt server content and sync-format tags for display.
    static func decryptServerNoteForDisplay(content: String, syncTags: [String], key: SymmetricKey) -> (content: String, tags: [String])? {
        do {
            let encContent = try CryptoService.parseEncryptedJSON(content)
            let plainContent = try CryptoService.decryptText(encContent, key: key)
            var tags: [String] = []
            for encTagJSON in syncTags {
                let encrypted = try CryptoService.parseEncryptedJSON(encTagJSON)
                let decryptedText = try CryptoService.decryptText(encrypted, key: key)
                if let data = decryptedText.data(using: .utf8),
                   let tag = try? JSONDecoder().decode(String.self, from: data) {
                    tags.append(tag)
                } else if !decryptedText.isEmpty {
                    tags.append(decryptedText)
                }
            }
            return (plainContent, tags)
        } catch {
            return nil
        }
    }

    // MARK: - Tag Format Conversion

    /// Convert storage format (single encrypted blob) to sync format (individually encrypted tags).
    /// Storage: `{"ciphertext":"...","iv":"..."}` → decrypts to `["tag1","tag2"]`
    /// Sync: `["enc(\"tag1\")","enc(\"tag2\")"]` — each tag JSON-encoded then encrypted separately.
    private static func storageTagsToSyncTags(_ storageTags: String, key: SymmetricKey) -> [String] {
        do {
            let encBlob = try CryptoService.parseEncryptedJSON(storageTags)
            let plainTags: [String] = try CryptoService.decryptStringArray(encBlob, key: key)
            return try plainTags.map { tag in
                try CryptoService.encryptTagForSync(tag, key: key)
            }
        } catch {
            // Fallback: wrap as single element (will trigger legacy conversion on web)
            return [storageTags]
        }
    }

    /// Convert sync format (individually encrypted tags) to storage format (single encrypted blob).
    /// Sync: `["enc(\"tag1\")","enc(\"tag2\")"]` → decrypt each → `["tag1","tag2"]` → encrypt as blob.
    /// Accepts a whole array encrypted as one blob as well, which is how web and
    /// Android write version history. Throws if anything won't decrypt.
    private static func syncTagsToStorageTags(_ syncTags: [String], key: SymmetricKey) throws -> String {
        var plainTags: [String] = []
        for encTagJSON in syncTags {
            let encrypted = try CryptoService.parseEncryptedJSON(encTagJSON)
            let decryptedText = try CryptoService.decryptText(encrypted, key: key)
            // Each tag decrypts to a JSON-encoded string like "\"tag1\""
            if let data = decryptedText.data(using: .utf8),
               let tag = try? JSONDecoder().decode(String.self, from: data) {
                plainTags.append(tag)
            } else if decryptedText.hasPrefix("[") {
                // Legacy: entire array encrypted as one blob
                if let tags = try? JSONDecoder().decode([String].self, from: Data(decryptedText.utf8)) {
                    plainTags.append(contentsOf: tags)
                }
            } else if !decryptedText.isEmpty {
                plainTags.append(decryptedText)
            }
        }
        let encrypted = try CryptoService.encryptStringArray(plainTags, key: key)
        return try CryptoService.serializeEncryptedJSON(encrypted)
    }

    // MARK: - Attachment Ref Encoding

    /// Decode a `NoteRecord.attachments` JSON string into refs. Mirrors the
    /// inline pattern used elsewhere in this file (e.g. push's SyncNote
    /// construction) so conflict-creation sites share one implementation.
    static func decodeAttachments(_ json: String) -> [AttachmentRef] {
        guard let data = json.data(using: .utf8) else { return [] }
        return (try? JSONDecoder().decode([AttachmentRef].self, from: data)) ?? []
    }

    /// Encode attachment refs back into the JSON string stored on `NoteRecord.attachments`.
    private static func encodeAttachments(_ refs: [AttachmentRef]) -> String {
        let data = (try? JSONEncoder().encode(refs)) ?? Data("[]".utf8)
        return String(data: data, encoding: .utf8) ?? "[]"
    }

    /// Copy each attachment's blob under a freshly generated id and return refs
    /// pointing at the copies, leaving the originals untouched.
    ///
    /// Sharing the ids wouldn't lose a blob: removing an attachment, or deleting
    /// a note for good, takes its blob only when no note or version refers to it.
    /// But the two notes are separate from here on, so each gets its own.
    ///
    /// A blob that isn't here can't be copied, and may still be on its way: its
    /// ref stays as it is, since no server would ever send one under a new id.
    private static func copyAttachments(_ refs: [AttachmentRef], in db: Database) throws -> [AttachmentRef] {
        try refs.map { ref in
            let newId = CryptoService.generateUUID()
            guard try AttachmentRepository.copyBlob(id: ref.data, to: newId, in: db) else { return ref }
            return ref.copied(to: newId)
        }
    }

    // MARK: - Force Full Sync

    /// Run a full sync with no incremental state — re-downloads all notes from
    /// the server. Callers always fall back to a full reload after this (it's
    /// the "force-resync" case from the incremental-refresh contract), so
    /// this discards the per-note change tracking `pull()` does. Attachments
    /// refused as too large are tried again, in case the limit has been raised.
    func forceFullSync() async throws {
        guard !isSyncing, !isShutDown else { return }
        isSyncing = true
        lastError = nil
        lastPulled = SyncChanges()
        refusedBlobs = []
        defer { endTurn() }

        do {
            let today: Void? = try await syncRepo.unlessJoined(syncAllToday)
            if today == nil { _ = try await syncSealed(pullsAll: true) }
        } catch {
            noteFailure(error)
            throw error
        }
    }

    private func syncAllToday() async throws {
        // Push local changes first
        let (_, pushError) = await pushCapturingFailure()

        // Pull everything: no position, and no blobs taken as known
        do {
            _ = try await runPull(
                cursor: "", lastSyncAt: nil, knownAttachmentIds: [], fullPullIfCursorsWork: false
            )
        } catch {
            await reportStoredBeforeFailure()
            throw pushError ?? error
        }

        try await finalise()
        // Single reload (jottery-vn6f): forceFullSync()'s only caller,
        // AppState.forceFullSync(), always performs its own explicit
        // full reload right after this method returns. Firing
        // postSyncHandler(.fullReload) here as well used to trigger a
        // *second* one via handlePostSyncCompletion →
        // applySyncChanges(.fullReload) — redundant, and its errors were
        // silently swallowed (`try?`) unlike the caller's reload. Do not
        // reinstate this call without also removing the caller's reload.
        if let pushError { throw pushError }
    }

    // MARK: - SSE

    /// Start listening for real-time sync events.
    func startSSE() async {
        // Wire up the callback BEFORE starting so no early events are missed
        // Weak, or the service, and the key it holds, would never be released.
        await sseClient.setOnSyncEvent { [weak self] in await self?.hearOfChange() }
        await sseClient.start()
    }

    /// The sync that followed one in which the server told of a change, for tests to wait for.
    private(set) var followUp: Task<Void, Never>?

    /// The server told of a change while something ran here.
    private var hasNews = false

    /// Another device has changed something. The server tells of that once, and nothing else syncs by itself while it
    /// can. What runs may have pulled before the change, so another sync follows it then.
    func hearOfChange() async {
        guard !isSyncing else {
            hasNews = !isShutDown
            return
        }
        do { try await sync() } catch { await failureHandler?(error) }
    }

    /// The end of a sync, or of what has the turn of one.
    private func endTurn() {
        isSyncing = false
        guard hasNews else { return }
        hasNews = false
        followUp = Task { await hearOfChange() }
    }

    /// Stop SSE listener. Whoever starts it again syncs then.
    func stopSSE() async {
        hasNews = false
        await sseClient.stop()
    }

    /// Set by `shutDown(timeout:)` and `stop()`: no new sync starts on this service.
    private(set) var isShutDown = false

    /// Stop this service for good, without waiting for a sync in progress. Used
    /// when the app locks or the account goes away.
    func stop() async {
        isShutDown = true
        hasNews = false
        sealedSync?.stop()
        move?.stop(.locked)
        await sseClient.stop()
    }

    /// Stop this service for good and wait for a sync in progress to finish.
    /// Used before the vault's master key changes: the service encrypts and
    /// decrypts with the key it was created with, so anything it pushed or
    /// pulled after the re-key would be under the wrong key. Returns false if
    /// a sync was still running when `timeout` ran out.
    func shutDown(timeout: Duration = .seconds(30)) async -> Bool {
        isShutDown = true
        hasNews = false
        // It can end anywhere, and one file can take longer than that
        sealedSync?.stop()
        move?.stop(.locked)
        await sseClient.stop()
        let deadline = ContinuousClock.now + timeout
        while isSyncing {
            guard ContinuousClock.now < deadline else { return false }
            try? await Task.sleep(for: .milliseconds(50))
        }
        return true
    }
}

/// When to try a failed sync again without being asked.
enum SyncRetry {
    static let maxAttempts = 5

    /// Seconds to wait before attempt number `attempt` (from zero), or nil if
    /// this failure isn't one that trying again can help. At least as long as
    /// the server asked for, and longer each time, so a struggling server isn't
    /// made worse.
    static func delay(after error: Error, attempt: Int) -> TimeInterval? {
        guard attempt < maxAttempts else { return nil }
        let backoff = 5 * pow(2, Double(attempt))
        if let stop = error as? SealedSyncStop {
            switch stop {
            case .busy, .timedOut, .moving: return max(stop.requestedWait ?? 0, backoff)
            default: return nil
            }
        }
        guard let error = error as? SyncClientError else { return nil }
        switch error {
        case .requestTimedOut: return backoff
        case .rateLimited(let wait), .serverBusy(let wait): return max(wait, backoff)
        default: return nil
        }
    }
}

/// What a push left on this device because the server refused it for its size,
/// even by itself. Everything else can have synced.
struct TooLargeToSync: Equatable, Sendable {
    /// Filenames. The notes these belong to have synced.
    var attachments: [String] = []
    /// How many notes.
    var notes = 0

    /// Holds whether or not the rest of the sync worked, as `message` may not.
    var attachmentsMessage: String? {
        attachments.isEmpty ? nil : L.syncAttachmentsTooLarge(attachments.joined(separator: ", "))
    }

    /// For a sync that finished.
    var message: String {
        [attachmentsMessage, notes > 0 ? L.syncNotesTooLarge(notes) : nil].compactMap { $0 }.joined(separator: "\n")
    }
}

// Extension to set the callback
extension SSEClient {
    func setOnSyncEvent(_ handler: @escaping @Sendable () async -> Void) {
        self.onSyncEvent = handler
    }
}
