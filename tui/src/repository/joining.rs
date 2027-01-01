//! What becomes of this device's rows as it joins a sealed account with notes from before. Three
//! transactions of the joining's use this: the one that stores the key, each that stores a part of
//! the pull, and the one that stores its end. `crate::sealed_join_rules` decides.

use std::collections::{HashMap, HashSet};

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use rusqlite::params;
use tracing::warn;

use super::note::IN_CONFLICT;
use super::saved_search::StoredSearch;
use super::sealed::{ItemKind, SealedSyncRepository, StoredDeletion};
use super::sync::SyncRepository;
use super::{is_about_the_database, NoteRepository, NoteVersionRepository, SavedSearchRepository};
use crate::chain::{beside, place_on, repair_chain, ChainItem, Revision};
use crate::crypto::sealed::{new_token, SyncKeys};
use crate::crypto::CryptoService;
use crate::models::sync::ConflictData;
use crate::models::Note;
use crate::sealed_body::{date_for_token, is_token};
use crate::sealed_join_rules::{after_full_pull, prepare_to_join, token_before_joining, AfterPull, JoiningItem, OldItem, PulledOver};
use crate::ui::operations::sync::{says_the_same_as_side, state_for_history};

/// The one stage there is: everything was prepared, and the pull from the beginning is under way.
/// Its last page is stored together with all that follows from it.
const PULLING: &str = "pull";

/// An item that goes up only because the server lacks it. An edit gives it another token.
pub(super) const ONLY_MISSING: &str = "needs_sync = 1 AND missing_hash IS NOT NULL AND missing_hash = content_hash";

/// The same of a note, also if it was then put in the bin
pub(super) const LACKED_NOTE: &str = "needs_sync = 1 AND missing_hash IS NOT NULL
    AND (missing_hash = content_hash OR (only_binned = 1 AND missing_hash = parent_hash))";

/// Or wasn't to go up at all, before it's marked as unsent
pub(super) const IS_UNCHANGED: &str = "((needs_sync = 0 AND synced_at IS NOT NULL) OR (needs_sync = 1 AND missing_hash IS NOT NULL AND missing_hash = content_hash))";

/// A deletion that waited to be sent when this device joined
pub struct OldDeletionRow {
    pub kind: ItemKind,
    pub id: String,
    /// As it's stored
    pub deleted_at: String,
}

/// A note's or a search's place among its revisions, as its row has it
struct OldRow {
    id: String,
    date: String,
    content_hash: Option<String>,
    parent_hash: Option<String>,
    hash_chain: Option<String>,
    accepted_token: Option<String>,
    is_unsent: bool,
    is_only_binned: bool,
    /// The chain of the other side, if it waits in a conflict
    other_side: Option<Vec<String>>,
}

/// What such a row gets
struct Prepared {
    content_hash: String,
    parent_hash: Option<String>,
    hash_chain: Option<String>,
    accepted_token: Option<String>,
    is_unsent: bool,
    twofold_token: Option<String>,
}

fn real(token: Option<&str>) -> Option<&str> {
    token.filter(|token| is_token(token))
}

/// The tokens of a conflict's other side, its own first. One from before there were hashes has the one that the account
/// gave it
fn chain_of(conflict: &ConflictData, keys: &SyncKeys) -> Option<Vec<String>> {
    let date = conflict.server_modified_at.to_rfc3339();
    let item = OldItem { kind: ItemKind::Note, id: &conflict.note_id, date: &date, content_hash: conflict.server_content_hash.as_deref() };
    let own = real(conflict.server_content_hash.as_deref()).map(str::to_string).or_else(|| token_before_joining(&item, keys))?;
    let chain = repair_chain(&ChainItem {
        content_hash: Some(&own), parent_hash: conflict.server_parent_hash.as_deref(), hash_chain: conflict.server_hash_chain.as_deref(), accepted_token: None,
    });
    Some(chain.into_iter().filter(|token| is_token(token)).collect())
}

