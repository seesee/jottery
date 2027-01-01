//! The account's key: the situation that a device finds an account in, an empty account's first
//! key, and a change of password.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use rusqlite::types::Value as Cell;
use serde_json::json;

use super::device::{id, Account, Device};
use super::entries::connect;
use super::server::{Answer, FakeServer, Seen, State, TestAccount};
use crate::crypto::sealed::{generate_sync_key, unwrap_sync_key, wrap_sync_key, SealedDataError, SyncKeys};
use crate::db::Database;
use crate::repository::{atomically, sealed::SealedSyncRepository};
use crate::repository::sealed_key::{KeyPurpose, PendingKey};
use crate::repository::sync::SyncRepository;
use crate::sealed_client::{SealedSyncError, VaultRef};
use crate::sealed_join_rules::Situation;
use crate::sealed_sync::run::{stop_for, Point, StopReason};
use crate::sealed_vault::{owe_key, AccountKey, AccountVault, FirstKey, KeyOwed, KeySent, OpenedWith, Over, PasswordChanged, Reading};
use crate::test_support::{database_password, made_up};
use crate::ui::app::App;
use crate::ui::operations::{envelope, sealed, sync};

// ---------------------------------------------------------------- Helpers

/// A device that is connected to an account, and hasn't joined it
pub fn apart(account: TestAccount) -> Device {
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
pub fn stored(first: FirstKey) -> AccountKey {
    match first {
        FirstKey::Stored(key) => key,
        other => panic!("not stored: {other:?}"),
    }
}

/// Give the account its first key with the password that unlocks the vault, which this one is from now on
pub fn put_first_key(device: &Device, password: &str) -> anyhow::Result<FirstKey> {
    set_local_password(device, password);
    vault_of(device).put_first_key(password)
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
pub fn wrap_for(account: &Account, password: &str, generation: u64) {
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
pub fn opens(account: &Account, password: &str) -> bool {
    let (wrapped, generation) = account.server.vault(&account.on_server, |vault| (vault.wrapped_key.clone(), vault.generation));
    unwrap_sync_key(&wrapped, password, &account.on_server.user_id, generation).is_ok_and(|key| *key == account.sync_key())
}

pub fn change_password(device: &Device, new: &str) -> Option<String> {
    device.act(|vault| {
        vault.app.error = None;
        change_password_of(&mut vault.app, new);
        vault.app.error.take()
    })
}

/// The file's password goes back to what the test's other connections to it know. The vault's own
/// stays changed.
pub fn change_password_of(app: &mut App, new: &str) {
    let key = app.key.unwrap();
    WHILE_CHANGING.lock().unwrap().insert(app.db_path.clone(), new.to_string());
    envelope::change_password(app, database_password(), new, &key).unwrap();
    app.db.as_ref().unwrap().connection().pragma_update(None, "rekey", database_password()).unwrap();
    WHILE_CHANGING.lock().unwrap().remove(&app.db_path);
}

/// The passwords of files that are being changed, as another copy of the program would be given
/// them
static WHILE_CHANGING: Mutex<BTreeMap<PathBuf, String>> = Mutex::new(BTreeMap::new());

/// Open a vault as another copy of the program does, also while `change_password` runs.
fn another_copy(path: &Path) -> Database {
    let new = WHILE_CHANGING.lock().unwrap().get(path).cloned();
    Database::open_another(path, new.as_deref().unwrap_or(database_password())).unwrap()
}

pub fn is_owed(device: &Device) -> bool {
    device.sealed().owed_to_own_vault().unwrap().is_some()
}

/// Whether the user is still to hear that another device has changed the password
pub fn is_untold(device: &Device) -> bool {
    device.conn().query_row("SELECT password_elsewhere = 1 AND password_told = 0 FROM sealed_sync", [], |row| row.get(0)).unwrap()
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
    SyncRepository::new(device.conn()).clear_all(&device.key).unwrap();
    assert_eq!(seen(&first), 5);
    let mut device = device;
    device.account = second.on_server.clone();
    connect(&device);
    device.join(&second);
    let seen = |account: &Account| device.sealed().seen_generation(&account.on_server.user_id).unwrap();
    assert_eq!((situation(&device), seen(&second), seen(&first)), (Situation::Current, 2, 5));

    // The first one's server was put back to before it meanwhile
    SyncRepository::new(device.conn()).clear_all(&device.key).unwrap();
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
    SyncRepository::new(device.conn()).clear_all(&device.key).unwrap();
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
    stored(put_first_key(&device, &password).unwrap());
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
    SyncRepository::new(device.conn()).clear_all(&device.key).unwrap();
    let error = vault.read_situation().unwrap_err();
    assert_eq!(stop_for(&error).reason, StopReason::Left);
}

// ---------------------------------------------------------------- The first key

#[test]
fn a_new_account_gets_its_first_key() {
    let server = FakeServer::new();
    let device = apart(server.empty_account());
    let password = made_up();
    let key = stored(put_first_key(&device, &password).unwrap());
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
        assert_eq!(stored(put_first_key(&device, &password).unwrap()).generation, expected);
    }
}

#[test]
fn a_first_key_whose_reply_is_lost_is_found_again() {
    let server = FakeServer::new();
    let password = made_up();

    // The vault can still be read
    let device = apart(server.empty_account());
    server.after(|seen, answer| if seen.is("PUT vault/key") { Answer::lost() } else { answer });
    let key = stored(put_first_key(&device, &password).unwrap());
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
        assert_eq!(error_of(put_first_key(&device, &password)), SealedSyncError::ConnectionLost);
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
    assert!(put_first_key(&device, &before).is_err());
    server.behave();
    server.seen();
    let time = server.vault(&device.account, |vault| vault.key_updated_at());

    // Nor is anything lost if the reply to the second wrapping is
    set_local_password(&device, &now);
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
    join(&device, &stored(put_first_key(&device, &first).unwrap()));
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
    let FirstKey::NotEmpty(reading) = put_first_key(&device, &password).unwrap() else { panic!("it wasn't quicker") };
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
    assert_eq!(error_of(put_first_key(&device, &made_up())), SealedSyncError::SealedSyncOff);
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
    assert!(owe_key(device.conn(), &device.key, &password, Over::LastSeen, store).unwrap() == KeyOwed::Owed);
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
        assert!(!is_untold(&device));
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
    assert!(!is_untold(&device));
}

/// Whoever joins next wraps nothing. A server that is only behind for now may come back.
#[test]
fn a_key_that_is_owed_goes_with_the_vault_that_it_was_for() {
    for (generation, is_kept) in [(3, false), (1, true)] {
        let (account, device) = joined();
        account.server.vault(&account.on_server, |vault| vault.generation = generation);
        let told = change_password(&device, &made_up());
        assert_eq!(is_owed(&device), is_kept, "at generation {generation}");
        assert_eq!(told, if is_kept { text("envelope.server_update_pending") } else { None });
    }
    let (account, device) = joined();
    account.server.before(|_| Some(Answer::lost()));
    change_password(&device, &made_up());
    join(&device, &AccountKey::of(account.sync_key().into(), account.on_server.generation, None, OpenedWith::Another));
    assert!(is_owed(&device), "it is the same key, and the server has it under the password before");
    device.join(&account);
    assert!(!is_owed(&device), "this vault's password opens what the server has");
    change_password(&device, &made_up());
    let (other, key) = (account.on_server.generation + 1, generate_sync_key());
    join(&device, &AccountKey::of(key, other, None, OpenedWith::Another));
    assert_eq!(device.count("owed_keys"), 0, "it is for the key before");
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
            let db = another_copy(&path);
            assert!(db.connection().execute(sql, []).unwrap() > 0);
        }
        answer
    });
}

