//! Two devices have made the same of a note, so there is nothing to choose between ("The same note on both
//! sides" in docs/sync-protocol.md). The server's is taken without a question, and the note isn't pushed. So
//! nobody hears from the server what it lacks of it.

use std::collections::BTreeSet;

use super::device::{file_body, id, long_ago, note_body, Account, Device};
use super::server::Answer;
use crate::change_tests::vault::{token, Choice};
use crate::repository::VersionReason;
use crate::sealed_body::NoteBody;
use crate::sealed_sync::{run::Start, sync_sealed};
use crate::ui::operations::sync::NoteAsOpened;

/// The same note as this device has, as another one sent it
fn as_sent_by_another(device: &Device) -> NoteBody {
    let note = device.note(&id(1));
    let attachments = note.attachments.iter().map(|file| file_body(&file.id, &file.filename)).zip(&note.attachments)
        .map(|(body, file)| crate::sealed_body::AttachmentBody { mime_type: file.mime_type.clone(), size: file.size, ..body }).collect();
    NoteBody { attachments, tags: note.tags, ..note_body(&id(1), &note.content, &[&token("alike")]) }
}

fn sent(account: &Account) -> Vec<String> {
    account.server.seen().iter().filter(|seen| seen.is("PUT blobs/")).map(|seen| seen.path.rsplit('/').next().unwrap().to_string()).collect()
}

#[test]
fn nobody_is_asked_about_a_note_that_two_devices_changed_in_the_same_way() {
    let account = Account::new();
    let (one, other) = (account.device(), account.device());
    one.write(&id(1), "before");
    one.sync();
    other.sync();
    for device in [&one, &other] {
        device.edit(&id(1), "after");
    }
    one.sync();
    let outcome = other.sync();
    assert!(outcome.conflicts.is_empty() && other.conflict(&id(1)).is_none());
    assert_eq!((other.token(&id(1)), other.is_unsent(&id(1))), (one.token(&id(1)), false));
    assert_eq!(other.note(&id(1)).modified_at, one.note(&id(1)).modified_at);
    account.server.seen();
    other.sync();
    assert!(account.pushes().is_empty());
}

/// The server would never say that it lacks the file, and nobody else has it.
#[test]
fn the_file_of_such_a_note_that_only_this_device_has_goes_up_in_the_same_sync_and_stays_here() {
    type Before = fn(&Account, &Device, &str);
    let refused = |account: &Account, device: &Device| {
        account.change_there(&id(1), |note| note.content = "theirs".to_string());
        device.edit(&id(1), "mine");
        device.sync();
        assert!(device.conflict(&id(1)).is_some());
    };
    let cases: [(&str, Before); 3] = [
        ("it was never sent", |_, _, _| {}),
        ("the server had it once", |_, device, file| device.files().mark_pushed(file).unwrap()),
        ("the server had it until the note waited in a conflict", |_, _, _| {}),
    ];
    for (name, before) in cases {
        let account = Account::new();
        let device = account.device();
        device.write(&id(1), "a note");
        let waited = name.ends_with("conflict");
        if waited {
            device.sync();
            refused(&account, &device);
        }
        let file = device.attach(&id(1), "only here");
        if waited {
            device.sync();
            account.server.vault(&account.on_server, |vault| vault.blobs.clear());
            device.files().mark_pushed(&file).unwrap();
        }
        before(&account, &device, &file);
        account.put_note(as_sent_by_another(&device));
        account.server.seen();
        let outcome = device.sync();
        assert_eq!(sent(&account), [file.as_str()], "{name}"); // And once
        assert!(outcome.conflicts.is_empty() && device.conflict(&id(1)).is_none(), "{name}");
        assert_eq!((device.token(&id(1)), device.is_unsent(&id(1))), (token("alike"), false), "{name}");
        assert_eq!(device.file_text(&file).as_deref(), Some("only here"), "{name}");
        device.sync();
        assert!(sent(&account).is_empty(), "{name}");
        let other = account.device();
        other.sync();
        assert_eq!(other.file_text(&file).as_deref(), Some("only here"), "{name}");
    }
}

