//! What can't be moved as it is: what the user is asked, and the copies that keep some of it

use std::cell::Cell;
use std::rc::Rc;

use serde_json::json;

use super::*;
use crate::repository::sealed_move::LeftReason;
use crate::sealed_sync::run::{Point, StopReason};
use crate::sealed_sync_tests::device::{id, note_body, Device};
use crate::sealed_sync_tests::server::{Answer, WireItem};

const BAD: &str = "not-a-uuid";

fn plant(server: &FakeServer, kind: &str, item: Value) {
    server.store().old.as_mut().unwrap().plant(kind, item);
}

#[test]
fn nothing_is_left_behind_before_the_user_has_seen_exactly_that() {
    let damaged = json!({ "content": "nonsense" });
    type Case = (&'static str, &'static str, String, Value, LeftReason, Option<&'static str>, Option<&'static str>);
    let cases: [Case; 9] = [
        ("a note that doesn't open", "note", id(1), damaged.clone(), LeftReason::Unreadable, Some("content"), None),
        ("tags that don't open", "note", id(1), json!({ "tags": ["nonsense"] }), LeftReason::Unreadable, Some("tags"), Some("Text")),
        ("a field of the wrong type", "note", id(1), json!({ "pinned": "yes" }), LeftReason::Unreadable, Some("pinned"), Some("Text")),
        ("a date that isn't one", "note", id(1), json!({ "modifiedAt": "yesterday", "createdAt": "before that" }), LeftReason::BadDate, Some("modifiedAt"), Some("Text")),
        ("a note's id", "note", BAD.to_string(), json!({}), LeftReason::BadId, Some("id"), Some("Text")),
        ("a version", "version", format!("{}:1", id(1)), damaged.clone(), LeftReason::Unreadable, Some("content"), None),
        ("a search", "search", id(1), json!({ "query": "nonsense" }), LeftReason::Unreadable, Some("query"), Some("Text")),
        ("a deletion", "deletion", BAD.to_string(), json!({}), LeftReason::BadId, Some("id"), None),
        ("a deletion's date", "deletion", id(1), json!({ "deletedAt": "yesterday" }), LeftReason::BadDate, Some("deletedAt"), None),
    ];
    for (name, kind, item_id, changes, reason, field, title) in cases {
        let world = OldWorld::new();
        world.there("note", &id(9), "fine", json!({}));
        world.there(kind, &item_id, "Text", changes);
        let left = left_of(world.ask().by(&world.device));
        let item = &left[0];
        assert_eq!((left.len(), item.name.id.as_str(), item.reason, item.field.as_deref()), (1, item_id.as_str(), reason, field), "{name}");
        assert_eq!((item.title.as_deref(), item.is_gone, item.has_earlier), (title, kind == "deletion", false), "{name}");
        assert_eq!(item.note_id.is_some(), kind == "version", "{name}");
        assert!(!lines(&world.server).contains(&COMMIT.to_string()), "{name}");

        let outcome = world.ask().agreeing(&left).by(&world.device);
        assert_eq!(assert_done(&world.device, &outcome).0, 1, "{name}");
        assert!(texts_of(&world.account()).contains("note fine"), "{name}");
    }
}

/// The user agrees to a state, and not to a name.
#[test]
fn what_has_changed_since_the_user_saw_it_is_asked_about_again() {
    let world = OldWorld::new();
    let note = |text: &str| world.item("note", BAD, text, json!({}));
    plant(&world.server, "note", note("first"));
    let first = left_of(world.ask().by(&world.device));
    assert_eq!(first[0].title.as_deref(), Some("first"));
    plant(&world.server, "note", note("second"));
    let second = left_of(world.ask().agreeing(&first).by(&world.device));
    assert_eq!(second[0].title.as_deref(), Some("second"));

    // And when it changes just before the commit
    let (third, more) = (note("third"), world.item("note", "another bad one", "more", json!({})));
    once(&world.server, COMMIT, move |server| {
        plant(server, "note", third);
        plant(server, "note", more);
    });
    let last = left_of(world.ask().agreeing(&second).by(&world.device));
    let titles: Vec<_> = last.iter().map(|item| item.title.as_deref().unwrap()).collect();
    assert_eq!(titles, ["more", "third"]);
    assert_eq!(assert_done(&world.device, &world.ask().agreeing(&last).by(&world.device)).0, 2);
}

