//! The key that a device joins with, its password, and what keeps it out or has it begin again.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;
use std::sync::{Arc, Barrier, Mutex};

use serde_json::json;

use super::items::{one_of_each, EXPECTED};
use super::vault::{assert_joined, join, joiner, key_of, old, old_device, old_device_as, try_to_join, Old};
use crate::change_tests::vault::token;
use crate::crypto::sealed::{generate_sync_key, wrap_sync_key};
use crate::db::Database;
use crate::repository::sealed_key::{KeyPurpose, PendingKey};
use crate::repository::sync::SyncRepository;
use crate::sealed_client::VaultRef;
use crate::sealed_sync::lock;
use crate::sealed_sync::run::StopReason;
use crate::sealed_sync::{join as join_by_password, join_with, join_with_own_key, JoinResult, Joiner};
use crate::sealed_sync_tests::device::{id, note_body, Account, Device, LONG_AGO};
use crate::sealed_sync_tests::keys::{
    apart, change_password, is_owed, is_untold, opens, opens_for, put_first_key, set_local_password, stored, wrap_for,
};
use crate::sealed_sync_tests::server::{Answer, FakeServer, Seen, State, TestAccount};
use crate::sealed_vault::{AccountKey, OpenedWith};
use crate::test_support::{database_password, made_up};
use crate::ui::operations::sync;

fn join_by(device: &Device, password: Option<&str>) -> JoinResult {
    joiner(device, |joiner| join_by_password(joiner, password, &mut |_, _| {}))
}

fn has_other_password(result: &JoinResult) -> bool {
    match result {
        JoinResult::Joined { has_other_password, .. } => *has_other_password,
        _ => panic!("not joined"),
    }
}

/// The result, with nothing stored and nothing sent for it. That the account has been sealed is
/// remembered whenever that is seen.
fn changes_nothing(old: &Old, join: impl FnOnce(&Device) -> JoinResult) -> JoinResult {
    old.account.server.seen();
    let before = old.device.keep();
    let result = join(&old.device);
    assert!(old.device.keep().is_same_but_for(&before, &["sealed_accounts"]), "something was stored");
    assert!(old.account.server.seen().iter().all(|seen| seen.method == "GET"), "something was sent");
    result
}

fn stops_with(result: &JoinResult) -> Option<StopReason> {
    match result {
        JoinResult::Stopped { stop, .. } => Some(stop.reason),
        _ => None,
    }
}

fn key_writes(server: &FakeServer) -> usize {
    server.seen().iter().filter(|seen| seen.is("PUT vault/key")).count()
}

// ---------------------------------------------------------------- The password

#[test]
fn a_device_joins_with_the_account_s_password() {
    let old = one_of_each();
    let password = made_up();
    set_local_password(&old.device, &password);
    wrap_for(&old.account, &password, 1);
    let result = join_by(&old.device, Some(&password));
    assert!(!has_other_password(&result) && !is_untold(&old.device) && !is_owed(&old.device));
    assert_joined(&old.device);
    assert_eq!(key_writes(&old.account.server), 0);
    assert_eq!(old.ending(), EXPECTED);
}

#[test]
fn without_a_password_or_with_a_wrong_one_nothing_changes() {
    let old = one_of_each();
    wrap_for(&old.account, &made_up(), 1);
    assert!(matches!(changes_nothing(&old, |device| join_by(device, None)), JoinResult::NeedsPassword { has_own_key: false, is_in: false }));
    let wrong = made_up();
    assert!(matches!(changes_nothing(&old, |device| join_by(device, Some(&wrong))), JoinResult::WrongPassword { has_own_key: false, is_in: false }));
}

#[test]
fn the_account_s_password_need_not_be_this_vault_s() {
    let old = old();
    let (ours, theirs) = (made_up(), made_up());
    set_local_password(&old.device, &ours);
    wrap_for(&old.account, &theirs, 1);
    assert!(has_other_password(&join_by(&old.device, Some(&theirs))));
    assert!(is_untold(&old.device), "the user is told");
    assert_eq!(key_writes(&old.account.server), 0);
    assert!(opens(&old.account, &theirs));
    assert!(crate::vault::unlock(old.device.conn(), &crate::crypto::CryptoService::new(), &ours).is_ok(), "that stays");
}

/// In another copy of the program, just as the key is stored
#[test]
fn a_password_that_changes_as_it_joins_is_another_than_the_account_s() {
    let old = old();
    let (before, now) = (made_up(), made_up());
    set_local_password(&old.device, &before);
    wrap_for(&old.account, &before, 1);
    let (path, key, mut passed) = (old.device.vault.borrow().path(), old.device.key, 0);
    Device::at_points(move |_| {
        // The first thing that it stores is the generation, once the password has opened the key
        if passed == 0 {
            let db = Database::open_another(&path, database_password()).unwrap();
            crate::vault::store_local_envelope(db.connection(), &crate::crypto::CryptoService::new(), &now, &key).unwrap();
        }
        passed += 1;
    });
    let result = join_by(&old.device, Some(&before));
    Device::at_no_points();
    assert!(has_other_password(&result) && is_untold(&old.device));
}

