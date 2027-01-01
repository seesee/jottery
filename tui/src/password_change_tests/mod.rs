//! A change of the notes password, ended wherever it can end: by a kill, a full disk, a server
//! that doesn't answer or another copy of the program.
//!
//! What they hold it to: one password opens the vault, and the app knows which.

mod disk;

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use rusqlite::Connection;
use rust_i18n::t;
use tempfile::TempDir;
use zeroize::Zeroizing;

use crate::crypto::sealed::{generate_sync_key, unwrap_sync_key};
use crate::crypto::CryptoService;
use crate::db::Database;
use crate::models::{sync::SyncMetadata, Note};
use crate::password_storage::create_file_storage;
use crate::repository::sealed_key::{KeyPurpose, PendingKey};
use crate::repository::{sealed::SealedSyncRepository, sync::SyncRepository, NoteRepository};
use crate::sealed_vault::{AccountKey, OpenedWith, Over, WrappedKeys};
use crate::test_support::{local_server, made_up, no_server, read_request};
use crate::ui::app::App;
use crate::ui::input::credentials::handle_change_password_confirm_key;
use crate::ui::input::locked::handle_locked_key;
use crate::ui::operations;
use crate::ui::state::AppState;
use crate::vault;

const USER_ID: &str = "b3c1f5a2-8f0e-4c55-9d52-2f6a1c0e7a11";
const TEXT: &str = "Written before the change";
const ENTER: KeyEvent = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);

/// A password that SQLCipher takes for a key as it is, which saves it deriving one each time
/// that a file is opened.
fn quick_password() -> String {
    format!("x'{}'", hex::encode(CryptoService::new().generate_master_key()))
}

/// A vault in a folder of its own, closed, with a note in it.
struct Home {
    folder: TempDir,
    password: String,
    key: [u8; 32],
}

impl Home {
    fn new() -> Self {
        Self::with_password(&made_up())
    }

    fn with_password(password: &str) -> Self {
        disk::install();
        let folder = tempfile::tempdir().unwrap();
        let db = Database::open(folder.path().join("test.db"), password).unwrap();
        let key = vault::unlock(db.connection(), &CryptoService::new(), password).unwrap();
        NoteRepository::new(db.connection()).create(&Note::new(TEXT.to_string()), &key).unwrap();
        Self { folder, password: password.to_string(), key }
    }

    fn path(&self) -> PathBuf {
        self.folder.path().join("test.db")
    }

    /// Connect it to an account, as a device that has synced.
    fn connect(self, endpoint: &str) -> Self {
        let crypto = CryptoService::new();
        let api_key = crypto.encrypt_text("device-api-key", &self.key).unwrap();
        let metadata = SyncMetadata {
            api_key: Some(serde_json::to_string(&api_key).unwrap()),
            user_id: Some(USER_ID.to_string()),
            sync_enabled: true,
            sync_endpoint: endpoint.to_string(),
            last_sync_at: Some(chrono::Utc::now()),
            ..Default::default()
        };
        let db = Database::open(self.path(), &self.password).unwrap();
        SyncRepository::new(db.connection()).update_metadata(&metadata).unwrap();
        self
    }

    fn unlocked(&self) -> App {
        unlocked(&self.path(), &self.password).unwrap()
    }
}

/// The program as it starts on this vault. Never with the system's keychain.
fn started(path: &Path) -> App {
    let mut app = App::new(path.to_path_buf(), None).unwrap();
    app.password_storage = create_file_storage(path.parent().unwrap());
    app
}

/// The program after unlocking with this password, if that opens the vault and the note in it.
fn unlocked(path: &Path, password: &str) -> Option<App> {
    let mut app = started(path);
    app.password_input = password.to_string();
    operations::auth::unlock(&mut app).ok()?;
    assert_eq!(app.notes.iter().map(|note| note.content.as_str()).collect::<Vec<_>>(), [TEXT]);
    Some(app)
}

/// Copy a vault with its journal, as the files are at this moment: what a program that is
/// killed now leaves behind.
fn copy_files(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for file in std::fs::read_dir(from.parent().unwrap()).unwrap() {
        let file = file.unwrap();
        std::fs::copy(file.path(), to.join(file.file_name())).unwrap();
    }
}

