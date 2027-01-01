use super::*;
use crate::crypto::sealed::generate_sync_key;
use crate::sealed_sync::join_account;
use crate::sealed_sync::run::{StopReason, SyncStopped};

const THEIR_FILE: &str = "5f0c1f0a-3c55-4b7e-9d3a-0c7a1b2c3d4e";

fn conn(app: &App) -> &Connection {
    app.db.as_ref().unwrap().connection()
}

fn join(app: &App) -> Result<()> {
    join_account(conn(app), &crate::sealed_vault::AccountKey::of(generate_sync_key(), 1, None, crate::sealed_vault::OpenedWith::Another), key())
}

fn is_told_that_a_sync_runs(joining: Result<()>) -> bool {
    joining.is_err_and(|e| e.downcast_ref::<SyncStopped>().is_some_and(|stop| stop.reason == StopReason::AlreadySyncing))
}

fn unsent_note(app: &App, text: &str) -> Note {
    let note = Note::new(text.to_string());
    NoteRepository::new(conn(app)).create(&note, key()).unwrap();
    note
}

fn thread(app: &mut App) -> std::thread::JoinHandle<()> {
    app.sync_job.as_mut().unwrap().thread.take().unwrap()
}

/// A vault with a server, and a note for each of these files, which aren't here
fn lacking(files: &[&str]) -> (App, StubServer) {
    use base64::Engine as _;
    let payload = serde_json::to_vec(&CryptoService::new().encrypt_binary(b"abc", key()).unwrap()).unwrap();
    let data = base64::engine::general_purpose::STANDARD.encode(payload);
    let server = StubServer::with_attachments(vec![], files.iter().map(|id| json!({ "id": id, "data": data })).collect());
    let app = app_syncing_in_background(&server.endpoint);
    for id in files {
        let mut note = Note::new("Names a file".to_string());
        note.attachments.push(Attachment {
            id: id.to_string(), filename: "a.txt".to_string(), mime_type: "text/plain".to_string(), size: 3, data: id.to_string(),
            thumbnail_data: None,
        });
        NoteRepository::new(conn(&app)).create(&note, key()).unwrap();
    }
    (app, server)
}

fn lacking_a_file() -> (App, StubServer) {
    lacking(&[THEIR_FILE])
}

/// The acceptance would say of the sealed account that it has the note.
#[test]
fn a_device_does_not_join_while_a_push_awaits_its_answer() {
    let server = StubServer::start(vec![], vec![]);
    let mut app = app_syncing_in_background(&server.endpoint);
    let note = unsent_note(&app, "On its way");
    let held = server.hold_next("/sync/push");
    trigger_sync(&mut app);
    held.wait_until_reached();
    assert!(is_told_that_a_sync_runs(join(&app)));
    assert!(!SealedSyncRepository::new(conn(&app)).is_joined().unwrap());

    // Nobody waits for a sync that was told to stop, but it still runs
    let thread = thread(&mut app);
    cancel_background_sync(&mut app);
    assert!(is_told_that_a_sync_runs(join(&app)));

    held.release();
    thread.join().unwrap();
    join(&app).unwrap();
    assert!(NoteRepository::new(conn(&app)).has_unsent_change(&note.id).unwrap());
}

/// The deletion would take away a note that the sealed account has.
#[test]
fn a_device_does_not_join_while_a_pull_awaits_its_answer() {
    let server = StubServer::start(vec![], vec![]);
    let mut app = app_syncing_in_background(&server.endpoint);
    let held = server.hold_next("/sync/pull");
    trigger_sync(&mut app);
    held.wait_until_reached();
    assert!(is_told_that_a_sync_runs(join(&app)));
    held.release();
    finish_background_sync_now(&mut app);
    join(&app).unwrap();
}

#[test]
fn nor_while_a_missing_file_or_the_wrapped_key_does() {
    let (app, server) = lacking_a_file();
    let password = app.unlock_password.clone().unwrap();
    let path = app.db_path.clone();
    let held = server.hold_next(THEIR_FILE);
    let endpoint = server.endpoint.clone();
    let fetching = std::thread::spawn(move || {
        let mut other = app_connected_to(&endpoint);
        other.db = Some(Database::open_another(&path, &password).unwrap());
        fetch_all_missing_blobs(&other).unwrap()
    });
    held.wait_until_reached();
    assert!(is_told_that_a_sync_runs(join(&app)));
    held.release();
    assert_eq!(fetching.join().unwrap(), 1);

    let mut metadata = sync_metadata(&app);
    metadata.user_id = Some(note_id(7));
    metadata.last_sync_at = Some(Utc::now());
    SyncRepository::new(conn(&app)).update_metadata(&metadata).unwrap();
    let password = app.unlock_password.clone().unwrap();
    let path = app.db_path.clone();
    let held = server.hold_next("/auth/wrapped-key");
    let checking = std::thread::spawn(move || {
        let db = Database::open_another(&path, &password).unwrap();
        super::super::super::envelope::check_server_key(
            db.connection(), &CryptoService::new(), key(), &password, &SyncLink::default(), &|_| {},
        ).unwrap()
    });
    held.wait_until_reached();
    assert!(is_told_that_a_sync_runs(join(&app)));
    held.release();
    checking.join().unwrap();
    join(&app).unwrap();
}

