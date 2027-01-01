//! Two devices have made the same of a note, so there is nothing to choose between ("The same note on both
//! sides" in docs/sync-protocol.md). The server's is taken without a question, and the note isn't pushed. So
//! nobody hears from the server what it lacks of it.

use std::collections::BTreeSet;

use serde_json::json;

use super::device::{file_body, id, long_ago, note_body, Account, Device, LONG_AGO};
use super::joining::vault::{join, joiner, old, Old};
use super::restored::{back_up, restore};
use super::server::Answer;
use crate::change_tests::vault::{token, Choice};
use crate::repository::sync::SyncRepository;
use crate::repository::VersionReason;
use crate::sealed_body::NoteBody;
use crate::sealed_sync::{run::Start, sync_sealed, JoinResult};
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
        assert!(device.conflict(&id(1)).is_some(), "{name}");
        assert_apart(&device, name);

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

// ------------------------------------------------------------ The two sides of a conflict never have one token

/// What one token can stand for two states of: the bin, and a file that was added
#[derive(Clone, Copy, PartialEq, Debug)]
enum By {
    Bin,
    File,
    Text,
}

/// A device whose note waits in a conflict with what the server has under the very same token
struct OneToken {
    account: Account,
    device: Device,
    by: By,
    mine: NoteBody,
    token: String,
}

impl OneToken {
    fn new(by: By) -> Self {
        let account = Account::new();
        let device = account.device();
        super::entries::connect(&device);
        device.vault.borrow_mut().app.settings.sync_enabled = false;
        Self::of(account, device, by)
    }

    fn of(account: Account, device: Device, by: By) -> Self {
        Self::after(account, device, by, |_| {})
    }

    /// `act`: what happens while this side is still all there is
    fn after(account: Account, device: Device, by: By, act: impl FnOnce(&Device)) -> Self {
        device.write(&id(1), "before");
        device.sync();
        device.edit(&id(1), "mine");
        device.sync();
        act(&device);
        let mine = account.note(&id(1)).unwrap();
        let mut theirs = mine.clone();
        match by {
            By::Bin => (theirs.deleted, theirs.deleted_at) = (true, Some(long_ago())),
            By::File => theirs.attachments.push(account.put_file("theirs.txt")),
            By::Text => theirs.content = "theirs".to_string(),
        }
        account.put_note(theirs);
        // It's open here, so nothing is taken over it
        device.link.gate.set_open_note(Some(NoteAsOpened::new(&id(1), None)));
        device.sync();
        device.link.gate.set_open_note(None);
        let conflict = Self { account, device, by, token: mine.content_hash.clone(), mine };
        conflict.waits("mine");
        conflict
    }

    /// Nobody has chosen, and both sides are as they were
    fn waits(&self, text: &str) {
        let side = self.device.conflict(&id(1)).unwrap_or_else(|| panic!("{:?}: nobody has chosen", self.by));
        assert_eq!(side.server_content_hash.as_ref(), Some(&self.token));
        assert!(match self.by {
            By::Bin => side.server_in_bin == Some(true),
            By::File => side.server_attachments.len() == 1,
            By::Text => self.device.conflict_text(&id(1)).as_deref() == Some("theirs"),
        }, "{:?}", self.by);
        self.is_mine(text);
        assert!(self.device.is_unsent(&id(1)));
        assert_apart(&self.device, &format!("{:?}", self.by));
    }

    fn is_mine(&self, text: &str) {
        let note = self.device.note(&id(1));
        assert_eq!((note.content.as_str(), note.deleted, note.attachments.len()), (text, false, 0), "{:?}", self.by);
    }

    /// The conflict is over, and nothing but the bin, which no history knows, went with the other side
    fn is_over(&self, device: &Device, account: &Account) {
        assert!(device.conflict(&id(1)).is_none() && !device.is_unsent(&id(1)), "{:?}", self.by);
        self.is_mine("mine");
        let kept = device.history(&id(1)).iter().filter(|version| version.attachments.len() == 1).count();
        assert_eq!(kept, usize::from(self.by == By::File), "{:?}", self.by);
        device.sync();
        let other = account.device();
        other.sync();
        assert_eq!(other.history(&id(1)).iter().filter(|version| version.attachments.len() == 1).count(), kept, "{:?}", self.by);
    }
}