#[test]
fn a_key_that_no_password_opens_changes_nothing() {
    let old = one_of_each();
    let (password, user) = (made_up(), old.account.on_server.user_id.clone());
    let good = wrap_sync_key(&old.account.sync_key(), &password, &user, 1).unwrap();
    let another = wrap_sync_key(&generate_sync_key(), &password, &user, 1).unwrap();
    for (about, wrapped, reason) in [
        ("so many iterations would take for ever", good.replace("1000000", "4000000000"), StopReason::UnreadableKey),
        ("so few are none of ours", good.replace("1000000", "1000"), StopReason::UnreadableKey),
        ("too long", format!("{good}{}", " ".repeat(100_000)), StopReason::ReplyTooLarge),
        ("another key than the vault's", another, StopReason::UnreadableKey),
    ] {
        old.account.server.vault(&old.account.on_server, |vault| vault.wrap(&wrapped));
        let result = changes_nothing(&old, |device| join_by(device, Some(&password)));
        assert!(stops_with(&result) == Some(reason), "{about}");
    }
}

// ---------------------------------------------------------------- What keeps it out

#[test]
fn what_keeps_a_device_out_changes_nothing() {
    type Change = fn(&Old);
    let cases: [(StopReason, Change); 7] = [
        (StopReason::ServerEmpty, |old| old.account.server.vault(&old.account.on_server, |vault| vault.empty(0))),
        (StopReason::NeedsUpgrade, |old| old.account.server.vault(&old.account.on_server, |vault| vault.state = State::Legacy)),
        (StopReason::OldServer, |old| {
            old.account.server.before(|seen| seen.path.starts_with("/api/v2/").then(|| Answer::refused(401)));
        }),
        (StopReason::Offline, |old| old.account.server.before(|_| Some(Answer::lost()))),
        (StopReason::LowerGeneration, |old| {
            old.device.sealed().see_generation(&old.account.on_server.user_id, 2).unwrap();
        }),
        (StopReason::Left, |old| {
            old.device.conn().execute("UPDATE sync_metadata SET sync_enabled = 0", []).unwrap();
        }),
        // Connected by a release from before the server said whose the account is
        (StopReason::UnknownUser, |old| {
            old.device.conn().execute("UPDATE sync_metadata SET user_id = NULL", []).unwrap();
            old.account.server.before(|_| panic!("there is nothing to ask"));
        }),
    ];
    for (reason, happens) in cases {
        let old = one_of_each();
        happens(&old);
        let password = made_up();
        for password in [None, Some(password.as_str())] {
            let result = changes_nothing(&old, |device| join_by(device, password));
            assert_eq!(stops_with(&result), Some(reason));
        }
        assert_eq!(stops_with(&changes_nothing(&old, |device| try_to_join(&old.account, device))), Some(reason));
        assert!(!old.device.sealed().is_joined().unwrap());
    }
}

// ---------------------------------------------------------------- Another sync

/// Today's sync, in another copy of the program
fn sync_as_today(path: &std::path::Path, key: &[u8; 32]) -> anyhow::Result<()> {
    let db = Database::open_another(path, database_password()).unwrap();
    sync::sync_vault(
        db.connection(), &crate::crypto::CryptoService::new(), key, false, &|_| {}, &Default::default(), std::time::Instant::now(),
    ).map(|_| ())
}

#[test]
fn a_device_does_not_join_while_it_syncs() {
    let old = one_of_each();
    let another = Database::open_another(&old.device.vault.borrow().path(), database_password()).unwrap();
    for syncing in [lock::alone, lock::beside_others] {
        let syncing = syncing(another.connection()).unwrap();
        let before = old.device.keep();
        let password = made_up();
        for password in [None, Some(password.as_str())] {
            assert!(matches!(join_by(&old.device, password), JoinResult::SyncIsRunning));
        }
        assert!(matches!(try_to_join(&old.account, &old.device), JoinResult::SyncIsRunning));
        assert!(old.device.keep() == before && old.account.server.seen().is_empty());
        drop(syncing);
    }
}

