//! A device and a server with everything between them that a sync can meet, and what both have in
//! the end, without the tokens.

use std::collections::{BTreeMap, BTreeSet};

use super::device::{id, note_body, search_body, version_body, Account, Device, LONG_AGO};
use super::server::WireItem;
use crate::change_tests::vault::token;
use crate::repository::VersionReason;
use crate::sealed_body::Body;

pub const FRESH: u32 = 1;
pub const CHANGED: u32 = 2;
pub const DELETED_HERE: u32 = 3;
pub const BOTH_CHANGED: u32 = 4;
pub const CHANGED_THERE: u32 = 5;
pub const DELETED_THERE: u32 = 6;
pub const BINNED: u32 = 7;
pub const EDITED_AND_DELETED: u32 = 8;
pub const NEW_THERE: u32 = 9;
pub const FILE_LOST: u32 = 10;
pub const TAKEN_NUMBER: u32 = 11;
pub const SPOILED: u32 = 12;
pub const UNKNOWN_FILES: u32 = 13;
/// In a conflict since an earlier sync
pub const IN_CONFLICT: u32 = 14;
const NOTES: u32 = 14;

pub struct Busy {
    pub account: Account,
    pub device: Device,
    kept: (super::device::Kept, super::server::Vault),
}

impl Busy {
    /// Everything as it was, here and there
    pub fn again(&mut self) {
        self.device.put_back(&self.kept.0);
        self.account.server.behave();
        self.account.server.vault(&self.account.on_server, |vault| *vault = self.kept.1.clone());
        self.account.server.seen();
    }
}

fn keep_version(device: &Device, id: &str) {
    device.versions().create_version(&device.note(id), super::device::long_ago(), VersionReason::Sync, &device.key).unwrap();
}

pub fn busy() -> Busy {
    let account = Account::new();
    let device = account.device();
    for number in 2..=NOTES {
        if ![NEW_THERE, SPOILED].contains(&number) {
            device.write(&id(number), &format!("Note {number}"));
        }
    }
    device.attach(&id(FILE_LOST), "file that the server loses");
    let searches = ["Kept", "Deleted here", "Deleted there", "Both"].map(|name| device.save_search(name));
    device.sync();
    account.change_there(&id(IN_CONFLICT), |note| note.content = "Theirs, long since".to_string());
    device.retype(&id(IN_CONFLICT), "Mine, long since");
    device.sync();

    // Since then, there
    account.change_there(&id(BOTH_CHANGED), |note| note.content = "Theirs".to_string());
    account.change_there(&id(CHANGED_THERE), |note| note.content = "Newer".to_string());
    for number in [DELETED_THERE, BINNED, EDITED_AND_DELETED] {
        account.delete_there(&id(number));
    }
    let mut new = note_body(&id(NEW_THERE), "New there", &[&token("n")]);
    new.attachments.push(account.put_file("file from there"));
    account.put_note(new);
    let bad = account.put_note(note_body(&id(40), "Bad", &[&token("s")]));
    account.server.vault(&account.on_server, |vault| vault.lose("note", &id(40)));
    account.plant(WireItem { id: id(SPOILED), ..bad });
    account.server.vault(&account.on_server, |vault| vault.blobs.retain(|file, _| device.file_text(file).is_none()));
    account.change_there(&id(UNKNOWN_FILES), |note| note.pinned = true);
    account.put_search(search_body(&id(30), "New there", LONG_AGO, &[&token("q")]));
    for (index, name) in [(2, None), (3, Some("Both, there"))] {
        let Some(Body::Search(mut search)) = account.body("search", &searches[index]) else { panic!() };
        search.hash_chain.insert(0, token(&format!("s{index}")));
        search.content_hash = search.hash_chain[0].clone();
        search.modified_at += chrono::Duration::days(1);
        search.deleted = name.is_none();
        search.name = name.unwrap_or_default().to_string();
        account.put_search(search);
    }

    // And here
    device.write(&id(FRESH), "Note 1");
    device.attach(&id(FRESH), "file from here");
    keep_version(&device, &id(FRESH));
    device.retype(&id(CHANGED), "Changed");
    keep_version(&device, &id(CHANGED));
    device.purge(&id(DELETED_HERE));
    device.retype(&id(BOTH_CHANGED), "Mine");
    device.bin(&id(BINNED));
    device.retype(&id(EDITED_AND_DELETED), "Edited");
    device.retype(&id(FILE_LOST), "With a file");
    keep_version(&device, &id(TAKEN_NUMBER));
    let taken = device.history(&id(TAKEN_NUMBER))[0].version_key.clone();
    account.put_version(version_body(&taken, &id(TAKEN_NUMBER), "Another state", &token("v")));
    device.retype(&id(UNKNOWN_FILES), "Files unknown");
    device.conn().execute("UPDATE notes SET attachments_complete = 0 WHERE id = ?1", [id(UNKNOWN_FILES)]).unwrap();
    device.save_search("Fresh");
    device.searches().delete(&searches[1], &device.key).unwrap();
    account.server.seen();
    let kept = (device.keep(), account.server.vault(&account.on_server, |vault| vault.clone()));
    Busy { account, device, kept }
}

