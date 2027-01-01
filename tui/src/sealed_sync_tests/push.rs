//! What this device has that goes up, and what it does with the answers.

use std::collections::BTreeSet;
use std::rc::Rc;

use chrono::Duration;
use serde_json::json;

use super::device::{bin, file_body, id, note_body, save, search_body, version_body, Account, Device, LONG_AGO};
use super::server::{Answer, Seen, WireItem};
use crate::change_tests::vault::{token, Choice};
use crate::repository::sealed::{ItemKind, SealedSyncRepository};
use crate::repository::{SavedSearchRepository, VersionReason};
use crate::sealed_body::Body;
use crate::sealed_sync::run::{Point, StopReason};
use crate::ui::operations::sync::NoteAsOpened;

fn new() -> (Account, Device) {
    let account = Account::new();
    let device = account.device();
    (account, device)
}

fn shared(text: &str) -> (Account, Device, String) {
    let (account, device) = new();
    device.write(&id(1), text);
    device.sync();
    account.server.seen();
    (account, device, id(1))
}

/// A server that was put back to an older state, or lacks a note that nobody has touched since. That it goes
/// up again is no edit: another device's deletion that comes first takes it, unless it was edited.
#[test]
fn what_goes_up_again_unchanged_gives_way_to_a_deletion() {
    for (is_behind, is_edited) in [(true, false), (true, true), (false, false), (false, true)] {
        let (account, device, note) = shared("First");
        let search = device.save_search("Search");
        device.sync();
        let earlier = [account.head("note", &note).unwrap(), account.head("search", &search).unwrap()];
        let tokens = |device: &Device| [device.token(&note), device.searches().held(&search, &device.key).unwrap().unwrap().token];
        let first = tokens(&device);
        device.edit(&note, "Second");
        device.searches().put_forward(&search, &device.key).unwrap();
        device.sync();

        account.server.vault(&account.on_server, |vault| {
            vault.lose("note", &note);
            vault.lose("search", &search);
        });
        if is_behind {
            earlier.into_iter().for_each(|item| account.plant(item));
        } else {
            // It finds that out as it sends a version
            keep_version(&device, &note);
        }
        // The connection ends as the note itself is to go up
        let has_note = |seen: &Seen| seen.json()["items"].as_array().is_some_and(|items| items.iter().any(|item| item["kind"] == "note"));
        account.server.before(move |seen| (seen.is("POST sync/push") && has_note(seen)).then(Answer::lost));
        device.try_sync();
        account.server.behave();
        assert!(device.is_unsent(&note), "behind: {is_behind}");
        if is_edited {
            device.edit(&note, "Third");
            device.searches().put_forward(&search, &device.key).unwrap();
        }
        account.put_deletion(ItemKind::Note, &note, &[&token("gone"), &first[0]]);
        account.put_deletion(ItemKind::Search, &search, &[&token("gone"), &first[1]]);
        device.sync();
        assert_eq!(account.is_gone("note", &note), !is_edited, "behind: {is_behind}");
        assert_eq!(device.note(&note).deleted, !is_edited, "behind: {is_behind}");
        if is_behind {
            assert_eq!(account.is_gone("search", &search), !is_edited);
        }
    }
}

/// The deletion wins all the same. But the server had that very text, and whoever deleted the note never
/// saw it, so its user is told, once.
#[test]
fn what_the_server_had_taken_and_lost_is_told_if_a_deletion_takes_it() {
    for (was_taken, is_binned) in [(true, false), (true, true), (false, false)] {
        let (account, device, note) = shared("First");
        let earlier = account.head("note", &note).unwrap();
        device.edit(&note, "Second");
        device.sync();
        if !was_taken {
            // As from a backup: nobody knows whether this server ever had it
            device.conn().execute("UPDATE notes SET accepted_token = NULL", []).unwrap();
        }
        account.server.vault(&account.on_server, |vault| vault.lose("note", &note));
        let first = account.open(&earlier).map(|body| match body { Body::Note(body) => body.content_hash, _ => panic!() }).unwrap();
        account.plant(earlier);
        account.server.before(|seen| seen.is("POST sync/push").then(Answer::lost));
        assert!(device.try_sync().lost_by_server.is_empty(), "it goes up again");
        account.server.behave();
        if is_binned {
            device.bin(&note);
        }
        account.put_deletion(ItemKind::Note, &note, &[&token("gone"), &first]);
        let outcome = device.sync();
        assert_eq!(outcome.lost_by_server.contains(&note), was_taken, "taken: {was_taken}, binned: {is_binned}");
        assert!(account.is_gone("note", &note) && device.note(&note).deleted);
        assert_eq!(device.text(&note), "Second");
        assert!(device.sync().lost_by_server.is_empty());
    }
}

/// Once the server has it, it's an item like any other.
#[test]
fn what_has_gone_up_is_not_lacked_any_more() {
    for takes_another in [false, true] {
        let (account, device, note) = shared("First");
        let search = device.save_search("Search");
        device.sync();
        account.server.vault(&account.on_server, |vault| {
            vault.lose("note", &note);
            vault.lose("search", &search);
        });
        device.conn().execute("UPDATE notes SET accepted_token = NULL", []).unwrap();
        device.conn().execute("UPDATE saved_searches SET sync_hash = NULL", []).unwrap();
        if takes_another {
            // Binned while it goes up, so that the server takes the state before that
            let (path, name, key, mut is_done) = (device.vault.borrow().path(), note.clone(), device.key, false);
            account.server.after(move |seen, answer| {
                if seen.is("POST sync/push") && !std::mem::replace(&mut is_done, true) {
                    let db = crate::db::Database::open_another(&path, crate::test_support::database_password()).unwrap();
                    crate::repository::NoteRepository::new(db.connection()).delete(&name, &key).unwrap();
                }
                answer
            });
        }
        device.start(|start| crate::sealed_sync::sync_sealed(crate::sealed_sync::run::Start { is_full: true, ..start }, &mut |_, _| {}));
        account.server.behave();
        assert!(account.head("note", &note).is_some() && account.head("search", &search).is_some());
        assert_eq!(device.count("notes WHERE missing_hash IS NOT NULL") + device.count("saved_searches WHERE missing_hash IS NOT NULL"), 0);
        if !takes_another {
            device.bin(&note);
        }
        assert!(device.sealed().lacked_tokens(ItemKind::Note).unwrap().is_empty());
        if !takes_another {
            // One that doesn't name this state: the server has lost it since
            account.put_deletion(ItemKind::Note, &note, &[&token("gone")]);
            assert!(device.sync().lost_by_server.contains(&note));
        }
    }
}

