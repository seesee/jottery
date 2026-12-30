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
    /// Told of each transaction. If it throws, the sync ends there, as if the app had.
    var passes: @Sendable (Moment) throws -> Void = { _ in }
    /// Save what is typed and not yet saved, so that it counts when the rules decide.
    var saveUnsavedText: @Sendable () async -> Void = {}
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
    /// Files that the server lacks, though items that it has name them.
    var missingFiles: Set<String> = []
    /// What was taken by an answer that had no room for every file that is missing.
    var toAskAgain: [SealedPushQueue.Sent] = []

    /// What `hasStored` hasn't been told of.
    var untold = SyncChanges()
    var hasUntoldConflicts = false

    var key: SymmetricKey { items.key }
    var keys: SyncKeys { items.keys }

    /// Starts from the joining that is stored now, and asks the server nothing yet.
    init(
        db: DatabaseManager, key: SymmetricKey, endpoint: String, apiKey: String,
        surroundings: SealedSurroundings, absentFiles: AbsentFiles
    ) throws {
        guard let (joining, syncKey) = try db.dbPool.read({ db in
            try SyncRepository.joining(in: db).flatMap { joining in
                try SyncRepository.syncKey(key: key, in: db).map { (joining, $0) }
            }
        }) else { throw SealedSyncStop.left }
        store = SealedStore(
            db: db, joining: joining, surroundings: surroundings, isStopped: OSAllocatedUnfairLock(initialState: false)
        )
        items = SealedItems(key: key, keys: try SyncKeys(syncKey: syncKey))
        client = SealedClient(
            endpoint: endpoint, apiKey: apiKey, generation: joining.generation, keys: items.keys,
            configuration: surroundings.configuration
        )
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
        // Told however it ended, but not of another account
        if outcome.stop != .left {
            let records = SyncRepository(db: store.db)
            outcome.unverified = (try? records.unverifiedItems()) ?? []
            outcome.heldBack = (try? records.heldBackItems()) ?? []
        }
        return outcome
    }

    private func rounds(pullsAll: Bool) async throws {
        try await checkVault()
        if pullsAll { try store.write(SyncRepository.beginFullPull) }

        for _ in 1...Self.maxRounds {
            hasMoreToPush = false
            // An account that is full can still be pulled
            var isFull = try await !hasRoom { try await self.push() }
            await tell()
            try await pull()
            try await fetchFiles()
            await tell()
            if !isFull { isFull = try await !hasRoom { try await self.sendMissingFiles() } }
            if isFull { outcome.stop = .overQuota }
            if isFull || !hasMoreToPush { return }
        }
    }

    private func hasRoom(_ send: () async throws -> Void) async throws -> Bool {
        do {
            try await send()
            return true
        } catch SealedSyncError.storageQuotaExceeded {
            return false
        }
    }

    /// Go on only if the account is the one that this device has joined. A server that is behind
    /// this device comes first: whatever else it says is from before what is known here.
    private func checkVault() async throws {
        let vault = try await client.vault()
        if vault.generation < store.joining.generation { throw SealedSyncStop.lowerGeneration }
        switch vault.state {
        case .legacy: throw SealedSyncStop.needsUpgrade
        case .empty: throw SealedSyncStop.serverEmpty
        case .ready: break
        }
        guard vault.generation == store.joining.generation, vault.key?.id == store.joining.keyId else {
            throw SealedSyncStop.needsKey
        }
    }

    private func end(for error: any Error) async {
        var stop = SealedSyncStop(error)
        if stop == .moving {
            // Which vault it is now can be something that doesn't pass
            do { try await checkVault() } catch { stop = SealedSyncStop(error) }
        }
        if stop == .cancelled, store.isStopped.withLock({ $0 }) { stop = .locked }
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
        // As a whole, as many notes that go at once are one thing to ask about
        changes.removedByServerIds = outcome.changes.removedByServerIds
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
