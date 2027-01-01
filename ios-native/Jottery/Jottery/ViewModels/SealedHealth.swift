import Foundation

/// What Vault Health shows of a sealed account besides its own scan: what couldn't be verified, what the server doesn't
/// take, and notes that it lost. The web client's `sealedHealth.ts`.
struct SealedHealth: Equatable {
    struct Row: Equatable, Identifiable {
        let kind, id: String
        /// Of the note that it is, or is a version of, if this device can show that.
        var title: String?
        let reason: AccountText
        /// What its buttons are about, if it has any.
        var item: UnverifiedItem?

        var canReplace: Bool { item.map { [NoteRecord.kind, SavedSearchRepository.SavedSearchRecord.kind].contains($0.kind) && !$0.rev.isEmpty } ?? false }
    }

    var unverified: [Row] = []
    /// By reason, as one reason often holds back many.
    var held: [(reason: AccountText, rows: [Row])] = []
    var lost: [(id: String, title: String?)] = []
    /// That there was no room to list.
    var more = 0
    /// This device's copy of something is to go in the place of the server's, and hasn't yet.
    var isReplacing = false

    var isEmpty: Bool { unverified.isEmpty && held.isEmpty && lost.isEmpty && more == 0 }

    static func == (one: SealedHealth, other: SealedHealth) -> Bool {
        one.unverified == other.unverified && one.more == other.more && one.isReplacing == other.isReplacing
            && one.held.elementsEqual(other.held) { $0.reason == $1.reason && $0.rows == $1.rows }
            && one.lost.elementsEqual(other.lost) { $0.id == $1.id && $0.title == $1.title }
    }
}

extension SyncedAccount {
    /// As it is stored now. Nil if that can't be read.
    func health() -> SealedHealth? {
        _ = counts
        guard !app.isLocked, let repository = app.syncRepo else { return SealedHealth() }
        let titles = Dictionary((app.notes + app.archivedNotes).map { ($0.id, $0.title) }, uniquingKeysWith: { first, _ in first })
        func row(_ kind: String, _ id: String, of noteId: String?, _ reason: AccountText, _ item: UnverifiedItem? = nil) -> SealedHealth.Row {
            SealedHealth.Row(kind: kind, id: id, title: titles[kind == NoteRecord.kind ? id : noteId ?? ""], reason: reason, item: item)
        }
        do {
            let isJoined = try repository.isJoined()
            var health = SealedHealth()
            // One that this device's copy is about to replace is settled, until a sync says otherwise
            let items = try repository.unverifiedItems()
            health.isReplacing = items.contains(where: \.isReplaced)
            health.unverified = items.filter { !$0.isReplaced }
                .map { row($0.kind, $0.id, of: $0.noteId, $0.text, isJoined ? $0 : nil) }
            for held in try repository.heldBackItems() {
                let row = row(held.kind, held.id, of: nil, held.text)
                if let index = health.held.firstIndex(where: { $0.reason == row.reason }) {
                    health.held[index].rows.append(row)
                } else {
                    health.held.append((row.reason, [row]))
                }
            }
            health.lost = lostNotes.sorted().map { ($0, titles[$0]) }
            health.more = unrecorded
            return health
        } catch {
            Log.debug("[Account] could not read what isn't in step: \(error)")
            return nil
        }
    }

    /// What to say about it then.
    func fetchAgain(_ item: UnverifiedItem) async -> AccountText {
        guard let service = app.syncService else { return .healthNotFetched }
        let result = await inTurnSoon({ await service.fetchAgain(item) }, isBusy: { $0 == nil })
        if result == .stored, item.kind == HeldBackItem.file { noLongerLacks(item.id) }
        countOutOfStep()
        // Its text may differ from the one here, which then goes up
        app.scheduleAutoSync()
        return switch result {
        case .stored: .healthFetched
        case .notOnServer: .healthNotOnServer
        case .failed, nil: .healthNotFetched
        }
    }

    /// Have the next sync put this device's copy in the place of the server's.
    func replace(_ item: UnverifiedItem) -> AccountText {
        guard let key = app.keyManager.masterKey, let repository = app.syncRepo else { return .healthNoCopy }
        do {
            guard try repository.replaceWithOwn(item, key: key) else { return .healthNoCopy }
        } catch {
            return Self.reason(error).title
        }
        countOutOfStep()
        app.scheduleAutoSync()
        return .healthReplaced
    }
}