fn sync_all(device: &Device) {
    device.start(|start| sync_sealed(Start { is_full: true, ..start }, &mut |_, _| {}));
    device.sync();
}

/// The token says nothing of who knew what, so this side has another, and isn't built on the other side
fn assert_apart(device: &Device, about: &str) {
    let (note, side) = (device.note(&id(1)), device.conflict(&id(1)).unwrap());
    let (chain, token) = (note.hash_chain.unwrap(), side.server_content_hash.unwrap());
    assert!(!chain.contains(&token) && chain.first() == note.content_hash.as_ref(), "{about}: {chain:?} and {token}");
    assert_ne!(note.accepted_token.as_ref(), Some(&token), "{about}");
}

#[test]
fn the_same_side_again_leaves_a_conflict_waiting_that_was_over_one_token() {
    for by in [By::Bin, By::File] {
        let world = OneToken::new(by);
        let (before, chain) = (world.mine.parent_hash.clone(), world.device.note(&id(1)).hash_chain.unwrap());
        assert_eq!((chain.len(), chain.get(1)), (world.mine.hash_chain.len(), before.as_ref()), "it's built on what the other side was built on");
        sync_all(&world.device);
        world.waits("mine");
        assert_eq!(world.device.note(&id(1)).hash_chain.unwrap(), chain);
    }
}

#[test]
fn an_edit_in_such_a_conflict_leaves_it_waiting_and_is_what_goes_up_if_it_is_chosen() {
    for by in [By::Bin, By::File] {
        let world = OneToken::new(by);
        world.device.edit(&id(1), "mine, longer");
        sync_all(&world.device);
        world.waits("mine, longer");
        world.device.settle(&id(1), Choice::Mine);
        world.device.sync();
        let there = world.account.note(&id(1)).unwrap();
        assert_eq!((there.content.as_str(), there.deleted, there.attachments.len()), ("mine, longer", false, 0));
        assert!(there.hash_chain.contains(&world.token));
        assert!(by == By::Bin || world.device.history(&id(1)).iter().any(|version| version.attachments.len() == 1));
    }
}

#[test]
fn what_another_device_makes_of_the_other_side_of_such_a_conflict_is_still_to_be_chosen() {
    for by in [By::Bin, By::File] {
        let world = OneToken::new(by);
        let newer = world.account.change_there(&id(1), |note| note.content = "theirs, longer".to_string());
        sync_all(&world.device);
        world.is_mine("mine");
        let side = world.device.conflict(&id(1)).unwrap_or_else(|| panic!("{by:?}: nobody has chosen"));
        assert_eq!((side.server_content_hash.as_ref(), side.server_in_bin, side.server_attachments.len()), (Some(&newer.content_hash), Some(newer.deleted), newer.attachments.len()));
        assert_eq!(world.device.conflict_text(&id(1)).as_deref(), Some("theirs, longer"));
        world.device.settle(&id(1), Choice::Servers);
        world.device.sync();
        assert!(by == By::Bin || world.device.history_texts(&id(1)).contains("mine"), "the side that is dropped is in the history");
        assert_eq!(world.device.text(&id(1)), "theirs, longer");
    }
}

#[test]
fn such_a_conflict_still_waits_after_another_device_has_replaced_the_key() {
    use super::moving::{account_of, assert_done, NewWorld};
    for by in [By::Bin, By::File] {
        let NewWorld { server, account, device, password, .. } = NewWorld::new();
        let world = OneToken::of(account, device, by);
        let other = world.account.device();
        super::entries::connect(&other);
        other.vault.borrow_mut().app.settings.sync_enabled = false;
        super::keys::set_local_password(&other, &password);
        other.sync();
        assert_done(&other, &super::moving::Ask::replace(&password).by(&other));
        let joined = joiner(&world.device, |joiner| crate::sealed_sync::join(joiner, Some(&password), &mut |_, _| {}));
        assert!(matches!(joined, JoinResult::Joined { .. }), "{by:?}: {joined:?}");
        world.waits("mine");
        sync_all(&world.device);
        world.waits("mine");
        assert!(account_of(&server, &other).note(&id(1)).is_some());
    }
}