/// Otherwise nobody hears of it any more: the account has moved, and the list is gone.
#[test]
fn what_was_left_behind_is_counted_when_the_commit_is_found_again() {
    let world = OldWorld::new();
    world.there("note", &id(1), "", json!({ "content": "nonsense" }));
    let left = left_of(world.ask().by(&world.device));
    let mut is_made = false;
    world.server.after(move |seen, answer| {
        is_made |= seen.is(COMMIT);
        if is_made { Answer::lost() } else { answer }
    });
    assert_eq!(stop_of(&world.ask().agreeing(&left).by(&world.device)), (MoveStop::Sync(StopReason::Offline), true));
    world.server.behave();
    assert_eq!(assert_done(&world.device, &world.ask().by(&world.device)), (1, false));
}

#[test]
fn a_note_that_is_damaged_there_and_good_here_says_so_and_goes_up_afterwards() {
    let world = OldWorld::new();
    world.there("note", &id(1), "groceries", json!({}));
    world.sync(&world.device);
    world.there("note", &id(1), "", json!({ "content": "nonsense", "contentHash": hash_of_old("damaged") }));
    let left = left_of(world.ask().by(&world.device));
    assert!(left[0].is_held_here);
    assert_done(&world.device, &world.ask().agreeing(&left).by(&world.device));
    assert!(texts_of(&world.account()).contains("note groceries"));
}

/// The same of a sealed account, where one kind of item can't be told from another once it's damaged.
#[test]
fn a_note_of_a_sealed_account_that_is_damaged_there_goes_up_from_here() {
    let world = NewWorld::new();
    for number in 1..=2 {
        world.account.put_note(note_body(&id(number), &format!("text {number}"), &[&token("one")]));
    }
    world.device.sync();
    for (number, is_here) in [(1, true), (3, false)] {
        let data = STANDARD.encode([7; 200]);
        let good = world.account.head("note", &id(2)).unwrap();
        world.account.plant(WireItem { id: id(number), rev: token(&format!("{number}")), data, ..good });
        let left = left_of(world.ask().by(&world.device));
        assert_eq!(left.len(), if is_here { 1 } else { 2 });
        let item = left.iter().find(|item| item.name.id == id(number)).unwrap();
        assert_eq!((item.reason, item.is_held_here, &item.title), (LeftReason::Unreadable, is_here, &None), "{item:?}");
    }
    let left = left_of(world.ask().by(&world.device));
    assert_eq!(assert_done(&world.device, &world.ask().agreeing(&left).by(&world.device)).0, 2);
    assert_eq!(texts_of(&world.moved()), set(["note text 1", "note text 2"]));
}

#[test]
fn nobody_is_asked_about_the_history_of_a_note_that_is_deleted_by_then() {
    let world = OldWorld::new();
    world.there("note", &id(1), "groceries", json!({}));
    world.there("version", &format!("{}:1", id(1)), "", json!({ "content": "nonsense" }));
    assert_eq!(left_of(world.ask().by(&world.device)).len(), 1);
    world.there("deletion", &id(1), "", json!({}));
    assert_eq!(assert_done(&world.device, &world.ask().by(&world.device)).0, 0);
}

// ---------------------------------------------------------------- Files

