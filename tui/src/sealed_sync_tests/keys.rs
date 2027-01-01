//! The account's key: the situation that a device finds an account in, an empty account's first
//! key, and a change of password.

use rusqlite::types::Value as Cell;
use serde_json::json;

use super::device::{id, Account, Device};
use super::entries::connect;
use super::server::{Answer, FakeServer, Seen, State, TestAccount};
use crate::crypto::sealed::{generate_sync_key, unwrap_sync_key, wrap_sync_key, SealedDataError, SyncKeys};
use crate::repository::atomically;
use crate::repository::sealed_key::{KeyPurpose, PendingKey};
use crate::repository::sync::SyncRepository;
use crate::sealed_client::SealedSyncError;
use crate::sealed_join_rules::Situation;
use crate::sealed_sync::run::{stop_for, StopReason};
use crate::sealed_vault::{owe_key, AccountKey, AccountVault, FirstKey, KeySent, Over, Reading};
use crate::test_support::made_up;
use crate::ui::operations::{envelope, sync};

// ---------------------------------------------------------------- Helpers

/// A device that is connected to an account, and hasn't joined it
fn apart(account: TestAccount) -> Device {
    let device = Device::apart(account);
    connect(&device);
    device
}

fn joined() -> (Account, Device) {
    let account = Account::in_generation(&FakeServer::new(), 2);
    let device = apart(account.server.another(&account.on_server));
    device.join(&account);
    (account, device)
}

fn vault_of(device: &Device) -> AccountVault<'_> {
    AccountVault::connected(device.conn(), &device.key, &device.link).unwrap().unwrap()
}

fn read(device: &Device) -> Reading {
    vault_of(device).read_situation().unwrap()
}

fn situation(device: &Device) -> Situation {
    read(device).situation
}

fn error_of<T: std::fmt::Debug>(result: anyhow::Result<T>) -> SealedSyncError {
    *result.unwrap_err().downcast_ref().unwrap()
}

/// The key that a first key was stored as
fn stored(first: FirstKey) -> AccountKey {
    match first {
        FirstKey::Stored(key) => key,
        FirstKey::NotEmpty(reading) => panic!("not empty: {reading:?}"),
    }
}

/// Open the wrapped key that the server has now
fn open(device: &Device, password: &str) -> Result<AccountKey, SealedDataError> {
    let vault = vault_of(device);
    let found = vault.read_situation().unwrap().vault.unwrap();
    vault.open_account_key(&found, password).map_err(|error| error.downcast().unwrap())
}

/// The highest generation that a device has seen of its account
fn highest(device: &Device) -> u64 {
    device.sealed().seen_generation(&device.account.user_id).unwrap()
}

/// Put a wrapped key that `password` opens on the server, for a generation
fn wrap_for(account: &Account, password: &str, generation: u64) {
    let wrapped = wrap_sync_key(&account.sync_key(), password, &account.on_server.user_id, generation).unwrap();
    account.server.vault(&account.on_server, |vault| {
        vault.generation = generation;
        vault.wrap(&wrapped);
    });
}

fn join(device: &Device, key: &AccountKey) {
    crate::sealed_sync::join_account(device.conn(), key, &device.key).unwrap();
}

/// Whether the wrapped key on the server opens with a password, to the account's key
fn opens(account: &Account, password: &str) -> bool {
    let (wrapped, generation) = account.server.vault(&account.on_server, |vault| (vault.wrapped_key.clone(), vault.generation));
    unwrap_sync_key(&wrapped, password, &account.on_server.user_id, generation).is_ok_and(|key| *key == account.sync_key())
}

fn change_password(device: &Device, new: &str) -> Option<String> {
    device.act(|vault| {
        vault.app.error = None;
        let key = vault.app.key.unwrap();
        envelope::change_password(&mut vault.app, &made_up(), new, &key).unwrap();
        vault.app.error.take()
    })
}

fn is_owed(device: &Device) -> bool {
    device.sealed().owed_key().unwrap().is_some()
}

fn key_writes(account: &Account) -> Vec<Seen> {
    account.server.seen().into_iter().filter(|seen| seen.is("PUT vault/key")).collect()
}

fn text(key: &str) -> Option<String> {
    Some(rust_i18n::t!(key).to_string())
}

// ---------------------------------------------------------------- The situation

#[test]
fn each_situation_is_read_from_what_the_server_says() {
    let server = FakeServer::new();
    let empty = apart(server.empty_account());
    assert_eq!(situation(&empty), Situation::NewAccount);
    // It has synced this account in the old format
    SyncRepository::new(empty.conn()).record_sealed_pull(chrono::Utc::now()).unwrap();
    assert_eq!(situation(&empty), Situation::ServerEmpty);
    server.vault(&empty.account, |vault| vault.state = State::Legacy);
    assert_eq!(situation(&empty), Situation::NeedsUpgrade);

    server.before(|seen| match seen.path.as_str() {
        path if path.starts_with("/api/v2/") => Some(Answer::refused(401)),
        _ => None,
    });
    let reading = read(&empty);
    assert_eq!((reading.situation, reading.vault), (Situation::OldServer, None));
    server.behave();

    let account = Account::in_generation(&server, 2);
    let device = apart(account.server.another(&account.on_server));
    assert_eq!(situation(&device), Situation::NeedsKey);
    device.join(&account);
    assert_eq!(situation(&device), Situation::Current);
    let there = |change: fn(&mut super::server::Vault)| account.server.vault(&account.on_server, change);
    there(|vault| vault.key_id = super::server::KEY_ID.to_string());
    assert_eq!(situation(&device), Situation::NeedsKey);
    there(|vault| vault.state = State::Empty);
    assert_eq!(situation(&device), Situation::ServerEmpty);
    there(|vault| vault.state = State::Legacy);
    assert_eq!(situation(&device), Situation::NeedsUpgrade);
    there(|vault| vault.generation = 1);
    assert_eq!(situation(&device), Situation::LowerGeneration);
    there(|vault| (vault.state, vault.generation) = (State::Ready, 3));
    assert_eq!(situation(&device), Situation::NeedsKey);
}