/// The answer to the upload was lost, and never comes. A pull says as well that the server has it now.
#[test]
fn what_a_pull_brings_is_not_lacked_any_more() {
    for has_other_chain in [false, true] {
        let (account, device, note) = shared("First");
        let search = device.save_search("Search");
        device.sync();
        account.server.vault(&account.on_server, |vault| {
            vault.lose("note", &note);
            vault.lose("search", &search);
        });
        device.conn().execute("UPDATE notes SET accepted_token = NULL", []).unwrap();
        device.conn().execute("UPDATE saved_searches SET sync_hash = NULL", []).unwrap();
        let is_sent = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let was_sent = is_sent.clone();
        account.server.after(move |seen, answer| {
            if !seen.is("POST sync/push") {
                return answer;
            }
            was_sent.store(true, std::sync::atomic::Ordering::SeqCst);
            Answer::lost()
        });
        // Nor does the same sync get to another pull
        account.server.before(move |seen| (seen.is("POST sync/pull") && is_sent.load(std::sync::atomic::Ordering::SeqCst)).then(|| Answer::refused(503)));
        device.start(|start| crate::sealed_sync::sync_sealed(crate::sealed_sync::run::Start { is_full: true, ..start }, &mut |_, _| {}));
        let marked = || ["notes", "saved_searches"].map(|table| device.count(&format!("{table} WHERE needs_sync = 1 AND missing_hash IS NOT NULL")));
        assert_eq!(marked(), [1, 1]);
        account.server.before(|_| None);
        if has_other_chain {
            let mut body = account.note(&note).unwrap();
            body.hash_chain.push(token("other"));
            account.put_note(body);
        }
        for _ in 0..3 {
            device.try_sync();
        }
        assert!(account.head("note", &note).is_some() && account.head("search", &search).is_some(), "both arrived");
        assert_eq!((marked(), device.count("notes WHERE needs_sync = 1")), ([0, 0], 0), "another chain: {has_other_chain}");
        device.bin(&note);
        assert!(device.sealed().lacked_tokens(ItemKind::Note).unwrap().is_empty(), "another chain: {has_other_chain}");
    }
}

/// An edit that waited already stays one as the server turns out to be behind.
#[test]
fn an_edit_of_what_goes_up_again_outlives_a_deletion() {
    let (account, device, note) = shared("First");
    let search = device.save_search("Search");
    device.sync();
    let earlier = [account.head("note", &note).unwrap(), account.head("search", &search).unwrap()];
    let edit = |text: &str| {
        device.edit(&note, text);
        device.searches().put_forward(&search, &device.key).unwrap();
    };
    let first = [device.token(&note), device.searches().held(&search, &device.key).unwrap().unwrap().token];
    edit("Second");
    device.sync();
    edit("Third");
    account.server.vault(&account.on_server, |vault| {
        vault.lose("note", &note);
        vault.lose("search", &search);
    });
    earlier.into_iter().for_each(|item| account.plant(item));
    account.server.before(|seen| seen.is("POST sync/push").then(Answer::lost));
    device.try_sync();
    account.server.behave();
    assert_eq!(device.searches().held(&search, &device.key).unwrap().unwrap().accepted.as_ref(), Some(&first[1]), "it knows that the server is behind");
    account.put_deletion(ItemKind::Note, &note, &[&token("gone"), &first[0]]);
    account.put_deletion(ItemKind::Search, &search, &[&token("gone"), &first[1]]);
    device.sync();
    assert_eq!(account.note(&note).unwrap().content, "Third");
    assert!(!account.is_gone("search", &search) && device.search_names().contains("Search"));
}

/// It was open in the editor as another device's state came, so the user is to choose. From then on it
/// waits for that, whatever else comes: a deletion doesn't take it away.
#[test]
fn what_goes_up_again_unchanged_waits_for_the_user_like_any_other_in_a_conflict() {
    let (account, device, note) = shared("First");
    account.server.vault(&account.on_server, |vault| vault.lose("note", &note));
    keep_version(&device, &note);
    account.server.before(|seen| (seen.is("POST sync/push") && seen.json()["items"][0]["kind"] == "note").then(Answer::lost));
    device.try_sync();
    account.server.behave();
    assert!(device.is_unsent(&note));
    device.link.gate.set_open_note(Some(NoteAsOpened::new(&note, None)));
    account.put_note(note_body(&note, "Theirs", &[&token("theirs")]));
    device.sync();
    assert_eq!(device.conflict_text(&note).as_deref(), Some("Theirs"));
    device.link.gate.set_open_note(None);
    account.put_deletion(ItemKind::Note, &note, &[&token("gone"), &token("theirs")]);
    device.sync();
    assert!(device.conflict(&note).unwrap().is_deletion() && !device.note(&note).deleted, "the user is still to choose, now about the deletion");
    assert_eq!(device.text(&note), "First");
}

/// The server was put back to an older state, and another device edited that one before this device's
/// went up. Nobody has edited it here, so theirs is taken, and the text that only this device has is kept.
#[test]
fn what_goes_up_again_unchanged_is_kept_when_another_takes_its_place() {
    for is_binned in [false, true] {
        let (account, device, note) = shared("First");
        let earlier = account.head("note", &note).unwrap();
        device.edit(&note, "Second");
        device.sync();
        account.server.vault(&account.on_server, |vault| vault.lose("note", &note));
        account.plant(earlier);
        account.server.before(|seen| seen.is("POST sync/push").then(Answer::lost));
        device.try_sync();
        account.server.behave();
        assert!(device.is_unsent(&note));
        if is_binned {
            device.bin(&note);
        }
        account.change_there(&note, |body| body.content = "Third".to_string());
        let outcome = device.sync();
        if is_binned {
            // That is something the user did, as with any other note in the bin
            assert_eq!(device.conflict_text(&note).as_deref(), Some("Third"));
            assert_eq!(device.text(&note), "Second");
            continue;
        }
        assert!(outcome.conflicts.is_empty());
        assert!(outcome.lost_by_server.is_empty(), "it lacked that one before");
        assert_eq!(device.text(&note), "Third");
        assert!(device.history_texts(&note).contains("Second"));
        assert!(account.version_texts().contains("Second"));
    }
}

fn keep_version(device: &Device, id: &str) {
    device.versions().create_version(&device.note(id), super::device::long_ago(), VersionReason::Sync, &device.key).unwrap();
}

fn names(items: &[WireItem]) -> Vec<String> {
    items.iter().map(|item| format!("{}{} {}", if item.gone { "no " } else { "" }, item.kind, item.id)).collect()
}

fn searches_there(account: &Account) -> BTreeSet<String> {
    account.server.vault(&account.on_server, |vault| vault.all()).iter()
        .filter_map(|item| match account.open(item) {
            Some(Body::Search(search)) => Some(search.name),
            _ => None,
        })
        .collect()
}

// ---------------------------------------------------------------- What goes up, and in which order

