//! A device of a sealed account in a test: a vault on disk, changed through what the keys and the
//! commands call, and a sync with a connection of its own, as the program has it.

use std::cell::{Cell, RefCell};
use std::collections::BTreeSet;
use std::rc::Rc;

use base64::{engine::general_purpose::STANDARD, Engine as _};
use chrono::{DateTime, Duration, Utc};
use rusqlite::{types::Value, Connection};

use super::server::{FakeServer, Seen, TestAccount, WireItem};
use crate::change_tests::vault::{Choice, Vault};
use crate::crypto::sealed::{generate_sync_key, SyncKeys};
use crate::crypto::{CryptoService, EncryptedData};
use crate::db::Database;
use crate::models::sync::ConflictData;
use crate::models::Note;
use crate::repository::attachment::AttachmentRepository;
use crate::repository::sealed::{ItemKind, SealedSyncRepository};
use crate::repository::sync::SyncRepository;
use crate::repository::{NoteRepository, NoteVersion, NoteVersionRepository, SavedSearchRepository};
use crate::sealed_body::{AttachmentBody, Body, DeletionBody, NoteBody, SearchBody, VersionBody};
use crate::sealed_items::{SealedItem, SealedItems};
use crate::sealed_sync::run::{Point, SealedOutcome, Start, StopReason, AT_POINT};
use crate::sealed_sync::sync_sealed;
use crate::sealed_vault::{AccountKey, Envelope, OpenedWith};
use crate::ui::operations::sync::{servers_side, SyncLink};
use crate::ui::operations::notes;
use crate::test_support::database_password;

pub const LONG_AGO: &str = "2020-01-01T00:00:00Z";

pub fn id(number: u32) -> String {
    format!("20000000-0000-4000-8000-{number:012}")
}

pub fn long_ago() -> DateTime<Utc> {
    LONG_AGO.parse().unwrap()
}

/// An account on a server, and its key
pub struct Account {
    pub server: FakeServer,
    pub on_server: TestAccount,
    sync_key: [u8; 32],
    pub keys: SyncKeys,
}

impl Account {
    pub fn new() -> Self {
        Self::on(&FakeServer::new())
    }

    pub fn on(server: &FakeServer) -> Self {
        Self::in_generation(server, 1)
    }

    /// One whose vault was moved before, if this isn't the first
    pub fn in_generation(server: &FakeServer, generation: u64) -> Self {
        let sync_key = *generate_sync_key();
        let keys = SyncKeys::derive(&sync_key);
        Self { server: server.clone(), on_server: server.account_of(generation, keys.key_id()), sync_key, keys }
    }

    /// One that a server has already, whose vault has this key
    pub fn existing(server: &FakeServer, on_server: TestAccount, sync_key: [u8; 32]) -> Self {
        Self { server: server.clone(), on_server, sync_key, keys: SyncKeys::derive(&sync_key) }
    }

    pub fn sync_key(&self) -> [u8; 32] {
        self.sync_key
    }

    /// Another device of it, with nothing on it
    pub fn device(&self) -> Device {
        self.device_as(self.server.another(&self.on_server))
    }

    pub fn device_as(&self, account: TestAccount) -> Device {
        let device = Device::apart(account);
        device.join(self);
        device
    }

    // ------------------------------------------------------------ Behind the devices' backs

    fn put(&self, body: Body, kind: ItemKind, id: &str) -> WireItem {
        // The server's copy is made as any client makes one
        let items = SealedItems::new(&[0; 32], &self.keys);
        let item = items.seal_body(kind, id, body).unwrap().item;
        let item = wire(&item);
        self.plant(item.clone());
        item
    }

    pub fn plant(&self, item: WireItem) {
        self.server.vault(&self.on_server, |vault| vault.plant(item));
    }

    pub fn put_note(&self, body: NoteBody) -> WireItem {
        let id = body.id.clone();
        self.put(Body::Note(body), ItemKind::Note, &id)
    }

    pub fn put_version(&self, body: VersionBody) -> WireItem {
        let id = body.version_key.clone();
        self.put(Body::Version(body), ItemKind::Version, &id)
    }

    pub fn put_search(&self, body: SearchBody) -> WireItem {
        let id = body.id.clone();
        self.put(Body::Search(body), ItemKind::Search, &id)
    }

    pub fn put_deletion(&self, kind: ItemKind, id: &str, chain: &[&str]) -> WireItem {
        let chain: Vec<String> = chain.iter().map(|token| token.to_string()).collect();
        let body = DeletionBody { deleted_at: long_ago(), content_hash: chain[0].clone(), hash_chain: chain, extra: Default::default() };
        self.put(Body::Deletion(body), kind, id)
    }

