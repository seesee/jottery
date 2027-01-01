//! Every text that was typed, and every file, each with a number of its own that is part of it.
//! One that is nowhere in the end needs a reason, and there are only these. Each is given when it
//! happens, by whoever sees it happen, to the texts that it's about and no others; a text that is
//! still somewhere needs none, so what is counted is what was really lost.

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Utc};

use super::Counts;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gone {
    /// It was on this person's screen, never saved, and they typed over it
    TypedOver,
    /// The same, and the program was killed
    KilledUnsaved,
    /// It was in a file, and the import left it out for what is newer here
    NeverStored,
    /// It was in a note, or its history, that this person deleted for good, or whose days in the
    /// bin were over
    DeletedForGood,
    /// It was on the server in a note that another device deleted for good: 15(b)
    DeletedUnseen,
    /// It was on no other device and not on the server, and the device was lost
    OnlyOnLostDevice,
    /// It was nowhere any more when the account was moved
    LostBefore,
}

/// Why a file is nowhere though something names it: 25(e)
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileGone {
    /// Its only copy went with a note that was deleted for good, before it was sent
    DeletedForGood,
    OnlyOnLostDevice,
    /// Its person took it out of a note again before it was sent, during a sync that had the note
    /// on its way, or after one that was cut off once it had sent that. Whoever replaces that state has a version that names it: 26(g)
    TakenOutWhileSent,
    /// Another client never got to sending it before the account was moved
    NeverSent,
}

/// A text in a note, or in its history
pub type InHistory = (String, u32);

#[derive(Default)]
pub struct Texts {
    typed: BTreeSet<u32>,
    typed_at: BTreeMap<u32, DateTime<Utc>>,
    /// What an imported note says of that, and the devices for whose deletions it counts. By the note too: a copy
    /// of it that somebody makes has a date of its own
    dated: BTreeMap<InHistory, (DateTime<Utc>, BTreeSet<String>)>,
    gone: BTreeMap<u32, Gone>,
    files_gone: BTreeMap<String, FileGone>,
    /// Every text that was in a note's history once
    in_history: BTreeSet<InHistory>,
    history_gone: BTreeMap<InHistory, Gone>,
    counts: Counts,
}

/// The numbers in a text, which can be more than one
pub fn numbers_in(text: &str) -> BTreeSet<u32> {
    text.split('\u{ab}').skip(1).filter_map(|rest| rest.split_once('\u{bb}')?.0.parse().ok()).collect()
}

impl Texts {
    /// A text that nobody has typed yet
    pub fn new_text(&mut self) -> (u32, String) {
        let number = self.typed.len() as u32 + 1;
        self.typed.insert(number);
        self.typed_at.insert(number, Utc::now());
        (number, format!("Text \u{ab}{number}\u{bb}"))
    }

    pub fn is_dated(&mut self, note: &str, number: u32, at: DateTime<Utc>, for_devices: BTreeSet<String>) {
        self.dated.insert((note.to_string(), number), (at, for_devices));
    }

    /// Whoever changes or keeps the note gives it another date than the file's
    pub fn is_in_a_note_of(&mut self, note: &str, number: u32, at: DateTime<Utc>) {
        if let Some((dated, _)) = self.dated.get_mut(&(note.to_string(), number)) {
            *dated = at.min(*dated);
        }
    }

    /// Whether a deletion of this note, made then by this device, can explain that a text has gone, which whoever made
    /// it never saw
    pub fn is_before(&self, note: &str, number: u32, deleted_at: DateTime<Utc>, device: &str) -> bool {
        let dated = self.dated.get(&(note.to_string(), number)).filter(|(_, devices)| devices.contains(device)).map(|(at, _)| at);
        *dated.unwrap_or(&self.typed_at[&number]) <= deleted_at
    }

    pub fn allow(&mut self, texts: impl IntoIterator<Item = u32>, gone: Gone) {
        for number in texts {
            self.gone.entry(number).or_insert(gone);
        }
    }

    /// The history of a note went, where the texts themselves can be elsewhere still.
    pub fn allow_in_history(&mut self, texts: impl IntoIterator<Item = InHistory>, gone: Gone) {
        for text in texts {
            self.history_gone.entry(text).or_insert(gone);
        }
    }

    /// Whatever isn't among these went while the account was synced with version 1.
    pub fn was_lost_before(&mut self, somewhere: &BTreeSet<u32>, in_histories: &BTreeSet<InHistory>) {
        self.allow(self.typed.difference(somewhere).copied().collect::<Vec<_>>(), Gone::LostBefore);
        self.allow_in_history(self.in_history.difference(in_histories).cloned().collect::<Vec<_>>(), Gone::LostBefore);
    }

    pub fn allow_files(&mut self, files: impl IntoIterator<Item = String>, gone: FileGone) {
        for file in files {
            self.files_gone.entry(file).or_insert(gone);
        }
    }

    pub fn is_allowed(&self, number: u32) -> bool {
        self.gone.contains_key(&number)
    }

    pub fn was_in_history(&mut self, note: &str, numbers: impl IntoIterator<Item = u32>) {
        self.in_history.extend(numbers.into_iter().map(|number| (note.to_string(), number)));
    }

    pub fn count(&mut self, what: &str) {
        *self.counts.entry(what.to_string()).or_default() += 1;
    }

    pub fn counts(&self) -> Counts {
        self.counts.clone()
    }

    /// What nobody has any more, and why. Fails for one without a reason.
    pub fn check(&mut self, somewhere: &BTreeSet<u32>, in_histories: &BTreeSet<InHistory>, files_missing: &BTreeSet<String>) -> Result<(), String> {
        for number in self.typed.difference(somewhere).copied().collect::<Vec<_>>() {
            let gone = self.gone.get(&number).ok_or_else(|| format!("text {number} is lost"))?;
            self.count_allowed(format!("text: {gone:?}"));
        }
        for lost in self.in_history.difference(in_histories).cloned().collect::<Vec<_>>() {
            let gone = self.history_gone.get(&lost).ok_or_else(|| format!("text {} was in the history of {}, and is in none now", lost.1, lost.0))?;
            self.count_allowed(format!("history: {gone:?}"));
        }
        for file in files_missing {
            let gone = self.files_gone.get(file).ok_or_else(|| format!("nobody has the file {file}"))?;
            self.count_allowed(format!("file: {gone:?}"));
        }
        Ok(())
    }

    pub fn count_allowed(&mut self, what: String) {
        self.count(&format!("ALLOWED {what}"));
    }
}
