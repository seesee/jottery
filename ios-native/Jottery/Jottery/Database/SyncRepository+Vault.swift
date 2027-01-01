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

    private static func digest(of wrapped: String) -> String { Data(SHA256.hash(data: Data(wrapped.utf8))).base64EncodedString() }

    init() {}
    private init(digests: [String]) { self.digests = digests }

    /// As it's stored. Nothing that can't be read is this device's.
    init(stored: String?) {
        digests = stored.flatMap { try? JSONDecoder().decode([String].self, from: Data($0.utf8)) } ?? []
    }

    func stored() throws -> String { String(decoding: try JSONEncoder().encode(digests), as: UTF8.self) }
}

/// What a change of the notes password has to store with the vault's new lock, so that there's never
/// one without the other.
struct SyncKeyRewrapped: Sendable {
    /// Of the account that `wrapped` is for. Both are nil if this device has joined none.
    let joining: SealedJoining?
    let wrapped: String?

    static let notJoined = SyncKeyRewrapped(joining: nil, wrapped: nil)
}

extension SyncRepository {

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

    /// Hold a key until it's known whether the account has it. What an earlier one was for is over.
    static func savePendingKey(_ pending: PendingKey, key: SymmetricKey, in db: Database) throws {
        let stored = try CryptoService.serializeEncryptedJSON(CryptoService.encrypt(pending.syncKey, key: key))
        try discardPendingKey(in: db)
        try db.execute(
            sql: "INSERT INTO sealed_move (id, purpose, pending_key, key_id, generation, made_keys) VALUES (1, ?, ?, ?, ?, ?)",
            arguments: [pending.purpose.rawValue, stored, pending.keyId, pending.generation, pending.made.stored()]
        )
    }

    /// The pending key is about to be sent wrapped anew. Its move goes on as it was.
    static func willSend(_ wrapped: String, ofPending pending: PendingKey, in db: Database) throws {
        try db.execute(
            sql: "UPDATE sealed_move SET made_keys = ? WHERE key_id = ?",
            arguments: [pending.made.adding(wrapped).stored(), pending.keyId]
        )
    }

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

    // MARK: - The key that the server is owed

    func owedKey() throws -> OwedKey? { try db.dbPool.read { try Self.owedKey(in: $0) } }

    static func owedKey(in db: Database) throws -> OwedKey? {
        try Row.fetchOne(db, sql: "SELECT owed_key, owed_over FROM sealed_sync WHERE owed_key IS NOT NULL")
            .map { OwedKey(wrapped: $0["owed_key"], over: $0["owed_over"]) }
    }

    /// Owe the server a new wrapping of the account's key, over the one that this device last knew of.
    /// Throws `vaultBusy` if this device has joined or left an account since that was made.
    static func owe(_ rewrapped: SyncKeyRewrapped, in db: Database) throws {
        guard try joining(in: db) == rewrapped.joining else { throw AppStateError.vaultBusy }
        guard let wrapped = rewrapped.wrapped else { return }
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

    static func forgetOwedKey(in db: Database) throws {
        try db.execute(sql: "UPDATE sealed_sync SET owed_key = NULL, owed_over = NULL")
    }

    /// The wrapped keys of the account that this device has made since it joined, or to join it.
    static func madeKeys(in db: Database) throws -> MadeKeys {
        MadeKeys(stored: try String.fetchOne(db, sql: "SELECT made_keys FROM sealed_sync"))
    }
}