#[test]
fn a_key_that_this_device_was_going_to_give_the_account_is_known_again() {
    let account = Account::new();
    let device = apart(account.server.another(&account.on_server));
    let pending = PendingKey {
        user_id: account.on_server.user_id.clone(), purpose: KeyPurpose::Upgrade, sync_key: account.sync_key().into(), generation: 1,
        move_id: Some(made_up()),
    };
    device.sealed().save_pending_key(&pending, &device.key).unwrap();
    assert_eq!(situation(&device), Situation::Committed);

    // It's for this account alone
    let other = PendingKey { user_id: id(98), ..pending };
    device.sealed().save_pending_key(&other, &device.key).unwrap();
    assert_eq!(situation(&device), Situation::NeedsKey);
}

/// Neither who asks nor what becomes of the connection changes what was seen.
#[test]
fn the_highest_generation_is_kept_for_each_account_by_itself() {
    let server = FakeServer::new();
    let (first, second) = (Account::in_generation(&server, 5), Account::in_generation(&server, 2));
    let device = apart(first.on_server.clone());
    let seen = |account: &Account| device.sealed().seen_generation(&account.on_server.user_id).unwrap();
    let password = made_up();
    wrap_for(&first, &password, 5);
    open(&device, &password).unwrap();
    assert_eq!((situation(&device), seen(&first)), (Situation::NeedsKey, 5));

    // Without the account, the number is all that is left of it
    SyncRepository::new(device.conn()).clear_all().unwrap();
    assert_eq!(seen(&first), 5);
    let mut device = device;
    device.account = second.on_server.clone();
    connect(&device);
    device.join(&second);
    let seen = |account: &Account| device.sealed().seen_generation(&account.on_server.user_id).unwrap();
    assert_eq!((situation(&device), seen(&second), seen(&first)), (Situation::Current, 2, 5));

    // The first one's server was put back to before it meanwhile
    SyncRepository::new(device.conn()).clear_all().unwrap();
    server.vault(&first.on_server, |vault| vault.generation = 4);
    device.account = first.on_server.clone();
    connect(&device);
    assert_eq!(situation(&device), Situation::LowerGeneration);
    assert_eq!(device.sealed().seen_generation(&first.on_server.user_id).unwrap(), 5);
    server.vault(&first.on_server, |vault| vault.state = State::Legacy);
    assert_eq!(situation(&device), Situation::LowerGeneration, "whatever state it is in");
}

#[test]
fn a_device_that_joined_an_account_once_is_asked_before_it_fills_it_again() {
    let (account, device) = joined();
    SyncRepository::new(device.conn()).clear_all().unwrap();
    connect(&device);
    account.server.vault(&account.on_server, |vault| vault.empty(0));
    assert_eq!(situation(&device), Situation::ServerEmpty);

    // And never one that has nothing to do with the account
    assert_eq!(situation(&apart(account.server.another(&account.on_server))), Situation::NewAccount);
}

/// The sync goes by the same function, so it stops for what the device has only opened, too.
#[test]
fn a_sync_stops_for_a_generation_below_the_highest_seen() {
    let (account, device) = joined();
    device.sync();
    let password = made_up();
    wrap_for(&account, &password, 9);
    assert_eq!(device.stops_for(), Some(StopReason::NeedsKey));
    assert_eq!(highest(&device), 2, "that is what the server says");
    open(&device, &password).unwrap();
    assert_eq!(highest(&device), 9);
    account.server.vault(&account.on_server, |vault| vault.generation = 2);
    assert_eq!(device.stops_for(), Some(StopReason::LowerGeneration));
}

/// What a server says of the generation is only believed once a key has opened for it. Otherwise
/// one reply that is wrong would stop the sync for good.
#[test]
fn one_reply_that_names_a_generation_far_ahead_stops_no_later_sync() {
    let (account, device) = joined();
    let newcomer = apart(account.server.another(&account.on_server));
    device.write(&id(1), "One");
    let password = made_up();
    wrap_for(&account, &password, 2);
    let name = |generation| account.server.vault(&account.on_server, |vault| vault.generation = generation);

    name(1 << 40);
    assert_eq!(device.stops_for(), Some(StopReason::NeedsKey));
    assert_eq!(situation(&newcomer), Situation::NeedsKey);
    // The wrapped key says itself which generation it's for
    for device in [&device, &newcomer] {
        assert!(matches!(open(device, &password), Err(SealedDataError::WrongPassword)));
    }
    assert_eq!((highest(&device), highest(&newcomer)), (2, 1));

    name(2);
    device.sync();
    assert_eq!(account.note(&id(1)).unwrap().content, "One");
    assert_eq!(situation(&newcomer), Situation::NeedsKey);
    join(&newcomer, &open(&newcomer, &password).unwrap());
    newcomer.sync();
    assert_eq!((newcomer.text(&id(1)), highest(&newcomer)), ("One".to_string(), 2));
}

/// An account that was sealed once never goes back to the old format, whoever asks.
#[test]
fn an_account_that_was_sealed_is_no_old_one_again() {
    let (account, device) = joined();
    let newcomer = apart(account.server.another(&account.on_server));
    assert_eq!((situation(&device), situation(&newcomer)), (Situation::Current, Situation::NeedsKey));
    account.server.vault(&account.on_server, |vault| (vault.state, vault.generation) = (State::Legacy, 0));
    assert_eq!((situation(&device), situation(&newcomer)), (Situation::LowerGeneration, Situation::LowerGeneration));
    assert_eq!(highest(&newcomer), 1);
    // One that has never heard of it can't know
    assert_eq!(situation(&apart(account.server.another(&account.on_server))), Situation::NeedsUpgrade);
}

