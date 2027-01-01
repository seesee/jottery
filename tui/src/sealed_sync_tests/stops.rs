//! A sync of the busiest vault, ended at each point where it can end, and one with somebody at
//! work at each of them.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::atomic::Ordering;

use super::busy::{assert_in_step, busy, state_of, state_there, unsent_texts, Busy};
use super::busy::{BINNED, BOTH_CHANGED, CHANGED, CHANGED_THERE, DELETED_THERE, EDITED_AND_DELETED, FRESH, IN_CONFLICT, UNKNOWN_FILES};
use super::device::{attach, bin, id, save, Device};
use super::server::Answer;
use crate::change_tests::vault::{Choice, Vault};
use crate::export::ImportStrategy;
use crate::sealed_sync::run::{Point, StopReason};
use crate::ui::operations::notes;

/// How often a sync passes a point like these
fn count_points(busy: &mut Busy, which: fn(Point) -> bool) -> usize {
    busy.again();
    let count = Rc::new(Cell::new(0));
    let counted = count.clone();
    Device::at_points(move |point| counted.set(counted.get() + which(point) as usize));
    busy.device.sync();
    Device::at_no_points();
    count.get()
}

/// Do something the nth time that a sync passes a point like these.
fn at(which: fn(Point) -> bool, nth: usize, act: impl FnOnce() + 'static) {
    let (mut passed, mut act) = (0, Some(act));
    Device::at_points(move |point| {
        if which(point) {
            if passed == nth {
                act.take().unwrap()();
            }
            passed += 1;
        }
    });
}

/// A test for each of three parts of the points, so that they run beside each other
fn part(of: usize, part: usize) -> impl Iterator<Item = usize> {
    (0..of).filter(move |index| index % 3 == part)
}

fn end_state(busy: &Busy) -> (Vec<String>, Vec<String>) {
    Device::at_no_points();
    busy.account.server.behave();
    busy.device.link.cancelled.store(false, Ordering::SeqCst);
    for _ in 0..3 {
        busy.device.sync();
    }
    (state_of(&busy.device), state_there(&busy.account))
}

fn assert_same(about: &str, found: &(Vec<String>, Vec<String>), expected: &(Vec<String>, Vec<String>)) {
    for (found, expected) in [(&found.0, &expected.0), (&found.1, &expected.1)] {
        let more: Vec<_> = found.iter().filter(|line| !expected.contains(line)).collect();
        let less: Vec<_> = expected.iter().filter(|line| !found.contains(line)).collect();
        assert!(more.is_empty() && less.is_empty() && found.len() == expected.len(), "{about}\nfound {more:#?}\nexpected {less:#?}");
    }
}

/// Changes with what other connections than the app's store, such as the sync's
fn stored_by_others(vault: &Vault) -> i64 {
    vault.conn().query_row("PRAGMA data_version", [], |row| row.get(0)).unwrap()
}

fn anywhere(_: Point) -> bool {
    true
}

fn ends_at_each_point(which_part: usize) {
    let mut busy = busy();
    let points = count_points(&mut busy, anywhere);
    let expected = end_state(&busy);
    assert!(points > 60, "{points}");
    for nth in part(points, which_part) {
        busy.again();
        // Once, and again somewhere in the sync after it
        for (time, nth) in [nth, (nth * 7) % points].into_iter().enumerate() {
            let (cancelled, vault) = (busy.device.link.cancelled.clone(), busy.device.vault.clone());
            let then = Rc::new(Cell::new(None));
            let at_the_stop = then.clone();
            at(anywhere, nth, move || {
                cancelled.store(true, Ordering::SeqCst);
                at_the_stop.set(Some(stored_by_others(&vault.borrow())));
            });
            let stopped = busy.device.try_sync().stopped;
            // As if the program had been killed there
            if nth + 5 < points && then.get().is_some() {
                assert_eq!(Some(stored_by_others(&busy.device.vault.borrow())), then.get(), "stored after the stop at {nth}");
            }
            // The last few come when everything is done
            if time == 0 && nth + 5 < points {
                assert_eq!(stopped.map(|stop| stop.reason), Some(StopReason::Locked), "at {nth}");
            }
            busy.device.link.cancelled.store(false, Ordering::SeqCst);
        }
        assert_same(&format!("ended at {nth}"), &end_state(&busy), &expected);
    }
}

#[test]
fn a_sync_that_ends_at_any_point_is_made_up_for_1() {
    ends_at_each_point(0);
}