/// A backup from before has this side under the token that the other one has too, and a restore puts that into this
/// side's chain. It's still the person who chooses
#[test]
fn a_backup_that_is_restored_in_such_a_conflict_ends_it_in_no_way() {
    for by in [By::Bin, By::File] {
        let account = Account::new();
        let device = account.device();
        super::entries::connect(&device);
        device.vault.borrow_mut().app.settings.sync_enabled = false;
        let mut saved = None;
        let world = OneToken::after(account, device, by, |device| saved = Some(back_up(device)));
        world.device.edit(&id(1), "mine, longer");
        restore(&world.device, &saved.unwrap());
        world.is_mine("mine");
        let is_waiting = |text: &str| {
            world.is_mine("mine");
            assert_eq!(world.device.conflict_text(&id(1)).as_deref(), Some(text), "{by:?}");
            assert_ne!(world.device.conflict(&id(1)).unwrap().server_content_hash, world.device.note(&id(1)).content_hash);
        };
        sync_all(&world.device);
        is_waiting("mine");
        let moved = Old::moved(&world.account);
        join(&moved, &world.device);
        is_waiting("mine");
        assert_apart(&world.device, "joined again");
        moved.change_there(&id(1), |note| note.content = "theirs, longer".to_string());
        sync_all(&world.device);
        is_waiting("theirs, longer");
    }
}

/// The other side had the same token as the note that is there now, and isn't what that was made of
#[test]
fn such_a_conflict_is_over_once_the_server_has_this_side_and_the_other_is_in_the_history() {
    for by in [By::Bin, By::File] {
        let world = OneToken::new(by);
        world.account.put_note(world.mine.clone());
        sync_all(&world.device);
        world.is_over(&world.device, &world.account);

        // As this device joins again
        let world = OneToken::new(by);
        let moved = Old::moved(&world.account);
        moved.put_note(world.mine.clone());
        join(&moved, &world.device);
        world.is_over(&world.device, &moved);
    }
}

/// A device of version 1 whose note, "text 1", waits in a conflict with what the server has under the same hash.
/// Some notes of the first days have none
fn one_hash(by: By, has_hash: bool) -> (Old, String) {
    let old = old();
    old.in_conflict(1);
    let hash = if has_hash { token("same") } else { old.legacy("note", &id(1), LONG_AGO) };
    let chain = if has_hash { vec![hash.clone(), token("base")] } else { vec![hash.clone()] };
    let (stored, stored_chain) = (has_hash.then(|| hash.clone()), has_hash.then(|| chain.clone()));
    old.set_note(1, json!({ "content_hash": stored, "parent_hash": chain.get(1), "hash_chain": stored_chain.as_ref().map(|chain| json!(chain).to_string()), "accepted_token": null }));
    let mut side = serde_json::to_value(old.device.conflict(&id(1)).unwrap()).unwrap();
    for (field, value) in [
        ("serverContent", json!(old.encrypted("text 1"))), ("serverContentHash", json!(stored)), ("serverParentHash", json!(chain.get(1))), ("serverHashChain", json!(stored_chain)),
    ] {
        side[field] = value;
    }
    let chain: Vec<&str> = chain.iter().map(String::as_str).collect();
    let mut theirs = NoteBody { tags: old.device.note(&id(1)).tags, ..note_body(&id(1), "text 1", &chain) };
    match by {
        // Version 1 doesn't say in a conflict that the other side is in the bin
        By::Bin => (theirs.deleted, theirs.deleted_at) = (true, Some(long_ago())),
        By::File => {
            let file = old.account.put_file("theirs.txt");
            side["serverAttachments"] = json!([{ "id": file.id, "filename": old.encrypted(&file.filename), "mimeType": file.mime_type, "size": file.size, "data": file.id }]);
            theirs.attachments.push(file);
        }
        By::Text => {
            side["serverContent"] = json!(old.encrypted("theirs"));
            theirs.content = "theirs".to_string();
        }
    }
    old.set_conflict(1, &side);
    old.account.put_note(theirs);
    (old, hash)
}

