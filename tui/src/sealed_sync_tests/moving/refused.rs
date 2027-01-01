//! A server that refuses what a move sends, or can't be had

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use serde_json::json;

use super::either::{Either, PURPOSES};
use super::*;
use crate::repository::sealed_move::LeftReason;
use crate::sealed_sync::run::StopReason;
use crate::sealed_sync_tests::device::{id, note_body};
use crate::sealed_sync_tests::server::Answer;

#[test]
fn a_server_that_lets_nobody_go_on_says_why() {
    type Case = (&'static str, fn() -> Answer, fn(&MoveResult) -> bool);
    let cases: [Case; 6] = [
        ("switched off", || Answer::coded(403, "sealed_sync_off"), |result| matches!(result, MoveResult::SwitchedOff)),
        ("no room", || Answer::coded(507, "storage_quota_exceeded"), |result| matches!(result, MoveResult::OverQuota { .. })),
        ("this device isn't let in", || Answer::refused(401), |result| matches!(result, MoveResult::Stopped { reason: MoveStop::Sync(StopReason::Revoked), .. })),
        ("nor its user", || Answer::coded(403, "account_disabled"), |result| {
            matches!(result, MoveResult::Stopped { reason: MoveStop::Sync(StopReason::Disabled | StopReason::UnreadableReply), .. })
        }),
        ("somewhere else", || Answer::refused(302), |result| matches!(result, MoveResult::Stopped { reason: MoveStop::Sync(StopReason::Redirected), .. })),
        ("nonsense", || Answer::bytes(200, b"<html>".to_vec()), |result| {
            matches!(result, MoveResult::Stopped { reason: MoveStop::Sync(StopReason::UnreadableReply), may_be_done: false, .. })
        }),
    ];
    for purpose in PURPOSES {
        let mut world = Either::new(purpose);
        let (end, ..) = world.undisturbed();
        for (name, answer, is_right) in cases {
            // Each answer at one of them, and one answer at each
            let places = ["POST vault/next", ITEMS, "GET vault/next", COMMIT];
            for line in if name == "no room" { &places[..] } else { &places[1..2] } {
                let line = *line;
                let about = format!("{purpose:?}, {name} at {line}");
                world.start();
                let mut is_out = false;
                world.server.before(move |seen| {
                    // Nobody gets in by another door either
                    is_out |= seen.line() == line && answer().status == 401;
                    (is_out || seen.line() == line).then(answer)
                });
                let outcome = world.run();
                assert!(is_right(&outcome.result), "{about}: {outcome:?}");
                assert!(!world.is_moved(), "{about}");
                world.restart();
                assert_eq!(world.end(&about), end, "{about}");
            }
        }
    }
}

#[test]
fn an_account_without_room_goes_on_once_there_is_some() {
    for purpose in PURPOSES {
        let mut world = Either::new(purpose);
        let (end, ..) = world.undisturbed();
        world.start();
        world.server.store().copy_quota = 2000;
        let MoveResult::OverQuota { copy_bytes } = world.run().result else { panic!("{purpose:?}") };
        assert!(copy_bytes <= 2000);
        world.server.store().copy_quota = usize::MAX;
        assert_eq!(world.end("with room"), end);
    }
}

/// The oldest of what it knows of its past goes, and no more of that than has to.
#[test]
fn a_note_that_is_too_large_loses_its_oldest_past_before_it_is_left_behind() {
    for most in [Some(37), Some(0), None] {
        let world = NewWorld::new();
        let chain: Vec<String> = (0..50).map(|number| token(&format!("{number}"))).collect();
        world.account.put_note(note_body(&id(1), "groceries", &chain.iter().map(String::as_str).collect::<Vec<_>>()));
        world.device.sync();
        let bad = id(1);
        world.server.store().is_too_large = Box::new(move |item| item.id == bad && most.is_none_or(|most| item.ancestors.len() > most));
        world.server.seen();
        let outcome = world.ask().by(&world.device);
        if most.is_none() {
            let left = left_of(outcome);
            assert_eq!((left[0].reason, left[0].size.is_some(), left[0].title.as_deref()), (LeftReason::TooLarge, true, Some("groceries")));
            assert!(!left[0].is_held_here, "the one here is as large");
            continue;
        }
        assert_eq!(assert_done(&world.device, &outcome), (0, false));
        let moved = world.moved();
        let (sent, body) = (moved.head("note", &id(1)).unwrap().ancestors, moved.note(&id(1)).unwrap());
        assert_eq!(body.hash_chain, chain);
        assert_eq!(sent, moved.put_note(body).ancestors[..most.unwrap()]);
        assert!(lines(&world.server).iter().filter(|line| *line == ITEMS).count() < 15);
    }
}

#[test]
fn one_item_that_the_server_refuses_is_found_among_many() {
    let world = OldWorld::new();
    for number in 1..=40 {
        world.there("note", &id(number), &format!("text {number}"), json!({}));
    }
    world.server.store().is_bad = Box::new(|item| item.id == id(17));
    let left = left_of(world.ask().by(&world.device));
    assert_eq!((left.len(), left[0].name.id.as_str(), left[0].reason), (1, id(17).as_str(), LeftReason::Refused));
    assert!(lines(&world.server).iter().filter(|line| *line == ITEMS).count() < 15);
}

#[test]
fn a_server_that_refuses_everything_says_nothing_of_what_it_was_sent() {
    for purpose in PURPOSES {
        let world = Either::new(purpose);
        world.server.store().is_bad = Box::new(|_| true);
        world.server.before(|seen| seen.is("PUT vault/next/blobs").then(|| Answer::refused(400)));
        assert_eq!(stop_of(&world.run()), (MoveStop::Sync(StopReason::UnreadableReply), false), "{purpose:?}");
    }
}

#[test]
fn a_commit_that_is_refused_for_good_ends_the_move() {
    for (status, code, has_left, reason) in [
        (413, "", true, MoveStop::TooMuchLeft), (413, "", false, MoveStop::Sync(StopReason::UnreadableReply)),
        (409, "copy_incomplete", false, MoveStop::CopyIncomplete), (409, "copy_changed", false, MoveStop::KeepsChanging),
        (409, "key_changed", false, MoveStop::KeepsChanging),
    ] {
        let world = OldWorld::new();
        world.there("note", &id(1), "groceries", json!({}));
        if has_left {
            world.there("note", &id(2), "", json!({ "content": "nonsense" }));
        }
        let count = Arc::new(AtomicUsize::new(0));
        let commits = count.clone();
        world.server.before(move |seen| seen.is(COMMIT).then(|| {
            commits.fetch_add(1, Ordering::SeqCst);
            if code.is_empty() { Answer::refused(status) } else { Answer::coded(status, code) }
        }));
        let mut outcome = world.ask().by(&world.device);
        if let MoveResult::NeedsAgreement(left) = &outcome.result {
            outcome = world.ask().agreeing(left).by(&world.device);
        }
        assert_eq!(stop_of(&outcome), (reason, false), "{status} {code}");
        assert_eq!(count.load(Ordering::SeqCst), if code.is_empty() { 1 } else { 10 }, "{status} {code}");
        assert!(move_id_of(&world.device).is_some(), "it can go on later");
    }
}

// ---------------------------------------------------------------- A server that can't be had

#[test]
fn a_server_that_is_away_for_a_while_is_asked_again() {
    type Case = (&'static str, fn() -> Answer, u64);
    let cases: [Case; 4] = [
        ("offline", Answer::lost, 60), ("a fault", || Answer::refused(500), 60),
        ("busy", || Answer { retry_after: Some(7), ..Answer::refused(429) }, 7), ("down", || Answer { retry_after: Some(90), ..Answer::refused(503) }, 90),
    ];
    for purpose in PURPOSES {
        let mut world = Either::new(purpose);
        let (end, ..) = world.undisturbed();
        for (name, answer, seconds) in cases {
            let about = format!("{purpose:?}, {name}");
            world.start();
            // After the sync that comes first, each request fails twice
            let mut fails = (false, 0);
            world.server.before(move |seen| {
                fails.0 |= seen.line() == "POST vault/next";
                fails.1 += 1;
                (fails.0 && fails.1 % 3 != 0).then(answer)
            });
            let (pace, mut events) = (Clockwork::default(), Vec::new());
            let mut outcome = world.ask.at(&world.device, &pace, &mut |event| events.push(event));
            if let MoveResult::NeedsAgreement(left) = &outcome.result {
                outcome = world.ask.clone().agreeing(left).at(&world.device, &pace, &mut |event| events.push(event));
            }
            assert!(matches!(outcome.result, MoveResult::Done { .. }), "{about}: {outcome:?}");
            let waits = pace.waits.borrow().clone();
            assert!(waits.len() > 15 && waits.iter().all(|time| *time == Duration::from_secs(seconds)), "{about}: {waits:?}");
            let waiting = events.iter().filter(|event| matches!(event, MoveEvent::Waiting(_))).count();
            let resumed = events.iter().filter(|event| **event == MoveEvent::Resumed).count();
            assert_eq!((waiting, resumed), (waits.len(), waits.len()), "{about}");
            world.restart();
            assert_eq!(world.end(&about), end, "{about}");
        }
    }
}

#[test]
fn a_server_that_stays_away_ends_the_move_after_ten_tries() {
    let mut world = Either::new(MovePurpose::ReplaceKey);
    let (end, ..) = world.undisturbed();
    for (line, may_be_done) in [(ITEMS, false), (COMMIT, true)] {
        world.start();
        let mut is_away = false;
        world.server.before(move |seen| {
            is_away |= seen.is(line);
            is_away.then(Answer::lost)
        });
        let pace = Clockwork::default();
        let outcome = world.ask.at(&world.device, &pace, &mut |_| {});
        assert_eq!(stop_of(&outcome), (MoveStop::Sync(StopReason::Offline), may_be_done), "{line}");
        assert_eq!(pace.waits.borrow().len(), 9, "{line}");
        world.restart();
        assert_eq!(world.end(line), end, "{line}");
    }
}

/// The server takes a move for abandoned that it hears nothing of for a quarter of an hour.
#[test]
fn a_server_hears_every_ten_minutes_that_the_move_goes_on() {
    // Files that the server hasn't got: each is asked for, and there's nothing to send
    let world = OldWorld::new();
    let files: Vec<Value> = (1..=30).map(|number| json!({ "id": id(100 + number), "filename": encrypted("photo.jpg", &world.key), "mimeType": "image/jpeg", "size": 1 })).collect();
    world.there("note", &id(1), "groceries", json!({ "attachments": files }));
    // Each time that it's asked, four minutes have gone by
    let pace = Clockwork { step: Duration::from_secs(240).into(), ..Default::default() };
    let outcome = world.ask().at(&world.device, &pace, &mut |_| {});
    assert_done(&world.device, &outcome);
    let (mut since, mut longest) = (0, 0);
    for line in lines(&world.server).iter().skip_while(|line| *line != "POST vault/next").take_while(|line| *line != COMMIT) {
        since = if line.contains("vault/next") { 0 } else { since + 1 };
        longest = longest.max(since);
    }
    assert!(longest <= 3, "{longest} requests without a word");
}

#[test]
fn the_user_is_told_how_far_it_is_four_times_a_second_at_most() {
    let world = NewWorld::new();
    let chain = [token("one")];
    for number in 1..=30 {
        world.account.put_note(note_body(&id(number), &format!("text {number}"), &[&chain[0]]));
    }
    world.device.sync();
    world.server.store().page_limit = 1;
    let told = |step: u64| {
        let (pace, mut told) = (Clockwork { step: Duration::from_millis(step).into(), ..Default::default() }, Vec::new());
        world.server.before(|seen| seen.is(COMMIT).then(|| Answer::coded(403, "sealed_sync_off")));
        world.ask().at(&world.device, &pace, &mut |event| if let MoveEvent::Progress(progress) = event { told.push(progress) });
        world.server.behave();
        give_up(&world.device, &move_id_of(&world.device).unwrap());
        told
    };
    let (slow, fast) = (told(250), told(1));
    assert!(slow.len() > 30 && fast.len() < 5, "{} and {}", slow.len(), fast.len());
    let last = slow.last().unwrap();
    assert_eq!((last.read, last.of, last.sent), (30, Some(30), 30));
    assert!(slow.windows(2).all(|two| two[0].read <= two[1].read));
}
