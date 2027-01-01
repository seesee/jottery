import CryptoKit
import Foundation
import GRDB

// Joining a sealed account: this device gets the account's key, and is in the account from the one transaction
// that stores it (`SyncRepository.join`). What it holds from before is then held against what the account has,
// by the sync that follows at once, or by the next one if that is stopped. That needs no password any more.
//
// `SyncService.join` does it in the turn of a sync. Nothing in the interface calls it until sealed sync is
// switched on (docs/superpowers/plans/2026-12-30-sealed-sync-0-roadmap.md).

/// What came of asking to join. `isIn`: whether this device is in the account all the same, by this try or an
/// earlier one, and if only by a key that the account had before. Nothing of version 1 syncs then, and the next
/// sync goes on with what is left, or `join` if that needs the key. If it isn't in, nothing has changed.
/// `hasOwnKey`: this device holds the account's key itself, and can join with it (`SyncService.joinWithOwnKey`).
enum SealedJoinAnswer: Sendable {
    /// Everything from before is held against what the account has. `sync` says what the sync that did so has
    /// done, and what else may be wrong. `passwordDiffers`: the account's password is another than this vault's
    /// (`KeyMark.changedElsewhere`).
    case joined(SealedSyncOutcome, passwordDiffers: Bool)
    /// That of the account, which can have been given another key while this device joined.
    case needsPassword(hasOwnKey: Bool, isIn: Bool)
    case wrongPassword(hasOwnKey: Bool, isIn: Bool)
    /// Nothing has changed by this try. It can be asked for again.
    case syncIsRunning(isIn: Bool)
    /// `sync`: what the last one did, if it got to one.
    case stopped(SealedJoinStop, isIn: Bool, sync: SealedSyncOutcome?)
}

extension SealedJoinAnswer {
    var isIn: Bool {
        switch self {
        case .joined: true
        case .needsPassword(_, let isIn), .wrongPassword(_, let isIn), .syncIsRunning(let isIn), .stopped(_, let isIn, _): isIn
        }
    }

    /// This device has the account's key of now, and so needs nobody any more: the next sync goes on with what is left.
    /// `isIn` alone can be by a key that the account had before.
    var isInNow: Bool {
        guard case .stopped(.sync(let stop), true, .some) = self else {
            if case .joined = self { return true }
            return false
        }
        return switch stop {
        case .needsKey, .moving, .lowerGeneration, .serverEmpty, .needsUpgrade, .oldServer, .left: false
        default: true
        }
    }
}

/// Told how far a joining is. Once the password was right, what is left takes as long as the account is large.
struct JoinWatch: Sendable {
    /// This device has the key. It can come again, if the account is given another one meanwhile.
    var hasEntered: @Sendable () async -> Void = {}
    /// As `SealedSurroundings.hasPulled`.
    var hasPulled: @Sendable (_ items: Int, _ remaining: Int) -> Void = { _, _ in }
}

enum SealedJoinStop: Error, Sendable {
    /// The account, the connection or this device, as for any sync.
    case sync(SealedSyncStop)
    /// The account has no key yet: see `SealedVaultService.putFirstKey`.
    case newAccount
    /// The connection doesn't say whose it is, and no key opens without that. Connecting again does.
    case unknownUser
    /// What the server has is no key that any password opens.
    case unreadableKey(hasOwnKey: Bool)
    /// A fault of this client's, or of its database.
    case failed(any Error)

    init(_ error: any Error) { self = SealedSyncStop(error).map(SealedJoinStop.sync) ?? .failed(error) }
}

/// One try at entering an account, for one connection to it.
struct SealedJoiner: Sendable {
    enum Means: Sendable {
        case password(String?)
        /// The key that this device made for the account. With this vault's password, the server is given the key
        /// under that first, if it has it under an earlier one.
        case ownKey(password: String?)
    }

    enum Refusal: Sendable {
        case needsPassword(hasOwnKey: Bool)
        case wrongPassword(hasOwnKey: Bool)
        case stopped(SealedJoinStop)
    }

    /// The account has another key than when it was asked.
    struct KeyIsAnother: Error {}

    let vault: SealedVaultService
    /// As `SealedSurroundings.passes`, for the one transaction.
    let passes: @Sendable (SealedSurroundings.Moment) throws -> Void

    private var db: DatabaseManager { vault.db }
    private var key: SymmetricKey { vault.key }
    private var repository: SyncRepository { SyncRepository(db: db) }

    func hasUser() throws -> Bool { try db.dbPool.read(SyncRepository.userId) != nil }

    /// Whether this device is in no need of a key for an account that is as it joined it. Its copy can be damaged.
    func canReadKey() -> Bool { (try? repository.joinedAccount(key: key)) != nil }

