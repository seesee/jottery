//! The cases of docs/sync-rules-fixture.json through the store and a whole sync, wherever a
//! store can hold them: `decide_pull` is right in vain if what it's told isn't what is there.

use serde::Deserialize;

use super::device::{id, note_body, Account, Device};
use super::server::Answer;
use crate::change_tests::vault::token;
use crate::pull_rules::{LocalItem, PullAction, RemoteItem};
use crate::repository::sealed::{ItemKind, StoredDeletion};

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

fn named(chain: &[String]) -> Vec<String> {
    chain.iter().map(|name| token(name)).collect()
}

/// Store the local side. False if no store can hold it.
fn store(device: &Device, local: &LocalItem) -> bool {
    let note = id(1);
    match local {
        LocalItem::None => return true,
        LocalItem::Deleted { token: own, chain } => {
            let chain = named(chain);
            device.sealed().record_deletion(&StoredDeletion {
                kind: ItemKind::Note, id: note.clone(), deleted_at: super::device::long_ago(), token: Some(token(own)),
                hash_chain: Some(chain.clone()), accepted_token: chain.get(1).cloned(), sent: true,
            }).unwrap();
        }
        LocalItem::Live { token: own, chain, unsent, only_binned, deleted_elsewhere } => {
            let Some(own) = own else { return false };
            let chain = named(chain);
            device.write(&note, "Local");
            let accepted = if *unsent { chain.get(1).cloned() } else { Some(token(own)) };
            device.conn().execute(
                "UPDATE notes SET content_hash = ?1, hash_chain = ?2, parent_hash = NULL, accepted_token = ?3, needs_sync = ?4, only_binned = ?5,
                    deleted_elsewhere = ?6, deleted = ?5 OR ?6, synced_at = '2020-01-01T00:00:00+00:00'",
                rusqlite::params![token(own), serde_json::to_string(&chain).unwrap(), accepted, unsent, only_binned, deleted_elsewhere],
            ).unwrap();
        }
    }
    let held = device.notes().held(&note, &device.key).unwrap().local();
    let as_named = match local {
        LocalItem::Live { token: own, chain, unsent, only_binned, deleted_elsewhere } => LocalItem::Live {
            token: own.as_deref().map(token), chain: named(chain), unsent: *unsent, only_binned: *only_binned, deleted_elsewhere: *deleted_elsewhere,
        },
        LocalItem::Deleted { token: own, chain } => LocalItem::Deleted { token: token(own), chain: named(chain) },
        LocalItem::None => LocalItem::None,
    };
    held == as_named
}

fn plant(account: &Account, remote: &RemoteItem, content: &str) {
    match remote {
        RemoteItem::Absent => {}
        RemoteItem::Unverified => {
            let other = account.put_note(note_body(&id(2), "Remote", &[&token("u")]));
            account.server.vault(&account.on_server, |vault| vault.lose("note", &id(2)));
            account.plant(super::server::WireItem { id: id(1), ..other });
        }
        RemoteItem::Live { chain, .. } | RemoteItem::Gone { chain, .. } => {
            let chain = named(chain);
            let chain: Vec<&str> = chain.iter().map(String::as_str).collect();
            if matches!(remote, RemoteItem::Live { .. }) {
                account.put_note(note_body(&id(1), content, &chain));
            } else {
                account.put_deletion(ItemKind::Note, &id(1), &chain);
            }
        }
    }
}

#[test]
fn the_shared_rules_hold_through_the_store() {
    let fixture: Fixture = serde_json::from_str(include_str!("../../../docs/sync-rules-fixture.json")).unwrap();
    let mut run = 0;
    for Case { name, local, remote, action } in &fixture.cases {
        let account = Account::new();
        let device = account.device();
        if !store(&device, local) {
            continue;
        }
        let is_unsent = matches!(local, LocalItem::Live { unsent: true, .. });
        // A server that has nothing says nothing, so there is nothing to decide
        if *remote == RemoteItem::Absent && !is_unsent {
            continue;
        }
        // The same revision is the same text, or a server lost some
        let is_same = match (local, remote) {
            (LocalItem::Live { token: own, .. }, RemoteItem::Live { token, .. }) => own.as_ref() == Some(token),
            _ => false,
        };
        let content = if is_same { "Local" } else { "Remote" };
        plant(&account, remote, content);
        run += 1;
        // The pull alone decides, which a push before it could forestall
        account.server.before(|seen| seen.is("POST sync/push").then(|| Answer::refused(503)));
        let outcome = device.try_sync();
        account.server.behave();
        device.sync();
        let note = id(1);
        let text = device.find(&note).map(|note| note.content);
        let is_in_conflict = device.conflict(&note).is_some();
        let own = match local {
            LocalItem::Live { .. } => Some("Local".to_string()),
            _ => None,
        };
        assert_eq!(is_in_conflict, *action == PullAction::Conflict, "{name}");
        match action {
            PullAction::Report => {
                assert_eq!(outcome.unverified.iter().map(|item| &item.id).collect::<Vec<_>>(), [&note], "{name}");
                assert_eq!(text, own, "{name}");
            }
            PullAction::Ignore => assert_eq!(text, own, "{name}"),
            PullAction::Take => {
                assert_eq!(text.as_deref(), Some(content), "{name}");
                assert!(!device.is_unsent(&note), "{name}");
            }
            PullAction::Push => {
                assert_eq!(text, own, "{name}");
                assert_eq!(account.note(&note).unwrap().content, "Local", "{name}");
                assert!(!device.is_unsent(&note), "{name}");
            }
            PullAction::Conflict => {
                assert_eq!((text, device.conflict_text(&note)), (own, Some("Remote".to_string())), "{name}");
            }
            PullAction::Delete => {
                assert!(device.note(&note).deleted && device.note(&note).deleted_elsewhere, "{name}");
                assert!(account.is_gone("note", &note), "{name}");
            }
            PullAction::Rebase => {
                assert_eq!(text, own, "{name}");
                let there = account.note(&note).unwrap();
                assert_eq!(there.content, "Local", "{name}");
                let RemoteItem::Gone { token: gone, .. } = remote else { panic!("{name}") };
                assert!(there.hash_chain.contains(&token(gone)), "{name}");
            }
            PullAction::ResendDeletion => {
                assert!(text.is_none() && account.is_gone("note", &note), "{name}");
            }
        }
    }
    println!("{run} of {} cases", fixture.cases.len());
    assert!(run >= 60, "only {run} cases could be stored");
}