/// A sync that waits for the person, who may write in `$EDITOR` all day, has nothing under way.
#[test]
fn a_device_can_join_while_a_sync_waits_for_an_open_editor() {
    for joins in [true, false] {
        let server = StubServer::start(remote_notes(1), vec![]);
        let mut app = app_syncing_in_background(&server.endpoint);
        let gate = app.sync_gate.clone();
        let editing = gate.hold();
        trigger_sync(&mut app);
        // It waits once it has a page to store
        while !gate.is_waited_for() {
            std::thread::yield_now();
        }
        if joins {
            join(&app).unwrap();
        } else {
            drop(crate::sealed_sync::lock::alone(conn(&app)).unwrap());
        }
        drop(editing);
        finish_background_sync_now(&mut app);
        // What today's sync had is for the account that was left, or else it goes on
        assert_eq!(stored_note_count(&app), usize::from(!joins));
        assert!(join(&app).is_ok(), "nothing holds the lock in the end");
    }
}

/// It has the lock again for what comes after that, and stops if that can't be had.
#[test]
fn a_sync_that_has_waited_keeps_a_device_from_joining_again() {
    let server = StubServer::start(vec![], vec![]);
    let app = app_syncing_in_background(&server.endpoint);
    for is_taken in [false, true] {
        let link = SyncLink::default();
        let lock = link.beside_others(conn(&app)).unwrap();
        let alone = std::thread::scope(|scope| {
            let editing = link.gate.hold();
            let (path, password, waiting) = (app.db_path.clone(), app.unlock_password.clone().unwrap(), link.clone());
            let waits = scope.spawn(move || {
                let db = Database::open_another(&path, &password).unwrap();
                waiting.hold_gate(db.connection()).map(|_| ()).map_err(|e| e.to_string())
            });
            while !link.gate.is_waited_for() {
                std::thread::yield_now();
            }
            let alone = is_taken.then(|| crate::sealed_sync::lock::alone(conn(&app)).unwrap());
            drop(editing);
            assert_eq!(waits.join().unwrap().is_err(), is_taken);
            alone
        });
        drop(alone);
        assert_eq!(crate::sealed_sync::lock::alone(conn(&app)).is_some(), is_taken);
        drop(lock);
        assert!(crate::sealed_sync::lock::alone(conn(&app)).is_some());
    }
}

/// The same where it stores a file that it fetched, which it can do without otherwise.
#[test]
fn a_sync_that_loses_the_lock_over_a_file_asks_for_no_other() {
    // Whichever it asks for first
    let (mut app, server) = lacking(&[THEIR_FILE, &format!("6{}", &THEIR_FILE[1..])]);
    let held = server.hold_next(&THEIR_FILE[1..]);
    trigger_sync(&mut app);
    held.wait_until_reached();
    let gate = app.sync_gate.clone();
    let editing = gate.hold();
    held.release();
    while !gate.is_waited_for() {
        std::thread::yield_now();
    }
    let joining = crate::sealed_sync::lock::alone(conn(&app)).unwrap();
    drop(editing);
    finish_background_sync_now(&mut app);
    assert_eq!(server.blob_requests(), 1);
    assert_eq!(sync_metadata(&app).last_sync_at, None, "it isn't finished");
    drop(joining);
}

/// Two of today's, in two copies of the program, never kept each other out.
#[test]
fn syncs_of_today_run_beside_each_other_and_not_while_a_device_joins() {
    let server = StubServer::start(remote_notes(1), vec![]);
    let mut app = app_syncing_in_background(&server.endpoint);
    app.sync_in_background = false;
    let other = crate::sealed_sync::lock::beside_others(conn(&app)).unwrap();
    perform_sync(&mut app, false).unwrap();
    assert_eq!(stored_note_count(&app), 1);
    drop(other);

    let joining = crate::sealed_sync::lock::alone(conn(&app)).unwrap();
    let asked = server.all_pulls().len();
    let error = perform_sync(&mut app, false).unwrap_err();
    assert!(is_told_that_a_sync_runs(Err(error)));
    assert_eq!(server.all_pulls().len(), asked);
    drop(joining);
    perform_sync(&mut app, false).unwrap();
}