fn joined(old: Old, by: By, token: String) -> OneToken {
    join(&old.account, &old.device);
    OneToken { mine: old.account.note(&id(1)).unwrap(), account: old.account, device: old.device, by, token }
}

#[test]
fn a_conflict_over_one_hash_of_version_1_still_waits_once_this_device_has_joined() {
    for has_hash in [true, false] {
        for by in [By::Bin, By::File] {
            let (old, token) = one_hash(by, has_hash);
            let world = joined(old, by, token);
            world.waits("text 1");
            // Of a side without a hash nobody can tell that it's the same, so the history has it too
            assert_eq!(world.device.history(&id(1)).is_empty(), has_hash, "both sides are still there");
            sync_all(&world.device);
            world.waits("text 1");
        }
    }
}

/// The hash that both had is in the chain of the edit, which wasn't built on the other side
#[test]
fn an_edit_from_before_this_device_joined_leaves_such_a_conflict_waiting_too() {
    for by in [By::Bin, By::File] {
        let (old, token) = one_hash(by, true);
        old.device.edit(&id(1), "text 1, longer");
        assert!(old.device.conflict(&id(1)).is_some() && old.device.note(&id(1)).hash_chain.unwrap().contains(&token), "{by:?}: version 1 is as it was");
        let world = joined(old, by, token);
        world.waits("text 1, longer");
        world.device.settle(&id(1), Choice::Mine);
        world.device.sync();
        assert_eq!(world.account.note(&id(1)).unwrap().content, "text 1, longer");
        assert!(by == By::Bin || world.device.history(&id(1)).iter().any(|version| version.attachments.len() == 1));
    }
}

/// What is chosen is built on the other side, which the person has seen. Nobody is asked again, whatever
/// happens before it is sent
#[test]
fn what_was_chosen_in_such_a_conflict_goes_up_without_another_question() {
    for by in [By::Bin, By::File] {
        let is_there = |device: &Device, account: &Account, text: &str| {
            assert!(device.conflict(&id(1)).is_none() && !device.is_unsent(&id(1)), "{by:?}");
            let there = account.note(&id(1)).unwrap();
            assert_eq!((there.content.as_str(), there.deleted, there.attachments.len()), (text, false, 0), "{by:?}");
            assert!(by == By::Bin || device.history(&id(1)).iter().any(|version| version.attachments.len() == 1));
        };
        // The app was ended, and the other side comes again before this one goes up
        let mut world = OneToken::new(by);
        world.device.settle(&id(1), Choice::Mine);
        assert!(world.device.note(&id(1)).hash_chain.unwrap().contains(&world.token));
        let kept = world.device.keep();
        world.device.put_back(&kept);
        sync_all(&world.device);
        is_there(&world.device, &world.account, "mine");
        // The account got a new key
        let world = OneToken::new(by);
        world.device.settle(&id(1), Choice::Mine);
        let moved = Old::moved(&world.account);
        join(&moved, &world.device);
        is_there(&world.device, &moved, "mine");
        // It was chosen in version 1
        let (old, _) = one_hash(by, true);
        old.device.settle(&id(1), Choice::Mine);
        join(&old.account, &old.device);
        is_there(&old.device, &old.account, "text 1");
    }
}

// ------------------------------------------------------------ What becomes of the other side of such a conflict

