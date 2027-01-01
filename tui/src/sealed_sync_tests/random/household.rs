//! The devices of a run, what is known of them and of the server, and how they sync.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::rc::Rc;
use std::sync::atomic::Ordering;

use rusqlite::params;

use super::comebacks::ComeBacks;
use super::copied::Odd;
use super::moves::{first_password, Named};
use super::texts::{numbers_in, FileGone, Gone, InHistory, Texts};
use super::{Counts, Dice};
use chrono::{DateTime, Utc};

use crate::backup::BackupData;
use crate::change_tests::vault::{Choice, Vault};
use crate::crypto::sealed::generate_sync_key;
use crate::crypto::CryptoService;
use crate::repository::encryption::EncryptionRepository;
use crate::sealed_body::Body;
use crate::sealed_sync::run::{SealedOutcome, StopReason};
use crate::sealed_sync::{join_with, JoinResult};
use crate::sealed_sync_tests::device::{id, Account, Device};
use crate::sealed_sync_tests::entries::connect;
use crate::sealed_sync_tests::joining::vault::{joiner, key_of};
use crate::sealed_sync_tests::keys::{set_local_password, wrap_for};
use crate::sealed_sync_tests::old_server::OldServer;
use crate::sealed_sync_tests::server::{Answer, State};
use crate::ui::operations::sync::{apply_held_deletions, refuse_held_deletions, sync_vault};
use crate::ui::state::AppState;

/// The kind, id and revision of an item
type Revision = (String, String, String);
/// The note that it's of, the texts in it, and when it was deleted
type OpenedItem = (String, BTreeSet<u32>, Option<DateTime<Utc>>);

pub struct Saved {
    pub data: BackupData,
    pub key: [u8; 32],
}

/// A device and the person at it
pub struct Home {
    pub name: String,
    pub device: Device,
    /// The texts on the screen that aren't saved
    pub on_screen: RefCell<BTreeSet<u32>>,
    /// The files that the open note had, and this device too, when it was opened
    pub files_open: RefCell<BTreeSet<String>>,
    /// It's in the middle of a sync, so that what it does comes in between
    pub is_syncing: Cell<bool>,
    pub has_restored: Cell<bool>,
    /// Its versions' texts, by what is stored of them. A name isn't enough: what version 1 has under one
    /// can go and be another text later, also as a device joins
    read: RefCell<HashMap<Vec<u8>, BTreeSet<u32>>>,
    /// The files that it had as it joined. One that no note names any more stays if the server isn't
    /// known to have it, as it may be the only copy
    pub files_of_before: RefCell<BTreeSet<String>>,
    /// What the history of each note had when somebody last looked
    histories_seen: RefCell<BTreeMap<String, BTreeSet<u32>>>,
    /// What unlocks this vault. Only a run that moves its account has any
    pub password: RefCell<String>,
    pub named: RefCell<Named>,
}

/// What the server has of a note
#[derive(Default)]
struct There {
    texts: BTreeSet<u32>,
    in_history: BTreeSet<u32>,
    versions: BTreeSet<String>,
    gone_at: Option<DateTime<Utc>>,
}

pub struct Household {
    account: RefCell<Rc<Account>>,
    pub homes: RefCell<Vec<Rc<Home>>>,
    pub dice: RefCell<Dice>,
    pub texts: RefCell<Texts>,
    pub saved: RefCell<Vec<Rc<Saved>>>,
    said: RefCell<Vec<String>>,
    there: RefCell<BTreeMap<String, There>>,
    /// Items that were opened, by kind, id and revision
    opened: RefCell<HashMap<Revision, OpenedItem>>,
    pub comebacks: RefCell<ComeBacks>,
    /// The last device doesn't sync before this many acts
    away_until: usize,
    acts: Cell<usize>,
    /// The server's answers get lost, to whatever device
    is_offline: Cell<bool>,
    names: Cell<usize>,
    /// Of an account that was synced with version 1 until somebody moves it, the key of all its devices
    master_key: Option<[u8; 32]>,
    moves_at: usize,
    /// The devices move the account themselves, and give it another key after so many acts
    is_moving: bool,
    replaced_at: [usize; 2],
    /// What the account's key is under
    pub account_password: RefCell<String>,
    /// A note of the account that no sealed one can have
    pub odd: RefCell<Option<Odd>>,
}