#[test]
fn a_new_note_and_search_go_up_once_and_come_to_another_device() {
    let (account, device) = new();
    device.write(&id(1), "One");
    device.save_search("Work");
    let outcome = device.sync();
    assert_eq!((outcome.pushed, outcome.pushed_notes), (2, 1));
    assert!(!device.is_unsent(&id(1)));
    assert_eq!(device.notes().accepted_token(&id(1)).unwrap(), Some(device.token(&id(1))));
    account.pushes();
    assert_eq!(device.sync().pushed, 0);
    assert!(account.pushes().is_empty());

    let other = account.device();
    other.sync();
    assert_eq!(other.text(&id(1)), "One");
    assert_eq!(other.search_names(), ["Work".to_string()].into());
    assert_eq!(other.token(&id(1)), device.token(&id(1)));
}

#[test]
fn deletions_go_first_by_themselves_then_notes_with_their_versions_then_searches() {
    let (account, device) = new();
    for number in 1..=3 {
        device.write(&id(number), "One");
    }
    device.sync();
    account.pushes();
    device.purge(&id(1));
    keep_version(&device, &id(2));
    device.edit(&id(2), "Two");
    keep_version(&device, &id(3));
    let search = device.save_search("Work");
    device.sync();
    let pushes: Vec<Vec<String>> = account.pushes().iter().map(|items| names(items)).collect();
    let version = |note: &str| {
        let own = device.history(note);
        format!("version {}", own[0].version_key)
    };
    assert_eq!(pushes, [
        vec![format!("no note {}", id(1))],
        vec![format!("note {}", id(2)), version(&id(2)), version(&id(3))],
        vec![format!("search {search}")],
    ]);
}

#[test]
fn a_note_made_and_deleted_before_any_sync_leaves_only_its_deletion() {
    let (account, device) = new();
    device.write(&id(1), "One");
    device.purge(&id(1));
    device.sync();
    assert_eq!(names(&account.pushes().concat()), [format!("no note {}", id(1))]);
}

#[test]
fn a_deletion_of_what_no_other_device_can_have_is_settled_here() {
    let (account, device) = new();
    device.write("not-a-uuid", "One");
    device.purge("not-a-uuid");
    device.sync();
    assert!(account.pushes().is_empty());
    assert!(device.sealed().deletion(ItemKind::Note, "not-a-uuid").unwrap().unwrap().sent);
}

#[test]
fn a_version_goes_by_its_own_mark_and_one_for_this_device_alone_never_does() {
    let (account, device, note) = shared("One");
    keep_version(&device, &note);
    device.conn().execute(
        "INSERT INTO note_versions (version_key, note_id, version, created_at, synced_at, content, tags, attachments, reason, pushed)
         SELECT ?1 || ':local:1', ?1, 1, created_at, created_at, content, tags, attachments, 'edit', 0 FROM notes WHERE id = ?1",
        [&note],
    ).unwrap();
    device.sync();
    assert_eq!(account.pushes().concat().iter().filter(|item| item.kind == "version").count(), 1);
    assert!(!device.is_unsent(&note));
}

#[test]
fn a_version_waits_for_a_note_that_the_server_doesn_t_have() {
    let (account, device) = new();
    device.write(&id(1), "Too large");
    keep_version(&device, &id(1));
    account.server.before(|seen| {
        let is_note = |item: &WireItem| item.kind == "note";
        (seen.is("POST sync/push") && seen.items().iter().any(is_note)).then(|| Answer::refused(413))
    });
    device.sync();
    device.sync();
    // Beside its note once, as that was still to be taken, and not by itself since
    let versions = account.pushes().iter().filter(|items| items.iter().all(|item| item.kind == "version")).count();
    assert_eq!(versions, 1);
    account.server.behave();
    device.wait(Duration::days(1));
    device.sync();
    assert_eq!(account.version_texts(), ["Too large".to_string()].into());
}

#[test]
fn a_version_under_an_id_that_another_device_took_goes_up_under_a_new_one() {
    let (account, device, note) = shared("One");
    keep_version(&device, &note);
    let key = device.history(&note)[0].version_key.clone();
    account.put_version(version_body(&key, &note, "Theirs", &token("t")));
    device.sync();
    assert_eq!(account.version_texts(), ["One".to_string(), "Theirs".to_string()].into());
    assert_eq!(device.history_texts(&note), ["One".to_string(), "Theirs".to_string()].into());
    assert_eq!(device.count("note_versions WHERE pushed = 0"), 0);
}

// ---------------------------------------------------------------- Changed while it goes up

#[test]
fn a_note_changed_while_it_goes_up_is_accepted_as_it_was_sent_and_its_change_follows() {
    let (account, device, note) = shared("One");
    device.edit(&note, "Two");
    let sent = device.token(&note);
    let edited = note.clone();
    device.once_answered(&account.server, "POST sync/push", move |vault| save(vault, &edited, "Three"));
    let outcome = device.sync();
    Device::at_no_points();
    assert_eq!(outcome.pushed_notes, 1);
    assert_eq!(device.notes().accepted_token(&note).unwrap(), Some(sent.clone()));
    assert!(device.is_unsent(&note));
    device.sync();
    let there = account.note(&note).unwrap();
    assert_eq!((there.content.as_str(), there.hash_chain.contains(&sent)), ("Three", true));
    assert!(!device.is_unsent(&note));
}

/// Worked out again, a chain that was cut can differ, and every device has the one that was sent.
#[test]
fn an_accepted_note_keeps_the_chain_that_it_was_sent_with() {
    let (account, device, note) = shared("One");
    device.edit(&note, "Two");
    let id = note.clone();
    device.once_answered(&account.server, "POST sync/push", move |vault| {
        for save in 0..60 {
            vault.change(&id, |note| note.content = format!("Save {save}"));
        }
    });
    device.sync();
    device.sync();
    assert!(!device.is_unsent(&note));
    let there = account.note(&note).unwrap();
    assert_eq!((there.content.as_str(), there.hash_chain.len()), ("Save 59", 50));
    let here = device.note(&note);
    assert_eq!((here.hash_chain, here.parent_hash), (Some(there.hash_chain), there.parent_hash));

    let other = account.device();
    other.sync();
    assert_eq!(other.note(&note).hash_chain, device.note(&note).hash_chain);
}

#[test]
fn a_search_deleted_while_it_goes_up_is_deleted_there_too() {
    let (account, device) = new();
    let search = device.save_search("One");
    let other = account.device();
    let deleted = search.clone();
    device.once_answered(&account.server, "POST sync/push", move |vault| {
        SavedSearchRepository::new(vault.conn()).delete(&deleted, &vault.key).unwrap();
    });
    device.sync();
    Device::at_no_points();
    assert!(device.searches().held(&search, &device.key).unwrap().unwrap().is_unsent);
    other.sync();
    assert_eq!(other.search_names().len(), 1);
    device.sync();
    other.sync();
    assert!(other.search_names().is_empty());
}

