//! What becomes of each thing that a vault held, by what the account has of it.

use std::collections::{BTreeMap, BTreeSet};

use chrono::{Duration, Utc};
use serde_json::{json, Value};

use super::vault::{join, old, Old, LATER};
use crate::change_tests::vault::token;
use crate::crypto::sealed::generate_sync_key;
use crate::crypto::CryptoService;
use crate::repository::sealed::ItemKind;
use crate::sealed_body::{AttachmentBody, Body, NoteBody};
use crate::sealed_sync::{run::Start, sync_sealed};
use crate::sealed_sync_tests::device::{file_body, id, long_ago, note_body, version_body, LONG_AGO};
use crate::sealed_sync_tests::server::{Seen, WireItem};
use crate::ui::operations::sync::NoteAsOpened;

/// Every item that went up since this was last asked
fn pushed(old: &Old) -> Vec<String> {
    let mut names: Vec<String> = old.account.pushes().concat().into_iter().map(|item| format!("{} {}", item.kind, item.id)).collect();
    names.sort();
    names
}

fn note_there(old: &Old, number: u32) -> NoteBody {
    old.account.note(&id(number)).unwrap()
}

// ---------------------------------------------------------------- In step with the old server

#[test]
fn a_note_that_the_account_has_as_it_is_stays_and_is_not_sent() {
    let old = old();
    old.note(1, &["a"]);
    old.there(1, "text 1", &["a"]);
    let outcome = join(&old.account, &old.device);
    assert!(outcome.has_pulled && outcome.pushed == 0 && outcome.conflicts.is_empty() && outcome.lost_by_server.is_empty());
    assert_eq!(pushed(&old), [""; 0]);
    assert_eq!(old.ending(), ["here 1: text 1", "there 1: text 1"]);
    assert_eq!(old.device.notes().accepted_token(&id(1)).unwrap(), Some(token("a")), "the account is known to have it");
}

/// A hash from before says nothing of them, so the same hash can stand for both.
#[test]
fn flags_and_dates_that_differ_under_the_same_hash_are_taken() {
    type Change = fn(&mut NoteBody);
    let changes: [(&str, Change); 7] = [
        ("pinned", |note| note.pinned = true),
        ("archived", |note| (note.archived, note.archived_at) = (true, Some(long_ago()))),
        ("locked", |note| (note.locked, note.locked_at) = (true, Some(long_ago()))),
        ("binned", |note| (note.deleted, note.deleted_at) = (true, Some(long_ago()))),
        ("modified", |note| note.modified_at = LATER.parse().unwrap()),
        ("created", |note| note.created_at = long_ago() - Duration::days(1)),
        ("tagged", |note| note.tags = vec!["tag".to_string()]),
    ];
    for (what, change) in changes {
        let old = old();
        old.note(1, &["a"]);
        let mut body = note_body(&id(1), "text 1", &[&token("a")]);
        change(&mut body);
        old.account.put_note(body.clone());
        let outcome = join(&old.account, &old.device);
        let note = old.device.note(&id(1));
        let here = (note.pinned, note.archived, note.locked, note.deleted, note.modified_at, note.created_at, note.tags);
        assert_eq!(here, (body.pinned, body.archived, body.locked, body.deleted, body.modified_at, body.created_at, body.tags), "{what}");
        assert!(outcome.lost_by_server.is_empty() && pushed(&old).is_empty() || what == "tagged", "{what}");
    }
}

/// Nor what the state was built on. Version 1 put together chains of its own on each device, also in
/// those that a backup of then brings once the device has joined.
#[test]
fn another_chain_under_the_same_hash_is_taken_whenever_it_turns_up() {
    let old = old();
    for number in 1..=2 {
        old.there(number, &format!("text {number}"), &["b", "other", "a"]);
    }
    old.note(1, &["b", "a"]);
    let is_there_as_here = |number| {
        let (here, there) = (old.device.note(&id(number)), note_there(&old, number));
        assert_eq!((here.hash_chain, here.parent_hash, here.modified_at), (Some(there.hash_chain), there.parent_hash, there.modified_at), "{number}");
    };
    join(&old.account, &old.device);
    is_there_as_here(1);
    old.mark(2, &["b", "a"]);
    old.set_note(2, json!({ "modified_at": LATER }));
    old.device.start(|start| sync_sealed(Start { is_full: true, ..start }, &mut |_, _| {}));
    is_there_as_here(2);
    assert!(pushed(&old).is_empty());
}