impl Home {
    fn new(name: String, account: &Account, master_key: Option<[u8; 32]>, password: Option<String>) -> Rc<Self> {
        let mut device = match master_key {
            Some(key) => {
                let device = Device::with_key(account.server.another(&account.on_server), key);
                connect(&device);
                // It syncs when this says so
                device.vault.borrow_mut().app.settings.sync_enabled = false;
                device
            }
            None => account.device(),
        };
        if password.is_some() {
            connect(&device);
            device.vault.borrow_mut().app.settings.sync_enabled = false;
        }
        // The program's own, so that a sync knows what is open, and the program what a sync changed
        device.link.gate = device.vault.borrow().app.sync_gate.clone();
        // A backup wants one, and with a real one each device would take longer than its run
        match &password {
            Some(password) => set_local_password(&device, password),
            None => EncryptionRepository::new(device.conn()).save_envelope(1, "AAAA", "{}", 1).unwrap(),
        }
        let named = Named { had: password.iter().cloned().collect(), ..Default::default() };
        Rc::new(Self { name, device, on_screen: RefCell::default(), files_open: RefCell::default(), is_syncing: Cell::default(), has_restored: Cell::default(), read: RefCell::default(), files_of_before: RefCell::default(), histories_seen: RefCell::default(), password: RefCell::new(password.unwrap_or_default()), named: RefCell::new(named) })
    }

    /// The texts in each note: in the note itself, its history, and the other side of a conflict
    pub fn texts_by_note(&self) -> BTreeMap<String, BTreeSet<u32>> {
        let mut texts = self.histories();
        for id in self.note_ids() {
            texts.entry(id.clone()).or_default().extend(self.texts_shown(&id));
        }
        texts
    }

    pub fn texts_shown(&self, id: &str) -> BTreeSet<u32> {
        let mut texts = numbers_in(&self.device.text(id));
        texts.extend(self.device.conflict_text(id).map(|text| numbers_in(&text)).unwrap_or_default());
        texts
    }

    pub fn histories(&self) -> BTreeMap<String, BTreeSet<u32>> {
        let mut stmt = self.device.conn().prepare_cached("SELECT version_key, note_id, CAST(content AS BLOB) FROM note_versions").unwrap();
        let versions: Vec<(String, String, Vec<u8>)> = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?))).unwrap().map(Result::unwrap).collect();
        let mut read = self.read.borrow_mut();
        let mut texts: BTreeMap<String, BTreeSet<u32>> = BTreeMap::new();
        for (key, note, stored) in versions {
            let numbers = read.entry(stored).or_insert_with(|| {
                numbers_in(&self.device.versions().get_version_with_key(&key, &self.device.key).unwrap().unwrap().content)
            });
            texts.entry(note).or_default().extend(numbers.iter());
        }
        texts
    }

    /// For as long as a device has a note, no text leaves that note's history there. There is no
    /// reason that excuses it: what else allows a text to go is about notes that went.
    pub fn look_at_histories(&self) {
        let (notes, now) = (self.note_ids(), self.histories());
        let before = self.histories_seen.replace(now.clone());
        for (note, texts) in before.iter().filter(|(note, _)| notes.contains(note)) {
            let lost: Vec<&u32> = texts.iter().filter(|text| !now.get(note).is_some_and(|now| now.contains(text))).collect();
            assert!(lost.is_empty(), "{lost:?} went from the history of {note} on {}", self.name);
        }
    }

    /// Those of a note that every device is to have
    pub fn versions_of(&self, note: &str) -> BTreeSet<String> {
        self.device.conn().prepare_cached("SELECT version_key FROM note_versions WHERE note_id = ?1 AND version_key NOT LIKE '%:local:%'").unwrap()
            .query_map([note], |row| row.get(0)).unwrap().map(Result::unwrap).collect()
    }

    /// Those that came while the note was gone here, and go into its history when it's back
    pub fn waiting_versions_of(&self, note: &str) -> BTreeSet<String> {
        self.device.conn().prepare_cached("SELECT id FROM waiting_versions WHERE note_id = ?1").unwrap()
            .query_map([note], |row| row.get(0)).unwrap().map(Result::unwrap).collect()
    }

    pub fn in_histories(&self) -> BTreeSet<InHistory> {
        self.histories().into_iter().flat_map(|(note, texts)| texts.into_iter().map(move |text| (note.clone(), text))).collect()
    }

    pub fn texts(&self) -> BTreeSet<u32> {
        self.texts_by_note().into_values().flatten().collect()
    }

    pub fn note_ids(&self) -> Vec<String> {
        self.device.conn().prepare_cached("SELECT id FROM notes ORDER BY created_at, id").unwrap()
            .query_map([], |row| row.get(0)).unwrap().map(Result::unwrap).collect()
    }

    /// What each note here is like, as far as its person can change it. A pin that is set and taken out
    /// again is a change too
    pub fn states(&self) -> BTreeMap<String, String> {
        self.note_ids().into_iter().map(|id| {
            let note = self.device.note(&id);
            let files: Vec<&str> = note.attachments.iter().map(|file| file.id.as_str()).collect();
            let state = format!(
                "{:?} {:?}", (&note.content_hash, note.needs_sync), (&note.content, &note.tags, files, &note.color, note.syntax_name(), note.word_wrap, note.pinned, note.archived, note.locked, note.deleted, note.modified_at),
            );
            (id, state)
        }).collect()
    }

    pub fn files(&self) -> BTreeSet<String> {
        self.device.files().list_ids().unwrap().into_iter().collect()
    }

    pub fn notes_of_later(&self) -> Vec<String> {
        self.note_ids().into_iter().filter(|id| self.device.note(id).modified_at > Utc::now()).collect()
    }

    pub fn conflicts(&self) -> Vec<String> {
        self.note_ids().into_iter().filter(|id| self.device.conflict(id).is_some()).collect()
    }

    pub fn has_joined(&self) -> bool {
        self.device.sealed().is_joined().unwrap()
    }

    pub fn is_note_open(&self) -> bool {
        matches!(self.device.vault.borrow().app.state, AppState::NoteView)
    }
}

