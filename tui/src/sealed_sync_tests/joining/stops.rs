//! A joining of the vault with one of each, ended or typed into at every point where something can come
//! in between.

use std::cell::{Cell, RefCell};
use std::collections::BTreeSet;
use std::rc::Rc;
use std::sync::atomic::Ordering;

use chrono::Utc;
use serde_json::{json, Value};

use super::items::{one_of_each, EXPECTED};
use super::vault::{assert_joined, join, old, old_device, try_to_join, Old};
use crate::change_tests::vault::{token, Vault};
use crate::repository::sealed::ItemKind;
use crate::sealed_sync::run::{Point, StopReason};
use crate::sealed_sync::{replace_with_own, JoinResult};
use crate::sealed_sync_tests::device::{id, note_body, save, Account, Device, Kept, LONG_AGO};
use crate::sealed_sync_tests::server::{self, Answer, WireItem};
use crate::sealed_sync_tests::stops::purge;

/// Every text that the vault held before, here or as the other side of a conflict
const HELD: [&str; 13] = [
    "text 1", "text 2", "text 3", "text 4", "text 5", "text 6", "text 7", "text 8", "text 11", "text 13", "text 15", "text 16", "refused 7",
];

struct Again {
    old: Old,
    kept: (Kept, server::Vault),
}

impl Again {
    fn new() -> Self {
        let old = one_of_each();
        old.account.server.store().page_limit = 4;
        let kept = (old.device.keep(), old.account.server.vault(&old.account.on_server, |vault| vault.clone()));
        Self { old, kept }
    }

    /// Everything as it was, here and there
    fn start(&mut self) -> &Old {
        self.old.device.put_back(&self.kept.0);
        self.old.account.server.behave();
        self.old.account.server.vault(&self.old.account.on_server, |vault| *vault = self.kept.1.clone());
        self.old.account.server.seen();
        &self.old
    }

    fn points(&mut self) -> usize {
        let old = self.start();
        let count = Rc::new(Cell::new(0));
        let counted = count.clone();
        Device::at_points(move |_| counted.set(counted.get() + 1));
        join(&old.account, &old.device);
        Device::at_no_points();
        assert!(count.get() > 40, "{}", count.get());
        count.get()
    }
}

/// Do something once, the nth time that anything can come in between
fn at(nth: usize, act: impl FnOnce(Point) + 'static) {
    let (mut passed, mut act) = (0, Some(act));
    Device::at_points(move |point| {
        if passed == nth {
            act.take().unwrap()(point);
        }
        passed += 1;
    });
}

/// Changes with what other connections than the app's store
fn stored_by_others(vault: &Vault) -> i64 {
    vault.conn().query_row("PRAGMA data_version", [], |row| row.get(0)).unwrap()
}

/// Text 2 may be replaced by what was built on it
fn assert_nothing_is_lost(old: &Old, about: &str) {
    let texts = old.device.all_texts();
    let lost: Vec<_> = HELD.iter().filter(|text| **text != "text 2" && !texts.contains(**text)).collect();
    assert!(lost.is_empty(), "{about}: {lost:?} of {texts:?}");
}

/// The next sync, which knows no password, or if the key wasn't stored yet, joining again
fn go_on(old: &Old) {
    Device::at_no_points();
    old.account.server.behave();
    old.device.link.cancelled.store(false, Ordering::SeqCst);
    if old.device.sealed().is_joined().unwrap() {
        old.device.sync();
        assert_joined(&old.device);
    } else {
        join(&old.account, &old.device);
    }
}

fn ends_at_each_point(part: usize) {
    let mut again = Again::new();
    let points = again.points();
    for nth in (part..points).step_by(3) {
        let old = again.start();
        // Once, and again somewhere in what goes on from there
        for nth in [nth, (nth * 7) % points] {
            let (cancelled, vault) = (old.device.link.cancelled.clone(), old.device.vault.clone());
            let then = Rc::new(Cell::new(None));
            let at_the_stop = then.clone();
            at(nth, move |_| {
                cancelled.store(true, Ordering::SeqCst);
                at_the_stop.set(Some(stored_by_others(&vault.borrow())));
            });
            if old.device.sealed().is_joined().unwrap() {
                old.device.try_sync();
            } else {
                try_to_join(&old.account, &old.device);
            }
            if then.get().is_some() {
                assert_eq!(Some(stored_by_others(&old.device.vault.borrow())), then.get(), "stored after the stop at {nth}");
            }
            old.device.link.cancelled.store(false, Ordering::SeqCst);
            assert_nothing_is_lost(old, &format!("ended at {nth}"));
        }
        go_on(old);
        assert_eq!(old.ending(), EXPECTED, "ended at {nth}");
    }
}

