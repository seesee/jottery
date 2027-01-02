import CryptoKit
import Foundation
import GRDB

// What a device keeps of an account's key and of where the account stood: the highest generation
// seen, a key that was made here and may not have arrived, and a wrapped one that the server is owed.

/// A sync key that was made on this device, before it's known whether the account has it: its first
/// key, or that of a move. Printing one doesn't show the key.
struct PendingKey: Sendable, Equatable, CustomStringConvertible, CustomDebugStringConvertible, CustomReflectable {
    enum Purpose: String, Sendable { case first, upgrade, replace }

    let purpose: Purpose
    let syncKey: Data
    let keyId: String
    var generation: Int
    /// Those that were sent of it, or were about to be.
    var made = MadeKeys()

    var description: String { "PendingKey(\(purpose.rawValue), id: \(keyId), generation: \(generation))" }
    var debugDescription: String { description }
    var customMirror: Mirror { Mirror(self, children: ["id": keyId]) }
}

/// The sync key wrapped with a new notes password, on its way to the server, which has it with an
/// earlier one until then.
struct OwedKey: Sendable, Equatable {
    /// Exactly what the server is to hold.
    let wrapped: String
    /// When the one that it's to go over was written. Nil if that isn't known: then it goes over any.
    let over: String?
    /// No key was written then. What goes over this is refused, and it's only sent again if the server has
    /// one that this device made.
    static let overNoOthers = "1970-01-01T00:00:00.000Z"

    func isSame(as other: String) -> Bool { wrapped.hasSameBytes(as: other) }
}

/// The same of the pending key, with what its row says of it.
struct OwedPendingKey: Sendable {
    let keyId: String
    let generation: Int
    let wrapped: String
    let made: MadeKeys

    func isSame(as other: String) -> Bool { wrapped.hasSameBytes(as: other) }
}

/// The last wrapped keys that this device made, by their digests: the texts themselves would still open
/// with a password that was given up. One of these on the server is this device's own, sent before. Any
/// other is from a device that changed the password.
struct MadeKeys: Sendable, Equatable {
    static let limit = 20
    private(set) var digests: [String] = []

    func contains(_ wrapped: String) -> Bool { digests.contains(Self.digest(of: wrapped)) }

    func adding(_ wrapped: String) -> MadeKeys {
        let digest = Self.digest(of: wrapped)
        return MadeKeys(digests: Array((digests.filter { $0 != digest } + [digest]).suffix(Self.limit)))
    }

    static func digest(of wrapped: String) -> String { Data(SHA256.hash(data: Data(wrapped.utf8))).base64EncodedString() }

    init() {}
    private init(digests: [String]) { self.digests = digests }

    /// As it's stored. Nothing that can't be read is this device's.
    init(stored: String?) {
        digests = stored.flatMap { try? JSONDecoder().decode([String].self, from: Data($0.utf8)) } ?? []
    }

    func stored() throws -> String { String(decoding: try JSONEncoder().encode(digests), as: UTF8.self) }
}

/// Why the server's wrapped key doesn't open with the password of this vault. It's kept until it does.
enum KeyMark: String, Sendable {
    /// What is there isn't this device's. Mostly it was wrapped with another password, on another device, which new
    /// devices then need. What the person is told of it is in `AccountNotes`.
    case changedElsewhere
    /// This device's own copy of the key can't be read, so it couldn't be wrapped with a new password. No
    /// other device has anything to do with it.
    case keyUnreadable
}

/// The vault has got another password or another key since the one at hand opened it. Nothing that was made
/// with that one has been stored: ask again with what opens the vault now. That takes a new
/// `SealedVaultService` too, as one that was made before holds the key of then.
struct VaultLockChanged: Error {}

