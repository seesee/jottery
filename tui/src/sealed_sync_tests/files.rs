//! The files that notes name, on their way up and down.

use std::sync::{Arc, Mutex};

use chrono::Duration;
use serde_json::json;

use super::device::{file_body, id, note_body, version_body, Account, Device};
use super::server::{Answer, Seen};
use crate::change_tests::vault::{token, Choice, Vault};
use crate::models::sync::ConflictData;
use crate::repository::sealed::ItemKind;
use crate::repository::sync::SyncRepository;
use crate::repository::{History, VersionReason};
use crate::sealed_body::NoteBody;
use crate::sealed_sync::run::StopReason;

/// A device with notes 1 to `count`, each with a file that is still to go
fn with_files(count: u32) -> (Account, Device, Vec<String>) {
    let account = Account::new();
    let device = account.device();
    let files = (1..=count).map(|number| {
        device.write(&id(number), &format!("Note {number}"));
        device.attach(&id(number), &format!("file {number}"))
    }).collect();
    (account, device, files)
}

/// A note that waits in a conflict. `theirs` changes the server's side as well
fn in_conflict(theirs: impl FnOnce(&mut NoteBody)) -> (Account, Device) {
    let account = Account::new();
    let device = account.device();
    device.write(&id(1), "One");
    device.sync();
    account.change_there(&id(1), |note| {
        note.content = "Theirs".to_string();
        theirs(note);
    });
    device.edit(&id(1), "Mine");
    device.sync();
    (account, device)
}

/// The same, whose server's side names a file
fn with_their_file(file: &mut String) -> (Account, Device) {
    let (account, device) = in_conflict(|_| {});
    let theirs = account.put_file("theirs");
    file.clone_from(&theirs.id);
    account.change_there(&id(1), |note| note.attachments.push(theirs));
    device.sync();
    assert!(device.conflict(&id(1)).is_some());
    (account, device)
}

fn is_upload(seen: &Seen) -> bool {
    seen.is("PUT blobs/")
}

fn uploads(account: &Account) -> usize {
    account.server.seen().iter().filter(|seen| is_upload(seen)).count()
}

/// Answer the uploads of these files in this way, if any are named, or else of all.
fn refuse_uploads(account: &Account, ids: &[&String], answer: impl Fn() -> Answer + Send + 'static) {
    let ids: Vec<String> = ids.iter().map(|id| id.to_string()).collect();
    account.server.before(move |seen| (is_upload(seen) && (ids.is_empty() || ids.iter().any(|id| seen.path.ends_with(id.as_str())))).then(&answer));
}

fn is_held_back(device: &Device, id: &str) -> Option<String> {
    device.sealed().held_back_item(ItemKind::File, id).unwrap().map(|item| item.reason)
}

// ---------------------------------------------------------------- Up

#[test]
fn a_file_goes_up_once_before_its_note_and_opens_on_another_device() {
    let (account, device, files) = with_files(1);
    device.sync();
    let lines: Vec<String> = account.server.seen().iter().map(Seen::line).collect();
    let place = |start: &str| lines.iter().position(|line| line.starts_with(start)).unwrap();
    assert!(place("PUT blobs/") < place("POST sync/push"), "{lines:?}");

    let other = account.device();
    other.sync();
    assert_eq!(other.file_text(&files[0]).as_deref(), Some("file 1"));
    device.edit(&id(1), "Changed");
    device.sync();
    other.sync();
    assert_eq!(uploads(&account), 0);
}

#[test]
fn a_file_that_only_an_old_version_names_goes_up_and_one_that_nothing_names_stays() {
    let (account, device, files) = with_files(2);
    device.versions().create_version(&device.note(&id(1)), super::device::long_ago(), VersionReason::Sync, &device.key).unwrap();
    for number in [1, 2] {
        device.act(|vault| vault.change(&id(number), |note| note.attachments.clear()));
    }
    device.conn().execute("DELETE FROM note_versions WHERE note_id = ?1", [id(2)]).unwrap();
    // Only this device may have such a version
    device.conn().execute(
        "INSERT INTO note_versions (version_key, note_id, version, created_at, synced_at, content, tags, attachments, reason)
         SELECT ?1 || ':local:1', ?1, 1, created_at, created_at, content, tags, ?2, 'edit' FROM notes WHERE id = ?1",
        [id(2), json!([{ "id": files[1], "filename": "a", "mimeType": "text/plain", "size": 1, "data": files[1] }]).to_string()],
    ).unwrap();
    device.sync();
    assert_eq!(account.server.vault(&account.on_server, |vault| vault.blobs.keys().cloned().collect::<Vec<_>>()), [files[0].clone()]);
}