/// It reads what it sends while this device isn't in the account yet, and is asked to wait.
#[test]
fn a_sync_of_today_s_that_runs_keeps_the_device_out_until_it_is_done() {
    let Old { account, device } = one_of_each();
    let (path, key, account_key) = (device.vault.borrow().path(), device.key, key_of(&account, &device));
    let tried = Arc::new(Mutex::new(Vec::new()));
    let results = tried.clone();
    account.server.before(move |seen| {
        if !seen.path.starts_with("/api/v1/sync/pu") {
            return None;
        }
        let db = Database::open_another(&path, database_password()).unwrap();
        let (link, log, clock) = (Default::default(), |_: &str| {}, chrono::Utc::now);
        let joiner = Joiner { conn: db.connection(), key: &key, link: &link, log: &log, clock: &clock };
        results.lock().unwrap().push(matches!(join_with(&joiner, &account_key, &mut |_, _| {}), JoinResult::SyncIsRunning));
        Some(Answer::refused(503))
    });
    sync_as_today(&device.vault.borrow().path(), &device.key).unwrap_err();
    account.server.behave();
    assert_eq!(*tried.lock().unwrap(), [true]);
    assert!(!device.sealed().is_joined().unwrap());
    join(&account, &device);
    let old = Old { account, device };
    assert_eq!(old.ending(), EXPECTED);
}

/// It was waiting, in this program or in another copy of it, and sends nothing in the old format.
#[test]
fn a_sync_of_today_s_that_waited_for_the_joining_syncs_sealed() {
    let old = one_of_each();
    let (path, key) = (old.device.vault.borrow().path(), old.device.key);
    let refused = Rc::new(RefCell::new(Vec::new()));
    let (refusals, during) = (refused.clone(), path.clone());
    Device::at_points(move |_| refusals.borrow_mut().push(sync_as_today(&during, &key).is_err()));
    join(&old.account, &old.device);
    Device::at_no_points();
    assert!(refused.borrow().len() > 10 && refused.borrow().iter().all(|refused| *refused), "the joining has the lock all along");
    old.device.edit(&id(1), "typed since");
    sync_as_today(&path, &key).unwrap();
    let seen = old.account.server.seen();
    let of_version_1: Vec<String> = seen.iter().filter(|seen| seen.path.contains("/v1/sync/p")).map(Seen::line).collect();
    assert_eq!(of_version_1, [""; 0]);
    assert_eq!(old.account.note(&id(1)).unwrap().content, "typed since");
}

// ---------------------------------------------------------------- This device's own key

/// An account that was empty, and that this device gives a key, as with the password that unlocks it
fn with_own_key(password: &str) -> (FakeServer, Device, AccountKey) {
    let server = FakeServer::new();
    let device = apart(server.empty_account());
    device.vault.borrow_mut().app.settings.sync_enabled = false;
    device.write(&id(1), "Mine");
    let key = stored(put_first_key(&device, password).unwrap());
    (server, device, key)
}

fn join_own(device: &Device, key: &AccountKey) -> JoinResult {
    joiner(device, |joiner| join_with(joiner, key, &mut |_, _| {}))
}

fn join_unasked(device: &Device) -> JoinResult {
    joiner(device, |joiner| join_with_own_key(joiner, &mut |_, _| {}))
}

#[test]
fn a_device_that_made_the_key_joins_with_it_and_sends_all_that_it_has() {
    let password = made_up();
    let (server, device, key) = with_own_key(&password);
    assert!(!has_other_password(&join_own(&device, &key)));
    assert_eq!(device.count("pending_key"), 0);
    assert!(opens_for(&device, &server, &password));
    assert_eq!(server.vault(&device.account, |vault| vault.all().len()), 1);
}

/// Whichever way it goes on, the server ends with the password of now.
#[test]
fn a_password_changed_before_it_joins_with_its_own_key_is_the_account_s() {
    let (first, now) = (made_up(), made_up());
    type Goes = fn(&Device, &crate::sealed_vault::AccountKey, &str) -> JoinResult;
    let ways: [Goes; 4] = [
        |device, key, _| join_own(device, key),
        |device, _, now| join_by(device, Some(now)),
        |device, _, _| join_unasked(device),
        // Another password than the two would change nothing, and the next try is right
        |device, _, now| {
            assert!(matches!(join_by(device, Some(&made_up())), JoinResult::WrongPassword { has_own_key: true, is_in: false }));
            assert!(matches!(join_by(device, None), JoinResult::NeedsPassword { has_own_key: true, is_in: false }));
            join_by(device, Some(now))
        },
    ];
    // A move's key too, whichever it was for
    let purposes = ["first", "upgrade", "replace"];
    for (way, goes_on) in ways.iter().enumerate().flat_map(|way| purposes.map(|purpose| ((way.0, purpose), way.1))).filter(|(way, _)| way.0 == 1 || way.1 == "first") {
        let (server, device, key) = with_own_key(&first);
        device.conn().execute("UPDATE pending_key SET purpose = ?1", [way.1]).unwrap();
        change_password(&device, &now);
        let result = goes_on(&device, &key, &now);
        device.sync();
        assert_joined(&device);
        assert!(opens_for(&device, &server, &now), "way {way:?}");
        assert!(!is_owed(&device) && !is_untold(&device) && !has_other_password(&result), "way {way:?}");
    }
}

