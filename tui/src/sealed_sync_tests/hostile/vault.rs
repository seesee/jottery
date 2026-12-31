//! The vault that every case meets: with each state that a note, search, version, deletion or
//! file can be in, a conflict and a deletion that wait for the user, and text that isn't saved.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::sync::{Arc, Mutex};

use crossterm::event::{KeyCode, KeyEvent};
use rusqlite::types::Value as Cell;

use crate::change_tests::vault::token;
use crate::sealed_body::Body;
use crate::sealed_sync::run::{SealedOutcome, Start};
use crate::sealed_sync::sync_sealed;
use crate::sealed_sync_tests::device::{id, note_body, version_body, Account, Device, Kept};
use crate::sealed_sync_tests::server::{FakeServer, Vault, WireItem};
use crate::ui::operations::sync::NoteAsOpened;
use crate::ui::state::AppState;

/// In agreement with the server: with tags, flags, a file and versions that were sent
pub const CLEAN: u32 = 1;
pub const EDITED: u32 = 2;
pub const BINNED: u32 = 3;
pub const CONFLICT: u32 = 4;
/// Its deletion is still to go up
pub const DELETED: u32 = 5;
/// Another device has changed it since
pub const CHANGED: u32 = 6;
/// It was deleted and brought back, both elsewhere
pub const REVIVED: u32 = 7;
/// It names a file that hasn't come yet
pub const LACKS_FILE: u32 = 8;
/// It's open, with text that isn't saved
pub const OPEN: u32 = 9;
/// Never sent, with a file and a version
pub const NEW: u32 = 10;
/// Another device has made it since, with a version and a file
pub const ARRIVES: u32 = 11;
/// Changed here, and it isn't known whether the list of its files is whole
pub const UNKNOWN_FILES: u32 = 12;
/// The first of ten that another device deleted, about which the user is asked
pub const HELD: u32 = 20;

pub const TYPED: &str = "Quinces typed and not saved";

/// All that a user can see, and lose
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Look {
    pub notes: BTreeMap<String, String>,
    /// In notes, versions and the other sides of conflicts
    pub texts: BTreeSet<String>,
    pub tags: BTreeSet<String>,
    pub searches: BTreeSet<String>,
    pub files: BTreeMap<String, String>,
    pub waiting: usize,
}

pub fn look(device: &Device) -> Look {
    let ids: Vec<String> = device.conn().prepare("SELECT id FROM notes").unwrap()
        .query_map([], |row| row.get(0)).unwrap().map(Result::unwrap).collect();
    let mut look = Look { texts: device.all_texts(), searches: device.search_names(), ..Default::default() };
    for id in ids {
        let note = device.note(&id);
        look.tags.extend(note.tags.iter().cloned());
        look.tags.extend(device.history(&id).into_iter().flat_map(|version| version.tags));
        let mut files: Vec<&str> = note.attachments.iter().map(|file| file.id.as_str()).collect();
        files.sort_unstable();
        let said = format!(
            "{:?} {:?} pinned {} archived {} locked {} colour {:?} binned {} elsewhere {} conflict {:?} files {files:?}",
            note.content, note.tags, note.pinned, note.archived, note.locked, note.color, note.deleted, note.deleted_elsewhere,
            device.conflict_text(&id),
        );
        look.notes.insert(id, said);
    }
    let files: Vec<String> = device.conn().prepare("SELECT id FROM attachments").unwrap()
        .query_map([], |row| row.get(0)).unwrap().map(Result::unwrap).collect();
    look.files = files.into_iter().map(|id| {
        let text = device.file_text(&id).unwrap();
        (id, text)
    }).collect();
    look.waiting = device.notes().count_held_deletions().unwrap();
    look
}

/// What a sync said: its outcome, and everything that it logged or recorded
pub struct Told {
    pub outcome: SealedOutcome,
    pub said: String,
}

/// Every state that an item had on the server at some time, the oldest first
#[derive(Default)]
struct Older(Vec<WireItem>);

impl Older {
    fn look(&mut self, account: &Account) {
        for item in account.server.vault(&account.on_server, |vault| vault.all()) {
            if !self.0.contains(&item) {
                self.0.push(item);
            }
        }
    }
}

pub struct Hostile {
    pub account: Account,
    pub device: Device,
    /// The search that the server has
    pub search: String,
    older: Older,
    kept: (Kept, Vault),
    pub before: Look,
    /// After a sync with a server that doesn't lie
    pub first: Look,
    /// And once the open note was closed, and it was synced again
    pub last: Look,
    pub last_there: BTreeSet<String>,
}