#[test]
fn a_joining_that_ends_at_any_point_goes_on_by_itself_1() {
    ends_at_each_point(0);
}

#[test]
fn a_joining_that_ends_at_any_point_goes_on_by_itself_2() {
    ends_at_each_point(1);
}

#[test]
fn a_joining_that_ends_at_any_point_goes_on_by_itself_3() {
    ends_at_each_point(2);
}

/// From the nth request on nothing comes back. The nth may or may not have arrived.
#[test]
fn a_connection_that_ends_at_any_request_is_made_up_for() {
    let mut again = Again::new();
    let old = again.start();
    join(&old.account, &old.device);
    let requests = old.account.server.seen().len();
    assert!(requests > 5, "{requests}");
    for (nth, arrives) in (0..requests).flat_map(|nth| [(nth, false), (nth, true)]) {
        let old = again.start();
        let (mut seen, mut answered) = (0, 0);
        old.account.server.before(move |_| {
            seen += 1;
            (seen > nth + arrives as usize).then(Answer::lost)
        });
        old.account.server.after(move |_, answer| {
            answered += 1;
            if answered > nth { Answer::lost() } else { answer }
        });
        try_to_join(&old.account, &old.device);
        assert_nothing_is_lost(old, &format!("offline at {nth}"));
        go_on(old);
        assert_eq!(old.ending(), EXPECTED, "offline at {nth}, arrives {arrives}");
    }
}

/// It's an edit like any other, whatever the joining has come to.
#[test]
fn somebody_typing_at_any_point_loses_nothing() {
    const TYPED: [u32; 7] = [1, 2, 3, 4, 6, 7, 11];
    let mut again = Again::new();
    for nth in 0..again.points() {
        let old = again.start();
        let vault = old.device.vault.clone();
        at(nth, move |_| {
            let mut vault = vault.borrow_mut();
            crate::ui::operations::notes::load_notes(&mut vault.app).unwrap();
            TYPED.iter().for_each(|number| save(&mut vault, &id(*number), &format!("typed {number}")));
        });
        join(&old.account, &old.device);
        go_on(old);
        for number in TYPED {
            assert_eq!(old.device.text(&id(number)), format!("typed {number}"), "at {nth}");
            if old.device.conflict(&id(number)).is_none() {
                assert_eq!(old.account.note(&id(number)).unwrap().content, format!("typed {number}"), "at {nth}");
            } else {
                assert!([2, 6].contains(&number), "{number} waits in a conflict at {nth}");
            }
        }
        // Each of those that version 1 hadn't sent is in the history of its note, or was typed over there
        let texts = old.device.all_texts();
        for text in ["text 5", "text 8", "text 13", "text 15", "text 16", "refused 6", "refused 7"] {
            assert!(texts.contains(text), "{text} is lost at {nth}");
        }
    }
}

/// Binned, deleted for good, restored and settled while it goes on
#[test]
fn whatever_the_user_does_at_any_point_is_done_everywhere() {
    use crate::change_tests::vault::Choice;
    use crate::ui::operations::notes;
    let (mut again, settled) = (Again::new(), Rc::new(Cell::new(false)));
    for nth in 0..again.points() {
        let old = again.start();
        let (vault, was_settled) = (old.device.vault.clone(), settled.clone());
        at(nth, move |_| {
            let mut vault = vault.borrow_mut();
            notes::load_notes(&mut vault.app).unwrap();
            vault.press(&id(13), 'r');
            // With everything else that is in the bin
            purge(&mut vault, &id(1));
            crate::sealed_sync_tests::device::bin(&mut vault, &id(3));
            if vault.notes().held(&id(7), &vault.key).unwrap().is_in_conflict {
                vault.settle(&id(7), Choice::Mine);
                was_settled.set(true);
            }
        });
        join(&old.account, &old.device);
        go_on(old);
        old.device.sync();
        assert!(old.account.is_gone("note", &id(1)), "at {nth}: {:#?}", old.ending());
        assert!(old.device.find(&id(1)).is_none(), "at {nth}");
        assert!(old.account.is_gone("note", &id(16)) && old.device.find(&id(16)).is_none(), "at {nth}");
        assert!(old.account.note(&id(3)).unwrap().deleted, "at {nth}");
        assert!(!old.account.note(&id(13)).unwrap().deleted && !old.device.note(&id(13)).deleted, "at {nth}");
        assert_eq!(old.account.note(&id(7)).unwrap().content, "text 7", "at {nth}");
    }
    assert!(settled.get(), "the old conflict can be settled until the end");
}