impl Household {
    /// `is_old`: all of them have synced with version 1, until somebody moves the account. With `is_moving` that is one
    /// of them, and the account gets other keys too. Otherwise it's done in one stroke, or not at all
    pub fn new(seed: u64, is_old: bool, is_moving: bool) -> Rc<Self> {
        let account = Account::new();
        let master_key = is_old.then(|| *generate_sync_key());
        let mut dice = Dice(seed);
        let count = 2 + dice.throw(2);
        // In a quarter of the runs all of it happens to one note, and in some there are many
        let notes = [1, 3, 4, 14][match dice.throw(12) { 0..=2 => 0, 3..=6 => 1, 7..=10 => 2, _ => 3 }];
        let away_until = if dice.throw(3) == 0 { super::ACTS * 3 / 4 } else { 0 };
        let homes: Vec<_> = (1..=count).map(|number| Home::new(format!("device {number}"), &account, master_key, is_moving.then(first_password))).collect();
        let moves_at = if is_old { dice.throw(super::ACTS) } else { usize::MAX };
        let replaced_at = if is_moving { [dice.throw(super::ACTS), dice.throw(2 * super::ACTS)] } else { [usize::MAX; 2] };
        if is_old {
            account.server.store().old = Some(OldServer::default());
            account.server.vault(&account.on_server, |vault| vault.state = State::Legacy);
        }
        let household = Rc::new(Self {
            account: RefCell::new(Rc::new(account)), homes: RefCell::new(homes), dice: RefCell::new(dice), texts: RefCell::default(), saved: RefCell::default(),
            said: RefCell::new(vec![format!("seed {seed}: {count} devices, {notes} notes")]), there: RefCell::default(),
            opened: RefCell::default(), comebacks: RefCell::default(), away_until, acts: Cell::default(), is_offline: Cell::default(),
            names: Cell::new(count), master_key, moves_at, is_moving, replaced_at, account_password: RefCell::new(first_password()), odd: RefCell::default(),
        });
        match (is_moving, is_old) {
            (true, true) => household.wrap_old(&first_password()),
            (true, false) => wrap_for(&household.account(), &first_password(), 1),
            _ => {}
        }
        for number in 1..=notes {
            let (_, text) = household.texts.borrow_mut().new_text();
            household.homes()[0].device.write(&id(number), &text);
        }
        for home in household.homes() {
            household.sync(&home, false);
        }
        household
    }

    pub fn account(&self) -> Rc<Account> {
        self.account.borrow().clone()
    }

    pub fn set_account(&self, account: Account) {
        self.account.replace(Rc::new(account));
    }

    pub fn master_key(&self) -> [u8; 32] {
        self.master_key.unwrap()
    }

    pub fn homes(&self) -> Vec<Rc<Home>> {
        self.homes.borrow().clone()
    }

    pub fn throw(&self, sides: usize) -> usize {
        self.dice.borrow_mut().throw(sides)
    }

    pub fn pick<T: Clone>(&self, from: &[T]) -> Option<T> {
        (!from.is_empty()).then(|| from[self.throw(from.len())].clone())
    }

    pub fn say(&self, what: String) {
        self.said.borrow_mut().push(what);
    }

    pub fn story(&self) -> String {
        self.said.borrow().join("\n")
    }

    pub fn count(&self, what: &str) {
        self.texts.borrow_mut().count(what);
    }

    pub fn counts(&self) -> Counts {
        self.texts.borrow().counts()
    }

    // ------------------------------------------------------------ The server