/// Press Enter on the last of the three questions.
fn change(app: &mut App, current: &str, new: &str) {
    app.credential_input = new.to_string();
    app.state = AppState::ChangePasswordConfirm {
        current_password: Zeroizing::new(current.to_string()),
        new_password: Zeroizing::new(new.to_string()),
        previous: Box::new(AppState::NoteList),
    };
    handle_change_password_confirm_key(app, ENTER).unwrap();
}

/// A server that copies the vault's files when it's first asked for anything, and hangs up.
fn server_copying(path: Arc<Mutex<PathBuf>>, to: PathBuf) -> String {
    let (listener, endpoint) = local_server();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            if read_request(&mut stream).is_some() && !to.exists() {
                copy_files(&path.lock().unwrap(), &to);
            }
            let _ = stream.flush();
        }
    });
    endpoint
}

/// The fault in every release up to 1.6.2: on a build that encrypts the file, neither
/// password opened a vault whose program was ended while it waited for the server.
#[test]
fn a_program_ended_during_the_request_leaves_a_vault_that_opens() {
    let place = tempfile::tempdir().unwrap();
    let path = Arc::new(Mutex::new(PathBuf::new()));
    let left = place.path().join("left");
    let home = Home::new().connect(&server_copying(path.clone(), left.clone()));
    *path.lock().unwrap() = home.path();
    let new = made_up();

    change(&mut home.unlocked(), &home.password, &new);

    let left = left.join("test.db");
    assert!(left.exists(), "the server wasn't asked");
    assert!(unlocked(&left, &new).is_some(), "the new password doesn't open it");
    assert!(unlocked(&left, &home.password).is_none(), "the old one does as well");
    // The server still has to get the key wrapped again, which the next sync sees to
    assert!(open_file(&left, &new).unwrap().is_owed);
}

/// What a vault's file holds, and which of two passwords opened it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Found {
    /// What the envelope is, or what a test wrote in its place
    envelope: String,
    is_owed: bool,
    is_remembered: bool,
    /// The sealed account's keys as the server is still to get them
    owed_keys: Vec<String>,
}

/// By the generation that each is for
fn owed_keys(conn: &Connection) -> BTreeMap<u64, String> {
    let mut keys = conn.prepare("SELECT generation, wrapped_key FROM owed_keys").unwrap();
    let keys = keys.query_map([], |row| Ok((row.get::<_, i64>(0)? as u64, row.get(1)?))).unwrap();
    keys.map(Result::unwrap).collect()
}

fn found(conn: &Connection) -> Found {
    conn.query_row(
        "SELECT (SELECT device_salt FROM encryption_metadata),
                COALESCE((SELECT server_key_stale FROM sync_metadata), 0),
                COALESCE((SELECT remember_password FROM settings), 0)",
        [],
        |row| Ok(Found {
            envelope: row.get(0)?, is_owed: row.get(1)?, is_remembered: row.get(2)?, owed_keys: owed_keys(conn).into_values().collect(),
        }),
    ).unwrap()
}

/// Open a vault's file with this password. It has to be whole if that works.
fn open_file(path: &Path, password: &str) -> Option<Found> {
    let db = Database::open_another(path, password).ok()?;
    let health: String = db.connection().query_row("PRAGMA integrity_check", [], |row| row.get(0)).ok()?;
    assert_eq!(health, "ok");
    Some(found(db.connection()))
}

/// What the passwords `old` and `new` open in the files left in this folder. The next start
/// tries either first, and that mustn't spoil it for the other.
fn opened(folder: &Path, old: &str, new: &str) -> [Option<Found>; 2] {
    let again = tempfile::tempdir().unwrap();
    copy_files(&folder.join("test.db"), again.path());
    let path = folder.join("test.db");
    let first = [open_file(&path, old), open_file(&path, new)];
    let path = again.path().join("test.db");
    let second = open_file(&path, new);
    assert!([open_file(&path, old), second] == first, "{}: the second try found something else", folder.display());
    first
}

/// Which of the things done to a disk are worth a look each: the first and the last of each
/// kind, the last few, where the commit is, and some on the way.
fn worth_a_look(acts: &[disk::Act]) -> Vec<usize> {
    (0..acts.len()).filter(|&nth| {
        nth % (acts.len() / 12 + 1) == 0
            || nth + 4 > acts.len()
            || !acts[..nth].contains(&acts[nth])
            || !acts[nth + 1..].contains(&acts[nth])
    }).collect()
}

