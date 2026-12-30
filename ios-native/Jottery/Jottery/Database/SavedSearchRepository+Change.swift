import CryptoKit
import Foundation
import GRDB

/// As `NoteRepository.recordChange` and `recordNew`, for a saved search. Searches had no
/// hashes before sealed sync, so on a device that hasn't joined one gets none.
extension SavedSearchRepository {

    func recordChange(
        id: String, key: SymmetricKey?, at now: String = Date().iso8601, in db: Database,
        _ change: (inout SavedSearchRecord) throws -> Void
    ) throws {
        guard let before = try SavedSearchRecord.fetchOne(db, key: id) else { return }
        var after = before
        try change(&after)

        if try SyncRepository.isJoined(in: db) {
            if BodyComparison(key: key).difference(from: before, to: after) == .none { return }
            let isUnsent = before.needsSync || (before.syncHash == nil && before.syncedAt == nil)
            let item = try before.chainItem(isUnsent: isUnsent, key: key, in: db)
            try after.revise(to: Chain.extend(item, with: SyncKeys.newToken()), accepted: item.acceptedToken)
        }
        after.modifiedAt = now
        after.version = before.version.oneMoreOrMost
        after.needsSync = true
        try after.update(db)
    }

    func recordNew(_ search: SavedSearchRecord, in db: Database) throws {
        var made = search
        if try SyncRepository.isJoined(in: db) {
            try made.revise(to: Chain.extend(ChainItem(), with: SyncKeys.newToken()), accepted: nil)
        }
        try made.insert(db)
    }
}