#[test]
fn a_file_that_cannot_be_moved_has_the_name_that_its_note_gives_it() {
    let world = OldWorld::new();
    let names = [world.names(&id(51), "never came"), world.names(&id(52), "a receipt")];
    world.old(|old| old.blobs.insert(id(52), STANDARD.encode("nonsense")));
    world.there("note", &id(1), "groceries", json!({ "attachments": names }));
    // One that the server doesn't have is no loss
    let left = left_of(world.ask().by(&world.device));
    assert_eq!(left.len(), 1);
    let file = &left[0];
    assert_eq!((file.name.kind.as_str(), file.title.as_deref(), file.note_id.as_deref()), ("file", Some("a receipt.txt"), Some(id(1).as_str())));
    assert_eq!((file.reason, file.is_held_here), (LeftReason::Unreadable, false));

    // It's mended in the end, and the other comes too
    world.file(&id(51), "never came");
    world.file(&id(52), "a receipt");
    assert_eq!(assert_done(&world.device, &world.ask().agreeing(&left).by(&world.device)).0, 0);
    assert_eq!(texts_of(&world.account()), set(["note groceries", "file never came", "file a receipt"]));
}

#[test]
fn a_file_that_the_server_finds_too_large_is_left_behind_if_the_user_agrees() {
    let world = OldWorld::new();
    world.there("note", &id(1), "groceries", json!({ "attachments": [world.file(&id(51), "a receipt")] }));
    world.server.store().file_limit = 10;
    let left = left_of(world.ask().by(&world.device));
    assert_eq!((left[0].reason, left[0].size.is_some(), left[0].title.as_deref()), (LeftReason::TooLarge, true, Some("a receipt.txt")));
    assert_eq!(assert_done(&world.device, &world.ask().agreeing(&left).by(&world.device)).0, 1);

    // This device had one, and keeps that
    assert_eq!(world.device.file_text(&id(51)).as_deref(), Some("a receipt"));
}

/// Version 1 deletes a note and keeps its files. Nothing but the server's refusal says that they are there.
#[test]
fn files_that_nothing_names_any_more_are_moved_however_many_there_are() {
    let world = OldWorld::new();
    world.there("note", &id(1), "groceries", json!({}));
    for number in 0..1_200 {
        world.file(&id(1000 + number), &format!("file {number}"));
    }
    assert_eq!(assert_done(&world.device, &world.ask().by(&world.device)).0, 0);
    assert_eq!(texts_of(&world.account()).len(), 1_201);
    let commits = lines(&world.server).iter().filter(|line| *line == COMMIT).count();
    assert!(commits <= 3, "{commits} commits");
}

// ---------------------------------------------------------------- Copies

/// A note under a bad id, with a version and a file of each
fn with_a_bad_note() -> OldWorld {
    let world = OldWorld::new();
    let attachments = [world.file("bad-file", "a receipt"), world.file(&id(52), "a map")];
    let text = "trip ![a receipt](attachment:bad-file)";
    world.there("note", BAD, text, json!({ "attachments": attachments, "pinned": true }));
    world.there("version", &format!("{BAD}:1"), "trip before", json!({ "attachments": [world.names("bad-file", "a receipt")] }));
    world.there("version", &format!("{BAD}:older"), "trip long before", json!({}));
    world
}

fn copying(world: &OldWorld, left: &[LeftItem]) -> Ask {
    Ask { copy_notes: true, ..world.ask().agreeing(left) }
}

#[test]
fn a_note_that_no_account_can_have_is_kept_as_a_copy_with_its_history_and_files() {
    let world = with_a_bad_note();
    let left = left_of(world.ask().by(&world.device));
    let note = left.iter().find(|item| item.name.kind == "note").unwrap();
    assert!(note.can_copy && note.copied_to.is_none());
    assert_eq!(left.len(), 3, "the note and its two versions");

    let outcome = copying(&world, &left).by(&world.device);
    assert_eq!(assert_done(&world.device, &outcome).0, 3);
    let [copy] = outcome.copied_notes.as_slice() else { panic!("{:?}", outcome.copied_notes) };
    let account = world.account();
    let body = account.note(copy).unwrap();
    assert!(body.pinned && body.content.starts_with("trip "));
    assert_eq!(body.attachments.len(), 2);
    for file in &body.attachments {
        let text = world.device.file_text(&file.id);
        assert_eq!(text.map(|text| format!("{text}.txt")), Some(file.filename.clone()));
        assert!(file.id == id(52) || body.content.contains(&format!("attachment:{}", file.id)), "{}", body.content);
    }
    assert_eq!(account.version_texts(), set(["trip before", "trip long before"]));
    // The server asked for the file by its old name too
    assert_eq!(account.blobs(), 3);
}