    pub fn put_body_of_deletion(&self, id: &str, body: DeletionBody) -> WireItem {
        self.put(Body::Deletion(body), ItemKind::Note, id)
    }

    /// Have another device change what the server has of a note.
    pub fn change_there(&self, id: &str, change: impl FnOnce(&mut NoteBody)) -> NoteBody {
        let Some(Body::Note(mut body)) = self.body("note", id) else { panic!("no such note there") };
        body.parent_hash = Some(body.content_hash.clone());
        body.content_hash = crate::crypto::sealed::new_token();
        body.hash_chain.insert(0, body.content_hash.clone());
        change(&mut body);
        self.put_note(body.clone());
        body
    }

    /// Have another device delete it for good.
    pub fn delete_there(&self, id: &str) -> String {
        let Some(Body::Note(body)) = self.body("note", id) else { panic!("no such note there") };
        let token = crate::crypto::sealed::new_token();
        let chain: Vec<&str> = std::iter::once(token.as_str()).chain(body.hash_chain.iter().map(String::as_str)).collect();
        self.put_deletion(ItemKind::Note, id, &chain);
        token
    }

    /// Put a file there, and give what a note says of it.
    pub fn put_file(&self, name: &str) -> AttachmentBody {
        let id = uuid::Uuid::new_v4().to_string();
        let sealed = self.keys.seal_blob(&id, name.as_bytes()).unwrap();
        self.server.vault(&self.on_server, |vault| vault.blobs.insert(id.clone(), sealed));
        file_body(&id, name)
    }

    pub fn head(&self, kind: &str, id: &str) -> Option<WireItem> {
        self.server.vault(&self.on_server, |vault| vault.held(kind, id).cloned())
    }

    /// What the server has of an item, opened
    pub fn body(&self, kind: &str, id: &str) -> Option<Body> {
        self.open(&self.head(kind, id)?)
    }

    pub fn open(&self, item: &WireItem) -> Option<Body> {
        SealedItems::new(&[0; 32], &self.keys).open(&unwired(item)).ok().flatten()
    }

    pub fn note(&self, id: &str) -> Option<NoteBody> {
        match self.body("note", id)? {
            Body::Note(note) => Some(note),
            _ => None,
        }
    }

    pub fn is_gone(&self, kind: &str, id: &str) -> bool {
        self.head(kind, id).is_some_and(|item| item.gone)
    }

    /// The texts of the versions that the server has
    pub fn version_texts(&self) -> BTreeSet<String> {
        self.server.vault(&self.on_server, |vault| vault.all()).iter()
            .filter_map(|item| match self.open(item) {
                Some(Body::Version(version)) => Some(version.content),
                _ => None,
            })
            .collect()
    }

    pub fn blobs(&self) -> usize {
        self.server.vault(&self.on_server, |vault| vault.blobs.len())
    }

    /// The items of each push since this was last asked
    pub fn pushes(&self) -> Vec<Vec<WireItem>> {
        self.server.seen().iter().filter(|seen| seen.is("POST sync/push")).map(Seen::items).collect()
    }
}

pub fn wire(item: &SealedItem) -> WireItem {
    WireItem {
        kind: item.kind.clone(), id: item.id.clone(), note_id: item.note_id.clone(), rev: item.rev.clone(), ancestors: item.ancestors.clone(),
        blobs: item.blobs.clone(), gone: item.gone, data: STANDARD.encode(&item.data),
    }
}

fn unwired(item: &WireItem) -> SealedItem {
    SealedItem {
        kind: item.kind.clone(), id: item.id.clone(), note_id: item.note_id.clone(), rev: item.rev.clone(), ancestors: item.ancestors.clone(),
        blobs: item.blobs.clone(), gone: item.gone, data: STANDARD.decode(&item.data).unwrap(),
    }
}

pub fn file_body(id: &str, name: &str) -> AttachmentBody {
    AttachmentBody {
        id: id.to_string(), filename: name.to_string(), mime_type: "text/plain".to_string(), size: name.len() as i64,
        extra: Default::default(),
    }
}

