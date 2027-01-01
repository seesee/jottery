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
    /// Digests of those that were owed before and never answered. The server may have got one.
    let earlier: [String]

    func isSame(as other: String) -> Bool { wrapped.hasSameBytes(as: other) }
    func isEarlier(_ other: String) -> Bool { earlier.contains(Self.digest(of: other)) }

    static func digest(of wrapped: String) -> String { Data(SHA256.hash(data: Data(wrapped.utf8))).base64EncodedString() }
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
            sql: "INSERT INTO sealed_move (id, purpose, pending_key, key_id, generation) VALUES (1, ?, ?, ?, ?)",
            arguments: [pending.purpose.rawValue, stored, pending.keyId, pending.generation]
        )
    }

    /// Throws if `key` isn't the vault's.
    func pendingKey(key: SymmetricKey) throws -> PendingKey? {
        try db.dbPool.read { try Self.pendingKey(key: key, in: $0) }
    }

    static func pendingKey(key: SymmetricKey, in db: Database) throws -> PendingKey? {
        guard let row = try Row.fetchOne(db, sql: "SELECT purpose, pending_key, key_id, generation FROM sealed_move"),
              let purpose = PendingKey.Purpose(rawValue: row["purpose"]) else { return nil }
        return PendingKey(
            purpose: purpose, syncKey: try CryptoService.decrypt(CryptoService.parseEncryptedJSON(row["pending_key"]), key: key),
            keyId: row["key_id"], generation: row["generation"]
        )
    }

    /// With the record of the move that it was for.
    static func discardPendingKey(in db: Database) throws {
        try db.execute(sql: "DELETE FROM sealed_move; DELETE FROM sealed_move_items;")
    }

    // MARK: - The key that the server is owed

    func owedKey() throws -> OwedKey? { try db.dbPool.read { try Self.owedKey(in: $0) } }

    static func owedKey(in db: Database) throws -> OwedKey? {
        guard let row = try Row.fetchOne(
            db, sql: "SELECT owed_key, owed_over, owed_before FROM sealed_sync WHERE owed_key IS NOT NULL"
        ) else { return nil }
        let earlier = (row["owed_before"] as String?).flatMap { try? JSONDecoder().decode([String].self, from: Data($0.utf8)) }
        return OwedKey(wrapped: row["owed_key"], over: row["owed_over"], earlier: earlier ?? [])
    }

    /// Owe the server a new wrapping of the account's key, over the one that this device last knew of.
    /// Throws `vaultBusy` if this device has joined or left an account since that was made.
    static func owe(_ rewrapped: SyncKeyRewrapped, in db: Database) throws {
        guard try joining(in: db) == rewrapped.joining else { throw AppStateError.vaultBusy }
        guard let wrapped = rewrapped.wrapped else { return }
        let waiting = try owedKey(in: db)
        try setOwed(OwedKey(
            wrapped: wrapped,
            // One that waits hasn't gone over anything that was written later, and neither may this
            over: try waiting.map(\.over) ?? keyUpdatedAt(in: db),
            earlier: waiting.map { $0.earlier + [OwedKey.digest(of: $0.wrapped)] } ?? []
        ), in: db)
    }

    /// Whether the server took this very text from this device, as the last one.
    static func hasSent(_ wrapped: String, in db: Database) throws -> Bool {
        try String.fetchOne(db, sql: "SELECT sent_key FROM sealed_sync") == OwedKey.digest(of: wrapped)
    }

    static func setOwed(_ owed: OwedKey?, in db: Database) throws {
        let earlier = try owed.map { String(decoding: try JSONEncoder().encode($0.earlier), as: UTF8.self) }
        try db.execute(
            sql: "UPDATE sealed_sync SET owed_key = ?, owed_over = ?, owed_before = ?",
            arguments: [owed?.wrapped, owed?.over, earlier]
        )
    }
}
