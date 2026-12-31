//! Text that isn't saved yet when the program locks or ends, whatever is on the screen. It
//! goes the way it does in the program: by key presses, and by the ticks of the timer.

use std::time::Duration;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use rust_i18n::t;
use zeroize::Zeroizing;

use super::vault::Vault;
use crate::crypto::CryptoService;
use crate::db::Database;
use crate::models::{Note, SyntaxLanguage};
use crate::repository::{NoteRepository, SettingsRepository};
use crate::test_support::{database_password, made_up};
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
    with_a_note_open_that_was(|_| {})
}

fn with_a_note_open_that_was(before: fn(&mut Note)) -> Vault {
    let mut vault = Vault::empty();
    let mut note = Note::new("As stored".to_string());
    before(&mut note);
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
    let db = Database::open_another(&vault.path(), database_password()).unwrap();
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

type End = fn(&mut App) -> Option<String>;
/// Each way that a text leaves the note view. The lock wipes the app, so what it says goes with it.
const ENDS: [(&str, End); 5] = [
    ("closed", |app| { press(app, KeyCode::Char('q')); app.error.clone() }),
    ("the timer", |app| { stay_away(app); app.error.clone() }),
    ("Ctrl+L", |app| { press_ctrl(app, 'l'); app.error.clone() }),
    // As the main loop does it, which prints this once the screen is the shell's again
    ("Ctrl+C", |app| { press_ctrl(app, 'c'); assert!(app.should_quit()); app.save_before_ending() }),
    ("the end of the program", App::save_before_ending),
];

fn lock(note: &mut Note) {
    note.locked = true;
}

fn archive(note: &mut Note) {
    note.archived = true;
}

/// Everything of a note that this could change
fn rows_of(vault: &Vault, id: &str) -> impl PartialEq + std::fmt::Debug {
    let note = |notes: Vec<Note>| notes.into_iter().find(|note| note.id == id).map(|note| format!("{note:?}"));
    let db = another(vault);
    let versions = crate::repository::NoteVersionRepository::new(db.connection()).get_versions_for_note(id, &vault.key).unwrap();
    (note(all_stored(vault)), versions.len())
}

/// Archived ones too
fn all_stored(vault: &Vault) -> Vec<Note> {
    NoteRepository::new(another(vault).connection()).list_not_deleted(&vault.key).unwrap().notes
}

/// Another device has locked or archived the note since it was opened, or another copy of the
/// program has. The list can know it already. What was typed is in a new note then, once, and the
/// old one stays as it arrived.
#[test]
fn a_text_for_a_note_that_was_locked_or_archived_meanwhile_goes_into_a_new_one() {
    for is_joined in [false, true] {
        for (closing, close) in [("locked", lock as fn(&mut Note)), ("archived", archive)] {
            for is_listed in [false, true] {
                for (how, end) in ENDS {
                    let name = format!("{closing}, {how}, joined: {is_joined}, listed: {is_listed}");
                    let mut vault = with_a_note_open();
                    if is_joined {
                        vault.join(1);
                    }
                    let mut note = vault.app.notes[0].clone();
                    close(&mut note);
                    // It can have another text as well
                    note.content = "As it arrived".to_string();
                    vault.notes().store_as_given(&note, &vault.key).unwrap();
                    let before = rows_of(&vault, &note.id);
                    if is_listed {
                        crate::ui::operations::notes::load_notes(&mut vault.app).unwrap();
                    }

                    assert_eq!(end(&mut vault.app), Some(t!("note.closed_saved_as_new").to_string()), "{name}");
                    assert!(!matches!(vault.app.state, AppState::NoteView) || how == "the end of the program", "{name}");
                    assert_eq!(rows_of(&vault, &note.id), before, "{name}");
                    let new: Vec<_> = all_stored(&vault).into_iter().filter(|other| other.id != note.id).collect();
                    let states: Vec<_> = new.iter()
                        .map(|new| (new.content.as_str(), new.tags.join(" "), new.locked, new.archived, new.pinned, new.syntax_language))
                        .collect();
                    assert_eq!(states, [("Typed for an hour", "new".to_string(), false, false, false, SyntaxLanguage::Python)], "{name}");
                    assert!(new[0].needs_sync, "{name}");
                }
            }
        }
    }
}

/// Whoever opens an archived note sees that it is, and means that one
#[test]
fn a_text_for_a_note_that_was_archived_when_it_was_opened_stays_in_it() {
    for is_joined in [false, true] {
        for (how, end) in ENDS {
            let mut vault = with_a_note_open_that_was(archive);
            if is_joined {
                vault.join(1);
            }
            assert_eq!(end(&mut vault.app), None, "{how}, joined: {is_joined}");
            let states: Vec<_> = all_stored(&vault).into_iter().map(|note| (note.content, note.tags.join(" "), note.archived)).collect();
            assert_eq!(states, [("Typed for an hour".to_string(), "new".to_string(), true)], "{how}, joined: {is_joined}");
        }
    }
}

/// A tag is typed too. Nothing typed is nothing to keep, whatever text arrived with the lock.
#[test]
fn only_what_was_typed_in_a_note_that_was_locked_meanwhile_goes_into_a_new_one() {
    const STORED: &str = "As stored";
    type Side = (&'static str, &'static [&'static str]);
    // What is in the note view, what arrived with the lock, and whether there is something to keep
    let cases: [(Side, Side, bool); 5] = [
        ((STORED, &["new"]), (STORED, &[]), true),
        ((STORED, &["new"]), (STORED, &["new"]), false),
        ((STORED, &[]), ("As it arrived", &["theirs"]), false),
        (("Typed for an hour", &[]), ("Typed for an hour", &[]), false),
        ((" ", &[]), (STORED, &[]), false),
    ];
    for ((typed, tags), (arrived, their_tags), is_kept) in cases {
        for is_listed in [false, true] {
            let owned = |tags: &[&str]| tags.iter().map(|tag| tag.to_string()).collect::<Vec<_>>();
            let mut vault = with_a_note_open();
            vault.app.note_input = typed.to_string();
            vault.app.current_tags = owned(tags);
            let note = Note { locked: true, content: arrived.to_string(), tags: owned(their_tags), ..vault.app.notes[0].clone() };
            vault.notes().store_as_given(&note, &vault.key).unwrap();
            if is_listed {
                crate::ui::operations::notes::load_notes(&mut vault.app).unwrap();
            }
            press(&mut vault.app, KeyCode::Char('q'));
            assert!(matches!(vault.app.state, AppState::NoteList), "{typed} {tags:?}");
            assert_eq!(all_stored(&vault).len(), 1 + is_kept as usize, "{typed} {tags:?}, listed: {is_listed}");
            assert_eq!(vault.app.error.is_some(), is_kept, "{typed} {tags:?}");
            let stored = vault.note(&note.id);
            assert_eq!((stored.content.as_str(), stored.tags, stored.locked), (arrived, owned(their_tags), true));
        }
    }
}

/// Another copy of the program has changed the note since it was opened, and the list may know it.
/// Before a device joins, a save took what the list had when the note was opened, and wrote it all.
#[test]
fn a_save_leaves_what_another_copy_of_the_program_changed() {
    for is_joined in [false, true] {
        for is_listed in [false, true] {
            for is_typed in [false, true] {
                let name = format!("joined: {is_joined}, listed: {is_listed}, typed: {is_typed}");
                let mut vault = with_a_note_open();
                if is_joined {
                    vault.join(1);
                }
                if !is_typed {
                    vault.app.note_input = "As stored".to_string();
                    vault.app.current_tags.clear();
                }
                let note = Note { content: "By the other".to_string(), pinned: true, color: Some("red".to_string()), ..vault.app.notes[0].clone() };
                vault.notes().update(&note, &vault.key).unwrap();
                if is_listed {
                    crate::ui::operations::notes::load_notes(&mut vault.app).unwrap();
                }
                press(&mut vault.app, KeyCode::Char('q'));

                let stored = vault.note(&note.id);
                assert_eq!((stored.pinned, stored.color.as_deref()), (true, Some("red")), "{name}");
                let history: Vec<_> = vault.versions().get_versions_for_note(&note.id, &vault.key).unwrap()
                    .into_iter().map(|version| version.content).collect();
                if is_typed {
                    assert_eq!(stored.content, "Typed for an hour", "{name}");
                    assert_eq!(history, ["By the other"], "{name}");
                } else {
                    assert_eq!(stored.content, "By the other", "{name}");
                    assert!(history.is_empty(), "{name}");
                }
                assert_eq!(all_stored(&vault).len(), 1, "{name}");
            }
        }
    }
}

/// Before a device joins, a save brings back a note that went into the bin while it was open, as it
/// always did. It's in the list still, so nobody would look for the text in the bin. Once joined, it
/// goes into a new note.
#[test]
fn a_save_brings_a_note_back_from_the_bin_until_the_device_joins() {
    type Bin = fn(&NoteRepository, &str, &[u8; 32]);
    let bins: [(&str, Bin); 2] = [
        ("by another copy of the program", |notes, id, key| notes.delete(id, key).unwrap()),
        ("by another device, whose deletion another copy's sync brought", |notes, id, _| {
            notes.hold_deletion(id).unwrap();
            assert_eq!(notes.apply_held_deletions(chrono::Utc::now()).unwrap(), 1);
        }),
    ];
    for (whose, bin) in bins {
        for (how, end) in ENDS {
            for (is_joined, is_typed) in [(false, true), (false, false), (true, true)] {
                let name = format!("{whose}, {how}, joined: {is_joined}, typed: {is_typed}");
                let mut vault = with_a_note_open();
                if is_joined {
                    vault.join(1);
                }
                if !is_typed {
                    vault.app.note_input = "As stored".to_string();
                }
                let id = vault.app.notes[0].id.clone();
                {
                    let db = another(&vault);
                    let notes = NoteRepository::new(db.connection());
                    if whose.contains("device") {
                        db.connection().execute_batch("UPDATE notes SET needs_sync = 0").unwrap();
                    }
                    bin(&notes, &id, &vault.key);
                    assert!(stored(&vault).is_empty(), "{name}");
                }

                let told = is_joined.then(|| t!("note.deleted_saved_as_new").to_string());
                assert_eq!(end(&mut vault.app), told, "{name}");

                let text = if is_typed { "Typed for an hour" } else { "As stored" };
                let notes: Vec<_> = stored(&vault).into_iter()
                    .map(|note| (note.content, note.tags.join(" "), note.id == id, note.deleted_at, note.needs_sync))
                    .collect();
                assert_eq!(notes, [(text.to_string(), "new".to_string(), !is_joined, None, true)], "{name}");
                if !is_joined {
                    // Nothing says any more that its days in the bin have begun
                    let db = another(&vault);
                    let notes = NoteRepository::new(db.connection());
                    let later = chrono::Utc::now() + chrono::Duration::days(60);
                    notes.purge_expired_bin(later, &vault.key).unwrap();
                    notes.purge_remote_deletions(later, &vault.key).unwrap();
                    assert_eq!(stored(&vault).len(), 1, "{name}");
                }
            }
        }
    }
}

const DISK_FULL: &str = "CREATE TRIGGER full BEFORE UPDATE ON notes BEGIN SELECT RAISE(ABORT, 'disk full'); END;
    CREATE TRIGGER full_too BEFORE INSERT ON notes BEGIN SELECT RAISE(ABORT, 'disk full'); END;";
const DISK_FREED: &str = "DROP TRIGGER full; DROP TRIGGER full_too;";

/// Locked by the timer, with a text that nothing could be done with
fn with_a_kept_text() -> Vault {
    keep(with_a_note_open())
}

fn keep(mut vault: Vault) -> Vault {
    crate::vault::store_local_envelope(vault.conn(), &CryptoService::new(), database_password(), &vault.key).unwrap();
    vault.app.is_new_database = false;
    vault.conn().execute_batch(DISK_FULL).unwrap();
    stay_away(&mut vault.app);
    assert!(matches!(vault.app.state, AppState::Locked) && vault.app.key.is_none());
    assert_eq!(vault.app.error, Some(t!("note.kept_until_unlock").to_string()));
    vault
}

fn another(vault: &Vault) -> Database {
    Database::open_another(&vault.path(), database_password()).unwrap()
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
    // Not the tag as well: three letters turn up in base64 by chance
    assert!(!kept.contains("Typed for"), "it's encrypted");
    another(&vault).connection().execute_batch(DISK_FREED).unwrap();

    unlock(&mut vault.app, &made_up());
    assert!(matches!(vault.app.state, AppState::Locked) && vault.app.kept_text.is_some());

    unlock(&mut vault.app, database_password());
    let app = &vault.app;
    assert!(matches!(app.state, AppState::NoteList) && app.kept_text.is_none());
    assert_eq!(app.error, None);
    assert!(app.note_input.is_empty() && app.editing_note_id.is_none());
    assert_eq!(app.notes.iter().map(|note| note.content.as_str()).collect::<Vec<_>>(), ["Typed for an hour"]);
    assert_stored(&vault, "after the unlock");
}

#[test]
fn a_kept_text_whose_note_was_locked_or_deleted_meanwhile_goes_into_a_new_one() {
    for told in ["note.closed_saved_as_new", "note.deleted_saved_as_new"] {
        let mut vault = with_a_kept_text();
        let id = stored(&vault).remove(0).id;
        {
            let db = another(&vault);
            let notes = NoteRepository::new(db.connection());
            db.connection().execute_batch(DISK_FREED).unwrap();
            if told.contains("closed") {
                let note = notes.get(&id, &vault.key).unwrap().unwrap();
                notes.update(&Note { locked: true, ..note }, &vault.key).unwrap();
            } else {
                notes.delete(&id, &vault.key).unwrap();
                notes.empty_trash(&vault.key).unwrap();
            }
        }
        unlock(&mut vault.app, database_password());
        assert_eq!(vault.app.error, Some(t!(told).to_string()));
        if told.contains("closed") {
            new_note_has_it(&vault, &id);
        } else {
            assert_stored(&vault, told);
        }
        assert!(stored(&vault).iter().all(|note| note.syntax_language == SyntaxLanguage::Python), "what the old one was");
    }
}

/// What is stored of the note can't be read any more. A sync may have taken it off the list.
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
        for is_listed in [false, true] {
            let mut vault = with_a_note_open();
            vault.conn().execute_batch(DAMAGE).unwrap();
            if !is_listed {
                crate::ui::operations::notes::load_notes(&mut vault.app).unwrap();
            }
            assert_eq!(end(&mut vault.app), Some(t!("note.deleted_saved_as_new").to_string()), "listed: {is_listed}");
            assert_stored(&vault, "in a new note");
        }
    }

    let mut vault = with_a_kept_text();
    another(&vault).connection().execute_batch(&format!("{DISK_FREED} {DAMAGE}")).unwrap();
    unlock(&mut vault.app, database_password());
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
            unlock(&mut vault.app, database_password());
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
    unlock(&mut vault.app, database_password());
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
    unlock(&mut vault.app, database_password());
    assert_eq!(vault.app.all_notes()[0].content, "Typed for an hour");
    let job = vault.app.sync_job.as_mut().unwrap();
    assert!(job.is_server_key_checked);
    job.thread().join().unwrap();
}

/// The user is there now, and can try again.
#[test]
fn a_kept_text_that_still_can_t_be_saved_is_open_after_the_unlock() {
    let mut vault = with_a_kept_text();
    unlock(&mut vault.app, database_password());
    assert!(matches!(vault.app.state, AppState::NoteView) && vault.app.save_failed && vault.app.error.is_some());
    assert_eq!(vault.app.note_input, "Typed for an hour");

    // Nor is it lost if they go away again
    vault.app.settings.auto_lock_timeout = 5;
    vault.app.apply_auto_lock_setting();
    stay_away(&mut vault.app);
    unlock(&mut vault.app, database_password());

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