/// What a change of the notes password has to store with the vault's new lock, so that there's never
/// one without the other.
///
/// A device can have two keys: after the account it had joined was emptied, and all through a move that
/// replaces the account's. Which of them the account will have isn't known then.
struct SyncKeyRewrapped: Sendable {
    /// The account that this device has joined, if it has.
    var joining: SealedJoining?
    /// That account's key. Nil if it can't be read.
    var wrapped: String?
    /// The pending key, if there is one.
    var pendingKeyId: String?
    /// Nil if it can't be read.
    var wrappedPending: String?

    static let notJoined = SyncKeyRewrapped()
}

extension SyncRepository {

    // MARK: - The vault's lock

    /// Whether the vault still has the lock that a password opened. To be asked in the very transaction that
    /// stores what was made with that password, or with the key that it gave.
    static func hasLock(_ lock: EncryptionMetadata, in db: Database) throws -> Bool {
        try EncryptionMetadata.fetchOne(db, key: 1)?.hasSameLock(as: lock) == true
    }

    static func requireLock(_ lock: EncryptionMetadata, in db: Database) throws {
        guard try hasLock(lock, in: db) else { throw VaultLockChanged() }
    }

    /// The same, and `key` is the vault's too. What is stored under any other could never be read again.
    static func requireLock(_ lock: EncryptionMetadata, of key: SymmetricKey, in db: Database) throws {
        try requireLock(lock, in: db)
        guard lock.isOpened(by: key) != false else { throw VaultLockChanged() }
    }

    // MARK: - The key of an account from before

    /// Whether the server still lacks a change of this vault's password, and has nothing of another device's since:
    /// `blob`, which it has, is what this device last knew there. Before that was noted down nobody can say, and the
    /// change goes over whatever is there, as version 1 sends it.
    static func owesOldKey(over blob: String, in db: Database) throws -> Bool {
        guard let row = try Row.fetchOne(db, sql: "SELECT pending_wrapped_key, server_key_seen FROM sync_metadata WHERE id = 1"),
              let owed: String = row["pending_wrapped_key"], !owed.hasSameBytes(as: blob) else { return false }
        let seen: String? = row["server_key_seen"]
        return seen == nil || seen == MadeKeys.digest(of: blob)
    }

    // MARK: - Where an account stands

    /// Nil if this device is connected to no account.
    static func userId(in db: Database) throws -> String? {
        try String.fetchOne(db, sql: "SELECT user_id FROM sync_metadata WHERE id = 1")?.nonEmpty
    }

    /// The highest that this device knows the account to have had, or 0: one whose wrapped key has opened, or
    /// that the server took from this device. 1 if it has only been said to be sealed. A lower one means that
    /// the server was put back to an earlier day, or makes it up. It stays when this device leaves the account.
    func seenGeneration(userId: String) throws -> Int {
        try db.dbPool.read { try Self.seenGeneration(userId: userId, in: $0) }
    }

    static func seenGeneration(userId: String, in db: Database) throws -> Int {
        try Int.fetchOne(db, sql: "SELECT generation FROM sealed_accounts WHERE user_id = ?", arguments: [userId]) ?? 0
    }

    /// The account that this device is connected to is at this generation, or was.
    static func hasSeen(_ generation: Int, isJoined: Bool = false, in db: Database) throws {
        guard let userId = try userId(in: db) else { return }
        try db.execute(sql: """
            INSERT INTO sealed_accounts (user_id, generation, has_joined) VALUES (?, ?, ?)
            ON CONFLICT (user_id) DO UPDATE SET
                generation = max(generation, excluded.generation), has_joined = max(has_joined, excluded.has_joined)
            """, arguments: [userId, generation, isJoined])
    }

