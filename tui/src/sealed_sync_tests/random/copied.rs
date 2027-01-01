//! An account from before sealed sync has a note that no sealed one can have as it is, for its id. Only another
//! client can have made it, and goes on writing in it until the account is moved, and sends the note's file when
//! it gets to it. Whoever moves the account keeps a copy, writes in that, gives the move up and begins another.

use std::collections::BTreeSet;
use std::rc::Rc;

use base64::{engine::general_purpose::STANDARD, Engine as _};
use serde_json::{json, Value};

use super::household::{Home, Household};
use super::texts::{numbers_in, FileGone};
use crate::crypto::{sealed::id_from, CryptoService};
use crate::sealed_move::{MoveOutcome, MovePurpose, MoveResult};
use crate::sealed_sync_tests::device::LONG_AGO;
use crate::sealed_sync_tests::moving::{encrypted, hash_of_old, move_id_of, Ask};
use crate::ui::operations::notes;

pub const ODD: &str = "made-elsewhere";

/// What is known of the note
#[derive(Default)]
pub struct Odd {
    /// Every text that was ever in it
    texts: BTreeSet<u32>,
    text: String,
    changes: u32,
    file: String,
    has_file: bool,
}

impl Household {
    fn master(&self) -> [u8; 32] {
        self.master_key()
    }

    fn plant_odd(&self, kind: &str, item: Value) {
        self.account().server.store().old.as_mut().unwrap().plant(kind, item);
    }

    /// Its text changes, and the one before goes into its history.
    fn write_in_odd(&self) {
        let (number, text) = self.texts.borrow_mut().new_text();
        self.say(format!("somebody writes {number} in {ODD}"));
        self.count("notes of another client changed");
        let key = self.master();
        let (before, changes, file) = {
            let mut odd = self.odd.borrow_mut();
            let odd = odd.as_mut().unwrap();
            odd.texts.insert(number);
            odd.changes += 1;
            (std::mem::replace(&mut odd.text, text.clone()), odd.changes, odd.file.clone())
        };
        let files = json!([{ "id": file, "filename": encrypted("map.txt", &key), "mimeType": "text/plain", "size": 5, "data": file }]);
        if !before.is_empty() {
            self.plant_odd("version", json!({
                "versionKey": format!("{ODD}:{changes}"), "noteId": ODD, "version": changes, "createdAt": LONG_AGO, "syncedAt": LONG_AGO,
                "content": encrypted(&before, &key), "tags": [], "attachments": files, "reason": "sync", "contentHash": hash_of_old(&before),
                "syntaxLanguage": "markdown", "wordWrap": true,
            }));
        }
        self.plant_odd("note", json!({
            "id": ODD, "createdAt": LONG_AGO, "modifiedAt": chrono::Utc::now().to_rfc3339(), "content": encrypted(&text, &key), "tags": [],
            "attachments": files, "pinned": false, "deleted": false, "version": changes, "contentHash": hash_of_old(&text), "syntaxLanguage": "markdown",
            "wordWrap": true,
        }));
    }

    /// In half of the lives in which somebody upgrades the account
    pub fn may_have_an_odd_note(&self) {
        if self.odd.borrow().is_some() || self.throw(2) == 0 {
            return;
        }
        self.odd.replace(Some(Odd { file: format!("file-{}", uuid::Uuid::new_v4()), ..Default::default() }));
        self.write_in_odd();
        if self.throw(2) == 0 {
            self.send_file_of_odd();
        }
    }

    fn send_file_of_odd(&self) {
        let key = self.master();
        let mut odd = self.odd.borrow_mut();
        let odd = odd.as_mut().unwrap();
        if std::mem::replace(&mut odd.has_file, true) {
            return;
        }
        self.say(format!("somebody sends the file {} of {ODD}", odd.file));
        self.count("files that arrive after their note");
        let sealed = CryptoService::new().encrypt_binary(b"a map", &key).unwrap();
        self.account().server.store().old.as_mut().unwrap().blobs.insert(odd.file.clone(), STANDARD.encode(serde_json::to_vec(&sealed).unwrap()));
    }