impl Hostile {
    pub fn new() -> Self {
        let account = Account::in_generation(&FakeServer::new(), 2);
        let mut older = Older::default();
        let device = account.device();
        let search = fill(&account, &device, &mut older);
        let kept = (device.keep(), account.server.vault(&account.on_server, |vault| vault.clone()));
        let before = look(&device);
        let mut hostile = Self {
            account, device, search, older, kept, before, first: Look::default(), last: Look::default(), last_there: BTreeSet::new(),
        };
        hostile.again();
        assert_eq!(hostile.sync(false).outcome.stopped, None);
        hostile.first = look(&hostile.device);
        hostile.close_the_note();
        for _ in 0..2 {
            let outcome = hostile.sync(false).outcome;
            assert!(outcome.stopped.is_none() && outcome.unverified.is_empty() && outcome.held_back.is_empty());
        }
        hostile.last = look(&hostile.device);
        hostile.last_there = hostile.texts_there();
        hostile
    }

    /// Everything as it was, with the note open again and the server honest
    pub fn again(&mut self) {
        self.device.put_back(&self.kept.0);
        self.be_honest();
        self.account.server.vault(&self.account.on_server, |vault| *vault = self.kept.1.clone());
        self.device.act(|vault| {
            vault.app.state = AppState::NoteList;
            vault.app.editing_note_id = None;
            vault.select(&id(OPEN));
            for key in [KeyCode::Char('t'), KeyCode::Esc] {
                vault.app.handle_key(KeyEvent::from(key)).unwrap();
            }
            assert!(matches!(vault.app.state, AppState::NoteView));
            vault.app.note_input = TYPED.to_string();
        });
        self.device.link.gate.set_open_note(Some(NoteAsOpened::new(&id(OPEN), None)));
        self.account.server.seen();
    }

    pub fn be_honest(&self) {
        self.account.server.behave();
        let mut store = self.account.server.store();
        store.is_full = false;
        store.is_bad = Box::new(|_| false);
    }

    pub fn close_the_note(&self) {
        self.device.link.gate.set_open_note(None);
        let mut vault = self.device.vault.borrow_mut();
        crate::ui::operations::notes::load_notes(&mut vault.app).unwrap();
        vault.app.handle_key(KeyEvent::from(KeyCode::Esc)).unwrap();
        assert!(matches!(vault.app.state, AppState::NoteList), "{:?}", vault.app.error);
    }

    /// Sync, and listen to all that is said about it.
    pub fn sync(&self, is_full: bool) -> Told {
        let logged = Arc::new(Mutex::new(Vec::new()));
        let writer = Logged(logged.clone());
        let listener = tracing_subscriber::fmt().with_max_level(tracing::Level::TRACE).with_writer(move || writer.clone()).finish();
        let mut lines = Logged(logged.clone());
        let outcome = tracing::subscriber::with_default(listener, || {
            let log = |line: &str| lines.clone().write_all(line.as_bytes()).unwrap();
            self.device.start(|start| sync_sealed(Start { is_full, log: &log, ..start }, &mut |_, _| {}))
        });
        lines.flush().unwrap();
        let mut said = String::from_utf8_lossy(&logged.lock().unwrap()).into_owned();
        said.push_str(&format!("{outcome:?}"));
        for table in ["unverified_items", "held_back_items", "lost_uploads", "waiting_versions"] {
            let mut stmt = self.device.conn().prepare(&format!("SELECT * FROM {table}")).unwrap();
            let columns = stmt.column_count();
            // What waits for its note is stored as everything is, encrypted
            let rows: Vec<Vec<Cell>> = stmt.query_map([], |row| (0..columns).map(|index| row.get(index)).collect()).unwrap()
                .map(Result::unwrap).collect();
            said.push_str(&format!("{rows:?}"));
        }
        Told { outcome, said }
    }

    /// The first state that the server had of an item
    pub fn first_state(&self, kind: &str, id: &str) -> WireItem {
        self.older.0.iter().find(|item| item.kind == kind && item.id == id).unwrap().clone()
    }

    pub fn old_deletion(&self, id: &str) -> WireItem {
        self.older.0.iter().find(|item| item.kind == "note" && item.id == id && item.gone).unwrap().clone()
    }

    /// The first state of each item that has another by now, and each deletion since undone
    pub fn old_states(&self) -> Vec<WireItem> {
        let now = self.account.server.vault(&self.account.on_server, |vault| vault.all());
        self.older.0.iter().filter(|item| !now.contains(item)).cloned().collect()
    }

    pub fn head(&self, kind: &str, id: &str) -> WireItem {
        self.account.head(kind, id).unwrap()
    }

    pub fn version(&self, note_id: &str) -> WireItem {
        self.account.server.vault(&self.account.on_server, |vault| vault.all()).into_iter()
            .find(|item| item.kind == "version" && item.note_id.as_deref() == Some(note_id)).unwrap()
    }

    /// The file that a note names, by what the server says
    pub fn file_of(&self, id: &str) -> String {
        self.head("note", id).blobs[0].clone()
    }

    pub fn texts_there(&self) -> BTreeSet<String> {
        self.account.server.vault(&self.account.on_server, |vault| vault.all()).iter()
            .filter_map(|item| self.account.open(item).map(|body| (item, body)))
            .map(|(item, body)| match body {
                Body::Note(note) => format!("note {} {:?} binned {}", note.id, note.content, note.deleted),
                Body::Version(version) => format!("version of {} {:?}", version.note_id, version.content),
                Body::Search(search) => format!("search {:?} deleted {}", search.name, search.deleted),
                Body::Deletion(_) => format!("{} {} is gone", item.kind, item.id),
            })
            .collect()
    }