/// Nor is a generation believed that this device's own first key was never sent for.
#[test]
fn a_first_key_is_not_taken_for_a_generation_that_it_was_not_sent_for() {
    let server = FakeServer::new();
    let (device, password) = (apart(server.empty_account()), made_up());
    stored(vault_of(&device).put_first_key(&password).unwrap());
    server.vault(&device.account, |vault| vault.generation = 1 << 40);
    assert_eq!(error_of(vault_of(&device).put_first_key(&password)), SealedSyncError::UnreadableReply);
    assert_eq!(highest(&device), 1);
    server.vault(&device.account, |vault| vault.generation = 1);
    assert_eq!(stored(vault_of(&device).put_first_key(&password).unwrap()).generation, 1);
}

#[test]
fn only_the_time_of_the_key_that_the_device_holds_is_kept() {
    let (account, device) = joined();
    device.sync();
    let time = device.sealed().key_updated_at().unwrap();
    assert!(time.is_some());
    let held = crate::sealed_client::VaultRef { generation: 2, key_id: account.on_server.key_id.clone() };
    for other in [
        crate::sealed_client::VaultRef { generation: 3, ..held.clone() },
        crate::sealed_client::VaultRef { key_id: super::server::KEY_ID.to_string(), ..held.clone() },
    ] {
        device.sealed().set_key_updated_at(&other, time.as_deref(), "another").unwrap();
        assert_eq!(device.sealed().key_updated_at().unwrap(), time);
    }
    device.sealed().set_key_updated_at(&held, time.as_deref(), "another").unwrap();
    assert_eq!(device.sealed().key_updated_at().unwrap().as_deref(), Some("another"));
}

#[test]
fn nothing_is_stored_of_an_account_that_the_device_left_meanwhile() {
    let (_account, device) = joined();
    let vault = vault_of(&device);
    SyncRepository::new(device.conn()).clear_all().unwrap();
    let error = vault.read_situation().unwrap_err();
    assert_eq!(stop_for(&error).reason, StopReason::Left);
}

// ---------------------------------------------------------------- The first key

#[test]
fn a_new_account_gets_its_first_key() {
    let server = FakeServer::new();
    let device = apart(server.empty_account());
    let password = made_up();
    let key = stored(vault_of(&device).put_first_key(&password).unwrap());
    assert_eq!(key.generation, 1);
    assert_eq!(server.vault(&device.account, |vault| (vault.generation, vault.key_id.clone())), (1, key.key_id.clone()));
    assert_eq!(server.seen().iter().map(Seen::line).collect::<Vec<_>>(), ["GET vault", "PUT vault/key"]);

    // Until it's joined with, the device knows it for its own. Any other device needs the password
    let reading = read(&device);
    assert_eq!(reading.situation, Situation::Committed);
    let opened = open(&device, &password).unwrap();
    assert_eq!((&opened.sync_key, opened.generation, &opened.key_id), (&key.sync_key, 1, &key.key_id));
    assert_eq!(situation(&apart(server.another(&device.account))), Situation::NeedsKey);

    join(&device, &key);
    assert_eq!(situation(&device), Situation::Current);
    assert_eq!(device.count("pending_key"), 0);
    device.sync();
}

/// So that no device that has seen the account at a higher one refuses it.
#[test]
fn the_first_key_s_generation_is_above_every_one_that_was_seen() {
    let (account, device) = joined();
    let there = |generation| account.server.vault(&account.on_server, |vault| (vault.state, vault.generation) = (State::Empty, generation));
    let password = made_up();
    // The generation of the empty account itself, unless a higher one was seen before
    for (generation, expected) in [(3, 3), (2, 4), (4, 4), (7, 7)] {
        there(generation);
        assert_eq!(stored(vault_of(&device).put_first_key(&password).unwrap()).generation, expected);
    }
}

#[test]
fn a_first_key_whose_reply_is_lost_is_found_again() {
    let server = FakeServer::new();
    let password = made_up();

    // The vault can still be read
    let device = apart(server.empty_account());
    server.after(|seen, answer| if seen.is("PUT vault/key") { Answer::lost() } else { answer });
    let key = stored(vault_of(&device).put_first_key(&password).unwrap());
    assert_eq!(server.vault(&device.account, |vault| vault.key_id.clone()), key.key_id);

    // It can't, nor does the program run on. Whether the request arrived isn't known
    for arrives in [true, false] {
        let device = apart(server.empty_account());
        let is_key = |seen: &Seen| seen.is("PUT vault/key");
        let mut is_offline = false;
        server.before(move |seen| {
            let is_lost = is_offline || (is_key(seen) && !arrives);
            is_offline |= is_key(seen);
            is_lost.then(Answer::lost)
        });
        server.after(move |seen, answer| if is_key(seen) { Answer::lost() } else { answer });
        assert_eq!(error_of(vault_of(&device).put_first_key(&password)), SealedSyncError::ConnectionLost);
        let made = device.sealed().pending_key_id(&device.account.user_id).unwrap().unwrap();
        server.behave();
        server.seen();

        let key = stored(vault_of(&device).put_first_key(&password).unwrap());
        assert_eq!(key.key_id, made, "the same key");
        assert_eq!(server.vault(&device.account, |vault| vault.key_id.clone()), made);
        let sent = server.seen().iter().filter(|seen| is_key(seen)).count();
        assert_eq!(sent, !arrives as usize);
    }
}

/// That the key there is this device's own doesn't say that the password of now opens it.
#[test]
fn a_first_key_whose_reply_is_lost_ends_with_the_password_of_now() {
    let server = FakeServer::new();
    let device = apart(server.empty_account());
    let (before, now) = (made_up(), made_up());
    // It arrives, and nothing is heard of it
    let is_cut = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let cut = is_cut.clone();
    server.after(move |seen, answer| {
        if seen.is("PUT vault/key") {
            cut.store(true, std::sync::atomic::Ordering::SeqCst);
        }
        if cut.load(std::sync::atomic::Ordering::SeqCst) { Answer::lost() } else { answer }
    });
    assert!(vault_of(&device).put_first_key(&before).is_err());
    server.behave();
    server.seen();
    let time = server.vault(&device.account, |vault| vault.key_updated_at());

    // Nor is anything lost if the reply to the second wrapping is
    server.after(|seen, answer| if seen.is("PUT vault/key") { Answer::lost() } else { answer });
    assert!(vault_of(&device).put_first_key(&now).is_err());
    server.behave();
    let key = stored(vault_of(&device).put_first_key(&now).unwrap());
    let [sent] = &server.seen().into_iter().filter(|seen| seen.is("PUT vault/key")).collect::<Vec<_>>()[..] else { panic!("one is enough") };
    assert_eq!((sent.json()["replace"].as_bool(), &sent.if_match), (None, &Some(time)));
    let (wrapped, time) = server.vault(&device.account, |vault| (vault.wrapped_key.clone(), vault.key_updated_at()));
    assert_eq!(unwrap_sync_key(&wrapped, &now, &device.account.user_id, 1).unwrap(), key.sync_key);
    assert_eq!(key.key_updated_at, Some(time));
}

