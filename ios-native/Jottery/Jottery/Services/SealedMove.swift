import CryptoKit
import Foundation
import GRDB
import os

// Moving an account to a new sealed copy (docs/sync-protocol.md, "Moving an account"): one from before sealed
// sync, or a sealed one that gets another key. This device reads the whole account from the server, sends it sealed
// under a new key beside the copy in use, and then has the server switch. What is deleted after that is gone for good,
// so the order of the steps is the protocol's: nothing is forgotten before the server has the new one, and nothing is
// left behind unasked.
//
// `SyncService.runMove` runs it in the turn of a sync from its start to its end, so this device's own syncs don't
// change what it reads. Writing goes on meanwhile, and goes up once the device has joined. Until the commit nothing of
// the vault is changed, but for the copies of notes that the person asks for (SealedMove+Copies.swift).
//
// It can be stopped anywhere, the app's end included, and called again: what is stored says where it was.
//
// Nothing in the interface calls it until sealed sync is switched on
// (docs/superpowers/plans/2026-12-30-sealed-sync-0-roadmap.md).

// MARK: - What is asked, and what comes of it

/// Printing one doesn't show the passwords.
struct MoveOptions: Sendable, CustomStringConvertible, CustomDebugStringConvertible, CustomReflectable {
    enum Purpose: Sendable {
        /// An account from before sealed sync.
        case upgrade
        /// A sealed one gets another key, with a password of its own or the one it has.
        case replaceKey(newPassword: String?)
    }

    let purpose: Purpose
    /// The notes password that the account has now.
    let password: String
    /// End another device's move, if nothing has been heard of it for a quarter of an hour.
    var takeOver = false
    /// What the person was shown and agreed to leave behind (`LeftItem.agreement`). What has changed since is asked
    /// about again.
    var agreed: Set<MoveAgreement> = []
    /// Keep the notes among those that could have another id, as copies under one.
    var copyNotes = false
    /// At most four times a second.
    var onProgress: @Sendable (MoveProgress) -> Void = { _ in }
    /// The server can't be had, and is asked again after so many seconds. Nil: it's being asked.
    var onWaiting: @Sendable (TimeInterval?) -> Void = { _ in }

    fileprivate var newPassword: String? { if case .replaceKey(let password) = purpose { password } else { nil } }
    /// The password that the new key is for.
    fileprivate var chosen: String { newPassword ?? password }
    fileprivate var pendingPurpose: PendingKey.Purpose { if case .upgrade = purpose { .upgrade } else { .replace } }

    var description: String { "MoveOptions(\(pendingPurpose.rawValue))" }
    var debugDescription: String { description }
    var customMirror: Mirror { Mirror(self, children: []) }
}

struct MoveProgress: Equatable, Sendable {
    /// Of what the server counts: items, or only the notes of an account from before sealed sync.
    var read = 0
    /// Nil if the server doesn't say.
    var of: Int?
    /// Items and files that the new copy has taken in this call.
    var sent = 0
    var files = 0
}

/// Agreement to leave something behind in the state that the person was shown.
struct MoveAgreement: Hashable, Sendable {
    let item: ItemKey
    let entry: String
}

/// Something that would be left behind. Printing one doesn't show its title.
struct LeftItem: Sendable, Equatable, Identifiable, CustomStringConvertible, CustomDebugStringConvertible, CustomReflectable {
    /// `kind` is `MoveItem.file` for a file.
    let key: ItemKey
    /// A hash of what the server has under that name now.
    let entry: String
    let reason: MoveItem.Reason
    /// Which field is to blame.
    let field: String?
    /// Of a file, the name that its note gives it.
    let title: String?
    /// When it was changed, made or deleted.
    let date: String?
    let noteId: String?
    let size: Int?
    /// It's a deletion, so its note is gone already.
    let isGone: Bool
    /// This device has one that can be read, and sends it once it has joined.
    let isHeldHere: Bool
    /// An earlier state of it goes along.
    let hasEarlier: Bool
    /// `copyNotes` keeps it.
    let canCopy: Bool
    /// The copy that has it. One of an earlier state isn't named.
    let copiedTo: String?

    var id: ItemKey { key }
    var agreement: MoveAgreement { MoveAgreement(item: key, entry: entry) }

    var description: String { "LeftItem(\(key.kind), \(reason.rawValue), \(field ?? "-"))" }
    var debugDescription: String { description }
    var customMirror: Mirror { Mirror(self, children: []) }
}

enum MoveResult: Sendable {
    /// The account has the new copy. `join` says whether this device is in it. If not, this is to be called again: with
    /// this vault's password of now if that says `needsPassword`, and with the account's if it says `wrongPassword`.
    case done(join: SealedJoinAnswer, leftBehind: Int, mayHoldOldCopies: Bool)
    case needsAgreement([LeftItem])
    /// Another than was given, as another device has changed it. Everything is kept.
    case needsPassword
    case wrongPassword
    case inProgress(SealedMover)
    case takenOver(SealedMover)
    /// The account has something that this version doesn't know.
    case updateApp
    /// `copyBytes`: what the new copy takes so far.
    case overQuota(copyBytes: Int)
    case switchedOff
    case syncIsRunning
    /// `mayBeDone`: the commit was sent, and nothing says yet what came of it, or that it was made. Call this again, and it
    /// finds out.
    case stopped(MoveStop, mayBeDone: Bool)
}

struct MoveOutcome: Sendable {
    let result: MoveResult
    /// Notes that this call has made or brought up to date.
    let copiedNoteIds: [String]
}

enum MoveStop: Error, Sendable {
    /// The account, the connection or this device, as for any sync. `cancelled` is the person's stop.
    case sync(SealedSyncStop)
    /// There's nothing to move.
    case newAccount
    /// The connection doesn't say whose it is, and no key opens without that. Connecting again does.
    case unknownUser
    /// What the server has is no key that any password opens.
    case unreadableKey
    /// An upgrade of an account that this device is in.
    case alreadyMoved
    /// The account has no wrapped key, and this device has never synced it, so nothing says that it can read it.
    case noKey
    /// The account has no wrapped key, and this vault's own opens nothing that the server has.
    case foreignKey
    case noGenerationLeft
    /// Another device changes the account, and the move doesn't get any further.
    case keepsChanging
    /// The server lacks something, whatever is sent to it.
    case copyIncomplete
    /// To be named in one request.
    case tooMuchLeft
    /// The server said so, and then that it isn't.
    case notCommitted
    /// A fault of this client's, or of its database.
    case failed(any Error)
}

enum GiveUpResult: Sendable {
    /// The account is as it was, and nothing of the move is left here.
    case gaveUp
    /// It had gone through, so there's nothing to give up. `runMove` finishes it.
    case committed
    case syncIsRunning
    case stopped(MoveStop)
}

// MARK: - Stopping

/// What ends a move from outside. The person can stop anything but a commit that has been sent, and finding out what
/// came of it: also the sync before the move and the joining after it, which the next call then does. Once the app locks,
/// everything stops.
final class MoveStopper: Sendable {
    enum Cause: Sendable { case person, locked }

    private struct State {
        var cause: Cause?
        /// Those that the person can stop.
        var clients: [SealedClient]
        /// What is under way without a client of its own here.
        var cancel: (@Sendable () -> Void)?
    }

    /// For the commit, and what follows.
    let steady: SealedClient
    private let state: OSAllocatedUnfairLock<State>

