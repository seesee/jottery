//! A note is open, with text in it that isn't saved, while a sync brings its deletion or a lock. All of it
//! goes the way it does in the program: by key presses, with the sync on a thread of its own, and
//! the list reloaded when that is done.

use crossterm::event::{KeyCode, KeyEvent};
use rust_i18n::t;
use zeroize::Zeroizing;

use super::device::{id, long_ago, Account, Device};
use crate::change_tests::vault::token;
use super::entries::connect;
use crate::test_support::database_password;
use crate::db::Database;
use crate::sealed_body::NoteBody;
use crate::sealed_sync::lock;
use crate::ui::app::App;
use crate::ui::operations::sync::{poll_background_sync, trigger_sync, NoteAsOpened, VaultGate};
use crate::ui::state::AppState;
use crate::ui::terminal::with_terminal_suspended;

fn press(app: &mut App, key: KeyCode) {
    app.handle_key(KeyEvent::from(key)).unwrap();
}

/// The note was open when `change_there` came. `typed` is what `$EDITOR` left in the note view.
fn open_while(typed: Option<&str>, change_there: impl FnOnce(&Account)) -> (Account, Device, String) {
    let account = Account::new();
    let device = account.device();
    device.write(&id(1), "One");
    device.write(&id(2), "Two");
    let file = device.attach(&id(1), "a file");
    device.sync();
    connect(&device);
    change_there(&account);
    device.act(|vault| {
        vault.select(&id(1));
        let app = &mut vault.app;
        app.unlock_password = Some(Zeroizing::new(database_password().to_string()));
        app.enable_background_sync();
        press(app, KeyCode::Char('t'));
        press(app, KeyCode::Esc);
        assert!(matches!(app.state, AppState::NoteView));
        if let Some(typed) = typed {
            app.note_input = typed.to_string();
        }
        sync_behind(app);
        // Nothing else is to sync
        app.settings.sync_enabled = false;
    });
    (account, device, file)
}

fn sync_behind(app: &mut App) {
    trigger_sync(app);
    app.sync_job.as_mut().unwrap().thread().join().unwrap();
    poll_background_sync(app);
}

fn open_while_deleted(typed: Option<&str>) -> (Account, Device, String) {
    let opened = open_while(typed, |account| {
        account.delete_there(&id(1));
    });
    assert!(opened.1.vault.borrow().app.notes.iter().all(|note| note.id != id(1)), "the list doesn't have it any more");
    opened
}

fn new_notes(device: &Device) -> Vec<crate::models::Note> {
    device.notes().list(false, &device.key).unwrap().into_iter().filter(|note| ![id(1), id(2)].contains(&note.id)).collect()
}

fn assert_saved_as_new(device: &Device, file: &str) {
    let new = new_notes(device);
    assert_eq!(new.iter().map(|note| note.content.as_str()).collect::<Vec<_>>(), ["Typed for an hour"]);
    assert_eq!(new[0].attachments.iter().map(|file| file.id.as_str()).collect::<Vec<_>>(), [file]);
    assert_eq!(device.text(&id(1)), "One", "the one in the bin is as it was");
    assert_eq!(device.vault.borrow().app.error.as_deref(), Some(t!("note.deleted_saved_as_new").as_ref()));
}

#[test]
fn a_text_whose_note_was_deleted_meanwhile_is_saved_by_closing_the_note() {
    let (_account, device, file) = open_while_deleted(Some("Typed for an hour"));
    press(&mut device.vault.borrow_mut().app, KeyCode::Char('q'));
    assert_saved_as_new(&device, &file);
    let vault = device.vault.borrow();
    assert!(matches!(vault.app.state, AppState::NoteList) && !vault.app.save_failed);
    assert!(vault.app.notes.iter().any(|note| note.content == "Typed for an hour"));
}

#[test]
fn a_text_whose_note_was_deleted_meanwhile_is_saved_by_locking() {
    let (_account, device, file) = open_while_deleted(Some("Typed for an hour"));
    device.vault.borrow_mut().app.lock();
    assert_saved_as_new(&device, &file);
    assert!(device.vault.borrow().app.note_input.is_empty());
}

