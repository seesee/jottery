//! Every change to a synced note that's made on this device is stored here. A new note goes
//! through [`NoteRepository::create`], and saved searches have their own two functions, both
//! of which use what's here. `change_tests/guard.rs` lists the few other places that write
//! these tables, and fails if there's a new one.
//!
//! Until this device joins a sealed account, a change stores what it always did. Once it
//! has, each state of an item has a random token where its hash was, and:
//! - a change that alters nothing in the item's sealed body stores nothing;
//! - any other makes a new token, on top of the item's chain (`crate::chain`).
//!
//! Whether it has joined is read in the transaction that stores the change.

use std::collections::HashMap;

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use rusqlite::{params, OptionalExtension, ToSql};

use super::sealed::{read_extra, ItemKind, SealedSyncRepository, StoredDeletion};
use super::sync::SyncRepository;
use super::{atomically, NoteRepository, NoteVersionRepository, VersionReason};
use crate::chain::{extend_chain, place_on, repair_chain, ChainItem, Revision};
use crate::crypto::sealed::new_token;
use crate::models::sync::{ConflictData, SyncStatus};
use crate::models::{Attachment, Note, SyntaxLanguage, UnknownFields};
use crate::sealed_body::{date_for_token, AttachmentBody};
use crate::sealed_items::join_files;
use crate::sealed_sync::run::{pass, Point};

use super::note::date_to_outlast;

/// Whether a change puts the note as it was into history first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum History {
    Unchanged,
    /// Dated when the note last synced
    KeepAsSynced,
    /// Dated now
    KeepAsOfNow,
    /// The same, for a file that replaces the note: all that a history keeps counts, and not only
    /// the text
    KeepReplaced,
}

/// What a revision is made on, as an item's row has it.
#[derive(Debug, Default)]
pub(super) struct Standing {
    pub content_hash: Option<String>,
    pub parent_hash: Option<String>,
    pub hash_chain: Option<Vec<String>>,
    pub accepted_token: Option<String>,
}

impl Standing {
    pub fn item(&self) -> ChainItem<'_> {
        ChainItem {
            content_hash: self.content_hash.as_deref(),
            parent_hash: self.parent_hash.as_deref(),
            hash_chain: self.hash_chain.as_deref(),
            accepted_token: self.accepted_token.as_deref(),
        }
    }

    pub fn next(&self) -> Revision {
        extend_chain(&self.item(), &new_token())
    }

    /// Fill in what an item may lack: its own token if it's from before there were hashes,
    /// and what a server accepted, which for one with nothing unsent is the same.
    pub fn completed(mut self, is_unsent: bool, legacy: impl FnOnce() -> Result<String>) -> Result<Self> {
        self.content_hash = self.content_hash.filter(|hash| !hash.is_empty());
        if self.content_hash.is_none() {
            self.content_hash = Some(legacy()?);
        }
        if self.accepted_token.is_none() && !is_unsent {
            self.accepted_token = self.content_hash.clone();
        }
        Ok(self)
    }
}

pub(super) fn give(note: &mut Note, revision: Revision, accepted_token: Option<String>) {
    note.content_hash = Some(revision.content_hash);
    note.parent_hash = revision.parent_hash;
    note.hash_chain = Some(revision.hash_chain);
    note.accepted_token = accepted_token;
    note.needs_sync = true;
    note.only_binned = false;
}

/// What a file is, without its thumbnail, which isn't sent.
fn files(attachments: &[Attachment]) -> impl Iterator<Item = (&str, &str, &str, i64)> {
    attachments.iter().map(|file| (file.id.as_str(), file.filename.as_str(), file.mime_type.as_str(), file.size))
}

/// Whether two lists of files are the same to the other devices.
pub(super) fn has_same_files(one: &[Attachment], other: &[Attachment]) -> bool {
    files(one).eq(files(other))
}

/// Whether two states of a note are the same in everything that its history keeps, so that
/// nothing is lost with one of them.
pub(crate) fn has_same_contents(one: &Note, other: &Note) -> bool {
    one.content == other.content
        && one.tags == other.tags
        && has_same_files(&one.attachments, &other.attachments)
        && one.word_wrap == other.word_wrap
        && one.syntax_name() == other.syntax_name()
        && one.color == other.color
        && one.extra.of_present(&one.attachments) == other.extra.of_present(&other.attachments)
}

