//! What a sync does with what the server has.

use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use chrono::Duration;
use serde_json::json;

use super::device::{id, note_body, save, search_body, version_body, Account, Device, LONG_AGO};
use super::server::{Answer, WireItem};
use crate::change_tests::vault::{token, Choice, Vault};
use crate::repository::sealed::ItemKind;
use crate::sealed_body::Body;
use crate::sealed_sync::files::remove_freed;
use crate::sealed_sync::run::{Point, Run, Start, StopReason};
use crate::sealed_sync::sync_sealed;
use crate::ui::operations::sync::NoteAsOpened;

/// A note that a device has as the server has it
fn shared(text: &str) -> (Account, Device, String) {
    let account = Account::new();
    let device = account.device();
    device.write(&id(1), text);
    device.sync();
    (account, device, id(1))
}

// ---------------------------------------------------------------- Notes

#[test]
fn a_new_note_is_stored_whole_with_nothing_unsent() {
    let account = Account::new();
    let device = account.device();
    let mut body = note_body(&id(1), "Theirs", &[&token("b"), &token("a")]);
    body.tags = vec!["Work".to_string()];
    body.pinned = true;
    body.color = Some("red".to_string());
    body.word_wrap = Some(false);
    account.put_note(body);

    let outcome = device.sync();
    assert_eq!(outcome.pulled, 1);
    let note = device.note(&id(1));
    assert_eq!((note.content.as_str(), note.pinned, note.word_wrap, note.color.as_deref()), ("Theirs", true, false, Some("red")));
    assert_eq!(note.tags, ["Work"]);
    assert_eq!(note.created_at.to_rfc3339(), "2020-01-01T00:00:00+00:00");
    assert_eq!(note.hash_chain, Some(vec![token("b"), token("a")]));
    assert_eq!(note.accepted_token, Some(token("b")));
    assert!(!device.is_unsent(&id(1)));
    assert!(account.pushes().is_empty());
}

#[test]
fn what_a_later_client_wrote_in_a_note_is_kept_and_goes_back_with_a_change() {
    let account = Account::new();
    let device = account.device();
    let mut body = note_body(&id(1), "Theirs", &[&token("a")]);
    body.extra.insert("mood".to_string(), json!("good"));
    account.put_note(body);
    device.sync();
    device.edit(&id(1), "Mine");
    device.sync();
    let there = account.note(&id(1)).unwrap();
    assert_eq!((there.content.as_str(), &there.extra["mood"]), ("Mine", &json!("good")));
}

#[test]
fn a_clean_note_takes_what_was_built_on_it() {
    let (account, device, id) = shared("One");
    let there = account.change_there(&id, |note| note.content = "Two".to_string());
    device.sync();
    assert_eq!((device.text(&id), device.token(&id)), ("Two".to_string(), there.content_hash));
    assert!(!device.is_unsent(&id));
    assert_eq!(device.history_texts(&id).len(), 0, "the server has seen the state before");
}

#[test]
fn a_note_that_is_here_already_changes_nothing() {
    let (account, device, id) = shared("One");
    let before = device.note(&id);
    let item = account.head("note", &id).unwrap();
    account.plant(item);
    device.sync();
    assert_eq!(format!("{:?}", device.note(&id)), format!("{before:?}"));
    assert!(account.pushes().len() == 1);
}

#[test]
fn an_unsent_change_and_another_there_are_a_conflict() {
    let (account, device, id) = shared("One");
    let there = account.change_there(&id, |note| {
        note.content = "Theirs".to_string();
        note.tags = vec!["Server".to_string()];
        note.color = Some("green".to_string());
    });
    device.edit(&id, "Mine");
    let outcome = device.sync();
    assert!(outcome.conflicts.contains(&id));
    assert_eq!((device.text(&id), device.conflict_text(&id)), ("Mine".to_string(), Some("Theirs".to_string())));
    let conflict = device.conflict(&id).unwrap();
    assert_eq!(conflict.server_content_hash, Some(there.content_hash.clone()));
    assert_eq!(conflict.server_hash_chain, Some(there.hash_chain.clone()));
    assert_eq!((conflict.server_key_id.as_deref(), conflict.server_generation), (Some(account.keys.key_id()), Some(1)));
    assert_eq!((conflict.server_color.as_deref(), conflict.server_in_bin), (Some("green"), Some(false)));
    assert!(conflict.server_created_at.is_some());

    // It waits for the user, however often it is synced
    account.pushes();
    device.sync();
    assert!(account.pushes().is_empty());

    device.settle(&id, Choice::Mine);
    device.sync();
    assert_eq!(account.note(&id).unwrap().content, "Mine");
    assert!(account.note(&id).unwrap().hash_chain.contains(&there.content_hash));
}

#[test]
fn a_note_that_the_server_was_put_back_from_goes_up_again() {
    let (account, device, id) = shared("One");
    let old = account.head("note", &id).unwrap();
    device.edit(&id, "Two");
    device.sync();
    assert!(!device.is_unsent(&id));

    account.plant(old);
    device.sync();
    assert_eq!(device.text(&id), "Two");
    assert_eq!(account.note(&id).unwrap().content, "Two");
    assert!(device.conflict(&id).is_none());
}

#[test]
fn a_note_that_is_open_isn_t_replaced_under_the_user() {
    let (account, device, id) = shared("One");
    account.change_there(&id, |note| note.content = "Two".to_string());
    device.link.gate.set_open_note(Some(NoteAsOpened::new(&id, None)));
    device.sync();
    assert_eq!((device.text(&id), device.conflict_text(&id)), ("One".to_string(), Some("Two".to_string())));
}

#[test]
fn an_item_of_an_unknown_kind_is_passed_over() {
    let (account, device, _) = shared("One");
    let item = account.head("note", &id(1)).unwrap();
    account.plant(WireItem { kind: "canvas".to_string(), ..item });
    let outcome = device.sync();
    assert!(outcome.unverified.is_empty());
    assert_eq!(outcome.nameless, 0);
}