#[test]
fn a_file_of_a_note_in_a_conflict_waits_with_it() {
    let account = Account::new();
    let device = account.device();
    device.write(&id(1), "One");
    device.sync();
    account.change_there(&id(1), |note| note.content = "Theirs".to_string());
    device.edit(&id(1), "Mine");
    device.sync();
    device.attach(&id(1), "mine too");
    device.conn().execute("DELETE FROM note_versions", []).unwrap();
    device.sync();
    assert_eq!(account.blobs(), 0);
    device.settle(&id(1), Choice::Mine);
    device.sync();
    assert_eq!(account.blobs(), 1);
}

/// The versions of such a note go, unless the server only has its deletion. If the note were then
/// deleted for good, nobody would have the file that they name.
#[test]
fn the_files_of_a_version_go_up_with_it_while_its_note_waits_in_a_conflict() {
    // The server takes the versions of a note that it has, as this account's conflict says
    for the_server in ["has the note", "has its deletion", "isn't the one that the conflict is with"] {
        let is_taken = the_server == "has the note";
        let (account, device) = in_conflict(|_| {});
        if the_server == "has its deletion" {
            account.delete_there(&id(1));
            device.sync();
        } else if !is_taken {
            let left = ConflictData { server_key_id: Some("of another account".to_string()), ..device.conflict(&id(1)).unwrap() };
            SyncRepository::new(device.conn()).set_conflict(&id(1), &left).unwrap();
        }
        let kept = device.attach(&id(1), "in the version");
        device.edit(&id(1), "Mine still");
        device.act(|vault| vault.change(&id(1), |note| note.attachments.clear()));
        // One that only the note names waits with it
        let waits = device.attach(&id(1), "in the note");
        device.notes().change(&device.note(&id(1)), &device.key, History::Unchanged, |note| {
            note.content = "Mine at last".to_string();
            Ok(())
        }).unwrap();
        device.sync();
        assert!(device.conflict(&id(1)).is_some());
        let there = |file: &String| account.server.vault(&account.on_server, |vault| vault.blobs.contains_key(file));
        assert_eq!((there(&kept), there(&waits)), (is_taken, false), "the server {the_server}");
        assert_eq!(account.version_texts().contains("Mine"), is_taken, "the server {the_server}");
    }
}

#[test]
fn a_file_that_the_server_doesn_t_take_waits_a_day_and_its_note_goes_without_it() {
    for (answer, reason) in [(413, "too_large"), (400, "bad_request")] {
        let (account, device, files) = with_files(2);
        refuse_uploads(&account, &[&files[0]], move || Answer::refused(answer));
        let outcome = device.sync();
        assert_eq!(outcome.held_back.iter().map(|item| (item.id.clone(), item.reason.as_str())).collect::<Vec<_>>(), [(files[0].clone(), reason)]);
        assert_eq!((account.blobs(), account.note(&id(1)).unwrap().attachments.len()), (1, 1));
        account.server.seen();
        device.wait(Duration::hours(23));
        device.sync();
        assert_eq!(uploads(&account), 0);
        account.server.behave();
        device.wait(Duration::hours(1));
        assert!(device.sync().held_back.is_empty());
        assert_eq!(account.blobs(), 2);
    }
}

#[test]
fn a_file_that_can_t_be_read_here_is_held_back_before_it_is_sent() {
    let (account, device, files) = with_files(1);
    device.conn().execute("UPDATE attachments SET data = 'damaged'", []).unwrap();
    device.sync();
    assert_eq!(is_held_back(&device, &files[0]).as_deref(), Some("data"));
    assert_eq!((uploads(&account), account.note(&id(1)).is_some()), (0, true));
}

#[test]
fn a_full_account_holds_the_file_back_for_that_and_the_notes_still_go() {
    let (account, device, files) = with_files(2);
    refuse_uploads(&account, &[], || Answer::coded(507, "storage_quota_exceeded"));
    let outcome = device.try_sync();
    assert_eq!(outcome.stopped.unwrap().reason, StopReason::OverQuota);
    assert!(outcome.has_pulled);
    assert_eq!(uploads(&account), 1, "the next would end the same way");
    let held: Vec<Option<String>> = files.iter().map(|file| is_held_back(&device, file)).collect();
    assert_eq!(held.iter().flatten().collect::<Vec<_>>(), ["storage_quota_exceeded"]);
    assert!(account.note(&id(1)).is_some() && account.note(&id(2)).is_some());
}

