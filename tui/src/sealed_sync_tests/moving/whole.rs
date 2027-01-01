//! What is in an account after a move, and how it gets there

use serde_json::json;

use super::*;
use crate::repository::sealed::ItemKind;
use crate::sealed_sync::run::StopReason;
use crate::sealed_sync_tests::device::{id, note_body, search_body, version_body};
use crate::sealed_sync_tests::keys::opens;
use crate::sealed_sync_tests::server::Answer;

/// One with a thing of each kind in it, which another device has sent
fn full() -> OldWorld {
    let world = OldWorld::new();
    let (note, plain, deleted) = (id(1), id(2), id(3));
    let (kept, of_version) = (id(51), id(52));
    world.there("note", &note, "groceries", json!({ "attachments": [world.file(&kept, "a receipt")], "pinned": true, "color": "red" }));
    world.there("version", &format!("{note}:1"), "groceries before", json!({ "attachments": [world.file(&of_version, "an older receipt")] }));
    world.there("note", &plain, "from before there were hashes", json!({ "contentHash": null, "tags": null }));
    world.there("version", &format!("{deleted}:1"), "of a note that was deleted", json!({}));
    world.there("deletion", &deleted, "", json!({}));
    world.there("search", &id(4), "work", json!({}));
    world
}

const ALL: [&str; 7] = [
    "note groceries", "version groceries before", "note from before there were hashes", "gone 20000000-0000-4000-8000-000000000003", "search work",
    "file a receipt", "file an older receipt",
];

#[test]
fn an_account_from_before_is_moved_whole_and_this_device_is_in_it() {
    let world = full();
    world.device.write(&id(5), "written here");
    let outcome = world.ask().by(&world.device);
    assert_eq!(assert_done(&world.device, &outcome), (0, false));

    let account = world.account();
    let mut expected = set(ALL);
    expected.extend(set(["note written here", "version written here"]));
    assert_eq!(texts_of(&account), expected);
    let note = account.note(&id(1)).unwrap();
    assert_eq!((note.pinned, note.color.as_deref(), note.tags), (true, Some("red"), vec!["home".to_string()]));
    assert_eq!(world.device.text(&id(1)), "groceries");
    assert_eq!(world.device.file_text(&id(51)).as_deref(), Some("a receipt"));
    assert!(opens(&account, &world.password));

    // Another device of it is told to join, and has everything once it has
    let other = world.another();
    assert!(sync_vault(other.conn(), &CryptoService::new(), &other.key, false, &|_| {}, &other.link, std::time::Instant::now()).is_err());
    let joined = joiner(&other, |joiner| crate::sealed_sync::join(joiner, Some(&world.password), &mut |_, _| {}));
    assert!(matches!(joined, JoinResult::Joined { has_other_password: false, .. }), "{joined:?}");
    assert_eq!(other.text(&id(5)), "written here");
}

#[test]
fn an_account_with_nothing_in_it_is_moved_too() {
    let world = OldWorld::new();
    assert_eq!(assert_done(&world.device, &world.ask().by(&world.device)), (0, false));
    assert_eq!(texts_of(&world.account()), set([]));
    world.device.write(&id(1), "the first");
    world.device.sync();
    assert_eq!(texts_of(&world.account()), set(["note the first"]));
}

/// It has to be told what it's asked for: a server that knows sealed sync refuses version 1 otherwise. And
/// no page is to bring a file that this device has, or that it has sent already.
#[test]
fn an_account_from_before_is_read_in_pages_by_requests_that_say_who_asks() {
    let world = full();
    for number in 100..1200 {
        world.there("note", &id(number), &format!("text {number}"), json!({}));
    }
    // Its own sync fails, and then it has nothing of them
    world.server.before(|seen| (seen.is(OLD_PULL) && seen.format.is_none()).then(|| Answer::refused(400)));
    let outcome = world.ask().by(&world.device);
    assert_done(&world.device, &outcome);
    let account = world.account();
    assert_eq!(account.server.vault(&account.on_server, |vault| vault.all().len()), 1105);

    let seen = world.server.seen();
    let pulls: Vec<_> = seen.iter().filter(|seen| seen.is(OLD_PULL) && seen.format.is_some()).collect();
    assert_eq!(pulls.len(), 3);
    assert!(seen.iter().filter(|seen| seen.path.starts_with("/api/v1/sync/attachments")).all(|seen| seen.format.as_deref() == Some("2")));
    let gets_of_files = seen.iter().filter(|seen| seen.is("GET v1/sync/attachments/")).count();
    assert_eq!(gets_of_files, 2);
}

