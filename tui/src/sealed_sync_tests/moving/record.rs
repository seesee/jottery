//! What is stored of a move, what becomes of that, and whose the move is

use std::collections::BTreeMap;

use rusqlite::params;
use serde_json::json;

use super::either::{Either, PURPOSES};
use super::*;
use crate::crypto::sealed::generate_sync_key;
use crate::repository::sealed::SealedSyncRepository;
use crate::repository::sealed_key::{KeyPurpose, PendingKey};
use crate::repository::sealed_move::FILE;
use crate::sealed_sync::run::StopReason;
use crate::sealed_sync_tests::device::{id, note_body};
use crate::sealed_sync_tests::keys::{change_password_of, opens};
use crate::sealed_sync_tests::server::{Answer, State, WireItem};

/// Begun, with everything sent and the commit refused
fn sent(world: &Either) {
    world.server.before(|seen| seen.is(COMMIT).then(|| Answer::coded(403, "sealed_sync_off")));
    assert!(matches!(world.run().result, MoveResult::SwitchedOff));
    world.server.behave();
    world.server.seen();
}

fn in_copy(world: &Either) -> BTreeMap<(String, String), WireItem> {
    world.server.vault(&world.device.account, |vault| vault.moving.as_ref().unwrap().items.clone())
}

/// Each name that was sent, and how often
fn names_sent(server: &FakeServer) -> BTreeMap<String, usize> {
    let mut names = BTreeMap::new();
    for seen in server.seen() {
        if seen.is(ITEMS) {
            seen.items().into_iter().for_each(|item| *names.entry(format!("{} {}", item.kind, item.id)).or_default() += 1);
        } else if let Some(id) = seen.line().strip_prefix("PUT vault/next/blobs/") {
            *names.entry(format!("file {id}")).or_default() += 1;
        }
    }
    names
}

#[test]
fn nothing_is_sent_that_only_a_key_opens_which_is_stored_nowhere() {
    for purpose in PURPOSES {
        let world = Either::new(purpose);
        if let Some(old) = world.server.store().old.as_mut() {
            let data = old.blobs.values().next().unwrap().clone();
            old.blobs.insert(id(90), data); // Only the server names it, when it's asked to commit
        }
        let (seen, conn_path) = (std::sync::Arc::new(std::sync::Mutex::new(Vec::new())), world.device.vault.borrow().path());
        let noted = seen.clone();
        world.server.before(move |request| {
            let file = request.line().strip_prefix("PUT vault/next/blobs/").map(str::to_string);
            if request.is(ITEMS) || file.is_some() {
                let other = crate::db::Database::open_another(&conn_path, crate::test_support::database_password()).unwrap();
                let count = |what: &str| other.connection().query_row(&format!("SELECT COUNT(*) FROM {what}"), [], |row| row.get::<_, i64>(0)).unwrap();
                let is_named = |kind: &str, id: &str| count(&format!("move_items WHERE kind = '{kind}' AND id = '{id}'")) == 1;
                let named = match &file {
                    Some(id) => is_named(FILE, id),
                    None => request.items().iter().all(|item| is_named(&item.kind, &item.id)),
                };
                noted.lock().unwrap().push((count("pending_key"), named));
            }
            None
        });
        assert!(matches!(world.run().result, MoveResult::Done { .. }));
        let seen = seen.lock().unwrap();
        assert!(seen.len() > 2 && seen.iter().all(|seen| *seen == (1, true)), "{purpose:?}: {seen:?}");
    }
}

#[test]
fn what_the_new_copy_has_is_sent_once_however_often_the_move_goes_on() {
    for purpose in PURPOSES {
        let world = Either::new(purpose);
        world.server.before(|seen| seen.is(COMMIT).then(|| Answer::coded(403, "sealed_sync_off")));
        for _ in 0..3 {
            assert!(matches!(world.run().result, MoveResult::SwitchedOff));
        }
        world.server.behave();
        world.run();
        let names = names_sent(&world.server);
        assert!(names.len() > 5 && names.values().all(|times| *times == 1), "{purpose:?}: {names:?}");
    }
}

