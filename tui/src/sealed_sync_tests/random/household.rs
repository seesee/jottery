//! The devices of a run, what is known of them and of the server, and how they sync.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::rc::Rc;
use std::sync::atomic::Ordering;

use rusqlite::params;

use super::comebacks::ComeBacks;
use super::texts::{numbers_in, FileGone, Gone, InHistory, Texts};
use super::{Counts, Dice};
use crate::backup::BackupData;
use crate::change_tests::vault::{Choice, Vault};
use crate::repository::encryption::EncryptionRepository;
use crate::sealed_body::Body;
use crate::sealed_sync::run::SealedOutcome;
use crate::sealed_sync_tests::device::{id, Account, Device};
use crate::sealed_sync_tests::server::Answer;
use crate::ui::operations::sync::{apply_held_deletions, refuse_held_deletions};
use crate::ui::state::AppState;

/// The kind, id and revision of an item
type Revision = (String, String, String);
/// The note that it's of, and the texts in it
type OpenedItem = (String, BTreeSet<u32>);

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
    /// Its versions' texts, which don't change
    read: RefCell<HashMap<String, BTreeSet<u32>>>,
}

/// What the server has of a note
#[derive(Default)]
struct There {
    texts: BTreeSet<u32>,
    in_history: BTreeSet<u32>,
    versions: BTreeSet<String>,
    is_gone: bool,
}

pub struct Household {
    pub account: Account,
    pub homes: RefCell<Vec<Rc<Home>>>,
    pub dice: RefCell<Dice>,
    pub texts: RefCell<Texts>,
    pub saved: RefCell<Vec<Rc<Saved>>>,
    said: RefCell<Vec<String>>,
    there: RefCell<BTreeMap<String, There>>,
    /// Items that were opened, by kind, id and revision
    opened: RefCell<HashMap<Revision, OpenedItem>>,
    pub comebacks: RefCell<ComeBacks>,
    /// Whether a device was replaced by a backup of it: 26(f)
    pub has_replaced: Cell<bool>,
    /// The last device doesn't sync before this many acts
    away_until: usize,
    acts: Cell<usize>,
    /// The server's answers get lost, to whatever device
    is_offline: Cell<bool>,
    names: Cell<usize>,
}

impl Home {
    fn new(name: String, account: &Account) -> Rc<Self> {
        let mut device = account.device();
        // The program's own, so that a sync knows what is open, and the program what a sync changed
        device.link.gate = device.vault.borrow().app.sync_gate.clone();
        // A backup wants one, and with a real one each device would take longer than its run
        EncryptionRepository::new(device.conn()).save_envelope(1, "AAAA", "{}", 1).unwrap();
        Rc::new(Self { name, device, on_screen: RefCell::default(), files_open: RefCell::default(), is_syncing: Cell::default(), read: RefCell::default() })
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
        let mut stmt = self.device.conn().prepare_cached("SELECT version_key, note_id FROM note_versions").unwrap();
        let versions: Vec<(String, String)> = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?))).unwrap().map(Result::unwrap).collect();
        let mut read = self.read.borrow_mut();
        let mut texts: BTreeMap<String, BTreeSet<u32>> = BTreeMap::new();
        for (key, note) in versions {
            let numbers = read.entry(key).or_insert_with_key(|key| {
                numbers_in(&self.device.versions().get_version_with_key(key, &self.device.key).unwrap().unwrap().content)
            });
            texts.entry(note).or_default().extend(numbers.iter());
        }
        texts
    }

    /// Those of a note that every device is to have
    pub fn versions_of(&self, note: &str) -> BTreeSet<String> {
        self.device.conn().prepare_cached("SELECT version_key FROM note_versions WHERE note_id = ?1 AND version_key NOT LIKE '%:local:%'").unwrap()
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

    pub fn files(&self) -> BTreeSet<String> {
        self.device.files().list_ids().unwrap().into_iter().collect()
    }

    pub fn conflicts(&self) -> Vec<String> {
        self.note_ids().into_iter().filter(|id| self.device.conflict(id).is_some()).collect()
    }

    pub fn is_note_open(&self) -> bool {
        matches!(self.device.vault.borrow().app.state, AppState::NoteView)
    }
}

