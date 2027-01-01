//! 15(a): a note that comes back after it was deleted for good. The server dropped its versions,
//! and whoever brings it back sends the ones that they have. What that leaves apart is recorded
//! here as it happens, for one version on one device each time:
//! - a device for which the note is gone passes over the versions that arrive for it, so it can lack
//!   those that it doesn't have then, until the full pull;
//! - a version that whoever brings the note back doesn't have stays with the devices that do.

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Utc};

use super::household::{Home, Household};
use super::texts::numbers_in;
use crate::repository::sealed::ItemKind;

/// The name of a device, and a version
type OnDevice = (String, String);

#[derive(Default)]
pub struct ComeBacks {
    /// Notes that were deleted for good at some time, wherever
    pub ever_gone: BTreeSet<String>,
    /// Counts what happens
    time: usize,
    /// When each note was last changed on each device
    changed: BTreeMap<String, BTreeMap<String, usize>>,
    /// When the last whole sync of each device began and ended
    synced: BTreeMap<String, (usize, usize)>,
    deleted: BTreeSet<String>,
    lacked: BTreeSet<OnDevice>,
    /// Those that came while the note was gone there
    waited: BTreeSet<OnDevice>,
    alone: BTreeSet<OnDevice>,
}

impl ComeBacks {
    /// Somebody did something with these notes here, or brought them back.
    fn are_changed(&mut self, home: &Home, notes: impl IntoIterator<Item = String>) {
        self.time += 1;
        for note in notes {
            self.deleted.remove(&note);
            self.changed.entry(note).or_default().insert(home.name.clone(), self.time);
        }
    }

    /// When a sync that begins now begins. Whatever is done from now on is later.
    pub fn now(&mut self) -> usize {
        self.time += 1;
        self.time
    }

    /// A sync went well, and this device has all that there is.
    pub fn has_synced(&mut self, home: &Home, begun: usize) {
        let ended = self.now();
        self.synced.insert(home.name.clone(), (begun, ended));
    }

    /// Somebody deletes a note for good who has heard of every change to it. Else one of those may
    /// beat the deletion.
    pub fn is_deleted(&mut self, home: &Home, note: &str) {
        let heard = self.synced.get(&home.name).map_or(0, |(begun, _)| *begun);
        let knows_all = self.changed.get(note).into_iter().flatten().filter(|(name, _)| **name != home.name).all(|(name, changed)| {
            self.synced.get(name).is_some_and(|(begun, ended)| changed <= begun && *ended <= heard)
        });
        if knows_all {
            self.deleted.insert(note.to_string());
        }
    }

    /// The user of this device refuses the deletions that wait for a yes.
    pub fn is_wanted_by(&mut self, home: &Home) {
        let held: Vec<String> = home.device.conn().prepare("SELECT id FROM held_deletions").unwrap()
            .query_map([], |row| row.get(0)).unwrap().map(Result::unwrap).collect();
        self.are_changed(home, held);
    }

    /// The deletions that only this device knows of go with it.
    pub fn forget_deletions(&mut self, home: &Home) {
        let waiting: BTreeSet<String> = home.device.conn().prepare("SELECT id FROM note_deletions WHERE synced = 0").unwrap()
            .query_map([], |row| row.get(0)).unwrap().map(Result::unwrap).collect();
        self.deleted.retain(|note| !waiting.contains(note));
    }

    /// Those that somebody deleted knowing all of them, and that nobody has touched since
    pub fn are_to_be_gone(&self) -> &BTreeSet<String> {
        &self.deleted
    }

    pub fn may_lack(&self, home: &Home, version: &str) -> bool {
        self.lacked.contains(&(home.name.clone(), version.to_string()))
    }

    pub fn may_be_alone_with(&self, home: &Home, version: &str) -> bool {
        self.alone.contains(&(home.name.clone(), version.to_string()))
    }
}

