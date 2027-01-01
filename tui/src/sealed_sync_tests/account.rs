//! What the account needs from the user (`crate::sealed_account`), and what comes of their answers

use super::device::{id, note_body, Account, Device};
use super::joining::vault::{assert_joined, joiner, old, old_device};
use super::keys::{is_owed, opens, set_local_password, wrap_for};
use super::moving::{NewWorld, OldWorld, ITEMS, COMMIT};
use super::server::{Answer as Reply, FakeServer, State};
use crate::change_tests::vault::token;
use crate::crypto::CryptoService;
use crate::repository::account_answers::{AccountAnswers, Answer};
use crate::repository::sealed::ItemKind;
use crate::repository::sealed_key::PasswordCase;
use crate::repository::sync::SyncRepository;
use crate::sealed_account::{look, unfinished, upload_again, use_own_password, Looked, Need, OwnAnswer, PasswordFor};
use crate::sealed_move::{MovePurpose, MoveResult};
use crate::sealed_sync::run::StopReason;
use crate::sealed_sync::{fetch_again, FetchedAgain, JoinResult};
use crate::test_support::made_up;
use crate::ui::operations::envelope::{adopt_account_key, ServerLink};

fn looked(device: &Device, password: &str) -> Looked {
    joiner(device, |joiner| look(joiner, Some(password), true, &mut |_, _| {}))
}

fn need(device: &Device, password: &str) -> Need {
    let looked = looked(device, password);
    looked.need.unwrap_or_else(|| panic!("nothing known: {:?}", looked.error))
}

fn says(device: &Device, answer: Answer) {
    AccountAnswers::new(device.conn()).set(&device.account.user_id, answer, true).unwrap();
}

fn asks(why: PasswordFor) -> Need {
    Need::Password { why, is_in: false, has_own_key: false, trouble: None, is_another: false }
}

// ---------------------------------------------------------------- What a look finds

#[test]
fn an_account_from_before_is_offered_the_upgrade_until_the_user_says_later() {
    let world = OldWorld::new();
    let offer = |is_new| Need::Upgrade { is_new, never_synced: false, begun_by: None };
    assert_eq!(need(&world.device, &world.password), offer(true));
    says(&world.device, Answer::OfferPutOff);
    let looked = looked(&world.device, &world.password);
    assert_eq!((looked.need.clone(), looked.lets_sync()), (Some(offer(false)), true), "today's sync goes on");

    let new = world.another();
    new.conn().execute("UPDATE sync_metadata SET last_sync_at = NULL", []).unwrap();
    assert_eq!(need(&new, &world.password), Need::Upgrade { is_new: true, never_synced: true, begun_by: None });
}

#[test]
fn another_device_that_has_begun_is_named() {
    let world = OldWorld::new();
    world.server.before(|seen| seen.is(ITEMS).then(Reply::lost));
    world.there("note", &id(1), "groceries", serde_json::json!({}));
    world.ask().by(&world.device);
    world.server.behave();
    let other = world.another();
    let Need::Upgrade { begun_by: Some(mover), .. } = need(&other, &world.password) else { panic!("nobody has begun") };
    assert!(mover.device.is_some() && mover.last_activity.is_some());
    assert_eq!(need(&world.device, &world.password), Need::Unfinished { purpose: MovePurpose::Upgrade, may_be_done: false });
}

/// Point 45, for a program that was started again
#[test]
fn a_move_whose_commit_was_sent_may_be_done_for_as_long_as_nobody_can_be_asked() {
    let world = NewWorld::new();
    let mut is_down = false;
    world.server.before(move |seen| {
        is_down |= seen.is(COMMIT);
        is_down.then(Reply::lost)
    });
    world.ask().by(&world.device);
    let found = looked(&world.device, &world.password);
    assert_eq!((found.need, found.stop.unwrap().reason), (None, StopReason::Offline));
    assert_eq!(unfinished(world.device.conn(), true).unwrap(), Some(Need::Unfinished { purpose: MovePurpose::ReplaceKey, may_be_done: true }));
    world.server.behave();
    assert_eq!(need(&world.device, &world.password), Need::Unfinished { purpose: MovePurpose::ReplaceKey, may_be_done: false });
}

