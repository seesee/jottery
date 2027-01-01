//! A sync as a whole: when it goes on, what stops it, its rounds, and two at once.

use std::sync::atomic::Ordering;

use chrono::Duration;
use serde_json::json;

use super::device::{id, note_body, Account, Device};
use super::server::{Answer, State};
use crate::change_tests::vault::token;
use crate::db::Database;
use crate::repository::sealed::ItemKind;
use crate::repository::VersionReason;
use crate::sealed_sync::run::StopReason;

fn new() -> (Account, Device) {
    let account = Account::new();
    let device = account.device();
    device.write(&id(1), "One");
    (account, device)
}

#[test]
fn a_sync_goes_on_only_with_the_vault_that_the_device_joined() {
    type Make = fn(&mut super::server::Vault);
    let cases: [(Make, StopReason); 6] = [
        (|vault| vault.generation = 1, StopReason::LowerGeneration),
        (|vault| { vault.generation = 0; vault.state = State::Legacy; }, StopReason::LowerGeneration),
        (|vault| vault.generation = 3, StopReason::NeedsKey),
        (|vault| vault.key_id = token("k"), StopReason::NeedsKey),
        (|vault| vault.state = State::Legacy, StopReason::NeedsUpgrade),
        (|vault| vault.state = State::Empty, StopReason::ServerEmpty),
    ];
    for (make, reason) in cases {
        let (account, device) = new();
        device.conn().execute("UPDATE sealed_sync SET generation = 2", []).unwrap();
        account.server.vault(&account.on_server, |vault| {
            vault.generation = 2;
            make(vault);
        });
        let outcome = device.try_sync();
        assert_eq!((outcome.stopped.unwrap().reason, outcome.has_pulled), (reason, false));
        assert_eq!(account.server.seen().len(), 1);
        assert!(device.is_unsent(&id(1)));
    }
}

#[test]
fn a_move_by_another_device_doesn_t_stop_a_sync() {
    let (account, device) = new();
    account.server.after(|seen, answer| {
        if !seen.is("GET vault") {
            return answer;
        }
        let mut vault = answer.value();
        vault["move"] = json!({ "device": "Another", "startedAt": "2026-12-30T12:00:00Z", "lastActivity": "2026-12-30T12:00:00Z", "mine": false });
        Answer::json(vault)
    });
    device.sync();
    assert!(account.note(&id(1)).is_some());
}

#[test]
fn a_server_or_a_device_that_can_t_is_told_apart() {
    let (account, device) = new();
    account.server.before(|seen| seen.is("GET vault").then(|| Answer::refused(404)));
    assert_eq!(device.stops_for(), Some(StopReason::OldServer));
    account.server.behave();
    account.server.before(|_| Some(Answer::refused(403)));
    assert_eq!(device.stops_for(), Some(StopReason::Disabled));
    account.server.behave();
    account.server.revoke(&device.account);
    assert_eq!(device.stops_for(), Some(StopReason::Revoked));
}

#[test]
fn an_account_that_moves_during_a_sync_is_asked_why() {
    let (account, device) = new();
    let (server, on_server) = (account.server.clone(), account.on_server.clone());
    account.server.before(move |seen| {
        if seen.is("POST sync/push") {
            server.vault(&on_server, |vault| vault.generation = 2);
        }
        None
    });
    assert_eq!(device.stops_for(), Some(StopReason::NeedsKey));
    assert!(device.is_unsent(&id(1)));
}

#[test]
fn a_device_that_leaves_or_joins_another_during_a_sync_stores_nothing_more_of_it() {
    for joins in [false, true] {
        let (account, device) = new();
        account.put_note(note_body(&id(2), "There", &[&token("a")]));
        let sync_key = *crate::crypto::sealed::generate_sync_key();
        let key_id = crate::crypto::sealed::SyncKeys::derive(&sync_key).key_id().to_string();
        device.once_answered(&account.server, "POST sync/pull", move |vault| {
            let sealed = crate::repository::sealed::SealedSyncRepository::new(vault.conn());
            sealed.leave().unwrap();
            if joins {
                sealed.join(&sync_key, 1, &key_id, None, &vault.key).unwrap();
            }
        });
        let outcome = device.try_sync();
        assert_eq!(outcome.stopped.unwrap().reason, StopReason::Left);
        assert!(device.find(&id(2)).is_none());
        assert!(device.sealed().unverified().unwrap().is_empty());
        if joins {
            let cursor = device.sealed().device().unwrap().unwrap().cursor;
            assert_eq!(cursor, None);
        }
    }
}

#[test]
fn a_device_that_hasn_t_joined_is_asked_nothing() {
    let (account, device) = new();
    device.sealed().leave().unwrap();
    assert_eq!(device.stops_for(), Some(StopReason::Left));
    assert!(account.server.seen().is_empty());
}