/// Whether the sealed bodies of two states of a note would say the same. When it was
/// changed, its number and its hashes don't count: they follow from a change. Neither does
/// the preview, which is each device's own.
pub(super) fn is_same_state(one: &Note, other: &Note) -> bool {
    one.id == other.id
        && one.created_at == other.created_at
        && has_same_contents(one, other)
        && one.pinned == other.pinned
        && (one.archived, one.archived_at) == (other.archived, other.archived_at)
        && (one.locked, one.locked_at) == (other.locked, other.locked_at)
        && (one.deleted, one.deleted_at) == (other.deleted, other.deleted_at)
}

/// The date that a deletion gets
#[derive(Clone, Copy)]
enum Dated {
    Now,
    WhenBinned,
}

/// A conflict's other side, decrypted.
pub struct ServersSide {
    pub content: String,
    pub tags: Vec<String>,
    pub attachments: Vec<Attachment>,
    /// None if today's sync brought it, which has no idea of these
    pub extra: Option<UnknownFields>,
}

/// What became of the user's choice in a conflict.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Settled<T = ()> {
    Done(T),
    /// The conflict or the note was gone. Nothing was stored.
    Gone,
    /// The server's side is another than the one the user chose about. Nothing was stored,
    /// and the user has to see it first.
    Changed,
}