/// Such a note says the same on both sides, so it's no question for a user who has it open. What they
/// type then goes up like anything else. Also in a later full pull, as after a restore.
#[test]
fn an_open_note_that_says_the_same_there_takes_its_dates_and_chain_without_a_question() {
    type Change = fn(&mut NoteBody);
    let changes: [(&str, Change); 3] = [
        ("chain", |note| note.hash_chain = vec![token("b"), token("other"), token("a")]),
        ("modified", |note| note.modified_at = LATER.parse().unwrap()),
        ("created", |note| note.created_at = long_ago() - Duration::days(1)),
    ];
    for (what, change) in changes {
        for is_joining in [true, false] {
            let old = old();
            old.note(1, &["b", "a"]);
            let mut body = note_body(&id(1), "text 1", &[&token("b"), &token("a")]);
            if !is_joining {
                old.account.put_note(body.clone());
                join(&old.account, &old.device);
            }
            change(&mut body);
            old.account.put_note(body.clone());
            old.device.link.gate.set_open_note(Some(NoteAsOpened::new(&id(1), Some(&old.device.note(&id(1))))));
            let outcome = if is_joining {
                join(&old.account, &old.device)
            } else {
                old.device.start(|start| sync_sealed(Start { is_full: true, ..start }, &mut |_, _| {}))
            };
            let about = format!("{what}, joining: {is_joining}");
            assert!(outcome.conflicts.is_empty() && old.device.conflict(&id(1)).is_none(), "{about}");
            assert!(!old.device.is_unsent(&id(1)) && old.device.history(&id(1)).is_empty(), "{about}");
            let note = old.device.note(&id(1));
            assert_eq!((note.hash_chain.as_ref(), note.modified_at, note.created_at), (Some(&body.hash_chain), body.modified_at, body.created_at), "{about}");

            old.device.edit(&id(1), "typed");
            old.device.sync();
            assert_eq!((note_there(&old, 1).content.as_str(), old.device.is_unsent(&id(1))), ("typed", false), "{about}");
        }
    }
}

#[test]
fn a_note_that_is_newer_there_is_taken_and_one_that_is_older_goes_up() {
    let old = old();
    old.note(1, &["a"]);
    old.there(1, "newer", &["b", "a"]);
    // The server was put back before it was moved
    old.note(2, &["b", "a"]);
    old.there(2, "older", &["a"]);
    let outcome = join(&old.account, &old.device);
    assert!(outcome.conflicts.is_empty());
    assert_eq!(old.ending(), ["here 1: newer", "here 2: text 2", "there 1: newer", "there 2: text 2"]);
    assert_eq!(pushed(&old), [format!("note {}", id(2))]);
}

#[test]
fn a_note_that_is_another_there_is_taken_with_this_one_in_its_history() {
    let old = old();
    old.note(1, &["a"]);
    old.there(1, "other", &["x"]);
    let outcome = join(&old.account, &old.device);
    assert!(outcome.lost_by_server.is_empty(), "nobody ever said that this server had it");
    assert_eq!(old.ending(), ["here 1: other, once {\"text 1\"}", "there 1: other", "there of 1: once text 1"]);
}

#[test]
fn what_the_account_lacks_goes_up_with_its_history() {
    let old = old();
    old.note(1, &["a"]);
    old.note(2, &["b"]);
    old.set_note(2, json!({ "deleted": true, "deleted_at": LONG_AGO }));
    old.device.versions().create_version(&old.device.note(&id(1)), long_ago(), crate::repository::VersionReason::Sync, &old.device.key).unwrap();
    old.device.conn().execute("UPDATE note_versions SET pushed = 1", []).unwrap();
    join(&old.account, &old.device);
    assert_eq!(old.ending(), [
        "here 1: text 1, once {\"text 1\"}", "here 2: text 2, in the bin", "there 1: text 1", "there 2: text 2, in the bin", "there of 1: once text 1",
    ]);
    assert_eq!(note_there(&old, 1).content_hash, token("a"), "another device that has it sends the same");
}

#[test]
fn a_note_that_was_deleted_there_goes_into_the_bin() {
    let old = old();
    for number in 1..=4 {
        old.note(number, &["a"]);
    }
    for number in 2..=4 {
        old.there(number, &format!("text {number}"), &["a"]);
    }
    old.gone_there(1, &["gone", "a"]);
    join(&old.account, &old.device);
    assert!(old.device.note(&id(1)).deleted);
    assert!(old.account.is_gone("note", &id(1)));
    assert!(pushed(&old).is_empty());
}

/// It is only here because another device deleted it, as far as the old server said.
#[test]
fn a_note_that_was_deleted_elsewhere_is_not_sent_but_follows_the_account_if_that_has_it() {
    let old = old();
    for number in 1..=3 {
        old.note(number, &["a"]);
        old.set_note(number, json!({ "deleted": true, "deleted_at": LONG_AGO, "deleted_elsewhere": true, "remote_deleted_at": Utc::now().to_rfc3339() }));
    }
    old.there(2, "text 2", &["a"]);
    let mut binned = note_body(&id(3), "text 3", &[&token("a")]);
    (binned.deleted, binned.deleted_at) = (true, Some(long_ago()));
    old.account.put_note(binned);
    join(&old.account, &old.device);
    assert_eq!(old.ending(), ["here 1: text 1, in the bin", "here 2: text 2", "here 3: text 3, in the bin", "there 2: text 2", "there 3: text 3, in the bin"]);
    let is_elsewhere = |number| old.device.note(&id(number)).deleted_elsewhere;
    assert_eq!((is_elsewhere(1), is_elsewhere(2), is_elsewhere(3)), (true, false, false));
    old.device.sync();
    assert!(pushed(&old).is_empty());
}