#[test]
fn a_late_answer_puts_no_older_time_of_the_key_back() {
    const NEWER: &str = "UPDATE sealed_sync SET key_updated_at = 'newer', password_elsewhere = 1";
    let (account, device) = joined();
    meanwhile(&device, &account.server, "GET vault", NEWER);
    assert_eq!(situation(&device), Situation::Current);
    let known = || device.conn().query_row("SELECT key_updated_at, password_elsewhere FROM sealed_sync", [], |row| {
        Ok((row.get::<_, Option<String>>(0)?, row.get::<_, bool>(1)?))
    }).unwrap();
    let newer = (Some("newer".to_string()), true);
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
        ("UPDATE owed_keys SET wrapped_key = 'next'", "write 2"),
        ("UPDATE owed_keys SET wrapped_key = 'next', key_updated_at = 'newer'", "newer"),
    ] {
        let (account, device) = joined();
        device.sync();
        assert!(owe_key(device.conn(), &device.key, &made_up(), Over::LastSeen, || Ok(())).unwrap() == KeyOwed::Owed);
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
    assert!(is_owed(&device) && !is_untold(&device));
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
    assert!(!is_owed(&device) && !is_untold(&device));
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
            meanwhile(&device, &account.server, "GET v1/auth/wrapped-key", "UPDATE sync_metadata SET api_key = 'another', server_key_stale = 0");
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
    set_local_password(&device, &password);
    assert_eq!(vault_of(&device).rewrap_sync_key(&password, Over::Of(&time)).unwrap(), KeySent::Stored);
    assert!(opens(&account, &password));
    // Only over the one that the user was asked about, or this device's own
    let theirs = made_up();
    wrap_for(&account, &theirs, 2);
    let ours = made_up();
    set_local_password(&device, &ours);
    assert_eq!(vault_of(&device).rewrap_sync_key(&ours, Over::Of(&time)).unwrap(), KeySent::PasswordElsewhere);
    assert!(opens(&account, &theirs) && !is_owed(&device));
    assert!(vault_of(&apart(account.on_server.clone())).rewrap_sync_key(&password, Over::LastSeen).is_err());
}

fn time_of(device: &Device) -> String {
    match read(device).vault.unwrap().state {
        crate::sealed_replies::VaultState::Ready(key) => key.updated_at,
        _ => panic!(),
    }
}

// ---------------------------------------------------------------- A change at a bad moment

/// What `password` unlocks here from now on, and no more than that
pub fn set_local_password(device: &Device, password: &str) {
    crate::vault::store_local_envelope(device.conn(), &crate::crypto::CryptoService::new(), password, &device.key).unwrap();
}

fn unlocks(device: &Device, password: &str) -> bool {
    crate::vault::unlock(device.conn(), &crate::crypto::CryptoService::new(), password).is_ok_and(|key| key == device.key)
}

/// Whether the wrapped key that the server has for a device's account opens with a password
pub fn opens_for(device: &Device, server: &FakeServer, password: &str) -> bool {
    let (wrapped, generation) = server.vault(&device.account, |vault| (vault.wrapped_key.clone(), vault.generation));
    unwrap_sync_key(&wrapped, password, &device.account.user_id, generation).is_ok()
}

/// A command syncs too, and nobody reads what it doesn't say.
#[test]
fn a_command_does_not_take_what_the_user_is_still_to_be_told() {
    let (account, device) = joined();
    device.sync();
    wrap_for(&account, &made_up(), 2);
    account.server.before(|_| Some(Answer::lost()));
    change_password(&device, &made_up());
    account.server.behave();
    device.act(|vault| sync::perform_sync(&mut vault.app, false)).unwrap();
    assert!(!is_owed(&device));
    assert!(is_untold(&device), "nobody has been told yet");
    device.act(|vault| {
        let outcome = sync::perform_sync(&mut vault.app, false).unwrap();
        crate::report_sync(&vault.app, &outcome)
    });
    assert!(!is_untold(&device), "now they have");
}