/// The files of a vault as they are before the things that `work` does to the disk, and
/// after the last.
fn left_at_each_act(path: &Path, work: impl FnOnce()) -> (TempDir, Vec<PathBuf>) {
    let place = tempfile::tempdir().unwrap();
    let seen = Rc::new(RefCell::new(Vec::new()));
    let (from, to, acts) = (path.to_path_buf(), place.path().to_path_buf(), seen.clone());
    let watch = disk::watched(move |act| {
        copy_files(&from, &to.join(acts.borrow().len().to_string()));
        acts.borrow_mut().push(act);
        true
    });
    work();
    drop(watch);
    let acts = seen.borrow();
    assert!(acts.contains(&disk::Act::DeleteJournal), "{acts:?}");
    let mut left: Vec<_> = worth_a_look(&acts).iter().map(|nth| place.path().join(nth.to_string())).collect();
    left.push(place.path().join("end"));
    copy_files(path, left.last().unwrap());
    (place, left)
}

/// Before the commit there's only the vault as it was, with the old password, and after it
/// only the changed one, with the new password.
fn assert_all_or_nothing(left: &[PathBuf], old: &str, new: &str, before: &Found, after: &Found) {
    let (mut unchanged, mut changed) = (0, 0);
    for folder in left {
        let found = opened(folder, old, new);
        let about = folder.display();
        let expected = if Database::encrypts_files() {
            [[Some(before.clone()), None], [None, Some(after.clone())]]
        } else {
            // Both passwords open a plain file. What's in it tells
            [[Some(before.clone()), Some(before.clone())], [Some(after.clone()), Some(after.clone())]]
        };
        if found == expected[0] {
            assert_eq!(changed, 0, "{about}: it went back");
            unchanged += 1;
        } else {
            assert!(found == expected[1], "{about}: neither the vault before nor the one after");
            changed += 1;
        }
    }
    assert!(unchanged > 3 && changed > 0, "{unchanged} {changed}");
}

/// The program is stopped at each write of a change.
#[test]
fn one_password_opens_the_vault_at_every_write_of_a_change() {
    let (old, new) = (quick_password(), quick_password());
    // Nothing listens there, so the server is never reached
    let home = Home::with_password(&old).connect(no_server());
    let mut app = home.unlocked();
    operations::auth::store_password_for_autounlock(&mut app, &old).unwrap();
    let before = found(app.db.as_ref().unwrap().connection());
    assert!(before.is_remembered && !before.is_owed);

    let key = home.key;
    let (_place, left) = left_at_each_act(&home.path(), || {
        operations::envelope::change_local_password(&mut app, &old, &new, &key).unwrap();
    });

    let after = found(app.db.as_ref().unwrap().connection());
    assert_ne!(after.envelope, before.envelope);
    // The server hasn't got the new wrapping yet, and what's stored is the old password
    assert!(after.is_owed && !after.is_remembered);
    assert_all_or_nothing(&left, &old, &new, &before, &after);

    let end = left.last().unwrap();
    assert!(unlocked(&end.join("test.db"), &new).is_some());
    assert!(unlocked(&end.join("test.db"), &old).is_none());
}

/// Otherwise the account would end with a password that the person gave up, and nobody told them.
/// The same for a key that is to be the account's, as in the middle of a move.
#[test]
fn what_a_sealed_account_is_owed_has_the_password_that_opens_the_vault() {
    let (old, new) = (quick_password(), quick_password());
    let home = Home::with_password(&old).connect(no_server());
    let mut app = home.unlocked();
    let (own, to_come) = (generate_sync_key(), generate_sync_key());
    let pending = PendingKey { user_id: USER_ID.to_string(), purpose: KeyPurpose::Replace, sync_key: to_come.clone(), generation: 4, move_id: None };
    {
        let conn = app.db.as_ref().unwrap().connection();
        let key = AccountKey::of(own.clone(), 3, None, OpenedWith::Another);
        crate::sealed_sync::join_account(conn, &key, &home.key).unwrap();
        SealedSyncRepository::new(conn).save_pending_key(&pending, &home.key).unwrap();
        // An earlier change is owed still
        WrappedKeys::make(conn, &home.key, &old).unwrap().owe(conn, Over::LastSeen).unwrap().unwrap();
    }
    let state = |app: &App| {
        let conn = app.db.as_ref().unwrap().connection();
        (found(conn), owed_keys(conn))
    };
    let opens = |owed: &BTreeMap<u64, String>, password: &str| {
        [(3, &own), (4, &to_come)].map(|(generation, key)| {
            unwrap_sync_key(&owed[&generation], password, USER_ID, generation).is_ok_and(|opened| opened == *key)
        })
    };
    let (before, owed_before) = state(&app);
    assert!(opens(&owed_before, &old) == [true; 2]);

    let key = home.key;
    let (_place, left) = left_at_each_act(&home.path(), || {
        operations::envelope::change_local_password(&mut app, &old, &new, &key).unwrap();
    });

    let (after, owed_after) = state(&app);
    assert!(opens(&owed_after, &new) == [true; 2] && opens(&owed_after, &old) == [false; 2]);
    assert!(!after.is_owed, "the vault's own key is nothing to a sealed account");
    assert_all_or_nothing(&left, &old, &new, &before, &after);
}

