//! A backup is restored on a device that has joined. A note that the vault lacks is what it was
//! in the backup, and no edit. One that replaces another state here is a change, like an import.

use std::collections::BTreeSet;

use super::device::{id, long_ago, version_body, Account, Device};
use super::joining::vault::{join, old_device};
use crate::backup::{create_backup, restore_backup, BackupData, RestoreKeys, RestoreSummary};
use crate::change_tests::vault::{token, Choice, Vault};
use crate::crypto::CryptoService;
use crate::models::Note;
use crate::repository::note_version::VersionReason;
use crate::repository::sealed::ItemKind;
use crate::repository::SavedSearchRepository;

pub struct Saved {
    data: BackupData,
    key: [u8; 32],
}

pub fn back_up(device: &Device) -> Saved {
    crate::vault::store_local_envelope(device.conn(), &CryptoService::new(), &crate::test_support::made_up(), &device.key).unwrap();
    let vault = device.vault.borrow();
    Saved { data: create_backup(vault.app.db.as_ref().unwrap(), &device.key, None).unwrap(), key: device.key }
}

pub fn restore(device: &Device, saved: &Saved) {
    restored_from(device, saved);
}

fn restored_from(device: &Device, saved: &Saved) -> RestoreSummary {
    restore_into(&device.vault.borrow(), device.key, saved)
}

fn restore_into(vault: &Vault, key: [u8; 32], saved: &Saved) -> RestoreSummary {
    let mut keys = RestoreKeys::within(saved.key);
    keys.vault_key = key;
    let summary = restore_backup(vault.app.db.as_ref().unwrap(), &saved.data, &keys, None).unwrap();
    assert_eq!(summary.failed, 0);
    summary
}

/// A device with notes that are all in agreement with its account's.
fn with_notes(count: u32) -> (Account, Device) {
    let account = Account::new();
    let device = account.device();
    for number in 1..=count {
        device.write(&id(number), "As backed up");
    }
    device.sync();
    (account, device)
}

fn sent(account: &Account) -> BTreeSet<String> {
    account.pushes().concat().into_iter().filter(|item| item.kind == "note").map(|item| item.id).collect()
}

#[test]
fn a_restored_note_that_replaces_another_state_is_a_change() {
    let (account, device) = with_notes(3);
    let saved = back_up(&device);
    device.edit(&id(1), "Newer");
    device.act(|vault| vault.change(&id(2), |note| note.pinned = true));
    device.sync();
    let (before, untouched) = (device.token(&id(1)), device.token(&id(3)));
    account.server.seen();

    restore(&device, &saved);
    assert_eq!(device.text(&id(1)), "As backed up");
    assert!(device.is_unsent(&id(1)) && device.is_unsent(&id(2)));
    let note = device.note(&id(1));
    assert_eq!((note.parent_hash.as_deref(), note.accepted_token.as_deref()), (Some(&*before), Some(&*before)));
    assert_ne!(note.content_hash, Some(before));
    assert!(device.history_texts(&id(1)).contains("Newer"));
    assert!(device.history(&id(2)).is_empty(), "the history doesn't keep what is all that differs");
    assert_eq!(device.token(&id(3)), untouched);
    assert!(!device.is_unsent(&id(3)), "the same note makes no change");

    let outcome = device.sync();
    assert!(outcome.conflicts.is_empty());
    assert_eq!(sent(&account), [id(1), id(2)].into());
    let there = account.note(&id(1)).unwrap();
    assert_eq!(there.content, "As backed up");
    assert!(!account.note(&id(2)).unwrap().pinned);
    let other = account.device();
    other.sync();
    assert_eq!(other.text(&id(1)), "As backed up");
    assert!(other.history_texts(&id(1)).contains("Newer"));
    assert_eq!(device.text(&id(1)), "As backed up", "and it stays");
}