impl OneToken {
    /// How often the history of a device has the other side
    fn kept_by(&self, device: &Device) -> usize {
        device.history(&id(1)).iter().filter(|version| match self.by {
            By::Bin => false,
            By::File => version.attachments.len() == 1,
            By::Text => version.content == "theirs",
        }).count()
    }

    /// Another device goes on from this side's state, which has the same token as the other one
    fn goes_on_from_this_side(&self, account: &Account, name: &str) {
        let content = format!("mine, {name}");
        let chain = [vec![token(&name.replace(' ', "-"))], account.note(&id(1)).unwrap().hash_chain].concat();
        account.put_note(NoteBody { content, content_hash: chain[0].clone(), parent_hash: chain.get(1).cloned(), hash_chain: chain, ..self.mine.clone() });
    }
}

/// The server's chain has the token, and that says nothing of the other state under it
#[test]
fn the_other_side_of_such_a_conflict_is_kept_if_somebody_went_on_from_this_side() {
    for by in [By::Bin, By::File, By::Text] {
        let world = OneToken::new(by);
        let before = world.device.history(&id(1)).len();
        for name in ["by another device", "and once more"] {
            world.goes_on_from_this_side(&world.account, name);
            sync_all(&world.device);
            world.is_mine("mine");
            assert_eq!(world.device.conflict_text(&id(1)), Some(format!("mine, {name}")), "{by:?}");
            let kept = usize::from(by != By::Bin);
            assert_eq!((world.kept_by(&world.device), world.device.history(&id(1)).len()), (kept, before + kept), "{by:?}, {name}: once, and nothing else");
            let other = world.account.device();
            other.sync();
            assert_eq!(world.kept_by(&other), kept, "{by:?}, {name}");
        }
        let versions = world.device.history(&id(1));
        assert!(versions.iter().all(|version| by == By::Bin || version.content_hash.as_ref() != Some(&world.token)), "{by:?}: under a token of its own");
    }
}

/// That one token had two states is remembered for as long as the note is here, whoever gave it the fresh one
#[test]
fn it_is_kept_too_if_that_is_heard_as_this_device_joins() {
    for by in [By::Bin, By::File, By::Text] {
        let kept = usize::from(by != By::Bin);
        // Again, in another generation
        let world = OneToken::new(by);
        let moved = Old::moved(&world.account);
        world.goes_on_from_this_side(&moved, "by another device");
        join(&moved, &world.device);
        assert_eq!((world.kept_by(&world.device), world.device.conflict_text(&id(1)).as_deref()), (kept, Some("mine, by another device")), "{by:?}");

        // For the first time, and the newer one comes in that very pull, or later
        for is_later in [false, true] {
            let (old, token) = one_hash(by, true);
            old.device.edit(&id(1), "text 1, longer");
            let mine = NoteBody { attachments: vec![], deleted: false, deleted_at: None, content: "text 1".to_string(), ..old.account.note(&id(1)).unwrap() };
            let world = OneToken { account: old.account, device: old.device, by, mine, token };
            if !is_later {
                world.goes_on_from_this_side(&world.account, "by another device");
            }
            join(&world.account, &world.device);
            if is_later {
                assert_eq!(world.kept_by(&world.device), 0, "it's in the conflict");
                world.goes_on_from_this_side(&world.account, "by another device");
                sync_all(&world.device);
            }
            assert_eq!((world.kept_by(&world.device), world.device.conflict_text(&id(1)).as_deref()), (kept, Some("mine, by another device")), "{by:?}, {is_later}");
            assert_eq!(world.device.text(&id(1)), "text 1, longer");
        }
    }
}

/// Nobody has chosen between the two when the person disconnects, and the conflict goes with that
fn connect_again(device: &Device) {
    SyncRepository::new(device.conn()).clear_all(&device.key).unwrap();
    assert!(device.conflict(&id(1)).is_none() && device.is_unsent(&id(1)));
    super::entries::connect(device);
}