/// The password is changed in another copy of the program, between the first key and the joining.
#[test]
fn a_password_changed_before_the_joining_reaches_the_server_after_it() {
    for is_arriving in [false, true] {
        let server = FakeServer::new();
        let device = apart(server.empty_account());
        let (before, now) = (made_up(), made_up());
        set_local_password(&device, &before);
        let key = if is_arriving {
            // It's changed while the first key is on its way
            let (path, local_key, new) = (device.vault.borrow().path(), device.key, now.clone());
            server.before(move |seen| {
                if seen.is("PUT vault/key") {
                    let db = another_copy(&path);
                    let store = || crate::vault::store_local_envelope(db.connection(), &crate::crypto::CryptoService::new(), &new, &local_key);
                    owe_key(db.connection(), &local_key, &new, Over::LastSeen, store).unwrap();
                }
                None
            });
            let key = stored(vault_of(&device).put_first_key(&before).unwrap());
            server.behave();
            key
        } else {
            let key = stored(vault_of(&device).put_first_key(&before).unwrap());
            assert!(change_password(&device, &now).is_some(), "the server hasn't got it yet");
            key
        };
        assert!(opens_for(&device, &server, &before));
        join(&device, &key);
        device.sync();
        assert!(opens_for(&device, &server, &now) && !opens_for(&device, &server, &before), "arriving: {is_arriving}");
        assert!(!is_owed(&device));
    }
}

/// Nor does it go over what another device has changed by then.
#[test]
fn a_password_changed_before_the_joining_undoes_no_other_device_s() {
    let server = FakeServer::new();
    let (device, other) = { let account = server.empty_account(); (apart(account.clone()), apart(server.another(&account))) };
    let (before, ours, theirs) = (made_up(), made_up(), made_up());
    set_local_password(&device, &before);
    let key = stored(vault_of(&device).put_first_key(&before).unwrap());
    join(&other, &open(&other, &before).unwrap());
    change_password(&device, &ours);
    assert_eq!(change_password(&other, &theirs), None);

    join(&device, &key);
    device.sync();
    assert!(opens_for(&device, &server, &theirs));
    assert!(!is_owed(&device) && is_untold(&device), "its user is told");

    // Nor if this device's user has given the other's password for the joining
    device.sealed().leave().unwrap();
    device.sealed().save_pending_key(&PendingKey {
        user_id: device.account.user_id.clone(), purpose: KeyPurpose::First, sync_key: key.sync_key.clone(), generation: 1, move_id: None,
    }, &device.key).unwrap();
    change_password(&device, &ours);
    let key = stored(vault_of(&device).put_first_key(&theirs).unwrap());
    join(&device, &key);
    device.sync();
    assert!(opens_for(&device, &server, &theirs));
    assert!(!is_owed(&device) && is_untold(&device), "this vault has a password of its own");
}

/// A server that is old or behind may be so for a while only, and hold the key all the same.
#[test]
fn a_first_key_is_only_forgotten_when_the_account_has_another_or_none() {
    let old = |seen: &Seen| seen.path.starts_with("/api/v2/").then(|| Answer::refused(404));
    for is_old in [true, false] {
        let server = FakeServer::new();
        let (device, password) = (apart(server.empty_account()), made_up());
        let key = stored(put_first_key(&device, &password).unwrap());
        if is_old {
            server.before(move |seen| old(seen));
        } else {
            server.vault(&device.account, |vault| (vault.state, vault.generation) = (State::Legacy, 0));
        }
        let FirstKey::NotEmpty(reading) = vault_of(&device).put_first_key(&password).unwrap() else { panic!() };
        assert_eq!(reading.situation, if is_old { Situation::OldServer } else { Situation::LowerGeneration });
        server.behave();
        server.vault(&device.account, |vault| (vault.state, vault.generation) = (State::Ready, 1));
        assert_eq!(situation(&device), Situation::Committed);
        assert_eq!(stored(vault_of(&device).put_first_key(&password).unwrap()).key_id, key.key_id);

        // An old account under it is no reason to keep it
        server.vault(&device.account, |vault| (vault.state, vault.generation) = (State::Legacy, 1));
        assert!(matches!(vault_of(&device).put_first_key(&password).unwrap(), FirstKey::NotEmpty(_)));
        assert_eq!(device.count("pending_key"), 0);
    }
}

/// The person may be changing it because somebody knows it.
#[test]
fn a_sync_key_that_is_damaged_keeps_no_password_from_being_changed() {
    let (account, device) = joined();
    device.sync();
    let damaged = serde_json::to_string(&crate::crypto::CryptoService::new().wrap_master_key(&generate_sync_key(), &generate_sync_key()[..]).unwrap());
    device.conn().execute("UPDATE sealed_sync SET sync_key = ?1", [damaged.unwrap()]).unwrap();
    let password = made_up();
    assert!(change_password(&device, &password).is_some(), "it's told");
    assert!(unlocks(&device, &password));
    assert!(device.sealed().is_key_damaged().unwrap());
    assert!(!is_owed(&device) && key_writes(&account).is_empty());
}

/// A server that was put back has one of this device's own earlier wrappings.
#[test]
fn a_change_goes_over_any_of_the_last_wrappings_of_this_device() {
    let (account, device) = joined();
    device.sync();
    let passwords: Vec<String> = (0..4).map(|_| made_up()).collect();
    assert_eq!(change_password(&device, &passwords[0]), None);
    let first = account.server.vault(&account.on_server, |vault| vault.wrapped_key.clone());
    assert_eq!(change_password(&device, &passwords[1]), None);
    assert_eq!(change_password(&device, &passwords[2]), None);
    account.server.vault(&account.on_server, |vault| vault.wrap(&first));
    assert_eq!(change_password(&device, &passwords[3]), None);
    assert!(opens(&account, &passwords[3]));
}