#[test]
fn a_locked_vault_ends_a_sync_and_the_next_goes_on() {
    let (account, device) = new();
    let cancelled = device.link.cancelled.clone();
    account.server.before(move |seen| {
        if seen.is("POST sync/push") {
            cancelled.store(true, Ordering::SeqCst);
        }
        None
    });
    assert_eq!(device.stops_for(), Some(StopReason::Locked));
    assert!(device.is_unsent(&id(1)));
    account.server.behave();
    device.link.cancelled.store(false, Ordering::SeqCst);
    device.sync();
    assert!(!device.is_unsent(&id(1)));
}

#[test]
fn rounds_end_with_the_first_if_nothing_is_left_and_go_up_to_three() {
    let pulls = |account: &Account| account.server.seen().iter().filter(|seen| seen.is("POST sync/pull")).count();
    let (account, device) = new();
    device.sync();
    assert_eq!(pulls(&account), 1);

    // Each time that this device pushes a deletion, the server is back at what that was built on
    let old = account.head("note", &id(1)).unwrap();
    device.purge(&id(1));
    device.sync();
    let (server, on_server) = (account.server.clone(), account.on_server.clone());
    account.plant(old.clone());
    pulls(&account);
    account.server.after(move |seen, answer| {
        if seen.is("POST sync/push") {
            server.vault(&on_server, |vault| vault.plant(old.clone()));
        }
        answer
    });
    device.sync();
    assert_eq!(pulls(&account), 3);
}

#[test]
fn a_later_round_whose_pull_fails_leaves_it_said_that_one_got_to_its_end() {
    let (account, device) = new();
    device.sync();
    let old = account.head("note", &id(1)).unwrap();
    device.purge(&id(1));
    device.sync();
    account.plant(old);
    let mut pulls = 0;
    account.server.before(move |seen| {
        pulls += seen.is("POST sync/pull") as usize;
        (seen.is("POST sync/pull") && pulls == 2).then(|| Answer::refused(500))
    });
    let outcome = device.try_sync();
    assert_eq!((outcome.stopped.unwrap().reason, outcome.has_pulled), (StopReason::ServerError, true));
}

#[test]
fn a_full_account_is_named_before_what_passes() {
    let (account, device) = new();
    device.attach(&id(1), "file");
    account.server.before(|seen| {
        if seen.is("PUT blobs/") {
            return Some(Answer::coded(507, "storage_quota_exceeded"));
        }
        seen.is("POST sync/pull").then(|| Answer::refused(500))
    });
    let outcome = device.try_sync();
    assert_eq!((outcome.stopped.unwrap().reason, outcome.has_pulled), (StopReason::OverQuota, false));
}

#[test]
fn a_push_that_a_full_account_refuses_is_named_whatever_ends_the_pull() {
    let (account, device) = new();
    account.server.store().is_full = true;
    account.server.before(|seen| seen.is("POST sync/pull").then(|| Answer { retry_after: Some(5), ..Answer::refused(503) }));
    let outcome = device.try_sync();
    assert_eq!((outcome.stopped.unwrap().reason, outcome.has_pulled), (StopReason::OverQuota, false));
}

#[test]
fn a_record_of_a_bad_version_goes_with_its_note() {
    let bad_version = |account: &Account| {
        let version = account.put_version(super::device::version_body(&id(8), &id(1), "Bad", &token("v")));
        account.plant(super::server::WireItem { id: id(9), ..version });
        account.server.vault(&account.on_server, |vault| vault.lose("version", &id(8)));
    };
    let is_recorded = |device: &Device| device.sync().unverified.iter().any(|item| item.id == id(9));
    let (account, device) = new();
    device.sync();
    bad_version(&account);
    assert!(is_recorded(&device) && is_recorded(&device));
    account.delete_there(&id(1));
    assert!(!is_recorded(&device));

    let (account, device) = new();
    device.sync();
    bad_version(&account);
    assert!(is_recorded(&device));
    device.purge(&id(1));
    assert!(!is_recorded(&device));
}

/// Its note may be on the pages that didn't come.
#[test]
fn a_record_of_a_bad_version_stays_when_the_pull_didn_t_get_to_its_end() {
    let (account, device) = new();
    device.sync();
    let version = account.put_version(super::device::version_body(&id(8), &id(2), "Bad", &token("v")));
    let first = Answer::json(json!({
        "items": [super::server::WireItem { id: id(9), ..version }], "nextCursor": "v2.1.2", "hasMore": true, "remaining": 1, "inboxCount": 0,
    }));
    let mut pulls = 0;
    account.server.before(move |seen| {
        if !seen.is("POST sync/pull") {
            return None;
        }
        pulls += 1;
        Some(if pulls == 1 { first.clone() } else { Answer::refused(503) })
    });
    let outcome = device.try_sync();
    assert!(!outcome.has_pulled);
    assert!(outcome.unverified.iter().any(|item| item.id == id(9)), "{outcome:?}");
}