#[test]
fn an_open_note_that_was_only_read_leaves_nothing_when_it_is_deleted() {
    for locks in [false, true] {
        let (_account, device, _) = open_while_deleted(None);
        {
            let app = &mut device.vault.borrow_mut().app;
            if locks { app.lock() } else { press(app, KeyCode::Char('q')) }
            assert!(!matches!(app.state, AppState::NoteView));
            assert_eq!(app.error, None);
        }
        assert!(new_notes(&device).is_empty());
    }
}

/// Another device has locked or archived it, and may have written in it before that. It's stored as
/// it came: a conflict, as any other change to an open note is, would let the text into it.
#[test]
fn a_note_that_another_device_locks_or_archives_while_it_is_open_stays_as_it_arrived() {
    let closings: [fn(&mut NoteBody); 3] = [
        |body| body.locked = true,
        |body| body.archived = true,
        |body| { body.locked = true; body.content = "One, and more".to_string() },
    ];
    for closing in closings {
        for typed in [None, Some("Typed for an hour")] {
            let mut arrived = None;
            let (account, device, file) = open_while(typed, |account| arrived = Some(account.change_there(&id(1), closing)));
            let arrived = arrived.unwrap();
            press(&mut device.vault.borrow_mut().app, KeyCode::Char('q'));

            assert!(device.conflict(&id(1)).is_none());
            let note = device.note(&id(1));
            assert_eq!((&note.content, note.locked, note.archived), (&arrived.content, arrived.locked, arrived.archived));
            assert_eq!(note.content_hash.as_ref(), Some(&arrived.content_hash));
            assert!(!device.is_unsent(&id(1)) && device.history(&id(1)).is_empty());
            let told = device.vault.borrow().app.error.clone();
            let new = new_notes(&device);
            if typed.is_none() {
                assert!(new.is_empty() && told.is_none(), "{told:?}");
                continue;
            }
            assert_eq!(told.as_deref(), Some(t!("note.closed_saved_as_new").as_ref()));
            assert_eq!(new.iter().map(|note| note.content.as_str()).collect::<Vec<_>>(), ["Typed for an hour"]);
            assert_eq!(new[0].attachments.iter().map(|file| file.id.as_str()).collect::<Vec<_>>(), [file.as_str()]);
            device.sync();
            assert_eq!(account.note(&id(1)).unwrap().content_hash, arrived.content_hash);
            assert_eq!(account.note(&new[0].id).unwrap().content, "Typed for an hour");
        }
    }
}

/// The server has the same note with other dates and another chain, as version 1 leaves them. They're
/// stored under the open note, and what is typed goes on from there.
#[test]
fn what_is_typed_goes_on_from_the_dates_and_chain_that_came_while_the_note_was_open() {
    for typed in [None, Some("Typed for an hour")] {
        let mut there = None;
        let (account, device, _) = open_while(typed, |account| {
            let mut body = account.note(&id(1)).unwrap();
            (body.modified_at, body.created_at) = (long_ago(), long_ago());
            body.hash_chain.push(token("other"));
            account.put_note(body.clone());
            there = Some(body);
        });
        let there = there.unwrap();
        assert!(device.conflict(&id(1)).is_none());
        press(&mut device.vault.borrow_mut().app, KeyCode::Char('q'));
        device.sync();
        assert!(device.conflict(&id(1)).is_none() && !device.is_unsent(&id(1)) && new_notes(&device).is_empty());
        let now = account.note(&id(1)).unwrap();
        assert_eq!((now.content.as_str(), now.created_at), (typed.unwrap_or("One"), there.created_at));
        assert!(now.hash_chain.ends_with(&there.hash_chain), "{typed:?}");
        assert_eq!((now.modified_at == there.modified_at, now.attachments.len()), (typed.is_none(), 1), "{typed:?}");
    }
}

