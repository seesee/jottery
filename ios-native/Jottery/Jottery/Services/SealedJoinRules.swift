import Foundation

/// What a device decides when it joins a sealed account with notes from before: which token an
/// old item gets, what goes up after the pull, what becomes of a deletion that was still waiting,
/// and what the account is to this device in the first place. docs/sealed-join-fixture.json is
/// the contract with the other clients, and says why.
///
/// Everything here is pure. The random part, a new token, is an argument: make it with
/// `SyncKeys.newToken()`.
///
/// Nothing calls this until sealed sync is switched on
/// (docs/superpowers/plans/2026-12-30-sealed-sync-0-roadmap.md).
enum SealedJoinRules {

    // MARK: - Types

    /// An item from before, as far as its token goes.
    struct OldItem: Sendable {
        /// For a deletion, that of what was deleted.
        let kind: BodyItem.Kind
        /// Of a version, its key.
        let id: String
        /// As it is stored: when a note or a search was modified, a version made, or something
        /// deleted.
        let date: String
        let contentHash: String?
    }

    /// A note or a search once the pull from the beginning has got to its end.
    struct PulledOver: Sendable {
        let unsent: Bool
        /// Putting it in the bin is its only unsent change.
        let onlyBinned: Bool
        /// This device carried out another's deletion, and still holds it in the bin.
        let deletedElsewhere: Bool
        /// The pull had something under its kind and id: the item, its deletion, or one that
        /// couldn't be verified.
        let brought: Bool
    }

    enum AfterPull: String, Decodable, CaseIterable, Sendable { case upload, leave }

    /// What the server has of something that this device deleted.
    enum ServerItem: Sendable {
        /// `chain` starts with the item's own token.
        case live(modifiedAt: String, chain: [String])
        case gone
        case unverified
        /// Only after a complete pull.
        case absent
    }

    enum OldDeletion: Equatable, Sendable {
        /// Its chain starts with its token.
        case send(chain: [String])
        /// Forget it, and treat the server's item like any other that is new here.
        case drop
    }

    /// What this device knows of the account.
    struct Device: Decodable, Sendable {
        /// Whether this device has ever synced this account, in either way.
        let hasSynced: Bool
        /// Of the sealed copy that it has joined.
        let generation: Int?
        let keyId: String?
        /// The highest ever seen for this account, 0 for none.
        let highestGeneration: Int
        /// Of the key that a move of this device saved.
        let pendingKeyId: String?
    }

    enum Situation: String, Decodable, CaseIterable, Sendable {
        /// No version 2.
        case oldServer
        /// Put back from a backup, or made up: send nothing.
        case lowerGeneration
        /// This device's move went through, and it didn't hear.
        case committed
        case current
        case needsKey
        case needsUpgrade
        /// Emptied since this device synced it.
        case serverEmpty
        case newAccount
    }

    // MARK: - Dates from before

    /// A date of version 1, in the one way that all clients write it in a body: in UTC, to the
    /// nanosecond, with no decimals, three, six or nine. Without a timezone it is in UTC. Nil for
    /// one that not every client would read as the same time.
    static func readOldDate(_ stored: String?) -> String? {
        // A day, perhaps with a time to the minute, the second or a part of one, and perhaps a timezone.
        // White space around it and before the timezone is passed over, and decimals after the ninth, as all three
        // clients do in a stored date. Which characters are white space is written out: \s is another set in each client
        let parts = #/
            [\t-\r\ \u{a0}\u{1680}\u{2000}\u{2001}\u{2002}-\u{200a}\u{202f}\u{205f}\u{3000}]* ([0-9]{4}-[0-9]{2}-[0-9]{2})
            (?: [Tt\ ] ([0-9]{2}:[0-9]{2}) (?: (:[0-9]{2}) (?: \. ([0-9]{1,9}) [0-9]* )? )?
                (?: [\t-\r\ \u{a0}\u{1680}\u{2000}\u{2001}\u{2002}-\u{200a}\u{202f}\u{205f}\u{3000}]* (?: [Zz] | ([+\-][0-9]{2}) :? ([0-9]{2}) ) )? )?
            [\t-\r\ \u{a0}\u{1680}\u{2000}\u{2001}\u{2002}-\u{200a}\u{202f}\u{205f}\u{3000}]*
        /#.matchingSemantics(.unicodeScalar) // or a CR and an LF would be one character
        guard let (_, day, time, seconds, fraction, hours, minutes) = stored?.wholeMatch(of: parts)?.output else { return nil }
        let second = "\(day)T\(time ?? "00:00")\(seconds ?? ":00")\(hours ?? "+00"):\(minutes ?? "00")"
        guard FieldRules.isDate(second), let inUTC = FieldRules.canonicalDate(from: second) else { return nil }

        var decimals = String(fraction ?? "").padding(toLength: 9, withPad: "0", startingAt: 0)
        while decimals.hasSuffix("000") { decimals.removeLast(3) }
        return inUTC.prefix(19) + (decimals.isEmpty ? "" : ".\(decimals)") + "Z"
    }

