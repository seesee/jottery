import Foundation

/// What came of asking for an item once more that couldn't be verified.
enum FetchedAgain: Sendable { case stored, notOnServer, failed }

extension SealedSync {
    /// Ask the server for one item or file again. If it is what it says now, it is stored by the same rules as in a pull,
    /// and if not, what is wrong with it now is remembered. Nothing of this device's is lost either way.
    func fetchAgain(_ item: UnverifiedItem) async -> FetchedAgain {
        do {
            try await checkVault()
            // What is here from before is still to be held against the account, by rules that are only for that
            guard try !store.read(SyncRepository.isComparing) else { return .failed }
            let key = ItemKey(kind: item.kind, id: item.id)
            let result = try await item.kind == HeldBackItem.file ? fetchFile(key) : fetch(key, of: item.noteId)
            await tell()
            return result
        } catch {
            Log.debug("[Sync] could not fetch an item again: \(type(of: error))")
            return .failed
        }
    }

    private func fetchFile(_ key: ItemKey) async throws -> FetchedAgain {
        guard let named = try store.read(lackingFiles).first(where: { $0.ref.id == key.id }) else { return .failed }
        absentFiles.remove(key.id)
        if try await fetch(named.ref, for: named.noteIds) { return .stored }
        // It was there, and is no better than before
        if try await client.hasFile(id: key.id) { return .failed }
        try store.write { try SyncRepository.clearUnopened(kind: key.kind, id: key.id, in: $0) }
        return .notOnServer
    }

    private func fetch(_ key: ItemKey, of noteId: String?) async throws -> FetchedAgain {
        let found: SealedItem
        do { found = try await client.item(kind: key.kind, id: key.id) } catch SealedSyncError.notFound {
            try store.write { try SyncRepository.clearUnopened(kind: key.kind, id: key.id, in: $0) }
            return .notOnServer
        }
        switch open(found) {
        case .unknown: return .failed
        case .refused(let reason):
            _ = try store.write { try record(key, of: found.noteId ?? noteId, rev: found.rev, reason, in: $0) }
            return .failed
        case .opened(let body):
            await store.surroundings.saveUnsavedText()
            add(try store.write { db in
                var arrivals = self.arrivals(in: db)
                try arrivals.apply(kind: key.kind, id: key.id, body)
                try SyncRepository.clearUnopened(kind: key.kind, id: key.id, in: db)
                return arrivals.effects
            })
            if case .note(let note) = body { note.attachments.forEach { absentFiles.remove($0.id) } }
            return .stored
        }
    }
}
