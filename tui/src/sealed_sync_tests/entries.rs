//! Where the program starts a sync, and which of the two it is. A device that has joined never
//! uses a route of version 1's sync, and any other never one of version 2's.

use serde_json::json;

use super::device::{file_body, id, note_body, Account, Device};
use super::server::Answer;
use crate::change_tests::vault::token;
use crate::crypto::CryptoService;
use crate::repository::sync::SyncRepository;
use crate::repository::VersionReason;
use crate::ui::operations::{envelope, sync};

/// Set the app up for the server of its account, as connecting it does.
pub fn connect(device: &Device) {
    let api_key = CryptoService::new().encrypt_text(&device.account.api_key, &device.key).unwrap();
    let repo = SyncRepository::new(device.conn());
    let mut metadata = repo.get_metadata().unwrap().unwrap_or_default();
    metadata.api_key = Some(serde_json::to_string(&api_key).unwrap());
    metadata.sync_endpoint = device.account.endpoint.clone();
    metadata.sync_enabled = true;
    metadata.user_id = Some(id(99));
    repo.update_metadata(&metadata).unwrap();
    let mut vault = device.vault.borrow_mut();
    vault.app.settings.sync_enabled = true;
    vault.app.settings.sync_endpoint = Some(device.account.endpoint.clone());
}

fn new() -> (Account, Device) {
    let account = Account::new();
    let device = account.device();
    connect(&device);
    (account, device)
}

/// Do something in the app, and give the paths of the requests it made.
fn asks(account: &Account, device: &Device, act: impl FnOnce(&mut crate::ui::app::App)) -> Vec<String> {
    account.server.seen();
    device.act(|vault| act(&mut vault.app));
    account.server.seen().into_iter().map(|seen| seen.path).collect()
}

/// The routes that are for sealed accounts, and those of version 1 for any device
fn is_for_joined(path: &str) -> bool {
    path.contains("/api/v2/") || path.contains("/api/v1/inbox") || path.contains("/api/v1/sync/status")
}

fn press(vault: &mut crate::ui::app::App, key: char) {
    crate::ui::input::note_list::handle_note_list_key(vault, crossterm::event::KeyEvent::from(crossterm::event::KeyCode::Char(key))).unwrap();
}

