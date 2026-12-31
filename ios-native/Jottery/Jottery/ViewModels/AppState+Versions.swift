import Foundation

/// Looking at old versions of a note.
extension AppState {

    /// Where to ask for a file: version 1's client, or the account's own once this device has joined
    /// a sealed one. Nil if there's no telling which, or no server.
    func fileServer() async -> (any FileServer)? {
        guard let syncClient, let isJoined = try? syncRepo?.isJoined() else { return nil }
        return isJoined ? try? await syncService?.sealedFiles() : syncClient
    }

    /// Fetch a file of an old version, to look at, if it isn't on this device. It's
    /// stored, and nothing else changes. Never `.fetching`.
    func fetchVersionPicture(_ ref: AttachmentRef) async -> VersionPictureState {
        guard !isReKeying, let attachmentRepo, let key = keyManager.masterKey else { return .unreachable }
        do {
            if try attachmentRepo.hasBlob(id: ref.data) { return .here }
            guard let server = await fileServer() else { return .unreachable }
            let answer = await VaultHealthService.fetchBlob(
                attachmentId: ref.id, blobId: ref.data, client: server, key: key
            )
            // Under a changed key, or none, what came can't be kept
            try requireUnchangedKey(key)
            // A sync may have brought it meanwhile
            if try attachmentRepo.hasBlob(id: ref.data) { return .here }
            switch answer {
            case .fetched(let blob):
                try attachmentRepo.storeFetchedBlob(
                    id: ref.data, mimeType: ref.mimeType, size: ref.size, data: blob, from: server.joining
                )
                return .here
            case .notOnServer: return .notOnServer
            case .unreadable, .failed: return .unreachable
            }
        } catch {
            Log.debug("[Versions] picture \(ref.id) not fetched: \(error)")
            return .unreachable
        }
    }
}