/// A device that joined meanwhile changed the password. That is no wrapping of this one's.
#[test]
fn an_own_key_that_another_device_has_wrapped_since_is_left_alone() {
    let server = FakeServer::new();
    let (device, other) = { let account = server.empty_account(); (apart(account.clone()), apart(server.another(&account))) };
    let (ours, theirs) = (made_up(), made_up());
    set_local_password(&device, &ours);
    stored(vault_of(&device).put_first_key(&ours).unwrap());
    join(&other, &open(&other, &ours).unwrap());
    assert_eq!(change_password(&other, &theirs), None);

    let FirstKey::NeedsPassword(reading) = vault_of(&device).put_first_key(&ours).unwrap() else { panic!("it has changed") };
    assert_eq!(reading.situation, Situation::Committed);
    assert!(opens_for(&device, &server, &theirs), "nobody undoes that");
    // With the vault's password it's the account's key
    stored(vault_of(&device).put_first_key(&theirs).unwrap());
    assert!(opens_for(&device, &server, &theirs));
}

/// Another copy of the program has changed the password, and this one still has the old one.
#[test]
fn a_password_that_is_out_of_date_here_undoes_no_change() {
    let server = FakeServer::new();
    let device = apart(server.empty_account());
    let (before, now) = (made_up(), made_up());
    set_local_password(&device, &before);
    stored(vault_of(&device).put_first_key(&before).unwrap());
    set_local_password(&device, &now);
    let key = stored(vault_of(&device).put_first_key(&now).unwrap());
    assert!(opens_for(&device, &server, &now));

    assert_eq!(stored(vault_of(&device).put_first_key(&before).unwrap()).key_id, key.key_id);
    assert!(opens_for(&device, &server, &now));
}

/// What is sent may arrive and the program end, so it has to be known before that.
#[test]
fn a_wrapping_is_remembered_before_it_is_sent() {
    let server = FakeServer::new();
    let device = apart(server.empty_account());
    let path = device.vault.borrow().path();
    let count = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let remembered = count.clone();
    server.before(move |seen| {
        if seen.is("PUT vault/key") {
            let db = another_copy(&path);
            let sent = seen.json()["wrappedKey"].as_str().unwrap().to_string();
            let is_known = SealedSyncRepository::new(db.connection()).is_own_wrapping(&sent).unwrap();
            remembered.fetch_add(usize::from(is_known), std::sync::atomic::Ordering::SeqCst);
        }
        None
    });
    for sent in 1..=3 {
        let password = made_up();
        set_local_password(&device, &password);
        let key = stored(vault_of(&device).put_first_key(&password).unwrap());
        assert!(opens_for(&device, &server, &password));
        if sent == 3 {
            join(&device, &key);
            assert_eq!(change_password(&device, &made_up()), None);
            assert_eq!(count.load(std::sync::atomic::Ordering::SeqCst), 4);
        }
    }
}

#[test]
fn a_device_knows_its_last_twenty_wrappings() {
    let (_account, device) = joined();
    let made: Vec<String> = (0..22).map(|number| format!("made {number}")).collect();
    let vault = VaultRef { generation: 2, key_id: super::server::KEY_ID.to_string() };
    for text in &made {
        device.sealed().remember_wrapping(&vault, text).unwrap();
    }
    let known: Vec<bool> = made.iter().map(|text| device.sealed().is_own_wrapping(text).unwrap()).collect();
    assert_eq!(known, (0..22).map(|number| number >= 2).collect::<Vec<_>>());
    device.sealed().leave().unwrap();
    assert_eq!(device.count("own_wrappings"), 0, "they're for that account");
}

/// The notes don't wait for the key, and it isn't given up.
#[test]
fn a_server_that_never_takes_the_key_is_not_asked_for_ever() {
    let (account, device) = joined();
    device.sync();
    device.write(&id(1), "One");
    account.server.before(|seen| seen.is("PUT vault/key").then(|| Answer::coded(409, "key_changed")));
    assert!(change_password(&device, &made_up()).is_some());
    account.server.seen();
    device.sync();
    assert!((1..=5).contains(&key_writes(&account).len()));
    assert_eq!(account.note(&id(1)).unwrap().content, "One");
    assert!(is_owed(&device) && !is_untold(&device));
}

/// The same while this one is wrapping the key: what it has wrapped by then isn't sent.
#[test]
fn a_password_that_changes_while_the_key_is_wrapped_is_not_undone() {
    let server = FakeServer::new();
    let device = apart(server.empty_account());
    let (first, before, now) = (made_up(), made_up(), made_up());
    stored(put_first_key(&device, &first).unwrap());
    device.conn().execute("UPDATE pending_key SET generation = 3", []).unwrap();
    server.vault(&device.account, |vault| vault.generation = 3);
    let wrapped = wrap_sync_key(&device.sealed().pending_key(&device.account.user_id, &device.key).unwrap().unwrap().sync_key, &first, &device.account.user_id, 3).unwrap();
    device.sealed().remember_wrapping(&device.sealed().vault_to_come().unwrap().unwrap(), &wrapped).unwrap();
    server.vault(&device.account, |vault| vault.wrap(&wrapped));
    set_local_password(&device, &before);
    device.conn().execute("UPDATE sealed_accounts SET generation = 1", []).unwrap();
    server.seen();

    let (path, local_key, link) = (device.vault.borrow().path(), device.key, device.link.clone());
    let mut held = device.link.gate.hold();
    let asking = std::thread::spawn(move || {
        let db = another_copy(&path);
        AccountVault::connected(db.connection(), &local_key, &link).unwrap().unwrap().put_first_key(&before).map(|first| stored(first).generation)
    });
    // It notes the generation, and has nothing more to store until the key is wrapped
    while highest(&device) != 3 && !asking.is_finished() {
        drop(held);
        std::thread::yield_now();
        held = device.link.gate.hold();
    }
    while !device.link.gate.is_waited_for() && !asking.is_finished() {
        std::thread::yield_now();
    }
    set_local_password(&device, &now);
    drop(held);
    assert_eq!(asking.join().unwrap().unwrap(), 3);
    assert!(server.seen().iter().all(|seen| !seen.is("PUT vault/key")));
}