/// The server has the text that this device made with the password of now, and nobody else's.
#[test]
fn an_own_key_under_this_vault_s_password_is_said_to_be_that() {
    let (password, older) = (made_up(), made_up());
    for is_older in [false, true] {
        let (server, device, _) = with_own_key(&password);
        if is_older {
            // A server that was put back to one from before, which this device made too
            let key = device.sealed().pending_key(&device.account.user_id, &device.key).unwrap().unwrap().sync_key;
            let wrapped = wrap_sync_key(&key, &older, &device.account.user_id, 1).unwrap();
            let now = server.vault(&device.account, |vault| std::mem::replace(&mut vault.wrapped_key, wrapped.clone()));
            let vault = device.sealed().vault_to_come().unwrap().unwrap();
            device.sealed().remember_wrapping(&vault, &wrapped).unwrap();
            device.sealed().remember_wrapping(&vault, &now).unwrap();
        }
        server.seen();
        let result = join_unasked(&device);
        assert_eq!((has_other_password(&result), is_untold(&device)), (is_older, is_older), "older: {is_older}");
        assert_eq!(key_writes(&server), 0);
    }
}

/// The one that it wrapped last can be for the vault that it's leaving: an answer there was lost, so it
/// finds its own text again. What it has of the other vault is still the password of now.
#[test]
fn a_wrapping_for_the_vault_before_makes_no_other_password_of_this_one() {
    let account = Account::new();
    let old = Old { device: old_device(&account), account };
    join(&old.account, &old.device);
    let (device, server, user_id) = (&old.device, &old.account.server, old.account.on_server.user_id.clone());
    let (sync_key, generation) = (generate_sync_key(), old.account.on_server.generation + 1);
    let pending = PendingKey { user_id: user_id.clone(), purpose: KeyPurpose::Replace, sync_key, generation, move_id: Some(made_up()) };
    device.sealed().save_pending_key(&pending, &device.key).unwrap();

    server.after(|seen, answer| if seen.is("PUT vault/key") { Answer::lost() } else { answer });
    change_password(device, &made_up());
    server.behave();
    assert_eq!(change_password(device, &made_up()), None);
    // The move goes through, with the key as the password of now has wrapped it
    let vault = VaultRef { generation, key_id: pending.key_id() };
    let wrapped = device.sealed().owed_key(&vault).unwrap().unwrap().wrapped_key;
    device.sealed().drop_owed_to(&vault).unwrap();
    server.vault(&old.account.on_server, |there| {
        there.empty(0);
        (there.state, there.generation, there.key_id) = (State::Ready, generation, vault.key_id);
        there.wrap(&wrapped);
    });
    server.seen();
    let result = join_unasked(device);
    assert!(!has_other_password(&result) && !is_untold(device));
    assert_eq!(key_writes(server), 0);
}

/// Another device joined with that key and has changed the password since.
#[test]
fn an_own_key_under_a_password_that_nobody_here_knows_is_joined_with_all_the_same() {
    let (first, theirs) = (made_up(), made_up());
    let (server, mut device, key) = with_own_key(&first);
    let other = apart(server.another(&device.account));
    other.vault.borrow_mut().app.settings.sync_enabled = false;
    assert!(matches!(join_by(&other, Some(&first)), JoinResult::Joined { .. }));
    assert_eq!(change_password(&other, &theirs), None);

    assert!(matches!(join_by(&device, Some(&first)), JoinResult::WrongPassword { has_own_key: true, is_in: false }));
    assert!(!device.sealed().is_joined().unwrap());
    let before = device.keep();
    for by_itself in [true, false] {
        device.put_back(&before);
        let result = if by_itself { join_unasked(&device) } else { join_own(&device, &key) };
        assert!(matches!(result, JoinResult::Joined { .. }));
        if by_itself {
            assert!(has_other_password(&result), "which is to be said");
        }
        device.sync();
        assert!(opens_for(&device, &server, &theirs), "and nobody undoes it");
    }
}

/// As after a move that this device had begun, if the account has the first one that it made.
#[test]
fn a_key_that_is_not_the_account_s_may_have_this_device_s_own_beside_it() {
    let (_server, device, _) = with_own_key(&made_up());
    let other = AccountKey::of(generate_sync_key(), 1, None, OpenedWith::Another);
    let result = join_own(&device, &other);
    assert!(matches!(&result, JoinResult::Stopped { stop, has_own_key: true, is_in: false, .. } if stop.reason == StopReason::Moving), "{result:?}");
}