// ---------------------------------------------------------------- What the server had and lost

#[test]
fn what_the_server_took_and_lost_stays_in_the_history_and_goes_up() {
    let (account, device, id) = shared("Seen by nobody else");
    // It says that it never had this device's state
    account.put_note(note_body(&id, "Another", &[&token("z")]));
    let outcome = device.sync();
    assert!(outcome.lost_by_server.contains(&id));
    assert_eq!(device.text(&id), "Another");
    assert!(device.history_texts(&id).contains("Seen by nobody else"));
    let versions = account.server.vault(&account.on_server, |vault| vault.all());
    let texts: Vec<String> = versions.iter().filter_map(|item| match account.open(item) {
        Some(Body::Version(version)) => Some(version.content),
        _ => None,
    }).collect();
    assert_eq!(texts, ["Seen by nobody else"]);
}

#[test]
fn what_the_server_lost_needs_no_copy_if_the_other_side_says_the_same() {
    let (account, device, id) = shared("Same");
    account.put_note(note_body(&id, "Same", &[&token("z")]));
    device.sync();
    assert_eq!(device.token(&id), token("z"));
    assert!(device.history(&id).is_empty());
}

#[test]
fn a_deletion_that_doesn_t_know_the_note_leaves_it_in_the_bin() {
    for is_binned in [false, true] {
        let (account, device, id) = shared("Kept");
        if is_binned {
            device.bin(&id);
            device.sync();
        }
        account.put_deletion(ItemKind::Note, &id, &[&token("d")]);
        let outcome = device.sync();
        assert!(outcome.lost_by_server.contains(&id));
        let note = device.note(&id);
        assert!(note.deleted && note.deleted_elsewhere);
        assert_eq!(note.content_hash, Some(token("d")));
        account.pushes();
        device.sync();
        assert!(account.pushes().is_empty());

        // The user can still take it out, on top of the deletion
        device.restore(&id);
        device.sync();
        let there = account.note(&id).unwrap();
        assert!(there.hash_chain.contains(&token("d")) && !there.deleted);
    }
}

#[test]
fn another_text_under_the_same_token_takes_its_place_and_the_one_here_stays_in_the_history() {
    let (account, device, id) = shared("One");
    let mut body = account.note(&id).unwrap();
    body.content = "Other".to_string();
    account.put_note(body);
    device.sync();
    assert_eq!(device.text(&id), "Other");
    let history = device.history(&id);
    assert_eq!(history.iter().map(|version| version.content.as_str()).collect::<Vec<_>>(), ["One"]);
    // Under the old one there could be a version already, which would hide it
    assert_ne!(history[0].content_hash, Some(device.token(&id)));
    assert!(account.head("version", &history[0].version_key).is_some());
}

#[test]
fn another_text_under_the_token_of_a_side_that_waits_leaves_that_side_here() {
    let (account, device, id) = in_conflict();
    account.put_note(note_body(&id, "Other", &[&device.token(&id)]));
    device.sync();
    assert!(device.conflict(&id).is_none());
    assert_eq!(device.text(&id), "Mine");
    assert!(device.history_texts(&id).contains("Theirs"));
}

#[test]
fn a_value_that_no_other_device_reads_is_no_other_text() {
    let (account, device, id) = shared("One");
    device.conn().execute("UPDATE notes SET color = ?1", ["c".repeat(5_000)]).unwrap();
    let head = account.head("note", &id).unwrap();
    account.plant(head);
    let outcome = device.sync();
    assert!(outcome.lost_by_server.is_empty() && device.history(&id).is_empty());
}

#[test]
fn a_flag_that_differs_under_the_same_token_is_taken_without_a_copy() {
    let (account, device, id) = shared("One");
    let mut body = account.note(&id).unwrap();
    body.pinned = true;
    account.put_note(body);
    device.sync();
    assert!(device.note(&id).pinned);
    assert!(device.history(&id).is_empty());
}

// ---------------------------------------------------------------- Conflicts that wait

/// A note in conflict, with "Mine" here and "Theirs" there
fn in_conflict() -> (Account, Device, String) {
    let (account, device, id) = shared("One");
    account.change_there(&id, |note| note.content = "Theirs".to_string());
    device.edit(&id, "Mine");
    device.sync();
    assert_eq!(device.conflict_text(&id).as_deref(), Some("Theirs"));
    (account, device, id)
}

#[test]
fn a_conflict_takes_a_newer_side_whole() {
    let (account, device, id) = in_conflict();
    let newer = account.change_there(&id, |note| {
        note.content = "Newer".to_string();
        note.pinned = true;
    });
    let outcome = device.sync();
    assert!(outcome.conflicts.contains(&id));
    let conflict = device.conflict(&id).unwrap();
    assert_eq!((device.conflict_text(&id).as_deref(), conflict.server_pinned), (Some("Newer"), true));
    assert_eq!(conflict.server_content_hash, Some(newer.content_hash));
    assert!(!device.history_texts(&id).contains("Theirs"), "the newer one knew it");
}

#[test]
fn a_side_that_the_newer_one_doesn_t_know_stays_in_the_history() {
    let (account, device, id) = in_conflict();
    account.put_note(note_body(&id, "From elsewhere", &[&token("z")]));
    device.sync();
    assert_eq!(device.conflict_text(&id).as_deref(), Some("From elsewhere"));
    assert!(device.history_texts(&id).contains("Theirs"));
}

#[test]
fn a_conflict_is_with_the_deletion_once_the_server_s_side_is_deleted() {
    let (account, device, id) = in_conflict();
    let gone = account.delete_there(&id);
    device.sync();
    let conflict = device.conflict(&id).unwrap();
    assert!(conflict.is_deletion());
    assert_eq!(conflict.server_content_hash, Some(gone.clone()));
    assert_eq!(device.text(&id), "Mine");

    device.settle(&id, Choice::Mine);
    device.sync();
    assert_eq!(account.note(&id).unwrap().content, "Mine");
    assert!(account.note(&id).unwrap().hash_chain.contains(&gone));
}