/// It was deleted for good while version 1 synced the account, and then another device brought it back, in a state
/// from before the one that is held here. Left in the bin, it would be deleted for everybody when its time is up.
#[test]
fn a_note_that_came_back_since_its_deletion_isn_t_deleted_again_by_a_bin_that_is_cleared() {
    let old = old();
    old.note(1, &["b", "a"]);
    old.set_note(1, json!({ "deleted": true, "deleted_at": LONG_AGO, "deleted_elsewhere": true, "remote_deleted_at": LONG_AGO }));
    old.there(1, "back again", &["a"]);
    let other = old.account.device();
    join(&old.account, &old.device);
    let (notes, key) = (old.device.notes(), &old.device.key);
    notes.purge_expired_bin(Utc::now(), key).unwrap();
    notes.purge_remote_deletions(Utc::now(), key).unwrap();
    old.device.sync();
    other.sync();
    assert_eq!(old.ending(), ["here 1: back again, once {\"text 1\"}", "there 1: back again", "there of 1: once text 1"]);
    assert!(!other.note(&id(1)).deleted);
}

/// That deletion is the user's own. To take the account's copy would undo it, and nobody would say so.
#[test]
fn a_note_that_came_back_stays_in_the_bin_if_somebody_has_put_it_there_here_since() {
    let old = old();
    old.note(1, &["b", "a"]);
    old.set_note(1, json!({ "deleted": true, "deleted_at": LONG_AGO, "deleted_elsewhere": true, "needs_sync": true, "only_binned": true }));
    old.there(1, "back again", &["a"]);
    join(&old.account, &old.device);
    assert!(old.device.note(&id(1)).deleted);
    old.device.notes().purge_expired_bin(Utc::now(), &old.device.key).unwrap();
    old.device.sync();
    assert!(old.account.note(&id(1)).is_none());
}

/// Version 1 left the mark on a note that the user took out of the bin again, also once that was sent.
#[test]
fn one_that_was_taken_out_of_the_bin_since_goes_up() {
    let old = old();
    old.note(1, &["a"]);
    old.set_note(1, json!({ "deleted_elsewhere": true }));
    join(&old.account, &old.device);
    assert_eq!(old.ending(), ["here 1: text 1", "there 1: text 1"]);
}

/// Another device that holds the same one makes the same token, and so does the one that moves.
#[test]
fn a_note_without_a_hash_is_known_by_its_date() {
    let old = old();
    for number in 1..=4 {
        old.note(number, &[]);
        // Or what was never a hash
        old.set_note(number, json!({ "content_hash": if number == 4 { Some("abc") } else { None }, "hash_chain": null, "accepted_token": null }));
    }
    // One whose date the old server wrote in its own way
    let sent = "2020-01-01T00:00:00.000+00:00";
    old.set_note(3, json!({ "sent_date": sent }));
    let made = |number: u32| old.legacy("note", &id(number), LONG_AGO);
    let there = |number: u32, chain: &[&str], content: &str| old.account.put_note(note_body(&id(number), content, chain));
    there(1, &[&made(1)], "text 1");
    there(4, &[&token("newer"), &made(4)], "newer");
    there(3, &[&token("newer"), &old.legacy("note", &id(3), sent)], "newer");
    let outcome = join(&old.account, &old.device);
    assert!(outcome.conflicts.is_empty());
    assert_eq!(old.ending(), ["here 1: text 1", "here 2: text 2", "here 3: newer", "here 4: newer", "there 1: text 1", "there 2: text 2", "there 3: newer", "there 4: newer"]);
    assert_eq!(pushed(&old), [format!("note {}", id(2))]);
    assert_eq!(note_there(&old, 2).content_hash, made(2));
}

/// Nobody can send it either, and it keeps nothing else from going up.
#[test]
fn one_whose_date_makes_no_token_stops_nothing() {
    let old = old();
    old.note(1, &["a"]);
    let search = old.search("Odd");
    old.set_search(&search, json!({ "modified_at": "a\nb" }));
    let outcome = join(&old.account, &old.device);
    assert_eq!(outcome.held_back.into_iter().map(|item| item.id).collect::<Vec<_>>(), [search]);
    assert_eq!(note_there(&old, 1).content, "text 1");
}