/// An upload that says nothing about the file
type Loss = (fn() -> Answer, StopReason);
const LOSSES: [Loss; 3] = [
    (Answer::lost, StopReason::Offline),
    (|| Answer::refused(500), StopReason::ServerError),
    (|| Answer::refused(408), StopReason::TimedOut),
];

#[test]
fn an_upload_without_an_answer_is_left_for_the_next_sync_and_everything_else_goes_on() {
    for (answer, reason) in LOSSES {
        let (account, device, files) = with_files(3);
        refuse_uploads(&account, &[&files[0]], answer);
        let outcome = device.try_sync();
        assert_eq!(outcome.stopped.unwrap().reason, reason);
        assert!(outcome.has_pulled && outcome.held_back.is_empty());
        assert_eq!((account.blobs(), account.note(&id(1)).is_some()), (2, true));
        assert_eq!(uploads(&account), 3);
        account.server.behave();
        device.sync();
        assert_eq!(account.blobs(), 3);
    }
}

#[test]
fn a_file_lost_three_times_in_a_row_waits_a_day_like_one_that_is_too_large() {
    for (answer, _) in LOSSES {
        let (account, device, files) = with_files(1);
        refuse_uploads(&account, &[], answer);
        for _ in 0..3 {
            assert_eq!(is_held_back(&device, &files[0]), None);
            device.try_sync();
        }
        assert!(is_held_back(&device, &files[0]).is_some());
        account.server.seen();
        device.sync();
        assert_eq!(uploads(&account), 0);
        device.wait(Duration::days(1));
        device.try_sync();
        assert_eq!(uploads(&account), 1);
    }
}

#[test]
fn a_lost_upload_counts_only_if_a_later_request_got_through() {
    let (account, device, files) = with_files(1);
    account.server.before(|seen| (!seen.is("GET vault")).then(Answer::lost));
    for _ in 0..5 {
        assert_eq!(device.stops_for(), Some(StopReason::Offline));
    }
    assert_eq!(is_held_back(&device, &files[0]), None);
    assert!(device.sealed().lost_uploads().unwrap().is_empty());
}

#[test]
fn going_up_or_a_busy_server_doesn_t_count_as_lost() {
    let (account, device, files) = with_files(1);
    refuse_uploads(&account, &[], Answer::lost);
    device.try_sync();
    device.try_sync();
    refuse_uploads(&account, &[], || Answer::refused(503));
    let outcome = device.try_sync();
    assert_eq!(outcome.stopped.unwrap().reason, StopReason::Busy);
    assert_eq!(is_held_back(&device, &files[0]), None);
    assert_eq!(device.sealed().lost_uploads().unwrap(), files, "neither more nor less");
    account.server.behave();
    device.sync();
    assert!(device.sealed().lost_uploads().unwrap().is_empty());
}

#[test]
fn two_lost_uploads_in_a_row_or_a_busy_server_end_the_files_of_this_sync() {
    let (account, device, _) = with_files(5);
    refuse_uploads(&account, &[], || Answer::refused(500));
    device.try_sync();
    assert_eq!(uploads(&account), 2);
    assert!((1..=5).all(|number| account.note(&id(number)).is_some()));

    let (account, device, _) = with_files(5);
    refuse_uploads(&account, &[], || Answer::refused(429));
    device.try_sync();
    assert_eq!(uploads(&account), 1);
    assert!((1..=5).all(|number| account.note(&id(number)).is_some()));

    // One that goes up in between shows that it's not the line
    let (account, device, _) = with_files(5);
    let mut count = 0;
    account.server.before(move |seen| {
        count += is_upload(seen) as usize;
        (is_upload(seen) && count % 2 == 1).then(Answer::lost)
    });
    device.try_sync();
    assert_eq!(uploads(&account), 5);
}

#[test]
fn a_revoked_device_stops_at_a_file() {
    let (account, device, _) = with_files(2);
    let (server, on_server) = (account.server.clone(), device.account.clone());
    account.server.before(move |seen| {
        if is_upload(seen) {
            server.revoke(&on_server);
        }
        None
    });
    let outcome = device.try_sync();
    assert_eq!((outcome.stopped.unwrap().reason, outcome.has_pulled), (StopReason::Revoked, false));
}