#[test]
fn a_restored_change_meets_what_happened_on_the_server_as_any_change_does() {
    let (account, device) = with_notes(3);
    let saved = back_up(&device);
    for number in 1..=2 {
        device.edit(&id(number), "Newer");
    }
    device.sync();
    account.change_there(&id(1), |note| note.content = "Theirs".to_string());
    account.delete_there(&id(2));
    account.delete_there(&id(3));

    restore(&device, &saved);
    device.sync();
    assert_eq!(device.text(&id(1)), "As backed up");
    assert_eq!(device.conflict_text(&id(1)).as_deref(), Some("Theirs"), "the user chooses");
    assert_eq!(account.note(&id(2)).unwrap().content, "As backed up", "a change outlives a deletion");
    assert!(device.note(&id(3)).deleted_elsewhere, "what isn't one doesn't");
    assert!(account.is_gone("note", &id(3)));
}

/// Nor if the note and the search were only waiting to go up because the server lacked them, as the
/// backup was made. Another device had uploaded them since, and deleted them.
#[test]
fn what_only_went_up_as_the_server_lacked_it_is_no_change_in_a_backup_either() {
    for (is_edited, is_binned, joins_later) in [(false, false, false), (true, false, false), (false, true, false), (false, false, true), (false, true, true)] {
        let (account, device) = with_notes(1);
        let search = device.save_search("As backed up");
        device.sync();
        let (of_note, of_search) = (device.token(&id(1)), device.searches().held(&search, &device.key).unwrap().unwrap().token);
        // A pull from the beginning finds that nobody has them, and then the connection ends
        device.conn().execute("UPDATE notes SET accepted_token = NULL", []).unwrap();
        device.conn().execute("UPDATE saved_searches SET sync_hash = NULL", []).unwrap();
        account.server.vault(&account.on_server, |vault| {
            vault.lose("note", &id(1));
            vault.lose("search", &search);
        });
        account.server.before(|seen| seen.is("POST sync/push").then(crate::sealed_sync_tests::server::Answer::lost));
        device.start(|start| crate::sealed_sync::sync_sealed(crate::sealed_sync::run::Start { is_full: true, ..start }, &mut |_, _| {}));
        account.server.behave();
        assert!(device.is_unsent(&id(1)));
        if is_edited {
            device.edit(&id(1), "Edited");
            device.searches().put_forward(&search, &device.key).unwrap();
        }
        if is_binned {
            device.bin(&id(1));
        }
        let of_notes = device.sealed().lacked_tokens(ItemKind::Note).unwrap();
        assert_eq!(of_notes.get(&id(1)), (!is_edited).then_some(&of_note), "binned: {is_binned}");
        let saved = back_up(&device);

        account.put_deletion(ItemKind::Note, &id(1), &[&token("gone"), &of_note]);
        account.put_deletion(ItemKind::Search, &search, &[&token("gone"), &of_search]);
        let other = if joins_later { old_device(&account) } else { account.device() };
        restore(&other, &saved);
        assert_eq!(other.is_unsent(&id(1)), is_edited || is_binned, "edited: {is_edited}, binned: {is_binned}, joins later: {joins_later}");
        if joins_later {
            other.conn().execute("UPDATE saved_searches SET needs_sync = 0, synced_at = modified_at", []).unwrap();
            join(&account, &other);
        }
        other.sync();
        let is_gone = (account.is_gone("note", &id(1)), account.is_gone("search", &search));
        assert_eq!(is_gone, (!is_edited, !is_edited), "edited: {is_edited}, binned: {is_binned}, joins later: {joins_later}");
        assert_eq!(other.note(&id(1)).deleted, !is_edited);
    }
}

#[test]
fn a_restored_note_that_was_deleted_for_good_here_comes_back_everywhere() {
    for is_told in [true, false] {
        let (account, device) = with_notes(2);
        let file = device.attach(&id(1), "a file");
        device.versions().create_version(&device.note(&id(1)), long_ago(), VersionReason::Sync, &device.key).unwrap();
        device.sync();
        let other = account.device();
        other.sync();
        let saved = back_up(&device);
        device.purge(&id(1));
        if is_told {
            device.sync();
            other.sync();
            assert!(account.is_gone("note", &id(1)));
        }

        restore(&device, &saved);
        assert!(device.is_unsent(&id(1)) && !device.is_deleted_for_good(&id(1)));
        assert_eq!(device.count("note_deletions"), 0, "it isn't deleted any more");
        device.sync();
        assert_eq!(account.note(&id(1)).unwrap().content, "As backed up", "told of the deletion: {is_told}");
        other.sync();
        assert_eq!(other.text(&id(1)), "As backed up");
        assert!(!other.note(&id(1)).deleted && other.conflict(&id(1)).is_none());
        assert_eq!(other.file_text(&file).as_deref(), Some("a file"));
        assert_eq!(other.history(&id(1)).len(), 1);
    }
}

