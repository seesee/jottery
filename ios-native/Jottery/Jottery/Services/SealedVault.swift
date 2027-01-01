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
    let connection: Int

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
    /// if it isn't the key that the vault names. `lock` is for a password that opened this vault as well: it
    /// then clears what was wrong with the server's key (`KeyMark`), if nothing has changed since.
    func openSyncKey(of vault: SealedVault, password: String, lock: EncryptionMetadata? = nil) async throws -> Data {
        guard let there = vault.key, let userId = try read(SyncRepository.userId) else { throw SealedDataError.unsupportedKey }
        let syncKey = try await Self.unwrapSyncKey(
            there.wrapped, password: password, userId: userId, generation: vault.generation
        )
        guard try SyncKeys(syncKey: syncKey).keyId == there.id else { throw SealedDataError.unsupportedKey }
        try write { db in
            try SyncRepository.hasSeen(vault.generation, in: db)
            if let lock { try SyncRepository.hasOpened(vault, with: lock, in: db) }
        }
        return syncKey
    }

    /// Whether `wrapped` is `syncKey` under this password.
    private static func opens(_ wrapped: String, to syncKey: Data, password: String, userId: String, generation: Int) async -> Bool {
        (try? await unwrapSyncKey(wrapped, password: password, userId: userId, generation: generation)) == syncKey
    }

    /// The account's present key under a new password, and that which is pending, for the transaction that
    /// stores the vault's new lock. `key` is the vault's of now. A key that can't be read isn't wrapped, and
    /// that's no reason to keep a password that somebody may know.
    static func rewrapped(db: DatabaseManager, key: SymmetricKey, password: String) async throws -> SyncKeyRewrapped {
        let own = try ownKeys(of: db, key: key)
        return SyncKeyRewrapped(
            joining: own.joining, wrapped: try await wrap(own.joined, of: own.userId, password: password),
            pendingKeyId: own.pendingKeyId, wrappedPending: try await wrap(own.pending, of: own.userId, password: password)
        )
    }

    /// What this device holds. A key that is there and can't be read is nil.
    private struct OwnKeys {
        struct Key { let syncKey: Data, generation: Int }

        var userId: String?
        var joining: SealedJoining?
        var joined: Key?
        var pendingKeyId: String?
        var pending: Key?
    }

    private static func ownKeys(of manager: DatabaseManager, key: SymmetricKey) throws -> OwnKeys {
        try manager.dbPool.read { db in
            var own = OwnKeys(userId: try SyncRepository.userId(in: db), joining: try SyncRepository.joining(in: db))
            if let joining = own.joining {
                own.joined = try readable(joining.keyId) { try SyncRepository.syncKey(key: key, in: db) }
                    .map { OwnKeys.Key(syncKey: $0, generation: joining.generation) }
            }
            if let row = try Row.fetchOne(db, sql: "SELECT key_id, generation FROM sealed_move") {
                let keyId: String = row["key_id"]
                own.pendingKeyId = keyId
                own.pending = try readable(keyId) { try SyncRepository.pendingKey(key: key, in: db)?.syncKey }
                    .map { OwnKeys.Key(syncKey: $0, generation: row["generation"]) }
            }
            return own
        }
    }

    private static func wrap(_ own: OwnKeys.Key?, of userId: String?, password: String) async throws -> String? {
        guard let own else { return nil }
        guard let userId else { throw AppStateError.passwordNotChanged }
        return try await wrap(own.syncKey, password: password, userId: userId, generation: own.generation)
    }

    /// Nil for a key that is damaged, or isn't the one it's said to be.
    private static func readable(_ keyId: String, _ read: () throws -> Data?) throws -> Data? {
        do {
            guard let syncKey = try read(), try SyncKeys(syncKey: syncKey).keyId == keyId else { return nil }
            return syncKey
        } catch let error as DatabaseError {
            throw error
        } catch {
            return nil
        }
    }

    static func wrap(_ syncKey: Data, password: String, userId: String, generation: Int) async throws -> String {
        try await Task.detached(priority: .userInitiated) {
            try WrappedSyncKey.wrap(syncKey, password: password, userId: userId, generation: generation)
        }.value
    }

    // MARK: - The first key

    enum FirstKey: Sendable {
        /// The account has the pending key, and it opens with the password. The situation is now `committed`,
        /// and what follows is to join, with this time.
        case stored(keyUpdatedAt: String)
        /// The account has the pending key, but what is there doesn't open with the password of now: another
        /// device has joined and wrapped it with another since, or the text is damaged. This device holds the
        /// key all the same, and can join with it without that password, with the mark `changedElsewhere`. The
        /// user then types the account's password, or makes this device's the account's (`rewrapSyncKey`).
        /// Disconnecting is no way out, as it drops the key.
        case needsPassword(Standing)
        /// The account isn't empty, or no more. Nothing of this device's is in it.
        case notEmpty(Standing)
    }

    /// Give an empty account its first key: a new one, or that of an earlier try whose answer was lost. It's
    /// stored as pending before it's sent. For anything but a `newAccount`, the user has to have been asked:
    /// this device has synced the account, or has seen it at a higher generation. Throws a `SealedSyncError`
    /// if it may not have arrived. The key then goes on waiting, and calling this again carries on.
    ///
    /// `lock` is the vault's that the password opened. Throws `VaultLockChanged` if it has another by now:
    /// the key may have arrived under this password, so ask again with the one of now. Throws `firstKeyBusy`,
    /// and has sent nothing, if another call has made a key meanwhile.
    func putFirstKey(password: String, lock: EncryptionMetadata) async throws -> FirstKey {
        let standing = try await readSituation()
        guard standing.situation != .committed else { return try await confirmPendingKey(standing, password: password, lock: lock) }
        guard let vault = standing.vault, vault.state == .empty else { return .notEmpty(standing) }
        guard vault.sealedSync else { throw SealedSyncError.sealedSyncOff }

        let (userId, highest, earlier) = try read { db in
            try SyncRepository.requireLock(lock, of: key, in: db)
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
        var pending = PendingKey(
            purpose: .first, syncKey: syncKey, keyId: try SyncKeys(syncKey: syncKey).keyId, generation: generation
        )
        try hold(pending, insteadOf: earlier?.keyId, sending: wrapped, lock: lock)
        pending.made = MadeKeys().adding(wrapped)

        do {
            let time = try await client.putKey(wrapped, keyId: pending.keyId, generation: generation, over: .first)
            return try hasArrived(pending, writtenAt: time, lock: lock)
        } catch let error as SealedSyncError {
            // Another device was quicker, or an earlier try had arrived. Or nobody knows
            guard [.vaultChanged, .keyChanged].contains(error) || error.mayHaveTakenEffect,
                  let now = try? await readSituation() else { throw error }
            switch now.situation {
            case .committed:
                return try await confirmPendingKey(now, password: password, lock: lock, made: (pending, wrapped))
            case .needsKey, .needsUpgrade:
                try write { db in
                    guard try SyncRepository.pendingKeyId(in: db) == pending.keyId else { return }
                    try SyncRepository.discardPendingKey(in: db)
                }
                return .notEmpty(now)
            // Nothing is said of the key there: the server may be put right, and then it has it
            case .newAccount, .serverEmpty, .oldServer, .lowerGeneration, .current: throw error
            }
        }
    }

    /// Store a first key that is about to be sent as `wrapped`. `earlier` is the pending one that was there when
    /// it was made: of two keys, the server could take the one that isn't kept.
    func hold(_ first: PendingKey, insteadOf earlier: String?, sending wrapped: String, lock: EncryptionMetadata) throws {
        try write { db in
            // First, as only then the key at hand opens what is stored
            try SyncRepository.requireLock(lock, of: key, in: db)
            let stored = try SyncRepository.pendingKey(key: key, in: db)
            guard stored?.keyId == earlier else { throw AppStateError.firstKeyBusy }
            var next = first
            if let stored, stored.keyId == first.keyId { next.made = stored.made }
            try SyncRepository.savePendingKey(next, sending: wrapped, key: key, lock: lock, in: db)
        }
    }

    private func hasArrived(_ pending: PendingKey, writtenAt time: String, lock: EncryptionMetadata) throws -> FirstKey {
        guard try write({ try SyncRepository.hasArrived(pending, writtenAt: time, lock: lock, in: $0) }) else {
            throw VaultLockChanged()
        }
        return .stored(keyUpdatedAt: time)
    }

    /// The account has this device's pending key, or had when `standing` was read: its first one, or that of
    /// a move. The password may have been changed since that was sent, so the key is tried with the one of
    /// now. If it doesn't open, and the server has it as this device sent it, it's sent again under this
    /// password. Throws if it can't be said that it opens, and as `putFirstKey` if the vault has another lock.
    func confirmPendingKey(_ standing: Standing, password: String, lock: EncryptionMetadata) async throws -> FirstKey {
        try await confirmPendingKey(standing, password: password, lock: lock, made: nil)
    }

    /// `made` is what this call has wrapped already, and of what: one is enough for all it sends.
    private func confirmPendingKey(
        _ standing: Standing, password: String, lock: EncryptionMetadata, made: (of: PendingKey, wrapped: String)?
    ) async throws -> FirstKey {
        var (standing, made, refusal) = (standing, made, SealedSyncError.keyChanged)
        for _ in 1...3 {
            let (pending, userId) = try read { db in
                try SyncRepository.requireLock(lock, of: key, in: db)
                return (try SyncRepository.pendingKey(key: key, in: db), try SyncRepository.userId(in: db))
            }
            // The pending key can be another by now than the one that the vault was asked about
            guard standing.situation == .committed, let there = standing.vault?.key, let pending, let userId,
                  there.id == pending.keyId else {
                return .notEmpty(standing)
            }
            if await Self.opens(
                there.wrapped, to: pending.syncKey, password: password, userId: userId, generation: pending.generation
            ) {
                return try hasArrived(pending, writtenAt: there.updatedAt, lock: lock)
            }
            guard pending.made.contains(there.wrapped) else { return .needsPassword(standing) }
            let wrapped: String
            if let made, made.of.keyId == pending.keyId, made.of.generation == pending.generation {
                wrapped = made.wrapped
            } else {
                wrapped = try await Self.wrap(pending.syncKey, password: password, userId: userId, generation: pending.generation)
                made = (pending, wrapped)
            }
            try write {
                try SyncRepository.willSend(wrapped, over: there.wrapped, ofPending: pending.keyId, lock: lock, in: $0)
            }
            do {
                let time = try await client.putKey(
                    wrapped, keyId: pending.keyId, generation: pending.generation, over: .written(at: there.updatedAt)
                )
                return try hasArrived(pending, writtenAt: time, lock: lock)
            } catch let error as SealedSyncError where [.keyChanged, .vaultChanged].contains(error) {
                (standing, refusal) = (try await readSituation(), error)
            }
        }
        throw refusal
    }

    /// Above anything that this device has seen, so that no device takes the server for one that was put
    /// back. Else the account's own, or 1.
    static func firstGeneration(emptyAt generation: Int, highest: Int) -> Int {
        highest > generation ? highest + 1 : max(generation, 1)
    }

    // MARK: - The password of the server's key

    enum KeyStanding: Equatable, Sendable {
        /// It opens with this vault's password.
        case inStep
        /// It doesn't. `isDamaged`: nor with any other.
        case differs(isDamaged: Bool)
    }

    /// Find out whether the server's key opens with this vault's password, which only whoever has that at hand can, such
    /// as an unlock, and remember it. `lock` is the vault's that it opened. What is owed is sent first, and a server that
    /// was put back to an older key of this device's own is given it under this password again. Throws as `sendOwedKey`,
    /// and a `SealedSyncStop` if the account isn't the one that this device has joined.
    func checkPassword(_ password: String, lock: EncryptionMetadata) async throws -> KeyStanding {
        _ = try await sendOwedKey(password: password)
        for _ in 1...2 {
            let standing = try await readSituation()
            guard standing.situation == .current, let account = standing.vault, let there = account.key else {
                throw SealedSyncStop(standing.situation)
            }
            var isDamaged = false
            do {
                _ = try await openSyncKey(of: account, password: password, lock: lock)
                return .inStep
            } catch SealedDataError.wrongPassword {
            } catch is SealedDataError { isDamaged = true }

            if try read(SyncRepository.madeKeys).contains(there.wrapped) {
                do {
                    if try await rewrapSyncKey(password: password, lock: lock, over: .written(at: there.updatedAt)) == .sent { return .inStep }
                    continue
                } catch SealedDataError.unsupportedKey {} // this device's own can't be read, so there's nothing to give
            }
            try write { db in
                guard try SyncRepository.hasLock(lock, in: db), try SyncRepository.owedKey(in: db) == nil,
                      try SyncRepository.keyUpdatedAt(in: db) == there.updatedAt, try SyncRepository.keyMark(in: db) == nil else { return }
                try SyncRepository.setKeyMark(.changedElsewhere, in: db)
            }
            return .differs(isDamaged: isDamaged)
        }
        return .differs(isDamaged: false)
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
    /// Throws `VaultLockChanged` if the vault has another lock by now than the one that the password opened,
    /// and `unsupportedKey` if this device can't read its key. Nothing is stored or sent then.
    func rewrapSyncKey(
        password: String, lock: EncryptionMetadata, over condition: SealedClient.KeyCondition
    ) async throws -> KeySending {
        let over: String? = if case .written(let time) = condition { time } else { nil }
        let own = try Self.ownKeys(of: db, key: key)
        guard own.joining != nil else { throw SealedSyncStop.left }
        let wrapped = try await Self.wrap(own.joined, of: own.userId, password: password)
        try write { db in
            try SyncRepository.requireLock(lock, of: key, in: db)
            guard try SyncRepository.joining(in: db) == own.joining else { throw SealedSyncStop.left }
            guard let wrapped else { throw SealedDataError.unsupportedKey }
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

    /// The same for the pending key, if the account has that by now. This device may not have joined with it
    /// yet, but new devices go by what the server has. It only goes over a text that this device made.
    /// `vaultChanged` if the account doesn't have the key: then it waits, for whoever puts it there.
    func sendPendingKey(password: String? = nil) async throws -> KeySending {
        guard try read(SyncRepository.owedPendingKey) != nil else { return .nothingOwed }
        let account = try read(SyncRepository.userId) ?? ""
        return try await db.syncTurns.sendInLine(of: account) {
            for _ in 1...Self.tries {
                let standing = try await readSituation()
                guard let owed = try read(SyncRepository.owedPendingKey) else { return .nothingOwed }
                switch standing.situation {
                case .committed: break
                case .lowerGeneration: throw SealedSyncStop.lowerGeneration
                case .oldServer: throw SealedSyncStop.oldServer
                case .current, .needsKey, .needsUpgrade, .serverEmpty, .newAccount: return .vaultChanged
                }
                guard let there = standing.vault?.key, there.id == owed.keyId else { continue }
                let isThere: Bool = if owed.isSame(as: there.wrapped) {
                    true
                } else if let password, !owed.made.contains(there.wrapped) {
                    try await open(there.wrapped, and: owed, password: password)
                } else {
                    false
                }
                if !isThere {
                    guard owed.made.contains(there.wrapped) else { return .passwordChangedElsewhere }
                    try write { try SyncRepository.willSend(owed, over: there.wrapped, in: $0) }
                }
                do {
                    let time = isThere ? there.updatedAt : try await client.putKey(
                        owed.wrapped, keyId: owed.keyId, generation: owed.generation, over: .written(at: there.updatedAt)
                    )
                    // If the password has been changed again since, the newer text is still to be sent
                    if try write({ try SyncRepository.hasArrived(owed, writtenAt: time, in: $0) }) { return .sent }
                } catch let error as SealedSyncError where [.keyChanged, .vaultChanged].contains(error) {
                    continue
                }
            }
            throw SealedSyncError.unexpected(status: 409)
        }
    }

    /// Whether both are the pending key under this password. What is owed can be of a later one.
    private func open(_ there: String, and owed: OwedPendingKey, password: String) async throws -> Bool {
        let (pending, userId) = try read { (try SyncRepository.pendingKey(key: key, in: $0), try SyncRepository.userId(in: $0)) }
        guard let pending, pending.keyId == owed.keyId, let userId else { return false }
        for wrapped in [there, owed.wrapped] {
            guard await Self.opens(
                wrapped, to: pending.syncKey, password: password, userId: userId, generation: owed.generation
            ) else { return false }
        }
        return true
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
                guard try settle(owed, of: joining, as: .sent, writtenAt: time, knowing: known) else { continue }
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
                    guard try settle(owed, of: joining, as: .vaultChanged) else { continue }
                    return .vaultChanged
                }
                if owed.isSame(as: there.wrapped) {
                    guard try settle(owed, of: joining, as: .sent) else { continue }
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
                let result: KeySending = isInStep ? .sent : .passwordChangedElsewhere
                guard try settle(owed, of: joining, as: result) else { continue }
                return result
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
    /// time that was stored when it was sent. `result` is what there is to say of the server's key from then
    /// on. Returns whether it was still owed: if the password has been changed again since, what became of
    /// this key is nothing to report, and the newer one is still to be sent.
    private func settle(
        _ owed: OwedKey, of joining: SealedJoining, as result: KeySending,
        writtenAt time: String? = nil, knowing known: String? = nil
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
            switch result {
            case .sent: try SyncRepository.setKeyMark(nil, in: db)
            case .passwordChangedElsewhere: try SyncRepository.setKeyMark(.changedElsewhere, in: db)
            case .nothingOwed, .vaultChanged: break
            }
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