/// So that a change of password before the first sync goes over that wrapped key and no other.
#[test]
fn joining_takes_the_time_of_the_wrapped_key() {
    let server = FakeServer::new();
    let device = apart(server.empty_account());
    let (first, second, third) = (made_up(), made_up(), made_up());
    join(&device, &stored(vault_of(&device).put_first_key(&first).unwrap()));
    let other = apart(server.another(&device.account));
    join(&other, &open(&other, &first).unwrap());
    server.seen();
    let time = server.vault(&device.account, |vault| vault.key_updated_at());
    assert_eq!(change_password(&device, &second), None);
    assert_eq!(server.seen().iter().map(|seen| (seen.line(), seen.if_match.clone())).collect::<Vec<_>>(), [("PUT vault/key".to_string(), Some(time))]);
    assert_eq!(change_password(&other, &third), text("envelope.password_changed_elsewhere"));
}

#[test]
fn another_device_can_be_quicker_with_the_first_key() {
    let server = FakeServer::new();
    let (device, password) = (apart(server.empty_account()), made_up());
    let theirs = generate_sync_key();
    let theirs_id = SyncKeys::derive(&theirs).key_id().to_string();
    let wrapped = wrap_sync_key(&theirs, &password, &device.account.user_id, 1).unwrap();
    let (at_server, account, key_id) = (server.clone(), device.account.clone(), theirs_id.clone());
    let mut is_first = true;
    server.before(move |seen| {
        if seen.is("PUT vault/key") && std::mem::take(&mut is_first) {
            at_server.vault(&account, |vault| {
                (vault.state, vault.generation, vault.key_id) = (State::Ready, 1, key_id.clone());
                vault.wrap(&wrapped);
            });
        }
        None
    });
    let FirstKey::NotEmpty(reading) = vault_of(&device).put_first_key(&password).unwrap() else { panic!("it wasn't quicker") };
    assert_eq!(reading.situation, Situation::NeedsKey);
    assert_eq!(server.vault(&device.account, |vault| vault.key_id.clone()), theirs_id);
    assert_eq!(device.count("pending_key"), 0);

    let key = open(&device, &password).unwrap();
    assert_eq!(key.sync_key, theirs);
    join(&device, &key);
    assert_eq!(situation(&device), Situation::Current);
}

#[test]
fn an_account_that_isn_t_empty_gets_no_first_key() {
    let account = Account::new();
    let device = apart(account.server.another(&account.on_server));
    for (state, expected) in [(State::Ready, Situation::NeedsKey), (State::Legacy, Situation::NeedsUpgrade)] {
        account.server.vault(&account.on_server, |vault| vault.state = state);
        account.server.seen();
        let FirstKey::NotEmpty(reading) = vault_of(&device).put_first_key(&made_up()).unwrap() else { panic!("{state:?}") };
        assert_eq!(reading.situation, expected);
        assert_eq!(account.server.seen().iter().map(Seen::line).collect::<Vec<_>>(), ["GET vault"]);
        assert_eq!(device.count("pending_key"), 0);
    }
}

#[test]
fn a_server_that_lets_no_account_move_takes_no_first_key() {
    let server = FakeServer::new();
    let device = apart(server.empty_account());
    server.store().is_switched_off = true;
    assert_eq!(error_of(vault_of(&device).put_first_key(&made_up())), SealedSyncError::SealedSyncOff);
    assert_eq!(situation(&device), Situation::NewAccount);
}

// ---------------------------------------------------------------- A wrapped key that isn't to be taken

#[test]
fn a_wrapped_key_that_no_client_makes_is_not_opened() {
    let (account, device) = joined();
    let (password, user) = (made_up(), account.on_server.user_id.clone());
    let wrapped = |user: &str, generation| wrap_sync_key(&account.sync_key(), &password, user, generation).unwrap();
    let good = wrapped(&user, 2);
    let another = wrap_sync_key(&generate_sync_key(), &password, &user, 2).unwrap();
    let iterations = |count: &str| good.replace("1000000", count);
    for (about, text, password, expected) in [
        ("another spelling of the text", good.replace("\":", "\": "), &password, SealedDataError::UnsupportedKey),
        ("too few iterations", iterations("99999"), &password, SealedDataError::UnsupportedKey),
        ("too many iterations", iterations("10000001"), &password, SealedDataError::UnsupportedKey),
        ("another generation", wrapped(&user, 1), &password, SealedDataError::WrongPassword),
        ("another user", wrapped(&id(98), 2), &password, SealedDataError::WrongPassword),
        ("another password", good.clone(), &made_up(), SealedDataError::WrongPassword),
        ("another key than the vault names", another, &password, SealedDataError::Unreadable),
    ] {
        account.server.vault(&account.on_server, |vault| vault.wrap(&text));
        let found = open(&device, password).unwrap_err();
        assert_eq!(std::mem::discriminant(&found), std::mem::discriminant(&expected), "{about}: {found}");
    }
    account.server.vault(&account.on_server, |vault| vault.wrap(&good));
    assert_eq!(*open(&device, &password).unwrap().sync_key, account.sync_key());
}

// ---------------------------------------------------------------- Another password

