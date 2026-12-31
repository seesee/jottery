//! A vault with a note in every state that matters to sync, and every way to change one.
//! The changes go through what the keys, the commands and the import call.

use std::collections::{BTreeMap, HashMap};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use chrono::{DateTime, Utc};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use regex::Regex;
use rusqlite::types::Value as Cell;
use rusqlite::Connection;
use serde_json::{json, Value};

use crate::crypto::{CryptoService, EncryptedData};
use crate::db::Database;
use crate::export::{import_notes, ImportStrategy};
use crate::models::sync::{AttachmentRef, ConflictData, InboxItem};
use crate::models::{Attachment, Note};
use crate::crypto::sealed::{generate_sync_key, SyncKeys};
use crate::repository::attachment::AttachmentRepository;
use crate::repository::sealed::SealedSyncRepository;
use crate::repository::sync::SyncRepository;
use crate::repository::{History, NoteRepository, NoteVersion, NoteVersionRepository, VersionReason};
use crate::ui::app::App;
use crate::ui::input::note_list::handle_note_list_key;
use crate::ui::operations::{attachments, bulk, inbox, notes, saved_searches, sync};
use crate::ui::state::{AppState, ViewMode};

pub const PLAIN: &str = "10000000-0000-4000-8000-000000000001";
pub const EDITED: &str = "10000000-0000-4000-8000-000000000002";
pub const UNHASHED: &str = "10000000-0000-4000-8000-000000000003";
pub const LONG: &str = "10000000-0000-4000-8000-000000000004";
pub const LOCKED: &str = "10000000-0000-4000-8000-000000000005";
pub const ARCHIVED: &str = "10000000-0000-4000-8000-000000000006";
pub const BINNED: &str = "10000000-0000-4000-8000-000000000007";
pub const GONE: &str = "10000000-0000-4000-8000-000000000008";
pub const NEVER_SENT: &str = "10000000-0000-4000-8000-000000000009";
pub const CONFLICT: &str = "10000000-0000-4000-8000-00000000000a";
pub const BARE_CONFLICT: &str = "10000000-0000-4000-8000-00000000000b";
pub const CONFLICT_GONE: &str = "10000000-0000-4000-8000-00000000000c";
pub const BINNED_CONFLICT: &str = "10000000-0000-4000-8000-00000000000d";
/// In a file only
pub const IMPORTED: &str = "10000000-0000-4000-8000-00000000000e";

pub const PICTURE: &str = "20000000-0000-4000-8000-000000000001";
pub const SERVERS_PICTURE: &str = "20000000-0000-4000-8000-000000000002";
pub const EARLIER_PICTURE: &str = "20000000-0000-4000-8000-000000000003";

pub const SEARCH: &str = "30000000-0000-4000-8000-000000000001";
pub const UNSENT_SEARCH: &str = "30000000-0000-4000-8000-000000000002";

const NAMES: [(&str, &str); 19] = [
    (PLAIN, "plain"), (EDITED, "edited"), (UNHASHED, "unhashed"), (LONG, "long"), (LOCKED, "locked"),
    (ARCHIVED, "archived"), (BINNED, "binned"), (GONE, "gone"), (NEVER_SENT, "never-sent"),
    (CONFLICT, "conflict"), (BARE_CONFLICT, "bare-conflict"), (CONFLICT_GONE, "conflict-gone"),
    (BINNED_CONFLICT, "binned-conflict"), (IMPORTED, "imported"), (PICTURE, "picture"),
    (SERVERS_PICTURE, "servers-picture"), (EARLIER_PICTURE, "earlier-picture"), (SEARCH, "search"),
    (UNSENT_SEARCH, "unsent-search"),
];

pub const GENERATION: u64 = 4;

pub fn name_of(id: &str) -> &'static str {
    NAMES.iter().find(|(known, _)| *known == id).map_or("another", |(_, name)| name)
}

pub fn date(text: &str) -> DateTime<Utc> {
    text.parse().unwrap()
}

/// Written as a token would be, so that a sealed body could hold it
pub fn token(name: &str) -> String {
    format!("{name:->22}")
}

