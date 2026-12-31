//! Text that isn't saved yet when the program locks or ends, whatever is on the screen. It
//! goes the way it does in the program: by key presses, and by the ticks of the timer.

use std::time::Duration;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use rust_i18n::t;
use zeroize::Zeroizing;

use super::vault::{Vault, PASSWORD};
use crate::crypto::CryptoService;
use crate::db::Database;
use crate::models::{Note, SyntaxLanguage};
use crate::repository::{NoteRepository, SettingsRepository};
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
    let mut note = Note::new("As stored".to_string());
    note.syntax_language = SyntaxLanguage::Python;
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
    let locks: [fn(&mut App); 2] = [stay_away, |app| press_ctrl(app, 'l')];
    for (lock, how) in locks.into_iter().zip(["the timer", "Ctrl+L"]) {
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

fn new_note_has_it(vault: &Vault, id: &str) {
    let mut notes = stored(vault);
    notes.sort_by_key(|note| note.id != id);
    let states: Vec<_> = notes.iter().map(|note| (note.content.as_str(), note.tags.len(), note.locked)).collect();
    assert_eq!(states, [("As stored", 0, true), ("Typed for an hour", 1, false)]);
}

/// Another device has locked the note since it was opened. The list can know it already.
#[test]
fn a_text_for_a_note_that_was_locked_meanwhile_goes_into_a_new_one() {
    type End = fn(&mut App) -> Option<String>;
    let ends: [End; 2] = [|app| { stay_away(app); app.error.clone() }, App::save_before_ending];
    for end in ends {
        for is_listed in [false, true] {
            let mut vault = with_a_note_open();
            let mut note = vault.app.notes[0].clone();
            note.locked = true;
            vault.notes().update(&note, &vault.key).unwrap();
            if is_listed {
                crate::ui::operations::notes::load_notes(&mut vault.app).unwrap();
            }
            assert_eq!(end(&mut vault.app), Some(t!("note.locked_saved_as_new").to_string()));
            new_note_has_it(&vault, &note.id);
        }
    }
}

/// With the user there, the text stays where it is, for them to say what becomes of it.
#[test]
fn a_locked_note_is_only_told_of_while_the_user_is_there() {
    let mut vault = with_a_note_open();
    let mut note = vault.app.notes[0].clone();
    note.locked = true;
    vault.notes().update(&note, &vault.key).unwrap();
    crate::ui::operations::notes::load_notes(&mut vault.app).unwrap();
    press(&mut vault.app, KeyCode::Char('q'));
    assert!(matches!(vault.app.state, AppState::NoteView) && vault.app.save_failed);
    assert_eq!(vault.app.note_input, "Typed for an hour");
    assert_eq!(stored(&vault).len(), 1);
}

const DISK_FULL: &str = "CREATE TRIGGER full BEFORE UPDATE ON notes BEGIN SELECT RAISE(ABORT, 'disk full'); END;
    CREATE TRIGGER full_too BEFORE INSERT ON notes BEGIN SELECT RAISE(ABORT, 'disk full'); END;";
const DISK_FREED: &str = "DROP TRIGGER full; DROP TRIGGER full_too;";

/// Locked by the timer, with a text that nothing could be done with
fn with_a_kept_text() -> Vault {
    keep(with_a_note_open())
}

fn keep(mut vault: Vault) -> Vault {
    crate::vault::store_local_envelope(vault.conn(), &CryptoService::new(), PASSWORD, &vault.key).unwrap();
    vault.app.is_new_database = false;
    vault.conn().execute_batch(DISK_FULL).unwrap();
    stay_away(&mut vault.app);
    assert!(matches!(vault.app.state, AppState::Locked) && vault.app.key.is_none());
    assert_eq!(vault.app.error, Some(t!("note.kept_until_unlock").to_string()));
    vault
}

fn another(vault: &Vault) -> Database {
    Database::open_another(&vault.path(), PASSWORD).unwrap()
}

fn unlock(app: &mut App, password: &str) {
    for key in password.chars() {
        press(app, KeyCode::Char(key));
    }
    press(app, KeyCode::Enter);
}

#[test]
fn a_text_that_a_lock_can_t_save_is_saved_by_the_next_unlock() {
    let mut vault = with_a_kept_text();
    let app = &vault.app;
    assert!(app.note_input.is_empty() && app.current_tags.is_empty() && app.editing_note_id.is_none());
    let kept = serde_json::to_string(&app.kept_text.as_ref().unwrap().sealed).unwrap();
    assert!(!kept.contains("Typed") && !kept.contains("new"), "it's encrypted");
    another(&vault).connection().execute_batch(DISK_FREED).unwrap();

    unlock(&mut vault.app, "not the password");
    assert!(matches!(vault.app.state, AppState::Locked) && vault.app.kept_text.is_some());

    unlock(&mut vault.app, PASSWORD);
    let app = &vault.app;
    assert!(matches!(app.state, AppState::NoteList) && app.kept_text.is_none());
    assert_eq!(app.error, None);
    assert!(app.note_input.is_empty() && app.editing_note_id.is_none());
    assert_eq!(app.notes.iter().map(|note| note.content.as_str()).collect::<Vec<_>>(), ["Typed for an hour"]);
    assert_stored(&vault, "after the unlock");
}

#[test]
fn a_kept_text_whose_note_was_locked_or_deleted_meanwhile_goes_into_a_new_one() {
    for told in ["note.locked_saved_as_new", "note.deleted_saved_as_new"] {
        let mut vault = with_a_kept_text();
        let id = stored(&vault).remove(0).id;
        {
            let db = another(&vault);
            let notes = NoteRepository::new(db.connection());
            db.connection().execute_batch(DISK_FREED).unwrap();
            if told.contains("locked") {
                let note = notes.get(&id, &vault.key).unwrap().unwrap();
                notes.update(&Note { locked: true, ..note }, &vault.key).unwrap();
            } else {
                notes.delete(&id, &vault.key).unwrap();
                notes.empty_trash(&vault.key).unwrap();
            }
        }
        unlock(&mut vault.app, PASSWORD);
        assert_eq!(vault.app.error, Some(t!(told).to_string()));
        if told.contains("locked") {
            new_note_has_it(&vault, &id);
        } else {
            assert_stored(&vault, told);
        }
        assert!(stored(&vault).iter().all(|note| note.syntax_language == SyntaxLanguage::Python), "what the old one was");
    }
}

/// What is stored of the note can't be read any more, so a sync has taken it off the list.
#[test]
fn a_text_whose_note_can_t_be_read_any_more_goes_into_a_new_one() {
    const DAMAGE: &str = "UPDATE notes SET content = 'damaged'";
    type End = fn(&mut App) -> Option<String>;
    let ends: [End; 3] = [
        |app| { press(app, KeyCode::Char('q')); app.error.clone() },
        |app| { stay_away(app); app.error.clone() },
        App::save_before_ending,
    ];
    for end in ends {
        let mut vault = with_a_note_open();
        vault.conn().execute_batch(DAMAGE).unwrap();
        crate::ui::operations::notes::load_notes(&mut vault.app).unwrap();
        assert_eq!(end(&mut vault.app), Some(t!("note.deleted_saved_as_new").to_string()));
        assert_stored(&vault, "in a new note");
    }

    let mut vault = with_a_kept_text();
    another(&vault).connection().execute_batch(&format!("{DISK_FREED} {DAMAGE}")).unwrap();
    unlock(&mut vault.app, PASSWORD);
    assert!(matches!(vault.app.state, AppState::NoteList) && vault.app.kept_text.is_none());
    assert_eq!(vault.app.error, Some(t!("note.deleted_saved_as_new").to_string()));
    assert_stored(&vault, "after the unlock");
}

/// Another process has stored something for the note between the lock and the unlock
fn change_elsewhere(vault: &Vault, change: impl FnOnce(&mut Note)) -> String {
    let db = another(vault);
    db.connection().execute_batch(DISK_FREED).unwrap();
    let notes = NoteRepository::new(db.connection());
    let mut note = notes.list(false, &vault.key).unwrap().remove(0);
    change(&mut note);
    notes.update(&note, &vault.key).unwrap();
    note.id
}

fn text_and_tags(vault: &Vault, first: &str) -> Vec<(String, String)> {
    let mut notes = stored(vault);
    notes.sort_by_key(|note| note.id != first);
    notes.into_iter().map(|note| (note.content, note.tags.join(" "))).collect()
}

/// Or the newer one would be in the history only, with nobody told.
#[test]
fn a_kept_text_doesn_t_replace_a_newer_state_of_its_note() {
    let changes: [(fn(&mut Note), _); 2] = [
        (|note| note.content = "Newer, from elsewhere".to_string(), ("Newer, from elsewhere", "")),
        (|note| note.tags = vec!["elsewhere".to_string()], ("As stored", "elsewhere")),
    ];
    for is_saved_at_once in [true, false] {
        for (change, theirs) in changes {
            let mut vault = with_a_kept_text();
            let id = change_elsewhere(&vault, change);
            if !is_saved_at_once {
                another(&vault).connection().execute_batch(DISK_FULL).unwrap();
            }
            unlock(&mut vault.app, PASSWORD);
            if !is_saved_at_once {
                assert!(matches!(vault.app.state, AppState::NoteView));
                vault.conn().execute_batch(DISK_FREED).unwrap();
                press(&mut vault.app, KeyCode::Char('q'));
            }
            assert!(matches!(vault.app.state, AppState::NoteList));
            assert_eq!(vault.app.error, Some(t!("note.changed_saved_as_new").to_string()));
            let expected = [theirs, ("Typed for an hour", "new")].map(|(text, tags)| (text.to_string(), tags.to_string()));
            assert_eq!(text_and_tags(&vault, &id), expected, "at once: {is_saved_at_once}");
        }
    }
}

/// A tag was all that was typed, so it's all that changes.
#[test]
fn a_kept_tag_leaves_a_newer_state_of_its_note_as_it_is() {
    let mut vault = with_a_note_open();
    vault.app.note_input = "As stored".to_string();
    let mut vault = keep(vault);
    let id = change_elsewhere(&vault, |note| {
        note.content = "Newer, from elsewhere".to_string();
        note.tags = vec!["elsewhere".to_string()];
    });
    unlock(&mut vault.app, PASSWORD);
    assert_eq!(vault.app.error, None);
    assert_eq!(text_and_tags(&vault, &id), [("Newer, from elsewhere".to_string(), "elsewhere new".to_string())]);
}

/// Saving it starts the first sync after the unlock, which is the one that sees to the server's key.
#[test]
fn the_sync_that_a_kept_text_starts_checks_the_key_on_the_server() {
    let mut vault = with_a_kept_text();
    {
        let db = another(&vault);
        db.connection().execute_batch(DISK_FREED).unwrap();
        let settings = SettingsRepository::new(db.connection());
        let mut synced = settings.get().unwrap();
        synced.sync_enabled = true;
        // Nobody answers there
        synced.sync_endpoint = Some("http://127.0.0.1:1".to_string());
        settings.update(&synced).unwrap();
    }
    vault.app.enable_background_sync();
    unlock(&mut vault.app, PASSWORD);
    assert_eq!(vault.app.all_notes()[0].content, "Typed for an hour");
    let job = vault.app.sync_job.as_mut().unwrap();
    assert!(job.is_server_key_checked);
    job.thread().join().unwrap();
}

/// The user is there now, and can try again.
#[test]
fn a_kept_text_that_still_can_t_be_saved_is_open_after_the_unlock() {
    let mut vault = with_a_kept_text();
    unlock(&mut vault.app, PASSWORD);
    assert!(matches!(vault.app.state, AppState::NoteView) && vault.app.save_failed && vault.app.error.is_some());
    assert_eq!(vault.app.note_input, "Typed for an hour");

    // Nor is it lost if they go away again
    vault.app.settings.auto_lock_timeout = 5;
    vault.app.apply_auto_lock_setting();
    stay_away(&mut vault.app);
    unlock(&mut vault.app, PASSWORD);

    vault.conn().execute_batch(DISK_FREED).unwrap();
    press(&mut vault.app, KeyCode::Char('q'));
    assert!(matches!(vault.app.state, AppState::NoteList));
    assert_stored(&vault, "by closing the note");
}

#[test]
fn quitting_with_a_kept_text_takes_a_second_key() {
    let quits: [fn(&mut App); 3] = [|app| press(app, KeyCode::Esc), |app| press_ctrl(app, 'q'), |app| press_ctrl(app, 'c')];
    for quit in quits {
        let mut vault = with_a_kept_text();
        vault.app.error = None;
        quit(&mut vault.app);
        assert!(!vault.app.should_quit());
        assert_eq!(vault.app.error, Some(t!("note.kept_until_unlock").to_string()));
        quit(&mut vault.app);
        assert!(vault.app.should_quit());

        let mut vault = with_a_note_open();
        press_ctrl(&mut vault.app, 'l');
        quit(&mut vault.app);
        assert!(vault.app.should_quit(), "with none it takes one");
    }
}
