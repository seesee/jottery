//! A device that has synced an account in the old format until now, and that account, sealed since.

use serde_json::{json, Value};

use crate::change_tests::vault::token;
use crate::crypto::sealed::generate_sync_key;
use crate::repository::sync::SyncRepository;
use crate::sealed_body::Body;
use crate::sealed_sync::run::{SealedOutcome, Start};
use crate::sealed_sync::{join_with, Joiner, JoinResult};
use crate::sealed_sync_tests::device::{id, note_body, Account, Device, LONG_AGO};
use crate::sealed_sync_tests::entries::connect;
use crate::sealed_sync_tests::server::{State, TestAccount};
use crate::sealed_vault::{AccountKey, Envelope, OpenedWith};

/// After every date of `LONG_AGO`
pub const LATER: &str = "2021-01-01T00:00:00Z";

pub struct Old {
    pub account: Account,
    pub device: Device,
}

pub fn old() -> Old {
    let account = Account::new();
    let device = old_device(&account);
    Old { account, device }
}

/// Another device of an account, which is connected to it and has synced it, and hasn't joined
pub fn old_device(account: &Account) -> Device {
    old_device_as(account.server.another(&account.on_server))
}

pub fn old_device_as(on_server: TestAccount) -> Device {
    let device = Device::apart(on_server);
    connect(&device);
    // Nobody waits for the app to sync by itself
    device.vault.borrow_mut().app.settings.sync_enabled = false;
    SyncRepository::new(device.conn()).record_sealed_pull(chrono::Utc::now()).unwrap();
    device
}