#[test]
fn a_change_of_password_wraps_the_account_s_key_anew() {
    let (account, device) = joined();
    let (first, second) = (made_up(), made_up());

    // It hasn't heard of the wrapped key's time yet
    assert_eq!(change_password(&device, &first), None);
    let [sent] = &key_writes(&account)[..] else { panic!() };
    assert_eq!((sent.json()["replace"].as_bool(), &sent.if_match), (Some(true), &None));
    assert!(opens(&account, &first) && !is_owed(&device));

    // From then on it writes over what it knows, and only over that
    let time = account.server.vault(&account.on_server, |vault| vault.key_updated_at());
    assert_eq!(change_password(&device, &second), None);
    let [sent] = &key_writes(&account)[..] else { panic!() };
    assert_eq!((sent.json()["replace"].as_bool(), &sent.if_match), (None, &Some(time)));
    assert!(opens(&account, &second) && !opens(&account, &first) && !is_owed(&device));
    device.sync();
    assert!(key_writes(&account).is_empty());
}

#[test]
fn a_password_changed_offline_goes_first_with_the_next_sync() {
    let (account, device) = joined();
    device.sync();
    device.write(&id(1), "One");
    let password = made_up();
    account.server.before(|_| Some(Answer::lost()));
    assert_eq!(change_password(&device, &password), text("envelope.server_update_pending"));
    assert!(is_owed(&device));
    assert!(device.try_sync().stopped.is_some() && is_owed(&device));

    account.server.behave();
    account.server.seen();
    device.sync();
    let lines: Vec<String> = account.server.seen().iter().map(Seen::line).collect();
    assert_eq!(lines[..3], ["GET vault", "PUT vault/key", "POST sync/push"]);
    assert!(opens(&account, &password) && !is_owed(&device));
}

/// A server that has trouble with the key alone doesn't keep the notes from being synced.
#[test]
fn a_sync_goes_on_without_the_key_that_the_server_is_owed() {
    let (account, device) = joined();
    device.write(&id(1), "One");
    account.server.before(|seen| seen.is("PUT vault/key").then(|| Answer::refused(500)));
    change_password(&device, &made_up());
    let outcome = device.try_sync();
    assert_eq!((outcome.has_pulled, outcome.stopped.unwrap().reason), (true, StopReason::ServerError));
    assert_eq!(account.note(&id(1)).unwrap().content, "One");
    assert!(is_owed(&device));
}

/// As the program does up to where it's closed: nothing of it is sent.
#[test]
fn a_password_changed_just_before_the_app_was_closed_is_sent_all_the_same() {
    let (account, device) = joined();
    let password = made_up();
    let store = || crate::vault::store_local_envelope(device.conn(), &crate::crypto::CryptoService::new(), &password, &device.key);
    assert!(owe_key(device.conn(), &device.key, &password, Over::LastSeen, store).unwrap());
    assert!(!opens(&account, &password));

    // What opens the vault and what the server is owed are stored together, or neither is
    assert_eq!(crate::vault::unlock(device.conn(), &crate::crypto::CryptoService::new(), &password).unwrap(), device.key);
    let next = made_up();
    let fails = || {
        crate::vault::store_local_envelope(device.conn(), &crate::crypto::CryptoService::new(), &next, &device.key)?;
        anyhow::bail!("no room on the disk")
    };
    assert!(owe_key(device.conn(), &device.key, &next, Over::LastSeen, fails).is_err());
    assert!(crate::vault::unlock(device.conn(), &crate::crypto::CryptoService::new(), &next).is_err());

    device.sync();
    assert!(opens(&account, &password) && !is_owed(&device));
}

#[test]
fn a_password_that_another_device_changed_meanwhile_is_left_alone_and_told_once() {
    for is_offline in [false, true] {
        let (account, device) = joined();
        device.sync();
        let theirs = made_up();
        let wrapped = wrap_sync_key(&account.sync_key(), &theirs, &account.on_server.user_id, 2).unwrap();
        account.server.vault(&account.on_server, |vault| vault.wrap(&wrapped));
        if is_offline {
            account.server.before(|_| Some(Answer::lost()));
            assert_eq!(change_password(&device, &made_up()), text("envelope.server_update_pending"));
            account.server.behave();
            // One that doesn't get to its end can't say it, and it isn't forgotten
            account.server.before(|seen| seen.is("POST sync/pull").then(Answer::lost));
            assert!(device.act(|vault| sync::perform_sync(&mut vault.app, false)).is_err());
            account.server.behave();
            let sync = || device.act(|vault| {
                vault.app.error = None;
                vault.app.unlock_password = Some(zeroize::Zeroizing::new(crate::test_support::database_password().to_string()));
                vault.app.enable_background_sync();
                sync::trigger_sync(&mut vault.app);
                vault.app.sync_job.as_mut().unwrap().thread().join().unwrap();
                sync::poll_background_sync(&mut vault.app);
                vault.app.error.take()
            });
            assert_eq!(sync(), text("envelope.password_changed_elsewhere"));
            assert_eq!(sync(), None);
        } else {
            assert_eq!(change_password(&device, &made_up()), text("envelope.password_changed_elsewhere"));
        }
        assert!(opens(&account, &theirs) && !is_owed(&device));
        assert!(!device.sealed().is_password_elsewhere().unwrap());
    }
}

/// The reply is lost, and then the password is changed again: what the server has is this
/// device's own, not another's.
#[test]
fn a_second_change_goes_over_a_first_whose_reply_was_lost() {
    let (account, device) = joined();
    device.sync();
    let (first, second, third) = (made_up(), made_up(), made_up());
    account.server.after(|seen, answer| if seen.is("PUT vault/key") { Answer::lost() } else { answer });
    assert_eq!(change_password(&device, &first), text("envelope.server_update_pending"));
    assert!(opens(&account, &first) && is_owed(&device), "it arrived");
    account.server.behave();

    account.server.before(|_| Some(Answer::lost()));
    change_password(&device, &second);
    account.server.behave();
    assert_eq!(change_password(&device, &third), None);
    assert!(opens(&account, &third) && !is_owed(&device));
}