/// In the bin with the revision of a deletion made on another device.
#[test]
fn a_restored_note_that_was_deleted_elsewhere_comes_back_everywhere() {
    let (account, device) = with_notes(1);
    let saved = back_up(&device);
    account.delete_there(&id(1));
    device.sync();
    assert!(device.note(&id(1)).deleted_elsewhere);
    let binned = back_up(&device);

    restore(&device, &saved);
    device.sync();
    assert!(!device.note(&id(1)).deleted);
    assert_eq!(account.note(&id(1)).unwrap().content, "As backed up");

    // The other way round, the backup has a deletion that was undone here since
    account.server.seen();
    restore(&device, &binned);
    assert!(!device.note(&id(1)).deleted && !device.is_unsent(&id(1)));
    device.sync();
    assert!(sent(&account).is_empty());
}

/// It was deleted there and here, so it stays away, and its history with it. Nothing of it failed.
#[test]
fn a_backed_up_note_that_is_deleted_everywhere_is_passed_over_with_its_history() {
    let (account, device) = with_notes(2);
    device.attach(&id(1), "a file");
    for number in 1..=2 {
        device.versions().create_version(&device.note(&id(number)), long_ago(), VersionReason::Sync, &device.key).unwrap();
    }
    device.sync();
    account.delete_there(&id(1));
    device.sync();
    assert!(device.note(&id(1)).deleted_elsewhere && !device.history(&id(1)).is_empty());
    let saved = back_up(&device);
    device.purge(&id(1));
    device.purge(&id(2));

    let summary = restored_from(&device, &saved);
    assert_eq!((summary.notes, summary.versions, summary.attachments), (1, 1, 0), "the other one is back");
    assert!(device.find(&id(1)).is_none() && device.is_deleted_for_good(&id(1)));
    assert_eq!(device.history(&id(2)).len(), 1);
}

#[test]
fn a_restored_note_that_the_vault_lacks_is_what_it_was_and_no_edit() {
    let (account, device) = with_notes(5);
    device.edit(&id(5), "Unsent");
    let saved = back_up(&device);
    account.change_there(&id(2), |note| note.content = "Newer there".to_string());
    account.delete_there(&id(3));
    // The server has nothing of this one: its account is another
    account.server.vault(&account.on_server, |vault| vault.lose("note", &id(4)));
    account.delete_there(&id(5));

    let other = account.device();
    restore(&other, &saved);
    let tokens = |device: &Device| [1, 2, 3, 4, 5].map(|number| device.token(&id(number)));
    assert_eq!(tokens(&other), tokens(&device));
    assert_eq!(other.count("notes WHERE accepted_token IS NOT NULL"), 0, "the backup can't know that");
    account.server.seen();
    let outcome = other.sync();
    assert!(outcome.lost_by_server.is_empty() && outcome.conflicts.is_empty());
    assert_eq!(other.text(&id(2)), "Newer there");
    assert!(other.find(&id(3)).is_none_or(|note| note.deleted));
    assert_eq!(account.note(&id(4)).unwrap().content, "As backed up");
    assert_eq!(account.note(&id(5)).unwrap().content, "Unsent", "a change outlives a deletion");
    assert_eq!(sent(&account), [id(4), id(5)].into());
    assert_eq!(other.count("notes WHERE needs_sync = 1"), 0);
}