    /// What the account is to this device. `vault` is nil for a server without version 2. Nothing else
    /// asks `SealedJoinRules` that, so a sync and what is offered to the user can't disagree.
    static func situation(of vault: SealedVault?, in db: Database) throws -> SealedJoinRules.Situation {
        let joining = try joining(in: db)
        let account = try userId(in: db).flatMap {
            try Row.fetchOne(db, sql: "SELECT generation, has_joined FROM sealed_accounts WHERE user_id = ?", arguments: [$0])
        }
        let device = SealedJoinRules.Device(
            // Joined once, or a sync of version 1 came to its end since this device was connected
            hasSynced: try joining != nil || account?["has_joined"] == true
                || Bool.fetchOne(db, sql: "SELECT last_sync_at IS NOT NULL FROM sync_metadata WHERE id = 1") == true,
            generation: joining?.generation, keyId: joining?.keyId, highestGeneration: account?["generation"] ?? 0,
            pendingKeyId: try String.fetchOne(db, sql: "SELECT key_id FROM sealed_move")
        )
        return SealedJoinRules.situation(vault: vault, device: device)
    }

    /// What there is to remember of a reply, whatever the situation. `isNews` says beforehand whether
    /// that changes anything. `known` is the key's time that was stored when the server was asked: if there's
    /// another by now, the answer is older than that.
    static func remember(_ vault: SealedVault, knowing known: String?, in db: Database) throws {
        // Any other state can be that of a server which was emptied or put back. A reply alone proves no
        // generation: one that is made up would stop every sync for good. It only says that the account
        // has been sealed
        guard vault.state == .ready, let key = vault.key else { return }
        try hasSeen(1, in: db)
        try db.execute(
            sql: "UPDATE sealed_sync SET key_updated_at = ? WHERE generation = ? AND key_id = ? AND key_updated_at IS ?",
            arguments: [key.updatedAt, vault.generation, key.id, known]
        )
    }

    static func isNews(_ vault: SealedVault, in db: Database) throws -> Bool {
        guard vault.state == .ready, let key = vault.key else { return false }
        if let userId = try userId(in: db), try seenGeneration(userId: userId, in: db) < 1 { return true }
        return try Bool.fetchOne(
            db, sql: "SELECT key_updated_at IS NOT ? FROM sealed_sync WHERE generation = ? AND key_id = ?",
            arguments: [key.updatedAt, vault.generation, key.id]
        ) == true
    }

    /// When the wrapped key of the account was written, as far as this device knows.
    static func keyUpdatedAt(in db: Database) throws -> String? {
        try String.fetchOne(db, sql: "SELECT key_updated_at FROM sealed_sync")
    }

    // MARK: - The pending key

    /// Hold a key until it's known whether the account has it. What an earlier one was for is over. `wrapped`
    /// is what is about to be sent of it: until the server is known to have that, it's owed it. `lock` is the
    /// vault's that gave `key`, and that the password of `wrapped` opened. Throws `VaultLockChanged` if the
    /// vault has another by now.
    static func savePendingKey(
        _ pending: PendingKey, sending wrapped: String? = nil, key: SymmetricKey, lock: EncryptionMetadata, in db: Database
    ) throws {
        try requireLock(lock, of: key, in: db)
        let stored = try CryptoService.serializeEncryptedJSON(CryptoService.encrypt(pending.syncKey, key: key))
        try discardPendingKey(in: db)
        let made = wrapped.map(pending.made.adding) ?? pending.made
        try db.execute(sql: """
            INSERT INTO sealed_move (id, purpose, pending_key, key_id, generation, made_keys, owed_key)
            VALUES (1, ?, ?, ?, ?, ?, ?)
            """, arguments: [pending.purpose.rawValue, stored, pending.keyId, pending.generation, made.stored(), wrapped])
    }

    /// The pending key is about to be sent wrapped anew, over `there`, which this device made as well. Its
    /// move goes on as it was. However many of these fail, `there` is still known to be this device's. Throws
    /// `VaultLockChanged` if the vault has another lock by now than the one that the password opened: what it's
    /// owed then is wrapped with the password of now.
    static func willSend(
        _ wrapped: String, over there: String, ofPending keyId: String, lock: EncryptionMetadata, in db: Database
    ) throws {
        try requireLock(lock, in: db)
        let made = MadeKeys(stored: try String.fetchOne(
            db, sql: "SELECT made_keys FROM sealed_move WHERE key_id = ?", arguments: [keyId]
        ))
        try db.execute(
            sql: "UPDATE sealed_move SET made_keys = ?, owed_key = ? WHERE key_id = ?",
            arguments: [made.adding(there).adding(wrapped).stored(), wrapped, keyId]
        )
    }