fn tokens(names: &[&str]) -> Option<Vec<String>> {
    Some(names.iter().map(|name| token(name)).collect())
}

/// Of the database of `Vault::empty`
pub const PASSWORD: &str = "the database's password";

pub struct Vault {
    pub app: App,
    pub key: [u8; 32],
    dir: tempfile::TempDir,
}

/// Every column of every row that sync knows of, by table, row and column.
pub type Rows = BTreeMap<(String, String, String), String>;

impl Vault {
    pub fn new() -> Self {
        let mut vault = Self::holding(|_| Database::in_memory(&uuid::Uuid::new_v4().to_string()).unwrap());
        vault.fill();
        notes::load_notes(&mut vault.app).unwrap();
        vault
    }

    /// A vault with nothing in it, on disk, so that a sync can have a connection of its own.
    pub fn empty() -> Self {
        // Many tests want one, and going through every migration takes longer than most of them
        static MADE: OnceLock<Vec<u8>> = OnceLock::new();
        let made = MADE.get_or_init(|| {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("vault.db");
            drop(Database::open(&path, PASSWORD).unwrap());
            std::fs::read(path).unwrap()
        });
        Self::holding(|path| {
            std::fs::write(path, made).unwrap();
            let db = Database::open_another(path, PASSWORD).unwrap();
            db.connection().pragma_update(None, "synchronous", "OFF").unwrap();
            db
        })
    }