/// Point 1
#[test]
fn with_sealed_sync_off_nothing_is_asked_or_given() {
    let world = OldWorld::new();
    world.server.store().is_switched_off = true;
    let kept = world.device.keep();
    world.server.seen();
    let found = looked(&world.device, &world.password);
    assert_eq!((found.need.clone(), found.can_replace_key, found.lets_sync()), (Some(Need::Nothing), false, true));
    assert_eq!(super::moving::lines(&world.server), ["GET vault"]);
    assert!(world.device.keep().is_same_but_for(&kept, &[]));

    let new = Device::apart(world.server.empty_account());
    super::entries::connect(&new);
    set_local_password(&new, &world.password);
    assert_eq!(need(&new, &world.password), Need::Nothing);
    assert_eq!(new.count("pending_key"), 0);
    SyncRepository::new(new.conn()).record_sealed_pull(chrono::Utc::now()).unwrap();
    let found = looked(&new, &world.password);
    assert_eq!((found.need.clone(), found.lets_sync()), (Some(Need::Nothing), true), "the notes of an account of version 1 were deleted");
}

/// Point 2
#[test]
fn a_new_account_gets_its_first_key_without_a_question() {
    let server = FakeServer::new();
    let on_server = server.empty_account();
    let device = Device::apart(on_server.clone());
    super::entries::connect(&device);
    let password = made_up();
    set_local_password(&device, &password);
    device.write(&id(1), "groceries");
    let found = looked(&device, &password);
    assert!(matches!(found.joined, Some(JoinResult::Joined { has_other_password: false, .. })), "{found:?}");
    assert_eq!((found.need.clone(), found.lets_sync()), (Some(Need::Nothing), false), "the joining has synced");
    assert_joined(&device);
    assert!(super::moving::account_of(&server, &device).note(&id(1)).is_some());

    // The next one finds it there, and its password is tried without a question
    let another = Device::apart(server.another(&on_server));
    super::entries::connect(&another);
    set_local_password(&another, &password);
    assert_eq!(need(&another, &password), Need::Nothing);
    assert_eq!(another.text(&id(1)), "groceries");
}

/// A sync of version 1 would make it an account of version 1.
#[test]
fn a_new_account_that_could_not_get_its_key_is_not_synced_the_old_way() {
    let fake = FakeServer::new();
    let device = Device::apart(fake.empty_account());
    super::entries::connect(&device);
    let password = made_up();
    set_local_password(&device, &password);
    fake.before(|seen| seen.is("PUT vault/key").then(Reply::lost));
    let found = looked(&device, &password);
    assert_eq!((found.need.clone(), found.lets_sync()), (None, false), "{found:?}");
}

/// Point 5
#[test]
fn the_password_that_was_just_typed_is_tried_before_anybody_is_asked() {
    let world = old();
    let password = made_up();
    wrap_for(&world.account, &password, 1);
    assert_eq!(need(&world.device, &made_up()), asks(PasswordFor::Upgraded));
    assert!(!world.device.sealed().is_joined().unwrap());
    set_local_password(&world.device, &password);
    assert_eq!(need(&world.device, &password), Need::Nothing);
    assert_joined(&world.device);

    // The key is replaced, with another password
    let moved = Account::existing(&world.account.server, world.account.on_server.clone(), *crate::crypto::sealed::generate_sync_key());
    world.account.server.vault(&world.account.on_server, |vault| vault.key_id = crate::crypto::sealed::SyncKeys::derive(&moved.sync_key()).key_id().to_string());
    wrap_for(&moved, &made_up(), 2);
    let Need::Password { why, is_in, .. } = need(&world.device, &password) else { panic!("no password is asked for") };
    assert_eq!((why, is_in), (PasswordFor::Replaced, true));
}

/// Points 5, 7 and 8
#[test]
fn an_unlock_says_whether_the_password_is_the_accounts_and_why_it_is_not() {
    let world = NewWorld::new();
    let case = || world.device.sealed().password_case().unwrap();
    let look_again = || assert_eq!(need(&world.device, &world.password), Need::Nothing);
    look_again();
    assert_eq!(case(), None);

    wrap_for(&world.account, &made_up(), 2);
    look_again();
    assert_eq!(case(), Some(PasswordCase::CannotOpen), "nobody knows that another device did that");
    world.server.vault(&world.account.on_server, |vault| vault.wrap("nonsense"));
    look_again();
    assert_eq!(case(), Some(PasswordCase::Damaged));
    wrap_for(&world.account, &world.password, 2);
    look_again();
    assert_eq!(case(), None);
}