    /// Open what has come there since the last look, which this device sent, and see what was
    /// deleted for good or came back.
    pub fn look_there(&self, home: &Home) {
        if self.is_moving && !self.is_in_version_1() {
            self.take_new_key();
        }
        let items = self.account().server.vault(&self.account().on_server, |vault| vault.all());
        let mut there: BTreeMap<String, There> = BTreeMap::new();
        let mut opened = self.opened.borrow_mut();
        for item in items.iter().filter(|item| item.kind != "search") {
            let name = (item.kind.clone(), item.id.clone(), item.rev.clone());
            let (note, texts, gone_at) = opened.entry(name).or_insert_with(|| match self.account().open(item).expect("everything there opens") {
                Body::Note(note) => (note.id, numbers_in(&note.content), None),
                Body::Version(version) => (version.note_id, numbers_in(&version.content), None),
                Body::Deletion(deletion) => (item.id.clone(), BTreeSet::new(), Some(deletion.deleted_at)),
                _ => (item.id.clone(), BTreeSet::new(), None),
            });
            let of_note = there.entry(note.clone()).or_default();
            of_note.texts.extend(texts.iter());
            of_note.gone_at = of_note.gone_at.or(*gone_at);
            if item.kind == "version" {
                of_note.versions.insert(item.id.clone());
                of_note.in_history.extend(texts.iter());
                self.texts.borrow_mut().was_in_history(note, texts.iter().copied());
            }
        }
        let before = self.there.replace(there);
        let was_gone = |note: &String| before.get(note).is_some_and(|before| before.gone_at.is_some());
        let back = self.there.borrow().iter().filter(|(note, now)| now.gone_at.is_none() && was_gone(note)).map(|(note, _)| note.clone()).collect();
        self.came_back(home, &back);
        for (note, gone_at) in self.there.borrow().iter().filter_map(|(note, now)| Some((note, now.gone_at?))) {
            self.comebacks.borrow_mut().ever_gone.insert(note.clone());
            if let Some(before) = before.get(note).filter(|before| before.gone_at.is_none()) {
                let mut all = self.texts.borrow_mut();
                let is_before = |texts: &BTreeSet<u32>| texts.iter().copied().filter(|text| all.is_before(note, *text, gone_at, &home.name)).collect::<Vec<_>>();
                let (texts, in_history) = (is_before(&before.texts), is_before(&before.in_history));
                all.allow(texts, Gone::DeletedUnseen);
                all.allow_in_history(in_history.into_iter().map(|text| (note.clone(), text)), Gone::DeletedUnseen);
            }
        }
    }

    pub fn versions_there(&self, note: &str) -> BTreeSet<String> {
        self.there.borrow().get(note).map(|there| there.versions.clone()).unwrap_or_default()
    }

    pub fn texts_there(&self) -> BTreeSet<u32> {
        if self.is_in_version_1() {
            return self.old_texts(true).into_iter().map(|(_, text)| text).collect();
        }
        self.there.borrow().values().flat_map(|note| note.texts.iter().copied()).collect()
    }

    fn in_histories_there(&self) -> BTreeSet<InHistory> {
        if self.is_in_version_1() {
            return self.old_texts(false);
        }
        self.there.borrow().iter().flat_map(|(note, there)| there.in_history.iter().map(|text| (note.clone(), *text))).collect()
    }

    pub fn files_there(&self) -> BTreeSet<String> {
        if self.is_in_version_1() {
            return self.account().server.store().old.as_ref().unwrap().blobs.keys().cloned().collect();
        }
        self.account().server.vault(&self.account().on_server, |vault| vault.blobs.keys().cloned().collect())
    }

    /// Whether anybody but this one has a text or a file
    fn elsewhere<T: Ord>(&self, home: &Rc<Home>, there: BTreeSet<T>, has: impl Fn(&Home) -> BTreeSet<T>) -> BTreeSet<T> {
        let others = self.homes().into_iter().filter(|other| !Rc::ptr_eq(other, home));
        others.flat_map(|other| has(&other)).chain(there).collect()
    }

    // ------------------------------------------------------------ What goes with a reason

    /// Delete for good, and see which texts and files only this device had.
    pub fn see_what_goes(self: &Rc<Self>, home: &Rc<Home>, act: impl FnOnce(&mut Vault)) {
        let (texts, histories, mut files) = (home.texts(), home.in_histories(), home.files());
        let named = || home.note_ids().into_iter().flat_map(|id| home.device.note(&id).attachments).map(|file| file.id).collect::<BTreeSet<_>>();
        files.extend(named().into_iter().filter(|file| self.is_file_of_odd(file)));
        home.device.act(act);
        let mut files_there = self.files_there();
        if self.is_in_version_1() {
            // Its server keeps a file that no note names any more, and nobody takes that along from there
            let homes = self.homes();
            let named: BTreeSet<String> = homes.iter().flat_map(|home| home.note_ids().into_iter().flat_map(|id| home.device.note(&id).attachments)).map(|file| file.id).collect();
            files_there.retain(|file| named.contains(file));
        }
        let files_elsewhere = self.elsewhere(home, files_there, Home::files);
        let files_here: BTreeSet<String> = home.files().into_iter().chain(named().into_iter().filter(|file| self.is_file_of_odd(file))).collect();
        // The texts are to go everywhere, sooner or later
        let mut gone = self.texts.borrow_mut();
        gone.allow(texts.difference(&home.texts()).copied(), Gone::DeletedForGood);
        gone.allow_in_history(histories.difference(&home.in_histories()).cloned(), Gone::DeletedForGood);
        let lost = files.into_iter().filter(|file| !files_here.contains(file) && !files_elsewhere.contains(file));
        gone.allow_files(lost, FileGone::DeletedForGood);
    }