#[test]
fn a_note_binned_while_an_edit_goes_up_is_only_binned_once_that_is_accepted() {
    let (account, device, note) = shared("One");
    device.edit(&note, "Two");
    let binned = note.clone();
    device.once_answered(&account.server, "POST sync/push", move |vault| bin(vault, &binned));
    device.sync();
    Device::at_no_points();
    assert!(device.note(&note).only_binned);
    // So another device's deletion takes it along
    account.delete_there(&note);
    device.sync();
    assert!(account.is_gone("note", &note));

    // Pinned as well, it is more than that
    let (account, device, note) = shared("One");
    device.edit(&note, "Two");
    let binned = note.clone();
    device.once_answered(&account.server, "POST sync/push", move |vault| {
        vault.press(&binned, 'p');
        bin(vault, &binned);
    });
    device.sync();
    assert!(!device.note(&note).only_binned);
}

#[test]
fn a_note_deleted_for_good_while_it_goes_up_is_deleted_there_too() {
    let (account, device, note) = shared("One");
    device.edit(&note, "Two");
    device.once_answered(&account.server, "POST sync/push", |vault| {
        let notes = vault.notes();
        notes.delete(&id(1), &vault.key).unwrap();
        notes.empty_trash(&vault.key).unwrap();
    });
    device.sync();
    Device::at_no_points();
    device.sync();
    assert!(account.is_gone("note", &note));
    assert!(device.is_deleted_for_good(&note));
}

#[test]
fn a_note_that_an_import_brings_back_while_its_deletion_goes_up_follows_on_top_of_it() {
    let (account, device, note) = shared("One");
    device.purge(&note);
    device.once_answered(&account.server, "POST sync/push", |vault| {
        vault.import(crate::change_tests::vault::Vault::in_file(&id(1), json!({ "content": "Back" })), crate::export::ImportStrategy::Newer);
    });
    device.sync();
    Device::at_no_points();
    device.sync();
    assert_eq!(account.note(&note).unwrap().content, "Back");
    assert_eq!(device.text(&note), "Back");
    assert!(!device.is_unsent(&note));
}

// ---------------------------------------------------------------- Deletions

#[test]
fn a_deletion_gives_way_to_a_change_made_elsewhere_since() {
    let (account, device, note) = shared("One");
    account.change_there(&note, |body| body.content = "Two".to_string());
    device.purge(&note);
    device.sync();
    assert_eq!(device.text(&note), "Two");
    assert!(device.sealed().deletion(ItemKind::Note, &note).unwrap().is_none());
}

#[test]
fn a_deletion_is_over_if_another_device_deleted_it_too_and_takes_that_one_s_place() {
    let (account, device, note) = shared("One");
    let gone = account.delete_there(&note);
    device.purge(&note);
    device.sync();
    let own = device.sealed().deletion(ItemKind::Note, &note).unwrap().unwrap();
    assert_eq!((own.sent, own.token, own.hash_chain.unwrap()[0].clone()), (true, Some(gone.clone()), gone));
    account.pushes();
    device.sync();
    assert!(account.pushes().is_empty());
}

#[test]
fn a_deletion_goes_again_on_top_of_a_state_that_the_server_was_put_back_to() {
    let (account, device, note) = shared("One");
    let old = account.head("note", &note).unwrap();
    device.purge(&note);
    device.sync();
    assert!(account.is_gone("note", &note));
    account.plant(old);
    device.sync();
    assert!(account.is_gone("note", &note));
    assert!(device.is_deleted_for_good(&note));
}

#[test]
fn a_deleted_search_is_deleted_there() {
    let (account, device) = new();
    let search = device.save_search("Work");
    device.sync();
    let other = account.device();
    other.sync();
    device.searches().delete(&search, &device.key).unwrap();
    device.sync();
    other.sync();
    assert!(other.search_names().is_empty());
    assert!(searches_there(&account).iter().all(|_| account.body("search", &search).is_some()));
    account.pushes();
    device.sync();
    other.sync();
    assert!(account.pushes().is_empty());
}

// ---------------------------------------------------------------- Refused for what the server has

#[test]
fn a_refused_push_becomes_a_conflict_with_what_both_were_built_on() {
    let (account, device, note) = shared("One");
    keep_version(&device, &note);
    device.sync();
    // The history here is lost, so it's the server that knows it
    device.conn().execute("DELETE FROM note_versions", []).unwrap();
    device.edit(&note, "Mine");
    account.change_there(&note, |body| body.content = "Theirs".to_string());
    // Before any pull has brought it
    let outcome = device.sync();
    assert!(outcome.conflicts.contains(&note));
    let conflict = device.conflict(&note).unwrap();
    assert_eq!(conflict.ancestor_content.map(|text| device.decrypt(&text)), Some("One".to_string()));
    assert_eq!(device.conflict_text(&note).as_deref(), Some("Theirs"));
    device.settle(&note, Choice::Both);
    device.sync();
    let other = account.device();
    other.sync();
    let texts: BTreeSet<String> = other.notes().list(false, &other.key).unwrap().into_iter().map(|note| note.content).collect();
    assert_eq!(texts, ["Mine".to_string(), "Theirs".to_string()].into());
}

#[test]
fn an_ancestor_of_another_note_or_that_only_one_side_knows_is_none() {
    for (its_note, its_token) in [(id(2), "a"), (id(1), "x")] {
        let (account, device) = new();
        account.put_note(note_body(&id(1), "One", &[&token("a")]));
        device.sync();
        device.retype(&id(1), "Mine");
        account.put_note(note_body(&id(1), "Theirs", &[&token("b"), &token("a")]));
        let lie = account.put_version(version_body(&id(9), &its_note, "Not it", &token(its_token)));
        account.server.vault(&account.on_server, |vault| vault.lose("version", &id(9)));
        account.server.after(move |seen, answer| {
            let mut reply = answer.value();
            if !seen.is("POST sync/push") || reply["rejected"].as_array().is_none_or(|all| all.is_empty()) {
                return answer;
            }
            reply["rejected"][0]["ancestor"] = json!(WireItem { note_id: Some(id(1)), ..lie.clone() });
            Answer::json(reply)
        });
        device.sync();
        assert_eq!(device.conflict_text(&id(1)).as_deref(), Some("Theirs"));
        assert!(device.conflict(&id(1)).unwrap().ancestor_hash.is_none());
    }
}

#[test]
fn the_versions_of_a_note_in_a_conflict_go_up() {
    let (account, device, note) = shared("One");
    keep_version(&device, &note);
    device.edit(&note, "Mine");
    account.change_there(&note, |body| body.content = "Theirs".to_string());
    device.sync();
    device.sync();
    assert!(device.conflict(&note).is_some());
    assert_eq!(account.version_texts(), ["One".to_string()].into());
}

