//! What is in an account after a move, and how it gets there

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Barrier};
use std::time::{Duration, Instant};

use serde_json::json;

use super::*;
use crate::repository::sealed::ItemKind;
use crate::sealed_sync::run::StopReason;
use crate::sealed_sync_tests::device::{id, note_body, search_body, version_body};
use crate::sealed_sync_tests::keys::opens;
use crate::sealed_sync_tests::server::{Answer, TestAccount};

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

    SyncRepository::new(old.device.conn()).clear_all(&old.device.key).unwrap();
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

/// Two devices of an account that has nothing yet, each in a thread of its own, on the server of these tests
/// or a real one: `acceptance` calls it with both. They fill it as programs of today do, move it at the same
/// moment, and give it another key later, which ends half-way at first.
pub fn by_two_devices(devices: [TestAccount; 2]) {
    let (key, password, chosen) = (*generate_sync_key(), made_up(), made_up());
    let (together, moved) = (Arc::new(Barrier::new(2)), Arc::new(Barrier::new(2)));
    let threads: Vec<_> = devices.into_iter().enumerate().map(|(place, on_server)| {
        let (together, moved, password, chosen) = (together.clone(), moved.clone(), password.clone(), chosen.clone());
        std::thread::spawn(move || {
            let device = OldWorld::device_of(&on_server, key, &password);
            let sync_as_ever = || sync_vault(device.conn(), &CryptoService::new(), &device.key, false, &|_| {}, &device.link, std::time::Instant::now());
            let give_key = || device.act(|vault| crate::ui::operations::envelope::repair_server_key(&mut vault.app, &password)).unwrap();
            let join_it = |password: &str| joiner(&device, |joiner| crate::sealed_sync::join(joiner, Some(password), &mut |_, _| {}));
            if place == 1 {
                together.wait();
            }
            for number in 1..=30 {
                device.write(&id(number + 100 * place as u32), &format!("text {number} of {place}"));
            }
            device.attach(&id(1 + 100 * place as u32), "a receipt");
            device.edit(&id(2 + 100 * place as u32), &format!("edited by {place}"));
            device.save_search(&format!("Search {place}"));
            sync_as_ever().unwrap();
            give_key();
            device.purge(&id(3 + 100 * place as u32));
            sync_as_ever().unwrap();
            if place == 0 {
                together.wait();
            }
            together.wait();

            // Both at once: one moves it, and the other is told who does
            device.write(&id(90 + place as u32), &format!("unsent at {place}"));
            together.wait();
            let outcome = Ask::upgrade(&password).by(&device);
            moved.wait();
            let has_moved = match outcome.result {
                MoveResult::Done { .. } => {
                    assert_eq!(assert_done(&device, &outcome), (0, false));
                    true
                }
                MoveResult::InProgress(_) | MoveResult::Stopped { reason: MoveStop::Sync(StopReason::NeedsKey), .. } => {
                    assert!(sync_as_ever().is_err(), "version 1 is over");
                    assert!(matches!(join_it(&password), JoinResult::Joined { has_other_password: false, .. }));
                    false
                }
                other => panic!("{other:?}"),
            };
            for _ in 0..3 {
                together.wait();
                device.sync();
            }
            let everything = || {
                let files = device.files().list_ids().unwrap();
                device.all_texts().into_iter().chain(files.iter().map(|id| format!("file {id}: {}", device.file_text(id).unwrap()))).collect::<BTreeSet<_>>()
            };
            let in_old_key = everything();

            // The other one gives it a new key and a password of its own
            if !has_moved {
                let ask = Ask { new_password: Some(chosen.clone()), ..Ask::replace(&password) };
                let (link, vault, mut passed) = (device.link.cancelled.clone(), device.vault.clone(), 0);
                Device::at_points(move |_| {
                    let sent = "SELECT COUNT(*) FROM move_items WHERE state = 'taken'";
                    passed += vault.borrow().app.db.as_ref().unwrap().connection().query_row(sent, [], |row| row.get::<_, i64>(0)).unwrap();
                    link.store(passed > 0, Ordering::SeqCst);
                });
                assert_eq!(stop_of(&ask.by(&device)), (MoveStop::Sync(StopReason::Locked), false));
                Device::at_no_points();
                device.link.cancelled.store(false, Ordering::SeqCst);
                assert!(device.count("move_items WHERE state = 'taken'") > 0);
                assert_eq!(assert_done(&device, &ask.by(&device)), (0, true));
            }
            moved.wait();
            if has_moved {
                assert_eq!(device.try_sync().stopped.map(|stop| stop.reason), Some(StopReason::NeedsKey));
                assert!(matches!(join_it(&password), JoinResult::WrongPassword { .. }));
                assert!(matches!(join_it(&chosen), JoinResult::Joined { has_other_password: true, .. }));
            }
            for _ in 0..2 {
                together.wait();
                let outcome = device.sync();
                assert!(outcome.unverified.is_empty() && outcome.held_back.is_empty() && outcome.lost_by_server.is_empty());
            }
            assert_eq!(everything(), in_old_key);
            (has_moved, in_old_key, device.search_names())
        })
    }).collect();
    let [(one, its_texts, its_searches), (two, texts, searches)]: [_; 2] = threads.into_iter().map(|thread| thread.join().unwrap()).collect::<Vec<_>>().try_into().unwrap();
    assert!(one != two, "one of them moved it");
    assert_eq!((&its_texts, its_searches), (&texts, searches));
    for text in ["text 1 of 0", "text 30 of 1", "text 2 of 0", "edited by 0", "edited by 1", "unsent at 0", "unsent at 1", "a receipt"] {
        assert!(texts.iter().any(|known| known.contains(text)), "{text} isn't among {texts:?}");
    }
    assert!(!texts.contains("text 3 of 0") && !texts.contains("text 3 of 1"));
}

