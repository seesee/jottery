import Foundation

/// How a device that is being connected gets into the account. One from before sealed sync shares its master key with
/// every device. A sealed one has a key of its own, and each device keeps its master key to itself
/// (docs/superpowers/specs/2026-12-30-sealed-sync-design.md, "Joining").
enum WayIn: Equatable, Sendable {
    /// With the account's master key, as ever.
    case masterKey
    /// With the key of a sealed account.
    case syncKey
    /// The account is empty, and this device gives it its first key.
    case firstKey

    /// Ask which, before anything is stored here. Whatever keeps the server from saying so, the old way is taken: a sealed
    /// account refuses that, and nothing is stored then either. Throws `SealedDataError` if the account is sealed and the
    /// notes password doesn't open its key.
    static func find(_ client: SealedClient, userId: String, notesPassword: String) async throws -> WayIn {
        let vault: SealedVault
        do { vault = try await client.vault() } catch {
            Log.debug("[Connect] the server doesn't say how the account is kept: \(error)")
            return .masterKey
        }
        switch vault.state {
        case .empty where vault.sealedSync: return .firstKey
        case .empty, .legacy: return .masterKey
        case .ready:
            guard let key = vault.key else { throw SealedDataError.unsupportedKey }
            _ = try await SealedVaultService.unwrapSyncKey(
                key.wrapped, password: notesPassword, userId: userId, generation: vault.generation
            )
            return .syncKey
        }
    }
}