impl Household {
    /// Do something, and see which notes it changes, and which it deletes for good.
    pub fn see_changes<T>(&self, act: impl FnOnce() -> T) -> T {
        let before: BTreeMap<String, BTreeMap<String, String>> = self.homes().iter().map(|home| (home.name.clone(), home.states())).collect();
        let in_conflict: BTreeSet<OnDevice> = self.homes().iter()
            .flat_map(|home| home.conflicts().into_iter().map(|note| (home.name.clone(), note))).collect();
        // A file can say that a note is from after today. By the dates, which are all that counts until
        // a device joins, that is a change made after the deletion
        let of_later: BTreeSet<OnDevice> = self.homes().iter().filter(|home| !home.has_joined())
            .flat_map(|home| home.notes_of_later().into_iter().map(|note| (home.name.clone(), note))).collect();
        // What goes by itself is dated as it went into the bin. So until a device joins, by the dates again, a change
        // that came after that wins, and somebody else's putting it in the bin is one. The note stays there then
        let mut changed_at: BTreeMap<String, DateTime<Utc>> = BTreeMap::new();
        for home in self.homes() {
            for note in home.note_ids() {
                let at = home.device.note(&note).modified_at;
                changed_at.entry(note).and_modify(|last| *last = at.max(*last)).or_insert(at);
            }
        }
        let has_joined: BTreeSet<String> = self.homes().iter().filter(|home| home.has_joined()).map(|home| home.name.clone()).collect();
        let result = act();
        let mut comebacks = self.comebacks.borrow_mut();
        // One that takes another's place has what its backup has
        for home in self.homes() {
            let (before, after) = (before.get(&home.name).cloned().unwrap_or_default(), home.states());
            comebacks.are_changed(&home, after.iter().filter(|(note, state)| before.get(*note) != Some(*state)).map(|(note, _)| note.clone()));
            home.look_at_histories();
            for note in home.note_ids().iter().map(|id| home.device.note(id)) {
                numbers_in(&note.content).into_iter().for_each(|text| self.texts.borrow_mut().is_in_a_note_of(&note.id, text, note.modified_at));
            }
            // The other side of a conflict is no part of what its deletion names, so that stays.
            // Until it joins, a device tells nobody that the days of a note are over that came in the bin
            let is_told = |note: &str| [&in_conflict, &of_later].iter().all(|notes| !notes.contains(&(home.name.clone(), note.to_string()))) && home.count_of(&format!("note_deletions WHERE id = '{note}'")) > 0;
            let is_outdated = |note: &str| !has_joined.contains(&home.name) && changed_at.get(note).is_some_and(|changed| {
                let dated: String = home.device.conn().query_row("SELECT deleted_at FROM note_deletions WHERE id = ?1", [note], |row| row.get(0)).unwrap();
                DateTime::parse_from_rfc3339(&dated).unwrap() < *changed
            });
            for note in before.keys().filter(|note| !after.contains_key(*note) && is_told(note) && !is_outdated(note) && !self.has_unheard(&home, note)) {
                comebacks.is_deleted(&home, note);
            }
        }
        result
    }

    /// Whether another device has a change to this note that it hasn't sent. That it has synced since
    /// doesn't say that it did: version 1 can refuse a note, or find it in conflict, and go on. What goes up
    /// only because the server lacks it is no change, and gives way to a deletion.
    /// Nor does a device that is still to join hold what version 1's server has, if another put an older state in
    /// the bin there. What it sends as it joins is later than that one, and than the deletion of it.
    /// A note that is in a conflict as its device joins counts as unsent, whatever its marks say: ruling 88.
    fn has_unheard(&self, home: &Home, note: &str) -> bool {
        let deleted = home.device.sealed().deletion(ItemKind::Note, note).unwrap().and_then(|deletion| deletion.hash_chain).unwrap_or_default();
        self.homes().iter().filter(|other| other.name != home.name).any(|other| {
            let Some(held) = other.device.find(note) else { return false };
            let is_later = || held.hash_chain.iter().flatten().any(|token| deleted.contains(token)) && !held.content_hash.iter().any(|token| deleted.contains(token));
            let counts_as_unsent = !other.has_joined() && other.device.conflict(note).is_some();
            counts_as_unsent || held.needs_sync && !other.device.sealed().lacked_tokens(ItemKind::Note).unwrap().contains_key(note) || !other.has_joined() && is_later()
        })
    }

    /// This device has just brought these notes back to the server.
    pub fn came_back(&self, home: &Home, notes: &BTreeSet<String>) {
        let mut comebacks = self.comebacks.borrow_mut();
        for note in notes {
            // What had come before, and waits or waited here for the note, doesn't go up either
            let (there, here) = (self.versions_there(note), home.versions_of(note));
            let of_home = |version: &String| (home.name.clone(), version.clone());
            let (waited, sent): (BTreeSet<String>, BTreeSet<String>) = here.into_iter()
                .partition(|version| !there.contains(version) && comebacks.waited.contains(&of_home(version)));
            comebacks.alone.retain(|(_, version)| !sent.contains(version));
            comebacks.alone.extend(waited.into_iter().chain(home.waiting_versions_of(note)).map(|version| of_home(&version)));
            for other in self.homes().iter().filter(|other| other.name != home.name) {
                let theirs = other.versions_of(note).into_iter().chain(other.waiting_versions_of(note));
                comebacks.alone.extend(theirs.filter(|version| !sent.contains(version)).map(|version| (other.name.clone(), version)));
            }
        }
    }

    /// See which notes are gone for this device, and which of their versions it lacks.
    pub fn look_at_gone(&self, home: &Home) {
        home.look_at_histories();
        let mut comebacks = self.comebacks.borrow_mut();
        let homes = self.homes();
        for note in comebacks.ever_gone.clone() {
            let here = home.versions_of(&note);
            comebacks.waited.extend(home.waiting_versions_of(&note).into_iter().map(|version| (home.name.clone(), version)));
            comebacks.lacked.retain(|(name, version)| *name != home.name || !here.contains(version));
            if home.device.find(&note).is_some_and(|note| !note.deleted_elsewhere) {
                continue;
            }
            let everywhere = homes.iter().flat_map(|other| other.versions_of(&note)).chain(self.versions_there(&note));
            comebacks.lacked.extend(everywhere.filter(|version| !here.contains(version)).map(|version| (home.name.clone(), version)));
        }
    }
}