/// It can't be opened, or not even be read. Whatever this device has isn't to go over it.
#[test]
fn a_copy_there_that_can_not_be_verified_is_left_alone_wherever_it_stops() {
    let damages: [fn(&mut WireItem); 2] = [|item| item.data = item.data[..item.data.len() - 8].to_string() + "AAAAAAA=", |item| item.rev = "no revision".to_string()];
    for (damage, is_unsent) in damages.into_iter().flat_map(|damage| [(damage, false), (damage, true)]) {
        for nth in 0..20 {
            let old = old();
            if is_unsent { old.edited(1) } else { old.note(1, &["a"]) }
            let mut item = old.account.put_note(note_body(&id(1), "theirs", &[&token("other")]));
            // Of an unsent edit the server is told, and says itself that it isn't built on its copy
            old.account.server.vault(&old.account.on_server, |vault| vault.lose("note", &id(1)));
            damage(&mut item);
            old.account.plant(item.clone());
            let cancelled = old.device.link.cancelled.clone();
            at(nth, move |_| cancelled.store(true, Ordering::SeqCst));
            try_to_join(&old.account, &old.device);
            go_on(&old);
            let pushed: Vec<_> = old.account.pushes().concat().into_iter().map(|item| (item.kind, item.id)).collect();
            assert!(is_unsent || pushed.is_empty(), "at {nth}: {pushed:?}");
            assert_eq!(old.account.head("note", &id(1)).map(|there| there.data), Some(item.data), "at {nth}");
            assert_eq!(old.device.text(&id(1)), "text 1", "at {nth}");
            assert_eq!(old.device.count("unverified_items"), 1, "at {nth}");
        }
    }
}

/// The user can have this device's copy go over it, but only once it's known what that is.
#[test]
fn a_copy_there_that_can_not_be_verified_is_not_replaced_while_it_joins() {
    let mut refused = 0;
    for nth in 0..20 {
        let old = old();
        old.note(1, &["a"]);
        let mut item = old.account.put_note(note_body(&id(1), "theirs", &[&token("other")]));
        item.data = item.data[..item.data.len() - 8].to_string() + "AAAAAAA=";
        old.account.plant(item);
        let cancelled = old.device.link.cancelled.clone();
        at(nth, move |_| cancelled.store(true, Ordering::SeqCst));
        try_to_join(&old.account, &old.device);
        let replace = || replace_with_own(old.device.conn(), &old.device.key, ItemKind::Note, &id(1)).unwrap();
        if old.device.sealed().is_joining().unwrap() && old.device.count("unverified_items") == 1 {
            refused += 1;
            assert!(!replace(), "at {nth}");
        }
        go_on(&old);
        assert!(replace(), "at {nth}");
        old.device.sync();
        assert_eq!(old.account.note(&id(1)).unwrap().content, "text 1", "at {nth}");
    }
    assert!(refused > 0);
}

