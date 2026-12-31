//! What a device decides when it joins a sealed account with notes from before: which token
//! an old item gets, what goes up after the pull, what becomes of a deletion that was still
//! waiting, and what the account is to this device in the first place.
//! docs/sealed-join-fixture.json is the contract with the other clients, and says why.
//!
//! Everything here is pure. The random part, a new token, is an argument.

use std::sync::LazyLock;

use chrono::{DateTime, Utc};
use regex::Regex;

use crate::chain::{extend_chain, repair_chain, ChainItem, Revision};
use crate::crypto::sealed::SyncKeys;
use crate::pull_rules::{decide_pull, LocalItem, PullAction, RemoteItem};
use crate::repository::sealed::ItemKind;
use crate::sealed_body::{is_token, stored_date, token_date};
use crate::sealed_replies::{Vault, VaultState};

// ---------------------------------------------------------------- Types

/// An item from before, as far as its token goes.
#[derive(Debug, Clone, Copy)]
pub struct OldItem<'a> {
    /// For a deletion, that of what was deleted
    pub kind: ItemKind,
    /// Of a version, its key
    pub id: &'a str,
    /// As it is stored: when a note or a search was modified, a version made, or something
    /// deleted
    pub date: &'a str,
    pub content_hash: Option<&'a str>,
}

/// A note or a search before the first pull.
#[derive(Debug, Clone, Copy)]
pub struct JoiningItem<'a> {
    pub item: OldItem<'a>,
    pub parent_hash: Option<&'a str>,
    pub hash_chain: Option<&'a [String]>,
    /// The last token a server accepted, or that was taken from one
    pub accepted_token: Option<&'a str>,
    pub unsent: bool,
}

/// A note or a search once the pull from the beginning has got to its end.
#[derive(Debug, Clone, Copy)]
pub struct PulledOver {
    pub unsent: bool,
    /// Putting it in the bin is its only unsent change
    pub only_binned: bool,
    /// This device carried out another's deletion, and still holds it in the bin
    pub deleted_elsewhere: bool,
    /// The pull had something under its kind and id: the item, its deletion, or one that
    /// couldn't be verified
    pub brought: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(test, derive(serde::Deserialize), serde(rename_all = "camelCase"))]
pub enum AfterPull {
    Upload,
    Leave,
}

/// What the server has of something that this device deleted.
#[derive(Debug, Clone, Copy)]
pub enum ServerItem<'a> {
    /// `chain` starts with the item's own token
    Live { modified_at: &'a str, chain: &'a [String] },
    Gone,
    Unverified,
    /// Only after a complete pull
    Absent,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OldDeletion {
    /// Its chain starts with its token
    Send { chain: Vec<String> },
    /// Forget it, and treat the server's item like any other that is new here
    Drop,
}