/// What another device then sends on top of this side doesn't hide that there were two
fn assert_remembered(world: &OneToken, about: &str) {
    world.goes_on_from_this_side(&world.account, "by another device");
    sync_all(&world.device);
    assert_eq!(world.kept_by(&world.device), usize::from(world.by != By::Bin), "{:?}, {about}", world.by);
}

#[test]
fn a_conflict_over_one_token_that_went_with_the_connection_is_there_again_once_this_device_has_joined() {
    for by in [By::Bin, By::File, By::Text] {
        // Before this device has joined for the first time
        for (has_hash, is_edited) in [(true, false), (false, false), (true, true)] {
            let (old, token) = one_hash(by, has_hash);
            if is_edited {
                old.device.edit(&id(1), "text 1, longer");
            }
            connect_again(&old.device);
            let world = joined(old, by, token);
            world.waits(if is_edited { "text 1, longer" } else { "text 1" });
            sync_all(&world.device);
            world.waits(if is_edited { "text 1, longer" } else { "text 1" });
            if has_hash {
                assert_remembered(&world, &format!("edited: {is_edited}"));
            }
        }
        // And after
        let world = OneToken::new(by);
        connect_again(&world.device);
        join(&world.account, &world.device);
        world.waits("mine");
        assert_remembered(&world, "joined before");
    }
}

/// The only copy of the other side was in the conflict, which went with the connection
#[test]
fn the_other_side_is_not_lost_if_somebody_went_on_from_this_one_while_the_device_was_disconnected() {
    let mut lost = Vec::new();
    for by in [By::Bin, By::File, By::Text] {
        // It had joined before, it hadn't, and it hadn't with a note from before there were hashes
        for (has_joined, has_hash) in [(true, true), (false, true), (false, false)] {
            let world = if has_joined {
                OneToken::new(by)
            } else {
                let (old, token) = one_hash(by, has_hash);
                let mine = NoteBody { attachments: vec![], deleted: false, deleted_at: None, content: "text 1".to_string(), ..old.account.note(&id(1)).unwrap() };
                OneToken { account: old.account, device: old.device, by, mine, token }
            };
            let (about, before) = (format!("{by:?}, joined before: {has_joined}, with a hash: {has_hash}"), world.device.history(&id(1)).len());
            connect_again(&world.device);
            world.goes_on_from_this_side(&world.account, "by another device");
            join(&world.account, &world.device);
            for _ in 0..2 {
                world.is_mine(if has_joined { "mine" } else { "text 1" });
                assert_eq!(world.device.conflict_text(&id(1)).as_deref(), Some("mine, by another device"), "{about}");
                sync_all(&world.device);
            }
            let kept = usize::from(by != By::Bin);
            if (world.kept_by(&world.device), world.device.history(&id(1)).len()) != (kept, before + kept) {
                lost.push(about);
            }
        }
    }
    assert!(lost.is_empty(), "it isn't in the history once, and nothing else: {lost:#?}");
}

/// What can't be read can't be kept, and the person still gets away from the server
#[test]
fn a_disconnect_keeps_what_it_can_of_a_conflict_and_ends_whatever_it_cannot_read() {
    for (name, is_kept) in [("the side", false), ("its tags", true), ("the note", true)] {
        let (old, _) = one_hash(By::Text, true);
        if name == "the note" {
            old.set_note(1, json!({ "content": "unreadable" }));
        } else {
            let mut side = serde_json::to_value(old.device.conflict(&id(1)).unwrap()).unwrap();
            side[if name == "the side" { "serverContent" } else { "serverTags" }] = if name == "the side" { json!("unreadable") } else { json!(["unreadable"]) };
            old.set_conflict(1, &side);
        }
        connect_again(&old.device);
        assert_eq!(old.device.history_texts(&id(1)).contains("theirs"), is_kept, "{name}");
    }
    // The tokens of an ordinary one tell its sides apart, so another device has the other
    let old = old();
    old.in_conflict(1);
    connect_again(&old.device);
    assert!(old.device.history(&id(1)).is_empty());
}

