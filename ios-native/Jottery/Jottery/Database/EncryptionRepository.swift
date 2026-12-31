import Foundation
import GRDB

/// Reads and writes encryption metadata (salt, iterations, algorithm).
struct EncryptionRepository: Sendable {

    let db: DatabaseManager

    /// Fetch the encryption metadata (returns nil if vault not set up).
    func get() throws -> EncryptionMetadata? {
        try db.dbPool.read { db in
            try EncryptionMetadata.fetchOne(db, key: 1)
        }
    }

    /// Store encryption metadata for a new vault.
    func store(_ metadata: EncryptionMetadata) throws {
        try db.dbPool.write { db in
            try metadata.save(db)
        }
    }

    /// Check if a vault has been set up.
    func isVaultSetUp() throws -> Bool {
        try get() != nil
    }

    /// Save envelope encryption metadata, clearing legacy salt/iterations.
    ///
    /// The wrapped key and its verification token go together. A wrapped key
    /// saved without its token, by being killed between two writes, leaves a
    /// vault that says wrong password for ever.
    /// With `replacedSalt`, only if the vault still has that one: with another, it has another key or
    /// password by now, and this would lock it for good.
    func saveEnvelope(envelopeVersion: Int, deviceSalt: String,
                      localWrappedMaster: String, wrappingKdfVersion: Int, verification: String,
                      replacing replacedSalt: String? = nil) throws {
        try db.dbPool.write { db in
            try db.execute(sql: """
                UPDATE encryption_metadata
                SET envelope_version = ?, device_salt = ?,
                    local_wrapped_master = ?, wrapping_kdf_version = ?,
                    salt = '', iterations = 0, verification = ?
                WHERE id = 1 AND salt = ifnull(?, salt)
            """, arguments: [
                envelopeVersion, deviceSalt, localWrappedMaster, wrappingKdfVersion, verification, replacedSalt,
            ])
            if db.changesCount == 0, replacedSalt != nil { throw AppStateError.vaultBusy }
        }
    }
}