/// A note as another device sends it, with this chain
pub fn note_body(id: &str, content: &str, chain: &[&str]) -> NoteBody {
    let chain: Vec<String> = chain.iter().map(|token| token.to_string()).collect();
    NoteBody {
        id: id.to_string(), content: content.to_string(), created_at: long_ago(), modified_at: long_ago(), tags: vec![], attachments: vec![],
        pinned: false, archived: false, archived_at: None, locked: false, locked_at: None, deleted: false, deleted_at: None,
        syntax_language: None, word_wrap: None, color: None, version: 1, content_hash: chain[0].clone(), parent_hash: chain.get(1).cloned(),
        hash_chain: chain, extra: Default::default(),
    }
}

pub fn version_body(id: &str, note_id: &str, content: &str, token: &str) -> VersionBody {
    VersionBody {
        version_key: id.to_string(), note_id: note_id.to_string(), version: 1, content: content.to_string(), created_at: long_ago(),
        synced_at: long_ago(), tags: vec![], attachments: vec![], syntax_language: None, word_wrap: None, color: None,
        reason: "sync".to_string(), content_hash: token.to_string(), parent_hash: None, extra: Default::default(),
    }
}

pub fn search_body(id: &str, name: &str, modified_at: &str, chain: &[&str]) -> SearchBody {
    let chain: Vec<String> = chain.iter().map(|token| token.to_string()).collect();
    SearchBody {
        id: id.to_string(), name: name.to_string(), query: "#work".to_string(), order: 1, created_at: long_ago(),
        modified_at: modified_at.parse().unwrap(), content_hash: chain[0].clone(), hash_chain: chain,
        deleted: false, deleted_at: None, version: 1, extra: Default::default(),
    }
}

// ---------------------------------------------------------------- A device

/// All that a device has stored
#[derive(PartialEq)]
pub struct Kept(Vec<(String, Vec<Vec<Value>>)>);

impl Kept {
    pub fn is_same_but_for(&self, other: &Self, tables: &[&str]) -> bool {
        let others = |kept: &Self| kept.0.iter().filter(|(table, _)| !tables.contains(&table.as_str())).cloned().collect::<Vec<_>>();
        others(self) == others(other)
    }
}

pub struct Device {
    pub vault: Rc<RefCell<Vault>>,
    /// The sync's own connection
    db: Database,
    pub key: [u8; 32],
    pub account: TestAccount,
    pub link: SyncLink,
    pub clock: Rc<Cell<DateTime<Utc>>>,
}

impl Device {
    /// One that hasn't joined its account
    pub fn apart(account: TestAccount) -> Self {
        let vault = Vault::empty();
        let db = Database::open_another(&vault.path(), database_password()).unwrap();
        db.connection().pragma_update(None, "synchronous", "OFF").unwrap();
        Self {
            key: vault.key, vault: Rc::new(RefCell::new(vault)), db, account, link: SyncLink::default(), clock: Rc::new(Cell::new(Utc::now())),
        }
    }

    /// One whose notes are encrypted with the key that all devices of an account had until it was moved
    pub fn with_key(account: TestAccount, key: [u8; 32]) -> Self {
        let mut device = Self::apart(account);
        {
            let mut vault = device.vault.borrow_mut();
            (vault.key, vault.app.key) = (key, Some(key));
        }
        device.key = key;
        device
    }

    pub fn join(&self, account: &Account) {
        // As with the password that unlocks this vault
        let opened = OpenedWith::Own(Envelope::now(self.conn()).unwrap());
        let key = AccountKey::of(account.sync_key().into(), self.account.generation, None, opened);
        crate::sealed_sync::join_account(self.conn(), &key, &self.key).unwrap();
    }

    pub fn conn(&self) -> &Connection {
        self.db.connection()
    }

