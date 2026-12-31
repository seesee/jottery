//! A note is open, with text in it that isn't saved, while a sync brings its deletion. All of it
//! goes the way it does in the program: by key presses, with the sync on a thread of its own, and
//! the list reloaded when that is done.

use crossterm::event::{KeyCode, KeyEvent};
use rust_i18n::t;
use zeroize::Zeroizing;

use super::device::{id, Account, Device};
use super::entries::connect;
use crate::change_tests::vault::PASSWORD;
use crate::ui::app::App;
use crate::ui::operations::sync::{poll_background_sync, trigger_sync};
use crate::ui::state::AppState;

fn press(app: &mut App, key: KeyCode) {
    app.handle_key(KeyEvent::from(key)).unwrap();
}

/// The note was open when its deletion came. `typed` is what `$EDITOR` left in the note view.
fn open_while_deleted(typed: Option<&str>) -> (Account, Device, String) {
    let account = Account::new();
    let device = account.device();
    device.write(&id(1), "One");
    device.write(&id(2), "Two");
    let file = device.attach(&id(1), "a file");
    device.sync();
    connect(&device);
    account.delete_there(&id(1));
    device.act(|vault| {
        vault.select(&id(1));
        let app = &mut vault.app;
        app.unlock_password = Some(Zeroizing::new(PASSWORD.to_string()));
        app.enable_background_sync();
        press(app, KeyCode::Char('t'));
        press(app, KeyCode::Esc);
        assert!(matches!(app.state, AppState::NoteView));
        if let Some(typed) = typed {
            app.note_input = typed.to_string();
        }
        trigger_sync(app);
        app.sync_job.as_mut().unwrap().thread().join().unwrap();
        poll_background_sync(app);
        assert!(app.notes.iter().all(|note| note.id != id(1)), "the list doesn't have it any more");
        // Nothing else is to sync
        app.settings.sync_enabled = false;
    });
    (account, device, file)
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