/// A row that this program never writes. It is held back at worst, and keeps nothing else from going up.
#[test]
fn a_damaged_row_stops_nothing() {
    let chains = ["\"x\"", "{\"a\":1}", "[null]", "[[]]", "7", "no json"];
    let lists = ["[null]", "{}", "[{}]", "7", "no json"];
    for (is_unsent, is_there) in [(false, false), (true, false), (false, true), (true, true)] {
        let old = old();
        let damaged = chains.map(|chain| ("hash_chain", chain)).into_iter().chain(lists.map(|list| ("attachments", list)));
        for (number, (column, value)) in (1..).zip(damaged) {
            old.note(number, &["a"]);
            old.set_note(number, json!({ column: value, "needs_sync": is_unsent }));
            if is_there {
                old.there(number, "theirs", &["b", "a"]);
            }
        }
        for chain in chains {
            let search = old.search(chain);
            old.set_search(&search, json!({ "hash_chain": chain, "needs_sync": is_unsent }));
        }
        old.note(99, &["a"]);
        let about = format!("unsent: {is_unsent}, there: {is_there}");
        let outcome = join(&old.account, &old.device);
        assert_eq!(note_there(&old, 99).content, "text 99", "{about}");
        assert_eq!(old.account.server.vault(&old.account.on_server, |vault| vault.all().iter().filter(|item| item.kind == "search").count()), 6, "{about}");
        let named: BTreeSet<String> = outcome.held_back.into_iter().map(|item| item.id).chain(outcome.conflicts).collect();
        for number in 1..=11 {
            let has_gone_up = old.account.note(&id(number)).is_some_and(|note| is_there || note.content == format!("text {number}"));
            assert!(has_gone_up || number > 6 && named.contains(&id(number)), "{about}: {number} is neither there nor named");
        }
    }
}

// ---------------------------------------------------------------- With an unsent edit

#[test]
fn an_edit_goes_up_on_top_of_what_the_account_has() {
    let old = old();
    old.edited(1);
    old.there(1, "base 1", &["base"]);
    join(&old.account, &old.device);
    assert_eq!(old.ending(), ["here 1: text 1", "there 1: text 1"]);
    let chain = note_there(&old, 1).hash_chain;
    assert_eq!(chain[1..], [token("mine"), token("base")]);
}

/// Pinning one in version 1 moved no hash. By that it would be taken for what the account has.
#[test]
fn an_edit_that_moved_no_hash_goes_up_too() {
    let old = old();
    old.note(1, &["a"]);
    old.set_note(1, json!({ "pinned": true, "needs_sync": true }));
    old.there(1, "text 1", &["a"]);
    join(&old.account, &old.device);
    assert!(note_there(&old, 1).pinned && old.device.note(&id(1)).pinned);
}

#[test]
fn an_edit_is_in_a_conflict_if_the_account_has_another() {
    let old = old();
    old.edited(1);
    old.there(1, "theirs 1", &["x", "base"]);
    let outcome = join(&old.account, &old.device);
    assert_eq!(outcome.conflicts.into_iter().collect::<Vec<_>>(), [id(1)]);
    assert_eq!(old.ending(), ["here 1: text 1, unsent, or theirs 1", "there 1: theirs 1"]);
}

#[test]
fn an_edit_outlives_a_deletion_unless_it_only_went_to_the_bin() {
    let old = old();
    for number in 1..=4 {
        old.note(number, &["a"]);
    }
    for number in 3..=4 {
        old.there(number, &format!("text {number}"), &["a"]);
    }
    old.edit(1);
    old.gone_there(1, &["gone", "base"]);
    // As version 1 puts one in the bin
    old.device.bin(&id(2));
    old.gone_there(2, &["gone", "a"]);
    old.device.bin(&id(3));
    join(&old.account, &old.device);
    assert_eq!(old.ending(), [
        "here 1: text 1", "here 2: text 2, in the bin", "here 3: text 3, in the bin", "here 4: text 4",
        "there 1: text 1", "there 2: gone", "there 3: text 3, in the bin", "there 4: text 4",
    ]);
}

/// A deletion from before says nothing of what it deleted, and this server is another than the one that
/// had the note.
#[test]
fn no_server_is_said_to_have_lost_what_was_deleted_before() {
    let old = old();
    old.note(1, &["a"]);
    old.note(2, &["a"]);
    old.device.bin(&id(2));
    for number in 1..=2 {
        old.gone_there(number, &["gone"]);
    }
    let outcome = join(&old.account, &old.device);
    assert!(outcome.lost_by_server.is_empty());
    assert_eq!(old.ending(), ["here 1: text 1, in the bin", "here 2: text 2, in the bin", "there 1: gone", "there 2: gone"]);
}

/// The note of `a_note_that_was_deleted_elsewhere…`, which the user put into the bin here too
#[test]
fn one_that_is_only_in_the_bin_on_both_sides_is_left_there() {
    let old = old();
    old.note(1, &["a"]);
    old.device.bin(&id(1));
    old.set_note(1, json!({ "deleted_elsewhere": true }));
    join(&old.account, &old.device);
    assert_eq!(old.ending(), ["here 1: text 1, in the bin"]);
}

