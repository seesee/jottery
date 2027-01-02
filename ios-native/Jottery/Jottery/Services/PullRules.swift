/// What a client does with one pulled item. The rows are shared with the other
/// clients through docs/sync-rules-fixture.json, and are numbered as there: the
/// first that matches wins, so their order matters.
///
/// A chain lists revisions newest first and starts with the item's own token.
enum PullRules {
    /// `isJoining`: this device's first pull of a sealed account. Only row 15 is otherwise then.
    // No case here takes every local state, save for row 1, so a new one fails to compile until it has a row
    static func decide(local: LocalItem, remote: RemoteItem, isJoining: Bool = false) -> PullAction {
        switch (local, remote) {
        case (_, .unverified):
            return .report // 1

        case (.none, .absent), (.none, .gone):
            return .ignore // 2
        case (.none, .live):
            return .take // 3

        case (.deleted, .absent), (.deleted, .gone):
            return .ignore // 4
        case let (.deleted(token, chain), .live(remoteToken, remoteChain)):
            // Built on the deletion, so newer than it, even if the deletion's chain holds it too
            if remoteChain.contains(token) { return .take } // 5
            if chain.contains(remoteToken) { return .resendDeletion } // 6
            return .take // 7

        // A missing item means nothing, so it never deletes
        case let (.live(_, _, unsent, onlyBinned, deletedElsewhere), .absent):
            return whenBehind(deletedElsewhere, unsentEdit: unsentEdit(unsent, onlyBinned)) // 8, 9

        case let (.live(token, chain, unsent, onlyBinned, deletedElsewhere), .live(remoteToken, remoteChain)):
            if token == remoteToken {
                // A bin, pin or flag from before tokens may differ under an equal hash
                return unsent ? .ignore : .take // 10, 11
            }
            // Newer is tested first: chains from before tokens can each hold the other's revision
            if holds(remoteChain, token) { return .take } // 12
            if chain.contains(remoteToken) {
                // Version 1 settled that deletion long ago, so nobody sends it again, and this device's bin would
                // later delete the account's note. Not if the person put it there themselves
                if isJoining, deletedElsewhere, !unsent { return .take } // 15
                return whenBehind(deletedElsewhere, unsentEdit: unsentEdit(unsent, onlyBinned)) // 15, 16
            }
            return unsent ? .conflict : .take // 19, 20

        case let (.live(token, chain, unsent, onlyBinned, deletedElsewhere), .gone(remoteToken, remoteChain)):
            if token == remoteToken { return .ignore } // 11
            let unsentEdit = unsentEdit(unsent, onlyBinned)
            if holds(remoteChain, token) { return unsentEdit ? .rebase : .delete } // 13, 14
            if chain.contains(remoteToken) {
                return whenBehind(deletedElsewhere, unsentEdit: unsentEdit) // 15, 16
            }
            return unsentEdit ? .rebase : .delete // 17, 18
        }
    }

    /// The one exception to row 19: two notes that differ in nothing but their dates and chains leave nothing to choose
    /// between, so the server's is taken and nobody is asked. What this client doesn't know in them counts too. Both are
    /// as they'd be sent, and one that couldn't be is like no other.
    static func isSameNote(_ own: NoteBody, _ theirs: NoteBody) -> Bool {
        var dated = own
        (dated.createdAt, dated.modifiedAt, dated.version) = (theirs.createdAt, theirs.modifiedAt, theirs.version)
        (dated.archivedAt, dated.lockedAt, dated.deletedAt) = (theirs.archivedAt, theirs.lockedAt, theirs.deletedAt)
        (dated.contentHash, dated.parentHash, dated.hashChain) = (theirs.contentHash, theirs.parentHash, theirs.hashChain)
        // By their bytes, as text in a body is never normalised
        guard let mine = try? SealedBody.note(dated).write(), let other = try? SealedBody.note(theirs).write() else { return false }
        return mine == other
    }

    enum Keeping { case not, underItsToken, underNewToken }