/// It would write this vault's key over what the account being joined has there.
#[test]
fn the_wrapped_key_is_not_looked_at_while_a_device_joins() {
    // Nobody answers there, which fails a check that asks
    let app = app_syncing_in_background(no_server());
    let mut metadata = sync_metadata(&app);
    metadata.user_id = Some(note_id(7));
    metadata.last_sync_at = Some(Utc::now());
    SyncRepository::new(conn(&app)).update_metadata(&metadata).unwrap();
    let password = app.unlock_password.clone().unwrap();
    let check = || super::super::super::envelope::check_server_key(
        conn(&app), &CryptoService::new(), key(), &password, &SyncLink::default(), &|_| {},
    );
    let joining = crate::sealed_sync::lock::alone(conn(&app)).unwrap();
    assert_eq!(check().unwrap(), None);
    drop(joining);
    check().unwrap_err();
}

/// Joining keeps the address and the API key, and yet what the account of before answered isn't
/// this one's.
#[test]
fn a_sealed_account_is_another_each_time_it_is_joined() {
    let app = app_syncing_in_background(no_server());
    let now = || SyncRepository::new(conn(&app)).connection().unwrap();
    let before = now();
    join(&app).unwrap();
    let joined = now();
    SealedSyncRepository::new(conn(&app)).leave().unwrap();
    let left = now();
    join(&app).unwrap();
    let again = now();
    assert!(before != joined && joined != left && left != again && joined != again);
    assert!(before == left);
}

/// The same from another copy of the program, which can't stop this one's sync.
fn move_to_another_account(app: &App) -> SyncMetadata {
    let db = Database::open_another(&app.db_path, app.unlock_password.as_ref().unwrap()).unwrap();
    let api_key = app.crypto.encrypt_text("another-api-key", key()).unwrap();
    let metadata = SyncMetadata {
        api_key: Some(serde_json::to_string(&api_key).unwrap()),
        ..SyncMetadata { sync_enabled: true, sync_endpoint: app.settings.sync_endpoint.clone().unwrap(), ..Default::default() }
    };
    SyncRepository::new(db.connection()).switch_account(&metadata).unwrap();
    metadata
}

/// The next account would go on from this one's cursor, and never send what is older.
#[test]
fn a_sync_that_ends_after_its_account_was_left_stores_nothing_of_it() {
    for (path, deletes) in [("/sync/push", false), ("/sync/push", true), ("/sync/pull", false)] {
        let server = StubServer::start(vec![], vec![]);
        server.script(vec![cursor_page(remote_notes(1), "c1", false)]);
        let mut app = app_syncing_in_background(&server.endpoint);
        let note = unsent_note(&app, "Unsent");
        if deletes {
            NoteRepository::new(conn(&app)).hard_delete(&unsent_note(&app, "Deleted for good").id).unwrap();
        }
        let held = server.hold_next(path);
        trigger_sync(&mut app);
        held.wait_until_reached();
        move_to_another_account(&app);
        held.release();
        finish_background_sync_now(&mut app);

        let metadata = sync_metadata(&app);
        assert_eq!((metadata.pull_cursor, metadata.last_pull_at, metadata.last_sync_at), (None, None, None), "{path}");
        assert_eq!(stored_note_count(&app), 1, "{path}");
        assert_eq!(NoteRepository::new(conn(&app)).has_unsent_change(&note.id).unwrap(), path == "/sync/push", "{path}");
        assert_eq!(NoteRepository::new(conn(&app)).get_pending_deletions().unwrap().len(), usize::from(deletes));
    }
}

#[test]
fn a_file_or_a_wrapped_key_that_comes_after_the_account_was_left_is_not_stored() {
    let (mut app, server) = lacking_a_file();
    let held = server.hold_next(THEIR_FILE);
    trigger_sync(&mut app);
    held.wait_until_reached();
    move_to_another_account(&app);
    held.release();
    finish_background_sync_now(&mut app);
    assert!(!AttachmentRepository::new(conn(&app)).is_held(THEIR_FILE).unwrap());
    assert_eq!(sync_metadata(&app).last_sync_at, None);

    let mut metadata = sync_metadata(&app);
    metadata.user_id = Some(note_id(7));
    metadata.last_sync_at = Some(Utc::now());
    SyncRepository::new(conn(&app)).update_metadata(&metadata).unwrap();
    let password = app.unlock_password.clone().unwrap();
    let path = app.db_path.clone();
    let held = server.hold_next("/auth/wrapped-key");
    let checking = std::thread::spawn(move || {
        let db = Database::open_another(&path, &password).unwrap();
        super::super::super::envelope::check_server_key(
            db.connection(), &CryptoService::new(), key(), &password, &SyncLink::default(), &|_| {},
        ).is_err_and(|e| e.is::<SyncCancelled>())
    });
    held.wait_until_reached();
    move_to_another_account(&app);
    held.release();
    assert!(checking.join().unwrap());
    assert_eq!(sync_metadata(&app).server_key_seen, None);
}