#[test]
fn what_no_server_ever_had_goes_up() {
    let old = old();
    old.device.write(&id(1), "New");
    join(&old.account, &old.device);
    assert_eq!(old.ending(), ["here 1: New", "there 1: New"]);
    assert!(!old.device.is_unsent(&id(1)));
}

// ---------------------------------------------------------------- A conflict from before

#[test]
fn an_old_conflict_is_a_new_one_with_what_the_account_has() {
    let old = old();
    old.in_conflict(1);
    old.there(1, "theirs 1", &["x", "base"]);
    // The account's was built on the other side of this one
    old.in_conflict(2);
    old.there(2, "theirs 2", &["x", "refused", "base"]);
    let outcome = join(&old.account, &old.device);
    assert_eq!(outcome.conflicts.len(), 2);
    assert_eq!(old.ending(), [
        "here 1: text 1, unsent, or theirs 1, once {\"refused 1\"}", "here 2: text 2, unsent, or theirs 2",
        "there 1: theirs 1", "there 2: theirs 2", "there of 1: once refused 1",
    ]);
}

#[test]
fn an_old_conflict_is_over_if_the_account_knows_nothing_of_the_other_side() {
    let old = old();
    old.in_conflict(1);
    old.there(1, "base 1", &["base"]);
    old.in_conflict(2);
    old.in_conflict(3);
    old.gone_there(3, &["gone", "base"]);
    join(&old.account, &old.device);
    assert_eq!(old.ending(), [
        "here 1: text 1, once {\"refused 1\"}", "here 2: text 2, once {\"refused 2\"}", "here 3: text 3, once {\"refused 3\"}",
        "there 1: text 1", "there 2: text 2", "there 3: text 3", "there of 1: once refused 1", "there of 2: once refused 2",
        "there of 3: once refused 3",
    ]);
}

/// Some releases left it marked as sent, and at the hash that the server has.
#[test]
fn a_note_in_an_old_conflict_is_unsent_whatever_its_marks_say() {
    let old = old();
    old.in_conflict(1);
    old.set_note(1, json!({ "needs_sync": false, "content_hash": token("x"), "accepted_token": token("x") }));
    old.there(1, "theirs 1", &["x", "base"]);
    join(&old.account, &old.device);
    assert!(old.device.all_texts().contains("text 1"), "{:?}", old.ending());
    assert_eq!(note_there(&old, 1).content, "text 1", "{:?}", old.ending());
}

#[test]
fn a_flag_that_was_set_in_an_old_conflict_goes_up_whatever_the_hashes_say() {
    let old = old();
    for number in 1..=2 {
        old.in_conflict(number);
        old.set_note(number, json!({ "content_hash": token("same"), "accepted_token": token("same"), "hash_chain": [token("same")] }));
    }
    old.set_note(1, json!({ "pinned": true, "needs_sync": false }));
    old.set_note(2, json!({ "deleted": true, "deleted_at": LONG_AGO }));
    old.there(1, "text 1", &["same"]);
    old.gone_there(2, &["gone", "same"]);
    join(&old.account, &old.device);
    assert!(note_there(&old, 1).pinned);
    let second = note_there(&old, 2);
    assert!(second.deleted && second.content == "text 2", "it waited in a conflict, so that isn't all that was changed");
}

/// Its text is still worth keeping, and isn't passed off as the state of that hash.
#[test]
fn of_an_old_conflict_that_can_not_all_be_read_the_text_is_kept() {
    let old = old();
    let of_another = CryptoService::new().encrypt_text("x", &generate_sync_key()).unwrap();
    let other_key = serde_json::to_string(&of_another).unwrap();
    for (number, field) in [(1, "serverTags"), (2, "serverAttachments"), (3, "serverContent")] {
        old.in_conflict(number);
        let stored: String = old.device.conn()
            .query_row("SELECT conflict_data FROM note_sync_metadata WHERE note_id = ?1", [id(number)], |row| row.get(0)).unwrap();
        let mut conflict: Value = serde_json::from_str(&stored).unwrap();
        conflict[field] = match field {
            "serverTags" => json!([other_key]),
            "serverAttachments" => json!([{ "id": id(70), "filename": other_key, "mimeType": "text/plain", "size": 3, "data": id(70) }]),
            _ => json!("{\"broken\""),
        };
        old.set_conflict(number, &conflict);
    }
    join(&old.account, &old.device);
    for number in [1, 2] {
        let history = old.device.history(&id(number));
        assert_eq!(history.len(), 1, "{number}");
        assert_eq!(history[0].content, format!("refused {number}"));
        assert_ne!(history[0].content_hash, Some(token("refused")));
    }
    assert!(old.device.history(&id(3)).is_empty());
    assert_eq!(note_there(&old, 3).content, "text 3");
}

