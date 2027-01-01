//! Who may move an account, and which password opens it afterwards

use rusqlite::params;
use serde_json::json;

use super::*;
use crate::repository::sealed::SealedSyncRepository;
use crate::repository::sealed_key::KeyPurpose;
use crate::sealed_sync::run::StopReason;
use crate::sealed_sync_tests::device::id;
use crate::sealed_sync_tests::keys::{change_password_of, is_owed, is_untold, opens, wrap_for};
use crate::sealed_sync_tests::server::{Answer, Seen};
use crate::ui::operations::envelope;

/// Nothing may be sent, and nothing kept
#[track_caller]
fn assert_nothing_done(server: &FakeServer, device: &Device) {
    assert!(!lines(server).iter().any(|line| line.contains("vault/next")));
    assert_eq!(device.count("pending_key"), 0);
}

#[test]
fn an_account_is_only_moved_by_who_can_read_it() {
    let world = OldWorld::new();
    world.there("note", &id(1), "groceries", json!({}));
    let outcome = Ask::upgrade(&made_up()).by(&world.device);
    assert!(matches!(outcome.result, MoveResult::WrongPassword), "{outcome:?}");
    assert_nothing_done(&world.server, &world.device);

    // Another device has changed the account's. This vault's is no mistake
    let other = made_up();
    world.wrap(&other);
    let outcome = world.ask().by(&world.device);
    assert!(matches!(outcome.result, MoveResult::NeedsPassword), "{outcome:?}");
    assert_nothing_done(&world.server, &world.device);

    // With a way of wrapping that isn't known, no password is wrong
    world.old(|old| old.wrapped_key.as_mut().unwrap().0["kdfIterations"] = json!(5));
    assert_eq!(stop_of(&Ask::upgrade(&other).by(&world.device)), (MoveStop::Sync(StopReason::UnreadableKey), false));
    world.wrap(&other);
    world.device.conn().execute("UPDATE sync_metadata SET user_id = NULL", []).unwrap();
    assert_eq!(stop_of(&Ask::upgrade(&other).by(&world.device)), (MoveStop::Sync(StopReason::UnknownUser), false));
    assert_nothing_done(&world.server, &world.device);
}

/// An account whose key was never wrapped is under the one of whoever has synced it.
#[test]
fn an_account_without_a_key_is_moved_by_who_has_synced_it_and_can_read_it() {
    let without = || {
        let world = OldWorld::new();
        world.there("note", &id(1), "groceries", json!({}));
        world.old(|old| old.wrapped_key = None);
        world
    };
    let world = without();
    assert!(matches!(Ask::upgrade(&made_up()).by(&world.device).result, MoveResult::WrongPassword));
    assert_nothing_done(&world.server, &world.device);
    assert_eq!(assert_done(&world.device, &world.ask().by(&world.device)), (0, false));
    assert_eq!(texts_of(&world.account()), set(["note groceries"]));

    let world = without();
    has_synced(&world.device, false);
    world.server.before(|seen| (seen.is("POST v1/sync/") && seen.format.is_none()).then(|| Answer::refused(400)));
    assert_eq!(stop_of(&world.ask().by(&world.device)), (MoveStop::NoKey, false));
    assert_nothing_done(&world.server, &world.device);

    // Of another key than what is there
    let world = without();
    let content = encrypted("groceries", &[9; 32]);
    world.there("note", &id(1), "", json!({ "content": content, "tags": [] }));
    world.there("deletion", &id(2), "", json!({}));
    assert_eq!(stop_of(&world.ask().by(&world.device)), (MoveStop::ForeignKey, false));
    assert_nothing_done(&world.server, &world.device);
}

/// The password opened the account's key, so that isn't foreign.
#[test]
fn an_account_whose_only_note_is_damaged_says_that_of_the_note() {
    let world = OldWorld::new();
    world.there("note", &id(1), "", json!({ "content": "nonsense" }));
    let left = left_of(world.ask().by(&world.device));
    assert_eq!((left.len(), left[0].name.id.as_str(), left[0].field.as_deref()), (1, id(1).as_str(), Some("content")));
}