#[test]
fn a_sync_that_ends_at_any_point_is_made_up_for_2() {
    ends_at_each_point(1);
}

#[test]
fn a_sync_that_ends_at_any_point_is_made_up_for_3() {
    ends_at_each_point(2);
}

/// From the nth request on nothing comes back. The nth may or may not have arrived.
fn goes_offline_at_each_request(arrives: bool) {
    let mut busy = busy();
    busy.device.sync();
    let requests = busy.account.server.seen().len();
    let expected = end_state(&busy);
    assert!(requests > 8, "{requests}");
    for nth in 0..requests {
        busy.again();
        let mut seen = 0;
        busy.account.server.before(move |_| {
            seen += 1;
            (seen > nth + arrives as usize).then(Answer::lost)
        });
        let mut answered = 0;
        busy.account.server.after(move |_, answer| {
            answered += 1;
            if answered > nth { Answer::lost() } else { answer }
        });
        assert!(busy.device.try_sync().stopped.is_some());
        assert_same(&format!("offline at {nth}, arrives {arrives}"), &end_state(&busy), &expected);
    }
}

#[test]
fn a_connection_that_ends_before_any_request_is_made_up_for() {
    goes_offline_at_each_request(false);
}

#[test]
fn a_connection_that_ends_after_any_request_is_made_up_for() {
    goes_offline_at_each_request(true);
}

// ---------------------------------------------------------------- Somebody at work

const TYPED: &str = "Typed meanwhile";