// ---------------------------------------------------------------- A deletion that still waited

#[test]
fn an_old_deletion_goes_up_unless_the_note_was_changed_since() {
    let old = old();
    old.deleted(1, LATER);
    old.there(1, "text 1", &["a"]);
    old.deleted(2, LONG_AGO);
    let mut newer = note_body(&id(2), "newer", &[&token("b"), &token("a")]);
    newer.modified_at = LATER.parse().unwrap();
    old.account.put_note(newer);
    // The account has nothing of it, or has one too
    old.deleted(3, LATER);
    old.deleted(4, LATER);
    old.gone_there(4, &["gone", "a"]);
    // The very moment counts as not changed since
    old.deleted(5, LONG_AGO);
    old.there(5, "text 5", &["a"]);
    join(&old.account, &old.device);
    assert_eq!(old.ending(), ["here 2: newer", "there 1: gone", "there 2: newer", "there 3: gone", "there 4: gone", "there 5: gone"]);
    let chain_of = |number| match old.account.body("note", &id(number)) {
        Some(Body::Deletion(deletion)) => deletion.hash_chain,
        _ => panic!("{number} isn't gone"),
    };
    assert_eq!(chain_of(4), [token("gone"), token("a")], "that one does as well");
    assert_eq!(chain_of(1), [old.legacy("note", &id(1), LATER), token("a")]);
}

/// By a clock that was wrong, or about something that nobody can read. When in doubt the note stays.
#[test]
fn an_old_deletion_that_is_in_doubt_is_forgotten() {
    let old = old();
    let ahead = |hours: i64| (old.device.clock.get() + Duration::hours(hours)).to_rfc3339();
    for (number, at) in [(1, ahead(25)), (2, ahead(23)), (3, "no date".to_string()), (4, ahead(25))] {
        old.deleted(number, &at);
        if number != 4 {
            old.there(number, &format!("text {number}"), &["a"]);
        }
    }
    let bad = old.account.put_note(note_body(&id(40), "Bad", &[&token("s")]));
    old.account.server.vault(&old.account.on_server, |vault| vault.lose("note", &id(40)));
    old.deleted(5, LATER);
    old.account.plant(WireItem { id: id(5), ..bad });
    join(&old.account, &old.device);
    let there = old.account.server.vault(&old.account.on_server, |vault| vault.all());
    let gone: Vec<String> = there.into_iter().filter(|item| item.gone).map(|item| item.id).collect();
    assert_eq!(gone, [id(2)]);
    assert_eq!(old.device.notes().list(true, &old.device.key).unwrap().len(), 2);
    assert_eq!(old.device.count("note_deletions WHERE synced = 0"), 0);
}

#[test]
fn an_old_deletion_does_not_hold_for_a_note_that_is_here_again() {
    let old = old();
    old.note(1, &["a"]);
    old.there(1, "text 1", &["a"]);
    old.deleted(1, LATER);
    old.note(2, &["a"]);
    old.deleted(2, LATER);
    join(&old.account, &old.device);
    assert_eq!(old.ending(), ["here 1: text 1", "here 2: text 2", "there 1: text 1", "there 2: text 2"]);
    assert_eq!(old.device.count("note_deletions"), 0);
}

#[test]
fn a_deletion_that_the_old_server_had_taken_is_not_sent() {
    let old = old();
    old.deleted(1, LATER);
    old.device.conn().execute("UPDATE note_deletions SET synced = 1", []).unwrap();
    join(&old.account, &old.device);
    assert!(pushed(&old).is_empty());
}

/// The program held it for the user to confirm, and they hadn't yet.
#[test]
fn a_deletion_that_the_user_was_asked_about_is_still_asked_about() {
    let old = old();
    for number in 1..=2 {
        old.note(number, &["a"]);
        old.device.notes().hold_deletion(&id(number)).unwrap();
    }
    old.there(1, "text 1", &["a"]);
    join(&old.account, &old.device);
    // The account has the first, and of the second it knows nothing, so that isn't sent
    assert_eq!(old.device.count(&format!("held_deletions WHERE id = '{}'", id(1))), 0);
    assert!(pushed(&old).is_empty(), "{:?}", old.ending());
    assert_eq!(old.device.text(&id(2)), "text 2");
}

/// What another device deleted before the account was moved doesn't say which text that was. The user
/// bins the note while it still waits for their yes, and that isn't the server losing anything.
#[test]
fn an_old_deletion_of_what_is_binned_here_is_not_told_as_a_loss() {
    let old = old();
    for number in 1..=50 {
        old.note(number, &["a"]);
        old.gone_there(number, &["gone"]);
    }
    join(&old.account, &old.device);
    assert_eq!(old.device.count("held_deletions"), 50);
    old.device.bin(&id(1));
    let outcome = old.device.sync();
    assert_eq!(outcome.lost_by_server, BTreeSet::new());
    assert!(old.device.note(&id(1)).deleted_elsewhere);
}