/// That its files are still to go is stored with the note. In a step of its own it could be lost, and nobody
/// would send them any more.
#[test]
fn a_sync_that_ends_anywhere_still_leaves_the_file_of_such_a_note_to_be_sent() {
    for nth in 0.. {
        let account = Account::new();
        let device = account.device();
        device.write(&id(1), "a note");
        let file = device.attach(&id(1), "only here");
        device.files().mark_pushed(&file).unwrap();
        account.put_note(as_sent_by_another(&device));
        let (passed, cancelled) = (std::rc::Rc::new(std::cell::Cell::new(0)), device.link.cancelled.clone());
        let counted = passed.clone();
        Device::at_points(move |_| {
            if counted.get() == nth {
                cancelled.store(true, std::sync::atomic::Ordering::SeqCst);
            }
            counted.set(counted.get() + 1);
        });
        device.try_sync();
        Device::at_no_points();
        device.link.cancelled.store(false, std::sync::atomic::Ordering::SeqCst);
        device.sync();
        let other = account.device();
        other.sync();
        assert_eq!(other.file_text(&file).as_deref(), Some("only here"), "ended at point {nth}");
        if passed.get() <= nth {
            assert!(nth > 3);
            return;
        }
    }
}

/// The order is how the note shows them, so somebody has changed it.
#[test]
fn the_same_files_in_another_order_are_a_difference_to_ask_about() {
    let account = Account::new();
    let device = account.device();
    device.write(&id(1), "a note");
    let files = [device.attach(&id(1), "one"), device.attach(&id(1), "other")];
    let mut theirs = as_sent_by_another(&device);
    theirs.attachments.reverse();
    account.put_note(theirs);
    let outcome = device.sync();
    assert_eq!(outcome.conflicts.len(), 1);
    assert!(device.conflict(&id(1)).is_some() && device.is_unsent(&id(1)));
    assert_eq!(device.note(&id(1)).attachments.iter().map(|file| file.id.clone()).collect::<Vec<_>>(), files);
}

/// A version of another device's can still name it, and this is the only copy.
#[test]
fn such_a_file_is_not_tidied_away_before_the_server_has_it() {
    let account = Account::new();
    let device = account.device();
    device.write(&id(1), "a note");
    let file = device.attach(&id(1), "only here");
    device.files().mark_pushed(&file).unwrap();
    account.put_note(as_sent_by_another(&device));
    account.server.before(|seen| seen.is("PUT blobs/").then(|| Answer::refused(503)));
    device.try_sync();
    assert!(!device.is_unsent(&id(1)));
    account.change_there(&id(1), |note| note.attachments.clear());
    device.try_sync();
    assert!(device.note(&id(1)).attachments.is_empty());
    assert_eq!(device.file_text(&file).as_deref(), Some("only here"));
}

#[test]
fn the_steps_of_such_a_note_that_only_this_device_has_go_up_in_the_same_sync() {
    for is_in_conflict in [false, true] {
        let account = Account::new();
        let device = account.device();
        device.write(&id(1), "a note");
        if is_in_conflict {
            device.sync();
            account.change_there(&id(1), |note| note.content = "theirs".to_string());
            device.edit(&id(1), "mine");
            device.sync();
            assert!(device.conflict(&id(1)).is_some());
        }
        for text in ["first step", "second step", "both wrote this"] {
            device.versions().create_version(&device.note(&id(1)), long_ago(), VersionReason::Sync, &device.key).unwrap();
            device.retype(&id(1), text);
        }
        account.put_note(as_sent_by_another(&device));
        device.sync();
        assert!(device.conflict(&id(1)).is_none());
        let here = device.history_texts(&id(1));
        let expected: BTreeSet<String> = ["first step", "second step"].map(str::to_string).into();
        assert!(here.is_superset(&expected), "{here:?}");
        // The other side of the conflict that is over was theirs, and is there too
        assert_eq!(here.contains("theirs"), is_in_conflict);
        assert_eq!(account.version_texts(), here);
    }
}