/// A file with a vault's tables, and room in memory for only a few of its pages, as with a
/// vault of more than 2 MB. So a change writes to the database long before the commit.
fn large_file(path: &Path, password: &str) -> Database {
    disk::install();
    let db = Database::open(path, password).unwrap();
    db.connection().execute_batch(
        "INSERT INTO encryption_metadata (id, salt, iterations, created_at, device_salt) VALUES (1, '', 0, '', 'before');
         INSERT INTO attachments (id, filename, mime_type, size, data)
             WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 9)
             SELECT i, 'name', 'type', 1, hex(randomblob(9000)) FROM n;
         PRAGMA cache_size = 10;",
    ).unwrap();
    db
}

/// What a test stores in place of an envelope, which takes long to make.
fn write_after(conn: &Connection) -> anyhow::Result<()> {
    conn.execute("UPDATE encryption_metadata SET device_salt = 'after'", [])?;
    Ok(())
}

fn envelope(name: &str) -> Found {
    Found { envelope: name.to_string(), is_owed: false, is_remembered: false, owed_keys: vec![] }
}

#[test]
fn a_change_that_does_not_fit_in_memory_is_all_or_nothing_too() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("test.db");
    let (old, new) = (quick_password(), quick_password());
    let db = large_file(&path, &old);

    let (_place, left) = left_at_each_act(&path, || {
        let (_db, changed) = db.change_password(&old, &new, write_after);
        changed.unwrap();
    });

    assert_all_or_nothing(&left, &old, &new, &envelope("before"), &envelope("after"));
}

/// Each thing that can keep a vault from getting another password.
fn reasons() -> [String; 3] {
    [no_space(), t!("password.change_in_use").to_string(), t!("password.change_disk_error").to_string()]
}

/// For a vault as small as the ones here: twice its size, and room to work in
fn no_space() -> String {
    t!("password.change_no_space", size = if Database::encrypts_files() { 5 } else { 4 }).to_string()
}

/// The disk refuses one thing, or everything from then on. Whatever that was, the file opens
/// with one password, which is the new one if the change says that it worked. The connection
/// that's given back can go on writing without spoiling the file.
#[test]
fn a_disk_that_refuses_leaves_the_vault_and_its_connection_sound() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("test.db");
    let (old, new) = (quick_password(), quick_password());
    drop(large_file(&path, &old));

    let attempt = |refuse_at: usize, for_good: bool| {
        let folder = tempfile::tempdir().unwrap();
        copy_files(&path, folder.path());
        let path = folder.path().join("test.db");
        let db = Database::open_another(&path, &old).unwrap();
        db.connection().execute_batch("PRAGMA cache_size = 10").unwrap();

        let seen = Rc::new(RefCell::new(Vec::new()));
        let acts = seen.clone();
        let watch = disk::watched(move |act| {
            acts.borrow_mut().push(act);
            let nth = acts.borrow().len() - 1;
            !(nth == refuse_at || for_good && nth > refuse_at)
        });
        let (db, changed) = db.change_password(&old, &new, write_after);
        drop(watch);

        // Nothing that comes from a call with a password goes into a message, here or elsewhere
        let (acts, is_changed) = (seen.borrow().len(), changed.is_ok());
        let about = format!("refused {refuse_at} of {acts}, for good: {for_good}");
        if let Some(db) = db {
            db.connection().execute("UPDATE attachments SET filename = 'after' WHERE id = '9'", []).expect(&about);
        } else {
            assert!(!is_changed, "{about}");
        }
        let now = opened(folder.path(), &old, &new);
        let (is_new, state) = if Database::encrypts_files() {
            assert_ne!(now[0].is_some(), now[1].is_some(), "{about}");
            (now[1].is_some(), now.into_iter().flatten().next().unwrap())
        } else {
            let state = now[0].clone().unwrap();
            (state.envelope == "after", state)
        };
        assert!(state.envelope == if is_new { "after" } else { "before" }, "{about}");
        assert!(!is_changed || is_new, "{about}");
        // The person is told why, in their language
        let why = changed.err().map(|e| e.to_string());
        assert!(why.is_none_or(|why| reasons().contains(&why)), "{about}: no reason");
        (is_changed, Rc::into_inner(seen).unwrap().into_inner())
    };

    let (is_changed, acts) = attempt(usize::MAX, false);
    assert!(is_changed);
    let mut refusals = 0;
    for nth in worth_a_look(&acts) {
        for for_good in [false, true] {
            refusals += !attempt(nth, for_good).0 as usize;
        }
    }
    assert!(refusals > 10, "{refusals}");
}