/// The server was put back to a copy from before the password was changed here.
#[test]
fn a_server_with_this_devices_older_password_gets_the_new_one_at_the_next_unlock() {
    let world = NewWorld::new();
    let first = made_up();
    super::keys::change_password(&world.device, &first);
    let earlier = world.server.vault(&world.account.on_server, |vault| vault.wrapped_key.clone());
    let second = made_up();
    super::keys::change_password(&world.device, &second);
    world.server.vault(&world.account.on_server, |vault| vault.wrap(&earlier));
    assert!(!opens(&world.account, &second));
    assert_eq!(need(&world.device, &second), Need::Nothing);
    assert!(opens(&world.account, &second));
    assert_eq!(world.device.sealed().password_case().unwrap(), None);
}

/// Point 18
#[test]
fn an_emptied_account_waits_for_an_answer_and_keeps_it_for_as_long_as_the_question_stands() {
    let world = NewWorld::new();
    world.account.put_note(note_body(&id(1), "groceries", &[&token("one")]));
    world.device.sync();
    world.server.vault(&world.account.on_server, |vault| vault.empty(0));
    let found = looked(&world.device, &world.password);
    assert_eq!((found.need.clone(), found.lets_sync()), (Some(Need::Emptied { is_paused: false }), false));
    says(&world.device, Answer::KeepPaused);
    assert_eq!(need(&world.device, &world.password), Need::Emptied { is_paused: true });

    let upload = |password: &str| joiner(&world.device, |joiner| upload_again(joiner, password, &mut |_, _| {}));
    assert!(matches!(upload(&made_up()), OwnAnswer::WrongPassword));
    assert!(world.server.vault(&world.account.on_server, |vault| vault.state == State::Empty));
    let OwnAnswer::Done(JoinResult::Joined { sync, .. }) = upload(&world.password) else { panic!("not uploaded") };
    assert_eq!(sync.stopped, None);
    assert!(super::moving::account_of(&world.server, &world.device).note(&id(1)).is_some());

    // It's asked again if that happens again
    assert_eq!(need(&world.device, &world.password), Need::Nothing);
    world.server.vault(&world.account.on_server, |vault| vault.empty(0));
    assert_eq!(need(&world.device, &world.password), Need::Emptied { is_paused: false });
}

/// Point 18: that leads to joining, and not to an error.
#[test]
fn an_emptied_account_that_another_device_was_quicker_to_fill_is_joined() {
    let world = NewWorld::new();
    world.account.put_note(note_body(&id(1), "groceries", &[&token("one")]));
    world.device.sync();
    let other = old_device(&world.account);
    set_local_password(&other, &world.password);
    world.server.vault(&world.account.on_server, |vault| vault.empty(0));
    other.write(&id(2), "from the other one");
    joiner(&other, |joiner| upload_again(joiner, &world.password, &mut |_, _| {}));
    let answer = joiner(&world.device, |joiner| upload_again(joiner, &world.password, &mut |_, _| {}));
    assert!(matches!(answer, OwnAnswer::Done(JoinResult::Joined { .. })), "{answer:?}");
    assert_eq!(world.device.text(&id(2)), "from the other one");
}

#[test]
fn a_server_that_was_put_back_stops_sync_until_somebody_sees_to_it() {
    let world = NewWorld::new();
    world.server.vault(&world.account.on_server, |vault| vault.generation = 1);
    let found = looked(&world.device, &world.password);
    assert_eq!((found.need.clone(), found.lets_sync()), (Some(Need::Behind { can_delete: true }), false));
}

// ---------------------------------------------------------------- This vault's password for the account