#[test]
fn a_reply_that_was_lost_is_made_up_for_by_the_next_sync() {
    let (account, device) = joined();
    device.sync();
    let password = made_up();
    account.server.after(|seen, answer| if seen.is("PUT vault/key") { Answer::lost() } else { answer });
    change_password(&device, &password);
    account.server.behave();
    device.sync();
    assert!(opens(&account, &password) && !is_owed(&device));
    assert!(!device.sealed().is_password_elsewhere().unwrap());
}

/// Whoever joins next wraps nothing. A server that is only behind for now may come back.
#[test]
fn a_key_that_is_owed_goes_with_the_vault_that_it_was_for() {
    for (generation, is_kept) in [(3, false), (1, true)] {
        let (account, device) = joined();
        account.server.vault(&account.on_server, |vault| vault.generation = generation);
        assert_eq!(change_password(&device, &made_up()), None);
        assert_eq!(is_owed(&device), is_kept, "at generation {generation}");
    }
    let (account, device) = joined();
    account.server.before(|_| Some(Answer::lost()));
    change_password(&device, &made_up());
    device.join(&account);
    assert!(!is_owed(&device), "it is for the joining before");
    change_password(&device, &made_up());
    device.sealed().leave().unwrap();
    assert!(!is_owed(&device));
}

/// Have another copy of the program change what is stored while the next such request is answered.
fn meanwhile(device: &Device, server: &FakeServer, line: &'static str, sql: &'static str) {
    let path = device.vault.borrow().path();
    let mut is_done = false;
    server.after(move |seen, answer| {
        if seen.is(line) && !std::mem::replace(&mut is_done, true) {
            let db = crate::db::Database::open_another(&path, crate::test_support::database_password()).unwrap();
            assert!(db.connection().execute(sql, []).unwrap() > 0);
        }
        answer
    });
}

#[test]
fn a_late_answer_puts_no_older_time_of_the_key_back() {
    const NEWER: &str = "UPDATE sealed_sync SET key_updated_at = 'newer', key_taken = 'theirs'";
    let (account, device) = joined();
    meanwhile(&device, &account.server, "GET vault", NEWER);
    assert_eq!(situation(&device), Situation::Current);
    let known = || device.conn().query_row("SELECT key_updated_at, key_taken FROM sealed_sync", [], |row| {
        Ok((row.get::<_, Option<String>>(0)?, row.get::<_, Option<String>>(1)?))
    }).unwrap();
    let newer = (Some("newer".to_string()), Some("theirs".to_string()));
    assert_eq!(known(), newer);

    device.sync();
    meanwhile(&device, &account.server, "PUT vault/key", NEWER);
    assert_eq!(change_password(&device, &made_up()), None);
    assert!(!is_owed(&device));
    assert_eq!(known(), newer);

    // It's the time that is of no use then. Its own text a device still knows
    account.server.behave();
    device.sync();
    assert_eq!(change_password(&device, &made_up()), None);
    device.conn().execute("UPDATE sealed_sync SET key_updated_at = 'older'", []).unwrap();
    let password = made_up();
    assert_eq!(change_password(&device, &password), None);
    assert!(opens(&account, &password) && !is_owed(&device));
}

/// What was owed while this was sent goes over what was sent, unless it knows better by then.
#[test]
fn a_late_answer_leaves_what_has_come_to_be_owed_since() {
    for (sql, expected) in [
        ("UPDATE owed_key SET wrapped_key = 'next'", "write 2"),
        ("UPDATE owed_key SET wrapped_key = 'next', key_updated_at = 'newer'", "newer"),
    ] {
        let (account, device) = joined();
        device.sync();
        assert!(owe_key(device.conn(), &device.key, &made_up(), Over::LastSeen, || Ok(())).unwrap());
        meanwhile(&device, &account.server, "PUT vault/key", sql);
        let next = std::sync::Arc::new(std::sync::Mutex::new(None));
        let seen_next = next.clone();
        account.server.before(move |seen| {
            let is_next = seen.is("PUT vault/key") && seen.json()["wrappedKey"] == "next";
            is_next.then(|| {
                *seen_next.lock().unwrap() = seen.if_match.clone();
                Answer::lost()
            })
        });
        assert!(vault_of(&device).send_owed_key(None).is_err());
        assert_eq!(next.lock().unwrap().as_deref(), Some(expected));
    }
}

/// A refusal for the vault says nothing of the key, so what is owed stays owed while the vault is
/// the one that the device joined.
#[test]
fn a_key_is_still_owed_to_a_vault_that_has_not_changed_after_all() {
    let (account, device) = joined();
    device.sync();
    let password = made_up();
    account.server.before(|seen| seen.is("PUT vault/key").then(|| Answer::coded(409, "vault_changed")));
    assert_eq!(change_password(&device, &password), text("envelope.server_update_pending"));
    assert!(is_owed(&device) && !device.sealed().is_password_elsewhere().unwrap());
    let mut is_first = true;
    account.server.before(move |seen| (seen.is("PUT vault/key") && std::mem::take(&mut is_first)).then(|| Answer::coded(409, "vault_changed")));
    device.sync();
    assert!(opens(&account, &password) && !is_owed(&device));
}

#[test]
fn two_devices_that_are_set_to_the_same_password_are_in_step() {
    let (account, device) = joined();
    device.sync();
    let password = made_up();
    wrap_for(&account, &password, 2);
    let there = account.server.vault(&account.on_server, |vault| vault.wrapped_key.clone());
    assert_eq!(change_password(&device, &password), None);
    assert!(!is_owed(&device) && !device.sealed().is_password_elsewhere().unwrap());
    assert_eq!(account.server.vault(&account.on_server, |vault| vault.wrapped_key.clone()), there);
    // And it goes on from there
    account.server.seen();
    let next = made_up();
    assert_eq!(change_password(&device, &next), None);
    assert!(opens(&account, &next) && key_writes(&account).len() == 1);
}