    /// What a device has, but for the other side of a conflict from before it joins that the account's copy was
    /// built on: that goes as it joins. Whoever built on it has it, in version 1 in a history that isn't sent
    fn texts_to_stay(&self, home: &Home) -> BTreeSet<u32> {
        if self.is_in_version_1() || home.has_joined() {
            return home.texts();
        }
        let mut texts: BTreeSet<u32> = home.in_histories().into_iter().map(|(_, text)| text).collect();
        for id in home.note_ids() {
            let side = home.device.conflict(&id).and_then(|conflict| conflict.server_content_hash);
            let is_built_on = side.is_some_and(|side| self.account().note(&id).is_some_and(|there| there.hash_chain.contains(&side)));
            texts.extend(if is_built_on { numbers_in(&home.device.text(&id)) } else { home.texts_shown(&id) });
        }
        texts
    }

    /// A device is lost, with what only it had. Another takes its place: with a backup of it, or
    /// of another, or with nothing.
    pub fn lose(self: &Rc<Self>, home: &Rc<Home>) {
        let elsewhere = self.elsewhere(home, self.texts_there(), |other| self.texts_to_stay(other));
        let files_elsewhere = self.elsewhere(home, self.files_there(), Home::files);
        let histories_elsewhere = self.elsewhere(home, self.in_histories_there(), Home::in_histories);
        {
            let mut texts = self.texts.borrow_mut();
            texts.allow(home.texts().difference(&elsewhere).copied(), Gone::OnlyOnLostDevice);
            texts.allow(home.on_screen.take(), Gone::KilledUnsaved);
            texts.allow_in_history(home.in_histories().difference(&histories_elsewhere).cloned(), Gone::OnlyOnLostDevice);
            texts.allow_files(home.files().difference(&files_elsewhere).cloned(), FileGone::OnlyOnLostDevice);
        }
        self.allow_steps_of_conflicts(home);
        self.comebacks.borrow_mut().forget_deletions(home);
        self.names.set(self.names.get() + 1);
        // Somebody who installs it today joins with nothing from before
        let new = Home::new(format!("device {}", self.names.get()), &self.account(), self.master_key.filter(|_| self.is_in_version_1()), self.is_moving.then(|| self.account_password.borrow().clone()));
        new.device.clock.set(home.device.clock.get());
        let mut said = format!("{} is lost, {} takes its place", home.name, new.name);
        let backups = self.saved.borrow().clone();
        if let Some(saved) = self.pick(&backups).filter(|_| self.throw(4) > 0) {
            said.push_str(" with a backup");
            super::acts::restore(&new, &saved);
        }
        self.say(said);
        self.count("devices lost");
        let at = self.homes.borrow().iter().position(|other| Rc::ptr_eq(other, home)).unwrap();
        self.homes.borrow_mut()[at] = new;
    }

    /// The steps of a note that waits in a conflict are on the server, and the note as it was here never will be. So
    /// whoever deletes the note there takes them along, also with a deletion made before: it beats nothing later.
    fn allow_steps_of_conflicts(&self, home: &Rc<Home>) {
        if self.is_in_version_1() {
            return;
        }
        let elsewhere = self.elsewhere(home, BTreeSet::new(), Home::texts);
        for note in home.conflicts() {
            let head = self.account().note(&note).map(|note| numbers_in(&note.content)).unwrap_or_default();
            let in_others: BTreeSet<u32> = self.there.borrow().iter().filter(|(other, _)| **other != note).flat_map(|(_, there)| there.texts.clone()).collect();
            let only_steps: Vec<u32> = home.texts_by_note()[&note].iter().copied().filter(|text| ![&elsewhere, &head, &in_others].iter().any(|texts| texts.contains(text))).collect();
            let mut texts = self.texts.borrow_mut();
            texts.allow(only_steps.clone(), Gone::OnlyOnLostDevice);
            texts.allow_in_history(only_steps.into_iter().map(|text| (note.clone(), text)), Gone::OnlyOnLostDevice);
        }
    }

    // ------------------------------------------------------------ Syncing