impl Household {
    pub fn new(seed: u64) -> Rc<Self> {
        let account = Account::new();
        let mut dice = Dice(seed);
        let count = 2 + dice.throw(2);
        // In a quarter of the runs all of it happens to one note, and in some there are many
        let notes = [1, 3, 4, 14][match dice.throw(12) { 0..=2 => 0, 3..=6 => 1, 7..=10 => 2, _ => 3 }];
        let away_until = if dice.throw(3) == 0 { super::ACTS * 3 / 4 } else { 0 };
        let homes: Vec<_> = (1..=count).map(|number| Home::new(format!("device {number}"), &account)).collect();
        let household = Rc::new(Self {
            account, homes: RefCell::new(homes), dice: RefCell::new(dice), texts: RefCell::default(), saved: RefCell::default(),
            said: RefCell::new(vec![format!("seed {seed}: {count} devices, {notes} notes")]), there: RefCell::default(),
            opened: RefCell::default(), comebacks: RefCell::default(), has_replaced: Cell::default(), away_until, acts: Cell::default(), is_offline: Cell::default(),
            names: Cell::new(count),
        });
        for number in 1..=notes {
            let (_, text) = household.texts.borrow_mut().new_text();
            household.homes()[0].device.write(&id(number), &text);
        }
        for home in household.homes() {
            household.sync(&home, false);
        }
        household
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
    fn look_there(&self, home: &Home) {
        let items = self.account.server.vault(&self.account.on_server, |vault| vault.all());
        let mut there: BTreeMap<String, There> = BTreeMap::new();
        let mut opened = self.opened.borrow_mut();
        for item in items.iter().filter(|item| item.kind != "search") {
            let name = (item.kind.clone(), item.id.clone(), item.rev.clone());
            let (note, texts) = opened.entry(name).or_insert_with(|| match self.account.open(item).expect("everything there opens") {
                Body::Note(note) => (note.id, numbers_in(&note.content)),
                Body::Version(version) => (version.note_id, numbers_in(&version.content)),
                _ => (item.id.clone(), BTreeSet::new()),
            });
            let of_note = there.entry(note.clone()).or_default();
            of_note.texts.extend(texts.iter());
            of_note.is_gone |= item.gone;
            if item.kind == "version" {
                of_note.versions.insert(item.id.clone());
                of_note.in_history.extend(texts.iter());
                self.texts.borrow_mut().was_in_history(note, texts.iter().copied());
            }
        }
        let before = self.there.replace(there);
        let was_gone = |note: &String| before.get(note).is_some_and(|before| before.is_gone);
        let back = self.there.borrow().iter().filter(|(note, now)| !now.is_gone && was_gone(note)).map(|(note, _)| note.clone()).collect();
        self.came_back(home, &back);
        for (note, _) in self.there.borrow().iter().filter(|(_, now)| now.is_gone) {
            self.comebacks.borrow_mut().ever_gone.insert(note.clone());
            if let Some(before) = before.get(note).filter(|before| !before.is_gone) {
                self.texts.borrow_mut().allow(before.texts.iter().copied(), Gone::DeletedUnseen);
                self.texts.borrow_mut().allow_in_history(before.in_history.iter().map(|text| (note.clone(), *text)), Gone::DeletedUnseen);
            }
        }
    }

    pub fn versions_there(&self, note: &str) -> BTreeSet<String> {
        self.there.borrow().get(note).map(|there| there.versions.clone()).unwrap_or_default()
    }

    pub fn texts_there(&self) -> BTreeSet<u32> {
        self.there.borrow().values().flat_map(|note| note.texts.iter().copied()).collect()
    }

    fn in_histories_there(&self) -> BTreeSet<InHistory> {
        self.there.borrow().iter().flat_map(|(note, there)| there.in_history.iter().map(|text| (note.clone(), *text))).collect()
    }

    /// The texts that are in a history somewhere, which nothing but a deletion takes away
    fn texts_in_histories(&self) -> BTreeSet<u32> {
        self.homes().iter().flat_map(|home| home.histories().into_values().flatten()).collect()
    }

    pub fn files_there(&self) -> BTreeSet<String> {
        self.account.server.vault(&self.account.on_server, |vault| vault.blobs.keys().cloned().collect())
    }

    /// Whether anybody but this one has a text or a file
    fn elsewhere<T: Ord>(&self, home: &Rc<Home>, there: BTreeSet<T>, has: impl Fn(&Home) -> BTreeSet<T>) -> BTreeSet<T> {
        let others = self.homes().into_iter().filter(|other| !Rc::ptr_eq(other, home));
        others.flat_map(|other| has(&other)).chain(there).collect()
    }

    // ------------------------------------------------------------ What goes with a reason

    /// Do something that may be the end of texts and files, and see which only this device had.
    pub fn may_lose(self: &Rc<Self>, home: &Rc<Home>, gone: Gone, file_gone: Option<FileGone>, act: impl FnOnce(&mut Vault)) {
        let (before, histories, files) = (home.texts_by_note(), home.in_histories(), home.files());
        home.device.act(act);
        let (after, files_after) = (home.texts(), home.files());
        let lost: BTreeSet<u32> = before.into_values().flatten().filter(|text| !after.contains(text)).collect();
        match gone {
            // They are to go everywhere, sooner or later
            Gone::DeletedForGood => {
                self.texts.borrow_mut().allow(lost, gone);
                self.texts.borrow_mut().allow_in_history(histories.difference(&home.in_histories()).cloned(), gone);
            }
            // What another device has it takes from the server as well, but for what is in a history
            _ => {
                let kept = self.texts_in_histories();
                let mut texts = self.texts.borrow_mut();
                texts.allow(lost.difference(&kept).copied(), gone);
                texts.is_only_in_histories(lost.intersection(&kept).copied());
            }
        }
        if let Some(file_gone) = file_gone {
            let elsewhere = self.elsewhere(home, self.files_there(), Home::files);
            let lost = files.into_iter().filter(|file| !files_after.contains(file) && !elsewhere.contains(file));
            self.texts.borrow_mut().allow_files(lost, file_gone);
        }
    }

    /// A device is lost, with what only it had. Another takes its place: with a backup of it, or
    /// of another, or with nothing.
    pub fn lose(self: &Rc<Self>, home: &Rc<Home>) {
        let elsewhere = self.elsewhere(home, self.texts_there(), Home::texts);
        let files_elsewhere = self.elsewhere(home, self.files_there(), Home::files);
        let histories_elsewhere = self.elsewhere(home, self.in_histories_there(), Home::in_histories);
        {
            let mut texts = self.texts.borrow_mut();
            texts.allow(home.texts().difference(&elsewhere).copied(), Gone::OnlyOnLostDevice);
            // The server's copy, or another's, is about to go as well
            let in_histories = home.in_histories().into_iter().filter(|text| !histories_elsewhere.contains(text)).map(|(_, text)| text);
            let replaced = in_histories.filter(|text| texts.was_replaced(*text)).collect::<Vec<_>>();
            texts.allow(replaced, Gone::OnlyOnLostDevice);
            texts.allow(home.on_screen.take(), Gone::KilledUnsaved);
            texts.allow_in_history(home.in_histories().difference(&histories_elsewhere).cloned(), Gone::OnlyOnLostDevice);
            texts.allow_files(home.files().difference(&files_elsewhere).cloned(), FileGone::OnlyOnLostDevice);
        }
        self.names.set(self.names.get() + 1);
        let new = Home::new(format!("device {}", self.names.get()), &self.account);
        new.device.clock.set(home.device.clock.get());
        let mut said = format!("{} is lost, {} takes its place", home.name, new.name);
        let backups = self.saved.borrow().clone();
        if let Some(saved) = self.pick(&backups).filter(|_| self.throw(4) > 0) {
            said.push_str(" with a backup");
            super::acts::restore(&new, &saved);
            self.has_replaced.set(true);
        }
        self.say(said);
        self.count("devices lost");
        let at = self.homes.borrow().iter().position(|other| Rc::ptr_eq(other, home)).unwrap();
        self.homes.borrow_mut()[at] = new;
    }

    // ------------------------------------------------------------ Syncing

    /// Somebody does something, or a device syncs.
    pub fn go_on(self: &Rc<Self>) {
        self.acts.set(self.acts.get() + 1);
        let homes = self.homes();
        let home = &homes[self.throw(homes.len())];
        if self.throw(10) < 3 {
            self.sync(home, true);
        } else {
            self.act(home);
        }
    }

    fn is_away(&self, home: &Rc<Home>) -> bool {
        self.acts.get() < self.away_until && self.acts.get() > 0 && Rc::ptr_eq(home, self.homes.borrow().last().unwrap())
    }

    pub fn sync(self: &Rc<Self>, home: &Rc<Home>, is_random: bool) -> Option<SealedOutcome> {
        if self.is_away(home) {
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

        if kind == 7 {
            self.is_offline.set(true);
            let mut answered = 0;
            self.account.server.after(move |_, answer| {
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
        let outcome = home.device.try_sync();
        home.is_syncing.set(was_syncing);
        Device::at_no_points();
        let may_stop = kind >= 5 || self.is_offline.get();
        if kind == 7 {
            self.account.server.behave();
            self.is_offline.set(false);
        }
        home.device.link.cancelled.store(false, Ordering::SeqCst);
        self.count("syncs");
        for seen in self.account.server.seen().iter().filter(|seen| seen.path.contains("/blobs/")) {
            self.say(format!("  {}", seen.line()));
        }
        self.look_there(home);
        self.look_at_gone(home);
        self.check_outcome(home, &outcome, may_stop);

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
        Some(outcome)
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
    fn act_during(self: &Rc<Self>, home: &Rc<Home>) {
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
        home.device.act(|vault| {
            if does_delete { apply_held_deletions(&mut vault.app) } else { refuse_held_deletions(&mut vault.app) }.unwrap();
        });
    }

    pub fn finish(self: &Rc<Self>) {
        self.say("--- the end".to_string());
        self.acts.set(usize::MAX);
        for home in self.homes() {
            self.close(&home);
        }
        // Whoever has a question answers it, until there is none and nothing goes up any more
        for round in 0.. {
            assert!(round < 25, "there is no end to it");
            let mut is_done = true;
            for home in self.homes() {
                let outcome = self.sync(&home, false).unwrap();
                is_done &= outcome.pushed == 0 && outcome.pulled == 0;
                for note in home.conflicts() {
                    self.settle(&home, &note);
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
        self.check_agreement();
    }
}

impl Home {
    /// Whether nothing of an item is known to the user as wrong
    pub fn count_of(&self, table: &str) -> i64 {
        self.device.conn().query_row(&format!("SELECT COUNT(*) FROM {table}"), params![], |row| row.get(0)).unwrap()
    }
}