/// What a server of version 1 didn't take is owed to the account that it was for, and to no other.
#[test]
fn a_change_of_password_that_failed_marks_no_other_account_s_key() {
    for is_left in [false, true] {
        let account = Account::new();
        let device = apart(account.server.another(&account.on_server));
        account.server.before(|seen| seen.is("GET v1/auth/wrapped-key").then(|| Answer::refused(500)));
        if is_left {
            meanwhile(&device, &account.server, "GET v1/auth/wrapped-key", "UPDATE sync_metadata SET api_key = 'another'");
        }
        let told = change_password(&device, &made_up());
        let is_stale = SyncRepository::new(device.conn()).get_metadata().unwrap().unwrap().server_key_stale;
        assert_eq!((is_stale, told.is_some()), (!is_left, !is_left));
    }
}

#[test]
fn a_wrapped_key_that_the_password_does_not_open_is_repaired_when_asked_to() {
    let (account, device) = joined();
    let password = made_up();
    let time = time_of(&device);
    assert_eq!(vault_of(&device).rewrap_sync_key(&password, Over::Of(&time)).unwrap(), KeySent::Stored);
    assert!(opens(&account, &password));
    // Only over the one that the user was asked about, or this device's own
    let theirs = made_up();
    wrap_for(&account, &theirs, 2);
    assert_eq!(vault_of(&device).rewrap_sync_key(&made_up(), Over::Of(&time)).unwrap(), KeySent::PasswordElsewhere);
    assert!(opens(&account, &theirs) && !is_owed(&device));
    assert!(vault_of(&apart(account.on_server.clone())).rewrap_sync_key(&password, Over::LastSeen).is_err());
}

fn time_of(device: &Device) -> String {
    match read(device).vault.unwrap().state {
        crate::sealed_replies::VaultState::Ready(key) => key.updated_at,
        _ => panic!(),
    }
}

// ---------------------------------------------------------------- What isn't to be told or asked

/// All that a vault has stored, as text
fn dump(device: &Device) -> String {
    let tables: Vec<String> = device.conn().prepare("SELECT name FROM sqlite_master WHERE type = 'table'").unwrap()
        .query_map([], |row| row.get(0)).unwrap().map(Result::unwrap).collect();
    let mut text = String::new();
    for table in tables {
        let mut stmt = device.conn().prepare(&format!("SELECT * FROM {table}")).unwrap();
        let columns = stmt.column_count();
        let mut rows = stmt.query([]).unwrap();
        while let Some(row) = rows.next().unwrap() {
            for index in 0..columns {
                match row.get::<_, Cell>(index).unwrap() {
                    Cell::Text(value) => text.push_str(&value),
                    Cell::Blob(value) => text.push_str(&String::from_utf8_lossy(&value)),
                    value => text.push_str(&format!("{value:?}")),
                }
                text.push('\n');
            }
        }
    }
    text
}

#[test]
fn no_password_or_key_is_stored_sent_or_told() {
    use base64::{engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD}, Engine as _};
    let (account, device) = joined();
    let passwords = [made_up(), made_up(), made_up()];
    let log = tempfile::NamedTempFile::new().unwrap();
    device.vault.borrow_mut().app.debug_log = Some(std::sync::Arc::new(std::sync::Mutex::new(log.reopen().unwrap())));
    let mut told = String::new();

    told += &format!("{:?}", change_password(&device, &passwords[0]));
    account.server.before(|_| Some(Answer::lost()));
    told += &format!("{:?}", change_password(&device, &passwords[1]));
    told += &format!("{:?}{:#}", device.try_sync(), device.try_sync().error.unwrap());
    let new = apart(account.server.empty_account());
    told += &format!("{:#}", vault_of(&new).put_first_key(&passwords[2]).unwrap_err());
    account.server.behave();
    account.server.after(|seen, answer| if seen.is("PUT vault/key") { Answer::lost() } else { answer });
    let first = vault_of(&new).put_first_key(&passwords[2]).unwrap();
    told += &format!("{first:?}{:?}", read(&new));
    let made = stored(first).sync_key;
    told += &std::fs::read_to_string(log.path()).unwrap();
    assert!(told.contains("ChangePassword"), "the log should be read");
    assert!(device.sealed().owed_key().unwrap().is_some() && new.count("pending_key") == 1);

    let sent: String = account.server.seen().iter().map(|seen| format!("{} {:?} {}", seen.path, seen.query, String::from_utf8_lossy(&seen.body))).collect();
    assert!(sent.contains("wrappedKey"));
    let mut secrets = passwords.to_vec();
    for key in [account.sync_key(), *made] {
        secrets.extend([STANDARD.encode(key), URL_SAFE_NO_PAD.encode(key), hex::encode(key), format!("{key:?}")]);
    }
    for (about, text) in [("told", &told), ("stored", &dump(&device)), ("stored", &dump(&new)), ("sent", &sent)] {
        for secret in &secrets {
            assert!(!text.contains(secret), "{about}");
        }
    }
}

/// A server of today, and one that knows version 2, hear the same from it as ever.
#[test]
fn a_device_that_has_not_joined_asks_for_no_vault_and_sends_no_sealed_key() {
    let account = Account::new();
    let device = apart(account.server.another(&account.on_server));
    account.server.before(|seen| match seen.line().as_str() {
        "GET v1/auth/wrapped-key" => Some(Answer::refused(404)),
        "PUT v1/auth/wrapped-key" => Some(Answer::json(json!({}))),
        "POST v1/sync/push" => Some(Answer::json(json!({ "accepted": [], "rejected": [] }))),
        _ => None,
    });
    assert_eq!(change_password(&device, &made_up()), None);
    let lines = || account.server.seen().iter().map(Seen::line).collect::<Vec<_>>();
    assert_eq!(lines(), ["GET v1/auth/wrapped-key", "PUT v1/auth/wrapped-key"]);
    let _ = device.act(|vault| sync::perform_sync(&mut vault.app, false));
    let seen = lines();
    assert!(!seen.is_empty() && seen.iter().all(|line| line.contains(" v1/")), "{seen:?}");
    for table in ["owed_key", "pending_key", "sealed_accounts"] {
        assert_eq!(device.count(table), 0, "{table}");
    }
}