#[test]
fn a_note_that_was_deleted_elsewhere_comes_back_with_its_versions() {
    let (account, device, note) = shared("One");
    keep_version(&device, &note);
    device.sync();
    assert_eq!(account.version_texts().len(), 1);
    account.delete_there(&note);
    account.server.vault(&account.on_server, |vault| {
        for item in vault.all().into_iter().filter(|item| item.kind == "version") {
            vault.lose("version", &item.id);
        }
    });
    device.edit(&note, "Mine");
    device.sync();
    assert_eq!(account.note(&note).unwrap().content, "Mine");
    assert_eq!(account.version_texts(), ["One".to_string()].into());
}

/// Leave the server's copies out of what it answers to pushes of this many items or more.
fn without_heads(account: &Account, at_least: usize) {
    account.server.after(move |seen, answer| {
        if !seen.is("POST sync/push") || seen.items().len() < at_least {
            return answer;
        }
        let mut reply = answer.value();
        for rejection in reply["rejected"].as_array_mut().unwrap() {
            let left = rejection.as_object_mut().unwrap();
            left.remove("head");
            left.remove("ancestor");
        }
        Answer::json(reply)
    });
}

#[test]
fn what_is_refused_without_saying_for_what_goes_by_itself_once() {
    let (account, device) = new();
    for number in 1..=3 {
        device.write(&id(number), "One");
    }
    device.sync();
    for number in 1..=3 {
        account.change_there(&id(number), |body| body.content = "Theirs".to_string());
        device.retype(&id(number), "Mine");
    }
    without_heads(&account, 2);
    account.pushes();
    let outcome = device.sync();
    assert_eq!(outcome.conflicts.len(), 3);
    assert_eq!(account.pushes().iter().map(Vec::len).collect::<Vec<_>>(), [3, 1, 1, 1]);
}

#[test]
fn what_is_never_said_for_what_is_told_and_doesn_t_go_round() {
    let (account, device, note) = shared("One");
    account.change_there(&note, |body| body.content = "Theirs".to_string());
    device.edit(&note, "Mine");
    without_heads(&account, 1);
    // Nor does the pull bring it
    let place = account.server.vault(&account.on_server, |vault| vault.all().len() + 1);
    device.sealed().set_cursor(Some(&format!("v2.1.{place}"))).unwrap();
    let outcome = device.sync();
    assert_eq!(account.pushes().len(), 2);
    assert_eq!(outcome.unverified.iter().map(|item| item.reason.as_str()).collect::<Vec<_>>(), ["noHead"]);
    assert!(device.is_unsent(&note));

    // It's over once there is nothing left to send
    account.server.behave();
    device.sync();
    device.settle(&note, Choice::Servers);
    assert!(device.sync().unverified.is_empty());
}

#[test]
fn a_server_that_refuses_what_was_built_on_its_own_copy_contradicts_itself() {
    let (account, device, note) = shared("One");
    device.retype(&note, "Mine");
    let head = account.head("note", &note).unwrap();
    let refused = head.clone();
    account.server.before(move |seen| {
        seen.is("POST sync/push").then(|| Answer::json(json!({
            "accepted": [], "rejected": [{ "kind": "note", "id": refused.id, "head": refused }], "skipped": [], "missingBlobs": [],
        })))
    });
    let outcome = device.sync();
    assert_eq!(account.pushes().len(), 1);
    assert_eq!(outcome.unverified.iter().map(|item| item.reason.as_str()).collect::<Vec<_>>(), ["contradiction"]);
    assert_eq!((device.text(&note).as_str(), device.conflict(&note).is_none()), ("Mine", true));
    account.server.behave();
    assert!(device.sync().unverified.is_empty());
    assert_eq!(account.note(&note).unwrap().content, "Mine");
}

#[test]
fn putting_this_device_s_copy_over_a_bad_one_names_that_until_it_is_taken() {
    let (account, device, note) = shared("One");
    let there = account.change_there(&note, |body| body.content = "Bad".to_string());
    let head = account.head("note", &note).unwrap();
    let other = account.put_note(note_body(&id(2), "Another", &[&token("o")]));
    account.plant(WireItem { data: other.data, ..head.clone() });
    device.edit(&note, "Mine");
    let outcome = device.sync();
    assert_eq!(outcome.unverified.len(), 1);
    assert_eq!(account.head("note", &note).unwrap().rev, head.rev, "nobody chose that yet");

    assert!(crate::sealed_sync::replace_with_own(device.conn(), &device.key, ItemKind::Note, &note).unwrap());
    assert!(device.is_unsent(&note));
    device.sync();
    let mine = account.note(&note).unwrap();
    assert_eq!(mine.content, "Mine");
    assert!(account.head("note", &note).unwrap().ancestors.contains(&head.rev));
    assert!(!mine.hash_chain.contains(&there.content_hash), "its token can't be known");
    assert!(device.sync().unverified.is_empty());
    // Another device takes it as a change
    let second = account.device();
    second.sync();
    assert_eq!(second.text(&note), "Mine");
}

// ---------------------------------------------------------------- Searches changed on both sides

#[test]
fn of_two_changes_to_a_search_the_later_wins_and_the_server_s_on_a_tie() {
    for (theirs, expected) in [("2020-01-01T00:00:00Z", "deleted"), ("2100-01-01T00:00:00Z", "There")] {
        let (account, device) = new();
        account.put_search(search_body(&id(5), "First", LONG_AGO, &[&token("a")]));
        device.sync();
        device.searches().delete(&id(5), &device.key).unwrap();
        account.put_search(search_body(&id(5), "There", theirs, &[&token("b"), &token("a")]));
        device.sync();
        let Some(Body::Search(there)) = account.body("search", &id(5)) else { panic!() };
        assert_eq!(if there.deleted { "deleted" } else { there.name.as_str() }, expected);
        assert_eq!(device.search_names().is_empty(), there.deleted);
        assert!(there.hash_chain.contains(&token("b")), "it goes on from the side it won over");
        account.pushes();
        device.sync();
        assert!(account.pushes().is_empty());
    }
    let (account, device) = new();
    account.put_search(search_body(&id(5), "First", LONG_AGO, &[&token("a")]));
    device.sync();
    device.conn().execute("UPDATE saved_searches SET needs_sync = 1, content_hash = ?1, hash_chain = ?2", [
        token("m"), json!([token("m"), token("a")]).to_string(),
    ]).unwrap();
    account.put_search(search_body(&id(5), "Same time", LONG_AGO, &[&token("b"), &token("a")]));
    device.sync();
    assert_eq!(device.search_names(), ["Same time".to_string()].into());
}

// ---------------------------------------------------------------- No answer