    /// Whether one date from `readOldDate` is later than another, to the nanosecond.
    private static func isLater(_ date: String, than other: String) -> Bool {
        func sortable(_ read: String) -> String {
            let decimals = String(read.dropFirst(20).dropLast())
            return read.prefix(19) + decimals.padding(toLength: 9, withPad: "0", startingAt: 0)
        }
        return sortable(date) > sortable(other)
    }

    // MARK: - Before the pull

    /// One that could be sent. Version 1 let any text through.
    static func realToken(_ value: String?) -> String? {
        value.flatMap { FieldRules.isToken($0) ? $0 : nil }
    }

    /// The token for an item from before that has no hash, or nil: it keeps its own. Every device
    /// makes the same, and so does the one that moves the account. Nil as well if no token can be
    /// made, as from a date with a line feed.
    static func tokenBeforeJoining(_ item: OldItem, keys: SyncKeys) -> String? {
        guard realToken(item.contentHash) == nil else { return nil }
        return try? keys.legacyToken(kind: item.kind.rawValue, id: item.id, stored: item.date)
    }

    /// What an item gets before the first pull, or nil. An unsent one gets the new token, as a
    /// change from before may not have moved its hash, and the pull would then take the server's
    /// copy. `chain` is what the item has now; its own hash is taken from `item`.
    static func prepareToJoin(
        _ item: OldItem, chain: ChainItem, unsent: Bool, newToken: String, keys: SyncKeys
    ) -> Revision? {
        guard unsent else { return nil }
        return Chain.extend(known(item, chain, keys: keys), with: newToken)
    }

    /// The chain of an item from before, as far as it can be one.
    private static func known(_ item: OldItem, _ chain: ChainItem, keys: SyncKeys) -> ChainItem {
        ChainItem(
            contentHash: token(of: item, keys: keys), parentHash: realToken(chain.parentHash),
            hashChain: chain.hashChain?.filter(FieldRules.isToken), acceptedToken: realToken(chain.acceptedToken)
        )
    }

    private static func token(of item: OldItem, keys: SyncKeys) -> String? {
        realToken(item.contentHash) ?? tokenBeforeJoining(item, keys: keys)
    }

    /// The same for this side of a conflict that the device brings along, if it has the token of `otherSide` or has that in
    /// its chain. Nil if not. `itsChain`: nil if the conflict doesn't say, and this side's is taken for it.
    static func prepareSide(
        _ item: OldItem, chain: ChainItem, against otherSide: OldItem, itsChain: [String]?, newToken: String, keys: SyncKeys
    ) -> (revision: Revision, acceptedToken: String?)? {
        guard let token = token(of: otherSide, keys: keys) else { return nil }
        let held = known(item, chain, keys: keys)
        let theirs = [token] + (itsChain ?? Chain.repair(held)).filter { FieldRules.isToken($0) && $0 != token }
        return Chain.apart(held, from: theirs, with: newToken)
    }

    // MARK: - After the pull

    /// Whether a note or a search goes up, once the pull from the beginning has got to its end.
    static func afterFullPull(_ item: PulledOver) -> AfterPull {
        guard !item.brought else { return .leave } // decided as it came
        // Its token and chain say nothing about an item that the server doesn't have
        let local = LocalItem.live(
            token: nil, chain: [], unsent: item.unsent, onlyBinned: item.onlyBinned, deletedElsewhere: item.deletedElsewhere
        )
        return PullRules.decide(local: local, remote: .absent) == .push ? .upload : .leave
    }

    /// What becomes of a deletion that waited to be sent when this device joined, and so has no
    /// token. `kind` is that of what was deleted, and `deletedAt` is as it is stored.
    static func settleOldDeletion(
        kind: BodyItem.Kind, id: String, deletedAt: String, server: ServerItem, keys: SyncKeys
    ) -> OldDeletion {
        let item = OldItem(kind: kind, id: id, date: deletedAt, contentHash: nil)
        // When in doubt the item stays: a deletion can be made again
        guard let deleted = readOldDate(deletedAt), let own = tokenBeforeJoining(item, keys: keys) else { return .drop }
        switch server {
        case .gone, .unverified:
            return .drop
        case .absent:
            return .send(chain: [own])
        case .live(let modifiedAt, let chain):
            guard let modified = readOldDate(modifiedAt), !isLater(modified, than: deleted) else { return .drop }
            return .send(chain: Chain.repair(ChainItem(contentHash: own, hashChain: chain)))
        }
    }

    // MARK: - What the account is

    /// What the account is to this device. The first that fits wins, so their order matters.
    /// `vault` is nil for a server without version 2 that still accepts this device.
    static func situation(vault: SealedVault?, device: Device) -> Situation {
        guard let vault else { return .oldServer }
        guard vault.generation >= max(device.highestGeneration, device.generation ?? 0) else { return .lowerGeneration }
        switch vault.state {
        case .ready:
            if let id = vault.key?.id, id == device.pendingKeyId { return .committed }
            return vault.generation == device.generation && vault.key?.id == device.keyId ? .current : .needsKey
        case .legacy:
            return .needsUpgrade
        case .empty:
            return device.hasSynced ? .serverEmpty : .newAccount
        }
    }
}