type Entry = (&'static str, fn(&mut crate::ui::app::App));
const ENTRIES: [Entry; 5] = [
    ("a key", |app| press(app, 'y')),
    ("after a change", |app| app.trigger_sync()),
    ("force", |app| sync::force_full_sync(app)),
    ("a command", |app| { let _ = sync::perform_sync(app, false); }),
    ("doctor --repair", |app| { let _ = sync::fetch_all_missing_blobs(app); }),
];

#[test]
fn every_entry_point_leads_to_the_sync_of_its_account() {
    for (name, enter) in ENTRIES {
        let (account, device) = new();
        device.write(&id(1), "One");
        // Something to fetch, for the one that only does that
        let mut body = note_body(&id(2), "Two", &[&token("a")]);
        body.attachments = vec![file_body(&id(70), "gone.txt")];
        account.put_note(body);
        device.act(|vault| vault.app.server_key_check_owed = true);
        let lines = asks(&account, &device, enter);
        assert!(!lines.is_empty(), "{name}");
        assert!(lines.iter().all(|line| is_for_joined(line)), "{name}: {lines:?}");

        let (account, device) = new();
        device.sealed().leave().unwrap();
        device.write(&id(1), "One");
        device.vault.borrow_mut().app.settings.sync_enabled = false;
        device.attach(&id(1), "text");
        device.conn().execute("DELETE FROM attachments", []).unwrap();
        device.vault.borrow_mut().app.settings.sync_enabled = true;
        let lines = asks(&account, &device, enter);
        assert!(!lines.is_empty(), "{name}");
        assert!(lines.iter().all(|line| line.contains("/api/v1/")), "{name}: {lines:?}");
    }
}

#[test]
fn a_sync_from_the_app_says_what_it_did() {
    let (account, device) = new();
    device.write(&id(1), "One");
    account.put_note(note_body(&id(2), "There", &[&token("a")]));
    let outcome = device.act(|vault| sync::perform_sync(&mut vault.app, false)).unwrap();
    assert_eq!((outcome.synced, outcome.rejected, outcome.skipped), (2, 0, 0));
    device.act(|vault| assert_eq!(vault.app.all_notes().len(), 2));
    assert!(SyncRepository::new(device.conn()).get_metadata().unwrap().unwrap().last_sync_at.is_some());

    // Two items of the server that can't be read are told of, once
    let bad = account.put_note(note_body(&id(3), "Bad", &[&token("b")]));
    account.plant(super::server::WireItem { id: id(4), ..bad.clone() });
    account.plant(super::server::WireItem { id: id(5), ..bad });
    for expected in [2, 0] {
        let outcome = device.act(|vault| sync::perform_sync(&mut vault.app, false)).unwrap();
        assert_eq!(outcome.skipped, expected);
    }
}

#[test]
fn a_full_sync_pulls_from_the_beginning() {
    let (account, device) = new();
    account.put_note(note_body(&id(1), "There", &[&token("a")]));
    device.sync();
    // Lost here, which the cursor hides
    device.conn().execute("DELETE FROM notes", []).unwrap();
    device.act(|vault| sync::perform_sync(&mut vault.app, false)).unwrap();
    assert!(device.find(&id(1)).is_none());
    device.act(|vault| sync::perform_sync(&mut vault.app, true)).unwrap();
    assert_eq!(device.text(&id(1)), "There");
}

#[test]
fn a_failure_is_shown_with_the_nearest_message_and_holds_off_the_next_sync() {
    type Shown = (u16, Option<u64>, &'static str, bool);
    let cases: [Shown; 4] = [
        (503, Some(300), "sync.server_busy", true),
        (403, None, "sync.account_deactivated", true),
        (500, None, "sync.request_failed", false),
        (404, None, "sync.request_failed", false),
    ];
    for (status, retry_after, message, waits) in cases {
        let (account, device) = new();
        account.server.before(move |_| Some(Answer { retry_after, ..Answer::refused(status) }));
        device.act(|vault| {
            sync::trigger_sync(&mut vault.app);
            let expected = rust_i18n::t!(message, seconds = 300).to_string();
            assert!(vault.app.error.as_ref().is_some_and(|error| error.contains(&expected)), "{status}: {:?}", vault.app.error);
            assert_eq!(vault.app.sync_paused_until.is_some(), waits, "{status}");
        });
    }
    let (account, device) = new();
    account.server.revoke(&device.account);
    let error = device.act(|vault| sync::perform_sync(&mut vault.app, false)).unwrap_err();
    assert_eq!(error.to_string(), rust_i18n::t!("sync.key_refused"));
    let (account, device) = new();
    account.server.vault(&account.on_server, |vault| vault.generation = 7);
    let error = device.act(|vault| sync::perform_sync(&mut vault.app, false)).unwrap_err();
    assert_eq!(error.to_string(), rust_i18n::t!("envelope.diverged"));
}

#[test]
fn a_push_that_failed_is_told_though_the_pull_got_through() {
    let (account, device) = new();
    device.write(&id(1), "One");
    account.put_note(note_body(&id(2), "There", &[&token("a")]));
    account.server.before(|seen| seen.is("POST sync/push").then(|| Answer { retry_after: Some(30), ..Answer::refused(503) }));
    device.act(|vault| {
        sync::trigger_sync(&mut vault.app);
        assert!(vault.app.error.is_some() && vault.app.sync_paused_until.is_some());
        assert_eq!(vault.app.all_notes().len(), 2);
    });

    account.server.behave();
    account.server.store().is_full = true;
    let outcome = device.act(|vault| sync::perform_sync(&mut vault.app, false)).unwrap();
    assert!(outcome.quota_exceeded && outcome.blob_failure.is_none());
}

#[test]
fn what_the_server_doesn_t_take_is_named() {
    let (account, device) = new();
    for number in 1..=3 {
        device.write(&id(number), "One");
    }
    let of_note = format!("\"{}\"", id(2));
    account.server.before(move |seen| {
        let is_refused = seen.is("PUT blobs/") || (seen.is("POST sync/push") && String::from_utf8_lossy(&seen.body).contains(&of_note));
        is_refused.then(|| Answer::refused(413))
    });
    device.vault.borrow_mut().app.settings.sync_enabled = false;
    device.attach(&id(1), "text");
    let outcome = device.act(|vault| sync::perform_sync(&mut vault.app, false)).unwrap();
    assert_eq!((outcome.refused_notes, outcome.refused_attachments.len()), (1, 1));
    let name = device.note(&id(1)).attachments[0].filename.clone();
    assert!(outcome.too_large_message().unwrap().contains(&name));
    let outcome = device.act(|vault| sync::perform_sync(&mut vault.app, false)).unwrap();
    assert_eq!(outcome.too_large_message(), None, "they've just heard");
}

#[test]
fn the_inbox_comes_by_its_own_route_and_stays_on_screen_if_it_can_t_be_read() {
    let (account, device) = new();
    let item = json!({ "id": id(50), "content": "From a script", "tags": [], "createdAt": "2020-01-01T00:00:00Z", "source": null, "sizeBytes": 13 });
    let with_count = |count: u32| move |seen: &super::server::Seen, answer: Answer| {
        if !seen.is("POST sync/pull") {
            return answer;
        }
        let mut page = answer.value();
        page["inboxCount"] = json!(count);
        Answer::json(page)
    };
    let shown = || device.act(|vault| {
        sync::perform_sync(&mut vault.app, false).unwrap();
        vault.app.inbox_items.len()
    });
    account.server.after(with_count(2));
    account.server.before(move |seen| seen.path.ends_with("/api/v1/inbox").then(|| Answer::json(json!([item, { "id": "no item" }]))));
    assert_eq!(shown(), 1);
    account.server.before(|seen| seen.path.ends_with("/api/v1/inbox").then(|| Answer::refused(500)));
    assert_eq!(shown(), 1);
    account.server.after(with_count(0));
    assert_eq!(shown(), 0);
}

#[test]
fn a_sync_on_its_own_thread_is_the_same_one_and_waits_for_another_copy_of_the_program() {
    let (account, device) = new();
    device.write(&id(1), "One");
    device.act(|vault| {
        vault.app.unlock_password = Some(zeroize::Zeroizing::new(crate::change_tests::vault::PASSWORD.to_string()));
        vault.app.enable_background_sync();
        vault.app.server_key_check_owed = true;
        sync::trigger_sync(&mut vault.app);
        vault.app.sync_job.as_mut().unwrap().thread().join().unwrap();
        sync::poll_background_sync(&mut vault.app);
        assert!(vault.app.sync_job.is_none());
        assert_eq!(vault.app.error, None);
    });
    assert_eq!(account.note(&id(1)).unwrap().content, "One");
    assert!(account.server.seen().iter().all(|seen| is_for_joined(&seen.path)));

    // Another copy syncs just now
    device.vault.borrow_mut().app.settings.sync_enabled = false;
    device.edit(&id(1), "Two");
    let lock = std::fs::File::options().write(true)
        .open(device.vault.borrow().path().with_file_name(format!("vault.db{}", crate::sealed_sync::LOCK_SUFFIX))).unwrap();
    lock.lock().unwrap();
    device.act(|vault| {
        vault.app.sync_in_background = false;
        vault.app.settings.sync_enabled = true;
        sync::trigger_sync(&mut vault.app);
        assert_eq!(vault.app.sync_requested, Some(false), "it's still to go");
        assert!(vault.app.sync_paused_until.is_some());
    });
    lock.unlock().unwrap();
    assert!(device.is_unsent(&id(1)));
}

#[test]
fn the_wrapped_key_of_version_1_is_left_alone() {
    let (account, device) = new();
    device.sync();
    let lines = asks(&account, &device, |app| {
        SyncRepository::new(app.db.as_ref().unwrap().connection()).record_sealed_pull(chrono::Utc::now()).unwrap();
        envelope::repair_server_key(app, "password").unwrap();
        let key = app.key.unwrap();
        envelope::change_password(app, "password", "another password", &key).unwrap();
        assert_eq!(app.error.as_deref(), Some(rust_i18n::t!("envelope.server_update_pending").as_ref()));
    });
    assert!(lines.is_empty(), "{lines:?}");
}

#[test]
fn a_backup_that_is_merged_into_a_joined_vault_sends_what_it_brought_and_undoes_nothing() {
    use crate::backup::{create_backup, restore_backup, RestoreKeys};
    let (account, device) = new();
    for number in 1..=4 {
        device.write(&id(number), "As backed up");
    }
    device.versions().create_version(&device.note(&id(1)), super::device::long_ago(), VersionReason::Sync, &device.key).unwrap();
    device.sync();
    let vault_password = "the notes password";
    crate::vault::store_local_envelope(device.conn(), &CryptoService::new(), vault_password, &device.key).unwrap();
    let backup = create_backup(device.vault.borrow().app.db.as_ref().unwrap(), &device.key, None).unwrap();
    device.edit(&id(1), "Newer");
    device.purge(&id(2));
    device.sync();
    // The server never had these: its account is another
    account.server.vault(&account.on_server, |vault| vault.lose("note", &id(3)));
    device.write(&id(5), "Not in the backup");
    device.sync();

    let keys = RestoreKeys::within(device.key);
    restore_backup(device.vault.borrow().app.db.as_ref().unwrap(), &backup, &keys, None).unwrap();
    assert_eq!(device.text(&id(1)), "As backed up");
    assert!(!device.is_unsent(&id(5)), "it isn't from the backup");
    let outcome = device.sync();
    assert!(outcome.lost_by_server.is_empty());
    assert_eq!(device.text(&id(1)), "Newer", "an old state is no edit");
    assert!(device.note(&id(2)).deleted_elsewhere, "nor does it undo a deletion");
    assert_eq!(account.note(&id(3)).unwrap().content, "As backed up");
    assert_eq!(device.count("notes WHERE needs_sync = 1"), 0);
    assert_eq!(device.count("note_versions JOIN notes ON notes.id = note_id WHERE pushed = 0 AND notes.deleted = 0"), 0);
}

#[test]
fn a_restored_search_is_no_edit_either() {
    use crate::backup::{create_backup, restore_backup, RestoreKeys};
    use crate::repository::sealed::ItemKind;
    let (account, device) = new();
    let searches = ["Kept", "Deleted", "Lost there", "Unsent"].map(|name| device.save_search(name));
    device.sync();
    let last = account.head("search", &searches[1]).and_then(|item| account.open(&item));
    let Some(crate::sealed_body::Body::Search(last)) = last else { panic!() };
    // As it is while a change waits for its first sync
    device.conn().execute("UPDATE saved_searches SET needs_sync = 1, sync_hash = NULL WHERE id = ?1", [&searches[3]]).unwrap();
    crate::vault::store_local_envelope(device.conn(), &CryptoService::new(), "the notes password", &device.key).unwrap();
    let backup = create_backup(device.vault.borrow().app.db.as_ref().unwrap(), &device.key, None).unwrap();
    account.put_deletion(ItemKind::Search, &searches[1], &[&token("gone"), &last.content_hash]);
    for lost in &searches[2..] {
        account.server.vault(&account.on_server, |vault| vault.lose("search", lost));
    }

    // A new device that hasn't heard of any of it
    let other = account.device();
    connect(&other);
    crate::vault::store_local_envelope(other.conn(), &CryptoService::new(), "the notes password", &other.key).unwrap();
    let mut keys = RestoreKeys::within(device.key);
    keys.vault_key = other.key;
    restore_backup(other.vault.borrow().app.db.as_ref().unwrap(), &backup, &keys, None).unwrap();
    account.server.seen();
    other.sync();
    assert_eq!(other.search_names(), ["Kept", "Lost there", "Unsent"].map(str::to_string).into());
    assert!(account.is_gone("search", &searches[1]));
    let sent: Vec<String> = account.pushes().concat().into_iter().map(|item| item.id).collect();
    assert_eq!(sent.iter().collect::<std::collections::BTreeSet<_>>(), searches[2..].iter().collect());
    assert_eq!(other.count("saved_searches WHERE needs_sync = 1"), 0);
}

/// Nobody else has the text that a restored note takes the place of.
#[test]
fn a_restored_note_leaves_what_was_unsent_in_the_history() {
    use crate::backup::{create_backup, restore_backup, RestoreKeys};
    let (account, device) = new();
    for number in 1..=3 {
        device.write(&id(number), "As backed up");
    }
    device.sync();
    crate::vault::store_local_envelope(device.conn(), &CryptoService::new(), "the notes password", &device.key).unwrap();
    let backup = create_backup(device.vault.borrow().app.db.as_ref().unwrap(), &device.key, None).unwrap();
    device.retype(&id(1), "Typed since");
    account.change_there(&id(2), |note| note.content = "Theirs".to_string());
    device.retype(&id(2), "Mine");
    device.sync();
    assert!(device.conflict(&id(2)).is_some());
    device.retype(&id(1), "And not sent");
    restore_backup(device.vault.borrow().app.db.as_ref().unwrap(), &backup, &RestoreKeys::within(device.key), None).unwrap();
    assert!(device.history_texts(&id(1)).contains("And not sent"));
    assert!(device.history_texts(&id(2)).contains("Mine"));
    assert!(device.history(&id(3)).is_empty());
    device.sync();
    let other = account.device();
    other.sync();
    assert!(other.history_texts(&id(1)).contains("And not sent"));
}

/// What the history keeps is more than text and tags.
#[test]
fn whatever_differs_in_a_note_that_a_restore_replaces_goes_into_its_history() {
    use crate::backup::{create_backup, restore_backup, RestoreKeys};
    let account = Account::new();
    let device = account.device();
    for number in 1..=4 {
        device.write(&id(number), "As backed up");
    }
    device.sync();
    crate::vault::store_local_envelope(device.conn(), &CryptoService::new(), "the notes password", &device.key).unwrap();
    let backup = create_backup(device.vault.borrow().app.db.as_ref().unwrap(), &device.key, None).unwrap();
    let file = device.attach(&id(1), "only here");
    device.act(|vault| {
        vault.change(&id(2), |note| note.color = Some("red".to_string()));
        vault.change(&id(3), |note| note.word_wrap = !note.word_wrap);
        // The history has nothing of this one
        vault.change(&id(4), |note| note.pinned = true);
    });
    let wrap = device.note(&id(3)).word_wrap;
    restore_backup(device.vault.borrow().app.db.as_ref().unwrap(), &backup, &RestoreKeys::within(device.key), None).unwrap();

    let kept = |number: u32| device.history(&id(number)).into_iter().next().unwrap();
    assert_eq!(kept(1).attachments[0].id, file);
    assert_eq!(kept(2).color.as_deref(), Some("red"));
    assert_eq!(kept(3).word_wrap, Some(wrap));
    assert!(device.history(&id(4)).is_empty());
    device.sync();
    assert_eq!(account.blobs(), 1);
}
