//! What isn't in step with the server and why: items from it that can't be verified, and items
//! of this device that it doesn't take. Both are kept, so that they can be shown, and neither
//! stops anything else.

use anyhow::Result;
use chrono::{DateTime, Duration, Utc};

use super::files::Unnamed;
use super::run::{Accused, Run, StopReason, SyncStopped};
use crate::repository::sealed::{HeldBackItem, ItemKind, UnverifiedItem, CONTRADICTION, NO_HEAD};
use crate::sealed_items::SealedItem;

/// The connection may be lost because the server closed it on a file that is too large, before
/// its answer could be read
const MAX_LOST_UPLOADS: u32 = 3;

const BAD_REQUEST: &str = "bad_request";

/// Whether an item that was refused is still to wait: it's as it was, and it isn't a day later
/// yet. The clock may have been put back since.
pub fn is_held_now(record: Option<&HeldBackItem>, token: Option<&str>, now: DateTime<Utc>) -> bool {
    record.is_some_and(|record| record.token.as_deref() == token && (now - record.refused_at).abs() < Duration::days(1))
}

impl Run<'_> {
    pub fn hold_back(&mut self, kind: ItemKind, id: &str, token: Option<&str>, reason: &str) -> Result<()> {
        self.store(|run| {
            if kind == ItemKind::File {
                run.sealed().forget_lost_uploads(id)?;
            }
            run.sealed().hold_back(kind, id, token, reason, run.now())
        })
    }

    /// A request got through, so the connection is there, and the uploads that were lost before
    /// it were lost for the files themselves. A file for which that happens three times in a row
    /// waits.
    pub fn got_through(&mut self) -> Result<()> {
        for (id, reason) in std::mem::take(&mut self.lost_uploads) {
            let lost = self.store(|run| run.sealed().count_lost_upload(&id))?;
            if lost >= MAX_LOST_UPLOADS {
                self.hold_back(ItemKind::File, &id, None, reason)?;
            }
        }
        Ok(())
    }

    /// An item from the server isn't what it says, or the server contradicts itself. Nothing of
    /// it is stored.
    pub fn report_unverified(&mut self, kind: ItemKind, id: &str, rev: Option<&str>, reason: &str) -> Result<()> {
        (self.log)(&format!("Sealed sync - {} {id} can't be verified: {reason}", kind.as_str()));
        self.store(|run| {
            if !run.sealed().report_unverified(kind, id, rev, reason)? {
                // Found out again by each sync
                run.outcome.unrecorded += 1;
            }
            Ok(())
        })
    }

    /// The same of what a pull brought, in the caller's transaction.
    pub fn record_unverified(&self, kind: ItemKind, id: &str, rev: Option<&str>, reason: &str) -> Result<()> {
        if !self.sealed().report_unverified(kind, id, rev, reason)? {
            self.sealed().count_unrecorded()?;
        }
        Ok(())
    }

    /// The same of an answer to a push. The item isn't pushed again in this sync.
    pub fn give_up(&mut self, kind: ItemKind, id: &str, rev: Option<&str>, reason: &str) -> Result<()> {
        self.given_up.insert((kind, id.to_string()));
        self.report_unverified(kind, id, rev, reason)
    }

    /// If an item is a version, have what is recorded of it say of which note, in the caller's
    /// transaction: a record goes with the note.
    pub fn name_note(&self, item: &SealedItem) -> Result<()> {
        match &item.note_id {
            Some(note_id) if item.kind == ItemKind::Version.as_str() => self.sealed().name_note_of_unverified(&item.id, note_id),
            _ => Ok(()),
        }
    }

    /// An item is in step again. This goes in the transaction that makes it so.
    pub fn clear_records(&self, kind: ItemKind, id: &str) -> Result<()> {
        self.sealed().forget_unverified(kind, id)?;
        self.sealed().release(kind, id)
    }

    /// The server called an item bad, by itself. That is held against the item only once the
    /// server takes something else: one that calls everything bad says nothing about any of it.
    pub fn accuse(&mut self, kind: ItemKind, id: &str, token: Option<&str>) -> Result<()> {
        self.given_up.insert((kind, id.to_string()));
        if self.makes_sense {
            return self.hold_back(kind, id, token, BAD_REQUEST);
        }
        self.accused.push(Accused { kind, id: id.to_string(), token: token.map(str::to_string) });
        Ok(())
    }

    /// The server took something, so what it calls bad is.
    pub fn hold_accused(&mut self) -> Result<()> {
        self.makes_sense = true;
        for Accused { kind, id, token } in std::mem::take(&mut self.accused) {
            self.hold_back(kind, &id, token.as_deref(), BAD_REQUEST)?;
        }
        Ok(())
    }

    /// It answered a pull. That isn't taking anything, so it's enough against one item, but not
    /// against several.
    pub fn pull_answered(&mut self) -> Result<()> {
        self.got_through()?;
        let accused = std::mem::take(&mut self.accused);
        if let [Accused { kind, id, token }] = accused.as_slice() {
            self.hold_back(*kind, id, token.as_deref(), BAD_REQUEST)?;
        }
        Ok(())
    }

    /// An error if the server took nothing of all that it was sent. Nothing is held back then.
    pub fn require_sense(&self) -> Result<()> {
        if self.accused.len() > 1 {
            return Err(SyncStopped::from(StopReason::UnreadableReply).into());
        }
        Ok(())
    }

    /// What the outcome of every sync lists, whatever it found itself. Records whose reason is
    /// gone go first: what the server refused is over once the item has nothing to send, and a
    /// file once it was sent or nothing names it. A copy that doesn't open is still there though,
    /// whatever this device has: that is over only when a good one comes.
    pub fn read_records(&mut self) -> Result<()> {
        let is_refusal = |item: &UnverifiedItem| {
            item.is_replaced || item.reason == NO_HEAD || item.reason == CONTRADICTION
        };
        let sealed = self.sealed();
        let (held_back, unverified, lost) = self.read(|| Ok((sealed.held_back()?, sealed.unverified()?, sealed.lost_uploads()?)))?;

        let kept: Vec<&str> = held_back.iter().filter(|item| item.kind == ItemKind::File).map(|item| item.id.as_str())
            .chain(lost.iter().map(String::as_str)).collect();
        let bad: Vec<&str> = unverified.iter().filter(|item| item.kind == ItemKind::File).map(|item| item.id.as_str()).collect();
        self.forget_files_that_are_over(&kept, &bad)?;
        for item in held_back.iter().filter(|item| item.kind != ItemKind::File) {
            if self.read(|| self.has_nothing_to_send(item.kind, &item.id))? {
                // It may have been changed since
                self.store(|run| if run.has_nothing_to_send(item.kind, &item.id)? { run.sealed().release(item.kind, &item.id) } else { Ok(()) })?;
            }
        }
        for item in unverified.iter().filter(|item| item.kind != ItemKind::File) {
            let is_over = |run: &Self| match item.kind {
                ItemKind::Version if run.is_note_gone(item)? => Ok(true),
                _ => Ok(is_refusal(item) && run.has_nothing_to_send(item.kind, &item.id)?),
            };
            if self.read(|| is_over(self))? {
                self.store(|run| if is_over(run)? { run.sealed().forget_unverified(item.kind, &item.id) } else { Ok(()) })?;
            }
        }

        let unrecorded;
        (self.outcome.held_back, self.outcome.unverified, unrecorded) =
            self.read(|| Ok((sealed.held_back()?, sealed.unverified()?, sealed.unrecorded()?)))?;
        self.outcome.unrecorded += unrecorded;
        Ok(())
    }

    /// Forget what was wrong with files that were sent since, are no longer here, or that nothing
    /// names. `kept` are those that didn't go up, and `bad` those that came as something else.
    fn forget_files_that_are_over(&mut self, kept: &[&str], bad: &[&str]) -> Result<()> {
        if kept.is_empty() && bad.is_empty() {
            return Ok(());
        }
        let unnamed = Unnamed::of(self, || Ok(kept.iter().chain(bad).map(|id| id.to_string()).collect()))?;
        let over = |run: &Self| -> Result<(Vec<String>, Vec<String>)> {
            let unnamed = unnamed.still(run)?;
            let is_unnamed = |id: &str| unnamed.is_some_and(|unnamed| unnamed.contains(id));
            let mut unkept = Vec::new();
            for id in kept {
                if is_unnamed(id) || run.files().is_pushed(id)? || !run.files().is_held(id)? {
                    unkept.push(id.to_string());
                }
            }
            Ok((unkept, bad.iter().filter(|id| is_unnamed(id)).map(|id| id.to_string()).collect()))
        };
        // Most syncs have nothing to forget, and needn't write
        if self.read(|| over(self))? == Default::default() {
            return Ok(());
        }
        self.store(|run| {
            let (kept, bad) = over(run)?;
            for id in kept {
                run.sealed().release(ItemKind::File, &id)?;
                run.sealed().forget_lost_uploads(&id)?;
            }
            bad.iter().try_for_each(|id| run.sealed().forget_unverified(ItemKind::File, id))
        })
    }

    /// Whether the note of a version is gone from the server, by all that this sync has heard, and
    /// so the version with it
    fn is_note_gone(&self, version: &UnverifiedItem) -> Result<bool> {
        let Some(note_id) = version.note_id.as_deref().filter(|_| self.outcome.has_pulled) else {
            return Ok(false);
        };
        let is_bad_too = self.sealed().unverified()?.iter().any(|item| item.kind == ItemKind::Note && item.id == note_id);
        Ok(!is_bad_too && (!self.notes().exists(note_id)? || self.notes().is_deleted_elsewhere(note_id)?))
    }

    fn has_nothing_to_send(&self, kind: ItemKind, id: &str) -> Result<bool> {
        Ok(match kind {
            // Those have their own rule
            ItemKind::File => false,
            ItemKind::Version => self.versions().held(id, self.key)?.is_none_or(|version| version.is_sent),
            ItemKind::Note => {
                let note = self.notes().held(id, self.key)?;
                !note.is_unsent
            }
            ItemKind::Search => match self.searches().held(id, self.key)? {
                Some(search) => !search.is_unsent,
                None => self.sealed().deletion(kind, id)?.is_none_or(|deletion| deletion.sent),
            },
        })
    }
}