/// Points 6 and 7: it takes that button to replace a key that nobody here can open.
#[test]
fn only_the_users_own_answer_makes_this_vaults_password_the_accounts() {
    let world = NewWorld::new();
    for broken in [false, true] {
        let elsewhere = made_up();
        wrap_for(&world.account, &elsewhere, 2);
        if broken {
            world.server.vault(&world.account.on_server, |vault| vault.wrap("nonsense"));
        }
        for _ in 0..2 {
            need(&world.device, &world.password);
            world.device.sync();
        }
        assert!(!opens(&world.account, &world.password) && !is_owed(&world.device));

        let own = |password: &str| joiner(&world.device, |joiner| use_own_password(joiner, password, &mut |_, _| {}));
        assert!(matches!(own(&elsewhere), OwnAnswer::WrongPassword));
        assert!(!opens(&world.account, &world.password));
        assert!(matches!(own(&world.password), OwnAnswer::Done(JoinResult::Joined { has_other_password: false, .. })));
        assert!(opens(&world.account, &world.password));
        assert_eq!(world.device.sealed().password_case().unwrap(), None);
    }
}

/// Point 6: this device gave the account its key, and another has changed the password before this one was in.
#[test]
fn a_device_that_made_the_key_gets_in_with_its_own_password() {
    let server = FakeServer::new();
    let device = super::keys::apart(server.empty_account());
    let password = made_up();
    super::keys::stored(super::keys::put_first_key(&device, &password).unwrap());
    let key = *device.sealed().pending_key(&device.account.user_id, &device.key).unwrap().unwrap().sync_key;
    let account = Account::existing(&server, device.account.clone(), key);
    wrap_for(&account, &made_up(), 1);
    let found = need(&device, &password);
    assert_eq!(found, Need::Password { why: PasswordFor::Own, is_in: false, has_own_key: true, trouble: None, is_another: false });
    let answer = joiner(&device, |joiner| use_own_password(joiner, &password, &mut |_, _| {}));
    assert!(matches!(answer, OwnAnswer::Done(JoinResult::Joined { has_other_password: false, .. })), "{answer:?}");
    assert!(opens(&account, &password));
}

/// Two copies of the program: what one is at, the other doesn't call a wrong password.
#[test]
fn a_password_that_could_not_be_tried_is_not_called_wrong() {
    let world = old();
    let password = made_up();
    wrap_for(&world.account, &password, 1);
    set_local_password(&world.device, &password);
    let turn = crate::sealed_sync::lock::alone(world.device.conn()).unwrap();
    let found = looked(&world.device, &password);
    assert_eq!(found.stop.unwrap().reason, StopReason::AlreadySyncing);
    assert_eq!(found.need, Some(asks(PasswordFor::Upgraded)));
    drop(turn);
    assert_eq!(need(&world.device, &password), Need::Nothing);
}

// ---------------------------------------------------------------- Vault health

/// What "Fetch again" does
#[test]
fn something_that_could_not_be_verified_is_asked_for_once_more() {
    let world = NewWorld::new();
    world.account.put_note(note_body(&id(1), "groceries", &[&token("one")]));
    let good = world.account.head("note", &id(1)).unwrap();
    let mut bad = good.clone();
    bad.data = good.data.chars().rev().collect();
    world.account.plant(bad);
    world.device.sync();
    let again = || world.device.start(|start| fetch_again(start, ItemKind::Note, &id(1)).0);
    let is_listed = || !world.device.sealed().unverified().unwrap().is_empty();
    assert!(is_listed());
    assert_eq!(again(), FetchedAgain::Failed);
    world.server.before(|_| Some(Reply::lost()));
    assert_eq!(again(), FetchedAgain::Failed);
    world.server.behave();
    assert!(is_listed());
    world.account.plant(good);
    assert_eq!(again(), FetchedAgain::Stored);
    assert_eq!((world.device.text(&id(1)), is_listed()), ("groceries".to_string(), false));
}

#[test]
fn something_that_the_server_has_no_more_is_not_listed_any_longer() {
    let world = NewWorld::new();
    world.account.put_note(note_body(&id(1), "groceries", &[&token("one")]));
    let mut bad = world.account.head("note", &id(1)).unwrap();
    bad.data = bad.data.chars().rev().collect();
    world.account.plant(bad);
    world.device.sync();
    world.server.vault(&world.account.on_server, |vault| vault.lose("note", &id(1)));
    assert_eq!(world.device.start(|start| fetch_again(start, ItemKind::Note, &id(1)).0), FetchedAgain::NotThere);
    assert!(world.device.sealed().unverified().unwrap().is_empty());
}