/// Both kinds of move, one after the other, at a real server: that has memory of its own. Says how long it takes, how
/// much memory this program has at most, and how long a save in another connection waits for its turn.
pub fn measured(on_server: &TestAccount, notes: u32, files: u32) {
    let password = made_up();
    let device = OldWorld::device_of(on_server, *generate_sync_key(), &password);
    device.conn().execute_batch("BEGIN").unwrap();
    for number in 1..=notes {
        // Not with the interface, which reads the whole list each time
        let mut note = crate::models::Note { id: id(number), ..crate::models::Note::new(format!("text {number} {}", "word ".repeat(400))) };
        if number <= files {
            let data: Vec<u8> = (0..200_000_u32).map(|at| (at.wrapping_mul(number) >> 7) as u8).collect();
            let file_id = id(100_000 + number);
            device.files().store(&file_id, "large.bin", "application/octet-stream", data.len() as i64, &data, &device.key).unwrap();
            let file = crate::change_tests::vault::Vault::attachment(&file_id, "large.bin");
            note.attachments = vec![crate::models::Attachment { size: data.len() as i64, mime_type: "application/octet-stream".to_string(), ..file }];
        }
        device.notes().create_as_given(&note, &device.key).unwrap();
    }
    device.conn().execute_batch("UPDATE notes SET needs_sync = 1; COMMIT").unwrap();
    let begun = Instant::now();
    sync_vault(device.conn(), &CryptoService::new(), &device.key, false, &|_| {}, &device.link, Instant::now()).unwrap();
    device.act(|vault| crate::ui::operations::envelope::repair_server_key(&mut vault.app, &password)).unwrap();
    eprintln!("MEASURED filled in {:?}", begun.elapsed());

    for ask in [Ask::upgrade(&password), Ask::replace(&password)] {
        let (path, is_over, before) = (device.vault.borrow().path(), Arc::new(AtomicBool::new(false)), memory());
        let over = is_over.clone();
        let watching = std::thread::spawn(move || {
            let saving = crate::db::Database::open_another(&path, crate::test_support::database_password()).unwrap();
            let (mut longest, mut most, mut saves) = (Duration::ZERO, 0, 0);
            while !over.load(Ordering::SeqCst) {
                let begun = Instant::now();
                // Such as the app writes at any time, and nothing that is sent
                saving.connection().execute_batch("BEGIN IMMEDIATE; UPDATE settings SET language = language; COMMIT").unwrap();
                longest = longest.max(begun.elapsed());
                saves += 1;
                if saves % 20 == 0 {
                    most = most.max(memory());
                }
                std::thread::park_timeout(Duration::from_millis(10));
            }
            (longest, most, saves)
        });
        let (begun, mut joining_since) = (Instant::now(), None);
        let outcome = ask.at(&device, &Clockwork::default(), &mut |event| {
            if matches!(event, MoveEvent::Joining { .. }) {
                joining_since.get_or_insert_with(Instant::now);
            }
        });
        let (took, joining) = (begun.elapsed(), joining_since.map(|since: Instant| since.elapsed()));
        is_over.store(true, Ordering::SeqCst);
        let (longest, most, saves) = watching.join().unwrap();
        eprintln!("MEASURED {:?}: {took:?}, {joining:?} of it joining; {before} KiB before and {most} at most; the longest of {saves} saves {longest:?}", ask.purpose);
        assert_eq!(assert_done(&device, &outcome), (0, false));
        assert_eq!(device.count("notes"), i64::from(notes));
    }
}

/// What this program has now, in KiB
fn memory() -> u64 {
    let pid = std::process::id().to_string();
    let said = crate::child::command("ps").args(["-o", "rss=", "-p", &pid]).output().unwrap();
    String::from_utf8(said.stdout).unwrap().trim().parse().unwrap()
}
