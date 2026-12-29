import Foundation

/// Looking at old versions of a note.
extension AppState {

    /// Fetch a file of an old version, to look at, if it isn't on this device. It's
    /// stored, and nothing else changes. Never `.fetching`.
    func fetchVersionPicture(_ ref: AttachmentRef) async -> VersionPictureState {
        guard !isReKeying, let attachmentRepo, let key = keyManager.masterKey else { return .unreachable }
        do {
            if try attachmentRepo.hasBlob(id: ref.data) { return .here }
            guard let syncClient else { return .unreachable }
            let answer = await VaultHealthService.fetchBlob(
                attachmentId: ref.id, blobId: ref.data, client: syncClient, key: key
            )
            // Under a changed key, or none, what came can't be kept
            try requireUnchangedKey(key)
            // A sync may have brought it meanwhile
            if try attachmentRepo.hasBlob(id: ref.data) { return .here }
            switch answer {
            case .fetched(let blob):
                try attachmentRepo.storeBlob(
                    id: ref.data, mimeType: ref.mimeType, size: ref.size, data: blob, uploaded: true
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