#[test]
fn a_conflict_is_over_if_the_server_has_this_side_after_all() {
    let (account, device, id) = in_conflict();
    let mut body = note_body(&id, "Mine", &[&device.token(&id)]);
    body.tags = device.note(&id).tags;
    account.put_note(body);
    device.sync();
    assert!(device.conflict(&id).is_none());
    assert!(!device.is_unsent(&id));
    assert!(device.history_texts(&id).contains("Theirs"));
}

/// With the server's dates and chain at once, and without a question if the note is open
#[test]
fn a_conflict_that_is_over_leaves_this_side_as_the_server_has_it() {
    for is_open in [false, true] {
        let (account, device, id) = in_conflict();
        let mut body = note_body(&id, "Mine", &[&device.token(&id), &token("other")]);
        body.tags = device.note(&id).tags;
        account.put_note(body.clone());
        device.link.gate.set_open_note(is_open.then(|| NoteAsOpened::new(&id, None)));
        device.sync();
        let note = device.note(&id);
        assert!(device.conflict(&id).is_none() && !device.is_unsent(&id));
        assert_eq!((note.hash_chain, note.modified_at, note.created_at), (Some(body.hash_chain), body.modified_at, body.created_at), "open: {is_open}");
        assert!(device.history_texts(&id).contains("Theirs") && !device.history_texts(&id).contains("Mine"));
    }
}

#[test]
fn a_conflict_is_over_if_the_server_went_on_from_this_side() {
    let (account, device, id) = in_conflict();
    account.put_note(note_body(&id, "Further", &[&token("f"), &device.token(&id)]));
    device.sync();
    assert_eq!((device.conflict_text(&id), device.text(&id)), (None, "Further".to_string()));
    assert!(device.history_texts(&id).contains("Theirs"));
}

#[test]
fn a_conflict_of_another_joining_is_replaced_by_the_first_pull() {
    let (_account, device, id) = in_conflict();
    let now = device.conflict(&id).unwrap();
    for (generation, key_id, created_at) in [
        (None, None, None),
        // Otherwise the very same side
        (Some(2), now.server_key_id.clone(), now.server_created_at),
        (Some(1), Some("another".to_string()), now.server_created_at),
    ] {
        let old = crate::models::sync::ConflictData {
            server_generation: generation, server_key_id: key_id, server_created_at: created_at, ..now.clone()
        };
        crate::repository::sync::SyncRepository::new(device.conn()).set_conflict(&id, &old).unwrap();
        device.sealed().begin_full_pull().unwrap();
        device.sync();
        let conflict = device.conflict(&id).unwrap();
        assert_eq!((conflict.server_generation, &conflict.server_key_id), (Some(1), &now.server_key_id));
        assert!(conflict.server_created_at.is_some());
    }
}

// ---------------------------------------------------------------- Deletions

#[test]
fn a_deletion_puts_a_clean_note_into_the_bin_for_its_30_days() {
    let (account, device, id) = shared("One");
    let gone = account.delete_there(&id);
    device.sync();
    let note = device.note(&id);
    assert!(note.deleted && note.deleted_elsewhere && !note.needs_sync);
    assert_eq!(note.content_hash, Some(gone));
    device.sync();
    assert!(account.is_gone("note", &id));

    device.wait(Duration::days(31));
    device.sync();
    assert!(device.is_deleted_for_good(&id));
}

#[test]
fn a_deletion_takes_a_note_that_was_only_binned_here() {
    let (account, device, id) = shared("One");
    account.delete_there(&id);
    device.bin(&id);
    device.sync();
    assert!(device.note(&id).deleted_elsewhere);
    assert!(account.is_gone("note", &id));
    assert!(!device.is_unsent(&id));
}

#[test]
fn an_unsent_edit_goes_on_top_of_a_deletion_out_of_the_bin_only_if_it_was() {
    for is_binned in [false, true] {
        let (account, device, id) = shared("One");
        let gone = account.delete_there(&id);
        device.edit(&id, "Mine");
        if is_binned {
            device.bin(&id);
        }
        device.sync();
        let there = account.note(&id).unwrap();
        assert_eq!((there.content.as_str(), there.deleted), ("Mine", is_binned));
        assert_eq!(there.hash_chain.get(1), Some(&gone));
        let note = device.note(&id);
        assert!(!note.deleted_elsewhere && !device.is_unsent(&id));
        assert_eq!(note.deleted, is_binned);
    }
}

fn many(count: u32) -> (Account, Device) {
    let account = Account::new();
    let device = account.device();
    for number in 1..=count {
        device.write(&id(number), "One");
    }
    device.sync();
    (account, device)
}

#[test]
fn many_deletions_at_once_wait_for_the_user_and_are_still_known_after_a_stop() {
    let (account, device) = many(12);
    for number in 1..=12 {
        account.delete_there(&id(number));
    }
    let outcome = device.sync();
    assert_eq!(outcome.held_deletions, 12);
    assert!(!device.note(&id(1)).deleted);

    // Changed since: that one stays, whatever the answer is
    device.edit(&id(3), "Mine");
    account.pushes();
    device.act(|vault| crate::ui::operations::sync::apply_held_deletions(&mut vault.app).unwrap());
    assert!(device.note(&id(1)).deleted_elsewhere && device.note(&id(1)).deleted);
    assert!(!device.note(&id(3)).deleted);
    device.sync();
    assert!(account.is_gone("note", &id(1)));
    assert_eq!(account.note(&id(3)).unwrap().content, "Mine");
}

