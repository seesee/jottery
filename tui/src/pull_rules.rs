//! What a client does with one pulled item. The rows are shared with the other
//! clients through docs/sync-rules-fixture.json, and are numbered as there: the
//! first that matches wins, so their order matters.
//!
//! A chain lists revisions newest first and starts with the item's own token.
//! Everything here is pure: no storage, network or clock.

// Nothing calls this until sealed sync is switched on (docs/superpowers/plans/2026-12-30-sealed-sync-0-roadmap.md)
#![allow(dead_code)]

use serde::Deserialize;

/// What this device holds of the item.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(
    tag = "state",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum LocalItem {
    None,
    Live {
        // Named so that a missing token is refused rather than read as null
        #[serde(deserialize_with = "Option::deserialize")]
        token: Option<String>,
        chain: Vec<String>,
        unsent: bool,
        only_binned: bool,
        deleted_elsewhere: bool,
    },
    /// This device deleted it for good.
    Deleted {
        token: String,
        chain: Vec<String>,
    },
}

/// The pulled item.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(tag = "state", rename_all = "camelCase")]
pub enum RemoteItem {
    /// It didn't open or validate.
    Unverified,
    /// Only after a complete pull, when joining.
    Absent,
    Live {
        token: String,
        chain: Vec<String>,
    },
    Gone {
        token: String,
        chain: Vec<String>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PullAction {
    /// Nothing to do.
    Ignore,
    /// Keep the local copy and tell the user.
    Report,
    /// Store the server's copy.
    Take,
    /// Keep the local copy and mark it unsent.
    Push,
    Conflict,
    /// Carry out the deletion, by the client's own rules.
    Delete,
    /// Put the unsent edit on top of the deletion, then push.
    Rebase,
    ResendDeletion,
}

// No arm here takes every local state, save for row 1, so a new one fails to compile until it has a row
pub fn decide_pull(local: &LocalItem, remote: &RemoteItem) -> PullAction {
    use PullAction::{Conflict, Delete, Ignore, Rebase, Report, ResendDeletion, Take};

    match (local, remote) {
        (_, RemoteItem::Unverified) => Report, // 1

        (LocalItem::None, RemoteItem::Absent | RemoteItem::Gone { .. }) => Ignore, // 2
        (LocalItem::None, RemoteItem::Live { .. }) => Take,                        // 3

        (LocalItem::Deleted { .. }, RemoteItem::Absent | RemoteItem::Gone { .. }) => Ignore, // 4
        (
            LocalItem::Deleted { token, chain },
            RemoteItem::Live {
                token: remote_token,
                chain: remote_chain,
            },
        ) => {
            // Built on the deletion, so newer than it, even if the deletion's chain holds it too
            if remote_chain.contains(token) {
                Take // 5
            } else if chain.contains(remote_token) {
                ResendDeletion // 6
            } else {
                Take // 7
            }
        }

        // A missing item means nothing, so it never deletes
        (
            LocalItem::Live {
                unsent,
                only_binned,
                deleted_elsewhere,
                ..
            },
            RemoteItem::Absent,
        ) => when_behind(*deleted_elsewhere, unsent_edit(*unsent, *only_binned)), // 8, 9
        (
            LocalItem::Live {
                token,
                chain,
                unsent,
                only_binned,
                deleted_elsewhere,
            },
            RemoteItem::Live {
                token: remote_token,
                chain: remote_chain,
            },
        ) => {
            if token.as_ref() == Some(remote_token) {
                // A bin, pin or flag from before tokens may differ under an equal hash
                return if *unsent { Ignore } else { Take }; // 10, 11
            }
            // Newer is tested first: chains from before tokens can each hold the other's revision
            if holds(remote_chain, token.as_ref()) {
                Take // 12
            } else if chain.contains(remote_token) {
                // 15, 16
                when_behind(*deleted_elsewhere, unsent_edit(*unsent, *only_binned))
            } else if *unsent {
                Conflict // 19
            } else {
                Take // 20
            }
        }
        (
            LocalItem::Live {
                token,
                chain,
                unsent,
                only_binned,
                deleted_elsewhere,
            },
            RemoteItem::Gone {
                token: remote_token,
                chain: remote_chain,
            },
        ) => {
            if token.as_ref() == Some(remote_token) {
                return Ignore; // 11
            }
            let unsent_edit = unsent_edit(*unsent, *only_binned);
            if holds(remote_chain, token.as_ref()) {
                if unsent_edit {
                    Rebase // 13
                } else {
                    Delete // 14
                }
            } else if chain.contains(remote_token) {
                when_behind(*deleted_elsewhere, unsent_edit) // 15, 16
            } else if unsent_edit {
                Rebase // 17
            } else {
                Delete // 18
            }
        }
    }
}

/// An unsent edit beats a deletion; putting the note in the bin, if that is all,
/// doesn't. Taking it out again is an edit, or a note just restored would be deleted.
fn unsent_edit(unsent: bool, only_binned: bool) -> bool {
    unsent && !only_binned
}

/// What to do when the server is behind. A note held only because another device
/// deleted it isn't sent back: that device sends the deletion again, and this one
/// may hold the note because its guard against mass deletion doubted it.
fn when_behind(deleted_elsewhere: bool, unsent_edit: bool) -> PullAction {
    if deleted_elsewhere && !unsent_edit {
        PullAction::Ignore
    } else {
        PullAction::Push
    }
}

/// A missing token is never in a chain.
fn holds(chain: &[String], token: Option<&String>) -> bool {
    token.is_some_and(|token| chain.contains(token))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Deserialize;

    const FIXTURE: &str = include_str!("../../docs/sync-rules-fixture.json");

    #[derive(Deserialize)]
    struct Fixture {
        cases: Vec<Case>,
    }

    #[derive(Deserialize)]
    struct Case {
        name: String,
        local: LocalItem,
        remote: RemoteItem,
        action: PullAction,
    }

    fn cases() -> Vec<Case> {
        serde_json::from_str::<Fixture>(FIXTURE)
            .expect("the fixture is readable, with no state or action unknown here")
            .cases
    }

    #[test]
    fn decides_every_fixture_case() {
        let wrong: Vec<String> = cases()
            .iter()
            .filter_map(|case| {
                let action = decide_pull(&case.local, &case.remote);
                (action != case.action)
                    .then(|| format!("{}: {action:?}, not {:?}", case.name, case.action))
            })
            .collect();
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    /// So that an empty fixture, or one that has lost every case for an action,
    /// can't pass. It doesn't count rows: one case per action would satisfy it.
    #[test]
    fn the_fixture_has_a_case_for_every_action() {
        use PullAction::*;
        let cases = cases();
        for action in [
            Ignore,
            Report,
            Take,
            Push,
            Conflict,
            Delete,
            Rebase,
            ResendDeletion,
        ] {
            assert!(
                cases.iter().any(|case| case.action == action),
                "no case for {action:?}"
            );
        }
    }

    /// A field left out must not read as null or false.
    #[test]
    fn refuses_a_local_item_without_a_field() {
        let whole = serde_json::json!({
            "state": "live", "token": null, "chain": [],
            "unsent": false, "onlyBinned": false, "deletedElsewhere": false,
        });
        assert!(serde_json::from_value::<LocalItem>(whole.clone()).is_ok());
        for field in ["token", "chain", "unsent", "onlyBinned", "deletedElsewhere"] {
            let mut short = whole.clone();
            short.as_object_mut().expect("an object").remove(field);
            assert!(
                serde_json::from_value::<LocalItem>(short).is_err(),
                "read without {field}"
            );
        }
    }
}