#[test]
fn a_note_with_a_good_id_and_a_bad_file_is_copied_too() {
    let world = OldWorld::new();
    world.there("note", &id(1), "see [it](attachment:bad)", json!({ "attachments": [world.file("bad", "a receipt")] }));
    let left = left_of(world.ask().by(&world.device));
    assert!(left.iter().any(|item| item.name.kind == "note" && item.can_copy && item.reason == LeftReason::BadId));
    let outcome = copying(&world, &left).by(&world.device);
    assert_done(&world.device, &outcome);
    let note = world.account().note(&outcome.copied_notes[0]).unwrap();
    assert_ne!(note.id, id(1));
    assert_eq!(note.content, format!("see [it](attachment:{})", note.attachments[0].id));
}

/// So that nothing that comes in between makes another, and two devices that copy it make one.
#[test]
fn a_copy_of_the_same_state_has_the_same_id_each_time() {
    let copy_of = |world: &OldWorld| {
        let left = left_of(world.ask().by(&world.device));
        world.server.before(|seen| seen.is(COMMIT).then(|| Answer::coded(403, "sealed_sync_off")));
        let outcome = copying(world, &left).by(&world.device);
        assert!(matches!(outcome.result, MoveResult::SwitchedOff), "{outcome:?}");
        world.server.behave();
        outcome.copied_notes
    };
    let world = with_a_bad_note();
    let first = copy_of(&world);
    assert_eq!(first.len(), 1);
    // Nothing has changed, so there is nothing to make
    assert_eq!(copy_of(&world), Vec::<String>::new());
    assert_eq!(world.device.count("notes"), 1);

    // On another device too, which hears of this one's by no sync
    let other = world.another();
    let record = world.device.sealed().move_record(&world.on_server.user_id).unwrap().unwrap();
    assert!(matches!(give_up(&world.device, &record.move_id), GaveUp::Done));
    let world = OldWorld { device: other, ..world };
    assert_eq!(copy_of(&world), first);
}

/// Before the commit, and with the move ended in between.
#[test]
fn a_copy_follows_its_note_until_the_commit_unless_the_user_has_touched_it() {
    for what in ["left alone", "edited", "deleted for good"] {
        let world = with_a_bad_note();
        let left = left_of(world.ask().by(&world.device));
        world.server.before(|seen| seen.is(COMMIT).then(|| Answer::coded(403, "sealed_sync_off")));
        let [copy] = <[String; 1]>::try_from(copying(&world, &left).by(&world.device).copied_notes).unwrap();
        world.server.behave();
        match what {
            "edited" => world.device.retype(&copy, "mine"),
            "deleted for good" => world.device.purge(&copy),
            _ => {}
        }

        world.there("note", BAD, "trip, later", json!({ "modifiedAt": LATER }));
        world.there("version", &format!("{BAD}:2"), "trip in between", json!({}));
        let left = left_of(copying(&world, &left).by(&world.device));
        let note = left.iter().find(|item| item.name.kind == "note").unwrap();
        assert_eq!(note.copied_to, None, "{what}: that has an earlier state");
        let outcome = copying(&world, &left).by(&world.device);
        assert_done(&world.device, &outcome);

        let account = world.account();
        let texts = texts_of(&account);
        let later = account.note(&outcome.copied_notes[0]).unwrap();
        assert_eq!(later.content, "trip, later", "{what}");
        assert_eq!(later.id == copy, what == "left alone", "{what}");
        assert!(texts.contains("version trip in between"), "{what}: {texts:?}");
        assert_eq!(texts.contains("note mine"), what == "edited", "{what}");
        let notes = texts.iter().filter(|text| text.starts_with("note ")).count();
        assert_eq!(notes, if what == "edited" { 2 } else { 1 }, "{what}: {texts:?}");
    }
}

