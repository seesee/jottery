import CryptoKit
import Foundation
import GRDB
import os

/// What a sync of a sealed account takes from around it. Only tests give any of it but the
/// last two.
struct SealedSurroundings: Sendable {
    enum Moment: Sendable { case beforeStoring, afterStoring }

    var configuration = SealedClient.defaultConfiguration
    var now: @Sendable () -> Date = { Date() }
    /// Let some seconds pass, or less if the task is cancelled. Time counts on while the app is suspended.
    var wait: @Sendable (TimeInterval) async -> Void = { try? await Task.sleep(for: .seconds($0), clock: .continuous) }
    /// Told of each transaction. If it throws, the sync ends there, as if the app had.
    var passes: @Sendable (Moment) throws -> Void = { _ in }
    /// Save what is typed and not yet saved, so that it counts when the rules decide.
    var saveUnsavedText: @Sendable () async -> Void = {}
    /// Told of each page that a pull has stored: how much is in it, and how much is still to come.
    var hasPulled: @Sendable (_ items: Int, _ remaining: Int) -> Void = { _, _ in }
    /// Told what has been stored since the last time.
    var hasStored: @Sendable (SyncChanges, _ hasNewConflicts: Bool) async -> Void = { _, _ in }
}

/// The one way in which a sync reads or stores anything: in one transaction, which first makes
/// sure that this device is still in the account that the sync is of.
struct SealedStore: Sendable {
    let db: DatabaseManager
    let joining: SealedJoining
    let surroundings: SealedSurroundings
    /// Whether the app has locked, or let this service go.
    let isStopped: OSAllocatedUnfairLock<Bool>

    func read<Value>(_ work: (Database) throws -> Value) throws -> Value {
        try db.dbPool.read { try checked($0, work) }
    }

    func write<Value>(_ work: (Database) throws -> Value) throws -> Value {
        try surroundings.passes(.beforeStoring)
        let value = try db.dbPool.write { try checked($0, work) }
        try surroundings.passes(.afterStoring)
        return value
    }

    private func checked<Value>(_ db: Database, _ work: (Database) throws -> Value) throws -> Value {
        guard !isStopped.withLock({ $0 }) else { throw SealedSyncStop.locked }
        guard try SyncRepository.joining(in: db) == joining else { throw SealedSyncStop.left }
        return try work(db)
    }

    var now: String { surroundings.now().iso8601 }
}