/// Another device that has the same uploads it, and somebody deletes it there for good. What only goes up
/// because the server lacks it is no edit that a deletion would lose to, and an edit made since is.
#[test]
fn what_was_only_missing_there_is_not_brought_back_wherever_it_stops() {
    for nth in 0..25 {
        let old = old();
        old.note(1, &["a"]);
        old.note(2, &["a"]);
        let searches = ["Clean", "Changed"].map(|name| old.search(name));
        for search in &searches {
            old.set_search(search, json!({ "content_hash": token("s"), "hash_chain": [token("s")] }));
        }
        let cancelled = old.device.link.cancelled.clone();
        at(nth, move |_| cancelled.store(true, Ordering::SeqCst));
        try_to_join(&old.account, &old.device);
        Device::at_no_points();
        old.device.link.cancelled.store(false, Ordering::SeqCst);
        let was_in = old.device.sealed().is_joined().unwrap();
        if was_in {
            old.device.edit(&id(2), "edited");
            // Nobody can edit one here yet. This is what an edit does
            old.device.searches().put_forward(&searches[1], &old.device.key).unwrap();
        }
        for (kind, item, from) in [(ItemKind::Note, &id(1), "a"), (ItemKind::Note, &id(2), "a"), (ItemKind::Search, &searches[0], "s"), (ItemKind::Search, &searches[1], "s")] {
            old.account.put_deletion(kind, item, &[&token("gone"), &token(from)]);
        }
        go_on(&old);
        assert!(old.account.is_gone("note", &id(1)), "at {nth}");
        assert!(old.account.is_gone("search", &searches[0]), "at {nth}");
        assert!(old.device.note(&id(1)).deleted && !old.device.search_names().contains("Clean"), "at {nth}: {:?} held {}", old.device.note(&id(1)), old.device.count("held_deletions"));
        let is_gone = (old.account.is_gone("note", &id(2)), old.account.is_gone("search", &searches[1]));
        assert_eq!(is_gone, (!was_in, !was_in), "at {nth}: what was changed since stays");
    }
}

/// Nor if the account gets another key before it's sent, or the user puts it in the bin.
#[test]
fn what_was_only_missing_there_stays_that_through_another_key_and_the_bin() {
    for (is_binned, is_moved) in [(false, false), (true, false), (false, true)] {
        let old = old();
        old.note(1, &["a"]);
        let search = old.search("Clean");
        old.set_search(&search, json!({ "content_hash": token("s"), "hash_chain": [token("s")] }));
        // Nothing of it arrives
        old.account.server.before(|seen| seen.is("POST sync/push").then(Answer::lost));
        let server = old.account.server.clone();
        let account = old.account.on_server.clone();
        try_to_join(&old.account, &old.device);
        old.account.server.behave();
        assert!(old.device.is_unsent(&id(1)) && !old.device.sealed().is_joining().unwrap());
        if is_binned {
            old.device.bin(&id(1));
        }
        let account = if is_moved { Old::moved(&old.account) } else { Account::existing(&server, account, old.account.sync_key()) };
        account.put_deletion(ItemKind::Note, &id(1), &[&token("gone"), &token("a")]);
        account.put_deletion(ItemKind::Search, &search, &[&token("gone"), &token("s")]);
        if is_moved {
            join(&account, &old.device);
        } else {
            old.device.sync();
        }
        assert!(account.is_gone("note", &id(1)) && account.is_gone("search", &search), "binned: {is_binned}, moved: {is_moved}");
        assert!(old.device.note(&id(1)).deleted, "binned: {is_binned}, moved: {is_moved}: {:?} held {}", old.device.note(&id(1)), old.device.count("held_deletions"));
    }
}

// ---------------------------------------------------------------- The account changes meanwhile

/// Without an account, an edit can leave the token as it is.
#[test]
fn what_was_only_missing_there_is_unsent_like_any_other_once_this_device_has_left() {
    let old = old();
    old.note(1, &["a"]);
    old.search("Clean");
    old.account.server.before(|seen| seen.is("POST sync/push").then(Answer::lost));
    try_to_join(&old.account, &old.device);
    old.account.server.behave();
    let marked = || ["notes", "saved_searches"].map(|table| old.device.count(&format!("{table} WHERE missing_hash IS NOT NULL")));
    let lost = || old.device.count("notes WHERE lost_hash IS NOT NULL");
    assert_eq!(marked(), [1, 1]);
    // Nor did this account lose what another had
    old.set_note(1, json!({ "lost_hash": token("a") }));
    old.account.server.before(|seen| seen.is("POST sync/push").then(Answer::lost));
    let moved = Old::moved(&old.account);
    try_to_join(&moved, &old.device);
    old.account.server.behave();
    assert_eq!((marked(), lost()), ([1, 1], 0));
    old.set_note(1, json!({ "lost_hash": token("a") }));
    old.device.sealed().leave().unwrap();
    assert_eq!((marked(), lost()), ([0, 0], 0));
    assert!(old.device.is_unsent(&id(1)));
}