/// The account was full, so they gave the move up to make room, and wrote in the copy meanwhile. The next move
/// finds it there, and must not take their text for its own.
#[test]
fn a_copy_that_the_user_wrote_in_between_two_moves_is_never_written_over() {
    for what in ["left alone", "edited"] {
        let world = with_a_bad_note();
        let left = left_of(world.ask().by(&world.device));
        world.server.before(|seen| seen.is(COMMIT).then(|| Answer::coded(507, "storage_quota_exceeded")));
        let [copy] = <[String; 1]>::try_from(copying(&world, &left).by(&world.device).copied_notes).unwrap();
        assert!(matches!(give_up(&world.device, &move_id_of(&world.device).unwrap()), GaveUp::Done));
        if what == "edited" {
            world.device.retype(&copy, "mine");
        }

        // Another device changes the note just before the commit
        let later = world.item("note", BAD, "trip, later", json!({ "modifiedAt": LATER }));
        once(&world.server, COMMIT, move |server| server.store().old.as_mut().unwrap().plant("note", later));
        let left = left_of(copying(&world, &left).by(&world.device));
        let outcome = copying(&world, &left).by(&world.device);
        assert_done(&world.device, &outcome);
        world.device.sync();

        let texts = texts_of(&world.account());
        assert!(texts.contains("note trip, later"), "{what}: {texts:?}");
        assert_eq!(texts.contains("note mine"), what == "edited", "{what}: {texts:?}");
        // And one that nobody touched is still known as this device's work
        let notes = texts.iter().filter(|text| text.starts_with("note ")).count();
        assert_eq!(notes, if what == "edited" { 2 } else { 1 }, "{what}: {texts:?}");
    }
}

/// Another device had yet to send it. The copy would name a file that nobody has, as the server clears away what
/// is there under the old note.
#[test]
fn a_file_that_arrives_after_its_note_was_copied_is_in_the_copy() {
    for file in ["bad-file".to_string(), id(52)] {
        for is_in_between in [true, false] {
            let world = OldWorld::new();
            let text = format!("see [it](attachment:{file})");
            world.there("note", BAD, &text, json!({ "attachments": [world.names(&file, "a receipt")] }));
            world.there("version", &format!("{BAD}:1"), "before", json!({ "attachments": [world.names(&file, "a receipt"), world.names(&id(53), "never sent")] }));
            let left = left_of(world.ask().by(&world.device));
            world.server.before(|seen| seen.is(COMMIT).then(|| Answer::coded(403, "sealed_sync_off")));
            if is_in_between {
                copying(&world, &left).by(&world.device);
                world.server.behave();
                world.file(&file, "a receipt");
            } else {
                // While the commit is on its way
                world.file(&file, "a receipt");
                let (id, sent) = (file.clone(), world.old(|old| old.blobs.remove(&file)).unwrap());
                once(&world.server, COMMIT, move |server| {
                    server.store().old.as_mut().unwrap().blobs.insert(id, sent);
                });
            }
            let about = format!("{file}, in between: {is_in_between}");
            let mut outcome = copying(&world, &left).by(&world.device);
            if let MoveResult::NeedsAgreement(left) = &outcome.result {
                outcome = copying(&world, left).by(&world.device);
            }
            assert_done(&world.device, &outcome);
            world.device.sync();
            let account = world.account();
            let [copy] = account.server.vault(&account.on_server, |vault| vault.all()).into_iter().filter(|item| item.kind == "note").collect::<Vec<_>>().try_into().unwrap();
            let copied = account.note(&copy.id).unwrap().attachments.remove(0);
            assert_eq!(world.device.file_text(&copied.id).as_deref(), Some("a receipt"), "{about}");
            assert!(account.server.vault(&account.on_server, |vault| vault.blobs.contains_key(&copied.id)), "{about}");
        }
    }
}