    /// The account has the pending key, and what was written of it at `time` opens with the password that
    /// opened `lock`. Returns whether that is still the vault's: if it isn't, the server goes on being owed
    /// the key under the one of now.
    static func hasArrived(_ pending: PendingKey, writtenAt time: String, lock: EncryptionMetadata, in db: Database) throws -> Bool {
        try hasSeen(pending.generation, in: db)
        let isCurrent = try hasLock(lock, in: db)
        try db.execute(
            sql: "UPDATE sealed_move SET key_updated_at = ?, owed_key = iif(?, NULL, owed_key) WHERE key_id = ?",
            arguments: [time, isCurrent, pending.keyId]
        )
        return isCurrent
    }

    static func pendingKeyId(in db: Database) throws -> String? { try String.fetchOne(db, sql: "SELECT key_id FROM sealed_move") }

    /// Throws if `key` isn't the vault's.
    func pendingKey(key: SymmetricKey) throws -> PendingKey? {
        try db.dbPool.read { try Self.pendingKey(key: key, in: $0) }
    }

    static func pendingKey(key: SymmetricKey, in db: Database) throws -> PendingKey? {
        guard let row = try Row.fetchOne(db, sql: "SELECT * FROM sealed_move"),
              let purpose = PendingKey.Purpose(rawValue: row["purpose"]) else { return nil }
        return PendingKey(
            purpose: purpose, syncKey: try CryptoService.decrypt(CryptoService.parseEncryptedJSON(row["pending_key"]), key: key),
            keyId: row["key_id"], generation: row["generation"], made: MadeKeys(stored: row["made_keys"])
        )
    }

    /// With the record of the move that it was for.
    static func discardPendingKey(in db: Database) throws {
        try db.execute(sql: "DELETE FROM sealed_move; DELETE FROM sealed_move_items;")
    }

    /// The pending key under the password of now, if the server is owed it.
    static func owedPendingKey(in db: Database) throws -> OwedPendingKey? {
        try Row.fetchOne(db, sql: "SELECT key_id, generation, owed_key, made_keys FROM sealed_move WHERE owed_key IS NOT NULL").map {
            OwedPendingKey(
                keyId: $0["key_id"], generation: $0["generation"], wrapped: $0["owed_key"], made: MadeKeys(stored: $0["made_keys"])
            )
        }
    }

    /// `owed` is about to be sent over `there`. However often that fails, `there` is still known to be this
    /// device's.
    static func willSend(_ owed: OwedPendingKey, over there: String, in db: Database) throws {
        let made = MadeKeys(stored: try String.fetchOne(
            db, sql: "SELECT made_keys FROM sealed_move WHERE key_id = ?", arguments: [owed.keyId]
        ))
        // Last, and after the later one of a change meanwhile: of 20, the first go
        try db.execute(
            sql: "UPDATE sealed_move SET made_keys = ? WHERE key_id = ?",
            arguments: [made.adding(there).adding(owed.wrapped).stored(), owed.keyId]
        )
    }

    /// The account has `owed`, written at `time`. Returns whether that was still what it was owed.
    static func hasArrived(_ owed: OwedPendingKey, writtenAt time: String, in db: Database) throws -> Bool {
        try hasSeen(owed.generation, in: db)
        try db.execute(
            sql: "UPDATE sealed_move SET key_updated_at = ? WHERE key_id = ?", arguments: [time, owed.keyId]
        )
        guard let now = try owedPendingKey(in: db), now.keyId == owed.keyId, now.isSame(as: owed.wrapped) else { return false }
        try db.execute(sql: "UPDATE sealed_move SET owed_key = NULL")
        return true
    }

