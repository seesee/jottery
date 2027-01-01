//! A move that ends where nobody expected it. Every moment at which something was stored or asked for, in
//! both kinds: that is some hundred moves in each test, and what these are about, so they may take longer.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use super::either::{Either, PURPOSES};
use super::*;
use crate::sealed_sync::run::{Point, StopReason};
use crate::sealed_sync_tests::keys::{change_password_of, opens};
use crate::sealed_sync_tests::server::Answer;

/// These run side by side
fn in_parts(run: impl Fn(MovePurpose, usize) + Sync) {
    std::thread::scope(|scope| {
        for purpose in PURPOSES {
            for part in 0..PARTS {
                let run = &run;
                scope.spawn(move || run(purpose, part));
            }
        }
    });
}

#[track_caller]
fn assert_same(is: &BTreeSet<String>, was: &BTreeSet<String>, about: &str) {
    let (more, less): (Vec<_>, Vec<_>) = (is.difference(was).collect(), was.difference(is).collect());
    assert!(more.is_empty() && less.is_empty(), "{about}: {more:?} instead of {less:?}");
}

const PARTS: usize = 4;

#[test]
fn a_program_that_is_killed_at_any_moment_comes_to_the_same_end() {
    in_parts(|purpose, part| {
        let mut world = Either::new(purpose);
        let (end, points, _) = world.undisturbed();
        for nth in (part..points).step_by(PARTS) {
            // And of some, once more somewhere in what goes on from there
            for second in [None, Some((nth * 7) % points)].into_iter().take(1 + usize::from(nth % 3 == 0)) {
                let about = format!("{purpose:?}, killed at {nth} of {points}, and then {second:?}");
                world.start();
                assert!(world.killed_at(nth), "{about}");
                if second.is_some_and(|_| !world.is_in(&world.device)) {
                    world.killed_at(second.unwrap());
                }
                assert_same(&world.end(&about), &end, &about);
            }
        }
    });
}

#[test]
fn a_network_that_goes_at_any_moment_leaves_a_move_that_comes_to_the_same_end() {
    in_parts(|purpose, part| {
        let mut world = Either::new(purpose);
        let (end, _, requests) = world.undisturbed();
        for nth in (part..requests).step_by(PARTS) {
            let about = format!("{purpose:?}, cut off after request {nth} of {requests}");
            world.start();
            assert!(world.cut_off_at(nth), "{about}");
            assert_same(&world.end(&about), &end, &about);
        }
    });
}

/// It is given up, and the account is as it was. Or it had gone through, and then that is said, and it's finished.
#[test]
fn a_move_that_ended_at_any_moment_can_be_given_up_or_has_gone_through() {
    let (given_up, committed) = (AtomicUsize::new(0), AtomicUsize::new(0));
    in_parts(|purpose, part| {
        let mut world = Either::new(purpose);
        let (end, points, requests) = world.undisturbed();
        for nth in (part..points + requests).step_by(PARTS) {
            let about = format!("{purpose:?}, ended at {nth} of {points} and {requests}");
            world.start();
            let texts_before = world.texts_of_old();
            assert!(if nth < points { world.killed_at(nth) } else { world.cut_off_at(nth - points) }, "{about}");
            if let Some(move_id) = move_id_of(&world.device) {
                match give_up(&world.device, &move_id) {
                    GaveUp::Done => {
                        given_up.fetch_add(1, Ordering::SeqCst);
                        assert!(!world.is_moved() && world.server.vault(&world.device.account, |vault| vault.moving.is_none()), "{about}");
                        assert_eq!([world.device.count("pending_key"), world.device.count("move_items")], [0, 0], "{about}");
                        assert!(world.texts_of_old().is_superset(&texts_before), "{about}");
                    }
                    GaveUp::Committed => {
                        committed.fetch_add(1, Ordering::SeqCst);
                        assert!(world.is_moved() && move_id_of(&world.device).is_some(), "{about}");
                    }
                    other => panic!("{about}: {other:?}"),
                }
            }
            assert_same(&world.end(&about), &end, &about);
        }
    });
    let seen = (given_up.into_inner(), committed.into_inner());
    assert!(seen.0 > 40 && seen.1 > 4, "{seen:?}");
}