    /// Between two attempts to move the account
    pub fn go_on_with_odd(self: &Rc<Self>, mover: &Rc<Home>) {
        if self.odd.borrow().is_none() {
            return;
        }
        // What is written in a copy is most at risk if the next move doesn't know it, and the note changes after that
        let is_given_up = move_id_of(&mover.device).is_none();
        match (self.throw(6), is_given_up) {
            (0..=3, true) | (0, false) => self.see_changes(|| self.write_in_a_copy(mover)),
            (4, true) | (1..=3, false) => self.write_in_odd(),
            (5, true) | (4, false) => self.send_file_of_odd(),
            _ => {}
        }
    }

    fn write_in_a_copy(&self, home: &Home) {
        if home.is_note_open() {
            return;
        }
        let of_odd = self.odd.borrow().as_ref().unwrap().texts.clone();
        let copies: Vec<String> = home.note_ids().into_iter().filter(|id| {
            let note = home.device.note(id);
            !note.deleted && !note.locked && !note.archived && !numbers_in(&note.content).is_disjoint(&of_odd)
        }).collect();
        let Some(copy) = self.pick(&copies) else { return };
        let (number, text) = self.texts.borrow_mut().new_text();
        self.say(format!("{} writes {number} in the copy {copy}", home.name));
        self.count("copies written in");
        // Over what is there, which some keep in the history and some don't
        let before = home.device.note(&copy).content;
        home.device.act(|vault| {
            vault.change(&copy, |note| note.content = format!("{before}\n{text}"));
            notes::load_notes(&mut vault.app).unwrap();
        });
    }

    /// Whoever moves it is shown what can't come along, and has it copied.
    pub fn agree_to_copies(&self, ask: Ask, mut go: impl FnMut(&Ask) -> MoveOutcome) -> MoveOutcome {
        let mut outcome = go(&ask);
        for _ in 0..5 {
            let MoveResult::NeedsAgreement(items) = &outcome.result else { break };
            assert!(self.odd.borrow().is_some() && ask.purpose == MovePurpose::Upgrade, "{items:?}");
            assert!(items.iter().all(|item| item.name.id == ODD || item.note_id.as_deref() == Some(ODD)), "{items:?}");
            outcome = go(&Ask { copy_notes: true, ..ask.clone().agreeing(items) });
            self.count("copies agreed to");
        }
        outcome
    }

    /// Nobody has typed over anything meanwhile, and a copy of this note is the only one that a move changes. What
    /// the user wrote in that stays, or the account would get it, and lose it with the next sync.
    pub fn check_copies(&self, home: &Home, before: &BTreeSet<u32>) {
        let of_odd = self.odd.borrow().as_ref().map(|odd| odd.texts.clone()).unwrap_or_default();
        let after = home.texts();
        let lost: Vec<&u32> = before.iter().filter(|text| !after.contains(text) && !of_odd.contains(text)).collect();
        assert!(lost.is_empty(), "a move that isn't over took {lost:?} from {}", home.name);
    }

    /// How many items of it were left behind, its own and its history's
    pub fn is_of_odd(&self, left_behind: usize) -> bool {
        self.odd.borrow().as_ref().map_or(left_behind == 0, |odd| left_behind == odd.changes as usize)
    }

    /// Whoever deletes a copy for good before its file came, which the server has under its old name only, gets no
    /// other one. The devices that had that copy keep a note without its file.
    pub fn is_file_of_odd(&self, file: &str) -> bool {
        self.odd.borrow().as_ref().is_some_and(|odd| id_from(&self.master(), "file", &odd.file) == file)
    }

    /// The account is sealed from now on, and nobody writes in that note any more.
    pub fn odd_is_over(&self) {
        let Some(odd) = self.odd.take() else { return };
        if !odd.has_file {
            self.texts.borrow_mut().allow_files([id_from(&self.master(), "file", &odd.file)], FileGone::NeverSent);
        }
    }

    /// The server clears away what nothing names, and it had the file under a note that it hasn't any more.
    pub fn clear_away(server: &crate::sealed_sync_tests::server::FakeServer, account: &crate::sealed_sync_tests::server::TestAccount) {
        server.vault(account, |vault| {
            let named: BTreeSet<String> = vault.all().into_iter().flat_map(|item| item.blobs).collect();
            vault.blobs.retain(|id, _| named.contains(id));
        });
    }
}