/// The backup is another device's, which has gone on from what is here.
#[test]
fn a_restored_later_state_of_a_note_keeps_its_token() {
    let (account, device) = with_notes(1);
    let other = account.device();
    other.sync();
    device.edit(&id(1), "Later");
    device.sync();
    let saved = back_up(&device);
    account.server.seen();

    restore(&other, &saved);
    assert_eq!((other.text(&id(1)), other.token(&id(1))), ("Later".to_string(), device.token(&id(1))));
    let outcome = other.sync();
    assert!(sent(&account).is_empty() && outcome.conflicts.is_empty());
    assert_eq!(other.count("notes WHERE needs_sync = 1"), 0);
}

/// What the server has of a note is known here, and a change that comes out of a backup takes nothing away from that
#[test]
fn a_restored_change_that_is_later_still_knows_what_the_server_has_accepted() {
    let (account, device) = with_notes(1);
    let other = account.device();
    other.sync();
    let accepted = other.token(&id(1));
    device.edit(&id(1), "Later, and not sent");
    restore(&other, &back_up(&device));
    assert_eq!((other.text(&id(1)).as_str(), other.is_unsent(&id(1))), ("Later, and not sent", true));
    assert_eq!(other.note(&id(1)).accepted_token, Some(accepted));
    assert!(other.sync().conflicts.is_empty());
    assert_eq!(account.note(&id(1)).unwrap().content, "Later, and not sent");
}

/// The server has gone on to the very state that the backup holds, so putting that over an edit
/// made here is no conflict with it.
#[test]
fn a_restored_change_has_seen_what_the_backup_s_state_had() {
    let (account, device) = with_notes(1);
    let other = account.device();
    other.sync();
    device.edit(&id(1), "Later");
    device.sync();
    let saved = back_up(&device);
    other.retype(&id(1), "Mine");

    restore(&other, &saved);
    assert!(other.is_unsent(&id(1)) && other.token(&id(1)) != device.token(&id(1)));
    let outcome = other.sync();
    assert!(outcome.conflicts.is_empty() && other.conflict(&id(1)).is_none());
    assert_eq!(account.note(&id(1)).unwrap().content, "Later");
    assert!(other.history_texts(&id(1)).contains("Mine"));
}

#[test]
fn a_restored_search_that_replaces_another_state_is_a_change_too() {
    let account = Account::new();
    let device = account.device();
    let searches = ["One", "Two"].map(|name| device.save_search(name));
    device.sync();
    let other = account.device();
    other.sync();
    // The same search under another history, and later
    device.conn().execute("UPDATE saved_searches SET modified_at = '2099-01-01T00:00:00+00:00'", []).unwrap();
    device.conn().execute("UPDATE saved_searches SET name = query, content_hash = ?1, hash_chain = NULL WHERE id = ?2", [&token("other"), &searches[0]]).unwrap();
    device.conn().execute("UPDATE saved_searches SET content_hash = ?1, hash_chain = NULL WHERE id = ?2", [&token("same"), &searches[1]]).unwrap();
    let saved = back_up(&device);
    let states = |device: &Device| searches.clone().map(|id| device.searches().sync_state(&id, &device.key).unwrap().unwrap());
    let before = states(&other);

    restore(&other, &saved);
    let after = states(&other);
    assert_eq!(after[0].parent_hash, before[0].content_hash);
    assert_eq!(after[0].sync_hash, before[0].content_hash);
    assert!(after[0].needs_sync && !after[0].hash_chain.as_ref().unwrap()[0].is_empty());
    assert_eq!(after[1].content_hash, before[1].content_hash, "the same search makes no change");
    assert!(!after[1].needs_sync);
    account.server.seen();
    other.sync();
    let pushed: Vec<String> = account.pushes().concat().into_iter().map(|item| item.id).collect();
    assert_eq!(pushed, [searches[0].clone()]);
    assert_eq!(other.count("saved_searches WHERE needs_sync = 1"), 0);
}

/// A search that was deleted here stays deleted, unless the backup's is later.
#[test]
fn a_restored_search_is_kept_only_if_it_is_later() {
    let account = Account::new();
    let device = account.device();
    let search = device.save_search("One");
    device.sync();
    let saved = back_up(&device);
    device.act(|vault| SavedSearchRepository::new(vault.app.db.as_ref().unwrap().connection()).delete(&search, &device.key).unwrap());
    device.sync();
    restore(&device, &saved);
    device.sync();
    assert!(device.search_names().is_empty());
}

