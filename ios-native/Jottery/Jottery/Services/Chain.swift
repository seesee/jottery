import Foundation

/// An item's own sync state, which its chain is made from.
struct ChainItem: Sendable {
    var contentHash: String?
    var parentHash: String?
    var hashChain: [String]?
    /// The last token a server accepted, or that was taken from one.
    var acceptedToken: String?
}

/// An item's new token, and where it stands.
struct Revision: Sendable, Equatable {
    let contentHash: String
    let parentHash: String?
    let hashChain: [String]
}

/// Revision chains: what a change to a note or a search does to them, and what
/// to do with a version that arrives. docs/sealed-chain-fixture.json is the
/// contract with the other clients, and says why.
///
/// Everything here is pure. The random part, a new token, is an argument: make
/// it with `SyncKeys.newToken()`. Tokens are ASCII, so `==` compares them as
/// they are written.
///
/// Changes go through it on a device that has joined a sealed account
/// (`NoteRepository.recordChange`), which none can yet
/// (docs/superpowers/plans/2026-12-30-sealed-sync-0-roadmap.md).
enum Chain {
    /// The most entries a stored chain has, the item's own token included.
    static let maxLength = CryptoService.maxHashChainLength

    /// An empty token is none.
    private static func token(_ value: String?) -> String? {
        value?.isEmpty == true ? nil : value
    }

    /// Cut to the newest, except that the accepted token always stays: without
    /// it, the next push is a conflict.
    private static func cut(_ chain: [String], keeping accepted: String?) -> [String] {
        var kept = Array(chain.prefix(maxLength))
        if let accepted, chain.contains(accepted), !kept.contains(accepted) {
            kept[maxLength - 1] = accepted
        }
        return kept
    }

    /// The item's chain as it should be: its own hash first, and what it was
    /// built on somewhere in it.
    static func repair(_ item: ChainItem) -> [String] {
        let own = token(item.contentHash)
        let accepted = token(item.acceptedToken)
        let rest = (item.hashChain ?? []).filter { !$0.isEmpty && $0 != own }
        var chain = own.map { [$0] } ?? []
        for case let lacking? in [accepted, token(item.parentHash)]
        where !chain.contains(lacking) && !rest.contains(lacking) {
            chain.append(lacking)
        }
        return cut(chain + rest, keeping: accepted)
    }

    /// The item after a change, or as its deletion.
    static func extend(_ item: ChainItem, with newToken: String) -> Revision {
        Revision(
            contentHash: newToken,
            parentHash: token(item.contentHash),
            hashChain: cut([newToken] + repair(item), keeping: token(item.acceptedToken))
        )
    }

    /// The item on top of the server's chain: a settled conflict, or an edit
    /// that outlives a deletion.
    static func place(_ item: ChainItem, on remoteChain: [String], with newToken: String) -> Revision {
        let accepted = token(item.acceptedToken)
        var chain = [newToken] + remoteChain
        // Another device may hold it, and what the user kept was made knowing it
        if let accepted, !chain.contains(accepted) {
            chain.append(accepted)
        }
        return Revision(
            contentHash: newToken,
            parentHash: remoteChain.first,
            hashChain: cut(chain, keeping: accepted)
        )
    }

    enum VersionAction: String, Decodable, CaseIterable, Sendable {
        case store
        /// It is held already.
        case ignore
        /// The held one gets a new UUID and is unsent, and the pulled one is stored.
        case storeAndRename
    }

    /// What to do with a pulled version, given the one held under its id. One
    /// held without a hash is renamed: give it its legacy token first, or the
    /// history may show the same state twice.
    static func resolveVersion(
        held: (id: String, contentHash: String?)?, pulled: (id: String, contentHash: String)
    ) -> VersionAction {
        guard let held, held.id == pulled.id else { return .store }
        return token(held.contentHash) == pulled.contentHash ? .ignore : .storeAndRename
    }
}
