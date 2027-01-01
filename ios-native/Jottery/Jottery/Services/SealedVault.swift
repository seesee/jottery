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

    /// Ask the server where the account stands, and remember that it has been sealed and when its key was
    /// written. Throws a `SealedSyncError` if it can't say, or `SealedSyncStop.left`.
    func readSituation() async throws -> Standing {
        let known = try read(SyncRepository.keyUpdatedAt)
        let vault: SealedVault?
        do { vault = try await client.vault() } catch SealedSyncError.oldServer { vault = nil }
        return Standing(situation: try situation(of: vault, knowing: known), vault: vault)
    }

    private func situation(of vault: SealedVault?, knowing known: String?) throws -> SealedJoinRules.Situation {
        let (situation, isNews) = try read {
            (try SyncRepository.situation(of: vault, in: $0), try vault.map { [db = $0] in try SyncRepository.isNews($0, in: db) } ?? false)
        }
        if isNews, let vault { try write { try SyncRepository.remember(vault, knowing: known, in: $0) } }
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

    /// The same for the key of `vault`, whose generation then counts as seen. Throws `unsupportedKey` as well
    /// if it isn't the key that the vault names.
    func openSyncKey(of vault: SealedVault, password: String) async throws -> Data {
        guard let there = vault.key, let userId = try read(SyncRepository.userId) else { throw SealedDataError.unsupportedKey }
        let syncKey = try await Self.unwrapSyncKey(
            there.wrapped, password: password, userId: userId, generation: vault.generation
        )
        guard try SyncKeys(syncKey: syncKey).keyId == there.id else { throw SealedDataError.unsupportedKey }
        try write { try SyncRepository.hasSeen(vault.generation, in: $0) }
        return syncKey
    }

    /// Whether `wrapped` is `syncKey` under this password.
    private static func opens(_ wrapped: String, to syncKey: Data, password: String, userId: String, generation: Int) async -> Bool {
        (try? await unwrapSyncKey(wrapped, password: password, userId: userId, generation: generation)) == syncKey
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
        /// The account has the pending key, and it opens with the password. The situation is now `committed`,
        /// and what follows is to join, with this time.
        case stored(keyUpdatedAt: String)
        /// The account has the pending key, but another device has joined it and changed the password since.
        /// That one is needed: `openSyncKey` with it, and then join.
        case needsPassword(Standing)
        /// The account isn't empty, or no more. Nothing of this device's is in it.
        case notEmpty(Standing)
    }

    /// Give an empty account its first key: a new one, or that of an earlier try whose answer was lost. It's
    /// stored as pending before it's sent. For anything but a `newAccount`, the user has to have been asked:
    /// this device has synced the account, or has seen it at a higher generation. Throws a `SealedSyncError`
    /// if it may not have arrived. The key then goes on waiting, and calling this again carries on.
    func putFirstKey(password: String) async throws -> FirstKey {
        let standing = try await readSituation()
        guard standing.situation != .committed else { return try await confirmPendingKey(standing, password: password) }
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
        let kept = earlier?.purpose == .first ? earlier : nil
        let syncKey = kept?.syncKey ?? WrappedSyncKey.generate()
        let wrapped = try await Self.wrap(syncKey, password: password, userId: userId, generation: generation)
        let pending = PendingKey(
            purpose: .first, syncKey: syncKey, keyId: try SyncKeys(syncKey: syncKey).keyId, generation: generation,
            made: (kept?.made ?? MadeKeys()).adding(wrapped)
        )
        try write { try SyncRepository.savePendingKey(pending, key: key, in: $0) }

        do {
            let time = try await client.putKey(wrapped, keyId: pending.keyId, generation: generation, over: .first)
            try write { try SyncRepository.hasSeen(generation, in: $0) }
            return .stored(keyUpdatedAt: time)
        } catch let error as SealedSyncError {
            // Another device was quicker, or an earlier try had arrived. Or nobody knows
            guard [.vaultChanged, .keyChanged].contains(error) || error.mayHaveTakenEffect,
                  let now = try? await readSituation() else { throw error }
            if now.situation == .committed { return try await confirmPendingKey(now, password: password) }
            guard now.vault?.state != .empty else { throw error }
            try write { db in
                guard try SyncRepository.pendingKey(key: key, in: db) == pending else { return }
                try SyncRepository.discardPendingKey(in: db)
            }
            return .notEmpty(now)
        }
    }

    /// The account has this device's pending key, or had when `standing` was read: its first one, or that of
    /// a move. The password may have been changed since that was sent, so the key is tried with the one of
    /// now. If it doesn't open, and the server has it as this device sent it, it's sent again under this
    /// password. Throws if it can't be said that it opens.
    func confirmPendingKey(_ standing: Standing, password: String) async throws -> FirstKey {
        var (standing, refusal) = (standing, SealedSyncError.keyChanged)
        for _ in 1...3 {
            let (pending, userId) = try read { (try SyncRepository.pendingKey(key: key, in: $0), try SyncRepository.userId(in: $0)) }
            guard standing.situation == .committed, let there = standing.vault?.key, let pending, let userId else {
                return .notEmpty(standing)
            }
            var time = there.updatedAt
            if await !Self.opens(
                there.wrapped, to: pending.syncKey, password: password, userId: userId, generation: pending.generation
            ) {
                guard pending.made.contains(there.wrapped) else { return .needsPassword(standing) }
                let wrapped = try await Self.wrap(
                    pending.syncKey, password: password, userId: userId, generation: pending.generation
                )
                try write { try SyncRepository.willSend(wrapped, ofPending: pending, in: $0) }
                do {
                    time = try await client.putKey(
                        wrapped, keyId: pending.keyId, generation: pending.generation, over: .written(at: there.updatedAt)
                    )
                } catch let error as SealedSyncError where [.keyChanged, .vaultChanged].contains(error) {
                    (standing, refusal) = (try await readSituation(), error)
                    continue
                }
            }
            // The one that it was made with, whatever the reply names
            try write { try SyncRepository.hasSeen(pending.generation, in: $0) }
            return .stored(keyUpdatedAt: time)
        }
        throw refusal
    }

    /// Above anything that this device has seen, so that no device takes the server for one that was put
    /// back. Else the account's own, or 1.
    static func firstGeneration(emptyAt generation: Int, highest: Int) -> Int {
        highest > generation ? highest + 1 : max(generation, 1)
    }

    // MARK: - The key under another password

    enum KeySending: Equatable, Sendable {
        case nothingOwed
        /// The server has the key under the password of now.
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
            try SyncRepository.owe(OwedKey(wrapped: wrapped, over: over), in: db)
        }
        return try await sendOwedKey(password: password)
    }

    /// Send the wrapped key that a change of the password left waiting, if there is one. Throws if it couldn't
    /// be sent, and it then goes on waiting. It needs no password. With the one that it's wrapped with, if
    /// that is at hand, a key that another device wrote under the very same one is told from any other.
    func sendOwedKey(password: String? = nil) async throws -> KeySending {
        guard try read(SyncRepository.owedKey) != nil else { return .nothingOwed }
        let account = try read(SyncRepository.userId) ?? ""
        // Of two, the newer has to be the last to arrive
        return try await db.syncTurns.sendInLine(of: account) { try await send(password: password) }
    }

    private func send(password: String?) async throws -> KeySending {
        // Again if the server has one that this device sent before, or had no reason to refuse it
        for _ in 1...Self.tries {
            let found = try read { db in
                try SyncRepository.joining(in: db).flatMap { joining in
                    try SyncRepository.owedKey(in: db).map { (joining, $0, try SyncRepository.keyUpdatedAt(in: db)) }
                }
            }
            guard let (joining, owed, known) = found else { return .nothingOwed }
            do {
                let time = try await client.putKey(
                    owed.wrapped, keyId: joining.keyId, generation: joining.generation,
                    over: owed.over.map { .written(at: $0) } ?? .any
                )
                try settle(owed, of: joining, writtenAt: time, knowing: known)
                return .sent
            } catch let error as SealedSyncError where [.keyChanged, .vaultChanged].contains(error) {
                let standing = try await readSituation()
                let there: SealedVault.Key
                switch standing.situation {
                case .current:
                    guard let key = standing.vault?.key else { throw SealedSyncError.unreadableReply }
                    there = key
                // No joining follows there, and the server may be put right
                case .lowerGeneration: throw SealedSyncStop.lowerGeneration
                case .oldServer: throw SealedSyncStop.oldServer
                case .committed, .needsKey, .needsUpgrade, .serverEmpty, .newAccount:
                    guard try settle(owed, of: joining) else { continue }
                    return .vaultChanged
                }
                if owed.isSame(as: there.wrapped) {
                    guard try settle(owed, of: joining) else { continue }
                    return .sent
                }
                // Nobody has written it since
                if owed.over == nil || owed.over == there.updatedAt { continue }
                if try read(SyncRepository.madeKeys).contains(there.wrapped) {
                    try change(owed, of: joining) {
                        try SyncRepository.owe(OwedKey(wrapped: owed.wrapped, over: there.updatedAt), in: $0)
                    }
                    continue
                }
                let isInStep = if let password { try await open(there.wrapped, owed.wrapped, of: joining, password: password) } else { false }
                guard try settle(owed, of: joining) else { continue }
                return isInStep ? .sent : .passwordChangedElsewhere
            }
        }
        // It makes no sense, and isn't for the notes to wait for
        throw SealedSyncError.unexpected(status: 409)
    }

    /// How often a server is asked at a time that only ever refuses.
    static let tries = 5

    /// Whether both are this account's key under this password. What is owed can be of a later one.
    private func open(_ there: String, _ owed: String, of joining: SealedJoining, password: String) async throws -> Bool {
        let (syncKey, userId) = try read { (try SyncRepository.syncKey(key: key, in: $0), try SyncRepository.userId(in: $0)) }
        guard let syncKey, let userId else { return false }
        for wrapped in [there, owed] {
            guard await Self.opens(
                wrapped, to: syncKey, password: password, userId: userId, generation: joining.generation
            ) else { return false }
        }
        return true
    }

    /// The server is owed `owed` no more, and a later one still waits. All in one step: with the time of
    /// before, the next change of the password would take this device's own key for another's. `known` is the
    /// time that was stored when it was sent. Returns whether it was still owed: if the password has been
    /// changed again since, what became of this key is nothing to report.
    @discardableResult
    private func settle(
        _ owed: OwedKey, of joining: SealedJoining, writtenAt time: String? = nil, knowing known: String? = nil
    ) throws -> Bool {
        try write { db in
            guard try SyncRepository.joining(in: db) == joining else { return false }
            if let time {
                try db.execute(
                    sql: "UPDATE sealed_sync SET key_updated_at = ? WHERE key_updated_at IS ?", arguments: [time, known]
                )
            }
            guard try SyncRepository.owedKey(in: db)?.isSame(as: owed.wrapped) == true else { return false }
            try SyncRepository.forgetOwedKey(in: db)
            return true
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