/// At whatever point of a device's first pull a backup is restored, it says nothing of what the
/// pull has brought already.
#[test]
fn a_restore_during_the_first_page_undoes_no_deletion() {
    let (account, device) = with_notes(2);
    let saved = std::rc::Rc::new(back_up(&device));
    account.delete_there(&id(1));
    for nth in 0..14 {
        let other = account.device();
        let (vault, key, mut passed, saved) = (other.vault.clone(), other.key, 0, saved.clone());
        Device::at_points(move |_| {
            if passed == nth {
                restore_into(&vault.borrow(), key, &saved);
            }
            passed += 1;
        });
        other.sync();
        Device::at_no_points();
        other.sync();
        assert!(account.is_gone("note", &id(1)), "at {nth}");
        assert!(other.find(&id(1)).is_none_or(|note| note.deleted), "at {nth}");
        assert_eq!(other.text(&id(2)), "As backed up");
    }
}

/// Two histories can go on from one number. What the backup had gets an id of its own, and is
/// as good a version as any.
#[test]
fn a_restored_version_whose_id_was_taken_reaches_the_other_devices() {
    let (account, device) = with_notes(1);
    let note = device.note(&id(1));
    let version = |content: &str| crate::models::Note { content: content.to_string(), content_hash: None, ..note.clone() };
    // Named by its number, as today's sync names them
    let have_only = |content: &str| {
        device.conn().execute("DELETE FROM note_versions", []).unwrap();
        device.versions().create_version(&version(content), long_ago(), VersionReason::Sync, &device.key).unwrap();
        device.conn().execute("UPDATE note_versions SET version_key = note_id || ':1'", []).unwrap();
    };
    have_only("The backup's");
    let saved = back_up(&device);
    have_only("From here");

    restore(&device, &saved);
    device.sync();
    let renamed = device.history(&id(1)).into_iter().find(|version| version.content == "The backup's").unwrap();
    assert!(uuid::Uuid::parse_str(&renamed.version_key).is_ok(), "{}", renamed.version_key);
    assert!(account.body("version", &renamed.version_key).is_some());
    assert_eq!(device.count("note_versions WHERE pushed = 0"), 0);
    let other = account.device();
    other.sync();
    assert_eq!(other.history_texts(&id(1)), ["From here", "The backup's"].map(String::from).into());

    // Nothing more comes of it, whoever restores what
    let next = back_up(&device);
    for saved in [&next, &saved] {
        for device in [&device, &other] {
            restore(device, saved);
            device.sync();
            assert_eq!(device.history(&id(1)).len(), 2);
        }
    }
    let third = account.device();
    third.sync();
    assert_eq!(third.history(&id(1)).len(), 2);
}

/// Notes stay as they are here for several reasons, and their file came with the backup.
#[test]
fn a_restore_leaves_no_file_that_nothing_names() {
    // Deleted elsewhere: the backup only has it in the bin
    let account = Account::new();
    let device = account.device();
    for number in 1..=2 {
        device.write(&id(number), "With a file");
    }
    let (gone, kept) = (device.attach(&id(1), "a file"), device.attach(&id(2), "another"));
    device.sync();
    account.delete_there(&id(1));
    device.sync();
    device.conn().execute("DELETE FROM note_versions", []).unwrap();
    assert!(device.note(&id(1)).deleted_elsewhere);
    let saved = back_up(&device);

    let other = account.device();
    other.sync();
    assert!(other.find(&id(1)).is_none());
    other.write(&id(1), "Another note under that id");
    other.conn().execute("DELETE FROM attachments", []).unwrap();
    restore(&other, &saved);
    assert_eq!(other.text(&id(1)), "Another note under that id");
    assert!(!other.files().is_held(&gone).unwrap());
    assert!(other.files().is_held(&kept).unwrap());
}