    /// Somebody does something, or a device syncs.
    pub fn go_on(self: &Rc<Self>) {
        self.acts.set(self.acts.get() + 1);
        let is_old = self.is_in_version_1();
        if self.acts.get() > self.moves_at && is_old {
            self.move_it();
        } else if self.replaced_at.contains(&self.acts.get()) && !is_old {
            self.move_themselves();
        }
        if self.is_moving && self.throw(25) == 0 {
            let homes = self.homes();
            self.change_the_password(&homes[self.throw(homes.len())]);
        }
        let homes = self.homes();
        let home = &homes[self.throw(homes.len())];
        if self.throw(10) < 3 {
            self.sync(home, true);
        } else {
            self.act(home);
        }
    }

    pub fn is_away(&self, home: &Rc<Home>) -> bool {
        self.acts.get() < self.away_until && self.acts.get() > 0 && Rc::ptr_eq(home, self.homes.borrow().last().unwrap())
    }

    pub fn sync(self: &Rc<Self>, home: &Rc<Home>, is_random: bool) -> Option<SealedOutcome> {
        if self.is_away(home) {
            return None;
        }
        if self.is_in_version_1() {
            self.sync_as_ever(home, is_random);
            return None;
        }
        let kind = if is_random { self.throw(8) } else { 0 };
        let nth = self.throw(40);
        let is_busy = is_random && self.throw(3) == 0;
        self.say(format!("{} syncs{}{}", home.name, if is_busy { ", at work" } else { "" }, match kind {
            5 => format!(", cancelled at {nth}"),
            6 => format!(", killed at {nth}"),
            7 => format!(", without an answer from {} on", nth % 8),
            _ => String::new(),
        }));
        let before = home.texts();
        let was_in = home.has_joined();

        if kind == 7 {
            self.is_offline.set(true);
            let mut answered = 0;
            self.account().server.after(move |_, answer| {
                answered += 1;
                if answered > nth % 8 { Answer::lost() } else { answer }
            });
        }
        let is_killed = Rc::new(Cell::new(false));
        let (household, at_home, killed) = (self.clone(), home.clone(), is_killed.clone());
        let (mut passed, mut left) = (0, 3);
        Device::at_points(move |_| {
            passed += 1;
            if (kind == 5 || kind == 6) && passed > nth && !killed.replace(true) {
                at_home.device.link.cancelled.store(true, Ordering::SeqCst);
                if kind == 6 {
                    household.kill(&at_home);
                }
            }
            if is_busy && left > 0 && !killed.get() && household.throw(12) == 0 {
                left -= 1;
                household.act_during(&at_home);
            }
        });
        let was_syncing = home.is_syncing.replace(true);
        let begun = self.comebacks.borrow_mut().now();
        let outcome = self.sync_or_join(home);
        self.check_server_is_at_rest();
        home.is_syncing.set(was_syncing);
        Device::at_no_points();
        let may_stop = kind >= 5 || self.is_offline.get();
        if kind == 7 {
            self.account().server.behave();
            self.is_offline.set(false);
        }
        home.device.link.cancelled.store(false, Ordering::SeqCst);
        self.count("syncs");
        for seen in self.account().server.seen().iter().filter(|seen| seen.path.contains("/blobs/")) {
            self.say(format!("  {}", seen.line()));
        }
        self.look_there(home);
        self.look_at_gone(home);
        if !home.has_joined() {
            assert!(may_stop && (!was_in || self.is_moving));
            return Some(outcome);
        }
        self.check_outcome(home, &outcome, may_stop);
        if outcome.stopped.is_none() {
            self.comebacks.borrow_mut().has_synced(home, begun);
        }

        self.check_nothing_went(home, &before);
        for note in home.conflicts() {
            let side = home.device.conflict(&note).and_then(|conflict| conflict.server_content_hash);
            let chain = home.device.note(&note).hash_chain.unwrap_or_default();
            // A backup can have been built on the other side, and the conflict waits all the same
            let chain = if home.has_restored.get() { &chain[..chain.len().min(1)] } else { &chain };
            assert!(!side.is_some_and(|side| chain.contains(&side)), "{note} waits at {} in a conflict with what it's built on", home.name);
        }
        if self.is_moving {
            // What this device owes the key goes with its syncs
            self.look_at_password(home, None);
        }
        Some(outcome)
    }

    /// What a device had is here, or elsewhere, or there's a reason.
    pub fn check_nothing_went(&self, home: &Rc<Home>, before: &BTreeSet<u32>) {
        let after = home.texts();
        // Another device can have it in a note that waits in a conflict
        let elsewhere = self.elsewhere(home, self.texts_there(), Home::texts);
        for text in before.difference(&after) {
            let is_allowed = elsewhere.contains(text) || self.texts.borrow().is_allowed(*text);
            assert!(is_allowed, "text {text} went from {}", home.name);
        }
        for (note, texts) in home.histories() {
            self.texts.borrow_mut().was_in_history(&note, texts);
        }
    }

    // ------------------------------------------------------------ An account from before

    /// Nobody has moved it yet.
    pub fn is_in_version_1(&self) -> bool {
        self.account().server.store().old.as_ref().is_some_and(|old| !old.is_sealed)
    }