/// Another device gives the account another key. Without that this one sends nothing any more, and with it,
/// it begins again with whatever it had pulled by then.
#[test]
fn a_second_key_at_any_point_begins_it_again() {
    let mut again = Again::new();
    for nth in 0..again.points() {
        let old = again.start();
        let moved: Rc<RefCell<Option<Account>>> = Rc::default();
        let (to, from) = (moved.clone(), Account::existing(&old.account.server, old.account.on_server.clone(), old.account.sync_key()));
        at(nth, move |_| *to.borrow_mut() = Some(Old::moved(&from)));
        let result = try_to_join(&old.account, &old.device);
        Device::at_no_points();
        assert_nothing_is_lost(old, &format!("moved at {nth}"));
        let moved = moved.take().unwrap();
        old.account.server.seen();
        if !old.device.sealed().is_joined().unwrap() {
            assert!(matches!(&result, JoinResult::Stopped { stop, .. } if stop.reason == StopReason::Moving), "{result:?}");
        } else {
            assert_eq!(old.device.stops_for(), Some(StopReason::NeedsKey), "at {nth}");
        }
        assert!(old.account.pushes().is_empty());
        join(&moved, &old.device);
        let again_here = Old { account: moved, device: again.old.device };
        let ending = again_here.ending();
        again.old.device = again_here.device;
        assert_eq!(ending, EXPECTED, "moved at {nth}");
    }
}

/// What came with the pages so far says nothing any more once another account's key is here, or a
/// restored backup has everything pulled again. What is gone there since goes up.
#[test]
fn what_came_before_it_begins_again_counts_for_nothing() {
    for has_another_key in [false, true] {
        let old = old();
        for number in 1..=6 {
            old.note(number, &["a"]);
            old.there(number, &format!("text {number}"), &["a"]);
        }
        old.account.server.store().page_limit = 2;
        let (cancelled, vault) = (old.device.link.cancelled.clone(), old.device.vault.clone());
        Device::at_points(move |_| {
            let brought: i64 = vault.borrow().conn().query_row("SELECT COUNT(*) FROM notes WHERE brought = 1", [], |row| row.get(0)).unwrap();
            if brought > 0 {
                cancelled.store(true, Ordering::SeqCst);
            }
        });
        try_to_join(&old.account, &old.device);
        Device::at_no_points();
        old.device.link.cancelled.store(false, Ordering::SeqCst);
        assert!((2..6).contains(&old.device.count("notes WHERE brought = 1")));

        let old = if has_another_key { Old { account: Old::moved(&old.account), device: old.device } } else { old };
        old.account.server.vault(&old.account.on_server, |vault| (1..=6).for_each(|number| vault.lose("note", &id(number))));
        if has_another_key {
            join(&old.account, &old.device);
        } else {
            old.device.sealed().begin_full_pull().unwrap();
            old.device.sync();
        }
        for number in 1..=6 {
            assert_eq!(old.account.note(&id(number)).unwrap().content, format!("text {number}"), "another key: {has_another_key}");
        }
    }
}

/// What the old server had taken says nothing of this one, and only its pull says what it has.
#[test]
fn nothing_counts_as_accepted_as_it_enters() {
    let old = one_of_each();
    let (cancelled, vault) = (old.device.link.cancelled.clone(), old.device.vault.clone());
    Device::at_points(move |_| {
        if crate::repository::sealed::SealedSyncRepository::new(vault.borrow().conn()).is_joined().unwrap() {
            cancelled.store(true, Ordering::SeqCst);
        }
    });
    try_to_join(&old.account, &old.device);
    Device::at_no_points();
    assert!(old.device.sealed().is_joining().unwrap());
    assert!(old.device.count("notes WHERE needs_sync = 0") > 0 && old.device.count("saved_searches WHERE needs_sync = 0") > 0);
    assert_eq!(old.device.count("notes WHERE needs_sync = 0 AND accepted_token IS NOT NULL"), 0);
    assert_eq!(old.device.count("saved_searches WHERE needs_sync = 0 AND sync_hash IS NOT NULL"), 0);
    assert_eq!(old.device.count("notes WHERE brought = 1"), 0);
}