/// A backup gives each version a number that no other has. The account's own number for one comes
/// back with it, or the two would differ for good.
#[test]
fn a_restored_version_has_the_number_that_the_account_has_for_it() {
    let (account, device) = with_notes(1);
    for number in [40, 41] {
        account.put_version(version_body(&id(number), &id(1), &format!("Version {number}"), &token(&format!("v{number}"))));
    }
    device.sync();
    let saved = back_up(&device);
    let other = account.device();
    restore(&other, &saved);
    let numbers = |device: &Device| device.history(&id(1)).into_iter().map(|version| (version.version_key, version.version)).collect::<Vec<_>>();
    assert_ne!(numbers(&other), numbers(&device));
    other.sync();
    let (mut found, mut expected) = (numbers(&other), numbers(&device));
    found.sort();
    expected.sort();
    assert_eq!(found, expected);
    account.pushes();
    let before = other.keep();
    other.sync();
    assert!(account.pushes().concat().is_empty() && other.keep().is_same_but_for(&before, &["sync_metadata"]));
}

/// It had never gone up, and the device that made it settled for something else since.
#[test]
fn a_restored_state_that_no_server_is_known_to_have_had_isn_t_called_lost() {
    for is_deleted in [false, true] {
        let (account, device) = with_notes(1);
        device.edit(&id(1), "Never sent");
        device.act(|vault| vault.conn().execute("UPDATE notes SET needs_sync = 0", []).unwrap());
        let saved = back_up(&device);
        let there = account.change_there(&id(1), |note| note.content = "Theirs".to_string());
        if is_deleted {
            account.delete_there(&id(1));
        }
        let other = account.device();
        restore(&other, &saved);
        let outcome = other.sync();
        assert!(outcome.lost_by_server.is_empty(), "deleted: {is_deleted}");
        assert!(other.all_texts().contains("Never sent"));
        assert_eq!(other.text(&id(1)), if is_deleted { "Never sent" } else { &there.content });
        other.sync();
        assert!(other.history_texts(&id(1)).contains("As backed up"), "the server never had these");
        assert_eq!(account.version_texts().contains("Never sent"), !is_deleted);
    }
}

/// The backup has a state that another device sends only later. The note here has it in its chain
/// by then, but the user is still to choose, and not about what the server had before. If what was restored is all
/// that the note says, both sides say the same by then, and there is nothing to choose.
#[test]
fn a_restore_over_a_note_in_a_conflict_doesn_t_hide_what_the_server_has_next() {
    for is_edited in [true, false] {
        let (account, device) = with_notes(1);
        let other = account.device();
        other.sync();
        account.change_there(&id(1), |note| note.content = "Theirs".to_string());
        device.edit(&id(1), "Mine");
        device.sync();
        other.sync();
        other.edit(&id(1), "Theirs, later");
        restore(&device, &back_up(&other));
        if is_edited {
            device.edit(&id(1), "Mine, later");
        }
        device.sync();
        assert_eq!(device.conflict_text(&id(1)).as_deref(), Some("Theirs"));
        other.sync();
        device.sync();
        assert_eq!(device.conflict_text(&id(1)).as_deref(), is_edited.then_some("Theirs, later"));
        if is_edited {
            device.settle(&id(1), Choice::Servers);
            device.sync();
        }
        assert_eq!((device.token(&id(1)), device.is_unsent(&id(1))), (other.token(&id(1)), false));
        for text in ["Mine", "Theirs"] {
            assert!(device.history_texts(&id(1)).contains(text), "{text}, edited: {is_edited}");
        }
    }
}

/// The other device deleted the note for good and imported it again, with another date. What the
/// backup has is later than the note here, and keeps its token, which stands for that date too.
#[test]
fn a_restored_state_that_keeps_its_token_keeps_its_date() {
    let (account, device) = with_notes(1);
    let other = account.device();
    other.sync();
    let note = other.note(&id(1));
    other.purge(&id(1));
    other.notes().create(&Note { created_at: long_ago(), content: "Imported".to_string(), ..note }, &other.key).unwrap();
    restore(&device, &back_up(&other));
    assert_eq!(device.token(&id(1)), other.token(&id(1)));
    for each in [&other, &device, &other, &device] {
        each.sync();
    }
    assert_eq!(device.note(&id(1)).created_at, other.note(&id(1)).created_at);
    assert_eq!(device.text(&id(1)), "Imported");
}