    /// Owe the server the pending key under a new password. What it's sent over stays as it was: a text of
    /// that key that this device has seen open or has made, never one of the account's other key.
    private static func owePending(_ wrapped: String?, in db: Database) throws {
        let made = MadeKeys(stored: try String.fetchOne(db, sql: "SELECT made_keys FROM sealed_move"))
        try db.execute(
            sql: "UPDATE sealed_move SET owed_key = ?, made_keys = ?",
            arguments: [wrapped, (wrapped.map(made.adding) ?? made).stored()]
        )
    }

    // MARK: - The key that the server is owed

    func owedKey() throws -> OwedKey? { try db.dbPool.read { try Self.owedKey(in: $0) } }

    static func owedKey(in db: Database) throws -> OwedKey? {
        try Row.fetchOne(db, sql: "SELECT owed_key, owed_over FROM sealed_sync WHERE owed_key IS NOT NULL")
            .map { OwedKey(wrapped: $0["owed_key"], over: $0["owed_over"]) }
    }

    /// Owe the server a new wrapping of the account's key, over the one that this device last knew of, and
    /// one of the pending key. Each is sent for itself. Throws `vaultBusy` if this device has joined or left
    /// an account since they were made, or has another key pending.
    static func owe(_ rewrapped: SyncKeyRewrapped, in db: Database) throws {
        guard try joining(in: db) == rewrapped.joining else { throw AppStateError.vaultBusy }
        if let pending = try pendingKeyId(in: db) {
            guard pending == rewrapped.pendingKeyId else { throw AppStateError.vaultBusy }
            try owePending(rewrapped.wrappedPending, in: db)
        }
        guard rewrapped.joining != nil else { return }
        guard let wrapped = rewrapped.wrapped else {
            // What waits is under a password that was given up
            try forgetOwedKey(in: db)
            return try setKeyMark(.keyUnreadable, in: db)
        }
        // One that waits hasn't gone over anything that was written later, and neither may this
        let over = try owedKey(in: db).map(\.over) ?? keyUpdatedAt(in: db)
        try owe(OwedKey(wrapped: wrapped, over: over), in: db)
    }

    /// Owe a key that this device has made, whatever was owed before.
    static func owe(_ owed: OwedKey, in db: Database) throws {
        try db.execute(
            sql: "UPDATE sealed_sync SET owed_key = ?, owed_over = ?, made_keys = ?",
            arguments: [owed.wrapped, owed.over, madeKeys(in: db).adding(owed.wrapped).stored()]
        )
    }

    /// Nil as long as nothing is known to be wrong with the server's key, and unless joined.
    func keyMark() throws -> KeyMark? { try db.dbPool.read { try Self.keyMark(in: $0) } }

    static func keyMark(in db: Database) throws -> KeyMark? {
        try String.fetchOne(db, sql: "SELECT key_mark FROM sealed_sync").flatMap(KeyMark.init)
    }

    static func setKeyMark(_ mark: KeyMark?, in db: Database) throws {
        try db.execute(sql: "UPDATE sealed_sync SET key_mark = ?", arguments: [mark?.rawValue])
    }

    /// The wrapped key of `vault` has opened with the password that opened `lock`. If that's the vault's of
    /// now, and nobody has written the key since, there's nothing wrong with it.
    static func hasOpened(_ vault: SealedVault, with lock: EncryptionMetadata, in db: Database) throws {
        guard let key = vault.key, try hasLock(lock, in: db) else { return }
        try db.execute(
            sql: "UPDATE sealed_sync SET key_mark = NULL WHERE generation = ? AND key_id = ? AND key_updated_at = ?",
            arguments: [vault.generation, key.id, key.updatedAt]
        )
    }

    static func forgetOwedKey(in db: Database) throws {
        try db.execute(sql: "UPDATE sealed_sync SET owed_key = NULL, owed_over = NULL")
    }

    /// The wrapped keys of the account that this device has made since it joined, or to join it.
    static func madeKeys(in db: Database) throws -> MadeKeys {
        MadeKeys(stored: try String.fetchOne(db, sql: "SELECT made_keys FROM sealed_sync"))
    }
}