    init(asking: SealedClient, steady: SealedClient) {
        self.steady = steady
        state = OSAllocatedUnfairLock(initialState: State(clients: [asking]))
    }

    var isStopped: Bool { state.withLock { $0.cause != nil } }
    var isLocked: Bool { state.withLock { $0.cause == .locked } }

    func stop(_ cause: Cause) {
        state.withLock { state in
            if state.cause != .locked { state.cause = cause }
            state.clients.forEach { $0.stop() }
            state.cancel?()
        }
        if cause == .locked { steady.stop() }
    }

    /// Have the person's stop end this one too.
    func add(_ client: SealedClient) {
        state.withLock { state in
            state.clients.append(client)
            if state.cause != nil { client.stop() }
        }
    }

    /// Have a stop cancel `work`, which then ends as one whose connection is lost. Nil if it's stopped already. One at a
    /// time.
    func running<Value: Sendable>(_ work: @escaping @Sendable () async -> Value) async -> Value? {
        let running = state.withLock { state -> Task<Value, Never>? in
            guard state.cause == nil else { return nil }
            let running = Task { await work() }
            state.cancel = { running.cancel() }
            return running
        }
        let value = await running?.value
        state.withLock { $0.cancel = nil }
        return value
    }
}

// MARK: - The move

/// One call of `SyncService.runMove` or `giveUpMove`.
actor SealedMove {
    /// What the service has for it, and does for it in the same turn.
    struct Around: Sendable {
        let db: DatabaseManager
        /// The vault's own.
        let key: SymmetricKey
        let endpoint, apiKey: String
        let surroundings: SealedSurroundings
        /// Give version 1's server the account's key under a password that was changed here, if that still waits.
        let finishPasswordChange: @Sendable () async -> Void
        /// One ordinary sync, however it ends.
        let sync: @Sendable () async -> Void
        let join: @Sendable (SealedJoiner.Means) async -> SealedJoinAnswer
        /// Notes that were made or changed.
        let hasCopied: @Sendable ([String]) async -> Void
    }

    enum Limit {
        /// Requests that fail in a row for something that passes, before the move stops.
        static let failures = 10
        /// Commits that are refused in a row, without the copy getting any further.
        static let rounds = 10
        /// And in all: what counts as getting further is the server's word.
        static let refusals = 100
        /// So often a move is begun again that was lost, or that nobody has the key of.
        static let starts = 3
        static let texts = 5
        static let retry: TimeInterval = 60
        static let retryAfterTimeOut: TimeInterval = 15
        /// The first after a connection that was lost: coming back from the background, the app finds all of them so.
        static let retryOnce: TimeInterval = 2
        /// The server lets another device take over after a quarter of an hour.
        static let silence: TimeInterval = 10 * 60
        static let betweenProgress: TimeInterval = 0.25
        /// Of things read or listed, if the server says that there are so many.
        static func things(_ said: Int) -> Int { min(said, SealedSync.mostItems) * 2 + 10_000 }
    }

    /// Ends the move from wherever it is.
    struct Ended: Error {
        let result: MoveResult

        init(_ result: MoveResult) { self.result = result }
        init(_ stop: MoveStop) { result = .stopped(stop, mayBeDone: false) }
    }

    /// What the account is encrypted with now, and the time of its wrapped key.
    struct Present {
        /// The text that it was found in, so that it takes long only once.
        var wrapped: String?
        var updatedAt: String?
        /// Of an account from before sealed sync.
        var oldKey: SymmetricKey?
        /// Nothing has shown yet that it's the account's.
        var isUnproven = false
    }

    /// A move that the server and this device have. Only this actor touches it.
    final class Moving {
        let stored: SyncRepository.StoredMove
        let syncKey: Data
        let items: SealedItems
        let source: any MoveSource
        var cursor: String
        /// Named by the server as lacking in the copy, where this device's record didn't have them as sent.
        var sought: [ItemKey] = []
        /// Those of them that were found. Each counts once, or a server could have a move go on for ever.
        var found: Set<ItemKey> = []
        var hasReadAgain = false

        init(_ stored: SyncRepository.StoredMove, syncKey: Data, items: SealedItems, source: any MoveSource) {
            (self.stored, self.syncKey, self.items, self.source) = (stored, syncKey, items, source)
            cursor = stored.cursor
        }
    }

    let around: Around
    let options: MoveOptions
    nonisolated let stopper: MoveStopper
    /// The person can stop its requests.
    let asking: SealedClient
    private let connection: Int

    var failures = 0
    var userId = ""
    var present: Present?
    /// The vault's lock as the call began, if the password that the new key is for opened it.
    var lock: EncryptionMetadata?
    /// The new key wrapped with that password: once in a call.
    private var wrapped: (keyId: String, generation: Int, text: String)?
    private var progress = MoveProgress()
    private var toldAt = Date.distantPast
    /// When the server last took something.
    var activeAt = Date.distantPast
    /// What became of the items that are being sent.
    private var settled: [ItemKey: MoveItem] = [:]
    var copiedNoteIds: [String] = []
    /// By the id of a note, what its copy was held against in this call.
    var copied: [String: String] = [:]
    /// In this call, so its password was right.
    private var hasSentCommit = false
    /// See `unsure`.
    private var mayBeDone = false

    init(_ around: Around, _ options: MoveOptions) {
        (self.around, self.options) = (around, options)
        func client() -> SealedClient {
            SealedClient(endpoint: around.endpoint, apiKey: around.apiKey, configuration: around.surroundings.configuration)
        }
        asking = client()
        stopper = MoveStopper(asking: asking, steady: client())
        connection = around.db.syncTurns.connection
    }

    // MARK: - Running

    func run() async -> MoveOutcome {
        var result: MoveResult
        do { result = try await begun() } catch { result = answer(for: error) }
        if mayBeDone { result = await unsure(result) }
        // However far it got, the app is locked now
        if case .stopped(.sync(.cancelled), let mayBeDone) = result, stopper.isLocked {
            result = .stopped(.sync(.locked), mayBeDone: mayBeDone)
        }
        return MoveOutcome(result: result, copiedNoteIds: copiedNoteIds)
    }

    /// A commit was sent, or the vault has it, and since then nothing has said that the account is as it was. Nobody is to
    /// be told of anything else then, as if nothing had come of the move.
    private func unsure(_ result: MoveResult) async -> MoveResult {
        switch result {
        case .done: return result
        case .stopped(let stop, _): return .stopped(stop, mayBeDone: true)
        case .overQuota: return .stopped(.sync(.overQuota), mayBeDone: true)
        case .switchedOff: return .stopped(.sync(.switchedOff), mayBeDone: true)
        case .needsAgreement, .needsPassword, .wrongPassword, .inProgress, .takenOver, .updateApp, .syncIsRunning: break
        }
        // These ask for something, which only makes sense if the move didn't go through
        do {
            let found = try await readSituation(stopper.steady)
            if found.situation == .committed { return try await finish(found) }
            return mayBeDone ? .stopped(misfit(of: found) ?? .notCommitted, mayBeDone: true) : result
        } catch {
            return .stopped(stop(for: error), mayBeDone: true)
        }
    }

    private func begun() async throws -> MoveResult {
        try startRun()
        guard let vaultsLock = try EncryptionRepository(db: around.db).get() else { throw AppStateError.notInitialised }
        if await vaultsLock.isOpened(with: options.chosen, giving: around.key) { lock = vaultsLock }
        // The change of the password sends it too, and may be done with that at any moment: so this asks before it reads
        let isOwed = try read(SyncRepository.owedKey) != nil
        var found = try await readAccount()
        if found.situation != .committed, misfit(of: found) == nil {
            if try await finishPasswordChange() || isOwed { found = try await readAccount() }
            if found.situation != .committed, misfit(of: found) == nil {
                try await openPresent(found.vault)
                // So that as little as possible of this device's own is still to go up. It's no reason to stop if that fails
                _ = await stopper.running(around.sync)
            }
        }
        return try await move()
    }

    /// What a change of this vault's password still owes the account as it is, before a password is held against that: or
    /// the one that somebody had a reason to give up would open it, and the one of now wouldn't. So a replacement ends if
    /// it can't be sent. An upgrade goes on (`openPresent`), as its server may take none any more. Returns whether the
    /// account has to be read again.
    private func finishPasswordChange() async throws -> Bool {
        if options.pendingPurpose == .upgrade {
            await around.finishPasswordChange()
            return false
        }
        return try await patiently { try await vault(asking).sendOwedKey(password: options.password) } != .nothingOwed
    }

    private func startRun() throws {
        guard let userId = try read(SyncRepository.userId) else { throw Ended(.unknownUser) }
        self.userId = userId
        activeAt = now
        // Of an earlier call, before the app was closed even
        mayBeDone = try read(SyncRepository.isCommitSent)
    }

    /// Whatever ends a move, as what the person can be told.
    private func answer(for error: any Error) -> MoveResult {
        if let ended = error as? Ended { return ended.result }
        if error is UnknownKind { return .updateApp }
        switch stop(for: error) {
        case .sync(.overQuota):
            // Of the page that it ended in nothing is stored yet
            let unstored = settled.values.reduce(0) { $0 + ($1.state == .taken ? $1.size ?? 0 : 0) }
            return .overQuota(copyBytes: ((try? read(SyncRepository.copyBytes)) ?? 0) + unstored)
        case .sync(.switchedOff): return .switchedOff
        case let stop: return .stopped(stop, mayBeDone: false)
        }
    }

    private func stop(for error: any Error) -> MoveStop {
        if case .stopped(let stop, _)? = (error as? Ended)?.result { return stop }
        // The vault has another key, and whoever gave it that has let this service go
        if error is VaultLockChanged { return .sync(.locked) }
        return SealedSyncStop(error).map(MoveStop.sync) ?? .failed(error)
    }

    var now: Date { around.surroundings.now() }

    // MARK: Stored

    func read<Value>(_ work: (Database) throws -> Value) throws -> Value {
        try around.db.dbPool.read { try checked($0, work) }
    }

    func write<Value>(_ work: (Database) throws -> Value) throws -> Value {
        try around.surroundings.passes(.beforeStoring)
        let value = try around.db.dbPool.write { try checked($0, work) }
        try around.surroundings.passes(.afterStoring)
        return value
    }

    private func checked<Value>(_ db: Database, _ work: (Database) throws -> Value) throws -> Value {
        guard !stopper.isLocked else { throw SealedSyncStop.locked }
        guard around.db.syncTurns.connection == connection else { throw SealedSyncStop.left }
        return try work(db)
    }

    // MARK: Asking

    /// Ask, and ask again after a wait for as long as it fails for something that passes. Every request of a move can
    /// be sent twice. None is sent once sync is switched off, or this device has left the account.
    func patiently<Value>(_ request: () async throws -> Value) async throws -> Value {
        while true {
            try read { _ in }
            do {
                let value = try await request()
                failures = 0
                return value
            } catch let error as SealedSyncError {
                guard var seconds = Self.wait(after: error) else {
                    failures = 0 // it has answered
                    throw error
                }
                failures += 1
                guard failures < Limit.failures else { throw error }
                if error == .connectionLost, failures == 1 { seconds = Limit.retryOnce }
                options.onWaiting(seconds)
                await stopper.running { [wait = around.surroundings.wait, seconds] in await wait(seconds) }
                guard !stopper.isStopped else { throw SealedSyncError.cancelled }
                options.onWaiting(nil)
            }
        }
    }

    /// Nil for what doesn't pass by itself.
    private static func wait(after error: SealedSyncError) -> TimeInterval? {
        switch error {
        case .busy(let wait): wait
        case .timedOut(let wait): wait ?? Limit.retryAfterTimeOut
        case .offline, .connectionLost, .serverFault: Limit.retry
        default: nil
        }
    }

    private func tell(isLast: Bool = false) {
        let now = now
        guard isLast || abs(now.timeIntervalSince(toldAt)) >= Limit.betweenProgress else { return }
        toldAt = now
        options.onProgress(progress)
    }

    // MARK: - Whether this device can

    private func vault(_ client: SealedClient) -> SealedVaultService {
        SealedVaultService(db: around.db, key: around.key, client: client)
    }

    private func readAccount() async throws -> SealedVaultService.Standing { try await patiently { try await readSituation(asking) } }

    private func readSituation(_ client: SealedClient) async throws -> SealedVaultService.Standing {
        let found = try await vault(client).readSituation()
        switch found.situation {
        case .committed: mayBeDone = true
        case .needsUpgrade, .current: try nothingCameOfIt()
        // One that lets this device in no more, was put back, emptied or given another key can have committed all the same
        case .oldServer, .lowerGeneration, .needsKey, .serverEmpty, .newAccount: break
        }
        return found
    }

    private func nothingCameOfIt() throws {
        if try read(SyncRepository.isCommitSent) { try write(SyncRepository.forgetCommit) }
        mayBeDone = false
    }

    /// What the account has to be to this device. Anything else ends the move before it starts.
    private func misfit(of found: SealedVaultService.Standing) -> MoveStop? {
        let isUpgrade = options.pendingPurpose == .upgrade
        switch found.situation {
        case .needsUpgrade: return isUpgrade ? nil : .sync(.needsUpgrade)
        case .current: return isUpgrade ? .alreadyMoved : nil
        case .newAccount: return .newAccount
        case .oldServer: return .sync(.oldServer)
        case .lowerGeneration: return .sync(.lowerGeneration)
        case .serverEmpty: return .sync(.serverEmpty)
        case .needsKey, .committed: return .sync(.needsKey)
        }
    }

    private func isVaults(_ password: String) async throws -> Bool {
        guard let lock = try EncryptionRepository(db: around.db).get() else { return false }
        return await lock.isOpened(with: password, giving: around.key)
    }

    /// See to it that the password opens what the account has now. Nothing is sent before that is known.
    private func openPresent(_ vault: SealedVault?) async throws {
        if options.pendingPurpose == .replace { return try await openPresentKey(vault) }

        guard let there = try await patiently({ try await asking.oldWrappedKey() }) else {
            // The notes are then under the key of whoever has synced them
            guard try await isVaults(options.password) else { throw Ended(.wrongPassword) }
            guard try read(SyncRepository.hasSynced) else { throw Ended(.noKey) }
            present = Present(oldKey: around.key, isUnproven: true)
            return
        }
        if present?.wrapped?.hasSameBytes(as: there.blob) == true {
            present?.updatedAt = there.updatedAt
            return
        }
        guard there.kdfVersion == CryptoService.wrappingKdfVersion,
              (Int(CryptoService.wrappingIterations)...Self.maxOldIterations).contains(there.kdfIterations),
              let box = try? CryptoService.parseEncryptedJSON(there.blob) else { throw Ended(.unreadableKey) }
        if present?.wrapped == nil, try read({ try SyncRepository.owesOldKey(over: there.blob, in: $0) }) {
            // The server lacks the change of the password, and the one that was given up still opens what it has. That one
            // is no good any more, and the vault's own is, which the account then ends under
            guard try await isVaults(options.password) else { throw Ended(.wrongPassword) }
            present = Present(wrapped: there.blob, updatedAt: there.updatedAt, oldKey: around.key, isUnproven: true)
            return
        }
        let (password, salt) = (options.password, Data(userId.utf8))
        let opened = await Task.detached(priority: .userInitiated) {
            try? CryptoService.unwrapMasterKey(box, with: CryptoService.deriveKey(
                password: password, salt: salt, iterations: UInt32(there.kdfIterations)
            ))
        }.value
        guard let opened, opened.count == CryptoService.keyLength else { throw try await refusal() }
        present = Present(wrapped: there.blob, updatedAt: there.updatedAt, oldKey: SymmetricKey(data: opened))
    }

    /// The server's word, and enough to hang the app with.
    private static let maxOldIterations = 20_000_000

    private func openPresentKey(_ vault: SealedVault?) async throws {
        guard let vault, let there = vault.key else { throw Ended(.sync(.needsKey)) }
        var isKnown = false
        if let before = present?.wrapped {
            // One that this device has sent itself meanwhile, after a change of the password here. The new key then needs
            // a password of its own: one that was chosen, or the changed one, if that is known
            let isSentSince = try read { db in
                try SyncRepository.madeKeys(in: db).contains(there.wrapped)
                    && (options.newPassword != nil || SyncRepository.owedPendingKey(in: db) != nil)
            }
            isKnown = before.hasSameBytes(as: there.wrapped) || isSentSince
        }
        if !isKnown {
            do {
                _ = try await self.vault(asking).openSyncKey(of: vault, password: options.password)
            } catch SealedDataError.wrongPassword {
                throw try await refusal()
            } catch is SealedDataError {
                throw Ended(.unreadableKey)
            }
        }
        present = Present(wrapped: there.wrapped, updatedAt: there.updatedAt)
    }

    /// The vault's own is no mistake, and neither is one that was right before: the account's has been changed.
    private func refusal() async throws -> Ended {
        if present != nil { return Ended(.needsPassword) }
        return Ended(try await isVaults(options.password) ? .needsPassword : .wrongPassword)
    }

    private func source(of vault: SealedVault, to items: SealedItems) throws -> any MoveSource {
        func client(_ generation: Int, _ keys: SyncKeys) -> SealedClient {
            let client = SealedClient(
                endpoint: around.endpoint, apiKey: around.apiKey, generation: generation, keys: keys,
                configuration: around.surroundings.configuration
            )
            stopper.add(client)
            return client
        }
        if let there = vault.key {
            guard let syncKey = try read({ try SyncRepository.syncKey(key: around.key, in: $0) }) else { throw SealedSyncStop.left }
            let keys = try SyncKeys(syncKey: syncKey)
            guard keys.keyId == there.id else { throw SealedSyncStop.left }
            return SealedSource(client: client(vault.generation, keys), from: keys, items: items)
        }
        let old = present?.oldKey ?? around.key
        return OldSource(
            client: asking, oldKeys: old == around.key ? [old] : [old, around.key],
            knownFiles: try AttachmentRepository(db: around.db).listBlobIds(), items: items
        )
    }

    // MARK: - From the start to the commit

    private func move() async throws -> MoveResult {
        var hasLost = false
        for tries in 1...Limit.starts {
            // Before anything is thrown away or started, also after a move that was lost
            let found = try await readAccount()
            if found.situation == .committed { return try await finish(found) }
            let record = try read(SyncRepository.storedMove)
            let misfit = misfit(of: found)
            guard misfit == nil, let account = found.vault else {
                // Of a server that was put back, or is of another version, this says nothing for good
                if let record, [.needsKey, .serverEmpty, .newAccount].contains(found.situation) { try discard(record) }
                throw Ended(misfit ?? .sync(.oldServer))
            }
            let takesOver = options.takeOver && tries == 1
            if let other = account.move, !other.mine, record != nil || hasLost, !takesOver {
                if let record { try discard(record) }
                return .takenOver(SealedMover(device: other.device, lastActivity: other.lastActivity))
            }
            try await openPresent(account)
            do {
                return try await carryOut(begin(account, takesOver: takesOver))
            } catch is UnknownKind {
                // Another version of the app reads it differently, so it starts afresh
                if let left = try read(SyncRepository.storedMove) {
                    // But a commit from before can have got there only now, and then the key is the account's
                    if try await end(left.moveId) == .lost, try await readAccount().situation == .committed {
                        hasLost = true
                        continue
                    }
                    try discard(left)
                }
                throw UnknownKind()
            } catch SealedSyncError.moveInProgress(let mover) {
                return .inProgress(mover)
            } catch let error as SealedSyncError where [.moveLost, .vaultChanged].contains(error) {
                hasLost = true
            }
        }
        throw Ended(.keepsChanging)
    }

    private func discard(_ record: SyncRepository.StoredMove) throws { try write { try SyncRepository.discard(record, in: $0) } }

    private static func newKey() throws -> (syncKey: Data, keys: SyncKeys) {
        let syncKey = WrappedSyncKey.generate()
        return (syncKey, try SyncKeys(syncKey: syncKey))
    }

    /// A move of this device's, and the key that belongs to it.
    private func begin(_ account: SealedVault, takesOver: Bool) async throws -> Moving {
        // Where the password opened the account's key, it is the right one, whatever became of the notes
        if options.pendingPurpose == .upgrade, present?.isUnproven == true, try read(SyncRepository.storedMove) == nil {
            let items = SealedItems(key: around.key, keys: try Self.newKey().keys)
            guard try await opensAnything(source(of: account, to: items)) else { throw Ended(.foreignKey) }
        }
        for tries in 1...Limit.starts {
            let started: StartedMove
            do {
                started = try await patiently { try await asking.startMove(takeOver: takesOver && tries == 1) }
            } catch SealedSyncError.badRequest {
                throw Ended(.noGenerationLeft)
            }
            guard started.generation > account.generation else { throw SealedSyncError.unreadableReply }
            activeAt = now

            let record = try read(SyncRepository.storedMove)
            if let record, record.purpose == options.pendingPurpose, record.moveId.hasSameBytes(as: started.moveId),
               record.generation == started.generation, let held = try pendingKey(of: record) {
                let items = SealedItems(key: around.key, keys: held.keys)
                return Moving(record, syncKey: held.syncKey, items: items, source: try source(of: account, to: items))
            }
            if record != nil, misfit(of: try await readAccount()) != nil {
                // A commit from before got there since the vault was read, and the account has the key that is held here
                _ = try await end(started.moveId)
                throw SealedSyncError.vaultChanged
            }
            let list = try await patiently { try await asking.listMove() }
            if let list, list.move.moveId.hasSameBytes(as: started.moveId), list.items.isEmpty, list.files.isEmpty {
                return try keepNewKey(for: started, account)
            }
            // What is there was sealed under a key that nobody has any more
            if tries < Limit.starts, list != nil { _ = try await end(started.moveId) }
        }
        throw SealedSyncError.unreadableReply
    }

    /// Nil for one that is damaged: nothing that was sent opens without it.
    private func pendingKey(of record: SyncRepository.StoredMove) throws -> (syncKey: Data, keys: SyncKeys)? {
        do {
            guard let pending = try read({ try SyncRepository.pendingKey(key: around.key, in: $0) }) else { return nil }
            let keys = try SyncKeys(syncKey: pending.syncKey)
            return keys.keyId == record.keyId ? (pending.syncKey, keys) : nil
        } catch let error where !(error is DatabaseError || error is SealedSyncStop) {
            return nil
        }
    }

    /// Before anything is sent that only this key opens.
    private func keepNewKey(for started: StartedMove, _ account: SealedVault) throws -> Moving {
        let (syncKey, keys) = try Self.newKey()
        let pending = PendingKey(
            purpose: options.pendingPurpose, syncKey: syncKey, keyId: keys.keyId, generation: started.generation
        )
        let stored = try write { db in
            try SyncRepository.startMove(
                pending, moveId: started.moveId, keyUpdatedAt: present?.updatedAt, key: around.key, in: db
            )
        }
        guard let stored else { throw SealedSyncStop.left }
        let items = SealedItems(key: around.key, keys: keys)
        return Moving(stored, syncKey: syncKey, items: items, source: try source(of: account, to: items))
    }

    private enum End { case ended, lost }

    /// One that is gone already is as good.
    private func end(_ moveId: String) async throws -> End {
        do {
            try await patiently { try await asking.endMove(moveId: moveId) }
            return .ended
        } catch SealedSyncError.moveLost {
            return .lost
        }
    }

    /// Until the server has switched, or only the person can go on.
    private func carryOut(_ move: Moving) async throws -> MoveResult {
        var (refusals, all) = (0, 0)
        func refusedAgain(_ stop: MoveStop) throws {
            (refusals, all) = (refusals + 1, all + 1)
            guard refusals < Limit.rounds, all < Limit.refusals else { throw Ended(stop) }
        }
        var (isFirst, changedAt) = (true, String?.none)
        while true {
            try await readOn(move)
            // The account was written to, and this has read that
            if let at = changedAt, !at.hasSameBytes(as: move.cursor) { refusals = 0 }
            changedAt = nil
            try await askForFiles(move, isFirst: isFirst)
            isFirst = false
            if try hasFoundSought(move) { refusals = 0 }
            guard let copy = try await compareCopy(move) else {
                try refusedAgain(.copyIncomplete)
                continue
            }

            let left = try read(SyncRepository.leftBehind)
            guard left.allSatisfy({ options.agreed.contains($0.agreement) }) else {
                tell(isLast: true)
                return .needsAgreement(try left.map { try listed($0, move) })
            }
            if options.copyNotes { try await makeCopies(move) }

            let text = try await text(for: move)
            guard !stopper.isStopped else { throw SealedSyncError.cancelled }
            let commit = MoveCommit(
                moveId: move.stored.moveId, keyId: move.stored.keyId, wrappedKey: text, keyUpdatedAt: present?.updatedAt,
                items: copy.items, blobs: copy.files, readUpTo: move.cursor,
                leftBehind: MoveCommit.Names(
                    items: left.filter { !$0.isFile }.map { .init(kind: $0.kind, id: $0.id) }, blobs: left.filter(\.isFile).map(\.id)
                )
            )
            do {
                _ = try await patiently {
                    hasSentCommit = true
                    do { return try await stopper.steady.commitMove(commit) } catch let error as SealedSyncError {
                        // Of any try: the server can have made it, and then not let this device in any more
                        mayBeDone = mayBeDone || error.mayHaveTakenEffect
                        if !mayBeDone { try nothingCameOfIt() }
                        throw error
                    }
                }
            } catch let error as SealedSyncError {
                switch error {
                // It looks for a commit that it has made before it refuses one for any of these
                case .copyChanged:
                    try refusedAgain(.keepsChanging)
                    changedAt = move.cursor
                case .keyChanged:
                    try refusedAgain(.keepsChanging)
                    try await openChangedKey()
                case .copyIncomplete(let absent):
                    try refusedAgain(.copyIncomplete)
                    if let absent { try await sendAbsent(absent, move) }
                case .moveLost, .vaultChanged: throw error
                case .tooLarge where !mayBeDone: throw left.isEmpty ? error : Ended(.tooMuchLeft)
                default:
                    guard mayBeDone else { throw error }
                    return try await afterLostCommit(error)
                }
                continue
            }
            mayBeDone = true
            // Only the vault says that it was made: to believe an answer would be to join with a key that the account
            // doesn't have
            let found = try await patiently { try await readSituation(stopper.steady) }
            guard found.situation == .committed else { throw Ended(mayBeDone ? misfit(of: found) ?? .notCommitted : .notCommitted) }
            tell(isLast: true)
            return try await finish(found, isConfirmed: true)
        }
    }

    /// The commit was sent, and that is as much as is known. The vault says more, if it can be had: nobody is to be
    /// told that nothing came of it if something did.
    private func afterLostCommit(_ error: SealedSyncError) async throws -> MoveResult {
        let found: SealedVaultService.Standing
        do { found = try await readSituation(stopper.steady) } catch let unread {
            // A lock can have come since
            throw stopper.isLocked ? unread : error
        }
        guard found.situation == .committed else { throw error }
        tell(isLast: true)
        return try await finish(found)
    }

    /// Another wrapping of the same key. Whoever wrote it, what was sent is still good.
    private func openChangedKey() async throws {
        let found = try await readAccount()
        guard misfit(of: found) == nil else { throw SealedSyncError.moveLost } // for the account to be looked at afresh
        try await openPresent(found.vault)
    }

    /// What the new key is given to the account as. One under this vault's password is known again from here on. If
    /// that was changed since the move began, what it owes the key goes instead, but not in place of a password that
    /// never was this vault's: the person named that for the account.
    private func text(for move: Moving) async throws -> String {
        let isOwn = try present?.wrapped.map { text in try read { try SyncRepository.madeKeys(in: $0).contains(text) } } ?? false
        let isAccounts = lock == nil && (options.newPassword != nil || !isOwn)
        for _ in 1...Limit.texts {
            let owed = isAccounts ? nil : try read(SyncRepository.owedPendingKey)
            let text: CommitText = if let owed {
                .owed(owed.wrapped)
            } else if let lock {
                .ofVault(try await wrapOnce(move), lock: lock)
            } else {
                .ofAccount(try await wrapOnce(move))
            }
            if try write({ try SyncRepository.willCommit(text, over: present?.updatedAt, of: move.stored, in: $0) }) { return text.wrapped }
            if owed == nil, try read(SyncRepository.owedPendingKey) == nil { break }
        }
        throw Ended(.needsPassword)
    }

    private func wrapOnce(_ move: Moving) async throws -> String {
        let (keyId, generation) = (move.stored.keyId, move.stored.generation)
        if let wrapped, wrapped.keyId == keyId, wrapped.generation == generation { return wrapped.text }
        let text = try await SealedVaultService.wrap(
            move.syncKey, password: options.chosen, userId: userId, generation: generation
        )
        wrapped = (keyId, generation, text)
        return text
    }

    // MARK: - Reading and sending

    /// The pages after a cursor, which come to an end whatever the server says. `take` returns whether to go on.
    func readPages(_ source: any MoveSource, from start: String, _ take: (SourcePage) async throws -> Bool) async throws {
        var followed: Set<Data> = []
        var (count, limit) = (0, Int?.none)
        var (cursor, hasMore) = (start, true)
        while hasMore {
            guard followed.insert(Data(cursor.utf8)).inserted else { throw SealedSyncError.unreadableReply }
            let page = try await patiently { try await source.page(cursor) }
            let most = limit ?? Limit.things((page.remaining ?? 0) + page.counted) * source.mostForEach
            (count, limit) = (count + max(page.items.count, 1), most)
            guard count <= most else { throw SealedSyncError.unreadableReply }
            guard try await take(page) else { return }
            (cursor, hasMore) = (page.nextCursor, page.hasMore)
        }
    }

    /// Whether the keys open anything that the server holds, or there's nothing to open. If not, it's another
    /// account's, and a move would leave everything behind.
    private func opensAnything(_ source: any MoveSource) async throws -> Bool {
        var (hasAny, hasOpened) = (false, false)
        try await readPages(source, from: "") { page in
            for item in page.items where !item.isGone {
                hasAny = true
                do { _ = try item.seal() } catch let trouble as MoveTrouble where trouble.reason == .unreadable { continue } catch is MoveTrouble {}
                hasOpened = true
                return false
            }
            return true
        }
        return hasOpened || !hasAny
    }

    private func readOn(_ move: Moving) async throws {
        if move.cursor.isEmpty { (progress.read, progress.of) = (0, nil) }
        try await keepAlive(move)
        try await readPages(move.source, from: move.cursor) { page in
            progress.read += page.counted
            if let remaining = page.remaining { progress.of = progress.read + remaining }
            if !page.items.isEmpty || !page.nextCursor.hasSameBytes(as: move.cursor) {
                try await take(page.items, upTo: page.nextCursor, move)
            }
            move.cursor = page.nextCursor
            tell()
            try await keepAlive(move)
            return true
        }
    }

    /// The server takes a move for abandoned that it hears nothing of.
    func keepAlive(_ move: Moving) async throws {
        // The clock can have been set back
        guard abs(now.timeIntervalSince(activeAt)) >= Limit.silence else { return }
        let started = try await patiently { try await asking.startMove(takeOver: false) }
        guard started.moveId.hasSameBytes(as: move.stored.moveId) else { throw SealedSyncError.moveLost }
        activeAt = now
    }

    private func settle(_ rows: some Sequence<MoveItem>, of move: Moving, cursor: String? = nil) throws {
        try write { try SyncRepository.settle(rows, of: move.stored, cursor: cursor, in: $0) }
    }

    /// Send what a page has. All of it is named in the record before that, and the record says what became of each
    /// before the cursor goes past it. Without `cursor`, these were asked for by their names.
    private func take(_ items: [any SourceItem], upTo cursor: String?, _ move: Moving) async throws {
        var named: [ItemKey: MoveItem] = [:]
        // Of two with one name the last counts
        var (sources, namedBy) = ([ItemKey: any SourceItem](), [ItemKey: [any SourceItem]]())
        var order: [ItemKey] = []
        for item in items {
            if sources.updateValue(item, forKey: item.key) == nil { order.append(item.key) }
            named[item.key] = MoveItem(kind: item.key.kind, id: item.key.id, noteId: item.noteId)
            for file in item.files {
                let key = ItemKey(kind: MoveItem.file, id: file)
                if namedBy[key] == nil { order.append(key) }
                named[key] = MoveItem(kind: MoveItem.file, id: file, noteId: item.noteId ?? item.key.id)
                namedBy[key, default: []].append(item)
            }
        }
        let before = try read { try SyncRepository.moveItems(order, in: $0) }
        let unknown = order.filter { before[$0] == nil }.compactMap { named[$0] }
        if !unknown.isEmpty { try settle(unknown, of: move) }

        let settled = try await send(order.compactMap { sources[$0] }, before, move)
        for key in order {
            guard let names = namedBy[key], let row = before[key] ?? named[key], row.state != .taken else { continue }
            try await settleFile(row, move) { names.lazy.compactMap { $0.nameOfFile(key.id) }.first }
        }
        try settle(settled, of: move, cursor: cursor)
        self.settled = [:]
    }

    /// What is to be stored of each.
    private func send(_ items: [any SourceItem], _ before: [ItemKey: MoveItem], _ move: Moving) async throws -> [MoveItem] {
        settled = [:]
        let sources = Dictionary(items.map { ($0.key, $0) }) { _, last in last }
        func cannot(_ item: any SourceItem, _ trouble: MoveTrouble, size: Int? = nil) throws {
            let earlier = before[item.key]
            settled[item.key] = MoveItem(
                kind: item.key.kind, id: item.key.id, state: .cannotConvert, reason: trouble.reason, field: trouble.field, size: size,
                noteId: item.noteId, gone: item.isGone, entry: item.entry,
                hasEarlier: earlier?.state == .taken || earlier?.hasEarlier == true, canCopy: trouble.canCopy,
                about: try MoveItem.sealed(item.about(), key: around.key), copiedTo: earlier?.copiedTo, copiedFrom: earlier?.copiedFrom,
                copiedAs: earlier?.copiedAs, lacksFiles: earlier?.lacksFiles
            )
        }
        var toSend: [SealedItem] = []
        for item in items {
            do { toSend.append(try item.seal()) } catch let trouble as MoveTrouble { try cannot(item, trouble) }
        }
        for refused in try await put(toSend, move) {
            let item = refused.item
            guard let reason = refused.reason == .tooLarge ? try await sendShortened(item, move) : refused.reason,
                  let source = sources[ItemKey(kind: item.kind, id: item.id)] else { continue }
            try cannot(source, MoveTrouble(reason == .tooLarge ? .tooLarge : .refused), size: SealedRules.countedSize(of: item))
        }
        return Array(settled.values)
    }

    private func put(_ items: [SealedItem], _ move: Moving) async throws -> [RefusedItem] {
        guard !items.isEmpty else { return [] }
        try await keepAlive(move)
        return try await patiently {
            try await asking.putMoveItems(items, moveId: move.stored.moveId) { await self.hasTaken($0) }
        }
    }

    private func hasTaken(_ items: [SealedItem]) {
        activeAt = now
        for item in items {
            let key = ItemKey(kind: item.kind, id: item.id)
            if settled[key] == nil { progress.sent += 1 }
            settled[key] = MoveItem(
                kind: item.kind, id: item.id, state: .taken, rev: item.rev, size: SealedRules.countedSize(of: item), noteId: item.noteId,
                gone: item.gone
            )
        }
        tell()
    }

    /// Send an item that is too large by itself with as many of its ancestors as the server takes. The oldest, at the
    /// end, are the least loss. No reply says how many that is, so it's found by halves. Returns why it isn't taken with
    /// none of them either.
    private func sendShortened(_ item: SealedItem, _ move: Moving) async throws -> PushResult.Refusal? {
        guard !item.ancestors.isEmpty else { return .tooLarge }
        func refusal(with count: Int) async throws -> PushResult.Refusal? {
            try await put([SealedItem(
                kind: item.kind, id: item.id, noteId: item.noteId, rev: item.rev, ancestors: Array(item.ancestors.prefix(count)),
                blobs: item.blobs, gone: item.gone, data: item.data
            )], move).first?.reason
        }
        // The rest is only worth the asking if it's taken with none
        if let refusal = try await refusal(with: 0) { return refusal }
        var (taken, refused) = (0, item.ancestors.count)
        while taken + 1 < refused {
            let middle = (taken + refused) / 2
            if try await refusal(with: middle) != nil { refused = middle } else { taken = middle }
        }
        return nil
    }

    /// Fetch a file and send it, and store what became of it at once: it's the longest that anything takes. One at a
    /// time, as they can be large. `name`: what a note calls it.
    private func settleFile(_ before: MoveItem, _ move: Moving, name: () -> String? = { nil }) async throws {
        var row = try await sendFile(before.id, move)
        row.noteId = before.noteId
        if row.state != .taken {
            // It can arrive later, and not be movable then
            row.about = try before.about ?? MoveItem.sealed(MoveItem.About(title: name()), key: around.key)
        }
        guard (row.state, row.reason, row.entry, row.about) != (before.state, before.reason, before.entry, before.about) else { return }
        try settle([row], of: move)
    }

    private func sendFile(_ id: String, _ move: Moving) async throws -> MoveItem {
        try await keepAlive(move)
        var found: SourceFile?
        func cannot(_ trouble: MoveTrouble, _ entry: String?) -> MoveItem {
            MoveItem(
                kind: MoveItem.file, id: id, state: .cannotConvert, reason: trouble.reason, field: trouble.field, size: found?.sealed.count,
                entry: entry
            )
        }
        do {
            found = try await patiently { try await move.source.file(id) }
            guard let sealed = found?.sealed else { return MoveItem(kind: MoveItem.file, id: id, state: .absent) }
            try await keepAlive(move)
            try await patiently { try await asking.putMoveFile(id: id, moveId: move.stored.moveId, sealed: sealed) }
        } catch let error as UnmovableFile {
            return cannot(error.trouble, error.entry)
        } catch SealedSyncError.tooLarge {
            return cannot(MoveTrouble(.tooLarge), found?.entry)
        } catch SealedSyncError.badRequest {
            return cannot(MoveTrouble(.refused), found?.entry)
        } catch SealedSyncError.notSendable {
            return cannot(MoveTrouble(.badId, "id"), found?.entry)
        }
        activeAt = now
        progress.files += 1
        tell()
        return MoveItem(kind: MoveItem.file, id: id, state: .taken, size: found?.sealed.count)
    }

    /// Files that the server didn't have can have arrived. Once in a call also those that couldn't be moved.
    private func askForFiles(_ move: Moving, isFirst: Bool) async throws {
        let states: [MoveItem.State] = isFirst ? [.absent, .named, .cannotConvert] : [.absent, .named]
        for key in try read({ try SyncRepository.moveNames(files: true, in: states, $0) }) {
            guard let row = try read({ try SyncRepository.moveItem(key, in: $0) }) else { continue }
            try await settleFile(row, move)
        }
    }

    // MARK: - What the new copy has

    /// How many it holds, by its own list.
    private struct Copy { let items, files: Int }

    /// Hold the list of the new copy against the record, and send what isn't there. Nil if anything was missing: it has
    /// to be looked at again.
    private func compareCopy(_ move: Moving) async throws -> Copy? {
        let most = Limit.things(try read(MoveItem.fetchCount))
        // Of the rows that are listed, and of those that are listed with another revision
        var (listed, differing) = (Set<Int64>(), Set<Int64>())
        /// Listed, and not in the record.
        var strangers: Set<ItemKey> = []
        var (count, fileCount) = (0, 0)
        var (after, followed) = (String?.none, Set<Data>())
        repeat {
            guard let page = try await patiently({ try await asking.listMove(after: after) }),
                  page.move.moveId.hasSameBytes(as: move.stored.moveId) else { throw SealedSyncError.moveLost }
            // What is read counts, as a list can repeat itself for ever
            count += max(page.items.count + page.files.count, 1)
            guard count <= most, page.items.allSatisfy({ BodyItem.Kind(rawValue: $0.kind) != nil }) else { throw SealedSyncError.unreadableReply }
            try read { db in
                let names = page.items.map { (ItemKey(kind: $0.kind, id: $0.id), Optional($0.rev)) }
                    + page.files.map { (ItemKey(kind: MoveItem.file, id: $0), nil) }
                for (key, rev) in names {
                    let row = try SyncRepository.moveRow(key, in: db)
                    let isNew = if let row { listed.insert(row.number).inserted } else { strangers.insert(key).inserted }
                    if isNew, key.kind == MoveItem.file { fileCount += 1 }
                    guard let row else { continue }
                    if row.rev == rev { differing.remove(row.number) } else { differing.insert(row.number) }
                }
            }
            after = page.after
            if let after { guard followed.insert(Data(after.utf8)).inserted else { throw SealedSyncError.unreadableReply } }
        } while after != nil

        // Named before it was sent, all of it. So a part of the record is lost, and what else it had can't be known
        let isLost = !move.hasReadAgain && !strangers.isEmpty
        let missing = try read { db in
            try SyncRepository.takenRows(db) { !listed.contains($0) || differing.contains($0) }
        }
        for key in missing where key.kind == MoveItem.file {
            guard var row = try read({ try SyncRepository.moveItem(key, in: $0) }) else { continue }
            row.state = .named
            try await settleFile(row, move)
        }
        // A stop can leave one named with nothing said of what became of it. After the last page that is for good
        let unsettled = try read { try SyncRepository.moveNames(files: false, in: [.named], $0) }
        let isGone = move.hasReadAgain && !move.source.canAskForItems
        if isGone { try setAbsent(unsettled, move) }
        let toAsk = missing.filter { $0.kind != MoveItem.file } + (isGone ? [] : unsettled)
        if isLost || (!toAsk.isEmpty && !move.source.canAskForItems) { move.hasReadAgain = true }
        if isLost || !toAsk.isEmpty { try await sendAgain(isLost ? [] : toAsk, isAll: isLost, move) }
        guard missing.isEmpty, unsettled.isEmpty, !isLost else { return nil }

        // A server that refuses whatever it's sent says nothing of what it was sent
        guard try !read(SyncRepository.hasOnlyRefused) else { throw SealedSyncError.unreadableReply }
        return Copy(items: listed.count + strangers.count - fileCount, files: fileCount)
    }

    /// The server has them no more, so the copy needn't.
    private func setAbsent(_ keys: [ItemKey], _ move: Moving) throws {
        guard !keys.isEmpty else { return }
        try write { db in
            let rows = try keys.compactMap { try SyncRepository.moveItem($0, in: db) }.map { row in
                var row = row
                row.state = .absent
                return row
            }
            try SyncRepository.settle(rows, of: move.stored, in: db)
        }
    }

    /// Ask for items by their names, or read everything again where the server can't be asked that.
    private func sendAgain(_ keys: [ItemKey], isAll: Bool = false, _ move: Moving) async throws {
        guard !isAll, move.source.canAskForItems else {
            try settle([], of: move, cursor: "")
            move.cursor = ""
            return
        }
        for start in stride(from: 0, to: keys.count, by: 100) {
            var (found, gone) = ([any SourceItem](), [ItemKey]())
            for key in keys[start..<min(start + 100, keys.count)] {
                do {
                    if let item = try await patiently({ try await move.source.item(key) }) { found.append(item) } else { gone.append(key) }
                } catch SealedSyncError.notSendable {
                    gone.append(key) // a name that can't be asked for is as good as none
                }
            }
            try await take(found, upTo: nil, move)
            try setAbsent(gone, move)
        }
    }

    /// Send what the server says that the vault has and the copy hasn't. This device's record was wrong then, or nothing
    /// names it.
    private func sendAbsent(_ absent: AbsentNames, _ move: Moving) async throws {
        guard absent.items.allSatisfy({ BodyItem.Kind(rawValue: $0.kind) != nil }) else { throw UnknownKind() }
        let files = absent.files.map { ItemKey(kind: MoveItem.file, id: $0) }
        let before = try read { try SyncRepository.moveItems(absent.items + files, in: $0) }
        move.sought = (absent.items + files).filter { key in before[key].map { ![.taken, .cannotConvert].contains($0.state) } ?? true }
        let unnamed = files.filter { before[$0] == nil }.map { MoveItem(kind: $0.kind, id: $0.id) }
        if !unnamed.isEmpty { try settle(unnamed, of: move) }
        for key in files {
            var row = before[key] ?? MoveItem(kind: key.kind, id: key.id)
            row.state = .named
            try await settleFile(row, move)
        }
        if !absent.items.isEmpty { try await sendAgain(absent.items, move) }
    }

    /// Whether any of it was there, so that the copy has got further.
    private func hasFoundSought(_ move: Moving) throws -> Bool {
        let (rows, before) = (try read { try SyncRepository.moveItems(move.sought, in: $0) }, move.found.count)
        for (key, row) in rows where [.taken, .cannotConvert].contains(row.state) { move.found.insert(key) }
        move.sought = []
        return move.found.count > before
    }

    // MARK: - What is left behind

    private func listed(_ row: MoveItem, _ move: Moving) throws -> LeftItem {
        let about = row.about(key: around.key)
        let isCopied = row.copiedTo != nil && (row.kind != BodyItem.Kind.note.rawValue || row.copiedFrom == row.entry)
        return LeftItem(
            key: row.key, entry: row.agreement.entry, reason: row.reason ?? .unreadable, field: row.field, title: about.title, date: about.date,
            noteId: row.noteId, size: row.size, isGone: row.gone, isHeldHere: try !row.gone && isHeldHere(row, move.items),
            hasEarlier: row.hasEarlier, canCopy: row.canCopy, copiedTo: isCopied ? row.copiedTo : nil
        )
    }

    /// Whether this vault has one that a sealed account could take.
    private func isHeldHere(_ row: MoveItem, _ items: SealedItems) throws -> Bool {
        // As this one would be
        guard ![.tooLarge, .refused].contains(row.reason) else { return false }
        return try read { db in
            switch BodyItem.Kind(rawValue: row.kind) {
            case .note?: return try NoteRecord.fetchOne(db, key: row.id).map { (try? items.outgoing($0)) != nil } ?? false
            case .version?: return try NoteVersionRecord.fetchOne(db, key: row.id).map { (try? items.outgoing($0)) != nil } ?? false
            case .search?:
                return try SavedSearchRepository.SavedSearchRecord.fetchOne(db, key: row.id).map { (try? items.outgoing($0)) != nil } ?? false
            case nil:
                let blob = try Data.fetchOne(db, sql: "SELECT data FROM attachments WHERE id = ?", arguments: [row.id])
                return blob.map { (try? SealedFiles.contents(of: $0, key: around.key)) != nil } ?? false
            }
        }
    }

    // MARK: - Once it's committed

    /// The account has the key that this device made. Nothing is given up from here on: the key is tried with the
    /// password, and this device joins with it. Whatever keeps it from that, the account has moved. `isConfirmed`: the
    /// server answered the commit, so the copies from before are deleted too.
    private func finish(_ found: SealedVaultService.Standing, isConfirmed: Bool = false) async throws -> MoveResult {
        // What was left is forgotten as this device joins
        let (record, left) = try read {
            (try Row.fetchOne($0, sql: "SELECT purpose, generation FROM sealed_move"), try SyncRepository.leftBehind(in: $0).count)
        }
        guard let vault = found.vault, let there = vault.key, let record, vault.generation == record["generation"] else {
            throw SealedSyncError.unreadableReply
        }
        let isReplacement = record["purpose"] == PendingKey.Purpose.replace.rawValue
        var mayHoldOldCopies = false
        if isReplacement, !isConfirmed { mayHoldOldCopies = try await !commitAgain(there.wrapped) }
        return .done(join: await joinMoved(), leftBehind: left, mayHoldOldCopies: mayHoldOldCopies)
    }

    /// The same commit once more, for the server to finish deleting. It knows it by its key.
    private func commitAgain(_ wrapped: String) async throws -> Bool {
        guard let move = try read(SyncRepository.storedMove) else { return false }
        let commit = MoveCommit(
            moveId: move.moveId, keyId: move.keyId, wrappedKey: wrapped, keyUpdatedAt: nil, items: 0, blobs: 0, readUpTo: "", leftBehind: .init()
        )
        return (try? await stopper.steady.commitMove(commit)) == move.generation
    }

    private func joinMoved() async -> SealedJoinAnswer {
        let answer = await join(by: .password(options.chosen))
        guard case .wrongPassword(hasOwnKey: true, let isIn) = answer else { return answer }
        // It was this vault's, and has been changed since. What the account has can be under the new one already, and
        // only that says so
        let isOwed = (try? read(SyncRepository.owedPendingKey)) != nil
        if lock != nil, !isOwed, await (try? isVaults(options.chosen)) != true { return .needsPassword(hasOwnKey: true, isIn: isIn) }
        // Typed now, for a commit from before, and it opens neither the account's key nor this vault
        if lock == nil, !hasSentCommit { return answer }
        // Under a password that isn't this vault's. That stays, and this device remembers that they differ
        return await join(by: .ownKey(password: nil))
    }

    /// Stopped, it says so, and whether this device is in the account by then.
    private func join(by means: SealedJoiner.Means) async -> SealedJoinAnswer {
        let answer = await stopper.running { [around] in await around.join(means) }
        guard let answer else {
            return .stopped(.sync(stopper.isLocked ? .locked : .cancelled), isIn: (try? read(SyncRepository.isJoined)) == true, sync: nil)
        }
        if stopper.isLocked, case .stopped(.sync(.cancelled), let isIn, let sync) = answer {
            return .stopped(.sync(.locked), isIn: isIn, sync: sync)
        }
        return answer
    }

    // MARK: - Giving up

    /// End a move and delete its copy. Stopped, it forgets nothing here.
    func giveUp(_ moveId: String) async -> GiveUpResult {
        do {
            try startRun()
            // A commit can have been sent, and its reply lost
            if try await readAccount().situation == .committed { return .committed }
            if try await end(moveId) == .lost, try await readAccount().situation == .committed { return .committed }
            if let record = try read(SyncRepository.storedMove), record.moveId.hasSameBytes(as: moveId) { try discard(record) }
            return .gaveUp
        } catch {
            let stop = stop(for: error)
            if case .sync(.cancelled) = stop, stopper.isLocked { return .stopped(.sync(.locked)) }
            return .stopped(stop)
        }
    }
}