/// One sync of a device that has joined a sealed account (docs/sync-protocol.md, "Version 2").
/// `SyncService` runs it in place of version 1's, which such a device never runs.
///
/// It's up to three rounds of push, pull and files. Between any two requests or transactions the
/// user may change anything, lock the app or leave the account, and the app may be closed. So
/// it takes nothing for true that it has read before: each transaction reads again what it goes
/// by. The next sync goes on from what is stored.
actor SealedSync {
    static let maxRounds = 3

    let store: SealedStore
    let items: SealedItems
    let client: SealedClient
    let account: SealedVaultService
    /// Files that the server didn't have, by id.
    let absentFiles: AbsentFiles

    var outcome = SealedSyncOutcome()
    /// Whether something is to go up in another round.
    var hasMoreToPush = false
    /// Items not to be pushed again in this sync, as it could only end the same way.
    var givenUp: Set<ItemKey> = []
    /// Items that the server called bad, by themselves. They are only to blame if it takes something.
    var accused: [HeldBackItem] = []
    var hasServerTakenAny = false
    /// Whether a part of this push ended early, as the server had called several items bad and taken none.
    var hasStepsLeft = false
    /// What kept a part of this sync from being done, while the rest went on.
    var setback: SealedSyncStop?
    /// Files that the server lacks, though items that it has name them.
    var missingFiles: Set<String> = []
    /// Files that this sync has sent, or tried to. Once is enough.
    var triedFiles: Set<String> = []
    /// Those that the server has taken.
    var sentFiles: Set<String> = []
    var failedFetches: Set<String> = []
    /// Whether the server asked to be left alone when a file was sent or fetched.
    var isBusy = false
    /// Whether a file didn't fit into the account. It's then asked to take no other.
    var isFullForFiles = false
    /// Files whose upload was lost, until another request gets through: only then was it the file.
    var lostUploads: Set<String> = []
    /// What was taken by an answer that had no room for every file that is missing.
    var toAskAgain: [SealedPushQueue.Sent] = []
    /// Notes that the server seems to lack, as it passed over a version, with their tokens.
    var doubtedNotes: [String: String] = [:]
    /// Those that it has been asked about, with the tokens that they have since. Once is enough.
    var askedNotes: [String: String] = [:]

    /// What `hasStored` hasn't been told of.
    var untold = SyncChanges()
    var hasUntoldConflicts = false
    /// Notes that were removed, as long as that was too few to ask about.
    var fewRemoved: Set<String> = []

    var key: SymmetricKey { items.key }
    var keys: SyncKeys { items.keys }

    /// Starts from the joining that is stored now, and asks the server nothing yet.
    init(
        db: DatabaseManager, key: SymmetricKey, endpoint: String, apiKey: String,
        surroundings: SealedSurroundings, absentFiles: AbsentFiles
    ) throws {
        let (joining, keys) = try SyncRepository(db: db).joinedAccount(key: key)
        store = SealedStore(
            db: db, joining: joining, surroundings: surroundings, isStopped: OSAllocatedUnfairLock(initialState: false)
        )
        items = SealedItems(key: key, keys: keys)
        client = SealedClient(
            endpoint: endpoint, apiKey: apiKey, generation: joining.generation, keys: items.keys,
            configuration: surroundings.configuration
        )
        account = SealedVaultService(db: db, key: key, client: client)
        self.absentFiles = absentFiles
    }

    /// End now, wherever it is, and store nothing more.
    nonisolated func stop() {
        store.isStopped.withLock { $0 = true }
        client.stop()
    }

    // MARK: - From beginning to end

    /// Never throws: however it ends, the outcome says what is stored.
    func run(pullsAll: Bool = false) async -> SealedSyncOutcome {
        do {
            try await rounds(pullsAll: pullsAll)
        } catch {
            await end(for: error)
        }
        await tell()
        if outcome.error == nil { outcome.stop = isFullForFiles ? .overQuota : setback }
        try? store.write(SyncRepository.dropSettledRecords)
        // Told however it ended, but not of another account
        if outcome.stop != .left {
            let records = SyncRepository(db: store.db)
            outcome.unverified = (try? records.unverifiedItems()) ?? []
            outcome.unrecorded += (try? records.sealedState())??.unrecorded ?? 0
            outcome.heldBack = (try? records.heldBackItems()) ?? []
            // It may be to blame or not, so it isn't stored, but the user is to know
            if accused.count == 1, !hasServerTakenAny { outcome.heldBack += accused }
        }
        return outcome
    }

    private func rounds(pullsAll: Bool) async throws {
        try await checkVault()
        try await sendOwedKey()
        if pullsAll { try store.write(SyncRepository.beginFullPull) }
        // Nothing goes up before what is here from before is held against all that the account has
        if try store.read(SyncRepository.isComparing) {
            try await pull()
            outcome.hasPulled = true
        }

        for _ in 1...Self.maxRounds {
            hasMoreToPush = false
            var isWhole = try await sending { try await self.push() }
            await tell()
            try await pull()
            outcome.hasPulled = true
            try removeUnnamedFiles()
            try await askForDoubted()
            try await fetchFiles()
            await tell()
            if outcome.stop != .overQuota { isWhole = try await sending { try await self.sendMissingFiles() } && isWhole }
            if !isWhole || !hasMoreToPush { return }
        }
    }

    /// What this device can't send doesn't keep it from getting what others have: the account is
    /// full, or the server fails for something that is in the push. Returns whether all was sent.
    private func sending(_ send: () async throws -> Void) async throws -> Bool {
        do {
            try await send()
            return true
        } catch {
            guard let stop = SealedSyncStop(error) else { throw error }
            if stop == .overQuota {
                outcome.stop = stop
            } else if case .busy = stop, isBusy {
                // Twice is enough
                throw error
            } else if stop.isPassing {
                setBack(by: stop)
            } else {
                throw error
            }
            return false
        }
    }

    /// The first one is told, unless something else ends the sync.
    func setBack(by stop: SealedSyncStop) {
        setback = setback ?? stop
        noteWait(stop)
    }

    private func noteWait(_ stop: SealedSyncStop?) {
        guard let wait = stop?.requestedWait else { return }
        outcome.requestedWait = max(wait, outcome.requestedWait ?? 0)
    }

    /// The line is there, so an upload that was lost before this may have been the file's fault.
    func requestGotThrough() throws {
        guard !lostUploads.isEmpty else { return }
        for id in lostUploads {
            let times = try store.write { try SyncRepository.countLostUpload(id: id, in: $0) }
            if times >= Self.maxLostUploads { try hold(id, HeldBackItem.connectionLost) }
        }
        lostUploads = []
    }

    /// For what the server has, in `db`'s transaction. `isAnswer`: to a push that was refused for it.
    func arrivals(in db: Database, isAnswer: Bool = false) -> SealedArrivals {
        var arrivals = SealedArrivals(items: items, joining: store.joining, now: store.now, db: db, isAnswer: isAnswer)
        arrivals.sentFiles = sentFiles
        return arrivals
    }

    /// Go on only if the account is the one that this device has joined. A server that is behind
    /// this device comes first: whatever else it says is from before what is known here.
    private func checkVault() async throws {
        switch try await account.readSituation().situation {
        case .current: return
        case .oldServer: throw SealedSyncStop.oldServer
        case .lowerGeneration: throw SealedSyncStop.lowerGeneration
        case .needsUpgrade: throw SealedSyncStop.needsUpgrade
        case .serverEmpty, .newAccount: throw SealedSyncStop.serverEmpty
        // The key that a move of this device made. Until this has joined with it, new devices need the password
        // that the server has it under
        case .committed:
            if let sent = try? await account.sendPendingKey(), sent != .nothingOwed { outcome.keySending = sent }
            throw SealedSyncStop.needsKey
        case .needsKey: throw SealedSyncStop.needsKey
        }
    }

    /// The key that a change of the notes password left waiting. The sync doesn't need it, so what passes
    /// doesn't end it.
    private func sendOwedKey() async throws {
        do {
            outcome.keySending = try await account.sendOwedKey()
        } catch {
            guard let stop = SealedSyncStop(error), stop.isPassing else { throw error }
            setBack(by: stop)
        }
        if outcome.keySending == .vaultChanged { try await checkVault() }
    }

    private func end(for error: any Error) async {
        var stop = SealedSyncStop(error)
        if stop == .moving {
            // Which vault it is now can be something that doesn't pass
            do { try await checkVault() } catch { stop = SealedSyncStop(error) }
        }
        if stop == .cancelled, store.isStopped.withLock({ $0 }) { stop = .locked }
        noteWait(stop)
        // What passes can wait, but about a full account the user can do something
        if let ending = stop, ending.isPassing || ending == .offline, isFullForFiles || outcome.stop == .overQuota { stop = .overQuota }
        outcome.stop = stop
        if stop == nil {
            outcome.failure = error
            Log.debug("[Sync] a sealed sync failed: \(type(of: error))")
        }
    }

    /// Hand over what has been stored since the last time, so that the list and the open note
    /// show it.
    func tell() async {
        guard !untold.isEmpty || hasUntoldConflicts else { return }
        outcome.changes.merge(untold)
        var changes = untold
        // Many notes that go at once are one thing to ask about, but each only once: the user may
        // have answered before the next page
        changes.removedSoFar = outcome.changes.removedByServerIds.count
        fewRemoved.formUnion(changes.removedByServerIds)
        changes.removedByServerIds = fewRemoved
        if changes.removesManyNotes { fewRemoved = [] }
        let hasNewConflicts = hasUntoldConflicts
        (untold, hasUntoldConflicts) = (SyncChanges(), false)
        await store.surroundings.hasStored(changes, hasNewConflicts)
    }
}

/// Files that a server didn't have when they were asked for. One is asked for again once an item
/// that names it is pulled again, which is how the server says that a file has arrived, and
/// after the next unlock.
final class AbsentFiles: Sendable {
    private let ids = OSAllocatedUnfairLock(initialState: (joining: SealedJoining?.none, ids: Set<String>()))
    /// Files that couldn't be fetched for now. They come last the next time, so that no other
    /// waits behind them for ever.
    let failed = OSAllocatedUnfairLock(initialState: Set<String>())

    func insert(_ id: String, in joining: SealedJoining) {
        ids.withLock { state in
            if state.joining != joining { state = (joining, []) }
            state.ids.insert(id)
        }
    }

    func remove(_ id: String) { ids.withLock { _ = $0.ids.remove(id) } }

    func contains(_ id: String, in joining: SealedJoining) -> Bool {
        ids.withLock { $0.joining == joining && $0.ids.contains(id) }
    }
}