/// What this device couldn't send goes up once it has joined.
#[test]
fn a_device_that_cannot_sync_first_moves_the_account_all_the_same() {
    let world = full();
    world.device.write(&id(5), "written here");
    world.server.before(|seen| seen.is("POST v1/sync/push").then(|| Answer::refused(400)));
    assert_done(&world.device, &world.ask().by(&world.device));
    let mut expected = set(ALL);
    expected.insert("note written here".to_string());
    assert_eq!(texts_of(&world.account()), expected);
}

fn fill(account: &Account) {
    let chain = [token("newest"), token("before")];
    let chain = [chain[0].as_str(), chain[1].as_str()];
    let (file, older) = (account.put_file("a receipt"), account.put_file("an older receipt"));
    let mut note = note_body(&id(1), "groceries", &chain);
    note.attachments = vec![file];
    account.put_note(note);
    let mut version = version_body(&format!("{}:1", id(1)), &id(1), "groceries before", chain[1]);
    version.attachments = vec![older];
    account.put_version(version);
    account.put_deletion(ItemKind::Note, &id(3), &chain);
    account.put_search(search_body(&id(4), "work", LONG_AGO, &chain));
}

#[test]
fn an_account_that_gets_another_key_has_everything_and_nothing_opens_with_the_one_before() {
    let world = NewWorld::new();
    fill(&world.account);
    world.server.store().page_limit = 2;
    world.server.store().list_limit = 2;
    world.device.write(&id(5), "written here");
    assert_eq!(assert_done(&world.device, &world.ask().by(&world.device)), (0, false));

    let moved = world.moved();
    assert_ne!(moved.keys.key_id(), world.account.keys.key_id());
    assert_eq!(texts_of(&moved), set([
        "note groceries", "version groceries before", "gone 20000000-0000-4000-8000-000000000003", "search work", "file a receipt",
        "file an older receipt", "note written here",
    ]));
    let (items, blobs, generation) = world.server.vault(&moved.on_server, |vault| (vault.all(), vault.blobs.clone(), vault.generation));
    assert!(items.iter().all(|item| world.account.open(item).is_none()));
    assert!(blobs.iter().all(|(id, sealed)| world.account.keys.open_blob(id, sealed).is_err()));
    assert_eq!(generation, 3);
    assert!(opens(&moved, &world.password));
    assert_eq!(moved.note(&id(1)).unwrap().hash_chain, [token("newest"), token("before")]);
    // And this device goes on with it
    world.device.edit(&id(5), "and changed");
    world.device.sync();
    assert_eq!(moved.note(&id(5)).unwrap().content, "and changed");
}

#[test]
fn who_is_not_in_the_account_or_is_already_moves_nothing() {
    let (old, new) = (OldWorld::new(), NewWorld::new());
    let nothing_sent = |server: &FakeServer, outcome: &MoveOutcome, reason: MoveStop| {
        assert_eq!(stop_of(outcome), (reason, false));
        assert!(!lines(server).iter().any(|line| line.contains("vault/next")));
    };
    nothing_sent(&new.server, &Ask::upgrade(&new.password).by(&new.device), MoveStop::AlreadyMoved);
    nothing_sent(&old.server, &Ask::replace(&old.password).by(&old.device), MoveStop::Sync(StopReason::NeedsUpgrade));
    let apart = super::super::keys::apart(new.server.another(&new.account.on_server));
    nothing_sent(&new.server, &new.ask().by(&apart), MoveStop::Sync(StopReason::NeedsKey));
    new.server.before(|seen| seen.path.starts_with("/api/v2/").then(|| Answer::refused(404)));
    nothing_sent(&new.server, &new.ask().by(&new.device), MoveStop::Sync(StopReason::OldServer));
    new.server.behave();

    SyncRepository::new(old.device.conn()).clear_all().unwrap();
    nothing_sent(&old.server, &old.ask().by(&old.device), MoveStop::Sync(StopReason::Left));
}

#[test]
fn a_move_waits_for_no_sync_that_runs() {
    let world = OldWorld::new();
    let _running = crate::sealed_sync::lock::alone(world.device.conn()).unwrap();
    assert!(matches!(world.ask().by(&world.device).result, MoveResult::SyncIsRunning));
    assert!(matches!(give_up(&world.device, "any"), GaveUp::SyncIsRunning));
    assert!(!lines(&world.server).iter().any(|line| line.contains("vault/next")));
}