/// A note can have many, and each can be as large as the server takes them.
#[test]
fn the_files_of_a_copy_are_fetched_and_stored_one_by_one() {
    let world = OldWorld::new();
    let files: Vec<Value> = (1..=5).map(|number| world.file(&id(50 + number), &format!("file {number}"))).collect();
    world.there("note", BAD, "trip", json!({ "attachments": files }));
    let left = left_of(world.ask().by(&world.device));
    let log = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let (fetched, stored) = (log.clone(), log.clone());
    world.server.before(move |seen| {
        if seen.path.contains("/attachments/") {
            fetched.lock().unwrap().push("fetched");
        }
        None
    });
    Device::at_points(move |at| if at == Point::BeforeStoring { stored.lock().unwrap().push("stored") });
    assert_done(&world.device, &copying(&world, &left).by(&world.device));
    let log = log.lock().unwrap();
    assert_eq!(log.iter().filter(|what| **what == "fetched").count(), 5);
    assert!(!log.windows(2).any(|two| two == ["fetched", "fetched"]), "{log:?}");
}

/// They stopped it while the files came, and then did without the copies. Nothing names those files, and each sync
/// would look through the whole vault for who does.
#[test]
fn the_files_of_a_copy_that_was_never_made_do_not_stay() {
    let world = OldWorld::new();
    let files: Vec<Value> = (1..=3).map(|number| world.file(&id(50 + number), &format!("file {number}"))).collect();
    world.there("note", BAD, "trip", json!({ "attachments": files }));
    let left = left_of(world.ask().by(&world.device));
    let (vault, cancelled) = (world.device.vault.clone(), world.device.link.cancelled.clone());
    Device::at_points(move |_| {
        let held: i64 = vault.borrow().conn().query_row("SELECT COUNT(*) FROM attachments", [], |row| row.get(0)).unwrap();
        cancelled.store(held == 3, std::sync::atomic::Ordering::SeqCst);
    });
    assert_eq!(stop_of(&copying(&world, &left).by(&world.device)), (MoveStop::Sync(StopReason::Locked), false));
    Device::at_no_points();
    world.device.link.cancelled.store(false, std::sync::atomic::Ordering::SeqCst);
    assert_eq!((world.device.count("attachments"), world.device.count("notes")), (3, 0));
    assert_eq!(assert_done(&world.device, &world.ask().agreeing(&left).by(&world.device)).0, left.len());
    world.device.sync();
    assert_eq!(world.device.count("attachments"), 0);
}

/// One made a copy and gave up, the other made the same one and moved the account.
#[test]
fn a_note_that_two_devices_copied_is_there_once_with_one_history_and_nobody_is_asked() {
    for hash in [json!(hash_of_old("trip")), Value::Null] {
        let world = OldWorld::new();
        world.there("note", BAD, "trip", json!({ "contentHash": hash }));
        world.there("version", &format!("{BAD}:1"), "trip before", json!({ "contentHash": hash }));
        let (first, left) = (world.another(), left_of(world.ask().by(&world.device)));
        assert!(matches!(give_up(&world.device, &move_id_of(&world.device).unwrap()), GaveUp::Done));
        world.server.before(|seen| seen.is(COMMIT).then(|| Answer::coded(403, "sealed_sync_off")));
        let [copy] = <[String; 1]>::try_from(copying(&world, &left).by(&first).copied_notes).unwrap();
        world.server.behave();
        assert!(matches!(give_up(&first, &move_id_of(&first).unwrap()), GaveUp::Done));

        assert_done(&world.device, &copying(&world, &left).by(&world.device));
        world.device.sync();
        let joined = joiner(&first, |joiner| crate::sealed_sync::join(joiner, Some(&world.password), &mut |_, _| {}));
        assert!(matches!(joined, JoinResult::Joined { .. }), "{joined:?}");
        for device in [&first, &world.device] {
            assert_eq!(device.sync().stopped, None);
            assert!(!device.notes().is_in_conflict(&copy).unwrap(), "{hash}");
            assert_eq!(device.history_texts(&copy), set(["trip before"]), "{hash}");
            assert_eq!((device.count("notes"), device.count("note_versions")), (1, 1), "{hash}");
        }
        assert_eq!(texts_of(&world.account()), set(["note trip", "version trip before"]), "{hash}");
    }
}