    pub fn sealed(&self) -> SealedSyncRepository<'_> {
        SealedSyncRepository::new(self.conn())
    }

    pub fn notes(&self) -> NoteRepository<'_> {
        NoteRepository::new(self.conn())
    }

    pub fn versions(&self) -> NoteVersionRepository<'_> {
        NoteVersionRepository::new(self.conn())
    }

    pub fn searches(&self) -> SavedSearchRepository<'_> {
        SavedSearchRepository::new(self.conn())
    }

    pub fn files(&self) -> AttachmentRepository<'_> {
        AttachmentRepository::new(self.conn())
    }

    // ------------------------------------------------------------ Starting anew

    /// Remember what is stored, for a test that starts from it many times: a new app takes
    /// longer than most syncs.
    pub fn keep(&self) -> Kept {
        let tables: Vec<String> = self.conn().prepare("SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%'").unwrap()
            .query_map([], |row| row.get(0)).unwrap().map(Result::unwrap).collect();
        Kept(tables.into_iter().map(|table| {
            let mut stmt = self.conn().prepare(&format!("SELECT * FROM {table}")).unwrap();
            let columns = stmt.column_count();
            let rows = stmt.query_map([], |row| (0..columns).map(|index| row.get(index)).collect()).unwrap().map(Result::unwrap).collect();
            (table, rows)
        }).collect())
    }

    /// Have it all as it was, in a program just started.
    pub fn put_back(&mut self, kept: &Kept) {
        Self::at_no_points();
        let conn = self.conn();
        conn.pragma_update(None, "foreign_keys", false).unwrap();
        let tx = conn.unchecked_transaction().unwrap();
        for (table, rows) in &kept.0 {
            tx.execute(&format!("DELETE FROM {table}"), []).unwrap();
            let Some(first) = rows.first() else { continue };
            let places = vec!["?"; first.len()].join(", ");
            let mut stmt = tx.prepare(&format!("INSERT INTO {table} VALUES ({places})")).unwrap();
            for row in rows {
                stmt.execute(rusqlite::params_from_iter(row)).unwrap();
            }
        }
        tx.commit().unwrap();
        conn.pragma_update(None, "foreign_keys", true).unwrap();
        self.link = SyncLink::default();
        self.act(|vault| {
            vault.app.error = None;
            vault.app.selected_note_ids.clear();
            vault.app.is_multi_select_mode = false;
            notes::load_notes(&mut vault.app).unwrap();
        });
    }

    // ------------------------------------------------------------ Syncing

    pub fn wait(&self, wait: Duration) {
        self.clock.set(self.clock.get() + wait);
    }

    pub fn start<T>(&self, run: impl FnOnce(Start<'_>) -> T) -> T {
        let clock = self.clock.clone();
        run(Start {
            conn: self.conn(), key: &self.key, link: &self.link, log: &|_| {}, clock: &move || clock.get(),
            endpoint: &self.account.endpoint, api_key: &self.account.api_key, is_full: false,
        })
    }

    pub fn try_sync(&self) -> SealedOutcome {
        self.start(|start| sync_sealed(start, &mut |_, _| {}))
    }

    /// Sync, which has nothing to stop it.
    pub fn sync(&self) -> SealedOutcome {
        let outcome = self.try_sync();
        assert_eq!(outcome.stopped, None, "{:?}", outcome.error);
        outcome
    }

    pub fn stops_for(&self) -> Option<StopReason> {
        self.try_sync().stopped.map(|stop| stop.reason)
    }

    /// Do something at each point of the syncs of this thread, until this is called again.
    pub fn at_points(act: impl FnMut(Point) + 'static) {
        AT_POINT.with(|at| *at.borrow_mut() = Some(Box::new(act)));
    }

    pub fn at_no_points() {
        // What is done there can hold a device, which comes here again as it goes. So it goes after it was taken
        // out, and at the end of a thread there may be nothing left to take it out of
        let act = AT_POINT.try_with(|at| at.try_borrow_mut().ok().and_then(|mut at| at.take()));
        drop(act);
    }

    /// The same once, when what the server answered to a request like this is about to be stored
    pub fn once_answered(&self, server: &FakeServer, line: &'static str, act: impl FnOnce(&mut Vault) + 'static) {
        let is_answered = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let answered = is_answered.clone();
        server.after(move |seen, answer| {
            if seen.is(line) {
                answered.store(true, std::sync::atomic::Ordering::SeqCst);
            }
            answer
        });
        let (vault, mut act) = (self.vault.clone(), Some(act));
        Self::at_points(move |_| {
            if is_answered.load(std::sync::atomic::Ordering::SeqCst) {
                if let Some(act) = act.take() {
                    act(&mut vault.borrow_mut());
                }
            }
        });
    }

    // ------------------------------------------------------------ Changing

    pub fn write(&self, id: &str, text: &str) {
        self.notes().create(&Note { id: id.to_string(), ..Note::new(text.to_string()) }, &self.key).unwrap();
        self.reload();
    }

    fn reload(&self) {
        notes::load_notes(&mut self.vault.borrow_mut().app).unwrap();
    }

    pub fn act<T>(&self, act: impl FnOnce(&mut Vault) -> T) -> T {
        self.reload();
        act(&mut self.vault.borrow_mut())
    }

    pub fn edit(&self, id: &str, text: &str) {
        self.act(|vault| save(vault, id, text));
    }

    /// Change the text and nothing else, not even the history
    pub fn retype(&self, id: &str, text: &str) {
        self.act(|vault| vault.change(id, |note| note.content = text.to_string()));
    }

    pub fn bin(&self, id: &str) {
        self.act(|vault| bin(vault, id));
    }

    pub fn restore(&self, id: &str) {
        self.act(|vault| vault.press(id, 'r'));
    }

    /// Bin a note and empty the bin.
    pub fn purge(&self, id: &str) {
        self.notes().delete(id, &self.key).unwrap();
        self.notes().empty_trash(&self.key).unwrap();
    }

    pub fn settle(&self, id: &str, choice: Choice) {
        self.act(|vault| vault.settle(id, choice));
    }

    pub fn attach(&self, id: &str, text: &str) -> String {
        self.act(|vault| attach(vault, id, text));
        self.note(id).attachments.last().unwrap().id.clone()
    }

    pub fn save_search(&self, name: &str) -> String {
        self.searches().create(name, "#work", &self.key).unwrap().id
    }

    // ------------------------------------------------------------ Looking

    pub fn find(&self, id: &str) -> Option<Note> {
        self.notes().get(id, &self.key).unwrap()
    }

    pub fn note(&self, id: &str) -> Note {
        self.find(id).unwrap()
    }

    pub fn text(&self, id: &str) -> String {
        self.note(id).content
    }

    pub fn token(&self, id: &str) -> String {
        self.note(id).content_hash.unwrap()
    }

    pub fn is_unsent(&self, id: &str) -> bool {
        self.notes().is_unsent(id).unwrap()
    }

    pub fn history(&self, id: &str) -> Vec<NoteVersion> {
        self.versions().get_versions_for_note(id, &self.key).unwrap()
    }

    pub fn history_texts(&self, id: &str) -> BTreeSet<String> {
        self.history(id).into_iter().map(|version| version.content).collect()
    }

    pub fn conflict(&self, id: &str) -> Option<ConflictData> {
        SyncRepository::new(self.conn()).get_note_sync(id).unwrap()?.conflict_data
    }

    pub fn conflict_text(&self, id: &str) -> Option<String> {
        let conflict = self.conflict(id)?;
        let side = servers_side(&CryptoService::new(), &self.key, &conflict).unwrap();
        Some(side.map_or("(deleted)".to_string(), |side| side.content))
    }

    pub fn decrypt(&self, stored: &str) -> String {
        let encrypted: EncryptedData = serde_json::from_str(stored).unwrap();
        CryptoService::new().decrypt_text(&encrypted, &self.key).unwrap()
    }

    pub fn search_names(&self) -> BTreeSet<String> {
        self.searches().list(&self.key).unwrap().into_iter().map(|search| search.name).collect()
    }

    pub fn file_text(&self, id: &str) -> Option<String> {
        self.files().get(id, &self.key).unwrap().map(|(_, _, _, data)| String::from_utf8(data.to_vec()).unwrap())
    }

    pub fn count(&self, what: &str) -> i64 {
        self.conn().query_row(&format!("SELECT COUNT(*) FROM {what}"), [], |row| row.get(0)).unwrap()
    }

    pub fn is_deleted_for_good(&self, id: &str) -> bool {
        self.find(id).is_none() && self.sealed().deletion(ItemKind::Note, id).unwrap().is_some()
    }

    /// Every text that is anywhere in the vault: in a note, its history, or the other side of its
    /// conflict
    pub fn all_texts(&self) -> BTreeSet<String> {
        let ids: Vec<String> = self.conn().prepare("SELECT id FROM notes").unwrap()
            .query_map([], |row| row.get(0)).unwrap().map(Result::unwrap).collect();
        ids.iter().flat_map(|id| {
            let mut texts = self.history_texts(id);
            texts.insert(self.text(id));
            texts.extend(self.conflict_text(id));
            texts
        }).collect()
    }
}

impl Drop for Device {
    fn drop(&mut self) {
        Self::at_no_points();
    }
}

// What a person does, also while a sync has the device

pub fn save(vault: &mut Vault, id: &str, text: &str) {
    let tags = vault.note(id).tags;
    vault.save(id, text, &tags.iter().map(String::as_str).collect::<Vec<_>>());
}

pub fn bin(vault: &mut Vault, id: &str) {
    vault.select(id);
    notes::delete_note(&mut vault.app, id).unwrap();
}

pub fn attach(vault: &mut Vault, id: &str, text: &str) {
    let path = vault.file(&format!("{text}.txt"), text.as_bytes());
    vault.select(id);
    crate::ui::operations::attachments::add_attachment_to_current_note(&mut vault.app, &path).unwrap();
}