/// SQLCipher only says that a rekey failed. If there's no room for the journal, that's why.
#[test]
fn a_rekey_that_fails_without_a_reason_is_put_down_to_a_full_disk_if_it_is_full() {
    if !Database::encrypts_files() {
        return;
    }
    let (old, new) = (quick_password(), quick_password());
    for (free, expected) in [(None, t!("password.change_disk_error").to_string()), (Some(Some(1000)), no_space())] {
        let home = tempfile::tempdir().unwrap();
        let db = large_file(&home.path().join("test.db"), &old);
        let mut journalled = 0;
        let watch = disk::watched(move |act| {
            journalled += usize::from(act == disk::Act::WriteJournal);
            journalled < 40
        });
        crate::db::FREE_SPACE.set(free);
        let (_db, changed) = db.change_password(&old, &new, write_after);
        crate::db::FREE_SPACE.set(None);
        drop(watch);

        assert!(changed.is_err_and(|e| e.to_string() == expected), "{free:?}");
    }
}

/// An error of the disk that gives itself away as one can come from a full disk as well.
#[test]
fn an_error_of_the_disk_is_put_down_to_its_being_full_if_it_is() {
    use crate::db::PasswordNotChanged;
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("test.db");
    std::fs::write(&path, vec![0; 3_000_000]).unwrap();
    let needed = if Database::encrypts_files() { 10_000_000 } else { 4_000_000 };
    let of = |code| anyhow::Error::from(rusqlite::Error::SqliteFailure(rusqlite::ffi::Error::new(code), None));
    let full = || t!("password.change_no_space", size = needed / 1_000_000).to_string();
    let broken = || t!("password.change_disk_error").to_string();
    for (code, free, expected) in [
        (rusqlite::ffi::SQLITE_IOERR, Some(needed - 1), full()), (rusqlite::ffi::SQLITE_IOERR_WRITE, Some(0), full()),
        (rusqlite::ffi::SQLITE_IOERR, Some(needed), broken()), (rusqlite::ffi::SQLITE_IOERR, None, broken()),
        (rusqlite::ffi::SQLITE_FULL, Some(u64::MAX), full()),
    ] {
        crate::db::FREE_SPACE.set(Some(free));
        let reason = PasswordNotChanged::given_by(&of(code), Some(&path));
        crate::db::FREE_SPACE.set(None);
        assert_eq!(reason.map(|reason| reason.to_string()), Some(expected), "{code} {free:?}");
    }
}

/// A disk of some terabytes has more blocks than 32 bits can count.
#[cfg(target_os = "macos")]
#[test]
fn the_free_space_of_a_large_disk_is_read_in_full() {
    let home = tempfile::tempdir().unwrap();
    let said = crate::child::command("/bin/df").args(["-k", home.path().to_str().unwrap()]).output().unwrap();
    let said = String::from_utf8(said.stdout).unwrap();
    let said: u64 = said.lines().nth(1).unwrap().split_whitespace().nth(3).unwrap().parse().unwrap();
    let read = crate::db::free_space(&home.path().join("test.db")).unwrap_or(0).max(crate::db::free_space(home.path()).unwrap()) / 1024;
    // Others write there meanwhile
    assert!(read.abs_diff(said) < 20_000_000, "{read} {said}");
}