#[test]
fn a_pending_key_follows_the_vault_to_another_key() {
    let server = FakeServer::new();
    let device = apart(server.empty_account());
    server.before(|seen| seen.is("PUT vault/key").then(Answer::lost));
    assert!(vault_of(&device).put_first_key(&made_up()).is_err());
    let (user, new_key) = (&device.account.user_id, generate_sync_key());
    let before = device.sealed().pending_key(user, &device.key).unwrap().unwrap().key_id();
    atomically(device.conn(), || crate::repository::rekey::rekey_vault(device.conn(), &crate::crypto::CryptoService::new(), &device.key, &new_key))
        .unwrap();
    assert_eq!(device.sealed().pending_key(user, &new_key).unwrap().unwrap().key_id(), before);
    assert!(device.sealed().pending_key(user, &device.key).is_err());
}

// ---------------------------------------------------------------- Any server

/// Two devices of each of four accounts that have nothing yet, on the server of these tests or a
/// real one: `acceptance` calls it with both. Says whether the server knows version 1 too, whose
/// key makes an account an old one.
pub fn through_a_server(devices: [TestAccount; 8]) -> bool {
    let [one, two, lost, lost_too, quick, slow, legacy, legacy_too] = devices.map(apart);
    let key_there = |device: &Device, password: &str| {
        open(device, password).map(|key| key.key_id)
    };

    // A first key, and a second device that joins with it
    assert_eq!((situation(&one), situation(&two)), (Situation::NewAccount, Situation::NewAccount));
    let (first, second, third) = (made_up(), made_up(), made_up());
    let key = stored(vault_of(&one).put_first_key(&first).unwrap());
    assert_eq!((situation(&one), situation(&two)), (Situation::Committed, Situation::NeedsKey));
    join(&one, &key);
    join(&two, &open(&two, &first).unwrap());
    assert_eq!((situation(&one), situation(&two)), (Situation::Current, Situation::Current));

    // A change of password that is stored and not sent goes with the sync
    assert!(owe_key(one.conn(), &one.key, &second, Over::LastSeen, || Ok(())).unwrap());
    one.write(&id(1), "One");
    one.sync();
    assert!(!is_owed(&one) && key_there(&two, &first).is_err());
    assert_eq!(key_there(&two, &second).unwrap(), key.key_id);
    two.sync();
    assert_eq!(two.text(&id(1)), "One");

    // Both change it. The second hears that it was too late, and another change goes through
    for device in [&one, &two] {
        assert!(owe_key(device.conn(), &device.key, if std::ptr::eq(device, &one) { &third } else { &first }, Over::LastSeen, || Ok(())).unwrap());
    }
    assert_eq!(vault_of(&one).send_owed_key(None).unwrap(), KeySent::Stored);
    assert_eq!(vault_of(&one).send_owed_key(None).unwrap(), KeySent::Nothing);
    assert_eq!(vault_of(&two).send_owed_key(None).unwrap(), KeySent::PasswordElsewhere);
    assert_eq!(key_there(&two, &third).unwrap(), key.key_id);
    assert_eq!(change_password(&two, &first), None);
    assert_eq!(key_there(&one, &first).unwrap(), key.key_id);

    // One sent before, whose reply never came
    assert!(owe_key(one.conn(), &one.key, &second, Over::Of(&time_of(&one)), || Ok(())).unwrap());
    let owed = one.sealed().owed_key().unwrap().unwrap();
    let time = owed.key_updated_at.clone().unwrap();
    vault_of(&one).client.put_key(&owed.vault, &owed.wrapped_key, crate::sealed_client::KeyCondition::Unchanged(&time)).unwrap();
    assert_eq!(vault_of(&one).send_owed_key(None).unwrap(), KeySent::Stored);
    assert_eq!(key_there(&two, &second).unwrap(), key.key_id);

    // The same of a first key
    let pending = PendingKey {
        user_id: lost.account.user_id.clone(), purpose: KeyPurpose::First, sync_key: generate_sync_key(), generation: 1, move_id: None,
    };
    lost.sealed().save_pending_key(&pending, &lost.key).unwrap();
    let vault = crate::sealed_client::VaultRef { generation: 1, key_id: pending.key_id() };
    let wrapped = wrap_sync_key(&pending.sync_key, &first, &pending.user_id, 1).unwrap();
    vault_of(&lost).client.put_key(&vault, &wrapped, crate::sealed_client::KeyCondition::First).unwrap();
    assert_eq!(situation(&lost), Situation::Committed);
    assert_eq!(stored(vault_of(&lost).put_first_key(&first).unwrap()).key_id, vault.key_id);
    let FirstKey::NotEmpty(reading) = vault_of(&lost_too).put_first_key(&first).unwrap() else { panic!() };
    assert_eq!(reading.situation, Situation::NeedsKey);

    // Two at once: one of them is second, whichever it is
    let results = std::thread::scope(|scope| {
        [quick, slow].map(|device| {
            let password = &first;
            // A device isn't for two threads, so each makes its own there
            let account = device.account.clone();
            scope.spawn(move || {
                let device = apart(account);
                let first = vault_of(&device).put_first_key(password).unwrap();
                matches!(first, FirstKey::Stored(_))
            })
        }).map(|thread| thread.join().unwrap())
    });
    assert_eq!(results.iter().filter(|is_stored| **is_stored).count(), 1);

    let blob = json!({ "blob": "old", "kdfVersion": 1, "kdfIterations": 1_000_000 });
    let sent = reqwest::blocking::Client::builder().no_proxy().build().unwrap()
        .put(format!("{}/api/v1/auth/wrapped-key", legacy.account.endpoint)).bearer_auth(&legacy.account.api_key).json(&blob).send();
    let is_old = sent.unwrap().status().is_success();
    if is_old {
        assert_eq!(situation(&legacy_too), Situation::NeedsUpgrade);
        assert!(matches!(vault_of(&legacy_too).put_first_key(&first).unwrap(), FirstKey::NotEmpty(_)));
    }
    is_old
}