/// The server keeps no version of what it has, so once the note is replaced there, nobody has the
/// text that the user chose against.
#[test]
fn what_a_conflict_is_settled_against_is_in_the_history_of_every_device() {
    for choice in [Choice::Mine, Choice::Servers] {
        let account = Account::new();
        let (device, other) = (account.device(), account.device());
        device.write(&id(1), "First");
        device.sync();
        other.sync();
        other.retype(&id(1), "Theirs");
        other.sync();
        device.retype(&id(1), "Mine");
        device.sync();
        assert!(!device.history_texts(&id(1)).contains("Theirs"));
        device.settle(&id(1), choice);
        for each in [&device, &other, &device] {
            each.sync();
        }
        let against = if choice == Choice::Mine { "Theirs" } else { "Mine" };
        for each in [&device, &other] {
            assert!(each.history_texts(&id(1)).contains(against), "{choice:?}: {against} in {:?}", each.all_texts());
            assert_eq!(each.history(&id(1)).len(), 1, "{choice:?}");
        }
    }
}

/// The deletion was built on it, so the server is behind what is known here. It must neither end
/// the question nor have the note go up again.
#[test]
fn a_state_from_before_a_deletion_that_waits_for_the_user_changes_nothing() {
    for is_first in [true, false] {
        let (account, device) = many(12);
        let first = account.head("note", &id(1)).unwrap();
        device.edit(&id(1), "Newer");
        device.sync();
        let old = if is_first { first } else { account.head("note", &id(1)).unwrap() };
        for number in 1..=12 {
            account.delete_there(&id(number));
        }
        assert_eq!(device.sync().held_deletions, 12);
        account.server.seen();

        let deletion = account.head("note", &id(1)).unwrap();
        account.plant(old);
        assert_eq!(device.sync().held_deletions, 12);
        assert_eq!(account.pushes().concat(), []);
        assert!(!device.is_unsent(&id(1)));

        account.plant(deletion);
        device.act(|vault| crate::ui::operations::sync::apply_held_deletions(&mut vault.app).unwrap());
        device.sync();
        assert!(device.note(&id(1)).deleted_elsewhere && account.is_gone("note", &id(1)));
    }
}

#[test]
fn deletions_that_the_user_refuses_are_undone_there() {
    let (account, device) = many(12);
    let gone: Vec<String> = (1..=12).map(|number| account.delete_there(&id(number))).collect();
    device.sync();
    device.act(|vault| crate::ui::operations::sync::refuse_held_deletions(&mut vault.app).unwrap());
    device.sync();
    for number in 1..=12 {
        let there = account.note(&id(number)).unwrap();
        assert!(!there.deleted && there.hash_chain.contains(&gone[number as usize - 1]));
        assert_eq!(device.note(&id(number)).content, "One");
    }
}

#[test]
fn a_note_comes_back_over_a_deletion_that_both_sides_had() {
    let (account, device, id) = shared("One");
    device.purge(&id);
    device.sync();
    let Some(Body::Deletion(gone)) = account.body("note", &id) else { panic!() };
    account.put_note(note_body(&id, "Back", &[&token("n"), &gone.content_hash]));
    device.sync();
    assert_eq!(device.text(&id), "Back");
    assert!(device.sealed().deletion(ItemKind::Note, &id).unwrap().is_none());
}

#[test]
fn a_note_in_the_bin_keeps_its_days_there_only_for_the_same_stay() {
    let days = |device: &Device, id: &str| -> Option<String> {
        device.conn().query_row("SELECT remote_deleted_at FROM notes WHERE id = ?1", [id], |row| row.get(0)).unwrap()
    };
    let (account, device, id) = shared("One");
    account.change_there(&id, |note| {
        note.deleted = true;
        note.deleted_at = Some(LONG_AGO.parse().unwrap());
    });
    device.sync();
    let first = days(&device, &id).expect("its days start when it comes, not when the server says");
    assert!(device.find(&id).is_some());

    device.wait(Duration::days(20));
    account.change_there(&id, |note| note.pinned = true);
    device.sync();
    assert_eq!(days(&device, &id), Some(first.clone()));

    account.change_there(&id, |note| note.deleted_at = Some("2020-02-01T00:00:00Z".parse().unwrap()));
    device.sync();
    assert_ne!(days(&device, &id), Some(first));
}

// ---------------------------------------------------------------- Versions

#[test]
fn a_version_is_stored_even_before_its_note_and_outlives_a_stop() {
    let account = Account::new();
    let device = account.device();
    account.put_version(version_body(&id(9), &id(1), "Older", &token("v")));
    device.sync();
    assert_eq!(device.count("note_versions"), 0);
    account.put_note(note_body(&id(1), "One", &[&token("a")]));
    device.sync();
    assert_eq!(device.history(&id(1))[0].content, "Older");
    assert_eq!(device.count("waiting_versions"), 0);
    account.pushes();
    device.sync();
    assert!(account.pushes().is_empty());
}

#[test]
fn a_version_under_the_id_of_another_leaves_both_and_that_one_goes_up_under_a_new_id() {
    let (account, device, note) = shared("One");
    let own = version_body(&id(9), &note, "Mine", &token("m"));
    account.put_version(own);
    device.sync();
    device.conn().execute("UPDATE note_versions SET pushed = 0", []).unwrap();
    account.server.vault(&account.on_server, |vault| vault.lose("version", &id(9)));
    account.put_version(version_body(&id(9), &note, "Theirs", &token("t")));
    device.sync();
    assert_eq!(device.history_texts(&note), ["Mine".to_string(), "Theirs".to_string()].into());
    let there = account.server.vault(&account.on_server, |vault| vault.all().iter().filter(|item| item.kind == "version").count());
    assert_eq!(there, 2);
}

#[test]
fn a_version_of_a_note_that_is_gone_goes_with_the_deletion() {
    let (account, device, note) = shared("One");
    device.purge(&note);
    device.sync();
    account.put_version(version_body(&id(9), &note, "Older", &token("v")));
    let head = account.head("note", &note).unwrap();
    account.plant(head);
    device.sync();
    assert_eq!((device.count("note_versions"), device.count("waiting_versions")), (0, 0));
}