/// The next change comes while the note is open still, in a later round of the same sync, or in
/// another after a key press, when the list has the note locked by then. It isn't one for the user
/// to choose about: both sides would be of other devices.
#[test]
fn a_change_after_the_lock_of_an_open_note_is_no_conflict() {
    let closings = [(|body| body.locked = true) as fn(&mut NoteBody), |body| body.archived = true];
    for (closing, is_key_pressed) in closings.into_iter().flat_map(|closing| [(closing, false), (closing, true)]) {
        let (account, device, _) = open_while(Some("Typed for an hour"), |account| {
            account.change_there(&id(1), closing);
        });
        account.change_there(&id(1), |body| body.content = "One, and more".to_string());
        device.act(|vault| {
            if is_key_pressed {
                press(&mut vault.app, KeyCode::Char('j'));
                assert!(vault.app.notes.iter().any(|note| note.id == id(1) && (note.locked || note.archived)));
            }
            vault.app.settings.sync_enabled = true;
            sync_behind(&mut vault.app);
            vault.app.settings.sync_enabled = false;
            press(&mut vault.app, KeyCode::Char('q'));
        });
        assert!(device.conflict(&id(1)).is_none());
        assert_eq!(device.text(&id(1)), "One, and more");
        assert_eq!(new_notes(&device).iter().map(|note| note.content.as_str()).collect::<Vec<_>>(), ["Typed for an hour"]);
    }
}

/// Another device has taken the file out as well, but the text here may show it. It stays for as
/// long as the note is open, and goes with the next sync if nothing took it over.
#[test]
fn a_file_taken_out_elsewhere_with_the_lock_goes_into_the_new_note() {
    for typed in [None, Some("Typed for an hour")] {
        let (account, device, file) = open_while(typed, |account| {
            account.change_there(&id(1), |body| {
                body.locked = true;
                body.attachments.clear();
            });
        });
        assert!(device.files().is_held(&file).unwrap(), "as long as the note is open");
        press(&mut device.vault.borrow_mut().app, KeyCode::Char('q'));

        let new = new_notes(&device);
        let files: Vec<_> = new.iter().flat_map(|note| &note.attachments).map(|file| file.id.clone()).collect();
        assert_eq!(files, typed.iter().map(|_| file.clone()).collect::<Vec<_>>());
        device.sync();
        assert_eq!(device.files().is_held(&file).unwrap(), typed.is_some());
        if typed.is_some() {
            assert_eq!(account.note(&new[0].id).unwrap().attachments.len(), 1);
        }
    }
}

/// The sync is of another copy of the program, such as the command, which has no note open itself.
#[test]
fn a_file_of_an_open_note_outlasts_the_sync_of_another_copy_of_the_program() {
    for typed in [None, Some("Typed for an hour")] {
        let account = Account::new();
        let device = account.device();
        device.write(&id(1), "One");
        let file = device.attach(&id(1), "a file");
        device.sync();
        device.act(|vault| {
            vault.select(&id(1));
            press(&mut vault.app, KeyCode::Char('t'));
            press(&mut vault.app, KeyCode::Esc);
            if let Some(typed) = typed {
                vault.app.note_input = typed.to_string();
            }
        });
        account.change_there(&id(1), |body| {
            body.locked = true;
            body.attachments.clear();
        });
        device.sync();
        assert!(device.files().is_held(&file).unwrap(), "as long as the note is open");

        press(&mut device.vault.borrow_mut().app, KeyCode::Char('q'));
        let files: Vec<_> = new_notes(&device).iter().flat_map(|note| &note.attachments).map(|file| file.id.clone()).collect();
        assert_eq!(files, typed.iter().map(|_| file.clone()).collect::<Vec<_>>());
        device.sync();
        assert_eq!(device.files().is_held(&file).unwrap(), typed.is_some());
    }
}