/// The same before anything is wrapped, or between that and storing it: a password that was given
/// up gets to no server.
#[test]
fn a_password_that_is_not_the_vault_s_any_more_wraps_nothing() {
    let (before, now) = (made_up(), made_up());
    // How each of them wraps it, and how many wrappings the device knows of its own until then
    let empty = || {
        let server = FakeServer::new();
        let device = apart(server.empty_account());
        (server, device)
    };
    let in_sync = || {
        let (account, device) = joined();
        device.sync();
        (account.server, device)
    };
    type Wraps = fn(&AccountVault<'_>, &str) -> anyhow::Result<()>;
    type Case<'a> = (&'a str, &'a dyn Fn() -> (FakeServer, Device), Wraps);
    let cases: [Case<'_>; 2] = [
        ("a first key", &empty, |vault, password| vault.put_first_key(password).map(|_| ())),
        ("another wrapping", &in_sync, |vault, password| vault.rewrap_sync_key(password, Over::LastSeen).map(|_| ())),
    ];
    for (about, make, wraps) in cases {
        for is_meanwhile in [false, true] {
            let (server, device) = make();
            set_local_password(&device, &before);
            server.seen();
            if is_meanwhile {
                let (vault, now, mut is_changed) = (device.vault.clone(), now.clone(), false);
                Device::at_points(move |point| if point == Point::BeforeStoring && !std::mem::replace(&mut is_changed, true) {
                    let vault = vault.borrow();
                    crate::vault::store_local_envelope(vault.conn(), &crate::crypto::CryptoService::new(), &now, &vault.key).unwrap();
                });
            } else {
                set_local_password(&device, &now);
            }
            let error = wraps(&vault_of(&device), &before).unwrap_err();
            Device::at_no_points();
            assert!(error.is::<PasswordChanged>(), "{about}, meanwhile {is_meanwhile}: {error:#}");
            assert!(server.seen().iter().all(|seen| !seen.is("PUT vault/key")), "{about}, meanwhile {is_meanwhile}");
            for table in ["pending_key", "owed_keys", "own_wrappings"] {
                assert_eq!(device.count(table), 0, "{about}, meanwhile {is_meanwhile}: {table}");
            }
        }
    }
}

/// However often it's tried. The one that the server has stays known as this device's, or the next
/// try would take it for another device's.
#[test]
fn a_key_is_wrapped_once_for_each_call() {
    let server = FakeServer::new();
    let device = apart(server.empty_account());
    let (before, now) = (made_up(), made_up());
    put_first_key(&device, &before).unwrap();
    let there = server.vault(&device.account, |vault| vault.wrapped_key.clone());
    set_local_password(&device, &now);
    server.before(|seen| seen.is("PUT vault/key").then(|| Answer::coded(409, "key_changed")));
    for number in 0..18 {
        device.sealed().remember_wrapping(&device.sealed().vault_to_come().unwrap().unwrap(), &format!("made {number}")).unwrap();
    }
    for _ in 0..3 {
        server.seen();
        let known: Vec<String> = hashes(&device);
        assert_eq!(error_of(vault_of(&device).put_first_key(&now)), SealedSyncError::KeyChanged);
        let sent: BTreeSet<String> = server.seen().iter().filter(|seen| seen.is("PUT vault/key"))
            .map(|seen| seen.json()["wrappedKey"].as_str().unwrap().to_string()).collect();
        assert_eq!(sent.len(), 1, "the same text each time");
        assert_eq!(hashes(&device).iter().filter(|hash| !known.contains(hash)).count(), 1);
        assert!(device.sealed().is_own_wrapping(&there).unwrap());
    }
    assert_eq!(device.count("own_wrappings"), 20);
    server.behave();
    stored(vault_of(&device).put_first_key(&now).unwrap());
    assert!(opens_for(&device, &server, &now));

    // Nor is another made if an earlier request turns out to have been on its way for long
    let device = apart(server.empty_account());
    server.before(|seen| seen.is("PUT vault/key").then(Answer::lost));
    server.seen();
    assert!(put_first_key(&device, &before).is_err());
    let late = server.seen().iter().find(|seen| seen.is("PUT vault/key")).unwrap().json();
    set_local_password(&device, &now);
    let (account, at_server, mut is_first) = (device.account.clone(), server.clone(), true);
    server.before(move |seen| (seen.is("PUT vault/key") && std::mem::take(&mut is_first)).then(|| {
        at_server.vault(&account, |vault| {
            (vault.state, vault.generation, vault.key_id) = (State::Ready, 1, late["keyId"].as_str().unwrap().to_string());
            vault.wrap(late["wrappedKey"].as_str().unwrap());
        });
        Answer::coded(409, "key_changed")
    }));
    stored(vault_of(&device).put_first_key(&now).unwrap());
    assert!(opens_for(&device, &server, &now));
    assert_eq!(device.count("own_wrappings"), 2, "the late one, and the one of now");
}

/// The hashes of the wrappings that a device knows for its own
fn hashes(device: &Device) -> Vec<String> {
    device.conn().prepare("SELECT hash FROM own_wrappings").unwrap().query_map([], |row| row.get(0)).unwrap().map(Result::unwrap).collect()
}

/// The server's password is another device's, and nobody here knows it. The key is this one's.
#[test]
fn an_own_key_needs_no_password_to_join_with() {
    for is_ours_owed in [false, true] {
        let server = FakeServer::new();
        let (device, other) = { let account = server.empty_account(); (apart(account.clone()), apart(server.another(&account))) };
        let (first, theirs, ours) = (made_up(), made_up(), made_up());
        let made = stored(put_first_key(&device, &first).unwrap());
        join(&other, &open(&other, &first).unwrap());
        assert_eq!(change_password(&other, &theirs), None);
        if is_ours_owed {
            change_password(&device, &ours);
            assert_eq!(device.count("owed_keys"), 1);
        }

        let key = vault_of(&device).own_key(&read(&device)).unwrap().unwrap();
        assert_eq!((&key.sync_key, key.generation, &key.key_id), (&made.sync_key, 1, &made.key_id));
        join(&device, &key);
        assert!(is_untold(&device), "the two differ");
        server.seen();
        device.sync();
        assert!(opens_for(&device, &server, &theirs), "nobody undoes that");
        assert!(server.seen().iter().all(|seen| !seen.is("PUT vault/key")));
        assert!(!is_owed(&device) && is_untold(&device));
    }

    // One that isn't the account's is none to join with, nor one that was never sent for that generation
    let account = Account::in_generation(&FakeServer::new(), 3);
    let device = apart(account.server.another(&account.on_server));
    assert!(vault_of(&device).own_key(&read(&device)).unwrap().is_none());
    let pending = PendingKey {
        user_id: account.on_server.user_id.clone(), purpose: KeyPurpose::First, sync_key: account.sync_key().into(), generation: 2, move_id: None,
    };
    device.sealed().save_pending_key(&pending, &device.key).unwrap();
    assert_eq!(situation(&device), Situation::Committed);
    assert!(vault_of(&device).own_key(&read(&device)).unwrap().is_none());
    device.sealed().save_pending_key(&PendingKey { generation: 3, ..pending }, &device.key).unwrap();
    assert!(vault_of(&device).own_key(&read(&device)).unwrap().is_some());
    device.conn().execute("UPDATE pending_key SET sync_key = 'damaged'", []).unwrap();
    assert!(vault_of(&device).own_key(&read(&device)).unwrap().is_none());
}

/// A change that it made itself and that the server hasn't heard of is no other device's.
#[test]
fn an_own_key_that_only_this_device_has_wrapped_gets_the_password_of_now() {
    let server = FakeServer::new();
    let device = apart(server.empty_account());
    let (first, ours) = (made_up(), made_up());
    put_first_key(&device, &first).unwrap();
    change_password(&device, &ours);
    join(&device, &vault_of(&device).own_key(&read(&device)).unwrap().unwrap());
    assert!(is_owed(&device) && !is_untold(&device));
    device.sync();
    assert!(opens_for(&device, &server, &ours));
}

/// It has joined the account that was emptied, and given it another key.
fn joined_with_a_key_to_come(password: &str) -> (FakeServer, Device, AccountKey) {
    let (account, device) = joined();
    device.sync();
    account.server.vault(&account.on_server, |vault| vault.empty(0));
    let key = stored(put_first_key(&device, password).unwrap());
    assert_eq!((situation(&device), device.sealed().is_joined().unwrap()), (Situation::Committed, true));
    (account.server, device, key)
}

/// Both keys are wrapped with a new password, and what is owed for one never goes over the other's.
#[test]
fn a_change_of_password_is_owed_to_the_key_that_is_to_come_too() {
    let (before, now) = (made_up(), made_up());
    for is_offline in [true, false] {
        let (server, device, key) = joined_with_a_key_to_come(&before);
        if is_offline {
            server.before(|_| Some(Answer::lost()));
        }
        assert_eq!(change_password(&device, &now), text("envelope.server_update_pending"), "offline: {is_offline}");
        assert_eq!(device.count("owed_keys"), if is_offline { 2 } else { 1 }, "the first key's vault is gone");
        server.behave();
        assert!(opens_for(&device, &server, &before));
        join(&device, &key);
        assert_eq!(device.count("owed_keys"), 1);
        device.sync();
        assert!(opens_for(&device, &server, &now) && !opens_for(&device, &server, &before));
        assert!(!is_owed(&device) && !is_untold(&device));
    }
}

/// Nor over the one that another device has wrapped since, with the password of which it joins.
#[test]
fn nor_does_what_is_owed_to_a_key_to_come_undo_another_device_s_password() {
    let (before, ours, theirs) = (made_up(), made_up(), made_up());
    let (server, device, _) = joined_with_a_key_to_come(&before);
    let other = apart(server.another(&device.account));
    join(&other, &open(&other, &before).unwrap());
    change_password(&device, &ours);
    assert_eq!(change_password(&other, &theirs), None);
    join(&device, &open(&device, &theirs).unwrap());
    device.sync();
    assert!(opens_for(&device, &server, &theirs));
    assert!(!is_owed(&device) && is_untold(&device));
}

/// Joining with an account's password says whether it's this vault's too.
#[test]
fn a_device_knows_whether_it_joined_with_its_own_password() {
    let (ours, theirs) = (made_up(), made_up());
    for (about, password, is_changed, expected) in [
        ("its own", &ours, false, false), ("another", &theirs, false, true), ("its own until just before", &ours, true, true),
    ] {
        let account = Account::new();
        wrap_for(&account, password, 1);
        let device = apart(account.server.another(&account.on_server));
        set_local_password(&device, &ours);
        let key = open(&device, password).unwrap();
        if is_changed {
            set_local_password(&device, &theirs);
        }
        join(&device, &key);
        assert_eq!(is_untold(&device), expected, "{about}");
        assert!(unlocks(&device, if is_changed { &theirs } else { &ours }), "{about}: that stays as it is");
        account.server.seen();
        device.sync();
        assert!(key_writes(&account).is_empty() && opens(&account, password), "{about}");
    }
}

/// That password was given up, and nobody would be told that it's the account's again.
#[test]
fn an_earlier_change_is_not_owed_any_more_once_the_key_is_damaged() {
    let (account, device) = joined();
    device.sync();
    let (first, second, third) = (made_up(), made_up(), made_up());
    assert_eq!(change_password(&device, &first), None);
    account.server.before(|_| Some(Answer::lost()));
    change_password(&device, &second);
    account.server.behave();
    assert!(is_owed(&device));
    device.conn().execute("UPDATE sealed_sync SET sync_key = 'damaged'", []).unwrap();
    change_password(&device, &third);
    assert!(!is_owed(&device) && device.sealed().is_key_damaged().unwrap());

    join(&device, &open(&device, &first).unwrap());
    device.sync();
    assert!(opens(&account, &first) && is_untold(&device));
}

/// It's told once, and stays so until the two are the same again. Whoever asks later still gets to know.
#[test]
fn that_the_account_has_another_password_outlives_the_telling() {
    let (ours, theirs, now) = (made_up(), made_up(), made_up());
    let account = Account::new();
    wrap_for(&account, &theirs, 1);
    let device = apart(account.server.another(&account.on_server));
    set_local_password(&device, &ours);
    join(&device, &open(&device, &theirs).unwrap());
    let told = || device.act(|vault| sealed::take_password_notice(&vault.app).is_some());
    let is_so = || device.sealed().has_other_password().unwrap();
    assert!(is_untold(&device) && told());
    assert!(!is_untold(&device) && !told() && is_so());
    device.sync();
    assert!(is_so());

    // A password that isn't this vault's says nothing new, also if it opens the account's key
    open(&device, &theirs).unwrap();
    assert!(open(&device, &ours).is_err() && is_so());

    // Another device changes it too, just before this one. That is news again
    let changed_there = |password: &str| {
        let wrapped = wrap_sync_key(&account.sync_key(), password, &account.on_server.user_id, 1).unwrap();
        let (server, on_server) = (account.server.clone(), account.on_server.clone());
        let mut is_done = false;
        account.server.before(move |seen| {
            if seen.is("PUT vault/key") && !std::mem::replace(&mut is_done, true) {
                server.vault(&on_server, |vault| vault.wrap(&wrapped));
            }
            None
        });
    };
    changed_there(&made_up());
    assert!(change_password(&device, &now).is_some());
    assert!(is_so() && !told(), "it was told as the password was changed");

    // To the same one, so they are the same
    let same = made_up();
    changed_there(&same);
    assert_eq!(change_password(&device, &same), None);
    account.server.behave();
    assert!(opens(&account, &same) && !is_owed(&device));
    assert!(!is_so() && !told());

    // And once the server has this one's
    device.conn().execute("UPDATE sealed_sync SET password_elsewhere = 1, password_told = 1", []).unwrap();
    assert_eq!(change_password(&device, &now), None);
    assert!(opens(&account, &now) && !is_so());

    // Or it turns out that it opens the account's key already. If another copy of the program has just
    // changed this vault's, that isn't so
    device.conn().execute("UPDATE sealed_sync SET password_elsewhere = 1, password_told = 1", []).unwrap();
    let (vault, mut stores) = (device.vault.clone(), 0);
    Device::at_points(move |point| if point == Point::BeforeStoring {
        stores += 1;
        if stores == 2 {
            let vault = vault.borrow();
            crate::vault::store_local_envelope(vault.conn(), &crate::crypto::CryptoService::new(), &made_up(), &vault.key).unwrap();
        }
    });
    open(&device, &now).unwrap();
    Device::at_no_points();
    assert!(is_so());
    set_local_password(&device, &now);
    open(&device, &now).unwrap();
    assert!(!is_so() && !told());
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
    told += &format!("{:#}", put_first_key(&new, &passwords[2]).unwrap_err());
    account.server.behave();
    account.server.after(|seen, answer| if seen.is("PUT vault/key") { Answer::lost() } else { answer });
    let first = vault_of(&new).put_first_key(&passwords[2]).unwrap();
    told += &format!("{first:?}{:?}", read(&new));
    let made = stored(first).sync_key;
    told += &std::fs::read_to_string(log.path()).unwrap();
    assert!(told.contains("ChangePassword"), "the log should be read");
    assert!(device.sealed().owed_to_own_vault().unwrap().is_some() && new.count("pending_key") == 1);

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

/// What a device that hasn't joined asks of a server of version 1, when it changes its password,
/// syncs a new note, a changed one, a deletion and a saved search, and syncs again. Ciphertext is
/// as the texts in it, and what differs at each run as its name.
fn what_is_asked_of_version_1(device: &Device, server: &FakeServer) -> Vec<String> {
    use crate::crypto::{CryptoService, EncryptedData};
    use serde_json::Value;

    fn plain(value: &mut Value, device: &Device, hashes: &mut Vec<String>) {
        match value {
            Value::Object(fields) => fields.iter_mut().for_each(|(name, value)| match name.as_str() {
                "blob" => *value = json!("blob"),
                "deviceId" | "clientId" => *value = json!(name),
                _ => plain(value, device, hashes),
            }),
            Value::Array(values) => values.iter_mut().for_each(|value| plain(value, device, hashes)),
            Value::String(text) => {
                if let Ok(encrypted) = serde_json::from_str::<EncryptedData>(text) {
                    *text = CryptoService::new().decrypt_text(&encrypted, &device.key).unwrap();
                } else if text.len() == 44 && text.ends_with('=') {
                    let number = hashes.iter().position(|hash| hash == text).unwrap_or_else(|| {
                        hashes.push(text.clone());
                        hashes.len() - 1
                    });
                    *text = format!("hash {number}");
                } else if text.parse::<chrono::DateTime<chrono::Utc>>().is_ok_and(|date| date.timestamp() > 1_780_000_000) {
                    *text = "now".to_string();
                }
            }
            _ => {}
        }
    }

    // One that an older client wrote, without a hash, and with a date that this one writes otherwise
    let encrypted = |text: &str| serde_json::to_string(&CryptoService::new().encrypt_text(text, &device.key).unwrap()).unwrap();
    let old_note = json!({
        "id": id(4), "createdAt": "2026-01-01T00:00:00.000Z", "modifiedAt": "2026-01-02T00:00:00.100Z", "syncedAt": "2026-01-02T00:00:00Z",
        "content": encrypted("Four"), "tags": [], "attachments": [], "pinned": false, "deleted": false, "version": 1, "wordWrap": true,
        "syntaxLanguage": "plain",
    });
    server.before(move |seen| match seen.line().as_str() {
        "GET v1/auth/wrapped-key" => Some(Answer::refused(404)),
        "PUT v1/auth/wrapped-key" => Some(Answer::json(json!({}))),
        "POST v1/sync/push" => {
            let accepted: Vec<Value> = seen.json()["notes"].as_array().into_iter().flatten()
                .map(|note| json!({ "id": note["id"], "serverVersion": 1, "syncedAt": "2026-01-03T00:00:00Z" })).collect();
            Some(Answer::json(json!({ "accepted": accepted, "rejected": [], "syncedAt": "2026-01-03T00:00:00Z" })))
        }
        "POST v1/sync/pull" => Some(Answer::json(json!({
            "notes": if seen.json()["cursor"] == "" { vec![old_note.clone()] } else { vec![] }, "deletions": [], "attachments": [],
            "syncedAt": "2026-01-03T00:00:00Z", "versions": [], "inboxItems": [], "cursor": "c1", "nextCursor": "c1", "hasMore": false,
        }))),
        _ => None,
    });
    let sync = || device.act(|vault| sync::perform_sync(&mut vault.app, false)).map(|_| ()).unwrap();
    let day = |day: u32| chrono::TimeZone::with_ymd_and_hms(&chrono::Utc, 2026, 1, day, 0, 0, 0).unwrap();
    for (number, text) in [(1, "One"), (2, "Two"), (3, "Three")] {
        let mut note = crate::models::Note { id: id(number), created_at: day(1), modified_at: day(2), ..crate::models::Note::new(text.to_string()) };
        note.tags = vec!["Work".to_string()];
        device.notes().create(&note, &device.key).unwrap();
    }
    device.act(|vault| change_password_of(&mut vault.app, &made_up()));
    sync();
    device.edit(&id(1), "One, changed");
    device.edit(&id(4), "Four, changed");
    device.notes().hard_delete(&id(2)).unwrap();
    sync();
    sync();
    let mut hashes = Vec::new();
    server.seen().iter().map(|seen| {
        let mut body = seen.json();
        plain(&mut body, device, &mut hashes);
        let mut query: Vec<_> = seen.query.iter().map(|(name, value)| format!("{name}={value}")).collect();
        query.sort();
        format!("{} {query:?} {:?} {body}", seen.line(), seen.if_match)
    }).collect()
}

/// A server of today, and one that knows version 2, hear the same from it as ever. The file was
/// printed by the version before accounts had keys here (b0084d80).
#[test]
fn a_device_that_has_not_joined_asks_for_no_vault_and_sends_no_sealed_key() {
    let account = Account::new();
    let device = apart(account.server.another(&account.on_server));
    let asked = what_is_asked_of_version_1(&device, &account.server);
    let before: Vec<String> = serde_json::from_str(include_str!("asked_of_version_1.json")).unwrap();
    assert_eq!(asked, before);
    for table in ["owed_keys", "pending_key", "sealed_accounts"] {
        assert_eq!(device.count(table), 0, "{table}");
    }
}

#[test]
fn a_pending_key_follows_the_vault_to_another_key() {
    let server = FakeServer::new();
    let device = apart(server.empty_account());
    server.before(|seen| seen.is("PUT vault/key").then(Answer::lost));
    assert!(put_first_key(&device, &made_up()).is_err());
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
    let key = stored(put_first_key(&one, &first).unwrap());
    assert_eq!((situation(&one), situation(&two)), (Situation::Committed, Situation::NeedsKey));
    join(&one, &key);
    join(&two, &open(&two, &first).unwrap());
    assert_eq!((situation(&one), situation(&two)), (Situation::Current, Situation::Current));

    // A change of password that is stored and not sent goes with the sync
    assert!(owe_key(one.conn(), &one.key, &second, Over::LastSeen, || Ok(())).unwrap() == KeyOwed::Owed);
    one.write(&id(1), "One");
    one.sync();
    assert!(!is_owed(&one) && key_there(&two, &first).is_err());
    assert_eq!(key_there(&two, &second).unwrap(), key.key_id);
    two.sync();
    assert_eq!(two.text(&id(1)), "One");

    // Both change it. The second hears that it was too late, and another change goes through
    for device in [&one, &two] {
        assert!(owe_key(device.conn(), &device.key, if std::ptr::eq(device, &one) { &third } else { &first }, Over::LastSeen, || Ok(())).unwrap() == KeyOwed::Owed);
    }
    assert_eq!(vault_of(&one).send_owed_key(None).unwrap(), KeySent::Stored);
    assert_eq!(vault_of(&one).send_owed_key(None).unwrap(), KeySent::Nothing);
    assert_eq!(vault_of(&two).send_owed_key(None).unwrap(), KeySent::PasswordElsewhere);
    assert_eq!(key_there(&two, &third).unwrap(), key.key_id);
    assert_eq!(change_password(&two, &first), None);
    assert_eq!(key_there(&one, &first).unwrap(), key.key_id);

    // One sent before, whose reply never came
    assert!(owe_key(one.conn(), &one.key, &second, Over::Of(&time_of(&one)), || Ok(())).unwrap() == KeyOwed::Owed);
    let owed = one.sealed().owed_to_own_vault().unwrap().unwrap();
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
    assert_eq!(stored(put_first_key(&lost, &first).unwrap()).key_id, vault.key_id);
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
                let first = put_first_key(&device, password).unwrap();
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