    /// Every text, tag and name that a person wrote
    pub fn written(&self) -> BTreeSet<String> {
        let mut written = BTreeSet::from([TYPED.to_string()]);
        for look in [&self.before, &self.first, &self.last] {
            written.extend(look.texts.iter().chain(&look.tags).chain(&look.searches).chain(look.files.values()).cloned());
        }
        written.remove("(deleted)");
        written
    }
}

#[derive(Clone)]
struct Logged(Arc<Mutex<Vec<u8>>>);

impl Write for Logged {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Says which search the server has.
fn fill(account: &Account, device: &Device, older: &mut Older) -> String {
    for (number, text) in [
        (CLEAN, "Apples, the first text"), (EDITED, "Pears as sent"), (BINNED, "Plums in the bin"), (CONFLICT, "Cherries as sent"),
        (DELETED, "Medlars deleted here"), (CHANGED, "Figs as they were"), (REVIVED, "Dates brought back"), (LACKS_FILE, "Lemons with a file"),
        (OPEN, "Quinces as opened"), (UNKNOWN_FILES, "Sloes as sent"),
    ] {
        device.write(&id(number), text);
    }
    for number in HELD..HELD + 10 {
        device.write(&id(number), &format!("Berries {number}"));
    }
    device.act(|vault| {
        let tags = ["Orchard tag", "Market tag"];
        vault.save(&id(CLEAN), "Apples, the second text", &tags);
        vault.change(&id(CLEAN), |note| (note.pinned, note.color) = (true, Some("green".to_string())));
    });
    device.attach(&id(CLEAN), "Apple picture");
    let search = device.save_search("Orchard search");
    device.bin(&id(BINNED));
    device.sync();
    older.look(account);

    device.edit(&id(CLEAN), "Apples, the third text");
    device.edit(&id(CONFLICT), "Cherries, sent again");
    device.edit(&id(HELD), "Berries, sent again");
    device.sync();
    older.look(account);
    account.delete_there(&id(REVIVED));
    older.look(account);
    let deletion = account.body("note", &id(REVIVED)).unwrap();
    let Body::Deletion(deletion) = deletion else { panic!() };
    let mut revived = note_body(&id(REVIVED), "Dates brought back", &[&token("revived")]);
    revived.parent_hash = Some(deletion.content_hash.clone());
    revived.hash_chain.extend(deletion.hash_chain);
    account.put_note(revived);
    account.change_there(&id(CONFLICT), |note| note.content = "Cherries, theirs".to_string());
    device.retype(&id(CONFLICT), "Cherries, mine");
    let file = account.put_file("Lemon picture");
    let blob = account.server.vault(&account.on_server, |vault| vault.blobs.remove(&file.id)).unwrap();
    account.change_there(&id(LACKS_FILE), |note| note.attachments.push(file.clone()));
    for number in HELD..HELD + 10 {
        account.delete_there(&id(number));
    }
    device.sync();
    older.look(account);
    assert!(device.conflict(&id(CONFLICT)).is_some());
    assert_eq!(device.notes().count_held_deletions().unwrap(), 10);

    // Since then, there
    account.server.vault(&account.on_server, |vault| vault.blobs.insert(file.id, blob));
    let before = account.note(&id(CHANGED)).unwrap();
    account.put_version(version_body(&id(41), &id(CHANGED), &before.content, &before.content_hash));
    account.change_there(&id(CHANGED), |note| note.content = "Figs, newer".to_string());
    let mut arrives = note_body(&id(ARRIVES), "Grapes from another device", &[&token("arrives")]);
    arrives.attachments.push(account.put_file("Grape picture"));
    account.put_note(arrives);
    account.put_version(version_body(&id(40), &id(ARRIVES), "Grapes, an older text", &token("arrives-old")));
    older.look(account);
    // And here
    device.edit(&id(EDITED), "Pears, edited here");
    device.edit(&id(EDITED), "Pears, edited again");
    // Only this one is to go, and not all that is in the bin
    let set_binned = |is_binned: bool| device.conn().execute("UPDATE notes SET deleted = ?1 WHERE id = ?2", (is_binned, id(BINNED))).unwrap();
    set_binned(false);
    device.purge(&id(DELETED));
    set_binned(true);
    device.edit(&id(UNKNOWN_FILES), "Sloes, edited here");
    device.conn().execute("UPDATE notes SET attachments_complete = 0 WHERE id = ?1", [id(UNKNOWN_FILES)]).unwrap();
    device.write(&id(NEW), "Olives, never sent");
    device.attach(&id(NEW), "Olive picture");
    device.edit(&id(NEW), "Olives, a second text");
    device.save_search("Market search");
    search
}