// ---------------------------------------------------------------- What the server says it lacks

#[test]
fn a_file_that_the_server_lost_goes_up_in_the_same_sync_but_only_once() {
    let (account, device, files) = with_files(1);
    device.sync();
    account.server.vault(&account.on_server, |vault| vault.blobs.clear());
    device.edit(&id(1), "Changed");
    account.server.seen();
    device.sync();
    assert_eq!((account.blobs(), uploads(&account)), (1, 1));

    // One that says it lacks it all the same
    let lost = files[0].clone();
    account.server.after(move |seen, answer| {
        if !seen.is("POST sync/push") {
            return answer;
        }
        let mut reply = answer.value();
        reply["missingBlobs"] = json!([lost]);
        Answer::json(reply)
    });
    device.edit(&id(1), "Again");
    device.sync();
    assert_eq!(uploads(&account), 1);

    // Nor in another round of the same sync
    device.write(&id(9), "Two");
    device.sync();
    account.delete_there(&id(9));
    device.edit(&id(1), "And again");
    device.edit(&id(9), "Kept");
    account.server.seen();
    device.sync();
    let seen = account.server.seen();
    let count = |line: &str| seen.iter().filter(|seen| seen.is(line)).count();
    assert_eq!(count("POST sync/pull"), 2);
    assert_eq!(seen.iter().filter(|seen| is_upload(seen)).count(), 1);
}

#[test]
fn if_an_answer_has_no_room_for_all_missing_files_the_items_go_again_until_all_is_said() {
    let account = Account::new();
    let device = account.device();
    let bodies: Vec<_> = (0..1001).map(|number| file_body(&uuid::Uuid::from_u128(0x4000_8000_0000_0000_0000 + number).to_string(), "a.txt")).collect();
    let mut body = note_body(&id(1), "One", &[&token("a")]);
    body.attachments = bodies.clone();
    account.put_note(body);
    device.try_sync();
    // This device has the last of them, which the first answer has no room for
    let last = bodies.iter().map(|file| file.id.clone()).max().unwrap();
    device.files().store(&last, "a.txt", "text/plain", 4, b"last", &device.key).unwrap();
    device.files().mark_pushed(&last).unwrap();
    let own = bodies[0].id.clone();
    device.files().store(&own, "a.txt", "text/plain", 4, b"own", &device.key).unwrap();
    device.files().mark_pushed(&own).unwrap();
    device.retype(&id(1), "Mine");
    device.sync();
    let there = account.server.vault(&account.on_server, |vault| vault.blobs.keys().cloned().collect::<Vec<_>>());
    assert!(there.contains(&own) && there.contains(&last), "{there:?}");
    assert!(!device.is_unsent(&id(1)));
}

// ---------------------------------------------------------------- Down

#[test]
fn the_files_of_a_conflict_s_other_side_come_too_so_that_it_can_be_kept_offline() {
    let account = Account::new();
    let device = account.device();
    device.write(&id(1), "One");
    device.sync();
    let theirs = account.put_file("theirs");
    let file = theirs.id.clone();
    account.change_there(&id(1), |note| {
        note.content = "Theirs".to_string();
        note.attachments.push(theirs);
    });
    device.edit(&id(1), "Mine");
    device.sync();
    assert!(device.conflict(&id(1)).is_some());
    assert_eq!(device.file_text(&file).as_deref(), Some("theirs"));
    let name = device.files().get(&file, &device.key).unwrap().unwrap().0;
    assert_eq!(name, "theirs");
}

fn fetches(account: &Account) -> usize {
    account.server.seen().iter().filter(|seen| seen.is("GET blobs/")).count()
}

#[test]
fn a_file_that_isn_t_there_is_asked_for_once_told_of_and_asked_for_when_the_note_comes_again() {
    let account = Account::new();
    let device = account.device();
    let file = account.put_file("late");
    let blob = account.server.vault(&account.on_server, |vault| vault.blobs.remove(&file.id).unwrap());
    let mut body = note_body(&id(1), "One", &[&token("a")]);
    body.attachments.push(file.clone());
    account.put_note(body);
    for expected in [1, 0] {
        let outcome = device.sync();
        assert_eq!(fetches(&account), expected);
        assert!(outcome.lacking_files.unwrap()[&id(1)].contains(&file.id));
    }
    // Another device sends it, and the server gives the note again
    let head = account.head("note", &id(1)).unwrap();
    account.server.vault(&account.on_server, |vault| vault.blobs.insert(file.id.clone(), blob));
    account.plant(head);
    assert!(device.sync().lacking_files.unwrap().is_empty());
    assert_eq!(device.file_text(&file.id).as_deref(), Some("late"));
}

