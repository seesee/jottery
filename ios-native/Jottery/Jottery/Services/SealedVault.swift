import CryptoKit
import Foundation
import GRDB

/// The key of a sealed account and what the account is to this device (docs/sync-protocol.md, "The
/// account's state and generation" and "The wrapped key"). Joining, a move and the interface build on it.
///
/// It's for one connection to one account, joined or not. Whatever an answer says is only stored while
/// this device is still connected to that. A password is only wrapped with, here and now: none is kept.
struct SealedVaultService: Sendable {
    /// What `GET /vault` came to. `vault` is nil for a server without version 2.
    struct Standing: Sendable {
        let situation: SealedJoinRules.Situation
        let vault: SealedVault?
    }

    let db: DatabaseManager
    /// The vault's own, which everything here is encrypted with.
    let key: SymmetricKey
    let client: SealedClient
    private let connection: Int

    init(db: DatabaseManager, key: SymmetricKey, client: SealedClient) {
        (self.db, self.key, self.client) = (db, key, client)
        connection = db.syncTurns.connection
    }

    private func read<Value>(_ work: (Database) throws -> Value) throws -> Value {
        try db.dbPool.read { try checked($0, work) }
    }

    private func write<Value>(_ work: (Database) throws -> Value) throws -> Value {
        try db.dbPool.write { try checked($0, work) }
    }

    private func checked<Value>(_ database: Database, _ work: (Database) throws -> Value) throws -> Value {
        // Leaving and starting afresh are writes too
        guard db.syncTurns.connection == connection else { throw SealedSyncStop.left }
        return try work(database)
    }

    // MARK: - The situation

    /// Ask the server where the account stands, and remember the highest generation and when its key was
    /// written. Throws a `SealedSyncError` if it can't say, or `SealedSyncStop.left`.
    func readSituation() async throws -> Standing {
        let vault: SealedVault?
        do { vault = try await client.vault() } catch SealedSyncError.oldServer { vault = nil }
        return Standing(situation: try situation(of: vault), vault: vault)
    }

    private func situation(of vault: SealedVault?) throws -> SealedJoinRules.Situation {
        let (situation, isNews) = try read {
            (try SyncRepository.situation(of: vault, in: $0), try vault.map { [db = $0] in try SyncRepository.isNews($0, in: db) } ?? false)
        }
        if isNews, let vault { try write { try SyncRepository.remember(vault, in: $0) } }
        return situation
    }

    // MARK: - Wrapping

    /// Open the wrapped key of an account's vault. Throws `SealedDataError.wrongPassword`, or
    /// `unsupportedKey` for one that isn't as this format has it. Whether the key is the one that the vault
    /// names, `SyncRepository.join` checks.
    static func unwrapSyncKey(_ wrapped: String, password: String, userId: String, generation: Int) async throws -> Data {
        try await Task.detached(priority: .userInitiated) {
            try WrappedSyncKey.unwrap(wrapped, password: password, userId: userId, generation: generation)
        }.value
    }

    /// The account's present key under a new password, for the transaction that stores the vault's new lock.
    /// `key` is the vault's of now.
    static func rewrapped(db: DatabaseManager, key: SymmetricKey, password: String) async throws -> SyncKeyRewrapped {
        guard let (joining, syncKey, userId) = try joined(db, key) else { return .notJoined }
        guard let syncKey, let userId else { throw AppStateError.passwordNotChanged }
        return SyncKeyRewrapped(
            joining: joining, wrapped: try await wrap(syncKey, password: password, userId: userId, generation: joining.generation)
        )
    }

    private static func joined(_ db: DatabaseManager, _ key: SymmetricKey) throws -> (SealedJoining, syncKey: Data?, userId: String?)? {
        try db.dbPool.read { db in
            try SyncRepository.joining(in: db).map { joining in
                (joining, try SyncRepository.syncKey(key: key, in: db), try SyncRepository.userId(in: db))
            }
        }
    }

    private static func wrap(_ syncKey: Data, password: String, userId: String, generation: Int) async throws -> String {
        try await Task.detached(priority: .userInitiated) {
            try WrappedSyncKey.wrap(syncKey, password: password, userId: userId, generation: generation)
        }.value
    }

    // MARK: - The first key

    enum FirstKey: Sendable {
        /// The account has the pending key: the situation is now `committed`, and what follows is to join.
        case stored
        /// The account isn't empty, or no more. Nothing of this device's is in it.
        case notEmpty(Standing)
    }

    /// Give an empty account its first key: a new one, or that of an earlier try whose answer was lost. It's
    /// stored as pending before it's sent. For anything but a `newAccount`, the user has to have been asked:
    /// this device has synced the account, or has seen it at a higher generation. Throws a `SealedSyncError` if it may not have arrived. The key
    /// then goes on waiting, and calling this again carries on.
    func putFirstKey(password: String) async throws -> FirstKey {
        let standing = try await readSituation()
        if standing.situation == .committed { return .stored }
        guard let vault = standing.vault, vault.state == .empty else { return .notEmpty(standing) }
        guard vault.sealedSync else { throw SealedSyncError.sealedSyncOff }

        let (userId, highest, earlier) = try read { db in
            let userId = try SyncRepository.userId(in: db)
            return (userId, try userId.map { try SyncRepository.seenGeneration(userId: $0, in: db) } ?? 0,
                    try SyncRepository.pendingKey(key: key, in: db))
        }
        guard let userId else { throw EnvelopeError.notInitialised }
        let generation = Self.firstGeneration(emptyAt: vault.generation, highest: highest)
        // A key that was for a move is of no use to an account that has nothing
        let syncKey = earlier.flatMap { $0.purpose == .first ? $0.syncKey : nil } ?? WrappedSyncKey.generate()
        let pending = PendingKey(purpose: .first, syncKey: syncKey, keyId: try SyncKeys(syncKey: syncKey).keyId, generation: generation)
        let wrapped = try await Self.wrap(syncKey, password: password, userId: userId, generation: generation)
        try write { try SyncRepository.savePendingKey(pending, key: key, in: $0) }

        do {
            _ = try await client.putKey(wrapped, keyId: pending.keyId, generation: generation, over: .first)
        } catch let error as SealedSyncError {
            // Another device was quicker, or an earlier try had arrived. Or nobody knows
            guard [.vaultChanged, .keyChanged].contains(error) || error.mayHaveTakenEffect,
                  let now = try? await readSituation() else { throw error }
            if now.situation == .committed { return .stored }
            guard now.vault?.state != .empty else { throw error }
            try write { db in
                guard try SyncRepository.pendingKey(key: key, in: db) == pending else { return }
                try SyncRepository.discardPendingKey(in: db)
            }
            return .notEmpty(now)
        }
        try write { try SyncRepository.hasSeen(generation, in: $0) }
        return .stored
    }