/// Version 1 gave a note that was put in the bin, pinned, locked or archived no other hash. So both sides of
/// a conflict can have the same one, and that the server sends it again says nothing of whose state it has.
#[test]
fn a_conflict_over_a_flag_that_has_no_token_of_its_own_waits_for_the_person() {
    type Set = fn(&mut NoteBody);
    // An open note is closed by a lock or the archive, so those are on this side
    let cases: [(&str, bool, Set); 5] = [
        ("in the bin", false, |note| (note.deleted, note.deleted_at) = (true, Some(long_ago()))),
        ("pinned", false, |note| note.pinned = true),
        ("locked", true, |note| (note.locked, note.locked_at) = (true, Some(long_ago()))),
        ("archived", true, |note| (note.archived, note.archived_at) = (true, Some(long_ago()))),
        ("another text", false, |note| note.content = "theirs".to_string()),
    ];
    for (name, is_here, set) in cases {
        let account = Account::new();
        let device = account.device();
        device.write(&id(1), "a note");
        device.sync();
        let plain = account.note(&id(1)).unwrap();
        let mut changed = plain.clone();
        set(&mut changed);
        let (mine, theirs) = if is_here { (changed, plain) } else { (plain, changed) };
        account.put_note(mine.clone());
        device.sync();
        account.put_note(theirs);
        // It's open here, so nothing is taken over it
        device.link.gate.set_open_note(Some(NoteAsOpened::new(&id(1), None)));
        device.sync();
        let side = device.conflict(&id(1)).expect(name);
        assert_eq!(side.server_content_hash.as_deref(), Some(device.token(&id(1)).as_str()), "{name}");

        device.link.gate.set_open_note(None);
        let is_as_before = || {
            let note = device.note(&id(1));
            (note.deleted, note.pinned, note.locked, note.archived, note.content) == (mine.deleted, mine.pinned, mine.locked, mine.archived, mine.content.clone())
        };
        for _ in 0..2 {
            device.start(|start| sync_sealed(Start { is_full: true, ..start }, &mut |_, _| {}));
            device.sync();
            assert!(device.conflict(&id(1)).is_some() && is_as_before(), "{name}: nobody has chosen");
        }

        // Once the server has what is here, there is nothing to choose
        account.put_note(mine.clone());
        device.sync();
        assert!(device.conflict(&id(1)).is_none() && is_as_before() && !device.is_unsent(&id(1)), "{name}");
    }
}

/// And whatever is chosen gets there
#[test]
fn what_is_chosen_in_such_a_conflict_is_what_every_device_has() {
    for choice in [Choice::Mine, Choice::Servers] {
        let account = Account::new();
        let device = account.device();
        device.write(&id(1), "a note");
        device.sync();
        let theirs = account.note(&id(1)).unwrap();
        account.put_note(NoteBody { deleted: true, deleted_at: Some(long_ago()), ..theirs });
        device.link.gate.set_open_note(Some(NoteAsOpened::new(&id(1), None)));
        device.sync();
        device.link.gate.set_open_note(None);
        device.start(|start| sync_sealed(Start { is_full: true, ..start }, &mut |_, _| {}));
        device.settle(&id(1), choice);
        device.sync();
        let is_binned = matches!(choice, Choice::Servers);
        assert!(device.conflict(&id(1)).is_none());
        assert_eq!((device.note(&id(1)).deleted, account.note(&id(1)).unwrap().deleted), (is_binned, is_binned));
    }
}

/// The server took this side, and the other one is another state: nothing is left to choose
#[test]
fn a_conflict_is_over_as_the_server_has_this_side_s_token_and_the_other_side_another() {
    let account = Account::new();
    let device = account.device();
    device.write(&id(1), "before");
    device.sync();
    let base = account.note(&id(1)).unwrap();
    account.change_there(&id(1), |note| note.content = "theirs".to_string());
    device.edit(&id(1), "mine");
    device.sync();
    assert!(device.conflict(&id(1)).is_some());
    let token = device.token(&id(1));
    account.put_note(NoteBody { content: "mine".to_string(), hash_chain: vec![token.clone(), base.content_hash.clone()], content_hash: token, ..base });
    device.sync();
    assert!(device.conflict(&id(1)).is_none());
    assert_eq!(device.note(&id(1)).content, "mine");
}
