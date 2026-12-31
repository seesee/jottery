import CryptoKit
import Foundation

/// The server's files, for what asks for one outside a sync: the vault's health, restoring a
/// version and looking at one. Version 1's client is one, and once this device has joined a sealed
/// account, `SealedFiles` is, as version 1 of the protocol then has no files.
protocol FileServer: Sendable {
    /// The account that has the files, if it's a sealed one.
    var joining: SealedJoining? { get }
    /// Ask for a file. Never throws, and stores nothing. It comes as this device stores it.
    func fetchBlob(id: String, key: SymmetricKey) async -> VaultHealthService.BlobFetch
    /// Throws if the server can't say.
    func hasFile(id: String) async throws -> Bool
    /// `blob` is the file as this device stores it.
    func send(_ blob: Data, id: String, key: SymmetricKey) async throws
}

extension SyncClient: FileServer {
    nonisolated var joining: SealedJoining? { nil }

    func fetchBlob(id: String, key: SymmetricKey) async -> VaultHealthService.BlobFetch {
        let response: SyncAttachment?
        do {
            response = try await fetchAttachment(id: id)
        } catch {
            Log.debug("[VaultHealth] Couldn't fetch attachment \(id): \(error)")
            return .failed
        }
        guard let response else { return .notOnServer }
        guard response.id == id, let blob = Data(base64Encoded: response.data),
              await VaultHealthService.opens(blob, key: key) else {
            return .unreadable
        }
        return .fetched(blob)
    }

    func hasFile(id: String) async throws -> Bool { try await hasAttachment(id: id) }

    func send(_ blob: Data, id: String, key: SymmetricKey) async throws {
        _ = try await push(SyncPushRequest(
            notes: [], attachments: [SyncAttachment(id: id, data: blob.base64EncodedString())], versions: []
        ))
    }
}

struct SealedFiles: FileServer {
    let client: SealedClient
    let joining: SealedJoining?

    func fetchBlob(id: String, key: SymmetricKey) async -> VaultHealthService.BlobFetch {
        do {
            return .fetched(try Self.blob(of: try await client.file(id: id), key: key))
        } catch SealedSyncError.notFound {
            return .notOnServer
        } catch SealedSyncError.unverifiedFile, SealedSyncError.notSendable {
            return .unreadable
        } catch {
            return .failed
        }
    }

    func hasFile(id: String) async throws -> Bool { try await client.hasFile(id: id) }

    func send(_ blob: Data, id: String, key: SymmetricKey) async throws {
        try await client.putFile(id: id) { try Self.contents(of: blob, key: key) }
    }

    /// A file as this device stores it.
    static func blob(of contents: Data, key: SymmetricKey) throws -> Data {
        Data(try CryptoService.serializeEncryptedJSON(CryptoService.encrypt(contents, key: key)).utf8)
    }

    static func contents(of blob: Data, key: SymmetricKey) throws -> Data {
        try CryptoService.decrypt(CryptoService.parseEncryptedJSON(String(decoding: blob, as: UTF8.self)), key: key)
    }
}