/// The place of a note whose open conflict is about to be forgotten, if the two sides have one token, or this one has
/// the other's in its chain: without the conflict, either would say that this side was built on the other. Two
/// without a hash would get the same one from the account. The note has to go up, or nobody would hear of it.
fn place_without_conflict(note: &ChainItem<'_>, conflict: &ConflictData) -> Option<Revision> {
    let own = repair_chain(note);
    let theirs = repair_chain(&ChainItem {
        content_hash: conflict.server_content_hash.as_deref(),
        parent_hash: conflict.server_parent_hash.as_deref(),
        hash_chain: conflict.server_hash_chain.as_deref(),
        accepted_token: None,
    });
    if own.is_empty() && theirs.is_empty() {
        return Some(place_on(&ChainItem::default(), &[], &new_token()));
    }
    beside(&own, &theirs, &new_token())
}

impl OldRow {
    fn prepared(&self, kind: ItemKind, keys: &SyncKeys) -> Result<Prepared> {
        let item = OldItem { kind, id: &self.id, date: &self.date, content_hash: self.content_hash.as_deref() };
        let chain: Option<Vec<String>> = self.hash_chain.as_deref().and_then(|json| serde_json::from_str(json).ok());
        let own = real(self.content_hash.as_deref()).map(str::to_string);
        if let Some(content_hash) = own.or_else(|| token_before_joining(&item, keys)).filter(|_| !self.is_unsent) {
            return Ok(Prepared {
                content_hash,
                parent_hash: real(self.parent_hash.as_deref()).map(str::to_string),
                hash_chain: chain
                    .map(|chain| serde_json::to_string(&chain.into_iter().filter(|token| is_token(token)).collect::<Vec<_>>()))
                    .transpose()?,
                // The pull says which the server has
                accepted_token: None,
                is_unsent: false,
                twofold_token: None,
            });
        }
        // Nobody has one under a token that can't be made, so that is as unsent as any other
        let joining = JoiningItem {
            item,
            parent_hash: self.parent_hash.as_deref(),
            hash_chain: chain.as_deref(),
            accepted_token: self.accepted_token.as_deref(),
            unsent: true,
        };
        let token = new_token();
        let revision = prepare_to_join(&joining, &token, keys).context("An unsent item got no token")?;
        // Of version 1's conflicts nobody can tell yet whether the two are the same, as they don't say what is in
        // the bin there. The pull can
        if let Some(revision) = self.other_side.as_ref().and_then(|theirs| beside(&revision.hash_chain[1..], theirs, &token)) {
            return Ok(Prepared {
                content_hash: revision.content_hash,
                parent_hash: revision.parent_hash,
                hash_chain: Some(serde_json::to_string(&revision.hash_chain)?),
                accepted_token: None,
                is_unsent: true,
                twofold_token: self.other_side.as_ref().and_then(|theirs| theirs.first().cloned()),
            });
        }
        Ok(Prepared {
            content_hash: revision.content_hash,
            parent_hash: revision.parent_hash,
            hash_chain: Some(serde_json::to_string(&revision.hash_chain)?),
            accepted_token: real(self.accepted_token.as_deref()).map(str::to_string),
            is_unsent: true,
            twofold_token: None,
        })
    }
}