/// It can have been added to with this vault's own key before the two were known to differ.
#[test]
fn what_either_key_opens_is_moved() {
    let world = OldWorld::new();
    let (other, accounts) = (made_up(), *generate_sync_key());
    let crypto = CryptoService::new();
    let wrapping_key = crypto.derive_wrapping_key(&other, &world.on_server.user_id).unwrap();
    let blob = serde_json::to_string(&crypto.wrap_master_key(&wrapping_key, &accounts).unwrap()).unwrap();
    world.old(|old| old.wrap(json!({ "blob": blob, "kdfVersion": WRAPPING_KDF_VERSION, "kdfIterations": WRAPPING_ITERATIONS })));
    world.there("note", &id(1), "by this vault's", json!({}));
    world.there("note", &id(2), "", json!({ "content": encrypted("by the account's", &accounts), "tags": [] }));
    world.server.before(|seen| (seen.is("POST v1/sync/") && seen.format.is_none()).then(|| Answer::refused(400)));
    assert_eq!(assert_done(&world.device, &Ask::upgrade(&other).by(&world.device)), (0, true));
    assert_eq!(texts_of(&world.account()), set(["note by this vault's", "note by the account's"]));
}

// ---------------------------------------------------------------- A password that isn't this vault's

/// What the app does for the account's key as this vault is unlocked, and the sync after that
fn unlock(device: &Device, password: &str) {
    device.act(|vault| envelope::repair_server_key(&mut vault.app, password).unwrap());
    device.sync();
}

/// A device and the move that gives its account another password than this vault has
struct Chosen {
    server: FakeServer,
    device: Device,
    own: String,
    chosen: String,
    ask: Ask,
}