    /// Above anything that this device has seen, so that no device takes the server for one that was put
    /// back. Else the account's own, or 1.
    static func firstGeneration(emptyAt generation: Int, highest: Int) -> Int {
        highest > generation ? highest + 1 : max(generation, 1)
    }

    // MARK: - The key under another password

    enum KeySending: Equatable, Sendable {
        case nothingOwed
        case sent
        /// Another device has wrapped the key meanwhile. The server keeps that, and with it the password of
        /// then: this device's own isn't the one for a new device.
        case passwordChangedElsewhere
        /// The account has another key by now, so this one is of no use.
        case vaultChanged
    }

    /// Wrap the account's key anew, over the one that `condition` says, and send it. For a server whose
    /// wrapped key doesn't open with the password of this vault, once the user has confirmed that it should.
    /// A change of the password does the same in the transaction that changes it (`SyncRepository.owe`).
    func rewrapSyncKey(password: String, over condition: SealedClient.KeyCondition) async throws -> KeySending {
        let over: String? = if case .written(let time) = condition { time } else { nil }
        let rewrapped = try await Self.rewrapped(db: db, key: key, password: password)
        guard let wrapped = rewrapped.wrapped else { throw SealedSyncStop.left }
        try write { db in
            guard try SyncRepository.joining(in: db) == rewrapped.joining else { throw SealedSyncStop.left }
            try SyncRepository.setOwed(OwedKey(wrapped: wrapped, over: over, earlier: []), in: db)
        }
        return try await sendOwedKey()
    }

    /// Send the wrapped key that a change of the password left waiting, if there is one. Needs no password.
    /// Throws if it couldn't be sent, and it then goes on waiting.
    func sendOwedKey() async throws -> KeySending {
        guard try read(SyncRepository.owedKey) != nil else { return .nothingOwed }
        let account = try read(SyncRepository.userId) ?? ""
        // Of two, the newer has to be the last to arrive
        return try await db.syncTurns.sendInLine(of: account) { try await send() }
    }

    private func send() async throws -> KeySending {
        // Again only if the server turns out to have one that was owed before this one
        for _ in 1...3 {
            let found = try read { db in
                try SyncRepository.joining(in: db).flatMap { joining in try SyncRepository.owedKey(in: db).map { (joining, $0) } }
            }
            guard let (joining, owed) = found else { return .nothingOwed }
            do {
                let time = try await client.putKey(
                    owed.wrapped, keyId: joining.keyId, generation: joining.generation,
                    over: owed.over.map { .written(at: $0) } ?? .any
                )
                try settle(owed, of: joining, writtenAt: time)
                return .sent
            } catch SealedSyncError.keyChanged, SealedSyncError.vaultChanged {
                let standing = try await readSituation()
                // Nothing that is said by a server from before counts, and it may be put right
                if standing.situation == .lowerGeneration { throw SealedSyncStop.lowerGeneration }
                guard standing.situation == .current, let there = standing.vault?.key else {
                    try settle(owed, of: joining, writtenAt: nil)
                    return .vaultChanged
                }
                if owed.isSame(as: there.wrapped) {
                    try settle(owed, of: joining, writtenAt: there.updatedAt)
                    return .sent
                }
                guard owed.isEarlier(there.wrapped), owed.over != there.updatedAt else {
                    try settle(owed, of: joining, writtenAt: nil)
                    return .passwordChangedElsewhere
                }
                try change(owed, of: joining) {
                    try SyncRepository.setOwed(OwedKey(wrapped: owed.wrapped, over: there.updatedAt, earlier: owed.earlier), in: $0)
                }
            }
        }
        throw SealedSyncError.keyChanged
    }

    /// The server is owed `owed` no more. A later one still waits. Both in one step: with the time of before,
    /// the next change of the password would take this device's own key for another's.
    private func settle(_ owed: OwedKey, of joining: SealedJoining, writtenAt time: String?) throws {
        try write { db in
            guard try SyncRepository.joining(in: db) == joining else { return }
            if let time { try db.execute(sql: "UPDATE sealed_sync SET key_updated_at = ?", arguments: [time]) }
            guard try SyncRepository.owedKey(in: db)?.isSame(as: owed.wrapped) == true else { return }
            try SyncRepository.setOwed(nil, in: db)
        }
    }

    private func change(_ owed: OwedKey, of joining: SealedJoining, _ work: (Database) throws -> Void) throws {
        try write { db in
            guard try SyncRepository.joining(in: db) == joining, try SyncRepository.owedKey(in: db)?.isSame(as: owed.wrapped) == true
            else { return }
            try work(db)
        }
    }
}