/// For the screen to say that no password is needed for what is left
#[test]
fn a_joining_that_ends_early_says_whether_it_is_in_with_the_key_of_now() {
    let world = old();
    let password = made_up();
    wrap_for(&world.account, &password, 1);
    world.account.put_note(note_body(&id(1), "groceries", &[&token("one")]));
    set_local_password(&world.device, &password);
    world.account.server.before(|seen| seen.is("POST sync/pull").then(Reply::lost));
    let found = looked(&world.device, &password);
    assert!(matches!(found.joined, Some(JoinResult::Stopped { is_in: true, is_in_now: true, .. })), "{found:?}");
    assert_eq!(found.need, Some(Need::Nothing));
    assert!(matches!(world.device.stops_for(), Some(StopReason::Offline)));
}

/// The unfinished move of this device goes on, and nobody asks it to begin another.
#[test]
fn a_move_that_went_through_without_its_device_is_followed_by_password() {
    let world = NewWorld::new();
    let mut is_down = false;
    world.server.after(move |seen, answer| {
        is_down |= seen.is(COMMIT);
        if is_down { Reply::lost() } else { answer }
    });
    assert!(matches!(world.ask().by(&world.device).result, MoveResult::Stopped { may_be_done: true, .. }));
    world.server.behave();
    assert_eq!(need(&world.device, &world.password), Need::Nothing);
    assert_joined(&world.device);
}

// ---------------------------------------------------------------- Connecting

fn adopt(device: &Device, password: &str) -> anyhow::Result<[u8; 32]> {
    let client = crate::api::AuthClient::new(device.account.endpoint.clone());
    let server = ServerLink { client: &client, api_key: &device.account.api_key, user_id: &device.account.user_id };
    device.act(|vault| adopt_account_key(vault.app.db.as_ref().unwrap(), &CryptoService::new(), &server, password, &device.key))
}

/// Its key is the account's own, and version 1's route for keys would refuse it.
#[test]
fn a_device_that_connects_to_a_sealed_account_keeps_its_own_key_and_gets_in() {
    let world = NewWorld::new();
    world.account.put_note(note_body(&id(1), "groceries", &[&token("one")]));
    let device = Device::apart(world.server.another(&world.account.on_server));
    let error = adopt(&device, &made_up()).unwrap_err().to_string();
    assert_eq!(error, rust_i18n::t!("envelope.unwrap_failed"));

    world.server.seen();
    assert_eq!(adopt(&device, &world.password).unwrap(), device.key);
    assert_eq!(super::moving::lines(&world.server), ["GET vault"]);
    super::entries::connect(&device);
    assert_eq!(need(&device, &world.password), Need::Nothing);
    assert_eq!(device.text(&id(1)), "groceries");
}

/// No password opens that one, so none is called wrong
#[test]
fn a_device_that_connects_to_an_account_whose_key_is_damaged_is_told_what_is_the_matter() {
    let world = NewWorld::new();
    let device = Device::apart(world.server.another(&world.account.on_server));
    world.server.vault(&world.account.on_server, |vault| vault.wrap("nonsense"));
    let error = adopt(&device, &world.password).unwrap_err().to_string();
    assert_ne!(error, rust_i18n::t!("envelope.unwrap_failed"));
    assert!(error.contains(&*rust_i18n::t!("account_sync.stop.unreadable_key.title")), "{error}");
    assert!(error.contains(&*rust_i18n::t!("account_sync.stop.unreadable_key.body")), "{error}");
}

/// With a wrapped key of version 1 it would be an account of version 1 from then on.
#[test]
fn a_device_that_connects_to_a_new_account_uploads_no_key_of_version_1() {
    for is_offered in [true, false] {
        let server = FakeServer::new();
        server.store().is_switched_off = !is_offered;
        let device = Device::apart(server.empty_account());
        let result = adopt(&device, &made_up());
        // Where it's off the old way is taken, of which this server knows nothing
        assert_eq!(result.is_ok(), is_offered);
        assert_eq!(super::moving::lines(&server).len() == 1, is_offered);
    }
}