// ---------------------------------------------------------------- Searches

#[test]
fn a_search_is_stored_replaced_and_deleted() {
    let account = Account::new();
    let device = account.device();
    account.put_search(search_body(&id(5), "First", LONG_AGO, &[&token("a")]));
    device.sync();
    assert_eq!(device.search_names(), ["First".to_string()].into());
    account.put_search(search_body(&id(5), "Second", LONG_AGO, &[&token("b"), &token("a")]));
    device.sync();
    assert_eq!(device.search_names(), ["Second".to_string()].into());
    account.put_deletion(ItemKind::Search, &id(5), &[&token("d"), &token("b"), &token("a")]);
    device.sync();
    assert!(device.search_names().is_empty());
    account.put_search(search_body(&id(5), "Again", LONG_AGO, &[&token("e"), &token("d")]));
    device.sync();
    assert_eq!(device.search_names(), ["Again".to_string()].into());
    assert!(account.pushes().is_empty());
}

// ---------------------------------------------------------------- What can't be verified

#[test]
fn an_item_that_doesn_t_open_is_recorded_until_a_good_one_comes_and_the_rest_is_stored() {
    let (account, device, id_) = shared("One");
    let there = account.change_there(&id_, |note| note.content = "Two".to_string());
    let good = account.head("note", &id_).unwrap();
    // Another item's data under this one's name
    let other = account.put_note(note_body(&id(2), "Another", &[&token("o")]));
    account.plant(WireItem { data: other.data, ..good.clone() });

    let outcome = device.sync();
    assert_eq!(outcome.unverified.iter().map(|item| (item.id.as_str(), item.rev.as_deref())).collect::<Vec<_>>(), [(id_.as_str(), Some(good.rev.as_str()))]);
    assert_eq!((device.text(&id_), device.text(&id(2))), ("One".to_string(), "Another".to_string()));
    assert_eq!(device.sync().unverified.len(), 1, "it's told until it's over");

    account.plant(good);
    assert!(device.sync().unverified.is_empty());
    assert_eq!(device.token(&id_), there.content_hash);
}

#[test]
fn an_entry_without_a_name_is_counted() {
    let (account, device, _) = shared("One");
    account.server.after(|seen, answer| {
        if !seen.is("POST sync/pull") {
            return answer;
        }
        let mut page = answer.value();
        page["items"].as_array_mut().unwrap().push(json!({ "kind": 5 }));
        Answer::json(page)
    });
    let outcome = device.sync();
    assert_eq!(outcome.nameless, 1);
}

#[test]
fn an_item_that_can_t_be_stored_doesn_t_keep_the_others_from_coming() {
    let (account, device, first) = shared("One");
    account.change_there(&first, |note| note.content = "Two".to_string());
    account.put_note(note_body(&id(2), "Another", &[&token("o")]));
    device.conn().execute_batch(&format!(
        "CREATE TRIGGER broken BEFORE UPDATE ON notes WHEN new.id = '{first}' BEGIN SELECT RAISE(ABORT, 'broken'); END"
    )).unwrap();
    let outcome = device.sync();
    assert_eq!(outcome.unverified.iter().map(|item| item.reason.as_str()).collect::<Vec<_>>(), ["notStored"]);
    assert_eq!((device.text(&first), device.text(&id(2))), ("One".to_string(), "Another".to_string()));
}

/// What is wrong with the database itself ends the sync, wherever in a page, and so does a kill.
#[test]
fn a_page_is_stored_whole_or_not_at_all() {
    let (account, device, _) = shared("One");
    account.put_note(note_body(&id(2), "Small", &[&token("s")]));
    account.put_note(note_body(&id(3), &"Too much for the disk. ".repeat(100_000), &[&token("b")]));
    let (notes, cursor) = (device.count("notes"), device.sealed().device().unwrap().unwrap().cursor);
    let pages: i64 = device.conn().query_row("PRAGMA page_count", [], |row| row.get(0)).unwrap();
    let limit = |pages: i64| device.conn().query_row(&format!("PRAGMA max_page_count = {pages}"), [], |row| row.get::<_, i64>(0)).unwrap();
    limit(pages + 100);
    assert!(device.try_sync().stopped.is_some());
    assert_eq!(device.count("notes"), notes, "the small one came first");
    assert_eq!(device.sealed().device().unwrap().unwrap().cursor, cursor);

    limit(1_000_000);
    device.sync();
    assert_eq!(device.count("notes"), notes + 2);
}

// ---------------------------------------------------------------- The cursor

fn cursors(account: &Account) -> Vec<String> {
    account.server.seen().iter().filter(|seen| seen.is("POST sync/pull"))
        .map(|seen| seen.json()["cursor"].as_str().unwrap().to_string())
        .collect()
}

/// Have the server give a page of one item at a time.
fn small_pages(account: &Account) -> Arc<AtomicUsize> {
    let pages = Arc::new(AtomicUsize::new(0));
    let (server, on_server, counted) = (account.server.clone(), account.on_server.clone(), pages.clone());
    account.server.before(move |seen| {
        if !seen.is("POST sync/pull") {
            return None;
        }
        counted.fetch_add(1, Ordering::SeqCst);
        let cursor = seen.json()["cursor"].as_str().unwrap().to_string();
        let from: usize = cursor.strip_prefix("p").map_or(0, |at| at.parse().unwrap());
        let all = server.vault(&on_server, |vault| vault.all());
        let next = (from + 1).min(all.len());
        Some(Answer::json(json!({
            "items": all[from.min(next)..next], "nextCursor": format!("p{next}"), "hasMore": next < all.len(), "remaining": all.len() - next,
            "inboxCount": 0,
        })))
    });
    pages
}