/// The note isn't made again, or the user would have to delete it after every stop.
#[test]
fn a_copy_that_the_user_has_deleted_for_good_stays_deleted() {
    let world = with_a_bad_note();
    let left = left_of(world.ask().by(&world.device));
    world.server.before(|seen| seen.is(COMMIT).then(|| Answer::coded(403, "sealed_sync_off")));
    let copy = copying(&world, &left).by(&world.device).copied_notes.remove(0);
    world.server.behave();
    world.device.purge(&copy);
    let outcome = copying(&world, &left).by(&world.device);
    assert_done(&world.device, &outcome);
    assert!(world.device.find(&copy).is_none());
    assert!(!texts_of(&world.account()).iter().any(|text| text.starts_with("note trip")));
}

/// Worked out with web's code (`idFor` in `sealedMoveSource.ts`)
#[test]
fn a_file_or_version_that_two_clients_copy_has_one_id() {
    use crate::crypto::sealed::id_from;
    let key = [7; 32];
    assert_eq!(id_from(&key, "file", "bad file"), "cecc5417-3319-4538-9efa-05dde328edce");
    assert_eq!(id_from(&key, "version", "a\nb:1"), "4833d9b1-8aa3-4b05-af60-85b798ba59cd");
}

/// At each moment that the call stores something, until the copy is up to date. The last is between the reading
/// of the copy and its storing
#[test]
fn a_copy_that_the_user_touches_while_it_is_brought_up_to_date_keeps_what_they_did() {
    for what in ["typed in", "binned", "deleted for good"] {
        let mut behind = 0;
        for point in 1.. {
            let world = with_a_bad_note();
            let left = left_of(world.ask().by(&world.device));
            world.server.before(|seen| seen.is(COMMIT).then(|| Answer::coded(403, "sealed_sync_off")));
            let copy = copying(&world, &left).by(&world.device).copied_notes.remove(0);
            world.server.behave();
            world.there("note", BAD, "trip, later", json!({ "modifiedAt": LATER }));
            let left = left_of(world.ask().by(&world.device));

            let (vault, id, mut stored) = (world.device.vault.clone(), copy.clone(), 0);
            // And whether it had been brought up to date by then, so that they typed over that
            let (is_met, was_current) = (Rc::new(Cell::new(false)), Rc::new(Cell::new(false)));
            let (met_here, current_here) = (is_met.clone(), was_current.clone());
            Device::at_points(move |at| {
                stored += usize::from(at == Point::BeforeStoring);
                if stored != point || met_here.replace(true) {
                    return;
                }
                let vault = &mut *vault.borrow_mut();
                current_here.set(vault.note(&id).content == "trip, later");
                match what {
                    "typed in" => vault.change(&id, |note| note.content = "mine".to_string()),
                    "binned" => vault.notes().delete(&id, &vault.key).unwrap(),
                    _ => {
                        vault.notes().delete(&id, &vault.key).unwrap();
                        vault.notes().empty_trash(&vault.key).unwrap();
                    }
                }
            });
            let outcome = copying(&world, &left).by(&world.device);
            Device::at_no_points();
            assert!(is_met.get(), "{what} at {point}");
            assert_done(&world.device, &outcome);
            world.device.sync();
            let account = world.account();
            let texts = texts_of(&account);
            let about = format!("{what} at {point}: {texts:?}");
            assert!(was_current.get() || texts.contains("note trip, later"), "{about}");
            match what {
                "typed in" => assert!(texts.contains("note mine"), "{about}"),
                "binned" => assert!(account.note(&copy).unwrap().deleted, "{about}"),
                _ => assert!(world.device.find(&copy).is_none() && account.note(&copy).is_none(), "{about}"),
            }
            if was_current.get() {
                break;
            }
            behind += 1;
        }
        assert!(behind > 0, "{what}");
    }
}