// ---------------------------------------------------------------- Saved searches

#[test]
fn saved_searches_go_by_the_same_rules_and_the_later_change_wins() {
    let old = old();
    let [same, other, lacking, mine, late, early, gone, known] =
        ["Same", "Other", "Lacking", "Mine", "Late", "Early", "Gone", "Known"].map(|name| old.search(name));
    let there = |id: &str, name: &str, at: &str| old.search_there(id, name, at, &[&old.legacy("search", id, LONG_AGO)]);
    there(&same, "Same", LONG_AGO);
    old.search_there(&other, "Newer", LATER, &[&token("n"), &old.legacy("search", &other, LONG_AGO)]);
    old.set_search(&mine, json!({ "needs_sync": true, "modified_at": "2022-01-01T00:00:00Z" }));
    old.search_there(&mine, "Theirs", LATER, &[&token("t")]);
    // Deleted here, which the old server hasn't heard of
    for (id, name, at) in [(&late, "Late", LONG_AGO), (&early, "Early", "2022-01-01T00:00:00Z")] {
        old.set_search(id, json!({ "deleted": true, "deleted_at": LATER, "modified_at": LATER, "needs_sync": true }));
        there(id, name, at);
    }
    old.set_search(&gone, json!({ "deleted": true, "deleted_at": LATER, "modified_at": LATER, "needs_sync": true }));
    old.account.put_deletion(ItemKind::Search, &gone, &[&token("g")]);
    // Or has
    old.set_search(&known, json!({ "deleted": true, "deleted_at": LATER, "modified_at": LATER }));

    join(&old.account, &old.device);
    let pushed = pushed(&old);
    let has_gone_up = [&same, &other, &lacking, &mine, &late, &early, &gone, &known].map(|id| pushed.contains(&format!("search {id}")));
    assert_eq!(has_gone_up, [false, false, true, true, true, false, false, false]);
    let names = old.device.search_names().into_iter().collect::<Vec<_>>();
    assert_eq!(names, ["Early", "Lacking", "Mine", "Newer", "Same"]);
    let state_there = |id: &str| match old.account.body("search", id) {
        Some(Body::Search(search)) if !search.deleted => search.name,
        Some(_) => "gone".to_string(),
        None => "nothing".to_string(),
    };
    let found = [&same, &other, &lacking, &mine, &late, &early, &gone, &known].map(|id| state_there(id));
    assert_eq!(found, ["Same", "Newer", "Lacking", "Mine", "gone", "Early", "gone", "nothing"]);
    assert!(matches!(old.account.body("search", &gone), Some(Body::Deletion(deletion)) if deletion.content_hash == token("g")));
    assert_eq!(old.device.count("saved_searches WHERE needs_sync = 1"), 0);
}

// ---------------------------------------------------------------- Files and versions

#[test]
fn files_that_the_account_lacks_go_up_and_those_here_are_not_fetched() {
    let old = old();
    for number in 1..=2 {
        old.note(number, &["a"]);
    }
    let file = old.device.attach(&id(1), "both have it");
    let lacking = old.device.attach(&id(1), "only here");
    let nowhere = old.device.attach(&id(2), "nowhere");
    for number in 1..=2 {
        old.mark(number, &["a"]);
    }
    old.device.conn().execute("DELETE FROM attachments WHERE id = ?1", [&nowhere]).unwrap();
    // As version 1 had sent them
    old.device.conn().execute("UPDATE attachments SET pushed = 1", []).unwrap();
    let mut body = note_body(&id(1), "text 1", &[&token("a")]);
    body.attachments = old.device.note(&id(1)).attachments.iter().map(|file| AttachmentBody { size: file.size, ..file_body(&file.id, &file.filename) }).collect();
    old.account.put_note(body);
    let sealed = old.account.keys.seal_blob(&file, b"both have it").unwrap();
    old.account.server.vault(&old.account.on_server, |vault| vault.blobs.insert(file.clone(), sealed.clone()));
    let outcome = join(&old.account, &old.device);
    let fetched: Vec<String> = old.account.server.seen().iter().filter(|seen| seen.is("GET blobs/")).map(Seen::line).collect();
    assert_eq!(fetched, [format!("GET blobs/{nowhere}")]);
    let blobs = old.account.server.vault(&old.account.on_server, |vault| vault.blobs.clone());
    assert_eq!(blobs.keys().collect::<BTreeSet<_>>(), BTreeSet::from([&file, &lacking]));
    assert!(blobs[&file] == sealed, "that stays as it was");
    assert_eq!(outcome.lacking_files.unwrap(), BTreeMap::from([(id(2), vec![nowhere])]));
    assert_eq!(note_there(&old, 2).content, "text 2");
}