#[test]
fn an_interrupted_pull_goes_on_from_the_last_page_it_stored() {
    let account = Account::new();
    let device = account.device();
    for number in 1..=4 {
        account.put_note(note_body(&id(number), "There", &[&token("a")]));
    }
    let pages = small_pages(&account);
    let cancelled = device.link.cancelled.clone();
    device.start(|start| {
        let outcome = crate::sealed_sync::sync_sealed(start, &mut |_, _| {
            if pages.load(Ordering::SeqCst) == 2 {
                cancelled.store(true, Ordering::SeqCst);
            }
        });
        assert_eq!(outcome.stopped.unwrap().reason, StopReason::Locked);
    });
    assert_eq!(device.count("notes"), 2);
    assert_eq!(device.sealed().device().unwrap().unwrap().last_full_pull, None, "it didn't get to the end");
    device.link.cancelled.store(false, Ordering::SeqCst);
    account.server.seen();
    device.sync();
    assert_eq!(cursors(&account), ["p2", "p3"]);
    assert_eq!(device.count("notes"), 4);
    assert!(device.sealed().device().unwrap().unwrap().last_full_pull.is_some());
}

#[test]
fn a_server_that_goes_round_in_circles_or_has_no_end_makes_no_sense() {
    // The same cursor, two that alternate, and always another
    for turn in [1usize, 2, usize::MAX] {
        let account = Account::new();
        let device = account.device();
        let mut page = 0usize;
        account.server.before(move |seen| {
            if !seen.is("POST sync/pull") {
                return None;
            }
            page += 1;
            Some(Answer::json(json!({
                "items": vec![json!({ "kind": "other", "id": "x" }); 400], "nextCursor": format!("c{}", page % turn), "hasMore": true, "remaining": 5, "inboxCount": 0,
            })))
        });
        assert_eq!(device.stops_for(), Some(StopReason::UnreadableReply));
        assert!(account.server.seen().len() < if turn < 3 { 6 } else { 40 });
    }
}

#[test]
fn every_30_days_a_pull_from_the_beginning_finds_what_was_missed() {
    let (account, device, _) = shared("One");
    account.put_note(note_body(&id(2), "Missed", &[&token("m")]));
    let place = account.server.vault(&account.on_server, |vault| vault.all().len());
    device.sealed().set_cursor(Some(&format!("v2.1.{place}"))).unwrap();
    device.sync();
    assert!(device.find(&id(2)).is_none());
    device.wait(Duration::days(29));
    device.sync();
    assert!(device.find(&id(2)).is_none());

    device.wait(Duration::days(2));
    account.server.seen();
    device.sync();
    assert_eq!(cursors(&account)[0], "");
    assert_eq!(device.text(&id(2)), "Missed");
    device.sync();
    assert_ne!(cursors(&account)[0], "", "once is enough");
}

#[test]
fn a_pull_from_the_beginning_sends_nothing_that_the_server_merely_lacks() {
    let (account, device, id) = shared("One");
    account.server.vault(&account.on_server, |vault| vault.lose("note", &id));
    device.wait(Duration::days(31));
    account.pushes();
    device.sync();
    assert!(account.pushes().is_empty());
    assert_eq!(device.text(&id), "One");
}

// ---------------------------------------------------------------- With the user at work

#[test]
fn an_edit_that_is_made_as_the_page_comes_counts_as_this_device_s_side() {
    let (account, device, id) = shared("One");
    account.change_there(&id, |note| note.content = "Two".to_string());
    let edited = id.clone();
    device.once_answered(&account.server, "POST sync/pull", move |vault| save(vault, &edited, "Mine"));
    device.sync();
    Device::at_no_points();
    device.sync();
    assert_eq!((device.text(&id), device.conflict_text(&id)), ("Mine".to_string(), Some("Two".to_string())));
}

/// Restoring a backup in another window does that, while a sync is at any page.
#[test]
fn a_full_pull_that_is_begun_during_a_pull_isn_t_forgotten() {
    for nth in 0..12 {
        let account = Account::new();
        let device = account.device();
        for number in 1..=3 {
            account.put_note(note_body(&id(number), "There", &[&token("a")]));
        }
        device.sync();
        // Only a pull from the beginning brings this one back
        device.conn().execute("DELETE FROM notes WHERE id = ?1", [id(1)]).unwrap();
        account.put_note(note_body(&id(4), "New", &[&token("b")]));
        let (vault, mut passed) = (device.vault.clone(), 0);
        Device::at_points(move |_| {
            if passed == nth {
                crate::repository::sealed::SealedSyncRepository::new(vault.borrow().conn()).begin_full_pull().unwrap();
            }
            passed += 1;
        });
        device.sync();
        Device::at_no_points();
        device.sync();
        assert!(device.find(&id(1)).is_some(), "at {nth}");
        assert!(!device.sealed().device().unwrap().unwrap().is_pulling_all, "at {nth}");
    }
}

#[test]
fn a_bad_copy_in_the_answer_to_a_push_is_settled_by_a_good_one_in_the_pull() {
    let (account, device, id) = shared("One");
    account.change_there(&id, |note| note.content = "Theirs".to_string());
    device.edit(&id, "Mine");
    let data = account.put_note(note_body(&super::device::id(7), "Other", &[&token("o")])).data;
    account.server.after(move |seen, answer| {
        let mut reply = answer.value();
        if !seen.is("POST sync/push") || reply["rejected"][0]["head"].is_null() {
            return answer;
        }
        reply["rejected"][0]["head"]["data"] = json!(data);
        Answer::json(reply)
    });
    let outcome = device.sync();
    assert_eq!(device.conflict_text(&id).as_deref(), Some("Theirs"), "the pull brought it");
    assert!(outcome.unverified.is_empty(), "{:?}", outcome.unverified);
    assert!(device.sync().unverified.is_empty());
}