/// Another copy of the program is part-way through a write, or through reading. SQLCipher
/// says that it has changed the file's password in that second case, and it hasn't.
#[test]
fn another_copy_at_work_makes_the_change_fail_and_nothing_else() {
    for statement in ["BEGIN IMMEDIATE", "BEGIN; SELECT COUNT(*) FROM notes"] {
        let (old, new) = (quick_password(), quick_password());
        let home = Home::with_password(&old);
        let mut app = home.unlocked();
        operations::auth::store_password_for_autounlock(&mut app, &old).unwrap();
        app.db.as_ref().unwrap().connection().busy_timeout(std::time::Duration::ZERO).unwrap();
        let other = Database::open_another(&home.path(), &old).unwrap();
        other.connection().execute_batch(statement).unwrap();

        change(&mut app, &old, &new);

        let expected = format!("{}: {}", t!("password.change_failed"), t!("password.change_in_use"));
        assert!(app.error == Some(expected), "{statement}");
        assert!(app.unlock_password.as_deref() == Some(&old));
        drop(other);
        // The app goes on as before
        let note = Note::new(TEXT.to_string());
        NoteRepository::new(app.db.as_ref().unwrap().connection()).create(&note, &home.key).unwrap();
        assert!(operations::auth::verify_password(&app, &old).unwrap());
        assert!(found(app.db.as_ref().unwrap().connection()).is_remembered);
        drop(app);
        let mut app = started(&home.path());
        assert!(app.try_auto_unlock().unwrap(), "{statement}");
        assert_eq!(app.notes.len(), 2);
    }
}

/// A copy that was open during the change still has the old key.
#[test]
fn another_copy_that_is_open_cannot_spoil_the_changed_vault() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("test.db");
    let (old, new) = (quick_password(), quick_password());
    let db = large_file(&path, &old);
    let other = Database::open_another(&path, &old).unwrap();
    assert!(found(other.connection()) == envelope("before"));

    let (db, changed) = db.change_password(&old, &new, write_after);
    changed.unwrap();
    let written = other.connection().execute("UPDATE attachments SET filename = 'other'", []);

    assert_eq!(written.is_err(), Database::encrypts_files());
    drop((db, other));
    assert!(open_file(&path, &new) == Some(envelope("after")));
}

/// Two copies have the vault open, and one changes the password. Nothing the other does would work
/// from then on, and nothing it says of that would help.
#[test]
fn a_password_changed_in_another_window_asks_for_it_here_and_keeps_what_is_being_typed() {
    if !Database::encrypts_files() {
        // The key in memory still opens everything
        return;
    }
    let (old, new) = (quick_password(), quick_password());
    let (_, endpoint) = crate::test_support::local_server();
    let home = Home::with_password(&old).connect(&endpoint);
    let (mut app, mut other) = (home.unlocked(), home.unlocked());
    (app.settings.sync_enabled, app.settings.sync_endpoint) = (true, Some(endpoint));
    app.editing_note_id = Some(app.notes[0].id.clone());
    app.remember_open_note();
    app.state = AppState::NoteView;
    app.note_input = "Typed meanwhile".to_string();
    change(&mut other, &old, &new);
    assert!(other.unlock_password.as_deref() == Some(&new));
    drop(other);

    app.trigger_sync();
    assert!(matches!(app.state, AppState::Locked));
    let told = app.error.clone().unwrap();
    assert!(told.contains(t!("password.changed_in_another_window").as_ref()) && told.contains(t!("note.kept_until_unlock").as_ref()), "{told}");

    app.settings.sync_enabled = false;
    app.password_input = new;
    operations::auth::unlock(&mut app).unwrap();
    assert_eq!(app.notes.iter().map(|note| note.content.as_str()).collect::<Vec<_>>(), ["Typed meanwhile"]);
}