impl NoteRepository<'_> {
    fn sealed(&self) -> SealedSyncRepository<'_> {
        SealedSyncRepository::new(self.conn)
    }

    /// Whether this device has joined a sealed account. Ask in the transaction that the
    /// answer is for.
    pub fn is_joined(&self) -> Result<bool> {
        self.sealed().is_joined()
    }

    /// Change a note and store it for the next sync, returning it as stored.
    ///
    /// `shown` is the note as the user sees it. `change` should set only what the user
    /// changed, to what the user chose, because once the device has joined, the note it's
    /// given is the stored one. Another process, like the command line, may have changed
    /// that since. Until then it's `shown`, as it always was.
    pub fn change(
        &self,
        shown: &Note,
        key: &[u8; 32],
        history: History,
        change: impl FnOnce(&mut Note) -> Result<()>,
    ) -> Result<Note> {
        atomically(self.conn, || {
            let is_joined = self.is_joined()?;
            if !self.exists(&shown.id)? {
                anyhow::bail!("Note not found");
            }
            let before = if is_joined {
                self.get(&shown.id, key)?.context("Note not found")?
            } else {
                shown.clone()
            };
            let mut after = before.clone();
            change(&mut after)?;

            if is_joined && is_same_state(&before, &after) {
                if after.show_preview == before.show_preview {
                    return Ok(before);
                }
                let shown = Note { show_preview: after.show_preview, ..before };
                self.store_as_given(&shown, key)?;
                return Ok(shown);
            }

            let kept_at = match history {
                History::Unchanged => None,
                History::KeepAsSynced => Some(before.synced_at.unwrap_or_else(Utc::now)),
                History::KeepAsOfNow => Some(Utc::now()),
                History::KeepReplaced if has_same_contents(&before, &after) => None,
                History::KeepReplaced if !is_joined => {
                    NoteVersionRepository::new(self.conn).keep_replaced_by_file(&before, &after, Utc::now(), key)?;
                    None
                }
                History::KeepReplaced => Some(Utc::now()),
            };
            if let Some(at) = kept_at {
                NoteVersionRepository::new(self.conn).create_version(&before, at, VersionReason::ManualSync, key)?;
            }

            if is_joined {
                let standing = self.standing(&before.id, key)?;
                give(&mut after, standing.next(), standing.accepted_token);
                after.deleted_elsewhere = before.deleted_elsewhere;
                self.send_history_again_if_dropped(&before.id)?;
            } else {
                self.stamp_unjoined(&mut after, key)?;
            }
            self.store_as_given(&after, key)?;
            Ok(after)
        })
    }

    /// Vouch for a note's list of files, once a server's copy of it has said what the list
    /// lacks. What it lacks is added, as a change like any other. If that is nothing, there is
    /// no change to send, and only the list counts as complete.
    ///
    /// `read` is the note as it was before the server was asked. None if the stored one is
    /// another by now, or gone: nothing is stored then, and the server has to be asked again.
    pub fn complete_files(&self, read: &Note, servers: &[AttachmentBody], key: &[u8; 32]) -> Result<Option<Note>> {
        atomically(self.conn, || {
            anyhow::ensure!(self.is_joined()?, "Only a sealed account needs a complete list");
            let Some(mut stored) = self.get(&read.id, key)? else {
                return Ok(None);
            };
            // Every change makes a token, also of a note that had none yet
            if stored.content_hash != read.content_hash {
                return Ok(None);
            }
            if join_files(&mut stored.clone(), servers) {
                self.require_unknown_fields(&read.id, key)?;
                return self.change(&stored, key, History::Unchanged, |note| {
                    join_files(note, servers);
                    note.attachments_complete = true;
                    note.touch();
                    Ok(())
                }).map(Some);
            }
            self.conn.execute("UPDATE notes SET attachments_complete = 1 WHERE id = ?1", params![read.id])?;
            stored.attachments_complete = true;
            Ok(Some(stored))
        })
    }

    /// Vouch for a note's list of files as it is, as the server has no such note, or only its
    /// deletion.
    pub fn vouch_for_files(&self, read: &Note, key: &[u8; 32]) -> Result<Option<Note>> {
        self.complete_files(read, &[], key)
    }

    /// Where a note stands, by its row alone, which needn't open.
    pub(super) fn standing(&self, id: &str, key: &[u8; 32]) -> Result<Standing> {
        let (standing, modified_at, sent_date) = self.stored_standing(id)?.ok_or(rusqlite::Error::QueryReturnedNoRows)?;
        let date = date_for_token(&modified_at, sent_date.as_deref());
        standing.completed(self.is_unsent(id)?, || self.sealed().legacy_token(ItemKind::Note, id, date, key))
    }

    /// The same as the row has it, which may lack a hash, with the dates that one is made from. None without the note
    pub(super) fn stored_standing(&self, id: &str) -> Result<Option<(Standing, String, Option<String>)>> {
        Ok(self.conn.query_row(
            "SELECT content_hash, parent_hash, hash_chain, accepted_token, modified_at, sent_date FROM notes WHERE id = ?1",
            params![id],
            |row| {
                let standing = Standing {
                    content_hash: row.get(0)?,
                    parent_hash: row.get(1)?,
                    hash_chain: row.get::<_, Option<String>>(2)?.and_then(|json| serde_json::from_str(&json).ok()),
                    accepted_token: row.get(3)?,
                };
                Ok((standing, row.get(4)?, row.get(5)?))
            },
        ).optional()?)
    }

    /// The server dropped a note's versions when the note was deleted, so if it comes back,
    /// they have to go again.
    fn send_history_again_if_dropped(&self, id: &str) -> Result<()> {
        if self.is_deleted_elsewhere(id)? {
            self.conn.execute("UPDATE note_versions SET pushed = 0 WHERE note_id = ?1", params![id])?;
        }
        Ok(())
    }

    /// Joined: the first token of a new note. An import can bring back one that was deleted
    /// for good here, and that goes on from the deletion.
    pub(super) fn give_first_token(&self, note: &mut Note) -> Result<()> {
        let standing = self.sealed().take_deletion(ItemKind::Note, &note.id)?
            .map(|deletion| Standing {
                accepted_token: if deletion.sent { deletion.token.clone() } else { deletion.accepted_token },
                content_hash: deletion.token,
                parent_hash: None,
                hash_chain: deletion.hash_chain,
            })
            .unwrap_or_default();
        give(note, standing.next(), standing.accepted_token);
        Ok(())
    }

    // ------------------------------------------------------------ The bin, and beyond

    /// Put a note in the bin.
    ///
    /// Until this device joins, with nothing else unsent, `sync_hash` keeps the hash the
    /// server has, which says later that being in the bin is all that's unsent. A token is a
    /// new one, so then `only_binned` says that.
    pub fn delete(&self, id: &str, key: &[u8; 32]) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        atomically(self.conn, || {
            if !self.is_joined()? {
                self.conn.execute(
                    "UPDATE notes SET deleted = 1, deleted_at = ?1, modified_at = ?1, needs_sync = 1,
                        sync_hash = CASE WHEN needs_sync = 0 THEN content_hash ELSE sync_hash END
                     WHERE id = ?2",
                    params![now, id],
                )?;
                return Ok(());
            }

            // It needn't open: a damaged note can go too
            let is_listed = self.conn
                .query_row("SELECT 1 FROM notes WHERE id = ?1 AND deleted = 0", params![id], |_| Ok(()))
                .optional()?
                .is_some();
            if !is_listed {
                return Ok(());
            }
            let is_only_change = !self.is_unsent(id)? || self.is_only_missing(id)?;
            self.revise(id, key)?;
            self.send_history_again_if_dropped(id)?;
            self.conn.execute(
                "UPDATE notes SET deleted = 1, deleted_at = ?1, modified_at = ?1, only_binned = ?2 WHERE id = ?3",
                params![now, is_only_change as i32, id],
            )?;
            Ok(())
        })
    }

    /// Joined: give a note a new token as it stands in its row.
    pub(super) fn revise(&self, id: &str, key: &[u8; 32]) -> Result<()> {
        let standing = self.standing(id, key)?;
        let revision = standing.next();
        self.conn.execute(
            "UPDATE notes SET content_hash = ?1, parent_hash = ?2, hash_chain = ?3, accepted_token = ?4,
                needs_sync = 1, only_binned = 0
             WHERE id = ?5",
            params![
                revision.content_hash,
                revision.parent_hash,
                serde_json::to_string(&revision.hash_chain)?,
                standing.accepted_token,
                id,
            ],
        )?;
        Ok(())
    }

    /// Whether a note that the user still sees isn't one to save in any more: it's gone, or, once
    /// joined, something put it in the bin meanwhile. Until then a save brings it back, as it
    /// always did. Ask in the transaction that the answer is for.
    pub fn has_gone_since(&self, shown: &Note) -> Result<bool> {
        let is_binned = self.conn
            .query_row("SELECT deleted FROM notes WHERE id = ?1", params![shown.id], |row| row.get::<_, bool>(0))
            .optional()?;
        Ok(match is_binned {
            None => true,
            Some(is_binned) => is_binned && !shown.deleted && self.is_joined()?,
        })
    }

    /// Permanently delete every note in the bin, telling the server.
    pub fn empty_trash(&self, key: &[u8; 32]) -> Result<usize> {
        atomically(self.conn, || {
            self.record_deletions("deleted = 1", &[], Dated::Now, key)?;
            self.remove_for_good("deleted = 1", &[])
        })
    }

    /// Permanently remove what was deleted here and has been in the bin since before
    /// `older_than`, telling the server. The date is this device's own. A note that came
    /// here deleted has `remote_deleted_at` instead, and doesn't get this far, because a
    /// date from the server shouldn't be able to empty the bin.
    ///
    /// Nothing goes while this device joins an account, which another copy of the program can have begun
    /// just now: so that is asked in the transaction that removes them. Another device may have taken a note out of
    /// the bin under version 1, and only the end of the joining's pull tells. The next unlock asks
    /// again.
    ///
    /// This runs before the first sync after an unlock. So a deletion has the date on which its note
    /// went into the bin: if another device took it out since, the server keeps it.
    pub fn purge_expired_bin(&self, older_than: DateTime<Utc>, key: &[u8; 32]) -> Result<usize> {
        const EXPIRED: &str = "deleted = 1 AND remote_deleted_at IS NULL AND deleted_at < ?1";
        let cutoff = older_than.to_rfc3339();
        if self.conn.is_autocommit() {
            pass(Point::BeforeStoring);
        }
        atomically(self.conn, || {
            if self.sealed().is_joining()? {
                return Ok(0);
            }
            self.record_deletions(EXPIRED, params![&cutoff], Dated::WhenBinned, key)?;
            self.remove_for_good(EXPIRED, params![&cutoff])
        })
    }

    /// Permanently remove notes deleted elsewhere that have been in the bin long enough.
    /// Only a sealed account has to be told: some of them may be merely in the bin there. Its
    /// sync also sees to their files, at its end. Nothing goes while this device joins, as above.
    pub fn purge_remote_deletions(&self, older_than: DateTime<Utc>, key: &[u8; 32]) -> Result<usize> {
        const EXPIRED: &str = "remote_deleted_at < ?1";
        let cutoff = older_than.to_rfc3339();
        if self.conn.is_autocommit() {
            pass(Point::BeforeStoring);
        }
        atomically(self.conn, || {
            if !self.is_joined()? {
                return self.remove_for_good(EXPIRED, params![&cutoff]);
            }
            if self.sealed().is_joining()? {
                return Ok(0);
            }
            self.record_deletions(EXPIRED, params![&cutoff], Dated::WhenBinned, key)?;
            let (count, files) = self.remove_but_for_files(EXPIRED, params![&cutoff])?;
            for id in files {
                self.sealed().free_file(&id)?;
            }
            Ok(count)
        })
    }

    /// Record the deletion of the notes matching `condition`, which are about to go. Once
    /// joined, that is each note's last revision.
    fn record_deletions(&self, condition: &str, parameters: &[&dyn ToSql], dated: Dated, key: &[u8; 32]) -> Result<()> {
        let is_joined = self.is_joined()?;
        let now = Utc::now();
        for id in self.matching(condition, parameters)? {
            let deleted_at = match dated {
                Dated::Now => now,
                Dated::WhenBinned => self.binned_at(&id)?.map_or(now, |at| at.min(now)),
            };
            if !is_joined {
                self.conn.execute(
                    "INSERT OR REPLACE INTO note_deletions (id, deleted_at, synced) VALUES (?1, ?2, 0)",
                    params![id, deleted_at.to_rfc3339()],
                )?;
                continue;
            }
            let standing = self.standing(&id, key)?;
            let revision = standing.next();
            self.sealed().record_deletion(&StoredDeletion {
                kind: ItemKind::Note,
                id,
                deleted_at,
                token: Some(revision.content_hash),
                hash_chain: Some(revision.hash_chain),
                accepted_token: standing.accepted_token,
                sent: false,
            })?;
        }
        Ok(())
    }

    /// When a note in the bin last changed, which is when it went in there or later. A server refuses a
    /// deletion that is a moment older than that, and then the note is back.
    fn binned_at(&self, id: &str) -> Result<Option<DateTime<Utc>>> {
        let dates: [Option<String>; 2] = self.conn.query_row("SELECT deleted_at, modified_at FROM notes WHERE id = ?1", params![id], |row| {
            Ok([row.get(0)?, row.get(1)?])
        })?;
        Ok(dates.into_iter().flatten().filter_map(|at| DateTime::parse_from_rfc3339(&at).ok()).map(|at| at.to_utc()).max())
    }

    /// Keep what the held deletions named, and push those notes back to the server. An
    /// edit later than a deletion beats it, so they return to every device. Until the server
    /// accepts them they are still deleted elsewhere.
    pub fn refuse_held_deletions(&self, key: &[u8; 32]) -> Result<usize> {
        const HELD: &str = "id IN (SELECT id FROM held_deletions)";
        atomically(self.conn, || {
            let mut rebased = 0;
            if self.is_joined()? {
                let deletions: HashMap<_, _> = self.held_sealed_deletions()?.into_iter().collect();
                for id in self.matching(HELD, &[])? {
                    match deletions.get(&id) {
                        // The server takes it only on top of the deletion
                        Some(chain) => {
                            let accepted = self.standing(&id, key)?.accepted_token;
                            let item = ChainItem { accepted_token: accepted.as_deref(), ..Default::default() };
                            self.rebase_on_deletion(&id, &place_on(&item, chain, &new_token()))?;
                            rebased += 1;
                        }
                        None => self.revise(&id, key)?,
                    }
                }
            }
            self.conn.execute(
                "UPDATE note_versions SET pushed = 0 WHERE note_id IN (SELECT id FROM held_deletions)",
                [],
            )?;
            let kept = self.conn.execute(
                &format!(
                    "UPDATE notes SET modified_at = ?1, needs_sync = 1, only_binned = 0, deleted_elsewhere = 1
                     WHERE {HELD}"
                ),
                params![Utc::now().to_rfc3339()],
            )?;
            self.conn.execute("DELETE FROM held_deletions", [])?;
            Ok(kept + rebased)
        })
    }

    // ------------------------------------------------------------ Settling a conflict

    /// Joined: keep the local side of a conflict, on top of the server's.
    pub fn settle_for_mine(&self, mine: Note, conflict: &ConflictData, key: &[u8; 32]) -> Result<()> {
        self.require_unknown_fields(&mine.id, key)?;
        self.settle(mine, conflict, key)
    }

    /// A note reads as one without unknown fields if they can't be read. As the side that's
    /// kept in a conflict it would take them away everywhere, so then it's an error.
    fn require_unknown_fields(&self, id: &str, key: &[u8; 32]) -> Result<()> {
        let stored: Option<String> =
            self.conn.query_row("SELECT extra FROM notes WHERE id = ?1", params![id], |row| row.get(0))?;
        read_extra(&self.crypto, stored.as_deref(), key).map(|_| ())
    }

    /// Joined: store what the user kept of a conflict, as a revision on top of the server's
    /// copy. `kept` is the note as it should be, but for its date, number and tokens.
    fn settle(&self, mut kept: Note, conflict: &ConflictData, key: &[u8; 32]) -> Result<()> {
        let mine = self.standing(&kept.id, key)?.accepted_token;
        let server_chain = repair_chain(&ChainItem {
            content_hash: conflict.server_content_hash.as_deref(),
            hash_chain: conflict.server_hash_chain.as_deref(),
            ..Default::default()
        });
        let item = ChainItem { accepted_token: mine.as_deref(), ..Default::default() };
        let revision = place_on(&item, &server_chain, &new_token());
        // It's built on the server's copy now, so that has to stay in the chain
        give(&mut kept, revision, server_chain.first().cloned().or(mine));
        kept.modified_at = date_to_outlast(conflict.server_deleted_at);
        kept.version = kept.version.max(conflict.server_version) + 1;
        kept.deleted_elsewhere |= conflict.server_deleted_at.is_some();

        self.store_as_given(&kept, key)?;
        self.set_created_at(&kept)?;
        self.send_history_again_if_dropped(&kept.id)
    }

    /// Joined: give up a note for its deletion on the server. It goes into the bin with the
    /// text it has here, so that it can be got back for as long as anything in there. The
    /// deletion has no text of its own, and is never taken for an empty note.
    pub fn settle_for_deletion(&self, local: Note, conflict: &ConflictData, key: &[u8; 32]) -> Result<()> {
        let id = local.id.clone();
        let mut gone = local;
        gone.deleted = true;
        gone.deleted_at = Some(Utc::now());
        gone.deleted_elsewhere = true;
        if self.holds_servers_side_whole(conflict)? {
            take_tokens(&mut gone, conflict);
            self.store_as_given(&gone, key)?;
        } else {
            self.require_unknown_fields(&id, key)?;
            self.settle(gone, conflict, key)?;
        }
        self.start_days_in_bin(&id)?;
        self.forget_held_deletion(&id)
    }

    /// Joined: give up the local side of a conflict for the server's, which the caller has
    /// put into history.
    ///
    /// If that side is just what the server of this account has, the note becomes it, token
    /// and all, or two devices that both choose it would be in conflict again. Any other is
    /// a revision like the user's own.
    pub fn settle_for_servers_side(
        &self,
        local: &Note,
        side: ServersSide,
        conflict: &ConflictData,
        key: &[u8; 32],
    ) -> Result<()> {
        let mut taken = local.clone();
        taken.content = side.content;
        taken.tags = side.tags;
        taken.attachments = side.attachments;
        taken.attachments_complete = true;
        taken.pinned = conflict.server_pinned;
        taken.archived = conflict.server_archived;
        taken.archived_at = conflict.server_archived_at;
        taken.locked = conflict.server_locked;
        taken.locked_at = conflict.server_locked_at;
        // What the server's copy lacks is this client's default, as a pull has it
        (taken.syntax_language, taken.syntax_unknown) =
            SyntaxLanguage::from_stored(conflict.server_syntax_language.as_deref().unwrap_or("markdown"));
        taken.word_wrap = conflict.server_word_wrap.unwrap_or(true);
        taken.color = conflict.server_color.clone();
        // Today's sync has no idea of these three, so there it's not the server that lacks them
        taken.created_at = conflict.server_created_at.unwrap_or(taken.created_at);
        if let Some(in_bin) = conflict.server_in_bin {
            taken.deleted = in_bin;
            taken.deleted_at = conflict.server_binned_at.filter(|_| in_bin);
        }
        match side.extra {
            Some(extra) => taken.extra = extra,
            None => self.require_unknown_fields(&taken.id, key)?,
        }

        if !self.holds_servers_side_whole(conflict)? {
            let id = taken.id.clone();
            self.settle(taken, conflict, key)?;
            return self.start_days_in_bin(&id);
        }
        taken.modified_at = conflict.server_modified_at;
        taken.version = conflict.server_version;
        take_tokens(&mut taken, conflict);
        taken.deleted_elsewhere = false;
        self.store_as_given(&taken, key)?;
        self.set_created_at(&taken)?;
        self.start_days_in_bin(&taken.id)?;
        self.forget_held_deletion(&taken.id)
    }

    /// If a choice left a note in the bin, its 30 days are from now, whatever date the note
    /// had here or the server's copy has.
    pub fn start_days_in_bin(&self, id: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE notes SET remote_deleted_at = ?1 WHERE id = ?2 AND deleted = 1",
            params![Utc::now().to_rfc3339(), id],
        )?;
        Ok(())
    }

    /// Whether a conflict's other side is all of what the server has, of the account and
    /// generation this device is in now. One found by today's sync isn't, nor one from
    /// before the device joined again.
    fn holds_servers_side_whole(&self, conflict: &ConflictData) -> Result<bool> {
        let Some(device) = self.sealed().device()? else {
            return Ok(false);
        };
        let is_from_here = conflict.is_from(&device.key_id, device.generation);
        let has_tokens = conflict.server_content_hash.as_ref().is_some_and(|hash| !hash.is_empty())
            && conflict.server_hash_chain.is_some();
        // A note's own parts with a deletion's date means that the tokens are the note's still
        let is_one_thing = match conflict.server_deleted_at {
            Some(_) => conflict.is_deletion(),
            None => conflict.server_created_at.is_some() && conflict.server_in_bin.is_some(),
        };
        Ok(is_from_here && has_tokens && is_one_thing)
    }

    /// `store_as_given` leaves this out, because nothing else changes it.
    pub(super) fn set_created_at(&self, note: &Note) -> Result<()> {
        self.conn.execute(
            "UPDATE notes SET created_at = ?1 WHERE id = ?2",
            params![note.created_at.to_rfc3339(), &note.id],
        )?;
        Ok(())
    }

    /// Settle a note's conflict in one transaction, once the device has joined. `shown` is
    /// the conflict as the user saw it. A sync can bring a later side meanwhile, or settle it.
    /// `settle` is only called if the server's side is still the one that was shown: on top of
    /// another, the server would take a note that replaces a text nobody has seen.
    pub fn settle_conflict<T>(
        &self,
        id: &str,
        shown: &ConflictData,
        key: &[u8; 32],
        settle: impl FnOnce(Note, ConflictData) -> Result<T>,
    ) -> Result<Settled<T>> {
        atomically(self.conn, || {
            let sync_repo = SyncRepository::new(self.conn);
            let conflict = sync_repo.get_note_sync(id)?
                .filter(|sync| sync.last_sync_status == SyncStatus::Conflict)
                .and_then(|sync| sync.conflict_data);
            let (Some(conflict), Some(note)) = (conflict, self.get(id, key)?) else {
                return Ok(Settled::Gone);
            };
            if !conflict.has_same_servers_side(shown) {
                return Ok(Settled::Changed);
            }
            let settled = settle(note, conflict)?;
            sync_repo.clear_conflict(id)?;
            Ok(Settled::Done(settled))
        })
    }
}

/// Make a note the server's copy as far as sync goes: nothing here is unsent.
fn take_tokens(note: &mut Note, conflict: &ConflictData) {
    note.content_hash = conflict.server_content_hash.clone();
    note.parent_hash = conflict.server_parent_hash.clone();
    note.hash_chain = conflict.server_hash_chain.clone();
    note.accepted_token = conflict.server_content_hash.clone();
    note.synced_at = Some(Utc::now());
    note.needs_sync = false;
    note.only_binned = false;
}