    fn holding(open: impl FnOnce(&Path) -> Database) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("vault.db");
        let mut app = App::new(path.clone(), None).unwrap();
        let key = CryptoService::new().generate_master_key();
        app.db = Some(open(&path));
        app.key = Some(key);
        app.state = AppState::NoteList;
        Self { app, key, dir }
    }

    pub fn path(&self) -> PathBuf {
        self.dir.path().join("vault.db")
    }

    /// The same vault once it has joined an account, whose key it holds from then on.
    pub fn joined() -> (Self, SyncKeys) {
        let vault = Self::new();
        let keys = vault.join(GENERATION);
        (vault, keys)
    }

    /// Join an account with a key of its own.
    pub fn join(&self, generation: u64) -> SyncKeys {
        let sync_key = generate_sync_key();
        let keys = SyncKeys::derive(&sync_key);
        SealedSyncRepository::new(self.conn()).join(&sync_key, generation, keys.key_id(), &self.key).unwrap();
        keys
    }

    pub fn conn(&self) -> &Connection {
        self.app.db.as_ref().unwrap().connection()
    }

    pub fn notes(&self) -> NoteRepository<'_> {
        NoteRepository::new(self.conn())
    }

    pub fn versions(&self) -> NoteVersionRepository<'_> {
        NoteVersionRepository::new(self.conn())
    }

    pub fn note(&self, id: &str) -> Note {
        self.notes().get(id, &self.key).unwrap().unwrap()
    }

    pub fn encrypted(&self, text: &str) -> String {
        serde_json::to_string(&CryptoService::new().encrypt_text(text, &self.key).unwrap()).unwrap()
    }

    pub fn attachment(id: &str, filename: &str) -> Attachment {
        Attachment {
            id: id.to_string(), filename: filename.to_string(), mime_type: "image/png".to_string(), size: 3,
            data: id.to_string(), thumbnail_data: None,
        }
    }

    fn fill(&mut self) {
        let base = |id: &str, text: &str, hash: &str| Note {
            id: id.to_string(),
            created_at: date("2020-01-01T00:00:00Z"),
            modified_at: date("2020-01-02T00:00:00.5Z"),
            synced_at: Some(date("2020-01-03T00:00:00Z")),
            tags: vec!["Work".to_string()],
            version: 3,
            content_hash: Some(token(hash)),
            parent_hash: Some(token(&format!("{hash}-old"))),
            hash_chain: tokens(&[hash, &format!("{hash}-old")]),
            accepted_token: Some(token(hash)),
            needs_sync: false,
            show_preview: Some(true),
            color: Some("red".to_string()),
            ..Note::new(text.to_string())
        };
        let unsent = |note: Note| Note { needs_sync: true, accepted_token: note.parent_hash.clone(), ..note };
        let in_bin = |note: Note| Note { deleted: true, deleted_at: Some(date("2020-02-01T00:00:00Z")), ..note };

        let long: Vec<String> = (0..50).map(|n| token(&format!("long-{n}"))).collect();
        let notes = [
            Note {
                attachments: vec![Self::attachment(PICTURE, "p.png")],
                ..base(PLAIN, &format!("# Plain\n![p](attachment:{PICTURE})"), "plain")
            },
            unsent(base(EDITED, "Edited", "edited")),
            Note { content_hash: None, parent_hash: None, hash_chain: None, accepted_token: None, ..base(UNHASHED, "Unhashed", "") },
            Note { accepted_token: long.last().cloned(), hash_chain: Some(long), ..unsent(base(LONG, "Long", "long-0")) },
            Note { locked: true, locked_at: Some(date("2020-01-02T00:00:00Z")), ..base(LOCKED, "Locked", "locked") },
            Note { archived: true, archived_at: Some(date("2020-01-02T00:00:00Z")), ..base(ARCHIVED, "Archived", "archived") },
            in_bin(base(BINNED, "Binned", "binned")),
            Note { deleted_elsewhere: true, ..in_bin(base(GONE, "Gone elsewhere", "gone")) },
            Note {
                synced_at: None, accepted_token: None, parent_hash: None, hash_chain: tokens(&["never"]),
                ..unsent(base(NEVER_SENT, "Never sent", "never"))
            },
            unsent(base(CONFLICT, "Mine", "conflict")),
            unsent(base(BARE_CONFLICT, "Mine too", "bare")),
            unsent(base(CONFLICT_GONE, "Mine, gone there", "cgone")),
            in_bin(unsent(base(BINNED_CONFLICT, "Mine, in the bin", "cbinned"))),
        ];
        for note in &notes {
            self.notes().create(note, &self.key).unwrap();
        }
        self.conn().execute_batch(&format!(
            "UPDATE notes SET remote_deleted_at = '2020-02-01T00:00:00+00:00' WHERE id = '{GONE}';
             UPDATE notes SET modified_at = '2020-01-02T00:00:00.5Z' WHERE id = '{UNHASHED}'"
        )).unwrap();

        let files = AttachmentRepository::new(self.conn());
        for (id, filename) in [(PICTURE, "p.png"), (SERVERS_PICTURE, "s.png"), (EARLIER_PICTURE, "e.png")] {
            files.store(id, filename, "image/png", 3, b"png", &self.key).unwrap();
        }
        files.mark_pushed(PICTURE).unwrap();

        for id in [PLAIN, EDITED, UNHASHED, LONG, CONFLICT] {
            self.versions().insert_version_from_sync(&NoteVersion {
                version_key: format!("{id}:1"),
                note_id: id.to_string(),
                version: 1,
                created_at: date("2020-01-01T00:00:00Z"),
                synced_at: date("2020-01-01T00:00:00Z"),
                content: "An earlier text".to_string(),
                tags: vec!["Earlier".to_string()],
                attachments: vec![Self::attachment(EARLIER_PICTURE, "e.png")],
                syntax_language: Some(crate::models::SyntaxLanguage::Python),
                word_wrap: Some(false),
                show_preview: Some(true),
                color: Some("blue".to_string()),
                reason: VersionReason::Sync,
                content_hash: None,
                parent_hash: None,
                extra: Default::default(),
            }, &self.key).unwrap();
        }

        for (id, needs_sync, name) in [(SEARCH, 0, "Search"), (UNSENT_SEARCH, 1, "Unsent search")] {
            self.conn().execute(
                "INSERT INTO saved_searches (id, name, query, sort_order, created_at, modified_at, synced_at, version, needs_sync)
                 VALUES (?1, ?2, ?3, ?4, '2020-01-01T00:00:00+00:00', '2020-01-02T00:00:00+00:00', '2020-01-03T00:00:00+00:00', 2, ?4)",
                rusqlite::params![id, self.encrypted(name), self.encrypted("#work"), needs_sync],
            ).unwrap();
        }

        for id in [CONFLICT, BARE_CONFLICT, CONFLICT_GONE, BINNED_CONFLICT] {
            SyncRepository::new(self.conn()).set_conflict(id, &self.conflict(id)).unwrap();
        }
    }

    /// The server's side of a note in conflict, as today's sync stores it.
    pub fn conflict(&self, id: &str) -> ConflictData {
        let gone = [CONFLICT_GONE, BINNED_CONFLICT].contains(&id).then(|| date("2020-03-01T00:00:00Z"));
        let bare = id == BARE_CONFLICT;
        ConflictData {
            note_id: id.to_string(),
            server_content: self.encrypted("The server's"),
            server_tags: vec![self.encrypted("\"Server\"")],
            server_modified_at: date("2020-02-02T00:00:00Z"),
            server_version: 7,
            server_attachments: vec![AttachmentRef {
                id: SERVERS_PICTURE.to_string(), filename: self.encrypted("s.png"), mime_type: "image/png".to_string(),
                size: 3, data: SERVERS_PICTURE.to_string(),
            }],
            server_pinned: true,
            server_archived: !bare,
            server_archived_at: (!bare).then(|| date("2020-02-01T00:00:00Z")),
            server_locked: !bare,
            server_locked_at: (!bare).then(|| date("2020-02-01T00:00:01Z")),
            server_syntax_language: (!bare).then(|| "rust".to_string()),
            server_word_wrap: (!bare).then_some(false),
            server_show_preview: None,
            server_color: (!bare).then(|| "green".to_string()),
            detected_at: date("2020-02-03T00:00:00Z"),
            server_deleted_at: gone,
            server_created_at: None,
            server_in_bin: None,
            server_binned_at: None,
            server_extra: None,
            server_key_id: None,
            server_generation: None,
            server_content_hash: (!bare).then(|| token("server")),
            server_parent_hash: (!bare).then(|| token("server-old")),
            server_hash_chain: if bare { None } else { tokens(&["server", "server-old"]) },
            ancestor_hash: None,
            ancestor_content: None,
            ancestor_tags: None,
        }
    }

    // ------------------------------------------------------------ Reading it back

    /// Ciphertext as what it holds, and anything else as it is.
    fn plain(&self, text: String) -> String {
        serde_json::from_str::<EncryptedData>(&text).ok()
            .and_then(|encrypted| CryptoService::new().decrypt_text(&encrypted, &self.key).ok())
            .unwrap_or(text)
    }

    fn table(&self, table: &str, id_column: &str) -> Vec<(String, Vec<(String, String)>)> {
        let mut statement = self.conn().prepare(&format!("SELECT * FROM {table}")).unwrap();
        let columns: Vec<String> = statement.column_names().map(String::from).collect();
        let id_index = columns.iter().position(|column| column == id_column).unwrap();
        let mut rows = statement.query([]).unwrap();
        let mut read = Vec::new();
        while let Some(row) = rows.next().unwrap() {
            let cells = columns.iter().enumerate()
                // A file's bytes are no part of a note's state, and a conflict has its own test
                .filter(|(_, column)| !(table == "attachments" && *column == "data") && *column != "conflict_data")
                .map(|(index, column)| {
                    let value = match row.get::<_, Cell>(index).unwrap() {
                        Cell::Null => "null".to_string(),
                        Cell::Integer(number) => number.to_string(),
                        Cell::Text(text) => format!("{:?}", self.plain(text)),
                        other => panic!("{table}.{column} holds {other:?}"),
                    };
                    (column.clone(), value)
                })
                .collect();
            read.push((row.get::<_, String>(id_index).unwrap(), cells));
        }
        read
    }

    /// All of it, as text that is the same every time: ids made since have a number, and a
    /// date from no fixture is `now`. Today's hash is `its-hash` if it's that of a note as it
    /// is, and otherwise `a-hash`.
    pub fn rows(&self) -> Rows {
        let uuid = Regex::new("[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}").unwrap();
        let time = Regex::new(r"\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(\.\d+)?(Z|[+-]\d\d:\d\d)").unwrap();
        let known: HashMap<&str, &str> = NAMES.into_iter().collect();
        let hash = Regex::new("[0-9A-Za-z+/]{43}=").unwrap();
        let hashes: Vec<String> = self.notes().list(true, &self.key).unwrap().iter()
            .map(|note| CryptoService::new().compute_content_hash(note, &self.key))
            .collect();

        let mut all = Vec::new();
        for (table, id) in [
            ("notes", "id"), ("note_versions", "version_key"), ("note_deletions", "id"), ("saved_searches", "id"),
            ("note_sync_metadata", "note_id"), ("attachments", "id"), ("held_deletions", "id"),
        ] {
            let mut rows = self.table(table, id);
            rows.sort_by_key(|(id, cells)| {
                let is_new = uuid.find_iter(id).any(|found| !known.contains_key(found.as_str()));
                (is_new, uuid.replace_all(&format!("{cells:?}"), "").into_owned())
            });
            all.extend(rows.into_iter().map(|(id, cells)| (table, id, cells)));
        }

        let mut made: Vec<String> = Vec::new();
        let mut readable = |text: &str| {
            let named = uuid.replace_all(text, |found: &regex::Captures| match known.get(&found[0]) {
                Some(name) => (*name).to_string(),
                None => {
                    let index = made.iter().position(|id| *id == found[0]).unwrap_or_else(|| {
                        made.push(found[0].to_string());
                        made.len() - 1
                    });
                    format!("new-{}", index + 1)
                }
            });
            let mut dated = time.replace_all(&named, |found: &regex::Captures| {
                if ["2020", "2021"].contains(&&found[0][..4]) { found[0].to_string() } else { "now".to_string() }
            }).into_owned();
            for its_hash in &hashes {
                dated = dated.replace(its_hash.as_str(), "its-hash");
            }
            hash.replace_all(&dated, "a-hash").into_owned()
        };
        all.into_iter()
            .flat_map(|(table, id, cells)| {
                let id = readable(&id);
                cells.into_iter()
                    .map(|(column, value)| ((table.to_string(), id.clone(), column), readable(&value)))
                    .collect::<Vec<_>>()
            })
            .collect()
    }

    // ------------------------------------------------------------ The changes

    /// Highlight a note in whichever list has it.
    pub fn select(&mut self, id: &str) {
        let note = self.note(id);
        self.app.archive_mode = note.archived;
        self.app.view_mode = if note.deleted { ViewMode::RecycleBin } else { ViewMode::NoteList };
        notes::load_current_view(&mut self.app).unwrap();
        self.app.invalidate_filter_cache();
        let index = self.app.filtered_notes().iter().position(|note| note.id == id).unwrap();
        self.app.select_note_at(index);
    }

    pub fn select_all(&mut self, ids: &[&str]) {
        self.select(ids[0]);
        self.app.is_multi_select_mode = true;
        self.app.selected_note_ids = ids.iter().map(|id| id.to_string()).collect();
    }

    pub fn press(&mut self, id: &str, key: char) {
        self.select(id);
        let modifiers = if key.is_uppercase() { KeyModifiers::SHIFT } else { KeyModifiers::NONE };
        handle_note_list_key(&mut self.app, KeyEvent::new(KeyCode::Char(key), modifiers)).unwrap();
        assert_eq!(self.app.error, None);
    }

    /// What closing the editor does.
    pub fn save(&mut self, id: &str, text: &str, tags: &[&str]) {
        self.select(id);
        self.app.editing_note_id = Some(id.to_string());
        self.app.note_input = text.to_string();
        self.app.current_tags = tags.iter().map(|tag| tag.to_string()).collect();
        notes::save_note(&mut self.app).unwrap();
        self.app.editing_note_id = None;
    }

    /// Any change at all, through what the rest of these go through.
    pub fn change(&mut self, id: &str, change: impl FnOnce(&mut Note)) {
        self.notes().change(&self.note(id), &self.key, History::Unchanged, |note| {
            change(note);
            Ok(())
        }).unwrap();
        notes::load_notes(&mut self.app).unwrap();
    }

    pub fn file(&self, name: &str, contents: &[u8]) -> String {
        let path = self.dir.path().join(name);
        std::fs::File::create(&path).unwrap().write_all(contents).unwrap();
        path.to_str().unwrap().to_string()
    }

    /// A note in a file, with what `changes` says different.
    pub fn in_file(id: &str, changes: Value) -> Value {
        let mut note = json!({
            "id": id, "createdAt": "2021-01-01T00:00:00Z", "modifiedAt": "2021-01-02T00:00:00Z",
            "content": "From a file", "tags": ["File"], "attachments": [], "pinned": true, "archived": false,
            "locked": false, "wordWrap": false, "syntaxLanguage": "sql", "color": "green",
        });
        for (field, value) in changes.as_object().unwrap() {
            note[field] = value.clone();
        }
        note
    }

    pub fn import(&mut self, note: Value, strategy: ImportStrategy) {
        let file = json!({ "version": "1.0", "exportDate": "2021-01-03T00:00:00Z", "notes": [note] });
        let path = self.file("import.json", &serde_json::to_vec(&file).unwrap());
        let summary = import_notes(self.app.db.as_ref().unwrap(), &self.key, path, strategy).unwrap();
        assert_eq!(summary.failed, 0);
        notes::load_notes(&mut self.app).unwrap();
    }

    /// A file with a picture that the text refers to
    pub fn with_a_picture() -> Value {
        json!({
            "content": format!("![new](attachment:{SERVERS_PICTURE})"),
            "attachments": [{ "id": SERVERS_PICTURE, "filename": "new.png", "mimeType": "image/png", "data": "cG5n" }],
        })
    }

    pub fn restore_version(&mut self, id: &str, version_key: &str) {
        self.select(id);
        notes::load_versions_for_note(&mut self.app, id).unwrap();
        notes::restore_version(&mut self.app, version_key).unwrap();
    }

    pub fn settle(&mut self, id: &str, choice: Choice) {
        sync::open_conflict_resolution(&mut self.app, id).unwrap();
        match choice {
            Choice::Mine => sync::resolve_keep_local(&mut self.app).map(|_| ()).unwrap(),
            Choice::Servers => sync::resolve_keep_server(&mut self.app).map(|_| ()).unwrap(),
            Choice::Both => sync::resolve_keep_both(&mut self.app).map(|_| ()).unwrap(),
        }
    }

    pub fn accept_from_inbox(&mut self) {
        self.app.inbox_items = vec![InboxItem {
            id: "1".to_string(), content: "From the inbox".to_string(), tags: vec!["In".to_string()],
            created_at: "2021-01-01T00:00:00Z".to_string(), source: None, size_bytes: 14,
        }];
        inbox::accept_item(&mut self.app, 0).unwrap();
    }

    pub fn write_new(&mut self, text: &str) {
        self.app.editing_note_id = None;
        self.app.note_input = text.to_string();
        self.app.current_tags = vec!["New".to_string()];
        notes::save_note(&mut self.app).unwrap();
    }

    pub fn save_search(&mut self, name: &str) {
        self.app.search_input = "#work".to_string();
        self.app.saved_search_name_input = name.to_string();
        saved_searches::save_current(&mut self.app).unwrap();
    }

    pub fn delete_search(&mut self, name: &str) {
        saved_searches::open_picker(&mut self.app).unwrap();
        self.app.selected_saved_search = self.app.saved_searches.iter().position(|search| search.name == name).unwrap();
        saved_searches::delete_selected(&mut self.app).unwrap();
    }

    pub fn hold_deletion(&self, id: &str) {
        self.notes().hold_deletion(id).unwrap();
    }

    pub fn purge_expired_bin(&self, older_than: DateTime<Utc>) {
        self.notes().purge_expired_bin(older_than, &self.key).unwrap();
    }

    pub fn purge_remote_deletions(&self, older_than: DateTime<Utc>) {
        self.notes().purge_remote_deletions(older_than, &self.key).unwrap();
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Choice {
    Mine,
    Servers,
    Both,
}

pub type Change = (&'static str, fn(&mut Vault, &str));
pub type OtherChange = (&'static str, &'static str, fn(&mut Vault, &str));

/// What can be done to a note that is in the list, each making it another state.
pub const EDITS: &[Change] = &[
    ("edit the text", |vault, id| vault.save(id, "Typed", &["Work"])),
    ("edit the tags", |vault, id| {
        let text = vault.note(id).content;
        vault.save(id, &text, &["Work", "More"]);
    }),
    ("pin", |vault, id| vault.press(id, 'p')),
    ("lock", |vault, id| vault.press(id, 'L')),
    ("next type", |vault, id| vault.press(id, ']')),
    ("type before", |vault, id| vault.press(id, '[')),
    ("next colour", |vault, id| vault.press(id, 'C')),
    ("colour before", |vault, id| vault.press(id, 'c')),
    ("word wrap", |vault, id| {
        vault.select(id);
        notes::toggle_word_wrap(&mut vault.app).unwrap();
    }),
    ("archive", |vault, id| vault.press(id, 'z')),
    ("attach a file", |vault, id| {
        let path = vault.file("notes.txt", b"file");
        vault.select(id);
        attachments::add_attachment_to_current_note(&mut vault.app, &path).unwrap();
    }),
    ("restore a version", |vault, id| vault.restore_version(id, &format!("{id}:1"))),
    ("tag several", |vault, id| {
        vault.select_all(&[id, LOCKED]);
        bulk::add_tags_to_selected(&mut vault.app, &["Bulk".to_string()]).unwrap();
    }),
    ("untag several", |vault, id| {
        vault.select_all(&[id, LOCKED]);
        bulk::remove_tags_from_selected(&mut vault.app, &["work".to_string()]).unwrap();
    }),
    ("colour several", |vault, id| {
        vault.select_all(&[id, LOCKED]);
        bulk::set_colour_of_selected(&mut vault.app, "yellow").unwrap();
    }),
    ("archive several", |vault, id| {
        vault.select_all(&[id, LOCKED]);
        bulk::archive_selected(&mut vault.app).unwrap();
    }),
    ("import over it", |vault, id| vault.import(Vault::in_file(id, Vault::with_a_picture()), ImportStrategy::Replace)),
    ("import something newer", |vault, id| vault.import(Vault::in_file(id, json!({})), ImportStrategy::Newer)),
];

pub const BINNINGS: &[Change] = &[
    ("bin", |vault, id| {
        vault.select(id);
        notes::delete_note(&mut vault.app, id).unwrap();
    }),
    ("bin several", |vault, id| {
        vault.select_all(&[id, LOCKED]);
        bulk::delete_selected(&mut vault.app).unwrap();
    }),
];

/// What leaves a note as it is.
pub const NO_CHANGES: &[Change] = &[
    ("save what was there", |vault, id| {
        let note = vault.note(id);
        let tags: Vec<&str> = note.tags.iter().map(String::as_str).collect();
        vault.save(id, &note.content, &tags);
    }),
    ("import what is there", |vault, id| {
        let note = vault.note(id);
        let same = json!({
            "content": note.content, "tags": note.tags, "pinned": note.pinned, "archived": note.archived,
            "locked": note.locked, "wordWrap": note.word_wrap, "syntaxLanguage": note.syntax_name(), "color": note.color,
        });
        vault.import(Vault::in_file(id, same), ImportStrategy::Replace);
    }),
];

/// The rest, each for the note it's about.
pub const OTHERS: &[OtherChange] = &[
    ("delete a file", PLAIN, |vault, id| {
        vault.select(id);
        attachments::delete_current_attachment(&mut vault.app).unwrap();
    }),
    ("remove a file", PLAIN, |vault, id| {
        vault.select(id);
        attachments::remove_attachment_from_current_note(&mut vault.app).unwrap();
    }),
    ("unlock", LOCKED, |vault, id| vault.press(id, 'L')),
    ("unarchive", ARCHIVED, |vault, id| vault.press(id, 'z')),
    ("restore from the bin", BINNED, |vault, id| vault.press(id, 'r')),
    ("restore from the bin", GONE, |vault, id| vault.press(id, 'r')),
    ("empty the bin", BINNED, |vault, _| notes::empty_trash(&mut vault.app).unwrap()),
    ("purge what was binned here", BINNED, |vault, _| vault.purge_expired_bin(date("2020-06-01T00:00:00Z"))),
    ("purge what was deleted elsewhere", GONE, |vault, _| vault.purge_remote_deletions(date("2020-06-01T00:00:00Z"))),
    ("refuse a deletion", PLAIN, |vault, id| {
        vault.hold_deletion(id);
        sync::refuse_held_deletions(&mut vault.app).unwrap();
    }),
    ("combine", PLAIN, |vault, id| {
        vault.select_all(&[id, EDITED]);
        bulk::combine_selected(&mut vault.app).unwrap();
    }),
    ("duplicate", PLAIN, |vault, id| vault.press(id, 'D')),
    ("write a new one", "", |vault, _| vault.write_new("New")),
    ("accept from the inbox", "", |vault, _| vault.accept_from_inbox()),
    ("import a new one", "", |vault, _| vault.import(Vault::in_file(IMPORTED, Vault::with_a_picture()), ImportStrategy::Newer)),
    ("import another copy", PLAIN, |vault, id| vault.import(Vault::in_file(id, json!({})), ImportStrategy::Merge)),
    ("import one that is in the bin", BINNED, |vault, id| vault.import(Vault::in_file(id, json!({})), ImportStrategy::Replace)),
    ("import one deleted for good", BINNED, |vault, id| {
        notes::empty_trash(&mut vault.app).unwrap();
        vault.import(Vault::in_file(id, json!({})), ImportStrategy::Newer);
    }),
    ("keep mine", CONFLICT, |vault, id| vault.settle(id, Choice::Mine)),
    ("keep mine", BARE_CONFLICT, |vault, id| vault.settle(id, Choice::Mine)),
    ("keep mine", CONFLICT_GONE, |vault, id| vault.settle(id, Choice::Mine)),
    ("keep mine", BINNED_CONFLICT, |vault, id| vault.settle(id, Choice::Mine)),
    ("keep the server's", CONFLICT, |vault, id| vault.settle(id, Choice::Servers)),
    ("keep the server's", BARE_CONFLICT, |vault, id| vault.settle(id, Choice::Servers)),
    ("keep the server's", CONFLICT_GONE, |vault, id| vault.settle(id, Choice::Servers)),
    ("keep the server's", BINNED_CONFLICT, |vault, id| vault.settle(id, Choice::Servers)),
    ("keep both", CONFLICT, |vault, id| vault.settle(id, Choice::Both)),
    ("keep both", BARE_CONFLICT, |vault, id| vault.settle(id, Choice::Both)),
    ("keep both", CONFLICT_GONE, |vault, id| vault.settle(id, Choice::Both)),
    ("keep both", BINNED_CONFLICT, |vault, id| vault.settle(id, Choice::Both)),
    ("pin and unpin", PLAIN, |vault, id| {
        vault.press(id, 'p');
        vault.press(id, 'p');
    }),
    ("edit and undo it", PLAIN, |vault, id| {
        let text = vault.note(id).content;
        vault.save(id, "Typed", &["Work"]);
        vault.save(id, &text, &["Work"]);
    }),
    ("bin, restore and bin again", PLAIN, |vault, id| {
        BINNINGS[0].1(vault, id);
        vault.press(id, 'r');
        BINNINGS[0].1(vault, id);
    }),
    ("bin one that is in the bin", BINNED, |vault, id| {
        vault.select(id);
        notes::delete_note(&mut vault.app, id).unwrap();
    }),
    ("edit one that was brought back", GONE, |vault, id| {
        vault.press(id, 'r');
        vault.save(id, "Typed", &["Work"]);
    }),
    ("save a search", "", |vault, _| vault.save_search("Saved")),
    ("delete a search", "", |vault, _| vault.delete_search("Search")),
    ("delete an unsent search", "", |vault, _| vault.delete_search("Unsent search")),
];


/// Every way to change something, for the tests that go through all of them
pub fn all_changes() -> Vec<OtherChange> {
    let ids = [PLAIN, EDITED, UNHASHED, LONG, CONFLICT];
    EDITS.iter().chain(BINNINGS)
        .flat_map(|(name, change)| ids.map(|id| (*name, id, *change)))
        .chain(OTHERS.iter().copied())
        .collect()
}