/// What this device knows of the account.
#[derive(Debug, Clone, Default)]
#[cfg_attr(test, derive(serde::Deserialize), serde(rename_all = "camelCase", deny_unknown_fields))]
pub struct DeviceState {
    /// Whether this device has ever synced this account, in either way
    pub has_synced: bool,
    /// Of the sealed copy that it has joined
    pub generation: Option<u64>,
    pub key_id: Option<String>,
    /// The highest ever seen for this account, 0 for none
    pub highest_generation: u64,
    /// Of the key that a move of this device saved
    pub pending_key_id: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[cfg_attr(test, derive(serde::Deserialize), serde(rename_all = "camelCase"))]
pub enum Situation {
    /// No version 2
    OldServer,
    /// Put back from a backup, or made up: send nothing
    LowerGeneration,
    /// This device's move went through, and it didn't hear
    Committed,
    Current,
    NeedsKey,
    NeedsUpgrade,
    /// Emptied since this device synced it
    ServerEmpty,
    NewAccount,
}

// ---------------------------------------------------------------- Dates from before

// A day, perhaps with a time to the minute, the second or a part of one, and perhaps a timezone.
// White space around it and before the timezone is passed over, and decimals after the ninth, as
// all three clients do in a stored date. Which characters are white space is written out: `\s` is
// another set in each client
static OLD_DATE: LazyLock<Regex> = LazyLock::new(|| {
    let pattern = concat!(
        r"^SPACE([0-9]{4}-[0-9]{2}-[0-9]{2})",
        r"(?:[Tt ]((?:[01][0-9]|2[0-3]):[0-5][0-9])(?:(:[0-5][0-9])(?:(\.[0-9]{1,9})[0-9]*)?)?",
        r"(?:SPACE(?:[Zz]|([+-](?:[01][0-9]|2[0-3])):?([0-5][0-9])))?)?SPACE$",
    );
    let space = r"[\t-\r \u{a0}\u{1680}\u{2000}-\u{200a}\u{202f}\u{205f}\u{3000}]*";
    Regex::new(&pattern.replace("SPACE", space)).expect("a pattern")
});

/// A date of version 1, to the nanosecond. Without a timezone it is in UTC. None for one that
/// not every client would read as the same time: `stored_date` understands more, and cuts it.
pub fn read_old_date(stored: &str) -> Option<DateTime<Utc>> {
    let parts = OLD_DATE.captures(stored)?;
    let part = |index: usize, or: &'static str| parts.get(index).map_or(or, |part| part.as_str());
    let zone = format!("{}:{}", part(5, "+00"), part(6, "00"));
    stored_date(&format!("{}T{}{}{}{zone}", part(1, ""), part(2, "00:00"), part(3, ":00"), part(4, "")))
}

// ---------------------------------------------------------------- Before the pull

/// One that could be sent. Version 1 let any text through.
fn real_token(value: Option<&str>) -> Option<&str> {
    value.filter(|token| is_token(token))
}

/// The token for an item from before that has no hash, or none: it keeps its own. Every device
/// makes the same, and so does the one that moves the account. None as well if no token can be
/// made, as from a date with a line feed.
pub fn token_before_joining(item: &OldItem<'_>, keys: &SyncKeys) -> Option<String> {
    if real_token(item.content_hash).is_some() {
        return None;
    }
    keys.legacy_token(item.kind.as_str(), item.id, &token_date(item.date)).ok()
}

/// What an item gets before the first pull, or none. An unsent one gets the new token, as a
/// change from before may not have moved its hash, and the pull would then take the server's
/// copy.
pub fn prepare_to_join(joining: &JoiningItem<'_>, new_token: &str, keys: &SyncKeys) -> Option<Revision> {
    if !joining.unsent {
        return None;
    }
    let made = token_before_joining(&joining.item, keys);
    let chain: Option<Vec<String>> = joining.hash_chain
        .map(|chain| chain.iter().filter(|entry| is_token(entry)).cloned().collect());
    Some(extend_chain(
        &ChainItem {
            content_hash: real_token(joining.item.content_hash).or(made.as_deref()),
            parent_hash: real_token(joining.parent_hash),
            hash_chain: chain.as_deref(),
            accepted_token: real_token(joining.accepted_token),
        },
        new_token,
    ))
}

// ---------------------------------------------------------------- After the pull

/// Whether a note or a search goes up, once the pull from the beginning has got to its end.
pub fn after_full_pull(item: PulledOver) -> AfterPull {
    if item.brought {
        return AfterPull::Leave; // decided as it came
    }
    let local = LocalItem::Live {
        // They say nothing about an item that the server doesn't have
        token: None,
        chain: Vec::new(),
        unsent: item.unsent,
        only_binned: item.only_binned,
        deleted_elsewhere: item.deleted_elsewhere,
    };
    match decide_pull(&local, &RemoteItem::Absent) {
        PullAction::Push => AfterPull::Upload,
        _ => AfterPull::Leave,
    }
}

/// What becomes of a deletion that waited to be sent when this device joined, and so has no
/// token. `kind` is that of what was deleted, and `deleted_at` is as it is stored.
pub fn settle_old_deletion(
    kind: ItemKind,
    id: &str,
    deleted_at: &str,
    server: &ServerItem<'_>,
    keys: &SyncKeys,
) -> OldDeletion {
    let own = token_before_joining(&OldItem { kind, id, date: deleted_at, content_hash: None }, keys);
    // When in doubt the item stays: a deletion can be made again
    let (Some(deleted), Some(own)) = (read_old_date(deleted_at), own) else {
        return OldDeletion::Drop;
    };
    match server {
        ServerItem::Gone | ServerItem::Unverified => OldDeletion::Drop,
        ServerItem::Absent => OldDeletion::Send { chain: vec![own] },
        ServerItem::Live { modified_at, chain } => match read_old_date(modified_at) {
            Some(modified) if modified <= deleted => OldDeletion::Send {
                chain: repair_chain(&ChainItem {
                    content_hash: Some(&own), hash_chain: Some(chain), ..Default::default()
                }),
            },
            _ => OldDeletion::Drop,
        },
    }
}

// ---------------------------------------------------------------- What the account is

/// What the account is to this device. The first that fits wins, so their order matters.
/// `vault` is none for a server without version 2 that still accepts this device.
pub fn situation(vault: Option<&Vault>, device: &DeviceState) -> Situation {
    let Some(vault) = vault else {
        return Situation::OldServer;
    };
    if vault.generation < device.highest_generation.max(device.generation.unwrap_or(0)) {
        return Situation::LowerGeneration;
    }
    match &vault.state {
        VaultState::Ready(key) if device.pending_key_id.as_ref() == Some(&key.key_id) => Situation::Committed,
        VaultState::Ready(key)
            if device.generation == Some(vault.generation) && device.key_id.as_ref() == Some(&key.key_id) =>
        {
            Situation::Current
        }
        VaultState::Ready(_) => Situation::NeedsKey,
        VaultState::Legacy => Situation::NeedsUpgrade,
        VaultState::Empty if device.has_synced => Situation::ServerEmpty,
        VaultState::Empty => Situation::NewAccount,
    }
}

/// docs/sealed-join-fixture.json, run by web and iOS too. If two devices make another token for
/// the same old note, every note is in a conflict; and a wrong answer on an old deletion loses one.
#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use base64::{engine::general_purpose::STANDARD, Engine as _};
    use serde::Deserialize;
    use serde_json::value::RawValue;