    fn old_texts(&self, has_notes: bool) -> BTreeSet<InHistory> {
        let key = self.master_key.unwrap();
        self.account().server.store().old.as_ref().unwrap().texts(&key, has_notes).into_iter()
            .flat_map(|(note, text)| numbers_in(&text).into_iter().map(move |number| (note.clone(), number))).collect()
    }

    /// A life that went on while the server still does something for a request that was stopped would be another
    /// one each time.
    pub fn check_server_is_at_rest(&self) {
        assert!(self.account().server.is_at_rest(), "the server still makes an answer that nobody waits for");
    }

    /// Today's sync. What that loses is seen when the account is moved.
    fn sync_as_ever(&self, home: &Home, is_random: bool) {
        let nth = is_random.then(|| self.throw(16)).filter(|nth| *nth < 4);
        self.say(format!("{} syncs as ever{}", home.name, nth.map(|nth| format!(", without an answer from {nth} on")).unwrap_or_default()));
        self.count("syncs of version 1");
        if let Some(nth) = nth {
            let mut answered = 0;
            self.account().server.after(move |_, answer| {
                answered += 1;
                if answered > nth { Answer::lost() } else { answer }
            });
        }
        self.account().server.seen();
        let Device { key, link, .. } = &home.device;
        let begun = self.comebacks.borrow_mut().now();
        let synced = sync_vault(home.device.conn(), &CryptoService::new(), key, false, &|_| {}, link, std::time::Instant::now());
        self.check_server_is_at_rest();
        self.account().server.behave();
        if synced.is_ok() {
            self.comebacks.borrow_mut().has_synced(home, begun);
        }
        assert!(nth.is_some() || synced.is_ok(), "{:?}", synced.err());
        assert!(self.account().server.seen().iter().all(|seen| seen.path.starts_with("/api/v1/")), "it hasn't joined");
        assert!(home.device.conn().query_row("SELECT NOT EXISTS (SELECT 1 FROM sealed_sync)", [], |row| row.get::<_, bool>(0)).unwrap());
        assert_eq!(home.count_of("notes WHERE brought = 1"), 0);
        if self.is_moving {
            // It goes on between the attempts to move
            self.excuse_version_1();
        }
    }

    fn move_it(self: &Rc<Self>) {
        if !self.is_moving {
            return self.move_account();
        }
        self.excuse_version_1();
        self.move_themselves();
    }

    /// What is nowhere by then was lost by version 1, and not by moving.
    fn excuse_version_1(&self) {
        let (mut texts, mut histories) = (self.texts_there(), self.in_histories_there());
        for home in &self.homes() {
            texts.extend(home.texts());
            texts.extend(home.on_screen.borrow().iter());
            histories.extend(home.in_histories());
        }
        self.texts.borrow_mut().was_lost_before(&texts, &histories);
    }

    /// Somebody moves it. What is nowhere by then was lost by version 1, and not by joining.
    fn move_account(&self) {
        self.say("the account is moved".to_string());
        let old = self.account().server.store().old.take();
        let mut old = old.unwrap();
        self.account().server.vault(&self.account().on_server, |vault| vault.state = State::Ready);
        old.move_into(&self.account(), &self.master_key.unwrap());
        self.account().server.store().old = Some(old);
        let homes = self.homes();
        self.look_there(&homes[0]);
        let (mut texts, mut histories) = (self.texts_there(), self.in_histories_there());
        for home in &homes {
            let of_home = home.histories();
            self.look_at_gone(home);
            texts.extend(home.texts());
            texts.extend(home.on_screen.borrow().iter());
            histories.extend(of_home.into_iter().flat_map(|(note, texts)| texts.into_iter().map(move |text| (note.clone(), text))));
        }
        self.texts.borrow_mut().was_lost_before(&texts, &histories);
    }

    /// A device that hasn't joined does, with whatever it holds.
    fn sync_or_join(&self, home: &Home) -> SealedOutcome {
        // During a sync that finds another key too
        let files = home.files();
        if home.has_joined() {
            let outcome = home.device.try_sync();
            if !self.is_moving || outcome.stopped.is_none_or(|stop| stop.reason != StopReason::NeedsKey) {
                return outcome;
            }
            self.count("joining for another key");
        }
        self.say(format!("{} joins", home.name));
        self.count("joining");
        home.files_of_before.borrow_mut().extend(files.into_iter().chain(home.files()));
        for (what, holds) in [
            ("an unsent note", "notes WHERE needs_sync = 1"), ("a conflict", "note_sync_metadata WHERE conflict_data IS NOT NULL"),
            ("a held deletion", "held_deletions"), ("a deletion to send", "note_deletions WHERE synced = 0"),
            ("a note deleted elsewhere", "notes WHERE deleted_elsewhere = 1"),
        ] {
            if home.count_of(holds) > 0 {
                self.count(&format!("joining with {what}"));
            }
        }
        let result = if self.is_moving { self.join_by_password(home) } else {
            let key = key_of(&self.account(), &home.device);
            joiner(&home.device, |joiner| join_with(joiner, &key, &mut |_, _| {}))
        };
        match result {
            JoinResult::Joined { sync, .. } => *sync,
            JoinResult::Stopped { stop, error, sync, is_in, .. } => {
                assert_eq!(is_in, home.has_joined());
                self.count(if sync.is_some() { "joining stopped in the account" } else { "joining stopped before it" });
                sync.map_or_else(|| SealedOutcome { stopped: Some(stop), error, ..Default::default() }, |sync| *sync)
            }
            other => panic!("{other:?}"),
        }
    }