/// A vault can't be opened again after the failure: the app has to lock, not go on without one.
#[test]
fn a_vault_out_of_reach_after_a_failure_locks_the_app() {
    if !Database::encrypts_files() {
        // There only the envelope is written, and the connection goes on
        return;
    }
    let (old, new) = (quick_password(), quick_password());
    let home = Home::with_password(&old);
    let mut app = home.unlocked();

    // Once the journal has every page, no write to the file works, so that the first that did
    // can't be taken back either
    let mut journalled = 0;
    let watch = disk::watched(move |act| {
        journalled += (act == disk::Act::WriteJournal) as usize;
        journalled < 100 || act != disk::Act::WriteDatabase
    });
    change(&mut app, &old, &new);
    drop(watch);

    assert!(app.error == Some(format!("{}: {}", t!("password.change_failed"), no_space())));
    assert!(matches!(app.state, AppState::Locked));
    assert!(app.key.is_none());
    assert!(unlocked(&home.path(), &old).is_some());
}

/// Each password stored for the next start is the one that opens the vault.
#[test]
fn the_stored_password_follows_the_change() {
    let (old, new) = (quick_password(), quick_password());
    let home = Home::with_password(&old);
    let mut app = home.unlocked();
    operations::auth::store_password_for_autounlock(&mut app, &old).unwrap();

    change(&mut app, &old, &new);

    assert!(app.error.is_none());
    assert!(app.unlock_password.as_deref() == Some(&new));
    assert!(found(app.db.as_ref().unwrap().connection()).is_remembered);
    drop(app);
    assert!(started(&home.path()).try_auto_unlock().unwrap());
}

/// What keeps passwords refuses the new one.
struct Full;

impl crate::password_storage::PasswordStorage for Full {
    fn store(&self, _: &str) -> anyhow::Result<()> {
        anyhow::bail!("full")
    }

    fn retrieve(&self) -> crate::password_storage::RetrieveResult {
        crate::password_storage::RetrieveResult::Found(made_up())
    }

    fn delete(&self) -> anyhow::Result<()> {
        Ok(())
    }

    fn backend_type(&self) -> crate::password_storage::StorageBackendType {
        crate::password_storage::StorageBackendType::File
    }
}

#[test]
fn a_new_password_that_cannot_be_stored_is_said_and_not_remembered() {
    let (old, new) = (quick_password(), quick_password());
    let home = Home::with_password(&old);
    let mut app = home.unlocked();
    operations::auth::store_password_for_autounlock(&mut app, &old).unwrap();
    app.password_storage = Box::new(Full);

    change(&mut app, &old, &new);

    assert!(app.error == Some(t!("password.remember_disabled").to_string()));
    assert!(!app.settings.remember_password);
    assert!(!found(app.db.as_ref().unwrap().connection()).is_remembered);
    assert!(app.unlock_password.as_deref() == Some(&new));
}

/// A vault as a release up to 1.6.2 left it if it ended before the file's turn: the key in it
/// has the new password, and the file the old one.
fn cut_off(home: &Home, new: &str) {
    let db = Database::open(home.path(), &home.password).unwrap();
    vault::store_local_envelope(db.connection(), &CryptoService::new(), new, &home.key).unwrap();
}

fn press_enter(app: &mut App, password: &str) {
    app.password_input = password.to_string();
    handle_locked_key(app, ENTER).unwrap();
}

#[test]
fn a_change_cut_off_by_an_older_release_is_finished_with_the_other_password() {
    let (old, new) = (quick_password(), quick_password());
    let home = Home::with_password(&old).connect(no_server());
    let mut app = home.unlocked();
    operations::auth::store_password_for_autounlock(&mut app, &old).unwrap();
    drop(app);
    cut_off(&home, &new);

    if !Database::encrypts_files() {
        // There the envelope is all there is, so the change was done
        assert!(unlocked(&home.path(), &old).is_none());
        assert!(unlocked(&home.path(), &new).is_some());
        return;
    }

    // The stored password is kept, as it's needed to open the file
    let mut app = started(&home.path());
    assert!(app.try_auto_unlock().is_err());
    assert!(matches!(app.state, AppState::Locked));
    assert!(app.error == Some(t!("password.change_cut_off").to_string()));
    assert!(app.password_input.is_empty());

    // A wrong one changes nothing, and the question stays
    for wrong in [made_up(), old.clone()] {
        press_enter(&mut app, &wrong);
        assert!(matches!(app.state, AppState::Locked));
        assert!(app.error == Some(t!("password.change_cut_off_wrong").to_string()));
    }
    let before = open_file(&home.path(), &old).unwrap();
    assert!(open_file(&home.path(), &new).is_none());

    // The right one, with the program stopped at each write on the way
    let (_place, left) = left_at_each_act(&home.path(), || press_enter(&mut app, &new));

    assert!(matches!(app.state, AppState::NoteList));
    assert_eq!(app.notes.len(), 1);
    assert_eq!(app.sync_status, Some(t!("password.change_finished").to_string()));
    assert!(app.unlock_password.as_deref() == Some(&new));
    assert!(app.file_password.is_none());
    // The server may never have been asked
    let after = found(app.db.as_ref().unwrap().connection());
    assert!(after.is_owed && after.is_remembered);
    for folder in &left {
        let [with_old, with_new] = opened(folder, &old, &new);
        assert!(with_old.is_some() != with_new.is_some(), "{}", folder.display());
        assert!(with_old.is_none_or(|found| found == before), "{}", folder.display());
        assert!(with_new.is_none_or(|found| found.is_owed), "{}", folder.display());
    }

    drop(app);
    assert!(unlocked(&home.path(), &old).is_none());
    assert!(started(&home.path()).try_auto_unlock().unwrap());
}