#[test]
fn a_key_that_is_not_the_account_s_any_more_joins_nothing() {
    let (server, device, key) = with_own_key(&made_up());
    let keys = crate::crypto::sealed::SyncKeys::derive(&generate_sync_key());
    server.vault(&device.account, |vault| vault.key_id = keys.key_id().to_string());
    assert_eq!(stops_with(&join_own(&device, &key)), Some(StopReason::Moving));
    assert_eq!(stops_with(&join_unasked(&device)), Some(StopReason::NeedsKey));
    assert!(!device.sealed().is_joined().unwrap());
}

/// The server's text is broken, and this device's own key would do all the same. Whoever joins is told.
#[test]
fn a_key_that_no_password_opens_may_be_this_device_s_own() {
    let password = made_up();
    let (server, device, _) = with_own_key(&password);
    server.vault(&device.account, |vault| vault.wrap("no key"));
    let result = join_by(&device, Some(&password));
    assert!(matches!(&result, JoinResult::Stopped { stop, has_own_key: true, is_in: false, .. } if stop.reason == StopReason::UnreadableKey), "{result:?}");
    assert!(has_other_password(&join_unasked(&device)), "nobody knows what opens it");
}

#[test]
fn an_own_key_that_can_not_be_read_any_more_needs_the_password() {
    let password = made_up();
    let (_, device, _) = with_own_key(&password);
    device.conn().execute("UPDATE pending_key SET sync_key = 'damaged'", []).unwrap();
    assert!(matches!(join_unasked(&device), JoinResult::NeedsPassword { has_own_key: false, is_in: false }));
    assert!(matches!(join_by(&device, Some(&password)), JoinResult::Joined { .. }));
}

// ---------------------------------------------------------------- Another key meanwhile

/// The account as another device moves it, just as this one has pulled all of it
fn is_moved_as_it_pulls(old: &Old, password: &str) -> Rc<RefCell<Option<Account>>> {
    let moved: Rc<RefCell<Option<Account>>> = Rc::default();
    let from = Account::existing(&old.account.server, old.account.on_server.clone(), old.account.sync_key());
    let (to, password, mut passed) = (moved.clone(), password.to_string(), 0);
    Device::at_points(move |_| {
        passed += 1;
        if passed == 12 {
            let account = Old::moved(&from);
            wrap_for(&account, &password, 2);
            *to.borrow_mut() = Some(account);
        }
    });
    moved
}

#[test]
fn a_second_key_under_the_same_password_asks_for_nothing() {
    let old = one_of_each();
    let password = made_up();
    wrap_for(&old.account, &password, 1);
    let moved = is_moved_as_it_pulls(&old, &password);
    let result = join_by(&old.device, Some(&password));
    Device::at_no_points();
    assert!(matches!(result, JoinResult::Joined { .. }));
    assert_joined(&old.device);
    let moved = Old { account: moved.take().unwrap(), device: old.device };
    assert_eq!(moved.ending(), EXPECTED);
}

#[test]
fn a_second_key_under_another_password_needs_that_before_anything_goes_up() {
    let old = one_of_each();
    let (first, second) = (made_up(), made_up());
    wrap_for(&old.account, &first, 1);
    let moved = is_moved_as_it_pulls(&old, &second);
    let result = join_by(&old.device, Some(&first));
    Device::at_no_points();
    assert!(matches!(result, JoinResult::NeedsPassword { has_own_key: false, is_in: true }), "the first was right, and it isn't said to be wrong");
    assert!(matches!(join_by(&old.device, Some(&made_up())), JoinResult::WrongPassword { has_own_key: false, is_in: true }));
    assert!(matches!(join_by(&old.device, None), JoinResult::NeedsPassword { has_own_key: false, is_in: true }));
    assert!(old.account.pushes().is_empty());
    assert_eq!(old.device.stops_for(), Some(StopReason::NeedsKey));
    assert!(matches!(join_by(&old.device, Some(&second)), JoinResult::Joined { .. }));
    let moved = Old { account: moved.take().unwrap(), device: old.device };
    assert_eq!(moved.ending(), EXPECTED);
}