/// How much a server may send goes by what it says is left, which is another number then.
#[test]
fn a_full_pull_that_is_begun_during_a_small_one_isn_t_too_long() {
    const PAGES: usize = 21;
    let account = Account::new();
    let device = account.device();
    device.sync();
    device.sealed().set_cursor(Some("end")).unwrap();
    account.server.before(move |seen| {
        if !seen.is("POST sync/pull") {
            return None;
        }
        let (count, next, left) = match seen.json()["cursor"].as_str().unwrap() {
            "end" => (1, "end".to_string(), 0),
            cursor => {
                let page = cursor.strip_prefix('c').map_or(1, |page| page.parse::<usize>().unwrap() + 1);
                (500, format!("c{page}"), (PAGES - page) * 500)
            }
        };
        Some(Answer::json(json!({
            "items": vec![json!({ "kind": "other", "id": "x" }); count], "nextCursor": next, "hasMore": left > 0, "remaining": left, "inboxCount": 0,
        })))
    });
    device.once_answered(&account.server, "POST sync/pull", |vault| {
        crate::repository::sealed::SealedSyncRepository::new(vault.conn()).begin_full_pull().unwrap();
    });
    account.server.seen();
    device.sync();
    Device::at_no_points();
    assert_eq!(cursors(&account).len(), 1 + PAGES);
    assert!(!device.sealed().device().unwrap().unwrap().is_pulling_all);
}

#[test]
fn a_search_under_the_same_token_is_taken_if_it_says_something_else() {
    let account = Account::new();
    let device = account.device();
    let search = device.save_search("Here");
    device.sync();
    let Some(Body::Search(body)) = account.body("search", &search) else { panic!() };
    account.put_search(body.clone());
    assert_eq!(device.sync().pulled, 0);
    account.put_search(crate::sealed_body::SearchBody { name: "There".to_string(), ..body });
    device.sync();
    assert_eq!(device.search_names(), ["There".to_string()].into());
    assert_eq!(account.pushes().len(), 1, "only the first time");
}

#[test]
fn the_versions_of_a_note_that_the_server_lost_go_up_again() {
    let account = Account::new();
    let device = account.device();
    device.write(&id(1), "First");
    device.edit(&id(1), "Second");
    device.sync();
    let version = device.history(&id(1))[0].version_key.clone();
    assert!(account.head("version", &version).is_some());
    account.server.vault(&account.on_server, |vault| vault.lose("version", &version));
    account.put_note(note_body(&id(1), "Another branch", &[&token("x")]));
    assert!(device.sync().lost_by_server.contains(&id(1)));
    assert!(account.head("version", &version).is_some());
}

#[test]
fn a_note_in_a_conflict_waits_though_the_server_was_put_back() {
    let account = Account::new();
    let device = account.device();
    device.write(&id(1), "First");
    device.sync();
    let before = account.head("note", &id(1)).unwrap();
    device.edit(&id(1), "Second");
    device.sync();
    account.change_there(&id(1), |note| note.content = "Theirs".to_string());
    device.retype(&id(1), "Mine");
    device.sync();
    let stored = device.keep();
    account.plant(before);
    account.server.seen();
    device.sync();
    assert_eq!(device.conflict_text(&id(1)).as_deref(), Some("Theirs"));
    assert!(stored.is_same_but_for(&device.keep(), &["sealed_sync", "sync_metadata"]));
    assert_eq!(account.server.seen().iter().filter(|seen| seen.is("POST sync/pull")).count(), 1);
}

#[test]
fn a_deletion_that_is_held_back_makes_no_more_rounds() {
    let account = Account::new();
    let device = account.device();
    device.write(&id(1), "First");
    device.sync();
    device.purge(&id(1));
    // So that the pull brings it
    account.server.vault(&account.on_server, |vault| {
        let note = vault.held("note", &id(1)).unwrap().clone();
        vault.plant(note);
    });
    account.server.before(|seen| seen.is("POST sync/push").then(|| Answer::refused(413)));
    account.server.seen();
    device.sync();
    assert_eq!(account.server.seen().iter().filter(|seen| seen.is("POST sync/pull")).count(), 1);
    assert_eq!(device.sealed().held_back().unwrap().len(), 1);
}

#[test]
fn a_pull_from_the_beginning_forgets_what_the_server_sent_but_not_what_it_did_with_a_push() {
    let (_account, device, _) = shared("One");
    let reasons = ["noHead", "contradiction", "unreadable"];
    for (number, reason) in (50..).zip(reasons) {
        device.sealed().report_unverified(ItemKind::Note, &id(number), None, reason).unwrap();
    }
    device.sealed().begin_full_pull().unwrap();
    let left: Vec<_> = device.sealed().unverified().unwrap().into_iter().map(|item| item.reason).collect();
    assert_eq!(left, reasons[..2]);
}

/// The rest is a number, which stays until a pull from the beginning finds them all again.
#[test]
fn a_thousand_items_that_cannot_be_verified_are_recorded() {
    let account = Account::new();
    let device = account.device();
    let good = account.put_note(note_body(&id(1), "One", &[&token("a")]));
    device.sync();
    for number in 0..1_003 {
        account.plant(WireItem { id: id(1_000 + number), ..good.clone() });
    }
    for _ in 0..2 {
        let outcome = device.sync();
        assert_eq!((outcome.unverified.len(), outcome.unrecorded), (1_000, 3));
    }

    // One that has a record keeps it up to date
    let recorded = device.sealed().unverified().unwrap()[0].id.clone();
    assert!(device.sealed().report_unverified(ItemKind::Note, &recorded, None, "unreadable").unwrap());
    assert!(!device.sealed().report_unverified(ItemKind::Note, &id(9_000), None, "unreadable").unwrap());
    assert_eq!(device.sealed().unverified().unwrap()[0].reason, "unreadable");

    account.server.vault(&account.on_server, |vault| {
        for number in 0..1_003 {
            vault.lose("note", &id(1_000 + number));
        }
    });
    device.sealed().begin_full_pull().unwrap();
    let outcome = device.sync();
    assert_eq!((outcome.unverified.len(), outcome.unrecorded), (0, 0));
}