/// It stops with that, and everything stays here.
#[test]
fn a_server_that_is_emptied_or_put_back_at_any_point_takes_nothing_away() {
    let mut again = Again::new();
    for nth in 0..again.points() {
        for (reason, generation) in [(StopReason::ServerEmpty, 1), (StopReason::LowerGeneration, 0)] {
            let old = again.start();
            let before: BTreeSet<String> = old.device.notes().list(true, &old.device.key).unwrap().into_iter().map(|note| note.id).collect();
            let (server, account) = (old.account.server.clone(), old.account.on_server.clone());
            at(nth, move |_| server.vault(&account, |vault| {
                vault.empty(0);
                vault.generation = if generation == 0 { 0 } else { vault.generation };
            }));
            let _ = try_to_join(&old.account, &old.device);
            Device::at_no_points();
            if old.device.sealed().is_joined().unwrap() {
                assert_eq!(old.device.stops_for(), Some(reason), "at {nth}");
            }
            assert_nothing_is_lost(old, &format!("emptied at {nth}"));
            let now: BTreeSet<String> = old.device.notes().list(true, &old.device.key).unwrap().into_iter().map(|note| note.id).collect();
            assert!(before.is_subset(&now), "at {nth}");
            assert!(old.account.server.vault(&old.account.on_server, |vault| vault.all().is_empty()), "at {nth}");
        }
    }
}

/// A note that has been in the bin here for long, and that another device had taken out of it under
/// version 1, which moves no hash for that. What the account has of it isn't known here until the
/// joining has ended, so until then nothing goes for good that nobody asked for.
#[test]
fn a_bin_that_is_cleared_by_itself_during_a_joining_takes_no_note_that_is_wanted_elsewhere() {
    type Columns = fn() -> Value;
    let bins: [(&str, Columns); 2] = [
        ("binned here", || json!({ "deleted": true, "deleted_at": LONG_AGO })),
        ("deleted elsewhere", || json!({ "deleted": true, "deleted_at": LONG_AGO, "deleted_elsewhere": true, "remote_deleted_at": LONG_AGO })),
    ];
    for (bin, columns) in bins {
        for has_another_device in [false, true] {
            for when in ["during", "after"] {
                let about = format!("{bin}, {when} the joining, another device: {has_another_device}");
                let old = old();
                old.note(1, &["a"]);
                old.there(1, "text 1", &["a"]);
                let other = has_another_device.then(|| {
                    let other = Old { account: Account::existing(&old.account.server, old.account.on_server.clone(), old.account.sync_key()), device: old_device(&old.account) };
                    other.note(1, &["a"]);
                    join(&other.account, &other.device);
                    other
                });
                old.set_note(1, columns());
                let clear_the_bin = || {
                    let (notes, key) = (old.device.notes(), &old.device.key);
                    notes.purge_expired_bin(Utc::now(), key).unwrap() + notes.purge_remote_deletions(Utc::now(), key).unwrap()
                };
                if when == "during" {
                    old.account.server.before(|seen| seen.is("POST sync/pull").then(|| Answer::refused(500)));
                    assert!(matches!(try_to_join(&old.account, &old.device), JoinResult::Stopped { is_in: true, .. }), "{about}");
                    old.account.server.behave();
                    assert_eq!(clear_the_bin(), 0, "{about}");
                    old.device.sync();
                    assert_joined(&old.device);
                } else {
                    join(&old.account, &old.device);
                }
                assert_eq!(clear_the_bin(), 0, "{about}: it's in no bin any more");
                old.device.sync();
                assert_eq!(old.ending(), ["here 1: text 1", "there 1: text 1"], "{about}");
                if let Some(other) = other {
                    other.device.sync();
                    assert_eq!(other.ending(), ["here 1: text 1", "there 1: text 1"], "{about}");
                }
            }
        }
    }
}

/// The next unlock does it. Whoever empties the bin decides that, whenever.
#[test]
fn a_bin_is_cleared_again_once_the_joining_is_over_and_by_hand_at_any_time() {
    for is_by_hand in [false, true] {
        let old = old();
        old.note(1, &["a"]);
        old.set_note(1, json!({ "deleted": true, "deleted_at": LONG_AGO }));
        old.account.server.before(|seen| seen.is("POST sync/pull").then(|| Answer::refused(500)));
        assert!(matches!(try_to_join(&old.account, &old.device), JoinResult::Stopped { is_in: true, .. }));
        old.account.server.behave();
        let (notes, key) = (old.device.notes(), &old.device.key);
        if is_by_hand {
            assert_eq!(notes.empty_trash(key).unwrap(), 1);
        } else {
            old.device.sync();
            assert_eq!(notes.purge_expired_bin(Utc::now(), key).unwrap(), 1);
        }
        old.device.sync();
        assert!(old.device.is_deleted_for_good(&id(1)), "by hand: {is_by_hand}");
    }
}