    /// Whether the other side of a conflict goes into the history as the server's item replaces it, or ends the conflict, without
    /// the person's choice. It may be nowhere else, unless that item was built on it: then a device knew it. But if its token
    /// stood for two states, that device may have known only the other. `isElsewhere`: what it has is in the note, in the
    /// server's item or in the history.
    static func keeping(
        otherSide: String?, stoodForTwo: Bool, under chain: [String], isElsewhere: @autoclosure () throws -> Bool
    ) rethrows -> Keeping {
        if stoodForTwo { return try isElsewhere() ? .not : .underNewToken }
        return holds(chain, otherSide) ? .not : .underItsToken
    }

    /// An unsent edit beats a deletion; putting the note in the bin, if that is
    /// all, doesn't. Taking it out again is an edit, or a note just restored
    /// would be deleted.
    private static func unsentEdit(_ unsent: Bool, _ onlyBinned: Bool) -> Bool {
        unsent && !onlyBinned
    }

    /// What to do when the server is behind. A note held only because another
    /// device deleted it isn't sent back: that device sends the deletion again,
    /// and this one may hold the note because its guard against mass deletion
    /// doubted it.
    private static func whenBehind(_ deletedElsewhere: Bool, unsentEdit: Bool) -> PullAction {
        deletedElsewhere && !unsentEdit ? .ignore : .push
    }

    /// A missing token is never in a chain.
    private static func holds(_ chain: [String], _ token: String?) -> Bool {
        token.map(chain.contains) ?? false
    }
}

/// What this device holds of the item.
enum LocalItem: Equatable, Sendable {
    case none
    case live(token: String?, chain: [String], unsent: Bool, onlyBinned: Bool, deletedElsewhere: Bool)
    /// This device deleted it for good.
    case deleted(token: String, chain: [String])
}

/// The pulled item.
enum RemoteItem: Equatable, Sendable {
    /// It didn't open or validate.
    case unverified
    /// Only after a complete pull, when joining.
    case absent
    case live(token: String, chain: [String])
    case gone(token: String, chain: [String])
}

enum PullAction: String, Decodable, CaseIterable, Sendable {
    /// Nothing to do.
    case ignore
    /// Keep the local copy and tell the user.
    case report
    /// Store the server's copy.
    case take
    /// Keep the local copy and mark it unsent.
    case push
    case conflict
    /// Carry out the deletion, by the client's own rules.
    case delete
    /// Put the unsent edit on top of the deletion, then push.
    case rebase
    case resendDeletion
}

extension LocalItem: Decodable {
    private enum CodingKeys: String, CodingKey {
        case state, token, chain, unsent, onlyBinned, deletedElsewhere
    }

    private enum State: String, Decodable {
        case none, live, deleted
    }

    init(from decoder: any Decoder) throws {
        let values = try decoder.container(keyedBy: CodingKeys.self)
        switch try values.decode(State.self, forKey: .state) {
        case .none:
            self = .none
        case .live:
            self = .live(
                // Not decodeIfPresent: the token may be null but not missing
                token: try values.decode(String?.self, forKey: .token),
                chain: try values.decode([String].self, forKey: .chain),
                unsent: try values.decode(Bool.self, forKey: .unsent),
                onlyBinned: try values.decode(Bool.self, forKey: .onlyBinned),
                deletedElsewhere: try values.decode(Bool.self, forKey: .deletedElsewhere))
        case .deleted:
            self = .deleted(
                token: try values.decode(String.self, forKey: .token),
                chain: try values.decode([String].self, forKey: .chain))
        }
    }
}

extension RemoteItem: Decodable {
    private enum CodingKeys: String, CodingKey {
        case state, token, chain
    }

    private enum State: String, Decodable {
        case unverified, absent, live, gone
    }

    init(from decoder: any Decoder) throws {
        let values = try decoder.container(keyedBy: CodingKeys.self)
        switch try values.decode(State.self, forKey: .state) {
        case .unverified:
            self = .unverified
        case .absent:
            self = .absent
        case .live:
            self = .live(
                token: try values.decode(String.self, forKey: .token),
                chain: try values.decode([String].self, forKey: .chain))
        case .gone:
            self = .gone(
                token: try values.decode(String.self, forKey: .token),
                chain: try values.decode([String].self, forKey: .chain))
        }
    }
}
