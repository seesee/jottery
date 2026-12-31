//! Text that isn't saved yet when the program locks or ends, whatever is on the screen. It
//! goes the way it does in the program: by key presses, and by the ticks of the timer.

use std::time::Duration;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use zeroize::Zeroizing;

use super::vault::{Vault, PASSWORD};
use crate::db::Database;
use crate::models::Note;
use crate::repository::NoteRepository;
use crate::ui::app::App;
use crate::ui::state::AppState;

fn press(app: &mut App, key: KeyCode) {
    app.handle_key(KeyEvent::from(key)).unwrap();
}

fn press_ctrl(app: &mut App, key: char) {
    app.handle_key(KeyEvent::new(KeyCode::Char(key), KeyModifiers::CONTROL)).unwrap();
}

/// The timer, once the user has been away for longer than the setting allows
fn stay_away(app: &mut App) {
    app.key_manager.pretend_idle_for(Duration::from_secs(6 * 60));
    app.on_tick();
}

/// One note, open, with a text that `$EDITOR` left there and a tag that was typed
fn with_a_note_open() -> Vault {
    let mut vault = Vault::empty();
    let note = Note::new("As stored".to_string());
    vault.notes().create(&note, &vault.key).unwrap();
    vault.select(&note.id);
    let app = &mut vault.app;
    app.key_manager.set_master_key(vault.key);
    app.settings.auto_lock_timeout = 5;
    app.settings.auto_sync_interval_minutes = 0;
    app.apply_auto_lock_setting();
    press(app, KeyCode::Char('t'));
    for key in "new".chars() {
        press(app, KeyCode::Char(key));
    }
    press(app, KeyCode::Enter);
    press(app, KeyCode::Esc);
    app.note_input = "Typed for an hour".to_string();
    vault
}

/// The notes as another connection sees them, since a lock closes the app's own
fn stored(vault: &Vault) -> Vec<Note> {
    let db = Database::open_another(&vault.path(), PASSWORD).unwrap();
    NoteRepository::new(db.connection()).list(false, &vault.key).unwrap()
}

fn assert_stored(vault: &Vault, how: &str) {
    let notes = stored(vault);
    let states: Vec<_> = notes.iter().map(|note| (note.content.as_str(), note.tags.as_slice())).collect();
    assert_eq!(states, [("Typed for an hour", ["new".to_string()].as_slice())], "{how}");
}

#[test]
fn a_lock_behind_the_help_saves_what_was_typed() {
    let locks: [(&str, fn(&mut App)); 2] = [("the timer", stay_away), ("Ctrl+L", |app| press_ctrl(app, 'l'))];
    for (how, lock) in locks {
        for covered in [false, true] {
            let mut vault = with_a_note_open();
            if covered {
                press(&mut vault.app, KeyCode::Char('?'));
                press(&mut vault.app, KeyCode::Char('j'));
                assert!(matches!(vault.app.state, AppState::Help { .. }));
            }
            lock(&mut vault.app);
            assert!(matches!(vault.app.state, AppState::Locked) && vault.app.key.is_none());
            assert!(vault.app.note_input.is_empty() && vault.app.current_tags.is_empty());
            assert_eq!(vault.app.error, None);
            assert_stored(&vault, &format!("{how}, behind the help: {covered}"));
        }
    }
}

type Cover<'a> = &'a dyn Fn(Box<AppState>) -> AppState;

/// Only the help opens over a note today. The others are here so that it stays right.
#[test]
fn a_lock_saves_what_was_typed_whatever_covers_it() {
    let secret = || Zeroizing::new(String::new());
    let covers: [Cover; 14] = [
        &|previous| AppState::Help { previous, scroll_offset: 0 },
        &|previous| AppState::Settings { previous: Box::new(AppState::Help { previous, scroll_offset: 0 }) },
        &|previous| AppState::Settings { previous },
        &|previous| AppState::InputEmailForStatus { previous },
        &|previous| AppState::ShowRegistrationStatus { status_message: String::new(), previous },
        &|previous| AppState::RegisterInputEndpoint { previous },
        &|previous| AppState::RegisterInputEmail { endpoint: String::new(), previous },
        &|previous| AppState::RegisterInputPassword { endpoint: String::new(), email: String::new(), previous },
        &|previous| AppState::RegisterPendingApproval { endpoint: String::new(), email: String::new(), previous },
        &|previous| AppState::RegisterInputDeviceName { endpoint: String::new(), email: String::new(), password: secret(), previous },
        &|previous| AppState::ChangePasswordCurrent { previous },
        &|previous| AppState::ChangePasswordNew { current_password: secret(), previous },
        &|previous| AppState::ChangePasswordConfirm { current_password: secret(), new_password: secret(), previous },
        &|previous| *previous,
    ];
    for cover in covers {
        let mut vault = with_a_note_open();
        let open = std::mem::replace(&mut vault.app.state, AppState::Quit);
        vault.app.state = cover(Box::new(open));
        let name = format!("{:?}", vault.app.state);
        stay_away(&mut vault.app);
        assert_stored(&vault, &name);
    }
}

#[test]
fn ctrl_c_saves_what_was_typed() {
    for covered in [false, true] {
        let mut vault = with_a_note_open();
        if covered {
            press(&mut vault.app, KeyCode::Char('?'));
        }
        press_ctrl(&mut vault.app, 'c');
        assert!(vault.app.should_quit());
        assert_stored(&vault, &format!("behind the help: {covered}"));
    }
}

#[test]
fn ctrl_c_goes_back_to_the_note_if_it_can_t_be_saved() {
    let mut vault = with_a_note_open();
    vault.conn().execute_batch("CREATE TRIGGER full BEFORE UPDATE ON notes BEGIN SELECT RAISE(ABORT, 'disk full'); END").unwrap();
    press(&mut vault.app, KeyCode::Char('?'));
    press_ctrl(&mut vault.app, 'c');
    assert!(matches!(vault.app.state, AppState::NoteView), "where the message and the text are");
    assert!(vault.app.error.is_some());
    vault.conn().execute_batch("DROP TRIGGER full").unwrap();
    press_ctrl(&mut vault.app, 'c');
    assert!(vault.app.should_quit());
    assert_stored(&vault, "the second time");
}

/// What the main loop does after a signal, or once the terminal has gone
#[test]
fn the_end_of_the_program_saves_what_was_typed() {
    for covered in [false, true] {
        let mut vault = with_a_note_open();
        if covered {
            press(&mut vault.app, KeyCode::Char('?'));
        }
        assert_eq!(vault.app.save_before_ending(), None);
        assert_stored(&vault, &format!("behind the help: {covered}"));
    }

    // With no note open, what the last one left in the buffer is nothing to save
    let mut vault = with_a_note_open();
    press(&mut vault.app, KeyCode::Char('q'));
    vault.app.note_input = "Left over".to_string();
    assert_eq!(vault.app.save_before_ending(), None);
    assert_stored(&vault, "closed");
}