#[test]
fn a_file_that_doesn_t_open_is_told_of_and_not_stored() {
    let account = Account::new();
    let device = account.device();
    let (file, other) = (account.put_file("one"), account.put_file("two"));
    account.server.vault(&account.on_server, |vault| {
        let swapped = vault.blobs[&other.id].clone();
        vault.blobs.insert(file.id.clone(), swapped);
    });
    let mut body = note_body(&id(1), "One", &[&token("a")]);
    body.attachments.push(file.clone());
    account.put_note(body);
    let outcome = device.sync();
    assert_eq!(outcome.unverified.iter().map(|item| (item.kind, item.id.clone())).collect::<Vec<_>>(), [(ItemKind::File, file.id.clone())]);
    assert_eq!(device.file_text(&file.id), None);
    assert_eq!(fetches(&account), 1);
    device.sync();
    assert_eq!(fetches(&account), 0, "it would be the same again");
    // Over once nothing names it
    account.change_there(&id(1), |note| note.attachments.clear());
    device.conn().execute("DELETE FROM note_versions", []).unwrap();
    assert!(device.sync().unverified.is_empty());
}

#[test]
fn files_that_can_t_be_fetched_keep_neither_the_others_nor_the_sync_and_come_last_the_next_time() {
    let account = Account::new();
    let device = account.device();
    let files: Vec<_> = (0..4).map(|number| account.put_file(&format!("file {number}"))).collect();
    for (number, file) in files.iter().enumerate() {
        let mut body = note_body(&id(number as u32 + 1), "One", &[&token("a")]);
        body.attachments.push(file.clone());
        account.put_note(body);
    }
    let bad: Vec<String> = files[..2].iter().map(|file| file.id.clone()).collect();
    account.server.before(move |seen| (seen.is("GET blobs/") && bad.iter().any(|id| seen.path.ends_with(id.as_str()))).then(|| Answer::refused(500)));
    let outcome = device.try_sync();
    assert_eq!((outcome.stopped.unwrap().reason, outcome.has_pulled), (StopReason::ServerError, true));
    assert_eq!((fetches(&account), device.count("attachments")), (2, 0), "two in a row are the server, not the files");
    device.try_sync();
    assert_eq!(device.count("attachments"), 2);
    account.server.behave();
    device.sync();
    assert_eq!(device.count("attachments"), 4);
}

#[test]
fn a_file_whose_note_is_gone_when_it_comes_isn_t_stored() {
    let account = Account::new();
    let device = account.device();
    let file = account.put_file("late");
    let mut body = note_body(&id(1), "One", &[&token("a")]);
    body.attachments.push(file.clone());
    account.put_note(body);
    device.once_answered(&account.server, "GET blobs/", |vault| {
        let notes = vault.notes();
        notes.delete(&id(1), &vault.key).unwrap();
        notes.empty_trash(&vault.key).unwrap();
    });
    device.sync();
    assert_eq!(device.count("attachments"), 0);
}

/// Nothing fetches it for a version alone, so what is thrown away then never comes back.
#[test]
fn a_file_whose_note_s_state_is_in_the_history_when_it_comes_is_kept() {
    for is_in_history in [true, false] {
        let account = Account::new();
        let device = account.device();
        let file = account.put_file("late");
        let mut body = note_body(&id(1), "One", &[&token("a")]);
        body.attachments.push(file.clone());
        account.put_note(body);
        device.once_answered(&account.server, "GET blobs/", move |vault| {
            let mut note = vault.note(&id(1));
            // Either way there is a history
            let mut earlier = note.clone();
            if !is_in_history {
                earlier.attachments.clear();
                earlier.content_hash = None;
            }
            vault.versions().create_version(&earlier, chrono::Utc::now(), VersionReason::ManualSync, &vault.key).unwrap().unwrap();
            note.attachments.clear();
            vault.notes().update(&note, &vault.key).unwrap();
        });
        device.sync();
        device.sync();
        assert!(device.note(&id(1)).attachments.is_empty());
        assert_eq!(device.file_text(&file.id).as_deref(), is_in_history.then_some("late"));
        assert_eq!(device.history(&id(1)).len(), 1);
    }
}