/// It's in the account by the first key then, which has to be said, as no sync of version 1 goes on.
#[test]
fn a_second_key_that_can_not_be_read_says_that_this_device_has_joined() {
    let old = one_of_each();
    let password = made_up();
    wrap_for(&old.account, &password, 1);
    let (server, on_server, mut passed) = (old.account.server.clone(), old.account.on_server.clone(), 0);
    Device::at_points(move |_| {
        passed += 1;
        if passed == 12 {
            server.vault(&on_server, |vault| {
                vault.generation += 1;
                vault.wrap("no key");
            });
        }
    });
    let result = join_by(&old.device, Some(&password));
    Device::at_no_points();
    assert!(old.device.sealed().is_joined().unwrap());
    assert!(matches!(&result, JoinResult::Stopped { stop, is_in: true, sync: Some(_), .. } if stop.reason == StopReason::UnreadableKey));
    assert!(old.account.pushes().is_empty());

    // The same if the server isn't reached any more
    old.account.server.after(|_, _| Answer::lost());
    let result = join_by(&old.device, Some(&password));
    old.account.server.behave();
    assert!(matches!(&result, JoinResult::Stopped { is_in: true, .. }));
}

#[test]
fn an_account_whose_key_keeps_changing_is_not_tried_for_ever() {
    let old = one_of_each();
    let password = made_up();
    wrap_for(&old.account, &password, 1);
    let (server, on_server, account_key, user) =
        (old.account.server.clone(), old.account.on_server.clone(), old.account.sync_key(), old.account.on_server.user_id.clone());
    let asked = Arc::new(Mutex::new(0));
    let counted = asked.clone();
    // Wrapped ahead, as that takes a while
    let wrapped: Vec<String> = (2..9).map(|generation| wrap_sync_key(&account_key, &password, &user, generation).unwrap()).collect();
    let pulls = std::cell::Cell::new(0);
    Device::at_points(move |_| {
        pulls.set(pulls.get() + 1);
        if pulls.get() % 8 == 0 {
            *counted.lock().unwrap() += 1;
            server.vault(&on_server, |vault| {
                vault.generation += 1;
                vault.wrap(&wrapped[(vault.generation as usize - 2).min(6)]);
            });
        }
    });
    let result = join_by(&old.device, Some(&password));
    Device::at_no_points();
    assert!(matches!(result, JoinResult::NeedsPassword { is_in: true, .. }), "{result:?}");
    assert!(*asked.lock().unwrap() <= 6);
    assert!(old.account.pushes().is_empty());
}

// ---------------------------------------------------------------- Whole vaults

#[test]
fn a_vault_of_its_own_goes_into_the_account_beside_what_is_there() {
    let old = old();
    old.device.conn().execute("UPDATE sync_metadata SET last_sync_at = NULL", []).unwrap();
    old.device.write(&id(1), "Mine");
    old.device.write(&id(2), "Also mine");
    old.device.bin(&id(2));
    old.device.save_search("My search");
    old.there(3, "Theirs", &["a"]);
    old.search_there(&id(50), "Their search", LONG_AGO, &[&token("s")]);
    join(&old.account, &old.device);
    assert_eq!(old.ending(), [
        "here 1: Mine", "here 2: Also mine, in the bin", "here 3: Theirs", "here search My search", "here search Their search",
        "there 1: Mine", "there 2: Also mine, in the bin", "there 3: Theirs", "there search My search", "there search Their search",
    ]);
}

/// It was off as the others moved, and has missed a lot. So have they.
#[test]
fn a_device_that_was_off_for_months_gets_all_that_it_missed() {
    let old = old();
    let chain = |to: usize| (0..=to).rev().map(|n| token(&format!("r{n}"))).collect::<Vec<_>>();
    for number in 1..=250 {
        old.device.write(&id(number), &format!("text {number}"));
        old.set_note(number, json!({
            "created_at": LONG_AGO, "modified_at": LONG_AGO, "synced_at": LONG_AGO, "needs_sync": false, "content_hash": token("r0"),
            "hash_chain": [token("r0")], "accepted_token": token("r0"),
        }));
        let put = |text: &str, chain: &[String]| old.account.put_note(note_body(&id(number), text, &chain.iter().map(String::as_str).collect::<Vec<_>>()));
        match number % 5 {
            0 => { put(&format!("text {number}"), &chain(0)); }
            1 => { put(&format!("newer {number}"), &chain(30)); }
            2 => { old.account.put_deletion(crate::repository::sealed::ItemKind::Note, &id(number), &chain(9).iter().map(String::as_str).collect::<Vec<_>>()); }
            // So long ago that the chain doesn't reach back to it
            3 => { put(&format!("newer {number}"), &chain(90)[..60]); }
            _ => old.device.edit(&id(number), &format!("typed {number}")),
        };
    }
    let outcome = join(&old.account, &old.device);
    assert!(outcome.conflicts.is_empty() && outcome.lost_by_server.is_empty());
    for number in 1..=250 {
        let (here, there) = (old.device.note(&id(number)), old.account.note(&id(number)));
        let expected = match number % 5 {
            0 | 2 => format!("text {number}"), // So many deletions wait for the user's yes
            1 | 3 => format!("newer {number}"),
            _ => format!("typed {number}"),
        };
        assert_eq!((here.content, here.deleted), (expected.clone(), false));
        assert_eq!(there.map(|note| note.content), (number % 5 != 2).then_some(expected));
        if number % 5 == 3 {
            assert_eq!(old.device.history_texts(&id(number)), BTreeSet::from([format!("text {number}")]), "it can't tell, and keeps it");
        }
    }
    assert_eq!(old.device.count("held_deletions"), 50);
    old.device.sync();
    assert_eq!(old.account.server.vault(&old.account.on_server, |vault| vault.all().iter().filter(|item| item.gone).count()), 50);
}

