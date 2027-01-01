//! 15(a): a note that comes back after it was deleted for good. The server dropped its versions,
//! and whoever brings it back sends the ones that they have. What that leaves apart is recorded
//! here as it happens, for one version on one device each time:
//! - a device for which the note is gone passes over the versions that arrive for it, so it can lack
//!   those that it doesn't have then, until the full pull;
//! - a version that whoever brings the note back doesn't have stays with the devices that do.

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Utc};

use super::household::{Home, Household};
use crate::models::Note;
use crate::sealed_body::NoteBody;

/// The name of a device, and a version
type OnDevice = (String, String);

#[derive(Default)]
pub struct ComeBacks {
    /// Notes that were deleted for good at some time, wherever
    pub ever_gone: BTreeSet<String>,
    /// All that a note had been, as far as the device knew that deleted it for good, and when. As
    /// that it may not be back
    deleted_as: BTreeMap<String, (BTreeSet<String>, DateTime<Utc>)>,
    lacked: BTreeSet<OnDevice>,
    alone: BTreeSet<OnDevice>,
}

impl ComeBacks {
    pub fn are_deleted(&mut self, home: &Home, notes: &[Note]) {
        for note in notes {
            let chain = note.hash_chain.iter().flatten().chain(&note.content_hash).cloned().collect();
            self.deleted_as.insert(note.id.clone(), (chain, home.device.clock.get().max(Utc::now())));
        }
    }

    /// The user wants it all the same.
    pub fn is_wanted(&mut self, note: &str) {
        self.deleted_as.remove(note);
    }

    /// The deletions that only this device knows of go with it, or a backup brings their notes back.
    pub fn forget_deletions(&mut self, home: &Home) {
        let waiting: BTreeSet<String> = home.device.conn().prepare("SELECT id FROM note_deletions WHERE synced = 0").unwrap()
            .query_map([], |row| row.get(0)).unwrap().map(Result::unwrap).collect();
        self.deleted_as.retain(|note, _| !waiting.contains(note));
    }

    /// Whether a note that the server has is one that somebody deleted for good, and that nobody has
    /// changed since, nor taken out of the bin
    pub fn is_brought_back(&self, note: &NoteBody) -> bool {
        self.deleted_as.get(&note.id).is_some_and(|(chain, at)| !note.deleted && chain.contains(&note.content_hash) && note.modified_at <= *at)
    }

    pub fn may_lack(&self, home: &Home, version: &str) -> bool {
        self.lacked.contains(&(home.name.clone(), version.to_string()))
    }

    pub fn may_be_alone_with(&self, home: &Home, version: &str) -> bool {
        self.alone.contains(&(home.name.clone(), version.to_string()))
    }
}

impl Household {
    /// This device has just brought these notes back to the server.
    pub fn came_back(&self, home: &Home, notes: &BTreeSet<String>) {
        let mut comebacks = self.comebacks.borrow_mut();
        for note in notes {
            let sent = home.versions_of(note);
            comebacks.alone.retain(|(_, version)| !sent.contains(version));
            for other in self.homes().iter().filter(|other| other.name != home.name) {
                let theirs = other.versions_of(note).into_iter().chain(other.waiting_versions_of(note));
                comebacks.alone.extend(theirs.filter(|version| !sent.contains(version)).map(|version| (other.name.clone(), version)));
            }
        }
    }

    /// See which notes are gone for this device, and which of their versions it lacks.
    pub fn look_at_gone(&self, home: &Home) {
        let mut comebacks = self.comebacks.borrow_mut();
        let homes = self.homes();
        for note in comebacks.ever_gone.clone() {
            let here = home.versions_of(&note);
            comebacks.lacked.retain(|(name, version)| *name != home.name || !here.contains(version));
            if home.device.find(&note).is_some_and(|note| !note.deleted_elsewhere) {
                continue;
            }
            let everywhere = homes.iter().flat_map(|other| other.versions_of(&note)).chain(self.versions_there(&note));
            comebacks.lacked.extend(everywhere.filter(|version| !here.contains(version)).map(|version| (home.name.clone(), version)));
        }
    }
}