#[test]
fn a_version_s_files_are_not_fetched_until_the_note_needs_them() {
    let account = Account::new();
    let device = account.device();
    let file = account.put_file("old");
    account.put_note(note_body(&id(1), "One", &[&token("a")]));
    let mut version = version_body(&id(9), &id(1), "Older", &token("v"));
    version.attachments.push(file);
    account.put_version(version);
    device.sync();
    assert_eq!(fetches(&account), 0);
}

#[test]
fn files_go_and_come_one_at_a_time() {
    let (account, device, _) = with_files(3);
    let running = Arc::new(Mutex::new((0, 0)));
    let begun = running.clone();
    account.server.before(move |seen| {
        if seen.path.contains("/blobs/") {
            let mut running = begun.lock().unwrap();
            running.0 += 1;
            running.1 = running.1.max(running.0);
        }
        None
    });
    let ended = running.clone();
    account.server.after(move |seen, answer| {
        if seen.path.contains("/blobs/") {
            ended.lock().unwrap().0 -= 1;
        }
        answer
    });
    device.sync();
    account.device().sync();
    assert_eq!(running.lock().unwrap().1, 1);
}

/// Reading every note and version to see what names a file takes long in a large vault, so it is
/// done once for all files, whatever is wrong with them.
#[test]
fn all_notes_are_read_once_for_however_many_files() {
    use crate::repository::sealed_work::LOOKS;
    let looks = [1u32, 6].map(|count| {
        let account = Account::new();
        let device = account.device();
        device.write(&id(1), "One");
        // Too large, lost on the way, not what they claim to be, and good ones that are lacking
        account.server.store().upload_limit = 1;
        for number in 0..count {
            device.attach(&id(1), &format!("a file that is refused, {number}"));
            let mut body = note_body(&id(10 + number), "Theirs", &[&token("a")]);
            let bad = account.put_file(&format!("bad {number}"));
            account.server.vault(&account.on_server, |vault| vault.blobs.insert(bad.id.clone(), vec![0; 100]));
            body.attachments = vec![account.put_file(&format!("good {number}")), bad];
            account.put_note(body);
        }
        LOOKS.set(0);
        let outcome = device.sync();
        assert_eq!(outcome.held_back.len(), count as usize);
        assert_eq!(outcome.unverified.len(), count as usize);
        assert_eq!(device.count("attachments"), 2 * count as i64);
        LOOKS.get()
    });
    assert_eq!(looks[0], looks[1]);
    assert!(looks[0] <= 1, "{looks:?}");
}

/// The records go once nothing names the files, all of them in one look.
#[test]
fn what_was_wrong_with_files_is_forgotten_once_nothing_names_them() {
    let account = Account::new();
    let device = account.device();
    device.write(&id(1), "One");
    device.write(&id(2), "Two");
    account.server.store().upload_limit = 1;
    let files = [device.attach(&id(1), "refused"), device.attach(&id(1), "refused too"), device.attach(&id(2), "and this")];
    assert_eq!(device.sync().held_back.len(), 3);
    device.purge(&id(1));
    let outcome = device.sync();
    assert_eq!(outcome.held_back.iter().map(|item| item.id.clone()).collect::<Vec<_>>(), [files[2].clone()]);
}

// ---------------------------------------------------------------- That nothing names any more

/// It's in no version there either. Something else can name it here, or the server may not have it:
/// then another device's version may still come that does.
#[test]
fn a_file_that_another_device_takes_out_of_a_note_goes() {
    type Else = fn(&Device, &str);
    let cases: [(&str, Else, bool); 4] = [
        ("nothing else", |_, _| {}, false),
        ("another note", |device, _| {
            let file = device.note(&id(1)).attachments;
            device.act(|vault| vault.change(&id(2), |note| note.attachments = file));
        }, true),
        ("the history", |device, _| {
            device.versions().create_version(&device.note(&id(1)), super::device::long_ago(), VersionReason::Sync, &device.key).unwrap();
        }, true),
        ("the server hasn't got it", |device, file| {
            device.conn().execute("UPDATE attachments SET pushed = 0 WHERE id = ?1", [file]).unwrap();
        }, true),
    ];
    for (name, with_else, stays) in cases {
        let (account, device, files) = with_files(2);
        device.sync();
        with_else(&device, &files[0]);
        account.change_there(&id(1), |note| note.attachments.clear());
        if name == "the server hasn't got it" {
            account.server.before(|seen| is_upload(seen).then(|| Answer::refused(503)));
        }
        device.try_sync();
        assert!(device.note(&id(1)).attachments.is_empty(), "{name}");
        assert_eq!(device.files().is_held(&files[0]).unwrap(), stays, "{name}");
        assert_eq!(device.count("freed_files"), 0, "{name}");
        assert!(device.files().is_held(&files[1]).unwrap());
    }
}