/// What a device has, in words
pub fn state_of(device: &Device) -> Vec<String> {
    let ids: Vec<String> = device.conn().prepare("SELECT id FROM notes ORDER BY id").unwrap()
        .query_map([], |row| row.get(0)).unwrap().map(Result::unwrap).collect();
    let mut said: Vec<String> = ids.iter().map(|id| {
        let note = device.note(id);
        let mut history: Vec<(String, bool)> = device.history(id).into_iter().map(|version| {
            let is_device_only = version.is_device_only();
            (version.content, is_device_only)
        }).collect();
        history.sort();
        let files: Vec<Option<String>> = note.attachments.iter().map(|file| device.file_text(&file.id)).collect();
        format!(
            "{id}: {:?} pinned {} binned {} gone {} unsent {} conflict {:?} history {history:?} files {files:?}",
            note.content, note.pinned, note.deleted, note.deleted_elsewhere, device.is_unsent(id), device.conflict_text(id),
        )
    }).collect();
    said.extend(device.search_names().into_iter().map(|name| format!("search {name}")));
    said.extend(device.sealed().deletions().unwrap().into_iter().map(|deletion| {
        format!("deleted {} sent {}", if deletion.kind == crate::repository::sealed::ItemKind::Note { deletion.id } else { "a search".to_string() }, deletion.sent)
    }));
    said.extend(device.sealed().unverified().unwrap().into_iter().map(|item| format!("bad {} {}", item.kind.as_str(), item.id)));
    said.extend(device.sealed().held_back().unwrap().into_iter().map(|item| format!("held back {}", item.id)));
    said.push(format!("unsent versions {}, searches {}", device.count("note_versions WHERE pushed = 0 AND version_key NOT LIKE '%:local:%'"), device.count("saved_searches WHERE needs_sync = 1")));
    said.push(format!("files {}, unsent {}", device.count("attachments"), device.count("attachments WHERE pushed <> 1")));
    said
}

/// The same of a server
pub fn state_there(account: &Account) -> Vec<String> {
    let mut said: Vec<String> = account.server.vault(&account.on_server, |vault| vault.all()).iter()
        .map(|item| match account.open(item) {
            Some(Body::Note(note)) => format!("{}: {:?} pinned {} binned {} files {}", note.id, note.content, note.pinned, note.deleted, note.attachments.len()),
            Some(Body::Version(version)) => format!("version of {}: {:?}", version.note_id, version.content),
            Some(Body::Search(search)) => format!("search {:?} deleted {}", search.name, search.deleted),
            Some(Body::Deletion(_)) if item.kind == "note" => format!("{}: gone", item.id),
            Some(Body::Deletion(_)) => format!("a {} is gone", item.kind),
            None => format!("bad {} {}", item.kind, item.id),
        })
        .collect();
    said.push(format!("files {}", account.blobs()));
    said.sort();
    said
}

/// Whether both sides agree, but for what waits for the user, and what doesn't open
pub fn assert_in_step(account: &Account, device: &Device, about: &str) {
    let waiting = |id: &str| device.conflict(id).is_some();
    let rows: Vec<String> = device.conn().prepare("SELECT id FROM notes").unwrap()
        .query_map([], |row| row.get(0)).unwrap().map(Result::unwrap).collect();
    for id in &rows {
        let note = device.note(id);
        let there = account.note(id);
        if waiting(id) {
            let theirs = there.map_or("(deleted)".to_string(), |note| note.content);
            assert_eq!(device.conflict_text(id), Some(theirs), "{about}: the other side of {id}");
            continue;
        }
        assert!(!device.is_unsent(id), "{about}: {id} is unsent");
        if note.deleted_elsewhere {
            assert!(account.is_gone("note", id), "{about}: {id} isn't gone there");
            continue;
        }
        let there = there.unwrap_or_else(|| panic!("{about}: {id} isn't there"));
        assert_eq!((&there.content, there.pinned, there.deleted), (&note.content, note.pinned, note.deleted), "{about}: {id}");
        assert_eq!(Some(there.content_hash), note.content_hash, "{about}: {id}");
        for file in &note.attachments {
            assert!(device.files().is_pushed(&file.id).unwrap(), "{about}: the file {} of {id}", file.filename);
            assert!(account.server.vault(&account.on_server, |vault| vault.blobs.contains_key(&file.id)), "{about}: the file of {id} there");
        }
    }
    for item in account.server.vault(&account.on_server, |vault| vault.all()) {
        if item.kind == "note" && !item.gone && account.open(&item).is_some() {
            assert!(rows.contains(&item.id), "{about}: {} is there only", item.id);
        }
    }
    let names_there: BTreeSet<String> = account.server.vault(&account.on_server, |vault| vault.all()).iter()
        .filter_map(|item| match account.open(item) {
            Some(Body::Search(search)) if !search.deleted => Some(search.name),
            _ => None,
        }).collect();
    assert_eq!(device.search_names(), names_there, "{about}");
    assert_eq!(device.count("note_deletions WHERE synced = 0"), 0, "{about}: a deletion is unsent");
}

/// The texts here that no server has, by note
pub fn unsent_texts(device: &Device) -> BTreeMap<String, String> {
    device.notes().list(true, &device.key).unwrap().into_iter()
        .filter(|note| device.is_unsent(&note.id))
        .map(|note| (note.id, note.content))
        .collect()
}
