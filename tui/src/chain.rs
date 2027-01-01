//! Revision chains: what a change to a note or a search does to them, and what to do
//! with a version that arrives. docs/sealed-chain-fixture.json is the contract with the
//! other clients, and says why. src/sealed_fixtures.rs runs it.
//!
//! Everything here is pure. The random part, a new token, is an argument: make it with
//! `crypto::sealed::new_token`.

use crate::crypto::MAX_HASH_CHAIN_LENGTH;

/// What a chain is made from: an item's own sync state.
#[derive(Debug, Clone, Copy, Default)]
pub struct ChainItem<'a> {
    pub content_hash: Option<&'a str>,
    pub parent_hash: Option<&'a str>,
    pub hash_chain: Option<&'a [String]>,
    /// The last token a server accepted, or that was taken from one
    pub accepted_token: Option<&'a str>,
}

/// An item's new token, and where it stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Revision {
    pub content_hash: String,
    pub parent_hash: Option<String>,
    pub hash_chain: Vec<String>,
}

/// An empty token is none.
fn token(value: Option<&str>) -> Option<&str> {
    value.filter(|token| !token.is_empty())
}

fn holds(chain: &[String], token: &str) -> bool {
    chain.iter().any(|entry| entry == token)
}

/// Cut to the newest, except that the accepted token always stays: without it, the next
/// push is a conflict.
fn cut(mut chain: Vec<String>, accepted: Option<&str>) -> Vec<String> {
    if chain.len() > MAX_HASH_CHAIN_LENGTH {
        let dropped = chain.split_off(MAX_HASH_CHAIN_LENGTH);
        if let Some(accepted) = accepted.filter(|token| holds(&dropped, token) && !holds(&chain, token)) {
            chain.pop();
            chain.push(accepted.to_string());
        }
    }
    chain
}

/// The item's chain as it should be: its own hash first, and what it was built on
/// somewhere in it.
pub fn repair_chain(item: &ChainItem<'_>) -> Vec<String> {
    let own = token(item.content_hash);
    let accepted = token(item.accepted_token);
    let rest: Vec<String> = item.hash_chain.unwrap_or_default().iter()
        .filter(|entry| !entry.is_empty() && Some(entry.as_str()) != own)
        .cloned()
        .collect();

    let mut chain: Vec<String> = own.map(str::to_string).into_iter().collect();
    for lacking in [accepted, token(item.parent_hash)].into_iter().flatten() {
        if !holds(&chain, lacking) && !holds(&rest, lacking) {
            chain.push(lacking.to_string());
        }
    }
    chain.extend(rest);
    cut(chain, accepted)
}

/// Whether a server's chain has lost its older entries, and so doesn't say whether it was built on
/// what this device has. A device that was away for a day meets such a chain, as every save makes
/// a token.
///
/// The last entry of a full chain says nothing: `cut` keeps the accepted token of the device that
/// wrote it there, however old that is, and this device may know it while what it has itself was
/// cut away between the two.
pub fn is_cut_before(remote_chain: &[String], own_chain: &[String]) -> bool {
    remote_chain.len() >= MAX_HASH_CHAIN_LENGTH
        && !remote_chain[..remote_chain.len() - 1].iter().any(|token| holds(own_chain, token))
}

/// The item after a change, or as its deletion.
pub fn extend_chain(item: &ChainItem<'_>, new_token: &str) -> Revision {
    let mut chain = vec![new_token.to_string()];
    chain.extend(repair_chain(item));
    Revision {
        content_hash: new_token.to_string(),
        parent_hash: token(item.content_hash).map(str::to_string),
        hash_chain: cut(chain, token(item.accepted_token)),
    }
}

/// The item on top of the server's chain: a settled conflict, or an edit that outlives a
/// deletion.
pub fn place_on(item: &ChainItem<'_>, remote_chain: &[String], new_token: &str) -> Revision {
    let accepted = token(item.accepted_token);
    let mut chain = vec![new_token.to_string()];
    chain.extend_from_slice(remote_chain);
    // Another device may hold it, and what the user kept was made knowing it
    if let Some(accepted) = accepted.filter(|token| !holds(&chain, token)) {
        chain.push(accepted.to_string());
    }
    Revision {
        content_hash: new_token.to_string(),
        parent_hash: remote_chain.first().cloned(),
        hash_chain: cut(chain, accepted),
    }
}

/// This side of a conflict that isn't built on the other, though its chain holds that one's token: version 1 gave
/// two states one token, and then the token says nothing of who knew what. So this side is built on what that
/// was built on. None if the chain doesn't hold it, and nothing is to be done.
pub fn beside(own_chain: &[String], their_chain: &[String], new_token: &str) -> Option<Revision> {
    let theirs = their_chain.first().filter(|theirs| holds(own_chain, theirs))?;
    let base = if own_chain.first() == Some(theirs) { their_chain } else { own_chain };
    let without: Vec<String> = base.iter().filter(|token| *token != theirs).cloned().collect();
    Some(place_on(&ChainItem::default(), &without, new_token))
}

/// A version this device holds. One made before tokens may have no hash.
#[derive(Debug, Clone, Copy)]
pub struct HeldVersion<'a> {
    pub id: &'a str,
    pub content_hash: Option<&'a str>,
}

#[derive(Debug, Clone, Copy)]
pub struct PulledVersion<'a> {
    pub id: &'a str,
    pub content_hash: &'a str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VersionAction {
    Store,
    /// It is held already.
    Ignore,
    /// The held one gets a new UUID and is unsent, and the pulled one is stored.
    StoreAndRename,
}

/// What to do with a pulled version, given the one held under its id. One held without a
/// hash is renamed: give it its legacy token first, or the history may show the same
/// state twice.
pub fn resolve_version(held: Option<HeldVersion<'_>>, pulled: PulledVersion<'_>) -> VersionAction {
    match held {
        Some(held) if held.id == pulled.id => {
            if token(held.content_hash) == Some(pulled.content_hash) {
                VersionAction::Ignore
            } else {
                VersionAction::StoreAndRename
            }
        }
        _ => VersionAction::Store,
    }
}