const UPGRADE_AND_REPLACEMENT: [fn() -> (&'static str, Chosen); 2] = [chosen_at_an_upgrade, chosen_at_a_replacement];

fn chosen() -> [(&'static str, Chosen); 2] {
    UPGRADE_AND_REPLACEMENT.map(|make| make())
}

fn chosen_at_an_upgrade() -> (&'static str, Chosen) {
    let old = OldWorld::new();
    old.there("note", &id(1), "groceries", json!({}));
    let chosen = made_up();
    old.wrap(&chosen);
    ("upgrade", Chosen { server: old.server.clone(), own: old.password.clone(), ask: Ask::upgrade(&chosen), chosen, device: old.device })
}

fn chosen_at_a_replacement() -> (&'static str, Chosen) {
    let new = NewWorld::new();
    let chosen = made_up();
    let ask = Ask { new_password: Some(chosen.clone()), ..new.ask() };
    ("replacement", Chosen { server: new.server, own: new.password, chosen, ask, device: new.device })
}

/// The account keeps it, whatever this vault's does.
#[track_caller]
fn assert_kept(name: &str, Chosen { server, device, own, chosen, .. }: &Chosen) {
    for step in ["after the move", "after an unlock", "after a change of this vault's"] {
        let account = account_of(server, device);
        assert!(opens(&account, chosen), "{name}: {step}");
        assert!(!opens(&account, own), "{name}: {step}");
        assert!(device.sealed().has_other_password().unwrap(), "{name}: {step}");
        match step {
            "after the move" => unlock(device, own),
            // That is its owner's wish, of which the account is told
            _ => return,
        }
    }
}

#[test]
fn a_password_that_was_chosen_for_the_account_stays_though_this_vault_has_another() {
    for (name, world) in chosen() {
        let outcome = world.ask.by(&world.device);
        assert_eq!(assert_done(&world.device, &outcome), (0, true), "{name}");
        assert!(is_untold(&world.device), "{name}");
        assert_kept(name, &world);
    }
}

/// The reply to the commit is lost, and it's found again by this vault's password, which opens nothing of it.
#[test]
fn a_password_that_was_chosen_stays_when_the_commit_is_found_again_later() {
    for (name, world) in chosen() {
        let committed = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        world.server.after(move |seen, answer| {
            committed.fetch_or(seen.is(COMMIT), std::sync::atomic::Ordering::SeqCst);
            if committed.load(std::sync::atomic::Ordering::SeqCst) { Answer::lost() } else { answer }
        });
        let outcome = world.ask.by(&world.device);
        assert_eq!(stop_of(&outcome), (MoveStop::Sync(StopReason::Offline), true), "{name}");
        world.server.behave();

        // A slip says so, and changes nothing
        let wrong = Ask { password: made_up(), new_password: None, ..world.ask.clone() }.by(&world.device);
        let MoveResult::Done { join: JoinResult::WrongPassword { has_own_key: true, .. }, .. } = wrong.result else { panic!("{name}: {wrong:?}") };
        let own = Ask { password: world.own.clone(), new_password: None, ..world.ask.clone() };
        assert_eq!(assert_done(&world.device, &own.by(&world.device)), (0, true), "{name}");
        assert_kept(name, &world);
    }
}

/// Another copy of the program changes this vault's password while the move goes on. What that owes the key
/// doesn't go in place of the chosen one.
#[test]
fn a_password_that_was_chosen_stays_when_this_vaults_is_changed_during_the_move() {
    for line in [ITEMS, COMMIT] {
        for (name, mut world) in chosen() {
            let new = made_up();
            world.device.write(&id(7), "so that something is sent");
            change_when(&world.server, &world.device, line, &new);
            let outcome = world.ask.by(&world.device);
            assert_eq!(assert_done(&world.device, &outcome), (0, true), "{name} {line}");
            world.own = new;
            world.server.behave();
            assert_kept(name, &world);
        }
    }
}

/// Also between the commit and the moment that this device is in the account, whenever that is
#[test]
fn a_password_that_was_chosen_stays_when_this_vaults_is_changed_before_this_device_is_in() {
    // Beside each other: every moment needs keys from several new passwords
    let both = UPGRADE_AND_REPLACEMENT.map(|make| std::thread::spawn(move || {
        let moments = (0..).take_while(|&nth| stays_when_changed_at(make, nth)).count();
        assert!(moments > 2, "only {moments} moments");
    }));
    both.into_iter().for_each(|one| one.join().unwrap());
}

/// Change the vault's password at this moment after the commit. Whether there was such a moment
fn stays_when_changed_at(make: fn() -> (&'static str, Chosen), nth: usize) -> bool {
    let (name, mut world) = make();
    let new = made_up();
    let committed = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let seen_it = committed.clone();
    world.server.after(move |seen, answer| {
        seen_it.fetch_or(seen.is(COMMIT), std::sync::atomic::Ordering::SeqCst);
        answer
    });
    let (vault, password, changed) = (world.device.vault.clone(), new.clone(), std::rc::Rc::new(std::cell::Cell::new(false)));
    let path = vault.borrow().path();
    let conn = crate::db::Database::open_another(&path, crate::test_support::database_password()).unwrap();
    let (is_changed, mut passed) = (changed.clone(), 0);
    Device::at_points(move |_| {
        let is_in = || SealedSyncRepository::new(conn.connection()).pending_key_id("50000000-0000-4000-8000-000000000000").unwrap().is_none();
        if is_changed.get() || !committed.load(std::sync::atomic::Ordering::SeqCst) || is_in() {
            return;
        }
        passed += 1;
        if passed > nth {
            is_changed.set(true);
            change_password_of(&mut vault.borrow_mut().app, &password);
        }
    });
    let outcome = world.ask.by(&world.device);
    Device::at_no_points();
    world.server.behave();
    if changed.get() {
        assert_eq!(assert_done(&world.device, &outcome), (0, true), "{name} at {nth}");
        world.own = new;
        assert_kept(&format!("{name} at {nth}"), &world);
    }
    changed.get()
}

/// Change a vault's password as soon as the server has had a request like this.
fn change_when(server: &FakeServer, device: &Device, line: &'static str, new: &str) {
    let new = new.to_string();
    device.once_answered(server, line, move |vault| change_password_of(&mut vault.app, &new));
}

#[test]
fn the_account_gets_this_vaults_password_of_now_when_that_is_changed_during_the_move() {
    for line in [ITEMS, "GET vault/next", COMMIT] {
        let (old, new) = (OldWorld::new(), NewWorld::new());
        old.there("note", &id(1), "groceries", json!({}));
        new.device.write(&id(1), "groceries");
        for (name, server, device, ask) in [("upgrade", &old.server, &old.device, old.ask()), ("replacement", &new.server, &new.device, new.ask())] {
            let password = made_up();
            change_when(server, device, line, &password);
            let mut outcome = ask.by(device);
            server.behave();
            // The old key was given that password too, and only it says so
            if matches!(outcome.result, MoveResult::NeedsPassword) {
                outcome = Ask { password: password.clone(), ..ask }.by(device);
            }
            assert_eq!(assert_done(device, &outcome), (0, false), "{name} {line}");
            device.sync();
            let account = account_of(server, device);
            assert!(opens(&account, &password), "{name} {line}");
            assert!(!device.sealed().has_other_password().unwrap(), "{name} {line}");
            unlock(device, &password);
            assert!(opens(&account, &password), "{name} {line}");
        }
    }
}

// ---------------------------------------------------------------- A password changed by another device

/// What was sent stays, as the new copy's key is the same.
#[test]
fn a_password_that_another_device_changes_is_asked_for_and_the_move_goes_on_with_it() {
    let world = OldWorld::new();
    world.there("note", &id(1), "groceries", json!({}));
    let other = made_up();
    let crypto = CryptoService::new();
    let wrapping_key = crypto.derive_wrapping_key(&other, &world.on_server.user_id).unwrap();
    let blob = serde_json::to_string(&crypto.wrap_master_key(&wrapping_key, &world.key).unwrap()).unwrap();
    once(&world.server, COMMIT, move |server| {
        server.store().old.as_mut().unwrap().wrap(json!({ "blob": blob, "kdfVersion": WRAPPING_KDF_VERSION, "kdfIterations": WRAPPING_ITERATIONS }));
    });
    let outcome = world.ask().by(&world.device);
    assert!(matches!(outcome.result, MoveResult::NeedsPassword), "{outcome:?}");
    let move_id = move_id_of(&world.device);
    assert!(move_id.is_some());
    world.server.seen();
    assert_eq!(assert_done(&world.device, &Ask::upgrade(&other).by(&world.device)), (0, true));
    assert!(!lines(&world.server).iter().any(|line| line == ITEMS));
    assert!(opens(&world.account(), &other));
}

/// Somebody who gives the account a new password says which it has. That of another device isn't to be lost unseen.
#[test]
fn a_password_that_was_chosen_does_not_go_over_one_that_another_device_gave_meanwhile() {
    let world = NewWorld::new();
    world.device.write(&id(1), "groceries");
    let (others, chosen) = (made_up(), made_up());
    let wrapped = crate::crypto::sealed::wrap_sync_key(&world.account.sync_key(), &others, &world.account.on_server.user_id, 2).unwrap();
    let on = world.account.on_server.clone();
    once(&world.server, COMMIT, move |server| server.vault(&on, |vault| vault.wrap(&wrapped)));
    let ask = Ask { new_password: Some(chosen.clone()), ..world.ask() };
    assert!(matches!(ask.by(&world.device).result, MoveResult::NeedsPassword));
    assert!(opens(&world.account, &others));
    let ask = Ask { password: others, ..ask };
    assert_eq!(assert_done(&world.device, &ask.by(&world.device)), (0, true));
    assert!(opens(&world.moved(), &chosen));
}

#[test]
fn a_key_that_another_device_wraps_anew_under_the_same_password_asks_nobody() {
    let world = NewWorld::new();
    world.device.write(&id(1), "groceries");
    let wrapped = crate::crypto::sealed::wrap_sync_key(&world.account.sync_key(), &world.password, &world.account.on_server.user_id, 2).unwrap();
    let on = world.account.on_server.clone();
    once(&world.server, COMMIT, move |server| server.vault(&on, |vault| vault.wrap(&wrapped)));
    assert_eq!(assert_done(&world.device, &world.ask().by(&world.device)), (0, false));
}

#[test]
fn a_replacement_takes_the_password_that_the_account_has_now_and_no_other() {
    let world = NewWorld::new();
    assert!(matches!(world.ask_with(&made_up()).by(&world.device).result, MoveResult::WrongPassword));
    let other = made_up();
    wrap_for(&world.account, &other, 2);
    assert!(matches!(world.ask().by(&world.device).result, MoveResult::NeedsPassword));
    assert_nothing_done(&world.server, &world.device);
    assert_eq!(assert_done(&world.device, &world.ask_with(&other).by(&world.device)), (0, true));
    assert!(opens(&world.moved(), &other));
}

impl NewWorld {
    fn ask_with(&self, password: &str) -> Ask {
        Ask::replace(password)
    }
}

// ---------------------------------------------------------------- What is known to be this device's

/// Each text that a commit sends is known before that, if it's under this vault's password, and isn't if not.
#[test]
fn a_text_is_known_as_this_devices_only_if_it_is_under_this_vaults_password() {
    let hash_is_known = |device: &Device, seen: &Seen| {
        device.sealed().is_own_wrapping(seen.json()["wrappedKey"].as_str().unwrap()).unwrap()
    };
    let refused = |server: &FakeServer| server.before(|seen| seen.is(COMMIT).then(|| Answer::coded(403, "sealed_sync_off")));
    let commit = |server: &FakeServer| server.seen().into_iter().find(|seen| seen.is(COMMIT)).unwrap();

    let (old, new) = (OldWorld::new(), NewWorld::new());
    for (name, server, device, ask) in [("upgrade", &old.server, &old.device, old.ask()), ("replacement", &new.server, &new.device, new.ask())] {
        refused(server);
        assert!(matches!(ask.by(device).result, MoveResult::SwitchedOff), "{name}");
        assert!(hash_is_known(device, &commit(server)), "{name}");
    }
    for (name, world) in chosen() {
        refused(&world.server);
        assert!(matches!(world.ask.by(&world.device).result, MoveResult::SwitchedOff), "{name}");
        assert!(!hash_is_known(&world.device, &commit(&world.server)), "{name}");
    }
}

/// A move that takes long is wrapped for once, as only the last few texts are known again.
#[test]
fn a_commit_that_is_sent_often_gives_the_account_one_text() {
    let world = NewWorld::new();
    world.server.before(|seen| seen.is(COMMIT).then(|| Answer::coded(409, "copy_changed")));
    assert_eq!(stop_of(&world.ask().by(&world.device)), (MoveStop::KeepsChanging, false));
    let texts: Vec<_> = world.server.seen().iter().filter(|seen| seen.is(COMMIT)).map(|seen| seen.json()["wrappedKey"].clone()).collect();
    assert_eq!(texts.len(), 10);
    assert!(texts.iter().all(|text| *text == texts[0]));
}

#[test]
fn a_move_whose_key_does_not_open_any_more_begins_again() {
    let world = OldWorld::new();
    world.there("note", &id(1), "groceries", json!({}));
    world.server.before(|seen| seen.is(COMMIT).then(|| Answer::refused(503)));
    world.ask().by(&world.device);
    world.server.behave();
    let before = world.device.sealed().move_record(&world.on_server.user_id).unwrap().unwrap();
    assert_eq!(before.purpose, KeyPurpose::Upgrade);
    world.device.conn().execute("UPDATE pending_key SET sync_key = ?1", params![encrypted("nonsense", &[3; 32])]).unwrap();
    assert_done(&world.device, &world.ask().by(&world.device));
    assert_ne!(world.account().keys.key_id(), before.key_id);
    assert_eq!(texts_of(&world.account()), set(["note groceries"]));
}

/// The account's old server was away when this vault got another password. Somebody who changed one that
/// leaked isn't to find the account under it for good.
#[test]
fn a_change_of_password_that_the_old_server_lacks_is_finished_before_the_account_moves() {
    let world = OldWorld::new();
    world.there("note", &id(1), "groceries", json!({}));
    world.sync(&world.device);
    let new = made_up();
    world.server.before(|seen| seen.path.ends_with("wrapped-key").then(|| Answer::refused(503)));
    world.device.act(|vault| change_password_of(&mut vault.app, &new));
    world.server.behave();
    assert_eq!(assert_done(&world.device, &Ask::upgrade(&new).by(&world.device)), (0, false));
    let account = world.account();
    assert!(opens(&account, &new) && !opens(&account, &world.password));
    unlock(&world.device, &new);
    assert!(!world.device.sealed().has_other_password().unwrap());

    // What neither opens is another device's, and that one's password is asked for
    let world = OldWorld::new();
    let (new, other) = (made_up(), made_up());
    world.device.act(|vault| envelope::repair_server_key(&mut vault.app, &world.password).unwrap());
    world.server.before(|seen| seen.path.ends_with("wrapped-key").then(|| Answer::refused(503)));
    world.device.act(|vault| change_password_of(&mut vault.app, &new));
    world.server.behave();
    world.wrap(&other);
    assert!(matches!(Ask::upgrade(&new).by(&world.device).result, MoveResult::NeedsPassword));
    assert_eq!(assert_done(&world.device, &Ask::upgrade(&other).by(&world.device)), (0, true));
    assert!(opens(&world.account(), &other));
}

/// A sealed account whose server was away when the vault got another password, and that password
fn owing() -> (NewWorld, String) {
    let (world, new) = (NewWorld::new(), made_up());
    world.device.write(&id(1), "groceries");
    world.device.sync();
    world.server.before(|seen| seen.is("PUT vault/key").then(|| Answer::refused(503)));
    world.device.act(|vault| change_password_of(&mut vault.app, &new));
    world.server.behave();
    world.server.seen();
    assert!(is_owed(&world.device) && opens(&world.account, &world.password));
    (world, new)
}

/// Otherwise the person is told that another device has changed the password, which none has.
#[test]
fn a_key_is_replaced_right_after_a_change_of_password_that_the_server_lacks() {
    let another = made_up();
    for chosen in [None, Some(another)] {
        let (world, new) = owing();
        let ask = Ask { new_password: chosen.clone(), ..world.ask_with(&new) };
        assert_eq!(assert_done(&world.device, &ask.by(&world.device)), (0, chosen.is_some()), "{chosen:?}");
        let of_now = chosen.as_ref().unwrap_or(&new);
        assert!(opens(&world.moved(), of_now) && !opens(&world.moved(), &world.password));
        unlock(&world.device, &new);
        assert!(opens(&world.moved(), of_now));
    }
}

/// Another copy of the program, or a sync that was still running, sends what is owed just as the move has read the
/// account. What it read is then from before, and the password that was typed is right
#[test]
fn a_change_of_password_that_arrives_as_the_move_begins_is_not_taken_for_a_wrong_one() {
    let (world, new) = owing();
    let (server, on_server) = (world.server.clone(), world.account.on_server.clone());
    world.device.once_answered(&world.server, "GET vault", move |vault| {
        let sealed = SealedSyncRepository::new(vault.app.db.as_ref().unwrap().connection());
        let (owed, before) = (sealed.owed_to_own_vault().unwrap().unwrap(), sealed.key_updated_at().unwrap());
        let at = server.vault(&on_server, |vault| {
            vault.wrap(&owed.wrapped_key);
            vault.key_updated_at()
        });
        sealed.settle_owed_key(&owed, before.as_deref(), &at).unwrap();
    });
    let outcome = world.ask_with(&new).by(&world.device);
    Device::at_no_points();
    assert_eq!(assert_done(&world.device, &outcome), (0, false));
    assert!(opens(&world.moved(), &new) && !opens(&world.moved(), &world.password));

    // The same of an account from before, whose server had been too busy for this copy of the program
    let (world, new) = owing_an_old_server(true, 503);
    let before = world.old(|old| old.wrapped_key.clone());
    world.wrap(&new);
    let mut sent = world.old(|old| std::mem::replace(&mut old.wrapped_key, before));
    let (server, path, mut reads) = (world.server.clone(), world.device.vault.borrow().path(), 0);
    world.server.after(move |seen, answer| {
        reads += usize::from(seen.path.ends_with("wrapped-key") && seen.method == "GET");
        // The first is this copy's own look, before it sends
        if reads == 2 {
            if let Some(sent) = sent.take() {
                server.store().old.as_mut().unwrap().wrapped_key = Some(sent);
                let other = crate::db::Database::open_another(&path, crate::test_support::database_password()).unwrap();
                assert_eq!(other.connection().execute("UPDATE sync_metadata SET server_key_stale = 0", []).unwrap(), 1);
            }
        }
        answer
    });
    assert_eq!(assert_done(&world.device, &Ask::upgrade(&new).by(&world.device)), (0, false));
    assert!(opens(&world.account(), &new) && !opens(&world.account(), &world.password));
}

/// Somebody who changed a password that leaked isn't to find the new key under it.
#[test]
fn the_password_that_a_vault_had_before_never_replaces_a_key_that_is_still_to_get_the_new_one() {
    // Nothing is replaced before the change has arrived
    let (world, new) = owing();
    world.server.before(|seen| seen.is("PUT vault/key").then(|| Answer::refused(400)));
    for ask in [world.ask(), world.ask_with(&new), Ask { new_password: Some(new.clone()), ..world.ask() }] {
        assert_eq!(stop_of(&ask.by(&world.device)), (MoveStop::Sync(StopReason::UnreadableReply), false));
        assert_nothing_done(&world.server, &world.device);
        assert!(is_owed(&world.device));
    }
    world.server.behave();

    // And by then that one is wrong
    for ask in [world.ask(), world.ask_with(&made_up()), Ask { new_password: Some(new.clone()), ..world.ask() }] {
        let outcome = ask.by(&world.device);
        assert!(matches!(outcome.result, MoveResult::WrongPassword), "{outcome:?}");
        assert_nothing_done(&world.server, &world.device);
    }
    assert_eq!(assert_done(&world.device, &world.ask_with(&new).by(&world.device)), (0, false));
    assert!(opens(&world.moved(), &new) && !opens(&world.moved(), &world.password));
}

/// Another device has changed it too, and that came first
#[test]
fn a_change_of_password_that_came_second_asks_for_the_first_one_before_the_key_is_replaced() {
    let (world, new) = owing();
    let others = made_up();
    wrap_for(&world.account, &others, 2);
    assert!(matches!(world.ask_with(&new).by(&world.device).result, MoveResult::NeedsPassword));
    assert_nothing_done(&world.server, &world.device);
    assert_eq!(assert_done(&world.device, &world.ask_with(&others).by(&world.device)), (0, true));
    assert!(opens(&world.moved(), &others));
}

/// An account from before sealed sync whose server lacked a change of password, and refuses it from then on.
/// `seen`: this vault knows what the server has
fn owing_an_old_server(seen: bool, status: u16) -> (OldWorld, String) {
    let (world, new) = (OldWorld::new(), made_up());
    world.there("note", &id(1), "groceries", json!({}));
    world.sync(&world.device);
    if seen {
        world.device.act(|vault| envelope::repair_server_key(&mut vault.app, &world.password).unwrap());
    }
    world.server.before(|seen| seen.path.ends_with("wrapped-key").then(|| Answer::refused(503)));
    world.device.act(|vault| change_password_of(&mut vault.app, &new));
    world.server.before(move |seen| (seen.path.ends_with("wrapped-key") && seen.method == "PUT").then(|| Answer::refused(status)));
    let metadata = SyncRepository::new(world.device.conn()).get_metadata().unwrap().unwrap();
    assert_eq!((metadata.server_key_seen.is_some(), metadata.server_key_stale), (seen, true));
    (world, new)
}

/// Once servers stop taking anything of version 1, neither password would upgrade the account.
#[test]
fn an_account_is_upgraded_with_the_new_password_though_its_server_never_takes_that_change() {
    for (seen, status) in [(true, 426), (true, 500), (true, 400), (false, 426)] {
        let (world, new) = owing_an_old_server(seen, status);
        // The one that was given up opens the account's key still, and stays refused
        assert!(matches!(world.ask().by(&world.device).result, MoveResult::WrongPassword), "{status}");
        assert_nothing_done(&world.server, &world.device);
        assert_eq!(assert_done(&world.device, &Ask::upgrade(&new).by(&world.device)), (0, false), "{status}");
        let account = world.account();
        assert!(opens(&account, &new) && !opens(&account, &world.password), "{status}");
        assert_eq!(texts_of(&account), set(["note groceries"]));
        unlock(&world.device, &new);
        assert!(!world.device.sealed().has_other_password().unwrap(), "{status}");
    }
}

/// Then the account's password isn't this vault's to give, and its key may be another one.
#[test]
fn what_another_device_did_to_the_key_since_an_owed_change_is_not_undone_by_an_upgrade() {
    let (world, new) = owing_an_old_server(true, 426);
    let others = made_up();
    world.wrap(&others);
    assert!(matches!(Ask::upgrade(&new).by(&world.device).result, MoveResult::NeedsPassword));
    assert_nothing_done(&world.server, &world.device);
    assert_eq!(assert_done(&world.device, &Ask::upgrade(&others).by(&world.device)), (0, true));

    // This vault has never opened the account's, and its own key opens nothing there
    let (world, new) = owing_an_old_server(false, 426);
    world.there("note", &id(1), "", json!({ "content": encrypted("groceries", &[9; 32]), "tags": [] }));
    assert_eq!(stop_of(&Ask::upgrade(&new).by(&world.device)), (MoveStop::ForeignKey, false));
    assert_nothing_done(&world.server, &world.device);
}

/// Releases up to 1.6.2 noted what the server had without opening it. The account would be upgraded with none of its
/// notes, under this vault's key.
#[test]
fn a_key_that_an_older_release_noted_is_not_taken_for_this_vaults() {
    let (world, new) = (OldWorld::new(), made_up());
    world.there("note", &id(1), "", json!({ "content": encrypted("groceries", &[9; 32]), "tags": [] }));
    has_synced(&world.device, true);
    world.wrap_key(&[9; 32], &made_up());
    let seen = world.old(|old| old.wrapped().unwrap()["blob"].as_str().unwrap().to_string());
    world.server.before(|seen| (seen.path.ends_with("wrapped-key") && seen.method == "PUT").then(|| Answer::refused(426)));
    world.device.act(|vault| change_password_of(&mut vault.app, &new));
    world.device.conn().execute("UPDATE sync_metadata SET server_key_seen = ?1, server_key_stale = 1", [CryptoService::new().hash(&seen)]).unwrap();
    assert_eq!(stop_of(&Ask::upgrade(&new).by(&world.device)), (MoveStop::ForeignKey, false));
    assert_nothing_done(&world.server, &world.device);
}