/// Another device deletes the note again each time that this one brings it back.
#[test]
fn a_sync_that_ends_with_work_left_says_so() {
    for last in [1, 100] {
        let (account, device) = new();
        device.sync();
        let account = std::rc::Rc::new(account);
        account.delete_there(&id(1));
        device.edit(&id(1), "Mine");
        let (there, vault, mut deletions) = (account.clone(), device.vault.clone(), 1);
        Device::at_points(move |_| {
            let vault = vault.borrow();
            let note = vault.note(&id(1));
            let Some(crate::sealed_body::Body::Deletion(gone)) = there.body("note", &id(1)) else { return };
            // As soon as it has built on that deletion
            if deletions < last && note.parent_hash == Some(gone.content_hash.clone()) {
                deletions += 1;
                let chain: Vec<String> = std::iter::once(crate::crypto::sealed::new_token()).chain(gone.hash_chain).collect();
                there.put_deletion(ItemKind::Note, &id(1), &chain.iter().map(String::as_str).collect::<Vec<_>>());
            }
        });
        let outcome = device.sync();
        Device::at_no_points();
        assert_eq!(device.is_unsent(&id(1)), last > 1, "deleted up to {last} times");
        assert_eq!(outcome.has_work_left, last > 1);
        assert!(!device.sync().has_work_left);
        assert_eq!(account.note(&id(1)).unwrap().content, "Mine");
    }
}

/// That has a reason, which is told, and another sync at once would only meet it again.
#[test]
fn what_is_left_because_a_push_failed_is_no_work_for_a_sync_right_after() {
    let (account, device) = new();
    device.sync();
    account.delete_there(&id(1));
    device.edit(&id(1), "Mine");
    account.server.before(|seen| seen.is("POST sync/push").then(|| Answer::refused(503)));
    let outcome = device.try_sync();
    assert!(outcome.has_pulled && device.is_unsent(&id(1)));
    assert!(outcome.stopped.is_some() && !outcome.has_work_left);
}

#[test]
fn two_syncs_of_one_vault_at_once_are_impossible_and_one_that_ended_leaves_nothing_behind() {
    let (account, device) = new();
    // As another copy of the program has it: a connection and a link of its own
    let path = device.vault.borrow().path();
    let (key, on_server) = (device.key, device.account.clone());
    let found = std::rc::Rc::new(std::cell::Cell::new(None));
    let of_second = found.clone();
    device.once_answered(&account.server, "POST sync/push", move |_| {
        let db = Database::open_another(&path, crate::test_support::database_password()).unwrap();
        let link = crate::ui::operations::sync::SyncLink::default();
        let outcome = crate::sealed_sync::sync_sealed(
            crate::sealed_sync::run::Start {
                conn: db.connection(), key: &key, link: &link, log: &|_| {}, clock: &chrono::Utc::now, endpoint: &on_server.endpoint,
                api_key: &on_server.api_key, is_full: false,
            },
            &mut |_, _| {},
        );
        of_second.set(outcome.stopped.map(|stop| stop.reason));
    });
    device.sync();
    assert_eq!(found.get(), Some(StopReason::AlreadySyncing));
    device.sync();

    // The program was killed: its file is there, and nobody has it
    let file = device.vault.borrow().path().with_file_name(format!("vault.db{}", crate::sealed_sync::LOCK_SUFFIX));
    assert!(file.exists());
    device.sync();
}

#[test]
fn an_error_of_this_device_s_own_is_told() {
    let (_account, device) = new();
    device.conn().execute_batch("ALTER TABLE saved_searches RENAME TO elsewhere").unwrap();
    let outcome = device.try_sync();
    assert_eq!(outcome.stopped.unwrap().reason, StopReason::Failed);
    assert!(outcome.error.is_some());
}

#[test]
fn a_record_of_what_was_held_back_is_over_once_nothing_is_unsent() {
    let (account, device) = new();
    device.versions().create_version(&device.note(&id(1)), super::device::long_ago(), VersionReason::Sync, &device.key).unwrap();
    account.server.before(|seen| (seen.is("POST sync/push")).then(|| Answer::refused(413)));
    assert_eq!(device.sync().held_back.len(), 2);
    account.server.behave();
    // The server's side is taken, with the same text
    let body = note_body(&id(1), "One", &[&token("z"), &device.token(&id(1))]);
    account.put_note(body);
    device.conn().execute("DELETE FROM note_versions", []).unwrap();
    let outcome = device.sync();
    assert!(outcome.held_back.is_empty(), "{:?}", outcome.held_back);

    // A copy there that doesn't open is still bad, whatever is here
    let bad = account.put_note(note_body(&id(2), "Bad", &[&token("b")]));
    account.plant(super::server::WireItem { id: id(3), ..bad });
    device.sync();
    device.wait(Duration::days(2));
    assert_eq!(device.sync().unverified.iter().map(|item| (item.kind, item.id.clone())).collect::<Vec<_>>(), [(ItemKind::Note, id(3))]);
}