/// The person reads that it failed, so it must have. SQLite ends the transaction itself when the disk is full, and
/// whatever came after that was stored on its own
#[test]
fn a_disconnect_that_the_disk_has_no_room_for_changes_nothing_and_works_the_next_time() {
    let (old, _) = one_hash(By::Text, true);
    let theirs = "theirs ".repeat(60_000);
    let mut side = serde_json::to_value(old.device.conflict(&id(1)).unwrap()).unwrap();
    side["serverContent"] = json!(old.encrypted(&theirs));
    old.set_conflict(1, &side);

    let conn = old.device.conn();
    let pages: i64 = conn.query_row("PRAGMA page_count", [], |row| row.get(0)).unwrap();
    let limit = |pages: i64| conn.query_row(&format!("PRAGMA max_page_count = {pages}"), [], |row| row.get::<_, i64>(0)).unwrap();
    limit(pages + 2);
    let before = old.device.keep();
    let error = SyncRepository::new(conn).clear_all(&old.device.key).unwrap_err();
    assert!(old.device.keep() == before, "it's half done");
    assert_eq!(error.downcast_ref::<rusqlite::Error>().and_then(|error| error.sqlite_error_code()), Some(rusqlite::ErrorCode::DiskFull), "{error:#}");

    limit(1_000_000);
    connect_again(&old.device);
    assert!(old.device.history_texts(&id(1)).contains(&theirs));
}

/// What was chosen is remembered over a new connection as well
#[test]
fn the_other_side_that_was_chosen_is_kept_after_a_new_connection_too() {
    for by in [By::Bin, By::File, By::Text] {
        let world = OneToken::new(by);
        world.device.settle(&id(1), Choice::Servers);
        world.device.sync();
        SyncRepository::new(world.device.conn()).clear_all(&world.device.key).unwrap();
        super::entries::connect(&world.device);
        world.goes_on_from_this_side(&world.account, "by another device");
        join(&world.account, &world.device);
        world.is_mine("mine, by another device");
        assert_eq!(world.kept_by(&world.device), usize::from(by != By::Bin), "{by:?}");
    }
}

/// The person chose the other side, and then somebody goes on from this one. No conflict is open any more, and the
/// server's chain has the token of what was chosen
#[test]
fn the_other_side_that_was_chosen_is_kept_if_somebody_went_on_from_this_side() {
    for by in [By::Bin, By::File, By::Text] {
        for joins in [false, true] {
            let world = OneToken::new(by);
            world.device.settle(&id(1), Choice::Servers);
            world.device.sync();
            assert!(world.device.conflict(&id(1)).is_none() && !world.device.is_unsent(&id(1)));
            let before = world.device.history(&id(1)).len();
            let moved;
            let account = if joins {
                moved = Old::moved(&world.account);
                &moved
            } else {
                &world.account
            };
            world.goes_on_from_this_side(account, "by another device");
            let lost = if joins {
                join(account, &world.device);
                0
            } else {
                world.device.sync().lost_by_server.len()
            };
            let kept = usize::from(by != By::Bin);
            world.is_mine("mine, by another device");
            assert_eq!((world.kept_by(&world.device), world.device.history(&id(1)).len()), (kept, before + kept), "{by:?}, {joins}");
            assert_eq!(lost, 0, "{by:?}: the server has lost nothing");
            sync_all(&world.device);
            let other = account.device();
            other.sync();
            assert_eq!((world.kept_by(&world.device), world.kept_by(&other)), (kept, kept), "{by:?}, {joins}: once, and everywhere");
            let versions = world.device.history(&id(1));
            assert!(versions.iter().all(|version| by == By::Bin || version.content_hash.as_ref() != Some(&world.token)), "{by:?}, {joins}");
        }
    }
}