type Act = (&'static str, u32, fn(&mut Vault, &str));

/// Every act that changes a note, on notes in different states
const ACTS: &[Act] = &[
    ("types", FRESH, |vault, id| save(vault, id, TYPED)),
    ("types", CHANGED, |vault, id| save(vault, id, TYPED)),
    ("types", BOTH_CHANGED, |vault, id| save(vault, id, TYPED)),
    ("types", CHANGED_THERE, |vault, id| save(vault, id, TYPED)),
    ("types", DELETED_THERE, |vault, id| save(vault, id, TYPED)),
    ("types", EDITED_AND_DELETED, |vault, id| save(vault, id, TYPED)),
    ("types", UNKNOWN_FILES, |vault, id| save(vault, id, TYPED)),
    ("types", IN_CONFLICT, |vault, id| save(vault, id, TYPED)),
    ("pins", CHANGED, |vault, id| vault.press(id, 'p')),
    ("pins", CHANGED_THERE, |vault, id| vault.press(id, 'p')),
    ("bins", CHANGED, bin),
    ("bins", CHANGED_THERE, bin),
    ("bins", BOTH_CHANGED, bin),
    ("restores", BINNED, |vault, id| vault.press(id, 'r')),
    ("attaches a file to", CHANGED, |vault, id| attach(vault, id, "file")),
    ("attaches a file to", CHANGED_THERE, |vault, id| attach(vault, id, "file")),
    ("empties the bin of", BINNED, |vault, _| notes::empty_trash(&mut vault.app).unwrap()),
    ("deletes for good", CHANGED, purge),
    ("deletes for good", CHANGED_THERE, purge),
    ("deletes for good", FRESH, purge),
    ("deletes for good", BOTH_CHANGED, purge),
    ("imports over", CHANGED, import),
    ("imports over", CHANGED_THERE, import),
    ("imports over", IN_CONFLICT, import),
    ("keeps mine of", IN_CONFLICT, |vault, id| vault.settle(id, Choice::Mine)),
    ("keeps the server's of", IN_CONFLICT, |vault, id| vault.settle(id, Choice::Servers)),
    ("keeps both of", IN_CONFLICT, |vault, id| vault.settle(id, Choice::Both)),
];

pub fn purge(vault: &mut Vault, id: &str) {
    bin(vault, id);
    notes::empty_trash(&mut vault.app).unwrap();
}

fn import(vault: &mut Vault, id: &str) {
    vault.import(Vault::in_file(id, serde_json::json!({ "content": TYPED })), ImportStrategy::Replace);
}

fn somebody_is_at_work(which_part: usize) {
    let mut busy = busy();
    let points = count_points(&mut busy, anywhere);
    let mut other = busy.account.device();
    let nothing = other.keep();
    for (index, (what, number, act)) in ACTS.iter().enumerate().filter(|(index, _)| index % 4 == which_part) {
        // Each act at every third point, and all of them together at every one
        for nth in (index % 3..points).step_by(3) {
            busy.again();
            let note = id(*number);
            let about = format!("{what} {number} at {nth}");
            let before = unsent_texts(&busy.device);
            let (vault, acted) = (busy.device.vault.clone(), Rc::new(Cell::new(false)));
            let (done, of_act) = (acted.clone(), note.clone());
            at(anywhere, nth, move || {
                let mut vault = vault.borrow_mut();
                notes::load_notes(&mut vault.app).unwrap();
                // A deletion or an answer may have come before this
                let row = vault.notes().get(&of_act, &vault.key).unwrap();
                let is_in_conflict = vault.notes().held(&of_act, &vault.key).unwrap().is_in_conflict;
                let is_possible = match *what {
                    "restores" | "empties the bin of" => row.is_some_and(|note| note.deleted),
                    "keeps mine of" | "keeps the server's of" | "keeps both of" => is_in_conflict,
                    "imports over" => row.is_some_and(|note| !note.deleted),
                    _ => row.is_some_and(|note| !note.deleted),
                };
                if is_possible {
                    act(&mut vault, &of_act);
                    done.set(true);
                }
            });
            let outcome = busy.device.sync();
            assert!(outcome.lost_by_server.is_empty(), "{about}");
            let _ = end_state(&busy);
            assert_in_step(&busy.account, &busy.device, &about);
            if !acted.get() {
                continue;
            }
            let all = busy.device.all_texts();
            if ["types", "imports over"].contains(what) {
                assert_eq!(busy.device.text(&note), TYPED, "{about}");
            }
            for (its_id, text) in before {
                let is_the_user_s_doing = match *what {
                    "pins" | "bins" => false,
                    // The bin had another note in it
                    "deletes for good" | "empties the bin of" => its_id == note || its_id == id(BINNED),
                    _ => its_id == note,
                };
                assert!(is_the_user_s_doing || all.contains(&text), "{about}: {text:?} is lost");
            }
            match *what {
                "bins" if busy.device.conflict(&note).is_none() => assert!(busy.device.note(&note).deleted, "{about}"),
                "restores" => assert!(!busy.device.note(&note).deleted, "{about}"),
                "keeps mine of" => assert_eq!(busy.account.note(&note).unwrap().content, "Mine, long since", "{about}"),
                "keeps the server's of" => assert_eq!(busy.device.text(&note), "Theirs, long since", "{about}"),
                "keeps both of" => assert!(all.contains("Mine, long since") && all.contains("Theirs, long since"), "{about}"),
                _ => {}
            }
            // And whoever comes new to the account gets the same
            other.put_back(&nothing);
            other.sync();
            for note in busy.device.notes().list(true, &busy.device.key).unwrap() {
                if busy.device.conflict(&note.id).is_none() && !note.deleted_elsewhere {
                    assert_eq!(other.text(&note.id), note.content, "{about}");
                }
            }
        }
    }
}

#[test]
fn somebody_at_work_during_a_sync_loses_nothing_1() {
    somebody_is_at_work(0);
}

#[test]
fn somebody_at_work_during_a_sync_loses_nothing_2() {
    somebody_is_at_work(1);
}

#[test]
fn somebody_at_work_during_a_sync_loses_nothing_3() {
    somebody_is_at_work(2);
}

#[test]
fn somebody_at_work_during_a_sync_loses_nothing_4() {
    somebody_is_at_work(3);
}

/// A device that has left, or joined another account, gets nothing more of the one before.
#[test]
fn whoever_leaves_at_any_point_gets_nothing_more() {
    let mut busy = busy();
    let points = count_points(&mut busy, anywhere);
    for joins in [false, true] {
        for nth in (joins as usize..points).step_by(2) {
            busy.again();
            let (vault, left) = (busy.device.vault.clone(), Rc::new(Cell::new(0)));
            let changes = left.clone();
            at(anywhere, nth, move || {
                let vault = vault.borrow();
                crate::repository::sealed::SealedSyncRepository::new(vault.conn()).leave().unwrap();
                if joins {
                    vault.join(1);
                }
                changes.set(stored_by_others(&vault));
            });
            let outcome = busy.device.try_sync();
            assert_eq!(stored_by_others(&busy.device.vault.borrow()), left.get(), "something was stored after point {nth}, joins {joins}");
            if nth + 5 < points {
                assert_eq!(outcome.stopped.map(|stop| stop.reason), Some(StopReason::Left), "at {nth}");
            }
        }
    }
}