/// Until the pull is over, a page can still come that names it.
#[test]
fn a_file_taken_out_elsewhere_waits_for_the_end_of_the_pull() {
    let (account, device, files) = with_files(1);
    device.sync();
    account.change_there(&id(1), |note| note.attachments.clear());
    account.server.after(|seen, answer| {
        if !seen.is("POST sync/pull") {
            return answer;
        }
        // There is always more, but the next page doesn't come
        if seen.json()["cursor"] == "last" {
            return Answer::refused(503);
        }
        let mut reply = answer.value();
        reply["hasMore"] = json!(true);
        reply["cursor"] = json!("last");
        reply["remaining"] = json!(1);
        Answer::json(reply)
    });
    device.try_sync();
    assert!(device.note(&id(1)).attachments.is_empty());
    assert!(device.files().is_held(&files[0]).unwrap());
    account.server.behave();
    device.sync();
    assert!(!device.files().is_held(&files[0]).unwrap());
}

#[test]
fn the_files_of_a_conflict_s_other_side_go_once_nothing_names_them() {
    // Whatever is chosen, that side is in a note or in the history
    for choice in [Choice::Mine, Choice::Servers, Choice::Both] {
        let mut file = String::new();
        let (account, device) = with_their_file(&mut file);
        assert!(device.files().is_held(&file).unwrap());
        device.settle(&id(1), choice);
        device.sync();
        assert!(device.files().is_held(&file).unwrap(), "{choice:?}");
        drop(account);
    }

    // The server's side moves on, without the file
    let mut file = String::new();
    let (account, device) = with_their_file(&mut file);
    account.change_there(&id(1), |note| note.attachments.clear());
    device.sync();
    assert!(device.conflict(&id(1)).is_some() && !device.files().is_held(&file).unwrap());

    // The note is deleted for good here
    let mut file = String::new();
    let (_account, device) = with_their_file(&mut file);
    device.purge(&id(1));
    assert!(!device.files().is_held(&file).unwrap());
}

/// Another note that names it goes, and the end of the sync looks who else does.
#[test]
fn a_file_that_only_the_other_side_of_a_conflict_names_stays() {
    let mut file = String::new();
    let (account, device) = with_their_file(&mut file);
    device.write(&id(2), "Names it too");
    device.act(|vault| vault.change(&id(2), |note| note.attachments.push(Vault::attachment(&file, "theirs"))));
    device.sync();
    account.delete_there(&id(2));
    device.sync();
    device.act(|vault| vault.purge_remote_deletions(chrono::Utc::now() + Duration::days(40)));
    assert!(device.find(&id(2)).is_none());
    device.conn().execute("DELETE FROM note_versions", []).unwrap();
    assert_eq!(device.count("freed_files"), 1);
    device.sync();
    assert_eq!(device.count("freed_files"), 0);
    assert!(device.conflict(&id(1)).is_some() && device.files().is_held(&file).unwrap());
}

/// The user may choose that side yet, and nobody else may have the file.
#[test]
fn a_file_taken_out_of_one_side_of_a_conflict_stays_for_the_other() {
    let account = Account::new();
    let device = account.device();
    device.write(&id(1), "One");
    let file = device.attach(&id(1), "on both sides");
    device.sync();
    account.change_there(&id(1), |note| note.content = "Theirs".to_string());
    device.edit(&id(1), "Mine");
    device.sync();
    assert!(device.conflict(&id(1)).is_some());
    device.conn().execute("DELETE FROM note_versions", []).unwrap();
    device.act(|vault| {
        vault.select(&id(1));
        crate::ui::operations::attachments::remove_attachment_from_current_note(&mut vault.app).unwrap();
    });
    assert!(device.files().is_held(&file).unwrap());
    account.change_there(&id(1), |note| note.attachments.clear());
    device.sync();
    assert!(!device.files().is_held(&file).unwrap());
}