/// What the newer state says itself needn't be kept, and nobody had two states of an ordinary token
#[test]
fn what_was_chosen_is_not_kept_if_it_is_there_anyway_or_was_known() {
    for by in [By::Bin, By::File, By::Text] {
        let world = OneToken::new(by);
        world.device.settle(&id(1), Choice::Servers);
        world.device.sync();
        let before = world.device.history(&id(1)).len();
        world.account.change_there(&id(1), |note| note.pinned = true);
        world.device.sync();
        assert!(world.device.note(&id(1)).pinned);
        assert_eq!(world.device.history(&id(1)).len(), before, "{by:?}");
    }
    let account = Account::new();
    let device = account.device();
    device.write(&id(1), "before");
    device.sync();
    account.change_there(&id(1), |note| note.content = "theirs".to_string());
    device.edit(&id(1), "mine");
    device.sync();
    device.settle(&id(1), Choice::Servers);
    device.sync();
    let before = device.history(&id(1)).len();
    account.change_there(&id(1), |note| note.content = "theirs, longer".to_string());
    device.sync();
    assert_eq!((device.text(&id(1)).as_str(), device.history(&id(1)).len()), ("theirs, longer", before));
}

/// The history can have this side's state under the token that both had. That one isn't the other
#[test]
fn a_version_of_this_side_does_not_stand_for_the_other() {
    for by in [By::File, By::Text] {
        for choice in [Some(Choice::Mine), Some(Choice::Servers), None] {
            let (old, token) = one_hash(by, true);
            old.device.versions().create_version(&old.device.note(&id(1)), long_ago(), VersionReason::Sync, &old.device.key).unwrap();
            old.device.conn().execute("UPDATE note_versions SET content_hash = ?1", [&token]).unwrap();
            old.device.edit(&id(1), "text 1, longer");
            let mut world = joined(old, by, token);
            world.mine.attachments.clear();
            let (is_theirs, about) = (matches!(choice, Some(Choice::Servers)), format!("{by:?}, {}", choice.is_some()));
            match choice {
                Some(choice) => world.device.settle(&id(1), choice),
                None => drop(world.account.delete_there(&id(1))),
            }
            world.device.sync();
            if is_theirs {
                assert_eq!(world.kept_by(&world.device), 0, "{about}: it's the note itself");
                world.goes_on_from_this_side(&world.account, "by another device");
                world.device.sync();
                world.is_mine("mine, by another device");
            }
            assert_eq!(world.kept_by(&world.device), 1, "{about}");
            let texts = world.device.history_texts(&id(1));
            assert!(texts.contains("text 1") && (!is_theirs || texts.contains("text 1, longer")), "{about}: {texts:?}");
        }
    }
}

/// What the new other side still says needn't be kept beside it, nor what the note says
#[test]
fn nothing_is_kept_of_the_other_side_that_is_there_anyway() {
    for by in [By::Bin, By::File, By::Text] {
        let world = OneToken::new(by);
        let before = world.device.history(&id(1)).len();
        world.account.change_there(&id(1), |note| note.pinned = true);
        sync_all(&world.device);
        assert!(world.device.conflict(&id(1)).unwrap().server_pinned);
        assert_eq!(world.device.history(&id(1)).len(), before, "{by:?}");
    }
    let world = OneToken::new(By::Text);
    world.device.edit(&id(1), "theirs");
    let before = world.kept_by(&world.device);
    world.goes_on_from_this_side(&world.account, "by another device");
    sync_all(&world.device);
    assert_eq!(world.kept_by(&world.device), before);
}

/// Whoever built on it knew it
#[test]
fn of_an_ordinary_conflict_whose_other_side_is_replaced_nothing_more_is_kept() {
    let account = Account::new();
    let device = account.device();
    device.write(&id(1), "before");
    device.sync();
    account.change_there(&id(1), |note| note.content = "theirs".to_string());
    device.edit(&id(1), "mine");
    device.sync();
    let before = device.history_texts(&id(1));
    account.change_there(&id(1), |note| note.content = "theirs, longer".to_string());
    sync_all(&device);
    assert_eq!(device.conflict_text(&id(1)).as_deref(), Some("theirs, longer"));
    assert_eq!(device.history_texts(&id(1)), before);
    assert!(!before.contains("theirs"));
}