/// Whatever is wrong with it, the move comes to the same end.
#[test]
fn a_record_that_does_not_fit_what_the_server_has_costs_time_and_nothing_else() {
    type Case = (&'static str, bool, fn(&Either));
    let cases: [Case; 9] = [
        ("there is none", true, |world| {
            world.device.conn().execute_batch("DELETE FROM move_items; DELETE FROM pending_key;").unwrap();
        }),
        ("it's of another move", true, |world| {
            world.device.conn().execute("UPDATE pending_key SET move_id = 'another'", []).unwrap();
        }),
        ("it's of another generation", true, |world| {
            world.device.conn().execute("UPDATE pending_key SET generation = generation + 5", []).unwrap();
        }),
        ("its key doesn't open", true, |world| {
            world.device.conn().execute("UPDATE pending_key SET sync_key = ?1", params![encrypted("nonsense", &[3; 32])]).unwrap();
        }),
        ("it lacks some", false, |world| {
            world.device.conn().execute("DELETE FROM move_items WHERE kind <> 'note'", []).unwrap();
        }),
        ("something is only named", false, |world| {
            world.device.conn().execute("UPDATE move_items SET state = 'named', rev = NULL", []).unwrap();
        }),
        ("the server lost an item", false, |world| {
            let name = ("note".to_string(), id(1));
            world.server.vault(&world.device.account, |vault| vault.moving.as_mut().unwrap().items.remove(&name)).unwrap();
        }),
        ("the server has another state of it", false, |world| {
            let name = ("note".to_string(), id(1));
            world.server.vault(&world.device.account, |vault| {
                let item = vault.moving.as_mut().unwrap().items.get_mut(&name).unwrap();
                item.rev = item.rev.chars().rev().collect();
            });
        }),
        ("the server lost a file", false, |world| {
            world.server.vault(&world.device.account, |vault| vault.moving.as_mut().unwrap().blobs.pop_first()).unwrap();
        }),
    ];
    for purpose in PURPOSES {
        let mut world = Either::new(purpose);
        let (end, ..) = world.undisturbed();
        for (name, begins_again, spoil) in cases {
            let about = format!("{purpose:?}: {name}");
            world.start();
            sent(&world);
            let before = in_copy(&world);
            spoil(&world);
            assert_eq!(world.end(&about), end, "{about}");
            let starts = lines(&world.server).iter().filter(|line| *line == "DELETE vault/next").count();
            assert_eq!(starts > 0, begins_again, "{about}");
            assert!(!before.is_empty());
        }
    }
}

#[test]
fn a_page_counts_as_read_only_once_the_copy_has_all_of_it() {
    let world = NewWorld::new();
    let chain = [token("one")];
    for number in 1..=9 {
        world.account.put_note(note_body(&id(number), &format!("text {number}"), &[&chain[0]]));
    }
    world.device.sync();
    world.server.store().page_limit = 3;
    let first = std::sync::Arc::new(std::sync::Mutex::new(None));
    let (kept, mut has_begun) = (first.clone(), false);
    world.server.after(move |seen, answer| {
        has_begun |= seen.line() == "POST vault/next";
        let mut kept = kept.lock().unwrap();
        if has_begun && seen.is("POST sync/pull") && kept.is_none() {
            *kept = answer.value()["nextCursor"].as_str().map(str::to_string);
        }
        answer
    });
    let mut pushes = 0;
    world.server.before(move |seen| {
        pushes += usize::from(seen.is(ITEMS));
        (seen.is(ITEMS) && pushes > 1).then(|| Answer::coded(403, "sealed_sync_off"))
    });
    assert!(matches!(world.ask().by(&world.device).result, MoveResult::SwitchedOff));
    let record = world.device.sealed().move_record(&world.device.account.user_id).unwrap().unwrap();
    assert_eq!(Some(record.cursor), first.lock().unwrap().take(), "the second page isn't there yet");
    world.server.behave();
    world.server.seen();
    assert_done(&world.device, &world.ask().by(&world.device));
    let names = names_sent(&world.server);
    assert_eq!(names.len(), 6, "{names:?}");
    assert_eq!(world.server.vault(&world.moved().on_server, |vault| vault.all().len()), 9);
}

/// The server would say so too, but it isn't to be relied on for it.
#[test]
fn what_was_only_named_is_sent_before_the_commit_and_not_after_it() {
    for purpose in PURPOSES {
        let world = Either::new(purpose);
        sent(&world);
        world.device.conn().execute("UPDATE move_items SET state = 'named', rev = NULL WHERE kind = 'note'", []).unwrap();
        world.server.vault(&world.device.account, |vault| vault.moving.as_mut().unwrap().items.retain(|(kind, _), _| kind != "note"));
        assert!(matches!(world.run().result, MoveResult::Done { .. }), "{purpose:?}");
        let lines = lines(&world.server);
        let commits = lines.iter().filter(|line| *line == COMMIT).count();
        assert_eq!((commits, lines.iter().any(|line| line == ITEMS)), (1, true), "{purpose:?}: {lines:?}");
    }
}

// ---------------------------------------------------------------- Whose it is

#[test]
fn a_move_that_another_device_has_taken_is_left_to_it() {
    for purpose in PURPOSES {
        let mut world = Either::new(purpose);
        let (end, ..) = world.undisturbed();
        world.start();
        sent(&world);
        world.server.store().minutes += 5;
        // Not for a quarter of an hour
        let other = Ask { take_over: true, ..world.ask.clone() };
        let MoveResult::InProgress(mover) = world.run_on(&world.other, &other).result else { panic!("{purpose:?}") };
        assert!(mover.device.is_some());
        world.server.store().minutes += 16;
        let without = world.run_on(&world.other, &world.ask);
        assert!(matches!(without.result, MoveResult::InProgress(_)), "{purpose:?}: nobody asked for it: {without:?}");

        world.server.before(|seen| seen.is(COMMIT).then(|| Answer::coded(403, "sealed_sync_off")));
        assert!(matches!(world.run_on(&world.other, &other).result, MoveResult::SwitchedOff));
        world.server.behave();
        assert!(matches!(world.run().result, MoveResult::TakenOver(_)), "{purpose:?}");
        assert_eq!([world.device.count("pending_key"), world.device.count("move_items")], [0, 0]);
        // It isn't taken back for that
        assert!(matches!(world.run().result, MoveResult::InProgress(_)), "{purpose:?}");

        // The other one gives it up, so this one begins afresh
        assert!(matches!(give_up(&world.other, &move_id_of(&world.other).unwrap()), GaveUp::Done));
        assert_eq!(world.end("after that"), end);
    }
}

/// The server has thrown away what was sent, and its name with it.
#[test]
fn a_move_that_the_server_has_forgotten_begins_afresh() {
    for purpose in PURPOSES {
        let mut world = Either::new(purpose);
        let (end, ..) = world.undisturbed();
        world.start();
        sent(&world);
        let key = world.device.sealed().move_record(&world.device.account.user_id).unwrap().unwrap().key_id;
        world.server.vault(&world.device.account, |vault| vault.moving = None);
        assert_eq!(world.end("after a week"), end);
        assert_ne!(world.device.sealed().device().unwrap().unwrap().key_id, key, "a key belongs to one copy");
    }
}

/// Also in the middle
#[test]
fn a_move_of_an_account_that_is_emptied_is_over() {
    for is_in_the_middle in [false, true] {
        for purpose in PURPOSES {
            let world = Either::new(purpose);
            sent(&world);
            let account = world.device.account.clone();
            let empty = move |server: &FakeServer| {
                server.vault(&account, |vault| vault.empty(0));
                server.store().old = None;
            };
            if is_in_the_middle { once(&world.server, COMMIT, empty) } else { empty(&world.server) }
            let outcome = world.run();
            let reasons = [StopReason::ServerEmpty, StopReason::NewAccount].map(MoveStop::Sync);
            assert!(reasons.contains(&stop_of(&outcome).0), "{purpose:?}: {outcome:?}");
            assert_eq!([world.device.count("pending_key"), world.device.count("move_items")], [0, 0], "{purpose:?}");
            assert!(world.device.all_texts().contains("groceries"));
        }
    }
}

/// A server that was put back may yet come to itself, and one of another version can be updated.
#[test]
fn the_key_is_kept_as_long_as_the_server_says_nothing_for_good() {
    type Case = (&'static str, fn(&Either));
    let cases: [Case; 2] = [
        ("put back", |world| world.server.vault(&world.device.account, |vault| (vault.generation, vault.state) = (1, State::Ready))),
        ("from before version 2", |world| world.server.before(|seen| {
            (seen.path.starts_with("/api/v2/") || seen.path.ends_with("status")).then(|| {
                if seen.path.ends_with("status") { Answer::json(json!({ "deviceId": "x" })) } else { Answer::refused(404) }
            })
        })),
    ];
    for (name, change) in cases {
        let world = Either::new(MovePurpose::ReplaceKey);
        sent(&world);
        let before = world.server.vault(&world.device.account, |vault| vault.clone());
        change(&world);
        assert!(matches!(world.run().result, MoveResult::Stopped { .. }), "{name}");
        assert_eq!(world.device.count("pending_key"), 1, "{name}");
        world.server.behave();
        world.server.vault(&world.device.account, |vault| *vault = before);
        world.end(name);
    }
}

#[test]
fn leaving_the_account_ends_the_move_and_stores_nothing_more_of_it() {
    for purpose in PURPOSES {
        let world = Either::new(purpose);
        world.device.once_answered(&world.server, ITEMS, |vault| {
            SyncRepository::new(vault.app.db.as_ref().unwrap().connection()).clear_all(&vault.app.key.unwrap()).unwrap();
        });
        assert_eq!(stop_of(&world.run()), (MoveStop::Sync(StopReason::Left), false), "{purpose:?}");
        Device::at_no_points();
        assert_eq!([world.device.count("pending_key"), world.device.count("move_items")], [0, 0], "{purpose:?}");
        assert!(!world.is_moved());
    }
}

/// Another version of the app knows what to do with it, and would read the rest differently.
#[test]
fn an_account_with_a_kind_that_is_not_known_is_moved_by_a_newer_app() {
    let world = NewWorld::new();
    world.account.put_note(note_body(&id(1), "groceries", &[&token("one")]));
    world.device.sync();
    let head = world.account.head("note", &id(1)).unwrap();
    world.account.plant(WireItem { kind: "sketch".to_string(), id: id(2), ..head });
    assert!(matches!(world.ask().by(&world.device).result, MoveResult::UpdateApp));
    assert!(world.server.vault(&world.account.on_server, |vault| vault.moving.is_none() && vault.generation == 2));
    assert_eq!(world.device.count("pending_key"), 0);
}

// ---------------------------------------------------------------- After the commit

/// Of a request that was thought lost: it gets there after the vault was read, and before the move begins.
#[test]
fn a_commit_that_gets_there_late_is_not_thrown_away() {
    for purpose in PURPOSES {
        for is_given_up in [false, true] {
            let mut world = Either::new(purpose);
            let (end, ..) = world.undisturbed();
            world.start();
            // The server has it, and the client hears that it can't be had
            let request = std::sync::Arc::new(std::sync::Mutex::new(None));
            let kept = request.clone();
            world.server.before(move |seen| {
                let mut kept = kept.lock().unwrap();
                if seen.is(COMMIT) && kept.is_none() {
                    *kept = Some(seen.clone());
                }
                kept.is_some().then(Answer::lost)
            });
            let outcome = world.run();
            assert_eq!(stop_of(&outcome), (MoveStop::Sync(StopReason::Offline), true), "{purpose:?}");
            let late = request.lock().unwrap().take().unwrap();
            once(&world.server, if is_given_up { "DELETE vault/next" } else { "POST vault/next" }, move |server| server.send(&late));
            if is_given_up {
                let move_id = move_id_of(&world.device).unwrap();
                assert!(matches!(give_up(&world.device, &move_id), GaveUp::Committed), "{purpose:?}");
                assert_eq!(world.device.count("pending_key"), 1);
            }
            assert_eq!(world.end("late"), end, "{purpose:?}");
        }
    }
}

/// Point 45: as long as nothing says what came of a commit, nobody is told that nothing did. Only the
/// account as it was before says so.
#[test]
fn a_later_call_that_cannot_reach_the_server_still_says_that_it_may_be_done() {
    for purpose in PURPOSES {
        let mut world = Either::new(purpose);
        let (end, ..) = world.undisturbed();
        world.start();
        world.server.before(|seen| seen.is(ITEMS).then(Answer::lost));
        world.run();
        world.server.before(|_| Some(Answer::lost()));
        assert_eq!(stop_of(&world.run()), (MoveStop::Sync(StopReason::Offline), false), "{purpose:?}, before any commit");

        world.server.before(|seen| seen.is(COMMIT).then(Answer::lost));
        assert!(!stop_of(&world.run()).1, "{purpose:?}, the account was read after it");
        let mut is_down = false;
        world.server.before(move |seen| {
            is_down |= seen.is(COMMIT);
            is_down.then(Answer::lost)
        });
        for call in ["the one that sent it", "a later one", "one more"] {
            assert_eq!(stop_of(&world.run()), (MoveStop::Sync(StopReason::Offline), true), "{purpose:?}, {call}");
        }
        world.server.before(|seen| seen.is("POST vault/next").then(Answer::lost));
        assert_eq!(stop_of(&world.run()), (MoveStop::Sync(StopReason::Offline), false), "{purpose:?}, the account is as it was");
        world.server.behave();
        assert_eq!(world.end("after all"), end, "{purpose:?}");
    }
}

/// Giving up is for the move that was seen, and not for the next one.
#[test]
fn an_earlier_move_that_is_given_up_leaves_the_one_of_now() {
    let mut world = Either::new(MovePurpose::ReplaceKey);
    let (end, ..) = world.undisturbed();
    world.start();
    sent(&world);
    let first = move_id_of(&world.device).unwrap();
    assert!(matches!(give_up(&world.device, &first), GaveUp::Done));
    sent(&world);
    assert!(matches!(give_up(&world.device, &first), GaveUp::Done));
    assert!(move_id_of(&world.device).is_some_and(|now| now != first));
    assert!(!in_copy(&world).is_empty());
    world.server.before(|_| Some(Answer::lost()));
    let now = move_id_of(&world.device).unwrap();
    assert!(matches!(give_up(&world.device, &now), GaveUp::Stopped { reason: MoveStop::Sync(StopReason::Offline), .. }));
    assert_eq!(world.device.count("pending_key"), 1, "it may have gone through for all that is known");
    world.server.behave();
    assert_eq!(world.end("after all"), end);
}

/// The server answered a commit, and the program ended before it had joined.
#[test]
fn an_account_that_has_moved_without_this_device_is_joined_by_the_key_that_it_kept() {
    for purpose in PURPOSES {
        let mut world = Either::new(purpose);
        world.undisturbed();
        let committed = |world: &mut Either| {
            world.start();
            let mut is_over = false;
            world.server.after(move |seen, answer| {
                is_over |= seen.is(COMMIT);
                if is_over { Answer::lost() } else { answer }
            });
            assert!(stop_of(&world.run()).1);
            world.server.behave();
            assert!(world.is_moved());
            world.server.seen();
        };
        committed(&mut world);
        let MoveResult::Done { may_hold_old_copies, .. } = world.run().result else { panic!("{purpose:?}") };
        assert!(!may_hold_old_copies);
        assert_eq!(lines(&world.server).iter().filter(|line| *line == COMMIT).count(), usize::from(purpose == MovePurpose::ReplaceKey), "{purpose:?}");

        // The server has to be asked to finish deleting, and the user hears if it can't be
        if purpose == MovePurpose::ReplaceKey {
            committed(&mut world);
            world.server.before(|seen| seen.is(COMMIT).then(|| Answer::refused(500)));
            let outcome = world.run();
            assert!(matches!(outcome.result, MoveResult::Done { may_hold_old_copies: true, join: JoinResult::Joined { .. }, .. }), "{outcome:?}");
        }

        // The key that is stored here is damaged, and the password opens the account's
        committed(&mut world);
        world.device.conn().execute("UPDATE pending_key SET sync_key = ?1", params![encrypted("nonsense", &[3; 32])]).unwrap();
        world.end("with a damaged key");

        // And this vault's password is changed in between, or another device's that has joined already
        committed(&mut world);
        set_local_password(&world.device, &world.password);
        let new = made_up();
        world.device.act(|vault| change_password_of(&mut vault.app, &new));
        let outcome = world.run_on(&world.device, &Ask { password: new.clone(), ..world.ask.clone() });
        assert!(matches!(outcome.result, MoveResult::Done { join: JoinResult::Joined { has_other_password: false, .. }, .. }), "{outcome:?}");
        world.device.sync();
        assert!(opens(&account_of(&world.server, &world.device), &new), "{purpose:?}");
    }
}

/// Another copy of the program left the account, and has begun anew.
#[test]
fn nothing_is_stored_for_a_move_that_has_been_replaced_by_another() {
    let world = NewWorld::new();
    for number in 1..=3 {
        world.account.put_note(note_body(&id(number), &format!("text {number}"), &[&token("one")]));
    }
    world.device.sync();
    world.device.once_answered(&world.server, ITEMS, |vault| {
        let conn = vault.app.db.as_ref().unwrap().connection();
        conn.execute("UPDATE pending_key SET key_id = 'another'", []).unwrap();
        conn.execute("DELETE FROM move_items", []).unwrap();
    });
    let outcome = world.ask().by(&world.device);
    Device::at_no_points();
    assert_eq!(stop_of(&outcome), (MoveStop::Sync(StopReason::Left), false));
    assert_eq!(world.device.count("move_items"), 0);
    assert_eq!(world.device.count("pending_key WHERE key_id = 'another'"), 1);
}

/// On a disk that knows no locks two copies of the program can move it at once. What the other has sent under its
/// key would be in the account, and open for nobody.
#[test]
fn a_key_that_another_copy_of_the_program_has_stored_for_the_move_is_used_and_not_replaced() {
    for purpose in PURPOSES {
        let mut world = Either::new(purpose);
        world.start();
        let (server, on_server, others) = (world.server.clone(), world.device.account.clone(), generate_sync_key());
        let key = others.clone();
        world.device.once_answered(&world.server, "GET vault/next", move |vault| {
            let (move_id, generation) = server.vault(&on_server, |vault| vault.moving.as_ref().map(|moving| (moving.id.clone(), moving.generation))).unwrap();
            let purpose = if purpose == MovePurpose::Upgrade { KeyPurpose::Upgrade } else { KeyPurpose::Replace };
            let pending = PendingKey { user_id: on_server.user_id.clone(), purpose, sync_key: key, generation, move_id: Some(move_id) };
            let conn = vault.app.db.as_ref().unwrap().connection();
            assert!(SealedSyncRepository::new(conn).save_pending_key(&pending, &vault.app.key.unwrap()).unwrap());
        });
        let outcome = world.run();
        assert!(matches!(outcome.result, MoveResult::Done { join: JoinResult::Joined { .. }, .. }), "{purpose:?}: {outcome:?}");
        assert_eq!(world.device.sealed().sync_key(&world.device.key).unwrap(), Some(others), "{purpose:?}");
    }
}