/// The other one has the same account, and the same password. Whichever of the two gets there first, both end
/// in one account with everything.
#[test]
fn a_move_that_ended_at_any_moment_can_be_taken_over_by_another_device() {
    let (taken, too_late) = (AtomicUsize::new(0), AtomicUsize::new(0));
    in_parts(|purpose, part| {
        let mut world = Either::new(purpose);
        let (end, points, _) = world.undisturbed();
        let there = |all: &BTreeSet<String>| all.iter().filter(|text| text.starts_with("there")).cloned().collect::<BTreeSet<_>>();
        for nth in (part..points).step_by(PARTS) {
            let about = format!("{purpose:?}, killed at {nth} of {points}");
            world.start();
            assert!(world.killed_at(nth), "{about}");
            world.server.store().minutes += 16;
            let ask = Ask { take_over: true, ..world.ask.clone() };
            match world.run_on(&world.other, &ask).result {
                MoveResult::Done { join: JoinResult::Joined { .. }, .. } => {
                    taken.fetch_add(1, Ordering::SeqCst);
                }
                MoveResult::Stopped { reason: MoveStop::Sync(StopReason::NeedsKey), .. } => {
                    too_late.fetch_add(1, Ordering::SeqCst);
                    join_by_password(&world.other, &world.password, &about);
                }
                other => panic!("{about}: {other:?}"),
            }
            if !world.is_in(&world.device) {
                match world.run().result {
                    MoveResult::Done { join: JoinResult::Joined { .. }, .. } => {}
                    MoveResult::Stopped { reason: MoveStop::Sync(StopReason::NeedsKey), .. } => join_by_password(&world.device, &world.password, &about),
                    other => panic!("{about}: {other:?}"),
                }
            }
            let all = world.everything(&about);
            assert_same(&there(&all), &there(&end), &about);
            world.other.sync();
            assert_eq!(world.other.all_texts(), world.device.all_texts(), "{about}");
        }
    });
    let seen = (taken.into_inner(), too_late.into_inner());
    assert!(seen.0 > 30 && seen.1 > 30, "{seen:?}");
}

#[track_caller]
fn join_by_password(device: &Device, password: &str, about: &str) {
    let joined = joiner(device, |joiner| crate::sealed_sync::join(joiner, Some(password), &mut |_, _| {}));
    assert!(matches!(joined, JoinResult::Joined { has_other_password: false, .. }), "{about}: {joined:?}");
}

/// Or the vault is locked. Nothing more is stored, and what was known is said.
#[test]
fn a_move_that_the_user_stops_at_any_moment_says_so_and_goes_on_when_they_want() {
    in_parts(|purpose, part| {
        let mut world = Either::new(purpose);
        let (end, points, requests) = world.undisturbed();
        for nth in (part..points + requests).step_by(PARTS) {
            let about = format!("{purpose:?}, stopped at {nth} of {points} and {requests}");
            world.start();
            let cancelled = world.device.link.cancelled.clone();
            if nth < points {
                let mut passed = 0;
                Device::at_points(move |point| {
                    passed += usize::from(point != Point::BeforeReading);
                    if passed == nth + 1 {
                        cancelled.store(true, Ordering::SeqCst);
                    }
                });
            } else {
                let mut answered = points;
                world.server.after(move |_, answer| {
                    if answered == nth {
                        cancelled.store(true, Ordering::SeqCst);
                    }
                    answered += 1;
                    answer
                });
            }
            let (stopped, after_it) = (world.device.link.cancelled.clone(), Arc::new(AtomicUsize::new(0)));
            let asked = after_it.clone();
            world.server.before(move |_| {
                asked.fetch_add(usize::from(stopped.load(Ordering::SeqCst)), Ordering::SeqCst);
                None
            });
            let outcome = world.run();
            // Whatever was going on, the first sync and the joining too. Only what became of a commit is still asked
            assert!(after_it.load(Ordering::SeqCst) <= 1, "{about}: {after_it:?} requests after it was stopped");
            let was_moved = world.is_moved();
            match &outcome.result {
                MoveResult::Done { .. } => assert!(was_moved, "{about}"),
                MoveResult::Stopped { reason: MoveStop::Sync(StopReason::Locked), may_be_done, .. } => {
                    assert!(!was_moved || *may_be_done, "{about}: nobody is told that the account has moved");
                }
                other => panic!("{about}: {other:?}"),
            }
            world.restart();
            assert_same(&world.end(&about), &end, &about);
        }
    });
}