/// Both have unsent work, and some of it on the same note. Each lets the other go first at every point.
#[test]
fn two_devices_that_join_at_once_end_with_the_same() {
    let (server, mut came_back) = (FakeServer::new(), 0);
    for nth in 0..45 {
        let account = Account::on(&server);
        let again = Account::existing(&server, account.on_server.clone(), account.sync_key());
        let [first, second] = [account, again].map(|account| Old { device: old_device(&account), account });
        for (old, name) in [(&first, "first"), (&second, "second")] {
            old.note(1, &["a"]);
            old.edited(2);
            old.device.edit(&id(2), &format!("typed by the {name}"));
            old.device.write(&id(if name == "first" { 3 } else { 4 }), &format!("new by the {name}"));
        }
        // One deleted for good what the other still has, and the old server never heard of it
        second.note(5, &["a"]);
        first.deleted(5, super::vault::LATER);
        let second = Rc::new(second);
        let (other, mut passed) = (second.clone(), 0);
        Device::at_points(move |_| {
            passed += 1;
            if passed == nth + 1 {
                join(&other.account, &other.device);
            }
        });
        join(&first.account, &first.device);
        Device::at_no_points();
        if !second.device.sealed().is_joined().unwrap() {
            join(&second.account, &second.device);
        }
        for _ in 0..2 {
            first.device.sync();
            second.device.sync();
        }
        let in_conflict = |old: &Old| old.device.conflict(&id(2)).is_some();
        assert!(in_conflict(&first) != in_conflict(&second), "at {nth}: one of the two is told");
        for old in [&first, &second] {
            assert_eq!(old.device.text(&id(1)), "text 1", "at {nth}");
            assert_eq!(old.device.text(&id(3)), "new by the first", "at {nth}");
            assert_eq!(old.device.text(&id(4)), "new by the second", "at {nth}");
            let texts = old.device.all_texts();
            assert!(!in_conflict(old) || texts.contains("typed by the first") && texts.contains("typed by the second"), "at {nth}: {texts:?}");
        }
        let is_here = [&first, &second].map(|old| old.device.find(&id(5)).is_some_and(|note| !note.deleted));
        assert_eq!(is_here[0], is_here[1], "at {nth}");
        came_back += is_here[0] as usize;
    }
    // Uploaded while that deletion was on its way: nobody can say that it meant this note, which then stays
    assert!((1..=4).contains(&came_back), "{came_back}");
}

/// Two devices of an account that has nothing yet, each in a thread of its own, on the server of these
/// tests or a real one: `acceptance` calls it with both. The second has work that it never sent.
pub fn at_once_through_a_server(devices: [TestAccount; 2]) {
    let password = made_up();
    stored(put_first_key(&apart(devices[0].clone()), &password).unwrap());
    let together = Arc::new(Barrier::new(2));
    let threads: Vec<_> = devices.into_iter().enumerate().map(|(place, on_server)| {
        let (together, password) = (together.clone(), password.clone());
        std::thread::spawn(move || {
            let device = old_device_as(on_server);
            set_local_password(&device, &password);
            // `Old` wants an account, which nobody asks for anything here
            let old = Old { account: Account::new(), device };
            (1..=30).for_each(|number| old.note(number, &["base"]));
            let mut file = None;
            if place == 1 {
                (1..=3).for_each(|number| {
                    old.edit(number);
                    old.device.edit(&id(number), &format!("typed {number}"));
                });
                old.device.write(&id(40), "new");
                file = Some(old.device.attach(&id(40), "A file"));
                old.device.save_search("Work");
            }
            together.wait();
            assert!(!has_other_password(&join_by(&old.device, Some(&password))));
            assert_joined(&old.device);
            for _ in 0..3 {
                together.wait();
                let outcome = old.device.sync();
                assert!(outcome.unverified.is_empty() && outcome.held_back.is_empty() && outcome.lost_by_server.is_empty());
            }
            assert_eq!(old.device.count("notes WHERE needs_sync = 1") + old.device.count("note_sync_metadata WHERE last_sync_status = 'conflict'"), 0);
            let texts: BTreeMap<String, (String, Option<String>)> = old.device.notes().list(false, &old.device.key).unwrap().into_iter()
                .map(|note| (note.id, (note.content, note.content_hash))).collect();
            (texts, old.device.search_names(), file)
        })
    }).collect();
    let [(one, its_searches, _), (two, searches, file)]: [_; 2] = threads.into_iter().map(|thread| thread.join().unwrap()).collect::<Vec<_>>().try_into().unwrap();
    assert_eq!((&one, its_searches), (&two, searches));
    assert_eq!(one.len(), 31);
    for number in 1..=30 {
        assert_eq!(one[&id(number)].0, if number <= 3 { format!("typed {number}") } else { format!("text {number}") });
    }
    assert_eq!(one[&id(40)].0, "new");
    assert!(file.is_some());
}