#[test]
fn a_file_goes_at_the_end_of_the_sync_once_nothing_names_it() {
    let account = Account::new();
    let device = account.device();
    for number in [1, 2, 3] {
        device.write(&id(number), "One");
    }
    let alone = device.attach(&id(1), "alone");
    let shared = device.attach(&id(1), "shared");
    let named_later = device.attach(&id(1), "named later");
    let files = device.note(&id(1)).attachments;
    let name = move |vault: &mut Vault, note: &str, file: usize| {
        let file = files[file].clone();
        vault.change(note, move |note| note.attachments.push(file));
    };
    device.act(|vault| name(vault, &id(2), 1));
    device.sync();
    account.delete_there(&id(1));
    device.sync();
    device.wait(Duration::days(31));

    // It ends when the note is gone and the files aren't looked for yet
    let (cancelled, vault) = (device.link.cancelled.clone(), device.vault.clone());
    let waiting = move || {
        vault.borrow().conn().query_row("SELECT EXISTS (SELECT 1 FROM freed_files)", [], |row| row.get::<_, bool>(0)).unwrap()
    };
    let is_waiting = waiting.clone();
    Device::at_points(move |_| {
        if is_waiting() {
            cancelled.store(true, Ordering::SeqCst);
        }
    });
    device.try_sync();
    device.link.cancelled.store(false, Ordering::SeqCst);
    assert!(device.find(&id(1)).is_none());
    assert!(device.files().is_held(&alone).unwrap());

    // While they're looked for, another note comes to name one
    let vault = device.vault.clone();
    let mut act = Some(name);
    Device::at_points(move |point| {
        if let Some(name) = act.take_if(|_| point == Point::BeforeStoring) {
            name(&mut vault.borrow_mut(), &id(3), 2);
        }
    });
    device.start(|start| remove_freed(&mut Run::start(start).unwrap())).unwrap();
    Device::at_no_points();
    assert!(device.files().is_held(&alone).unwrap(), "they wait, as it may have been any of them");
    device.sync();
    assert_eq!(device.count("freed_files"), 0);
    let held = [&alone, &shared, &named_later].map(|file| device.files().is_held(file).unwrap());
    assert_eq!(held, [false, true, true]);
}

#[test]
fn a_good_copy_settles_no_push_that_went_wrong() {
    let (account, device, note) = shared("One");
    device.edit(&note, "Mine");
    for reason in ["noHead", "contradiction", "unreadable"] {
        device.sealed().forget_unverified(ItemKind::Note, &note).unwrap();
        device.sealed().report_unverified(ItemKind::Note, &note, None, reason).unwrap();
        // Nothing gets through but the pull, which brings the note
        account.server.before(|seen| seen.is("POST sync/push").then(|| Answer::refused(503)));
        account.server.vault(&account.on_server, |vault| {
            let there = vault.held("note", &note).unwrap().clone();
            vault.plant(there);
        });
        let left = device.try_sync().unverified.len();
        assert_eq!(left, (reason != "unreadable") as usize, "{reason}");
        account.server.behave();
    }
    device.sealed().report_unverified(ItemKind::Note, &note, None, "noHead").unwrap();
    assert!(device.sync().unverified.is_empty(), "it went up");
}

#[test]
fn the_server_s_side_is_kept_with_the_parent_that_it_names() {
    let (account, device, note) = shared("One");
    let mut theirs = account.note(&note).unwrap();
    // After many saves while it went up, that isn't the next one in its chain
    theirs.hash_chain = vec![token("theirs"), token("accepted")];
    theirs.hash_chain.push(theirs.content_hash.clone());
    theirs.content_hash = token("theirs");
    theirs.parent_hash = Some(token("parent"));
    theirs.content = "Theirs".to_string();
    account.put_note(theirs);
    device.edit(&note, "Mine");
    device.sync();
    device.settle(&note, Choice::Servers);
    let kept = device.note(&note);
    assert_eq!((kept.content.as_str(), kept.content_hash, kept.parent_hash), ("Theirs", Some(token("theirs")), Some(token("parent"))));
    assert!(!device.is_unsent(&note));
}

/// In a pull from the beginning this device deletes a note just before its versions come, which
/// then wait for it. The sync is cut off, and the user makes the note again from a file.
#[test]
fn versions_that_wait_for_a_note_that_was_made_again_here_go_into_its_history() {
    let mut have_waited = 0;
    for nth in 0..30 {
        let account = Account::new();
        let device = Rc::new(account.device());
        let waiting = || -> i64 {
            device.conn().query_row("SELECT COUNT(*) FROM waiting_versions", [], |row| row.get(0)).unwrap()
        };
        device.write(&id(1), "First");
        device.edit(&id(1), "Second");
        device.sync();
        let (at_work, mut passed) = (device.clone(), 0);
        Device::at_points(move |_| {
            passed += 1;
            if passed == nth + 1 {
                at_work.purge(&id(1));
            }
            if passed == nth + 3 {
                at_work.link.cancelled.store(true, Ordering::SeqCst);
            }
        });
        device.start(|start| sync_sealed(Start { is_full: true, ..start }, &mut |_, _| {}));
        Device::at_no_points();
        device.link.cancelled.store(false, Ordering::SeqCst);
        let has_waited = waiting() > 0;
        have_waited += has_waited as usize;
        if device.find(&id(1)).is_none() {
            device.write(&id(1), "Again");
        }
        device.sync();
        assert_eq!(waiting(), 0, "deleted at point {nth}");
        assert!(!has_waited || device.history_texts(&id(1)).contains("First"), "deleted at point {nth}");
    }
    assert!(have_waited > 0);
}