#[test]
fn a_push_whose_answer_never_comes_is_sent_again_with_the_same_tokens() {
    type Kind = (&'static str, fn(&Device));
    let kinds: [Kind; 4] = [
        ("note", |device| device.edit(&id(1), "Two")),
        ("version", |device| keep_version(device, &id(1))),
        ("search", |device| { device.save_search("Work"); }),
        ("deletion", |device| device.purge(&id(1))),
    ];
    let ends: [(fn() -> Answer, StopReason); 3] = [
        (Answer::lost, StopReason::Offline),
        (|| Answer::refused(500), StopReason::ServerError),
        (|| Answer::json(json!({ "accepted": 5 })), StopReason::UnreadableReply),
    ];
    for (kind, change) in kinds {
        for (end, reason) in ends {
            let (account, device, _) = shared("One");
            change(&device);
            // The server did it all the same
            account.server.after(move |seen, answer| if seen.is("POST sync/push") { end() } else { answer });
            let outcome = device.try_sync();
            assert_eq!(outcome.stopped.map(|stop| stop.reason), Some(reason), "{kind}");
            assert!(outcome.has_pulled);
            let first = account.pushes();
            account.server.behave();
            device.sync();
            // But for what the pull has brought
            let revs: BTreeSet<&String> = first[0].iter().map(|item| &item.rev).collect();
            assert!(account.pushes().concat().iter().all(|item| revs.contains(&item.rev)), "{kind}");
            assert_eq!(device.count("notes WHERE needs_sync = 1"), 0);
            assert_eq!(device.count("note_versions WHERE pushed = 0"), 0);
            assert_eq!(device.count("saved_searches WHERE needs_sync = 1"), 0);
            assert_eq!(device.count("note_deletions WHERE synced = 0"), 0);
            assert_eq!(device.count("note_sync_metadata WHERE last_sync_status = 'conflict'"), 0, "{kind}");
        }
    }
}

#[test]
fn a_push_that_ends_early_is_the_last_of_its_sync_and_the_pull_still_runs() {
    let (account, device, note) = shared("One");
    account.put_note(note_body(&id(2), "There", &[&token("a")]));
    device.edit(&note, "Mine");
    device.save_search("Work");
    account.server.before(|seen| seen.is("POST sync/push").then(|| Answer { retry_after: Some(7), ..Answer::refused(503) }));
    let outcome = device.try_sync();
    let stop = outcome.stopped.unwrap();
    assert_eq!((stop.reason, stop.retry_after), (StopReason::Busy, Some(std::time::Duration::from_secs(7))));
    assert_eq!((account.pushes().len(), outcome.has_pulled), (1, true));
    assert_eq!(device.text(&id(2)), "There");
}

// ---------------------------------------------------------------- A full account

#[test]
fn a_full_account_still_takes_deletions_first_and_is_still_pulled() {
    let (account, device, note) = shared("One");
    account.put_note(note_body(&id(3), "There", &[&token("a")]));
    device.purge(&note);
    device.write(&id(2), "New");
    device.save_search("Work");
    account.server.store().is_full = true;
    let outcome = device.try_sync();
    assert_eq!(outcome.stopped.unwrap().reason, StopReason::OverQuota);
    assert!(account.is_gone("note", &note));
    assert_eq!(device.text(&id(3)), "There");
    assert!(device.is_unsent(&id(2)));
    assert!(outcome.held_back.is_empty());
    account.server.store().is_full = false;
    device.sync();
    assert_eq!(account.note(&id(2)).unwrap().content, "New");
}

// ---------------------------------------------------------------- Held back

fn is_push(seen: &Seen) -> bool {
    seen.is("POST sync/push")
}

#[test]
fn an_item_refused_by_itself_waits_a_day_or_for_a_change_and_stops_nothing_else() {
    for (is_bad, reason) in [(true, "bad_request"), (false, "too_large")] {
        let (account, device) = new();
        for number in 1..=7 {
            device.write(&id(number), "One");
        }
        let refuse = move |item: &WireItem| item.id == id(5);
        if is_bad {
            account.server.store().is_bad = Box::new(refuse);
        } else {
            account.server.before(move |seen| (is_push(seen) && seen.items().iter().any(refuse)).then(|| Answer::refused(413)));
        }
        let outcome = device.sync();
        assert_eq!(outcome.pushed, 6);
        let held = &outcome.held_back;
        assert_eq!((held.len(), held[0].id.clone(), held[0].reason.as_str()), (1, id(5), reason));
        assert_eq!(held[0].token, Some(device.token(&id(5))));

        account.pushes();
        assert_eq!(device.sync().held_back.len(), 1);
        device.wait(Duration::hours(23));
        device.sync();
        assert!(account.pushes().is_empty());
        device.wait(Duration::hours(1));
        device.sync();
        assert!(!account.pushes().is_empty());

        account.server.behave();
        account.server.store().is_bad = Box::new(|_| false);
        device.edit(&id(5), "Changed");
        assert!(device.sync().held_back.is_empty());
        assert_eq!(account.note(&id(5)).unwrap().content, "Changed");
    }
}

#[test]
fn a_server_that_calls_everything_bad_says_nothing_about_any_of_it() {
    let (account, device) = new();
    for number in 1..=3 {
        device.write(&id(number), "One");
    }
    device.save_search("Work");
    account.put_note(note_body(&id(9), "There", &[&token("a")]));
    account.server.store().is_bad = Box::new(|_| true);
    for _ in 0..2 {
        let outcome = device.try_sync();
        assert_eq!(outcome.stopped.unwrap().reason, StopReason::UnreadableReply);
        assert!(outcome.has_pulled && outcome.held_back.is_empty());
    }
    assert_eq!(device.text(&id(9)), "There");
    account.server.store().is_bad = Box::new(|_| false);
    assert_eq!(device.sync().pushed, 4);

    // Nor if the push then ends for another reason
    device.edit(&id(1), "Two");
    device.edit(&id(2), "Two");
    device.save_search("Another");
    let mut singles = 0;
    account.server.before(move |seen| is_push(seen).then(|| {
        singles += (seen.items().len() == 1) as usize;
        Answer::refused(if singles > 2 { 500 } else { 400 })
    }));
    let outcome = device.try_sync();
    assert!(outcome.stopped.is_some() && outcome.held_back.is_empty(), "{:?}", outcome.held_back);
}

#[test]
fn deletions_that_are_all_called_bad_are_judged_by_the_answer_to_something_else() {
    let (account, device) = new();
    for number in 1..=4 {
        device.write(&id(number), "One");
    }
    device.sync();
    for number in 1..=3 {
        device.purge(&id(number));
    }
    device.edit(&id(4), "Two");
    account.server.store().is_bad = Box::new(|item| item.gone);
    let outcome = device.sync();
    assert_eq!(outcome.held_back.len(), 3);
    assert_eq!(account.note(&id(4)).unwrap().content, "Two");

    // With nothing else to judge it by, or nothing that it takes, none of them is to blame
    for has_more in [false, true] {
        device.wait(Duration::days(2));
        if has_more {
            device.edit(&id(4), "Three");
        }
        device.conn().execute("DELETE FROM held_back_items", []).unwrap();
        account.server.store().is_bad = Box::new(|_| true);
        let outcome = device.try_sync();
        assert_eq!(outcome.stopped.unwrap().reason, StopReason::UnreadableReply);
        assert!(outcome.has_pulled && outcome.held_back.is_empty());
    }
    account.server.store().is_bad = Box::new(|_| false);
    device.sync();
    assert!((1..=3).all(|number| account.is_gone("note", &id(number))));
}

#[test]
fn one_item_that_is_called_bad_is_held_back_once_the_pull_is_answered() {
    let (account, device) = new();
    device.write(&id(1), "One");
    account.server.store().is_bad = Box::new(|_| true);
    assert_eq!(device.sync().held_back.len(), 1);
    // And forgotten with the note
    device.conn().execute("DELETE FROM notes", []).unwrap();
    assert!(device.sync().held_back.is_empty());
}

#[test]
fn what_no_client_could_read_is_held_back_before_it_is_sent() {
    let (account, device) = new();
    device.write(&id(1), "One");
    device.write(&id(2), "Two");
    device.conn().execute("UPDATE notes SET tags = 'damaged' WHERE id = ?1", [id(1)]).unwrap();
    let outcome = device.sync();
    assert_eq!(outcome.held_back.iter().map(|item| (item.id.clone(), item.reason.as_str())).collect::<Vec<_>>(), [(id(1), "tags")]);
    assert_eq!(names(&account.pushes().concat()), [format!("note {}", id(2))]);
}

// ---------------------------------------------------------------- A version of a note that isn't there

#[test]
fn a_skipped_version_of_a_note_that_the_server_lost_brings_the_note_back() {
    let (account, device, note) = shared("One");
    keep_version(&device, &note);
    account.server.vault(&account.on_server, |vault| vault.lose("note", &note));
    device.sync();
    assert_eq!(account.note(&note).unwrap().content, "One");
    assert_eq!(account.note(&note).unwrap().content_hash, device.token(&note), "as it was");
    assert_eq!(account.version_texts().len(), 1);
    assert!(!device.is_unsent(&note));
}

/// The note is to go up again as it is, and its versions with it. Then another device's deletion is
/// there first: the server skips them again, and is right to. Nobody had edited the note, so it's gone.
#[test]
fn a_version_skipped_with_a_note_that_goes_up_again_is_no_contradiction() {
    let (account, device, note) = shared("One");
    keep_version(&device, &note);
    account.server.vault(&account.on_server, |vault| vault.lose("note", &note));
    let account = std::rc::Rc::new(account);
    let (there, vault, id) = (account.clone(), device.vault.clone(), note.clone());
    let mut is_deleted = false;
    Device::at_points(move |_| {
        let stored = vault.borrow().note(&id);
        if !is_deleted && stored.needs_sync {
            is_deleted = true;
            there.put_deletion(ItemKind::Note, &id, &[&token("gone"), &stored.content_hash.unwrap()]);
        }
    });
    let outcome = device.sync();
    Device::at_no_points();
    assert!(outcome.unverified.is_empty(), "{:?}", outcome.unverified);
    device.sync();
    assert!(account.is_gone("note", &note) && account.version_texts().is_empty());
    assert!(device.note(&note).deleted);
}

/// The server has taken nothing of the note, so nothing counts as taken until it has it again.
#[test]
fn a_note_that_the_server_lost_has_no_accepted_token_until_it_is_there_again() {
    let (account, device, note) = shared("One");
    keep_version(&device, &note);
    account.server.vault(&account.on_server, |vault| vault.lose("note", &note));
    let mut pushes = 0;
    account.server.before(move |seen| {
        pushes += seen.is("POST sync/push") as usize;
        (seen.is("POST sync/push") && pushes == 2).then(|| Answer::refused(503))
    });
    device.try_sync();
    assert!(account.note(&note).is_none() && device.is_unsent(&note));
    assert_eq!(device.note(&note).accepted_token, None);
    account.server.behave();
    device.sync();
    assert_eq!(device.note(&note).accepted_token, Some(device.token(&note)));
}

#[test]
fn a_skipped_version_of_a_note_that_was_deleted_elsewhere_brings_nothing_back() {
    for is_pulled in [true, false] {
        let (account, device, note) = shared("One");
        keep_version(&device, &note);
        account.delete_there(&note);
        if !is_pulled {
            let place = account.server.vault(&account.on_server, |vault| vault.all().len() + 1);
            device.sealed().set_cursor(Some(&format!("v2.1.{place}"))).unwrap();
        }
        device.sync();
        assert!(account.is_gone("note", &note));
        if is_pulled {
            assert!(device.note(&note).deleted_elsewhere);
        }
        account.pushes();
        device.sync();
        assert!(account.pushes().concat().iter().all(|item| item.kind != "note"));
    }
}

#[test]
fn a_version_that_is_skipped_though_its_note_is_there_is_told_and_tried_again() {
    let (account, device, note) = shared("One");
    keep_version(&device, &note);
    let version = device.history(&note)[0].version_key.clone();
    let skipped = version.clone();
    account.server.before(move |seen| seen.is("POST sync/push").then(|| Answer::json(json!({
        "accepted": [], "rejected": [], "skipped": [{ "kind": "version", "id": skipped }], "missingBlobs": [],
    }))));
    for _ in 0..2 {
        account.server.seen();
        let outcome = device.sync();
        let told: Vec<_> = outcome.unverified.iter().map(|item| (item.kind, item.id.clone(), item.reason.as_str(), item.note_id.clone())).collect();
        assert_eq!(told, [(ItemKind::Version, version.clone(), "noHead", Some(note.clone()))]);
        let seen = account.server.seen();
        let count = |line: &str| seen.iter().filter(|seen| seen.is(line)).count();
        assert_eq!((count("GET items/note"), count("POST sync/push")), (1, 2), "asked for once, and sent once more");
        assert!(!device.is_unsent(&note));
    }

    account.server.behave();
    let outcome = device.sync();
    assert!(outcome.unverified.is_empty());
    assert!(account.head("version", &version).is_some());
}

#[test]
fn a_skipped_version_is_not_told_of_if_its_note_changed_or_is_in_the_bin() {
    // Changed while the server says for the second time that it skips the version
    let (account, device, note) = shared("One");
    keep_version(&device, &note);
    let version = device.history(&note)[0].version_key.clone();
    let skipped = Answer::json(json!({
        "accepted": [], "rejected": [], "skipped": [{ "kind": "version", "id": version }], "missingBlobs": [],
    }));
    let answer = skipped.clone();
    account.server.before(move |seen| seen.is("POST sync/push").then(|| answer.clone()));
    let (vault, changed, server) = (device.vault.clone(), note.clone(), account.server.clone());
    let mut pushes = 0;
    let mut is_done = false;
    Device::at_points(move |point| {
        pushes += server.seen().iter().filter(|seen| seen.is("POST sync/push")).count();
        if !is_done && pushes == 2 && point == Point::BeforeStoring {
            is_done = true;
            vault.borrow_mut().change(&changed, |note| note.content = "Two".to_string());
        }
    });
    let outcome = device.sync();
    Device::at_no_points();
    assert!(device.is_unsent(&note) && outcome.unverified.is_empty());

    // Told, and then the note is deleted elsewhere
    let (account, device, note) = shared("One");
    keep_version(&device, &note);
    let version = device.history(&note)[0].version_key.clone();
    account.server.before(move |seen| seen.is("POST sync/push").then(|| Answer::json(json!({
        "accepted": [], "rejected": [], "skipped": [{ "kind": "version", "id": version }], "missingBlobs": [],
    }))));
    assert_eq!(device.sync().unverified.len(), 1);
    account.delete_there(&note);
    let outcome = device.sync();
    assert!(device.note(&note).deleted_elsewhere && outcome.unverified.is_empty());
}

// ---------------------------------------------------------------- A list of files that may lack some

fn with_incomplete_list(there: impl FnOnce(&Account, &str)) -> (Account, Device, String) {
    let (account, device, note) = shared("One");
    there(&account, &note);
    device.edit(&note, "Mine");
    device.conn().execute("UPDATE notes SET attachments_complete = 0", []).unwrap();
    account.server.seen();
    (account, device, note)
}

fn asked_for_note(account: &Account) -> usize {
    account.server.seen().iter().filter(|seen| seen.is("GET items/note")).count()
}

#[test]
fn a_note_whose_list_may_lack_files_gets_them_from_the_server_before_it_goes() {
    let (account, device, note) = with_incomplete_list(|account, note| {
        let mut body = account.note(note).unwrap();
        body.attachments.push(file_body(&id(70), "theirs.txt"));
        account.put_note(body);
    });
    device.sync();
    assert_eq!(asked_for_note(&account), 1);
    let there = account.note(&note).unwrap();
    assert_eq!((there.content.as_str(), there.attachments[0].id.clone()), ("Mine", id(70)));
    assert_eq!(device.note(&note).attachments[0].filename, "theirs.txt");
}

#[test]
fn a_list_is_complete_as_it_is_if_the_server_has_no_such_note_or_only_its_deletion() {
    let lost = |account: &Account, note: &str| account.server.vault(&account.on_server, |vault| vault.lose("note", note));
    let gone = |account: &Account, note: &str| { account.delete_there(note); };
    for there in [&lost as &dyn Fn(&Account, &str), &gone] {
        let (account, device, note) = with_incomplete_list(there);
        device.sync();
        assert_eq!(asked_for_note(&account), 1);
        assert_eq!(account.note(&note).unwrap().content, "Mine");
        assert!(device.note(&note).attachments_complete);
    }
}

#[test]
fn the_rules_come_before_the_list_so_a_note_only_binned_goes_with_a_deletion_and_a_newer_side_is_a_conflict() {
    let (account, device, note) = shared("One");
    device.bin(&note);
    device.conn().execute("UPDATE notes SET attachments_complete = 0", []).unwrap();
    account.change_there(&note, |body| body.content = "Two".to_string());
    device.sync();
    assert_eq!((device.text(&note).as_str(), device.conflict(&note).is_none()), ("One", false), "binned here and changed there is for the user");

    let (account, device, note) = with_incomplete_list(|account, note| { account.change_there(note, |body| body.content = "Theirs".to_string()); });
    device.sync();
    assert_eq!(device.conflict_text(&note).as_deref(), Some("Theirs"));
    assert_eq!(account.note(&note).unwrap().content, "Theirs");

    let (account, device, note) = shared("One");
    account.delete_there(&note);
    device.bin(&note);
    device.conn().execute("UPDATE notes SET attachments_complete = 0", []).unwrap();
    device.sync();
    assert!(account.is_gone("note", &note) && device.note(&note).deleted_elsewhere);
}

#[test]
fn a_note_whose_list_can_t_be_completed_waits_and_is_named_and_the_others_go() {
    let (account, device, note) = with_incomplete_list(|_, _| {});
    device.write(&id(2), "Another");
    keep_version(&device, &note);
    account.server.before(|seen| seen.is("GET items/note").then(|| Answer::refused(500)));
    let outcome = device.try_sync();
    assert_eq!(outcome.stopped.unwrap().reason, StopReason::ServerError);
    assert!(outcome.has_pulled);
    assert_eq!(outcome.incomplete_lists, [note.clone()].into());
    assert_eq!(asked_for_note(&account), 1);
    assert_eq!((account.note(&note).unwrap().content.as_str(), account.note(&id(2)).unwrap().content.as_str()), ("One", "Another"));
    assert!(account.version_texts().is_empty(), "a version may name what the list lacks");
    account.server.behave();
    let outcome = device.sync();
    assert!(outcome.incomplete_lists.is_empty());
    assert_eq!(account.note(&note).unwrap().content, "Mine");
    assert_eq!(account.version_texts(), ["Mine".to_string(), "One".to_string()].into());
}

#[test]
fn the_tokens_that_go_up_are_those_the_store_knows_also_of_items_from_before_there_were_any() {
    let (account, device) = new();
    device.write(&id(1), "One");
    keep_version(&device, &id(1));
    device.save_search("Work");
    device.conn().execute_batch(
        "UPDATE notes SET content_hash = NULL, hash_chain = NULL, parent_hash = NULL;
         UPDATE note_versions SET content_hash = NULL; UPDATE saved_searches SET content_hash = NULL, hash_chain = NULL;
         INSERT INTO note_deletions (id, deleted_at, synced) VALUES ('20000000-0000-4000-8000-000000000044', '2020-01-01T00:00:00Z', 0);",
    ).unwrap();
    device.sync();
    for table in ["notes WHERE needs_sync = 1", "note_versions WHERE pushed = 0", "saved_searches WHERE needs_sync = 1", "note_deletions WHERE synced = 0"] {
        assert_eq!(device.count(table), 0, "{table}");
    }
    assert_eq!(account.note(&id(1)).unwrap().content_hash, device.token(&id(1)));
    assert!(SealedSyncRepository::new(device.conn()).held_back().unwrap().is_empty());
}

/// Whenever the user saves during a sync, the text goes up together with the one that it replaced.
/// If this device were lost after that, nobody would have the older one.
#[test]
fn a_text_saved_during_a_sync_goes_up_with_the_one_before_it() {
    for nth in 0..25 {
        let account = Account::new();
        let device = Rc::new(account.device());
        device.write(&id(1), "First");
        device.sync();
        device.act(|vault| vault.press(&id(1), 'p'));
        let (at_work, mut passed) = (device.clone(), 0);
        Device::at_points(move |_| {
            passed += 1;
            if passed == nth + 1 {
                at_work.edit(&id(1), "Second");
            }
        });
        device.sync();
        Device::at_no_points();
        let there = account.note(&id(1)).unwrap().content;
        assert!(there == "First" || account.version_texts().contains("First"), "at point {nth} the server has {there:?} and no more");
    }
}