    /// Nil once this device is in the account. Throws `VaultLockChanged` if the notes password was changed
    /// meanwhile, and `KeyIsAnother`: ask again.
    func enter(by means: Means, _ standing: SealedVaultService.Standing) async throws -> Refusal? {
        switch standing.situation {
        case .needsKey, .committed, .current: break
        case .newAccount: return .stopped(.newAccount)
        case .oldServer: return .stopped(.sync(.oldServer))
        case .lowerGeneration: return .stopped(.sync(.lowerGeneration))
        case .needsUpgrade: return .stopped(.sync(.needsUpgrade))
        case .serverEmpty: return .stopped(.sync(.serverEmpty))
        }
        guard let account = standing.vault, let there = account.key else { return .stopped(.unreadableKey(hasOwnKey: false)) }
        let own = ownKey(for: standing)
        guard let lock = try EncryptionRepository(db: db).get() else { throw AppStateError.notInitialised }

        switch means {
        case .password(nil):
            return .needsPassword(hasOwnKey: own != nil)
        case .password(let password?):
            do {
                let syncKey = try await vault.openSyncKey(of: account, password: password)
                let isOwn = await lock.isOpened(with: password, giving: key)
                try store(syncKey, of: account.generation, there, lock, isVaultsPassword: isOwn)
                return nil
            } catch SealedDataError.wrongPassword {
                // This vault's password, changed since the account was given the key. Any other mustn't get that
                // far, as the key would be wrapped with it
                guard let own, await lock.isOpened(with: password, giving: key) else { return .wrongPassword(hasOwnKey: own != nil) }
                return try await confirm(own, standing, password, lock) ? nil : .wrongPassword(hasOwnKey: true)
            } catch is SealedDataError {
                return .stopped(.unreadableKey(hasOwnKey: own != nil))
            }
        case .ownKey(let password):
            guard let own else { return .needsPassword(hasOwnKey: false) }
            if let password {
                guard await lock.isOpened(with: password, giving: key) else { return .needsPassword(hasOwnKey: true) }
                if try await confirm(own, standing, password, lock) { return nil }
            }
            try store(own.syncKey, of: own.generation, there, lock, isVaultsPassword: false)
            return nil
        }
    }

    /// Nil as well if it can't be read: then the account's password is the only way in.
    func ownKey(for standing: SealedVaultService.Standing) -> PendingKey? {
        guard standing.situation == .committed, let id = standing.vault?.key?.id else { return nil }
        return (try? repository.pendingKey(key: key)).flatMap { $0.keyId == id ? $0 : nil }
    }

    /// See to it that the account's key opens with this vault's password, and join with it. Returns false if
    /// another device has wrapped it with another since.
    private func confirm(
        _ own: PendingKey, _ standing: SealedVaultService.Standing, _ password: String, _ lock: EncryptionMetadata
    ) async throws -> Bool {
        switch try await vault.confirmPendingKey(standing, password: password, lock: lock) {
        case .stored(let time):
            try join(own.syncKey, of: own.generation, own.keyId, writtenAt: time, lock, mark: nil)
            return true
        case .needsPassword: return false
        case .notEmpty: throw KeyIsAnother()
        }
    }

    /// `isVaultsPassword`: the text there opens with this vault's password too. If it isn't known to, the two
    /// passwords differ, unless the server is still owed the key under this one.
    private func store(
        _ syncKey: Data, of generation: Int, _ there: SealedVault.Key, _ lock: EncryptionMetadata, isVaultsPassword: Bool
    ) throws {
        let isOwed = try db.dbPool.read { db in
            guard let owed = try SyncRepository.owedPendingKey(in: db), owed.keyId == there.id else { return false }
            return owed.made.contains(there.wrapped)
        }
        try join(
            syncKey, of: generation, there.id, writtenAt: there.updatedAt, lock,
            mark: isVaultsPassword || isOwed ? nil : .changedElsewhere
        )
    }

    private func join(
        _ syncKey: Data, of generation: Int, _ keyId: String, writtenAt time: String, _ lock: EncryptionMetadata, mark: KeyMark?
    ) throws {
        try passes(.beforeStoring)
        try repository.join(
            syncKey: syncKey, generation: generation, keyId: keyId, keyUpdatedAt: time, key: key, lock: lock, mark: mark,
            on: vault.connection
        )
        try passes(.afterStoring)
    }
}

extension EncryptionMetadata {
    /// Whether `password` is the one of the vault that this is of, and so gives its `key`.
    func isOpened(with password: String, giving key: SymmetricKey) async -> Bool {
        await Task.detached(priority: .userInitiated) {
            guard envelopeVersion != nil else {
                guard let salt = saltData, let count = iterationCount, count > 0 else { return false }
                return (try? CryptoService.deriveKey(password: password, salt: salt, iterations: count)) == key
            }
            guard let salt = deviceSalt.flatMap({ Data(base64Encoded: $0) }), let wrapped = localWrappedMaster,
                  let deviceKey = try? CryptoService.deriveKey(
                      password: password, salt: salt, iterations: CryptoService.defaultIterations
                  ) else { return false }
            return (try? CryptoService.unwrapMasterKey(CryptoService.parseEncryptedJSON(wrapped), with: deviceKey))
                .map { SymmetricKey(data: $0) } == key
        }.value
    }
}