impl SealedSyncRepository<'_> {
    /// Have the notes that wait in a conflict ready for its end without a choice, in the transaction that forgets it.
    /// What can't be read holds nobody back from that, but a database that fails does.
    pub(super) fn part_open_conflicts(&self, key: &[u8; 32]) -> Result<()> {
        let notes = NoteRepository::new(self.conn);
        for (id, conflict) in SyncRepository::new(self.conn).open_conflicts()? {
            let (Some(conflict), Some((standing, ..))) = (conflict, notes.stored_standing(&id)?) else { continue };
            if let Some(revision) = place_without_conflict(&standing.item(), &conflict) {
                notes.put_beside(&id, &revision, conflict.server_content_hash.as_deref())?;
            }
            if let Err(e) = self.keep_untold_side(&id, &conflict, key) {
                if is_about_the_database(&e) {
                    return Err(e);
                }
                warn!("[Disconnect] The other side of the conflict of note {id} isn't in its history: {e:#}");
            }
        }
        Ok(())
    }

    /// Put the other side of a conflict that is about to be forgotten into the note's history, if its token stood for
    /// two states, or it has none: what the server has by the next connection can then be made of this side, and
    /// nobody could tell that the other one is gone. Unless the note says the same.
    fn keep_untold_side(&self, id: &str, conflict: &ConflictData, key: &[u8; 32]) -> Result<()> {
        let notes = NoteRepository::new(self.conn);
        let token = conflict.server_content_hash.as_deref().filter(|token| !token.is_empty());
        if token.is_some() && token != notes.twofold_token(id)?.as_deref() {
            return Ok(());
        }
        let log = |message: &str| warn!("[Disconnect] {message}");
        let Some((state, is_whole)) = state_for_history(&CryptoService::new(), key, conflict, &log) else {
            return Ok(());
        };
        // Beside a note that can't be read it's worth all the more
        let note = match notes.get(id, key) {
            Err(e) if is_about_the_database(&e) => return Err(e),
            Err(e) => {
                warn!("[Disconnect] Note {id} can't be read: {e:#}");
                None
            }
            Ok(note) => note,
        };
        if is_whole && note.is_some_and(|note| says_the_same_as_side(&note, &state)) {
            return Ok(());
        }
        let state = Note { content_hash: Some(new_token()), parent_hash: None, ..state };
        NoteVersionRepository::new(self.conn).keep_state(&state, Utc::now(), key)?;
        Ok(())
    }

    pub(super) fn forget_only_missing(&self) -> Result<()> {
        self.conn.execute("UPDATE notes SET missing_hash = NULL, lost_hash = NULL WHERE missing_hash IS NOT NULL OR lost_hash IS NOT NULL", [])?;
        self.conn.execute("UPDATE saved_searches SET missing_hash = NULL WHERE missing_hash IS NOT NULL", [])?;
        Ok(())
    }

    /// The notes or searches that go up only because the server lacks them, or as the user then put
    /// them in the bin, each with the token that the server lacked
    pub fn lacked_tokens(&self, kind: ItemKind) -> Result<HashMap<String, String>> {
        let (table, which) = if kind == ItemKind::Search { ("saved_searches", ONLY_MISSING) } else { ("notes", LACKED_NOTE) };
        let mut stmt = self.conn.prepare(&format!("SELECT id, missing_hash FROM {table} WHERE {which}"))?;
        let tokens = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
        Ok(tokens)
    }

    /// Whether this device has the account's key, and hasn't compared everything from before yet
    pub fn is_joining(&self) -> Result<bool> {
        Ok(self.conn.query_row("SELECT EXISTS (SELECT 1 FROM sealed_sync WHERE joining IS NOT NULL)", [], |row| row.get(0))?)
    }

    /// Have every row ready for the first pull, in the transaction that stores the key. Nothing
    /// counts as accepted by this account yet, and everything unsent gets a token that nobody has: its
    /// hash may not have moved with the change. Done again, it does no harm.
    pub fn begin_joining(&self, keys: &SyncKeys) -> Result<()> {
        self.forget_brought()?;
        // What only went up because the account lacked it is as clean as before
        for table in ["notes", "saved_searches"] {
            self.conn.execute(&format!("UPDATE {table} SET needs_sync = 0 WHERE {ONLY_MISSING}"), [])?;
        }
        // One that was taken out of the bin again is an edit, and the server has it or is to get it
        self.conn.execute("UPDATE notes SET deleted_elsewhere = 0 WHERE deleted_elsewhere = 1 AND deleted = 0", [])?;
        self.prepare_notes(keys)?;
        self.prepare_searches(keys)?;
        self.conn.execute("UPDATE sealed_sync SET joining = ?1", params![PULLING])?;
        Ok(())
    }

    fn prepare_notes(&self, keys: &SyncKeys) -> Result<()> {
        // Until a device joins, the hashes say that putting it in the bin is all that is unsent
        let mut stmt = self.conn.prepare(&format!(
            "SELECT id, modified_at, sent_date, content_hash, parent_hash, hash_chain, accepted_token,
                needs_sync = 1 OR synced_at IS NULL OR {IN_CONFLICT},
                deleted = 1 AND needs_sync = 1 AND synced_at IS NOT NULL AND NOT {IN_CONFLICT}
                    AND (only_binned = 1 OR (content_hash IS NOT NULL AND content_hash IS sync_hash))
             FROM notes",
        ))?;
        let mut update = self.conn.prepare(
            "UPDATE notes SET content_hash = ?1, parent_hash = ?2, hash_chain = ?3, accepted_token = ?4,
                needs_sync = ?5, only_binned = ?6, lost_hash = NULL, twofold_token = COALESCE(?7, twofold_token)
             WHERE id = ?8",
        )?;
        let conflicts = SyncRepository::new(self.conn).open_conflicts()?;
        for mut row in old_rows(&mut stmt)? {
            row.other_side = conflicts.get(&row.id).and_then(Option::as_ref).and_then(|conflict| chain_of(conflict, keys));
            let prepared = row.prepared(ItemKind::Note, keys)?;
            update.execute(params![
                prepared.content_hash, prepared.parent_hash, prepared.hash_chain, prepared.accepted_token,
                prepared.is_unsent, row.is_only_binned, prepared.twofold_token, row.id,
            ])?;
        }
        Ok(())
    }

    fn prepare_searches(&self, keys: &SyncKeys) -> Result<()> {
        let mut stmt = self.conn.prepare(
            "SELECT id, modified_at, sent_date, content_hash, parent_hash, hash_chain, sync_hash, needs_sync = 1 OR synced_at IS NULL, 0
             FROM saved_searches",
        )?;
        let mut update = self.conn.prepare(
            "UPDATE saved_searches SET content_hash = ?1, parent_hash = ?2, hash_chain = ?3, sync_hash = ?4, needs_sync = ?5 WHERE id = ?6",
        )?;
        let waiting: Vec<String> = self.old_deletions(None)?.into_iter()
            .filter(|deletion| deletion.kind == ItemKind::Search)
            .map(|deletion| deletion.id)
            .collect();
        for row in old_rows(&mut stmt)?.into_iter().filter(|row| !waiting.contains(&row.id)) {
            let prepared = row.prepared(ItemKind::Search, keys)?;
            update.execute(params![
                prepared.content_hash, prepared.parent_hash, prepared.hash_chain, prepared.accepted_token, prepared.is_unsent, row.id,
            ])?;
        }
        Ok(())
    }

    // ------------------------------------------------------------ While the pull goes on

    /// The pull had something under this id: an item, its deletion, or one that couldn't be verified
    pub fn mark_brought(&self, kind: ItemKind, id: &str) -> Result<()> {
        match kind {
            ItemKind::Note => self.conn.execute("UPDATE notes SET brought = 1 WHERE id = ?1", params![id])?,
            ItemKind::Search => self.conn.execute("UPDATE saved_searches SET brought = 1 WHERE id = ?1", params![id])?,
            ItemKind::Version | ItemKind::File => 0,
        };
        Ok(())
    }

    pub(super) fn forget_brought(&self) -> Result<()> {
        self.conn.execute("UPDATE notes SET brought = 0 WHERE brought = 1", [])?;
        self.conn.execute("UPDATE saved_searches SET brought = 0 WHERE brought = 1", [])?;
        Ok(())
    }

    /// The deletions from before that are still to be settled. Those made since have tokens, and go
    /// by the rules of any sync. A deleted search keeps its row, which says so. Only those of this id, if
    /// one is given.
    pub fn old_deletions(&self, id: Option<&str>) -> Result<Vec<OldDeletionRow>> {
        let of_id = if id.is_some() { "id = ?1" } else { "?1 IS NULL" };
        let mut stmt = self.conn.prepare_cached(&format!(
            "SELECT kind, id, deleted_at, token FROM note_deletions WHERE {of_id} AND synced = 0 AND kind = 'note'
             UNION ALL
             SELECT 'search', id, COALESCE(deleted_at, modified_at), content_hash FROM saved_searches
             WHERE {of_id} AND deleted = 1 AND (needs_sync = 1 OR synced_at IS NULL)",
        ))?;
        let rows = stmt
            .query_map(params![id], |row| Ok((OldDeletionRow { kind: row.get(0)?, id: row.get(1)?, deleted_at: row.get(2)? }, row.get::<_, Option<String>>(3)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows.into_iter().filter(|(_, token)| real(token.as_deref()).is_none()).map(|(deletion, _)| deletion).collect())
    }

    /// Whether the item that was deleted is here again
    pub fn is_here_again(&self, deletion: &OldDeletionRow) -> Result<bool> {
        match deletion.kind {
            ItemKind::Note => NoteRepository::new(self.conn).exists(&deletion.id),
            _ => Ok(false),
        }
    }

    /// A deletion from before goes up, with this chain, on top of what the server has, if anything.
    pub fn send_old_deletion(&self, deletion: &OldDeletionRow, chain: &[String], deleted_at: DateTime<Utc>, accepted: Option<&str>) -> Result<()> {
        if deletion.kind == ItemKind::Search {
            let searches = SavedSearchRepository::new(self.conn);
            let Some(row) = searches.stored(&deletion.id)? else { return Ok(()) };
            return searches.put(&StoredSearch {
                content_hash: chain.first().cloned(),
                parent_hash: chain.get(1).cloned(),
                hash_chain: Some(serde_json::to_string(chain)?),
                sync_hash: accepted.map(str::to_string),
                needs_sync: true,
                ..row
            });
        }
        self.record_deletion(&StoredDeletion {
            kind: deletion.kind,
            id: deletion.id.clone(),
            deleted_at,
            token: chain.first().cloned(),
            hash_chain: Some(chain.to_vec()),
            accepted_token: accepted.map(str::to_string),
            sent: false,
        })
    }

    /// Forget a deletion from before, so that what the server has counts as new here.
    pub fn drop_old_deletion(&self, deletion: &OldDeletionRow) -> Result<()> {
        if deletion.kind == ItemKind::Search {
            self.conn.execute("DELETE FROM saved_searches WHERE id = ?1 AND deleted = 1", params![deletion.id])?;
            return Ok(());
        }
        self.take_deletion(deletion.kind, &deletion.id).map(|_| ())
    }

    // ------------------------------------------------------------ At its end

    /// Have everything go up that the pull had nothing of, and with that this device has joined. Says
    /// whether there is any.
    pub fn finish_joining(&self, now: DateTime<Utc>, key: &[u8; 32]) -> Result<bool> {
        let notes = NoteRepository::new(self.conn);
        let mut goes_up = false;
        let only_binned: HashSet<String> = notes.matching("only_binned = 1", &[])?.into_iter().collect();
        for id in notes.matching("brought = 0", &[])? {
            let unsent = notes.is_unsent(&id)?;
            let pulled = PulledOver {
                unsent, only_binned: only_binned.contains(&id), deleted_elsewhere: notes.is_deleted_elsewhere(&id)?, brought: false,
            };
            match after_full_pull(pulled) {
                AfterPull::Upload => {
                    goes_up = true;
                    let token = notes.standing(&id, key)?.content_hash.context("Every note has a token by now")?;
                    notes.mark_unsent(&id, &token, None)?;
                }
                // It's in the bin here too, which is all that the other device's deletion asks for
                AfterPull::Leave if unsent => notes.leave_in_bin(&id, now)?,
                AfterPull::Leave => {}
            }
        }
        goes_up |= self.conn.execute(
            // One that is deleted, and was known to be, says nothing to a server that has no trace of it
            &format!(
                "UPDATE saved_searches SET needs_sync = 1, sync_hash = NULL, missing_hash = CASE WHEN {IS_UNCHANGED} THEN content_hash END
                 WHERE brought = 0 AND (deleted = 0 OR needs_sync = 1)"
            ),
            [],
        )? > 0;
        self.forget_brought()?;
        self.conn.execute("UPDATE sealed_sync SET joining = NULL", [])?;
        Ok(goes_up)
    }
}

impl NoteRepository<'_> {
    fn leave_in_bin(&self, id: &str, now: DateTime<Utc>) -> Result<()> {
        self.conn.execute(
            "UPDATE notes SET needs_sync = 0, only_binned = 0, synced_at = ?1 WHERE id = ?2",
            params![now.to_rfc3339(), id],
        )?;
        Ok(())
    }
}

fn old_rows(stmt: &mut rusqlite::Statement<'_>) -> Result<Vec<OldRow>> {
    let rows = stmt.query_map([], |row| {
        let (modified_at, sent_date): (String, Option<String>) = (row.get(1)?, row.get(2)?);
        Ok(OldRow {
            id: row.get(0)?,
            date: date_for_token(&modified_at, sent_date.as_deref()).to_string(),
            content_hash: row.get(3)?,
            parent_hash: row.get(4)?,
            hash_chain: row.get(5)?,
            accepted_token: row.get(6)?,
            is_unsent: row.get(7)?,
            is_only_binned: row.get(8)?,
            other_side: None,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}