/// The disk refuses while the change is finished. The right password isn't called wrong then:
/// somebody who believes that has only a backup left, or `--reset`.
#[test]
fn a_repair_that_fails_says_that_the_password_is_right_and_why() {
    if !Database::encrypts_files() {
        return;
    }
    let (old, new) = (quick_password(), quick_password());
    let home = Home::with_password(&old);
    cut_off(&home, &new);
    let unfinished = |reason: String| t!("password.change_unfinished", reason = reason).to_string();
    let mut failures = 0;

    // The journal from the start, the journal part-way, which SQLCipher gives no reason for, the
    // vault's file, and the commit
    for (kind, allowed) in [
        (disk::Act::WriteJournal, 0),
        (disk::Act::WriteJournal, 40),
        (disk::Act::WriteDatabase, 0),
        (disk::Act::DeleteJournal, 0),
    ] {
        let place = tempfile::tempdir().unwrap();
        copy_files(&home.path(), place.path());
        let path = place.path().join("test.db");
        let mut app = started(&path);
        press_enter(&mut app, &old);
        assert!(app.file_password.is_some());

        for attempt in 0..2 {
            let mut done = 0;
            let watch = disk::watched(move |act| {
                done += usize::from(act == kind);
                act != kind || done <= allowed
            });
            press_enter(&mut app, &new);
            drop(watch);

            let about = format!("{kind:?} after {allowed}");
            assert!(matches!(app.state, AppState::Locked), "{about}");
            let error = app.error.take().unwrap();
            assert!(error != t!("password.change_cut_off_wrong"), "{about}: the right password is called wrong");
            // With a journal that can't be played back, the vault doesn't even open for now
            let is_shut = reasons().map(|reason| t!("password.unlock_failed", error = reason).to_string()).contains(&error);
            assert!(is_shut && attempt == 1 && allowed == 0 || reasons().map(unfinished).contains(&error), "{about}: no reason");
            failures += 1;
        }

        press_enter(&mut app, &new);
        assert!(matches!(app.state, AppState::NoteList), "{kind:?} after {allowed}: not finished with room");
    }
    assert_eq!(failures, 8);
}

/// Somebody whose program ended can't know which of the two it was.
#[test]
fn a_wrong_password_names_the_other_one() {
    let home = Home::new();
    let mut app = started(&home.path());

    press_enter(&mut app, &made_up());

    assert!(app.file_password.is_none());
    let expected = if Database::encrypts_files() {
        t!("password.wrong_or_cut_off").to_string()
    } else {
        // There the file has no password, so the two are never apart
        t!("password.unlock_failed", error = t!("password.incorrect")).to_string()
    };
    assert!(app.error == Some(expected));
}

/// The commands say what's wrong and where to mend it, and change nothing.
#[test]
fn a_command_points_to_the_interface() {
    let (old, new) = (quick_password(), quick_password());
    let home = Home::with_password(&old);
    cut_off(&home, &new);
    let db = Database::open(home.path(), &old).unwrap();

    let error = vault::unlock(db.connection(), &CryptoService::new(), &old).unwrap_err();

    let expected = if Database::encrypts_files() { t!("password.change_cut_off_command") } else { t!("password.incorrect") };
    assert!(error.to_string() == expected);
}