/// Another copy of the program does, or the user with the move still going on.
#[test]
fn a_change_of_this_vaults_password_at_any_moment_is_the_accounts_too_in_the_end() {
    let (at_once, asked) = (AtomicUsize::new(0), AtomicUsize::new(0));
    in_parts(|purpose, part| {
        let mut world = Either::new(purpose);
        let (_, points, _) = world.undisturbed();
        for nth in (part..points).step_by(PARTS) {
            let about = format!("{purpose:?}, changed at {nth} of {points}");
            world.start();
            set_local_password(&world.device, &world.password);
            let (vault, new) = (world.device.vault.clone(), made_up());
            let (mut passed, to) = (0, new.clone());
            Device::at_points(move |point| {
                if point != Point::BeforeReading {
                    passed += 1;
                    if passed == nth + 1 {
                        change_password_of(&mut vault.borrow_mut().app, &to);
                    }
                }
            });
            let mut outcome = world.run();
            world.restart();
            if let MoveResult::Done { join: JoinResult::Joined { .. }, .. } = &outcome.result {
                at_once.fetch_add(1, Ordering::SeqCst);
            } else {
                asked.fetch_add(1, Ordering::SeqCst);
                outcome = world.run_on(&world.device, &Ask { password: new.clone(), ..world.ask.clone() });
            }
            assert!(matches!(outcome.result, MoveResult::Done { join: JoinResult::Joined { .. }, .. }), "{about}: {outcome:?}");
            for _ in 0..2 {
                world.device.act(|vault| crate::ui::operations::envelope::repair_server_key(&mut vault.app, &new).unwrap());
                assert_eq!(world.device.sync().stopped, None, "{about}");
            }
            let account = account_of(&world.server, &world.device);
            assert!(opens(&account, &new) && !opens(&account, &world.password), "{about}: {outcome:?}");
            let sealed = world.device.sealed();
            assert!(!sealed.has_other_password().unwrap() && !sealed.owes_keys().unwrap(), "{about}");
        }
    });
    let seen = (at_once.into_inner(), asked.into_inner());
    assert!(seen.0 > 30 && seen.1 > 0, "{seen:?}");
}

/// As long as the server takes it, the new account has it.
#[test]
fn whatever_another_device_sends_during_a_move_is_in_the_account() {
    let sent = AtomicUsize::new(0);
    in_parts(|purpose, part| {
        let mut world = Either::new(purpose);
        let (end, _, requests) = world.undisturbed();
        for nth in (part..requests).step_by(PARTS) {
            let about = format!("{purpose:?}, sent at request {nth} of {requests}");
            world.start();
            let (arrives, mut asked, was_taken) = (world.arrival(), 0, Arc::new(AtomicUsize::new(0)));
            let (server, taken) = (world.server.clone(), was_taken.clone());
            world.server.before(move |_| {
                asked += 1;
                if asked == nth + 1 && arrives(&server) {
                    taken.fetch_add(1, Ordering::SeqCst);
                }
                None
            });
            let outcome = world.run();
            assert!(matches!(outcome.result, MoveResult::Done { join: JoinResult::Joined { .. }, .. }), "{about}: {outcome:?}");
            let mut expected = end.clone();
            if was_taken.load(Ordering::SeqCst) == 1 {
                sent.fetch_add(1, Ordering::SeqCst);
                expected.extend(["there: note sent meanwhile".to_string(), "here: sent meanwhile".to_string()]);
                let files = |all: &BTreeSet<String>| all.iter().filter(|text| text.contains("files here")).cloned().collect::<Vec<_>>();
                files(&expected).iter().for_each(|text| {
                    expected.remove(text);
                    expected.insert(text.replace("3 notes", "4 notes").replace("2 notes", "3 notes"));
                });
            }
            assert_same(&world.end(&about), &expected, &about);
        }
    });
    assert!(sent.into_inner() > 20);
}

/// Otherwise they are told that nothing was done while the server is still at work on it, and the account moves later.
#[test]
fn a_user_who_stops_while_the_commit_is_on_its_way_hears_what_came_of_it() {
    for purpose in PURPOSES {
        for is_full in [true, false] {
            let mut world = Either::new(purpose);
            world.start();
            let cancelled = world.device.link.cancelled.clone();
            world.server.before(move |seen| {
                seen.is(COMMIT).then(|| cancelled.store(true, Ordering::SeqCst));
                (is_full && seen.is(COMMIT)).then(|| Answer::coded(507, "storage_quota_exceeded"))
            });
            let outcome = world.run();
            let commits = lines(&world.server).iter().filter(|line| *line == COMMIT).count();
            assert_eq!((world.is_moved(), commits), (!is_full, 1), "{purpose:?}");
            let is_heard = if is_full { matches!(outcome.result, MoveResult::OverQuota { .. }) } else { matches!(outcome.result, MoveResult::Done { .. }) };
            assert!(is_heard, "{purpose:?}: {outcome:?}");
        }
    }
}