#[test]
fn a_version_that_the_account_has_is_not_sent_again() {
    let old = old();
    old.note(1, &["a"]);
    old.there(1, "text 1", &["a"]);
    for number in 1..=2 {
        old.device.conn().execute(
            "INSERT INTO note_versions (version_key, note_id, version, created_at, synced_at, content, tags, attachments, syntax_language,
                word_wrap, show_preview, color, reason, content_hash, pushed)
             SELECT ?1, id, ?2, ?3, ?3, content, tags, attachments, 'markdown', word_wrap, 1, color, 'sync', ?4, 1 FROM notes",
            rusqlite::params![format!("{}:{number}", id(1)), number, LONG_AGO, token(&format!("v{number}"))],
        ).unwrap();
    }
    old.account.put_version(version_body(&format!("{}:1", id(1)), &id(1), "text 1", &token("v1")));
    join(&old.account, &old.device);
    assert_eq!(pushed(&old), [format!("version {}:2", id(1))]);
}

// ---------------------------------------------------------------- Everything at once

/// A vault with one of each, and an account that has the same of it, older, newer, other and none
pub fn one_of_each() -> Old {
    let old = old();
    for (number, chain) in [(1, ["a"]), (2, ["a"]), (3, ["a"]), (8, ["a"]), (11, ["a"]), (13, ["a"]), (15, ["a"]), (16, ["a"])] {
        old.note(number, &chain);
    }
    old.there(1, "text 1", &["a"]);
    old.there(2, "theirs 2", &["newer", "a"]);
    for number in [4, 5] {
        old.edited(number);
    }
    old.there(4, "base 4", &["base"]);
    old.there(5, "theirs 5", &["newer", "base"]);
    old.in_conflict(6);
    old.there(6, "theirs 6", &["newer", "base"]);
    old.in_conflict(7);
    old.gone_there(8, &["gone", "a"]);
    old.deleted(9, LATER);
    old.there(9, "text 9", &["a"]);
    old.deleted(10, LONG_AGO);
    let mut later = note_body(&id(10), "theirs 10", &[&token("newer"), &token("a")]);
    later.modified_at = LATER.parse().unwrap();
    old.account.put_note(later);
    old.set_note(11, json!({ "content_hash": null, "hash_chain": null, "accepted_token": null }));
    old.there(12, "theirs 12", &["only-there"]);
    old.set_note(13, json!({ "deleted": true, "deleted_at": LONG_AGO, "deleted_elsewhere": true, "remote_deleted_at": Utc::now().to_rfc3339() }));
    old.deleted(14, LATER);
    old.there(15, "theirs 15", &["other"]);
    old.device.bin(&id(16));
    old.there(16, "text 16", &["a"]);
    old.search("Kept");
    let fresh = old.search("Fresh");
    old.set_search(&fresh, json!({ "needs_sync": true }));
    let deleted = old.search("Deleted");
    old.set_search(&deleted, json!({ "deleted": true, "deleted_at": LATER, "modified_at": LATER, "needs_sync": true }));
    old.search_there(&deleted, "Deleted", LONG_AGO, &[&old.legacy("search", &deleted, LONG_AGO)]);
    old.account.server.seen();
    old
}

pub const EXPECTED: &[&str] = &[
    "here 1: text 1", "here 2: theirs 2", "here 3: text 3", "here 4: text 4", "here 5: text 5, unsent, or theirs 5",
    "here 6: text 6, unsent, or theirs 6, once {\"refused 6\"}", "here 7: text 7, once {\"refused 7\"}", "here 8: text 8, in the bin",
    "here 10: theirs 10", "here 11: text 11", "here 12: theirs 12", "here 13: text 13, in the bin", "here 15: theirs 15, once {\"text 15\"}",
    "here 16: text 16, in the bin", "here search Fresh", "here search Kept",
    "there 10: theirs 10", "there 11: text 11", "there 12: theirs 12", "there 14: gone", "there 15: theirs 15", "there 16: text 16, in the bin",
    "there 1: text 1", "there 2: theirs 2", "there 3: text 3", "there 4: text 4", "there 5: theirs 5", "there 6: theirs 6", "there 7: text 7",
    "there 8: gone", "there 9: gone", "there of 15: once text 15", "there of 6: once refused 6", "there of 7: once refused 7",
    "there search Deleted, deleted", "there search Fresh", "there search Kept",
];

#[test]
fn a_vault_with_one_of_each_ends_as_the_design_says() {
    let old = one_of_each();
    join(&old.account, &old.device);
    assert_eq!(old.ending(), EXPECTED);
    old.account.server.seen();
    old.device.sync();
    let lines: Vec<String> = old.account.server.seen().iter().map(Seen::line).collect();
    assert_eq!(lines, ["GET vault", "POST sync/pull"], "and nothing is left to do");
}