/// One that this device hasn't fetched yet is still the note's, and the next sync can fetch it.
#[test]
fn a_file_that_hasn_t_come_yet_goes_into_the_new_note_too() {
    let (_account, device, file) = open_while(Some("Typed for an hour"), |account| {
        account.change_there(&id(1), |body| body.locked = true);
    });
    device.conn().execute("DELETE FROM attachments WHERE id = ?1", [&file]).unwrap();
    press(&mut device.vault.borrow_mut().app, KeyCode::Char('q'));
    assert_eq!(new_notes(&device)[0].attachments.iter().map(|file| file.id.as_str()).collect::<Vec<_>>(), [file.as_str()]);
    device.sync();
    assert!(device.files().is_held(&file).unwrap());
}

/// What was saved before the lock came is a conflict, as always.
#[test]
fn an_edit_from_before_a_lock_elsewhere_is_a_conflict_still() {
    let account = Account::new();
    let device = account.device();
    device.write(&id(1), "One");
    device.sync();
    device.edit(&id(1), "Saved here");
    account.change_there(&id(1), |body| body.locked = true);
    device.link.gate.set_open_note(Some(NoteAsOpened::new(&id(1), None)));
    device.sync();
    assert_eq!(device.text(&id(1)), "Saved here");
    assert_eq!(device.conflict_text(&id(1)).as_deref(), Some("One"));
}

/// Open a note the way the list does: `$EDITOR` runs within the key press, which has the gate.
fn edit_from_the_list(app: &mut App, note_id: &str, while_open: impl FnOnce() + Send) {
    let gate = app.sync_gate.clone();
    let _held = gate.hold();
    let note = app.notes.iter().find(|note| note.id == note_id).unwrap().clone();
    app.note_input = note.content;
    app.current_tags = note.tags;
    app.editing_note_id = Some(note.id);
    with_terminal_suspended(app, || {
        while_open();
        Ok(())
    }).unwrap();
    assert!(!is_free(&gate), "the rest of the key press has the gate again");
}

/// As another thread finds it
fn is_free(gate: &VaultGate) -> bool {
    std::thread::scope(|scope| scope.spawn(|| gate.try_hold().is_some()).join().unwrap())
}

/// An editor can be open for a day. A sync that waited for it all that time would keep the lock,
/// and with it every other copy of the program from syncing.
#[test]
fn a_sync_goes_on_while_the_editor_is_open() {
    let account = Account::new();
    let device = account.device();
    device.write(&id(1), "One");
    device.write(&id(2), "Two");
    device.sync();
    connect(&device);
    account.change_there(&id(1), |body| body.content = "One, there".to_string());
    account.change_there(&id(2), |body| body.content = "Two, there".to_string());

    device.act(|vault| {
        let path = vault.path();
        let app = &mut vault.app;
        app.unlock_password = Some(Zeroizing::new(database_password().to_string()));
        app.enable_background_sync();
        let held = app.sync_gate.clone();
        let held = held.hold();
        trigger_sync(app);
        let thread = app.sync_job.as_mut().unwrap().thread();
        drop(held);

        edit_from_the_list(app, &id(1), move || {
            let (ended, end) = std::sync::mpsc::channel();
            std::thread::spawn(move || ended.send(thread.join().is_ok()));
            assert_eq!(end.recv_timeout(std::time::Duration::from_secs(20)), Ok(true), "the sync waits for the editor");
            let another = Database::open_another(&path, database_password()).unwrap();
            assert!(lock::alone(another.connection()).is_some());
        });
        assert!(app.notes.iter().any(|note| note.content == "Two, there"), "the list has what came meanwhile");
    });
    assert_eq!(device.text(&id(1)), "One", "a change to the open note is for the user to settle");
    assert_eq!(device.conflict_text(&id(1)).as_deref(), Some("One, there"));
}

/// Its sync has no lock that keeps another out, so it goes on as it did.
#[test]
fn a_device_that_has_not_joined_keeps_the_gate_while_the_editor_is_open() {
    let account = Account::new();
    let device = account.device();
    device.write(&id(1), "One");
    device.sealed().leave().unwrap();
    device.act(|vault| {
        let gate = vault.app.sync_gate.clone();
        edit_from_the_list(&mut vault.app, &id(1), || assert!(!is_free(&gate)));
    });
}