pub fn joiner<T>(device: &Device, run: impl FnOnce(&Joiner<'_>) -> T) -> T {
    device.start(|Start { conn, key, link, log, clock, .. }| run(&Joiner { conn, key, link, log, clock }))
}

/// The account's key, as with the password that unlocks this vault
pub fn key_of(account: &Account, device: &Device) -> AccountKey {
    let generation = account.server.vault(&account.on_server, |vault| vault.generation);
    AccountKey::of(account.sync_key().into(), generation, None, OpenedWith::Own(Envelope::now(device.conn()).unwrap()))
}

pub fn try_to_join(account: &Account, device: &Device) -> JoinResult {
    joiner(device, |joiner| join_with(joiner, &key_of(account, device), &mut |_, _| {}))
}

pub fn join(account: &Account, device: &Device) -> SealedOutcome {
    match try_to_join(account, device) {
        JoinResult::Joined { sync, .. } => {
            assert_eq!(sync.stopped, None, "{:?}", sync.error);
            assert_joined(device);
            *sync
        }
        other => panic!("not joined: {other:?}"),
    }
}

/// And nothing is left of how it got there
pub fn assert_joined(device: &Device) {
    assert!(!device.sealed().is_joining().unwrap());
    assert_eq!(device.count("notes WHERE brought = 1") + device.count("saved_searches WHERE brought = 1"), 0);
}

fn set(device: &Device, table: &str, id: &str, columns: Value) {
    for (column, value) in columns.as_object().unwrap() {
        let value = match value {
            Value::Null => rusqlite::types::Value::Null,
            Value::Bool(value) => i64::from(*value).into(),
            Value::String(text) => text.clone().into(),
            other => other.to_string().into(),
        };
        let changed = device.conn().execute(&format!("UPDATE {table} SET {column} = ?1 WHERE id = ?2"), rusqlite::params![value, id]).unwrap();
        assert_eq!(changed, 1, "{table} {id}");
    }
}

/// What the row of a note says that is in step with the old server, at the first of these hashes
fn in_step(chain: &[&str]) -> Value {
    let chain: Vec<String> = chain.iter().map(|name| token(name)).collect();
    json!({
        "created_at": LONG_AGO, "modified_at": LONG_AGO, "synced_at": LONG_AGO, "needs_sync": false, "content_hash": chain.first(),
        "parent_hash": chain.get(1), "hash_chain": chain, "accepted_token": chain.first(),
    })
}

impl Old {
    /// A note that is in step with the old server, at the first of these hashes
    pub fn note(&self, number: u32, chain: &[&str]) {
        self.device.write(&id(number), &format!("text {number}"));
        self.mark(number, chain);
    }

    /// Have it be in step as it is now
    pub fn mark(&self, number: u32, chain: &[&str]) {
        self.set_note(number, in_step(chain));
    }

    /// The same for a great many, without reading the list after each
    pub fn mark_up_to(&self, last: u32, chain: &[&str]) {
        for number in 1..=last {
            set(&self.device, "notes", &id(number), in_step(chain));
        }
    }

    /// One with an unsent edit, which the old server had at `base`
    pub fn edited(&self, number: u32) {
        self.device.write(&id(number), &format!("text {number}"));
        self.edit(number);
    }

    pub fn edit(&self, number: u32) {
        self.mark(number, &["mine", "base"]);
        self.set_note(number, json!({ "needs_sync": true, "accepted_token": null }));
    }

    /// One that was deleted for good, which the old server never heard of
    pub fn deleted(&self, number: u32, deleted_at: &str) {
        self.device.conn().execute("INSERT INTO note_deletions (id, deleted_at, synced) VALUES (?1, ?2, 0)", [id(number), deleted_at.to_string()]).unwrap();
    }

    pub fn set_note(&self, number: u32, columns: Value) {
        set(&self.device, "notes", &id(number), columns);
        self.device.act(|vault| crate::ui::operations::notes::load_notes(&mut vault.app).unwrap());
    }

    /// A conflict as version 1 left it: the push was refused, and the server's side is beside the note
    pub fn in_conflict(&self, number: u32) {
        self.edited(number);
        let conflict = json!({
            "noteId": id(number), "serverContent": self.encrypted(&format!("refused {number}")), "serverTags": [],
            "serverModifiedAt": LONG_AGO, "serverVersion": 1, "serverAttachments": [], "serverPinned": false, "serverArchived": false,
            "serverArchivedAt": null, "serverLocked": false, "serverLockedAt": null, "serverSyntaxLanguage": null,
            "serverWordWrap": null, "serverColor": null, "detectedAt": LONG_AGO, "serverContentHash": token("refused"),
            "serverParentHash": token("base"), "serverHashChain": [token("refused"), token("base")],
        });
        self.set_conflict(number, &conflict);
    }

    pub fn set_conflict(&self, number: u32, conflict: &Value) {
        SyncRepository::new(self.device.conn()).set_conflict(&id(number), &serde_json::from_value(conflict.clone()).unwrap()).unwrap();
    }

    pub fn encrypted(&self, text: &str) -> String {
        serde_json::to_string(&crate::crypto::CryptoService::new().encrypt_text(text, &self.device.key).unwrap()).unwrap()
    }

    /// A saved search that is in step with the old server. Those never had hashes
    pub fn search(&self, name: &str) -> String {
        let id = self.device.save_search(name);
        self.set_search(&id, json!({ "created_at": LONG_AGO, "modified_at": LONG_AGO, "synced_at": LONG_AGO, "needs_sync": false }));
        id
    }

    pub fn set_search(&self, id: &str, columns: Value) {
        set(&self.device, "saved_searches", id, columns);
    }

    // ------------------------------------------------------------ The account

    /// A note as the account has it, with its chain, newest first
    pub fn there(&self, number: u32, content: &str, chain: &[&str]) {
        let chain: Vec<String> = chain.iter().map(|name| token(name)).collect();
        self.account.put_note(note_body(&id(number), content, &chain.iter().map(String::as_str).collect::<Vec<_>>()));
    }

    pub fn gone_there(&self, number: u32, chain: &[&str]) {
        let chain: Vec<String> = chain.iter().map(|name| token(name)).collect();
        let chain: Vec<&str> = chain.iter().map(String::as_str).collect();
        self.account.put_deletion(crate::repository::sealed::ItemKind::Note, &id(number), &chain);
    }

    pub fn search_there(&self, id: &str, name: &str, modified_at: &str, tokens: &[&str]) {
        self.account.put_search(super::super::device::search_body(id, name, modified_at, tokens));
    }

    /// The token that every device makes for an item without one
    pub fn legacy(&self, kind: &str, id: &str, date: &str) -> String {
        self.account.keys.legacy_token(kind, id, &crate::sealed_body::token_date(date)).unwrap()
    }

    /// Have another device give the account another key, in the next generation
    pub fn moved(account: &Account) -> Account {
        let sync_key = *generate_sync_key();
        let (items, blobs, generation) = account.server.vault(&account.on_server, |vault| (vault.all(), vault.blobs.clone(), vault.generation + 1));
        account.server.vault(&account.on_server, |vault| vault.empty(generation - 1));
        let moved = Account::existing(&account.server, account.on_server.clone(), sync_key);
        moved.server.vault(&moved.on_server, |vault| {
            (vault.state, vault.generation, vault.key_id) = (State::Ready, generation, moved.keys.key_id().to_string());
            vault.wrap("opaque");
            vault.blobs = blobs.iter()
                .map(|(id, sealed)| (id.clone(), moved.keys.seal_blob(id, &account.keys.open_blob(id, sealed).unwrap()).unwrap()))
                .collect();
        });
        for item in &items {
            match account.open(item).unwrap() {
                Body::Note(body) => moved.put_note(body),
                Body::Version(body) => moved.put_version(body),
                Body::Search(body) => moved.put_search(body),
                Body::Deletion(body) => {
                    let kind = crate::repository::sealed::ItemKind::of(&item.kind).unwrap();
                    moved.put_deletion(kind, &item.id, &body.hash_chain.iter().map(String::as_str).collect::<Vec<_>>())
                }
            };
        }
        moved
    }

    /// What both sides have in the end, by what they say
    pub fn ending(&self) -> Vec<String> {
        let (device, account) = (&self.device, &self.account);
        let number = |id: &str| id.trim_start_matches("20000000-0000-4000-8000-").trim_start_matches('0').to_string();
        let ids: Vec<String> = device.conn().prepare("SELECT id FROM notes ORDER BY id").unwrap()
            .query_map([], |row| row.get(0)).unwrap().map(Result::unwrap).collect();
        let mut said: Vec<String> = ids.iter().map(|id| {
            let note = device.note(id);
            let mark = |is_so: bool, what: &str| if is_so { format!(", {what}") } else { String::new() };
            format!(
                "here {}: {}{}{}{}{}{}", number(id), note.content, mark(note.pinned, "pinned"), mark(note.deleted, "in the bin"),
                mark(device.is_unsent(id), "unsent"), device.conflict_text(id).map(|text| format!(", or {text}")).unwrap_or_default(),
                match device.history_texts(id) { texts if texts.is_empty() => String::new(), texts => format!(", once {texts:?}") },
            )
        }).collect();
        said.extend(device.search_names().into_iter().map(|name| format!("here search {name}")));
        let mut there: Vec<String> = account.server.vault(&account.on_server, |vault| vault.all()).iter().map(|item| match account.open(item) {
            Some(Body::Note(note)) => format!("there {}: {}{}", number(&item.id), note.content, if note.deleted { ", in the bin" } else { "" }),
            Some(Body::Version(version)) => format!("there of {}: once {}", number(&version.note_id), version.content),
            Some(Body::Search(search)) => format!("there search {}{}", search.name, if search.deleted { ", deleted" } else { "" }),
            Some(Body::Deletion(_)) if item.kind == "note" => format!("there {}: gone", number(&item.id)),
            Some(Body::Deletion(_)) => "there a search: gone".to_string(),
            None => format!("there {}: unreadable", number(&item.id)),
        }).collect();
        there.sort();
        said.extend(there);
        said
    }
}