    use super::*;
    use crate::sealed_replies::read_vault;

    // `deny_unknown_fields` throughout, so that what this file doesn't handle fails it. A field
    // that may be null is read by `Option::deserialize`, so that a missing one fails too

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields, rename_all = "camelCase")]
    struct Fixture {
        #[serde(rename = "description")]
        _description: Vec<String>,
        sync_key: String,
        new_token: String,
        tokens: Vec<TokenCase>,
        items: Vec<ItemCase>,
        deletions: Vec<DeletionCase>,
        situations: Vec<SituationCase>,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct TokenCase {
        name: String,
        item: TokenItem,
        #[serde(deserialize_with = "Option::deserialize")]
        token: Option<String>,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields, rename_all = "camelCase")]
    struct TokenItem {
        kind: String,
        id: String,
        date: String,
        #[serde(deserialize_with = "Option::deserialize")]
        content_hash: Option<String>,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields, rename_all = "camelCase")]
    struct ItemCase {
        name: String,
        item: Item,
        #[serde(deserialize_with = "Option::deserialize")]
        prepared: Option<Prepared>,
        not_brought: AfterPull,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields, rename_all = "camelCase")]
    struct Item {
        kind: String,
        id: String,
        date: String,
        #[serde(deserialize_with = "Option::deserialize")]
        content_hash: Option<String>,
        #[serde(deserialize_with = "Option::deserialize")]
        parent_hash: Option<String>,
        #[serde(deserialize_with = "Option::deserialize")]
        hash_chain: Option<Vec<String>>,
        #[serde(deserialize_with = "Option::deserialize")]
        accepted_token: Option<String>,
        unsent: bool,
        only_binned: bool,
        deleted_elsewhere: bool,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields, rename_all = "camelCase")]
    struct Prepared {
        content_hash: String,
        #[serde(deserialize_with = "Option::deserialize")]
        parent_hash: Option<String>,
        hash_chain: Vec<String>,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct DeletionCase {
        name: String,
        deletion: Deleted,
        server: Server,
        outcome: String,
        chain: Option<Vec<String>>,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields, rename_all = "camelCase")]
    struct Deleted {
        kind: String,
        id: String,
        deleted_at: String,
    }

    #[derive(Deserialize)]
    #[serde(tag = "state", deny_unknown_fields, rename_all = "camelCase", rename_all_fields = "camelCase")]
    enum Server {
        Live { modified_at: String, chain: Vec<String> },
        Gone,
        Unverified,
        Absent,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct SituationCase {
        name: String,
        #[serde(deserialize_with = "Option::deserialize")]
        vault: Option<Box<RawValue>>,
        device: DeviceState,
        situation: Situation,
    }

    fn fixture() -> (Fixture, SyncKeys) {
        let fixture: Fixture = serde_json::from_str(include_str!("../../docs/sealed-join-fixture.json")).unwrap();
        let sync_key: [u8; 32] = STANDARD.decode(&fixture.sync_key).unwrap().try_into().unwrap();
        (fixture, SyncKeys::derive(&sync_key))
    }

    /// Name every case that is wrong.
    fn all_right(found: impl IntoIterator<Item = (String, String, String)>) {
        let all: Vec<_> = found.into_iter().collect();
        assert!(!all.is_empty(), "no cases");
        let wrong: Vec<String> = all.into_iter()
            .filter(|(_, found, expected)| found != expected)
            .map(|(name, found, expected)| format!("{name}: {found}, not {expected}"))
            .collect();
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    fn kind(name: &str) -> ItemKind {
        ItemKind::of(name).expect("a kind")
    }

    #[test]
    fn makes_the_tokens_of_the_fixture() {
        let (fixture, keys) = fixture();
        all_right(fixture.tokens.iter().map(|case| {
            let item = OldItem {
                kind: kind(&case.item.kind), id: &case.item.id, date: &case.item.date,
                content_hash: case.item.content_hash.as_deref(),
            };
            (case.name.clone(), format!("{:?}", token_before_joining(&item, &keys)), format!("{:?}", case.token))
        }));
    }

    #[test]
    fn prepares_items_as_the_fixture_does() {
        let (fixture, keys) = fixture();
        all_right(fixture.items.iter().map(|ItemCase { name, item, prepared, .. }| {
            let joining = JoiningItem {
                item: OldItem { kind: kind(&item.kind), id: &item.id, date: &item.date, content_hash: item.content_hash.as_deref() },
                parent_hash: item.parent_hash.as_deref(),
                hash_chain: item.hash_chain.as_deref(),
                accepted_token: item.accepted_token.as_deref(),
                unsent: item.unsent,
            };
            let expected = prepared.as_ref().map(|prepared| Revision {
                content_hash: prepared.content_hash.clone(),
                parent_hash: prepared.parent_hash.clone(),
                hash_chain: prepared.hash_chain.clone(),
            });
            (name.clone(), format!("{:?}", prepare_to_join(&joining, &fixture.new_token, &keys)), format!("{expected:?}"))
        }));
    }

    #[test]
    fn uploads_after_the_pull_as_the_fixture_does() {
        let (fixture, _) = fixture();
        all_right(fixture.items.iter().flat_map(|ItemCase { name, item, not_brought, .. }| {
            [(false, *not_brought), (true, AfterPull::Leave)].map(|(brought, expected)| {
                let found = after_full_pull(PulledOver {
                    unsent: item.unsent, only_binned: item.only_binned, deleted_elsewhere: item.deleted_elsewhere, brought,
                });
                (format!("{name}, brought: {brought}"), format!("{found:?}"), format!("{expected:?}"))
            })
        }));
    }

    #[test]
    fn settles_old_deletions_as_the_fixture_does() {
        let (fixture, keys) = fixture();
        all_right(fixture.deletions.iter().map(|case| {
            let server = match &case.server {
                Server::Live { modified_at, chain } => ServerItem::Live { modified_at, chain },
                Server::Gone => ServerItem::Gone,
                Server::Unverified => ServerItem::Unverified,
                Server::Absent => ServerItem::Absent,
            };
            let expected = match (case.outcome.as_str(), case.chain.clone()) {
                ("send", Some(chain)) => OldDeletion::Send { chain },
                ("drop", None) => OldDeletion::Drop,
                _ => panic!("{}: an outcome that isn't known", case.name),
            };
            let Deleted { kind: of, id, deleted_at } = &case.deletion;
            let found = settle_old_deletion(kind(of), id, deleted_at, &server, &keys);
            (case.name.clone(), format!("{found:?}"), format!("{expected:?}"))
        }));
    }

    #[test]
    fn finds_the_situations_of_the_fixture() {
        let (fixture, _) = fixture();
        all_right(fixture.situations.iter().map(|case| {
            let vault = case.vault.as_deref().map(|vault| read_vault(vault).unwrap_or_else(|| panic!("{}: no vault", case.name)));
            let found = situation(vault.as_ref(), &case.device);
            (case.name.clone(), format!("{found:?}"), format!("{:?}", case.situation))
        }));
    }

    #[test]
    fn the_fixture_expects_every_answer() {
        let (fixture, _) = fixture();
        let situations: BTreeSet<_> = fixture.situations.iter().map(|case| case.situation).collect();
        // Named one by one, so that a new one doesn't compile until it is listed here
        let all = [
            Situation::OldServer, Situation::LowerGeneration, Situation::Committed, Situation::Current,
            Situation::NeedsKey, Situation::NeedsUpgrade, Situation::ServerEmpty, Situation::NewAccount,
        ];
        for situation in all {
            match situation {
                Situation::OldServer | Situation::LowerGeneration | Situation::Committed | Situation::Current
                | Situation::NeedsKey | Situation::NeedsUpgrade | Situation::ServerEmpty | Situation::NewAccount => {}
            }
        }
        assert_eq!(situations, BTreeSet::from(all));
        for expected in [AfterPull::Upload, AfterPull::Leave] {
            assert!(fixture.items.iter().any(|case| case.not_brought == expected), "{expected:?}");
        }
    }
}