    fn check_outcome(&self, home: &Home, outcome: &SealedOutcome, may_stop: bool) {
        let about = || format!("{}: {outcome:#?}", home.name);
        assert!(may_stop || outcome.stopped.is_none(), "{}", about());
        assert!(outcome.lost_by_server.is_empty(), "the server lost nothing: {}", about());
        assert!(outcome.unverified.is_empty() && outcome.held_back.is_empty() && outcome.nameless == 0, "{}", about());
        if let Some(stop) = outcome.stopped {
            self.say(format!("{} stopped: {:?}", home.name, stop.reason));
        }
    }

    /// During a sync of this one, it goes on, or another does something or syncs.
    pub fn act_during(self: &Rc<Self>, home: &Rc<Home>) {
        self.count("acts during a sync");
        self.say("  meanwhile".to_string());
        self.look_there(home);
        self.look_at_gone(home);
        let homes = self.homes();
        let other = &homes[self.throw(homes.len())];
        if Rc::ptr_eq(home, other) || self.throw(2) == 0 {
            self.act_but_sync(home);
        } else if self.throw(2) == 0 {
            self.sync(other, false);
        } else {
            self.act_but_sync(other);
        }
        self.say("  and it goes on".to_string());
    }

    /// The program ends with whatever was on the screen.
    pub fn kill(&self, home: &Home) {
        self.texts.borrow_mut().allow(home.on_screen.take(), Gone::KilledUnsaved);
        self.say(format!("{} is killed", home.name));
        self.count("programs killed");
        super::acts::start_again(home);
    }

    // ------------------------------------------------------------ Questions

    pub fn settle(&self, home: &Home, note: &str) {
        let choice = [Choice::Mine, Choice::Servers, Choice::Both][self.throw(3)];
        let sides = home.texts_shown(note);
        self.say(format!("{} keeps {choice:?} of {note}, {:?} and {:?}", home.name, home.device.text(note), home.device.conflict_text(note)));
        home.device.settle(note, choice);
        self.count("conflicts settled");
        let after = home.texts();
        assert!(after.is_superset(&sides), "{:?} went", sides.difference(&after).collect::<Vec<_>>());
    }

    pub fn answer(&self, home: &Home) {
        let does_delete = self.throw(2) == 0;
        self.say(format!("{} {} the deletions that wait", home.name, if does_delete { "takes" } else { "refuses" }));
        self.count("held deletions answered");
        if !does_delete {
            self.comebacks.borrow_mut().is_wanted_by(home);
        }
        home.device.act(|vault| {
            if does_delete { apply_held_deletions(&mut vault.app) } else { refuse_held_deletions(&mut vault.app) }.unwrap();
        });
    }

    pub fn finish(self: &Rc<Self>) {
        self.say("--- the end".to_string());
        self.acts.set(usize::MAX);
        if self.is_in_version_1() {
            self.move_it();
        }
        for home in self.homes() {
            self.see_changes(|| self.close(&home));
        }
        // Whoever has a question answers it, until there is none and nothing goes up any more
        for round in 0.. {
            assert!(round < 25, "there is no end to it");
            let mut is_done = true;
            for home in self.homes() {
                let outcome = self.sync(&home, false).unwrap();
                is_done &= outcome.pushed == 0 && outcome.pulled == 0;
                for note in home.conflicts() {
                    self.see_changes(|| self.settle(&home, &note));
                    is_done = false;
                }
                if home.device.notes().count_held_deletions().unwrap() > 0 {
                    self.answer(&home);
                    is_done = false;
                }
            }
            if is_done {
                break;
            }
        }
        if self.is_moving {
            self.check_passwords();
        }
        self.check_agreement();
    }
}

impl Home {
    /// Whether nothing of an item is known to the user as wrong
    pub fn count_of(&self, table: &str) -> i64 {
        self.device.conn().query_row(&format!("SELECT COUNT(*) FROM {table}"), params![], |row| row.get(0)).unwrap()
    }
}