/// What the sync that goes on is asked through: the app's own, which knows of no joining
#[test]
fn the_app_s_next_sync_goes_on_with_a_joining() {
    let old = one_of_each();
    old.account.server.before(|seen| seen.is("POST sync/pull").then(Answer::lost));
    assert_eq!(stops_with(&try_to_join(&old.account, &old.device)), Some(StopReason::Offline));
    assert!(old.device.sealed().is_joined().unwrap() && old.device.sealed().is_joining().unwrap());
    old.account.server.behave();
    old.device.act(|vault| sync::perform_sync(&mut vault.app, false)).unwrap();
    assert_joined(&old.device);
    assert_eq!(old.ending(), EXPECTED);
}

/// It leaves the account half-way, and joins again. Nothing of the first time counts.
#[test]
fn a_device_that_left_while_joining_begins_anew() {
    let old = one_of_each();
    old.account.server.store().page_limit = 4;
    let answered = Arc::new(Mutex::new(0));
    old.account.server.before(move |seen| {
        let mut answered = answered.lock().unwrap();
        *answered += seen.is("POST sync/pull") as usize;
        (*answered == 3).then(Answer::lost)
    });
    try_to_join(&old.account, &old.device);
    old.account.server.behave();
    assert!(old.device.count("notes WHERE brought = 1") > 0);
    old.device.sealed().leave().unwrap();
    assert!(!old.device.sealed().is_joining().unwrap());
    SyncRepository::new(old.device.conn()).record_sealed_pull(chrono::Utc::now()).unwrap();
    join(&old.account, &old.device);
    assert_eq!(old.ending(), EXPECTED);
}

/// How long it takes, and how many requests. The second device has all of it as the first had.
#[test]
#[ignore = "takes long, and measures"]
fn two_thousand_notes_with_versions() {
    let server = FakeServer::new();
    let account = Account::on(&server);
    let again = Account::existing(&server, account.on_server.clone(), account.sync_key());
    let devices = [account, again].map(|account| Old { device: old_device(&account), account });
    for old in &devices {
        old.device.conn().execute_batch("BEGIN").unwrap();
        for number in 1..=2000 {
            // Not with the interface, which reads the whole list each time
            let note = crate::models::Note { id: id(number), ..crate::models::Note::new(format!("text {number} {}", "word ".repeat(400))) };
            old.device.notes().create_as_given(&note, &old.device.key).unwrap();
            for version in 1..=3 {
                let of_then = crate::models::Note { version, content: format!("{version} {}", "word ".repeat(400)), ..note.clone() };
                old.device.versions().create_version(&of_then, crate::sealed_sync_tests::device::long_ago(), crate::repository::VersionReason::Sync, &old.device.key).unwrap();
            }
        }
        old.mark_up_to(2000, &["b", "a"]);
        old.device.conn().execute("UPDATE note_versions SET created_at = ?1", [crate::sealed_sync_tests::device::long_ago().to_rfc3339()]).unwrap();
        old.device.conn().execute_batch("COMMIT").unwrap();
    }
    for (old, what) in devices.iter().zip(["sends all", "has all"]) {
        server.seen();
        let begun = std::time::Instant::now();
        let outcome = join(&old.account, &old.device);
        let took = begun.elapsed();
        let mut requests: BTreeMap<String, usize> = BTreeMap::new();
        server.seen().iter().for_each(|seen| *requests.entry(format!("{} {}", seen.method, seen.path.rsplit('/').next().unwrap_or(""))).or_default() += 1);
        eprintln!("MEASURED {what}: {took:?}, pulled {}, pushed {}, {requests:?}", outcome.pulled, outcome.pushed);
        assert_eq!(old.device.count("notes"), 2000);
    }
    assert_eq!(server.vault(&devices[0].account.on_server, |vault| vault.all().len()), 8000);
}
