//! What a sealed sync knows of an item before it decides about it, and how it stores what was
//! decided (`crate::sealed_sync`). All of this runs in a transaction of the sync's, which reads
//! an item and stores it in one go. Only `crate::pull_rules` decides.

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use rusqlite::{params, OptionalExtension};

use super::change::Standing;
use super::joining::{IS_UNCHANGED, LACKED_NOTE, ONLY_MISSING};
use super::saved_search::StoredSearch;
use super::sealed::{ItemKind, SealedSyncRepository, StoredDeletion};
use super::sync::SyncRepository;
use super::note_version::NoteVersion;
use super::{NoteRepository, NoteVersionRepository, SavedSearchRepository, StoredNote, StoredVersion, VersionReason};
use crate::chain::{repair_chain, ChainItem, Revision};
use crate::models::sync::ConflictData;
use crate::models::Note;
use crate::pull_rules::LocalItem;
use crate::crypto::sealed::new_token;
use crate::sealed_body::{date_for_token, NoteBody};

/// For whom a state goes into a note's history before the server's copy replaces it
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeptFor {
    /// As a version that is sent
    All,
    /// The same for a state whose token has another state too, so that a version with this token
    /// needn't be this one
    AllDespiteToken,
    ThisDevice,
}

/// A note as this device has it, or its deletion, or neither
#[derive(Default)]
pub struct HeldNote {
    pub row: Option<StoredNote>,
    /// None too if the row doesn't open
    pub note: Option<Note>,
    /// Its own, or the one that every device makes for it from its date
    pub token: String,
    /// The note's or the deletion's, the token first
    pub chain: Vec<String>,
    /// The last revision a server accepted
    pub accepted: Option<String>,
    pub is_unsent: bool,
    /// But not edited: it goes up because the server lacks it
    pub is_only_missing: bool,
    /// The state that the server lacked as it was marked to go up, if nobody has changed it since but
    /// by putting it in the bin. What the server had before that says nothing of this one
    pub lacked: Option<String>,
    /// Whether the server had accepted that very state, and so has lost it
    pub is_lacked_state_lost: bool,
    pub is_deleted_elsewhere: bool,
    /// The chain of another device's deletion, about which the user is to be asked
    pub waiting_deletion: Vec<String>,
    /// It waits for the user to settle a conflict
    pub is_in_conflict: bool,
    /// The conflict's other side, if it can be read
    pub conflict: Option<ConflictData>,
    /// The token that two states had, for which this note once got a new one
    pub twofold_token: Option<String>,
    /// Only without a row: one that is left over from before the note came back means nothing
    pub deletion: Option<StoredDeletion>,
}

impl HeldNote {
    pub fn is_only_binned(&self) -> bool {
        self.row.as_ref().is_some_and(|row| row.only_binned)
    }

    pub fn local(&self) -> LocalItem {
        if self.row.is_some() {
            LocalItem::Live {
                token: Some(self.token.clone()),
                chain: self.chain.clone(),
                unsent: self.is_unsent && !self.is_only_missing,
                only_binned: self.is_only_binned(),
                deleted_elsewhere: self.is_deleted_elsewhere,
            }
        } else if self.deletion.is_some() {
            LocalItem::Deleted { token: self.token.clone(), chain: self.chain.clone() }
        } else {
            LocalItem::None
        }
    }
}

/// A saved search as this device has it. Its deletion is a state of its row, so there is always
/// a row, or nothing.
pub struct HeldSearch {
    pub row: StoredSearch,
    pub token: String,
    pub chain: Vec<String>,
    pub accepted: Option<String>,
    pub is_unsent: bool,
    /// See `HeldNote`
    pub is_only_missing: bool,
}

impl HeldSearch {
    pub fn local(&self) -> LocalItem {
        LocalItem::Live {
            token: Some(self.token.clone()),
            chain: self.chain.clone(),
            unsent: self.is_unsent && !self.is_only_missing,
            only_binned: false,
            deleted_elsewhere: false,
        }
    }
}

fn read_chain(stored: Option<&str>) -> Option<Vec<String>> {
    serde_json::from_str(stored?).ok()
}

/// The token and chain that a deletion has, or that every device makes for one from before
/// there were any.
fn complete_deletion(sealed: &SealedSyncRepository<'_>, mut deletion: StoredDeletion, key: &[u8; 32]) -> Result<StoredDeletion> {
    let token = match deletion.token.take().filter(|token| !token.is_empty()) {
        Some(token) => token,
        None => sealed.legacy_token(deletion.kind, &deletion.id, &deletion.deleted_at.to_rfc3339(), key)?,
    };
    deletion.hash_chain = Some(repair_chain(&ChainItem {
        content_hash: Some(&token),
        hash_chain: deletion.hash_chain.as_deref(),
        accepted_token: deletion.accepted_token.as_deref(),
        ..Default::default()
    }));
    deletion.token = Some(token);
    Ok(deletion)
}

impl SealedSyncRepository<'_> {
    /// A deletion that this device made, with its token and chain filled in
    pub fn held_deletion(&self, kind: ItemKind, id: &str, key: &[u8; 32]) -> Result<Option<StoredDeletion>> {
        self.deletion(kind, id)?.map(|deletion| complete_deletion(self, deletion, key)).transpose()
    }
}

// ---------------------------------------------------------------- Notes

impl NoteRepository<'_> {
    pub fn held(&self, id: &str, key: &[u8; 32]) -> Result<HeldNote> {
        let sealed = SealedSyncRepository::new(self.conn);
        let Some(row) = self.stored(id)? else {
            let Some(deletion) = sealed.held_deletion(ItemKind::Note, id, key)? else {
                return Ok(HeldNote::default());
            };
            return Ok(HeldNote {
                token: deletion.token.clone().unwrap_or_default(),
                chain: deletion.hash_chain.clone().unwrap_or_default(),
                accepted: deletion.accepted_token.clone(),
                is_unsent: !deletion.sent,
                deletion: Some(deletion),
                ..Default::default()
            });
        };
        let standing = self.standing(id, key)?;
        let conflict: Option<Option<String>> = self.conn
            .query_row(
                "SELECT conflict_data FROM note_sync_metadata WHERE note_id = ?1 AND last_sync_status = 'conflict'",
                params![id],
                |row| row.get(0),
            )
            .optional()?;
        let (lacked, is_lacked_state_lost) = self.lacked_state(id)?;
        Ok(HeldNote {
            note: self.get(id, key).ok().flatten(),
            chain: repair_chain(&standing.item()),
            token: standing.content_hash.unwrap_or_default(),
            accepted: standing.accepted_token,
            is_unsent: self.is_unsent(id)?,
            is_only_missing: self.is_only_missing(id)?,
            lacked,
            is_lacked_state_lost,
            is_deleted_elsewhere: self.is_deleted_elsewhere(id)?,
            waiting_deletion: self.waiting_deletion(id)?,
            is_in_conflict: conflict.is_some(),
            conflict: conflict.flatten().and_then(|json| serde_json::from_str(&json).ok()),
            twofold_token: self.twofold_token(id)?,
            row: Some(row),
            deletion: None,
        })
    }

    /// Store the server's copy of a note over what is here, with nothing unsent. `taken` is what
    /// `note_from` gives. Whatever has to stay of this device's own is in the history by now.
    pub fn take_from_server(&self, taken: &Note, held: &HeldNote, now: DateTime<Utc>, key: &[u8; 32]) -> Result<()> {
        if let Some(row) = &held.row {
            SealedSyncRepository::new(self.conn).free_files_not_in(&taken.attachments, &row.attachments)?;
            self.store_as_given(taken, key)?;
            self.set_created_at(taken)?;
            self.conn.execute("UPDATE notes SET missing_hash = NULL, lost_hash = NULL WHERE id = ?1", params![&taken.id])?;
        } else {
            self.create_as_given(taken, key)?;
        }
        // The same stay in the bin keeps this device's own date for it. For any other, the days
        // start now: the server's date shouldn't be able to empty the bin
        let is_same_stay = taken.deleted
            && held.note.as_ref().is_some_and(|note| {
                let millis = |note: &Note| note.deleted_at.map(|at| at.timestamp_millis());
                note.deleted && millis(note).is_some() && millis(note) == millis(taken)
            });
        if taken.deleted && !is_same_stay {
            self.conn.execute("UPDATE notes SET remote_deleted_at = ?1 WHERE id = ?2", params![now.to_rfc3339(), &taken.id])?;
        }
        SealedSyncRepository::new(self.conn).take_deletion(ItemKind::Note, &taken.id)?;
        self.forget_held_deletion(&taken.id)?;
        self.end_conflict(&taken.id)
    }

    /// Whether a note goes up only because the server lacks it, and nobody has edited it
    pub(super) fn is_only_missing(&self, id: &str) -> Result<bool> {
        Ok(self.conn.query_row(
            &format!("SELECT EXISTS (SELECT 1 FROM notes WHERE id = ?1 AND {ONLY_MISSING})"), params![id], |row| row.get(0),
        )?)
    }

    /// The token of what the server lacks, and whether it had accepted that
    fn lacked_state(&self, id: &str) -> Result<(Option<String>, bool)> {
        let found = self.conn
            .query_row(
                &format!("SELECT missing_hash, lost_hash IS missing_hash FROM notes WHERE id = ?1 AND {LACKED_NOTE}"),
                params![id],
                |row| Ok((Some(row.get(0)?), row.get(1)?)),
            )
            .optional()?;
        Ok(found.unwrap_or_default())
    }

    pub fn is_in_conflict(&self, id: &str) -> Result<bool> {
        Ok(self.conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM note_sync_metadata WHERE note_id = ?1 AND last_sync_status = 'conflict')",
            params![id],
            |row| row.get(0),
        )?)
    }

    fn end_conflict(&self, id: &str) -> Result<()> {
        SyncRepository::new(self.conn).clear_conflict(id)
    }

    /// The server has a note just as it is here, so nothing of it is unsent.
    pub fn mark_accepted(&self, id: &str, token: &str, chain: &[String], now: DateTime<Utc>) -> Result<()> {
        self.conn.execute(
            "UPDATE notes SET content_hash = ?1, hash_chain = ?2, accepted_token = ?1, synced_at = ?3,
                needs_sync = 0, only_binned = 0, deleted_elsewhere = 0, missing_hash = NULL, lost_hash = NULL
             WHERE id = ?4",
            params![token, serde_json::to_string(chain)?, now.to_rfc3339(), id],
        )?;
        self.forget_held_deletion(id)?;
        self.end_conflict(id)
    }

    /// The server took a revision of a note that has changed since, and stays unsent.
    pub fn mark_earlier_accepted(&self, id: &str, token: &str, is_only_binned: bool, now: DateTime<Utc>) -> Result<()> {
        self.conn.execute(
            "UPDATE notes SET accepted_token = ?1, only_binned = ?2, needs_sync = 1, synced_at = ?3, missing_hash = NULL, lost_hash = NULL
             WHERE id = ?4",
            params![token, is_only_binned as i32, now.to_rfc3339(), id],
        )?;
        Ok(())
    }

    /// Have a note go up as it is, on top of what the server has, if that is known. A server
    /// without this revision may not have the note's versions either.
    pub fn mark_unsent(&self, id: &str, token: &str, accepted: Option<&str>) -> Result<()> {
        self.conn.execute(
            &format!(
                "UPDATE notes SET content_hash = ?1, accepted_token = ?2, needs_sync = 1,
                    only_binned = CASE WHEN needs_sync = 1 THEN only_binned ELSE 0 END,
                    missing_hash = CASE WHEN {IS_UNCHANGED} THEN ?1 END,
                    lost_hash = CASE WHEN (needs_sync = 0 AND accepted_token = ?1) OR lost_hash = ?1 THEN ?1 END
                 WHERE id = ?3"
            ),
            params![token, accepted, id],
        )?;
        self.send_versions_again(id)
    }

    pub fn send_versions_again(&self, id: &str) -> Result<()> {
        self.conn.execute("UPDATE note_versions SET pushed = 0 WHERE note_id = ?1", params![id])?;
        Ok(())
    }

    /// At the end of a pull from the beginning, have the notes and searches go up that no server
    /// ever accepted though nothing of them is marked as unsent: this pull would have brought
    /// them. Says whether there are any.
    pub fn send_what_nobody_has(&self) -> Result<bool> {
        const NEVER_ACCEPTED: &str = "needs_sync = 0 AND accepted_token IS NULL AND deleted_elsewhere = 0
            AND id NOT IN (SELECT id FROM held_deletions)
            AND id NOT IN (SELECT id FROM unverified_items WHERE kind = 'note')";
        self.conn.execute(
            &format!("UPDATE note_versions SET pushed = 0 WHERE note_id IN (SELECT id FROM notes WHERE {NEVER_ACCEPTED})"),
            [],
        )?;
        let notes = self.conn.execute(
            &format!("UPDATE notes SET needs_sync = 1, missing_hash = CASE WHEN {IS_UNCHANGED} THEN content_hash END WHERE {NEVER_ACCEPTED}"),
            [],
        )?;
        let searches = self.conn.execute(
            &format!(
                "UPDATE saved_searches SET needs_sync = 1, missing_hash = CASE WHEN {IS_UNCHANGED} THEN content_hash END
                 WHERE needs_sync = 0 AND sync_hash IS NULL
                    AND id NOT IN (SELECT id FROM unverified_items WHERE kind = 'search')"
            ),
            [],
        )?;
        Ok(notes + searches > 0)
    }

    /// The server has a note as it is here.
    pub fn mark_known(&self, id: &str, token: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE notes SET content_hash = ?1, accepted_token = ?1 WHERE id = ?2 AND needs_sync = 0 AND accepted_token IS NULL",
            params![token, id],
        )?;
        self.mark_files_complete(id)
    }

    /// Make a note a change of its own as it stands. False if there is none, or if it waits in a
    /// conflict.
    pub fn put_forward(&self, id: &str, key: &[u8; 32]) -> Result<bool> {
        let held = self.held(id, key)?;
        if held.row.is_none() || held.is_in_conflict {
            return Ok(false);
        }
        self.revise(id, key)?;
        Ok(true)
    }

    pub(super) fn twofold_token(&self, id: &str) -> Result<Option<String>> {
        Ok(self.conn.query_row("SELECT twofold_token FROM notes WHERE id = ?1", params![id], |row| row.get(0)).optional()?.flatten())
    }

    /// Give a note that is about to be in conflict the place that `beside` gives it. What a server accepted
    /// under `theirs`, the token that both sides have, may have been either.
    pub fn put_beside(&self, id: &str, revision: &Revision, theirs: Option<&str>) -> Result<()> {
        self.conn.execute(
            "UPDATE notes SET content_hash = ?1, parent_hash = ?2, hash_chain = ?3, accepted_token = NULL, needs_sync = 1,
                twofold_token = COALESCE(?4, twofold_token)
             WHERE id = ?5",
            params![revision.content_hash, revision.parent_hash, serde_json::to_string(&revision.hash_chain)?, theirs, id],
        )?;
        Ok(())
    }

    /// Have the user choose between a note and the server's side. Its own side stays unsent.
    pub fn put_in_conflict(&self, id: &str, token: &str, accepted: Option<&str>, theirs: &ConflictData) -> Result<()> {
        self.conn.execute(
            "UPDATE notes SET content_hash = ?1, accepted_token = ?2, needs_sync = 1, missing_hash = NULL, lost_hash = NULL WHERE id = ?3",
            params![token, accepted, id],
        )?;
        if !theirs.is_deletion() {
            self.forget_held_deletion(id)?;
        }
        SyncRepository::new(self.conn).set_conflict(id, theirs)
    }

    /// An unsent edit outlives the deletion that `revision` is built on. It stays in the bin if
    /// it was there, and is deleted elsewhere until the server takes it.
    pub fn rebase_on_deletion(&self, id: &str, revision: &Revision) -> Result<()> {
        self.conn.execute(
            "UPDATE notes SET content_hash = ?1, parent_hash = ?2, hash_chain = ?3, accepted_token = ?2,
                needs_sync = 1, only_binned = 0, deleted_elsewhere = 1
             WHERE id = ?4",
            params![revision.content_hash, revision.parent_hash, serde_json::to_string(&revision.hash_chain)?, id],
        )?;
        self.forget_held_deletion(id)?;
        self.send_versions_again(id)
    }

    /// Put a note that was deleted elsewhere into the bin, where its 30 days start, or go on. It
    /// has the deletion's revision, so that whoever takes it out builds on that.
    pub fn bin_as_deleted(&self, id: &str, chain: &[String], now: DateTime<Utc>) -> Result<()> {
        self.conn.execute(
            "UPDATE notes SET content_hash = ?1, parent_hash = ?2, hash_chain = ?3, accepted_token = ?1,
                deleted_at = CASE WHEN deleted = 1 THEN deleted_at ELSE ?4 END, deleted = 1,
                remote_deleted_at = COALESCE(remote_deleted_at, ?4), synced_at = COALESCE(synced_at, ?4),
                needs_sync = 0, only_binned = 0, deleted_elsewhere = 1
             WHERE id = ?5",
            params![chain.first(), chain.get(1), serde_json::to_string(chain)?, now.to_rfc3339(), id],
        )?;
        self.end_conflict(id)?;
        self.forget_held_deletion(id)?;
        self.send_versions_again(id)
    }

    /// Hold a deletion from a sealed account until the pull is over, as `hold_deletion` does, or
    /// until the user has answered.
    pub fn hold_sealed_deletion(&self, id: &str, chain: &[String]) -> Result<()> {
        self.conn.execute(
            "INSERT INTO held_deletions (id, token, hash_chain) VALUES (?1, ?2, ?3)
             ON CONFLICT (id) DO UPDATE SET token = excluded.token, hash_chain = excluded.hash_chain",
            params![id, chain.first(), serde_json::to_string(chain)?],
        )?;
        Ok(())
    }

    /// Whether this very deletion is held here
    pub fn holds_deletion(&self, id: &str, token: &str) -> Result<bool> {
        Ok(self.waiting_deletion(id)?.first().is_some_and(|held| held == token))
    }

    fn waiting_deletion(&self, id: &str) -> Result<Vec<String>> {
        let chain: Option<Option<String>> = self.conn
            .query_row("SELECT hash_chain FROM held_deletions WHERE id = ?1", params![id], |row| row.get(0))
            .optional()?;
        Ok(read_chain(chain.flatten().as_deref()).unwrap_or_default())
    }

    /// The deletions held that came from a sealed account, each with its chain
    pub(super) fn held_sealed_deletions(&self) -> Result<Vec<(String, Vec<String>)>> {
        let mut stmt = self.conn.prepare("SELECT id, hash_chain FROM held_deletions WHERE token IS NOT NULL")?;
        let rows = stmt.query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows.into_iter().filter_map(|(id, chain)| Some((id, read_chain(chain.as_deref())?))).collect())
    }

    /// A list of files is complete that is just what the server has.
    fn mark_files_complete(&self, id: &str) -> Result<()> {
        self.conn.execute("UPDATE notes SET attachments_complete = 1 WHERE id = ?1 AND attachments_complete = 0", params![id])?;
        Ok(())
    }

    /// Put a note into its history as its row is, readable or not, before the row is replaced.
    /// Says whether that made a version, which there is none of if the history has this state
    /// already.
    pub fn keep_in_history(&self, held: &HeldNote, id: &str, kept_for: KeptFor, now: DateTime<Utc>, key: &[u8; 32]) -> Result<bool> {
        // One that was deleted elsewhere has the deletion's token, which isn't this text's
        let goes_by_contents = kept_for == KeptFor::AllDespiteToken || held.is_deleted_elsewhere;
        let is_there = match &held.note {
            Some(note) if goes_by_contents => NoteVersionRepository::new(self.conn).has_state(note, None, key)?,
            None if goes_by_contents => false,
            _ => self.conn.query_row(
                "SELECT EXISTS (
                    SELECT 1 FROM note_versions
                    WHERE note_id = ?1 AND content_hash = ?2 AND (?3 OR version_key NOT LIKE ?1 || ':local:%')
                 )",
                params![id, &held.token, kept_for == KeptFor::ThisDevice],
                |row| row.get(0),
            )?,
        };
        if is_there {
            return Ok(false);
        }
        let version_key = match kept_for {
            KeptFor::ThisDevice => NoteVersion::device_only_key(id),
            KeptFor::All | KeptFor::AllDespiteToken => uuid::Uuid::new_v4().to_string(),
        };
        // A version under the token that both have may exist, and would hide this one
        let (token, has_parent) = if goes_by_contents { (&new_token(), false) } else { (&held.token, true) };
        self.conn.execute(
            "INSERT INTO note_versions (
                version_key, note_id, version, created_at, synced_at, content, tags, attachments, syntax_language,
                word_wrap, show_preview, color, reason, content_hash, parent_hash, extra
             )
             SELECT ?1, id, version, ?2, ?2, content, tags, attachments, syntax_language,
                word_wrap, 1, color, ?3, ?4, CASE WHEN ?6 THEN parent_hash END, extra
             FROM notes WHERE id = ?5",
            params![version_key, now.to_rfc3339(), VersionReason::Sync.to_string(), token, id, has_parent],
        )?;
        Ok(true)
    }
}

/// Whether two states of a note say the same in everything that its history keeps, and so
/// nothing is lost with one of them
pub fn has_same_contents(one: &NoteBody, other: &NoteBody) -> bool {
    let type_name = |body: &NoteBody| body.syntax_language.clone().unwrap_or_else(|| "markdown".to_string());
    one.content == other.content
        && one.tags == other.tags
        && one.attachments == other.attachments
        && one.word_wrap.unwrap_or(true) == other.word_wrap.unwrap_or(true)
        && type_name(one) == type_name(other)
        && one.color == other.color
        && one.extra == other.extra
}

/// The same of what it doesn't keep
pub fn has_same_flags(one: &NoteBody, other: &NoteBody) -> bool {
    (one.pinned, one.archived, one.locked, one.deleted) == (other.pinned, other.archived, other.locked, other.deleted)
}

/// The same of the dates
pub fn has_same_dates(one: &NoteBody, other: &NoteBody) -> bool {
    let dates = |body: &NoteBody| (body.created_at, body.modified_at, body.archived_at, body.locked_at, body.deleted_at);
    dates(one) == dates(other)
}

// ---------------------------------------------------------------- Versions

/// What is known of a version by its id
pub struct HeldVersionRow {
    pub row: StoredVersion,
    /// Its own token, or the one made from its date
    pub token: String,
    pub is_sent: bool,
}

impl NoteVersionRepository<'_> {
    pub fn held(&self, version_key: &str, key: &[u8; 32]) -> Result<Option<HeldVersionRow>> {
        let Some(row) = self.stored(version_key)? else {
            return Ok(None);
        };
        let token = match row.content_hash.clone().filter(|hash| !hash.is_empty()) {
            Some(token) => token,
            None => SealedSyncRepository::new(self.conn).legacy_token(ItemKind::Version, version_key, &row.created_at, key)?,
        };
        let is_sent = self.conn.query_row(
            "SELECT pushed FROM note_versions WHERE version_key = ?1",
            params![version_key],
            |row| Ok(row.get::<_, i32>(0)? != 0),
        )?;
        Ok(Some(HeldVersionRow { row, token, is_sent }))
    }

    /// Put a state of a note that isn't its row's into its history, with its own token, unless
    /// that has it already. Says whether it did. If its token stood for two states, a version that has it
    /// can be the other one, so it goes by the contents, and gets a new one.
    pub fn keep_state(&self, note: &Note, now: DateTime<Utc>, key: &[u8; 32]) -> Result<bool> {
        let is_twofold = note.content_hash.is_some() && note.content_hash == NoteRepository::new(self.conn).twofold_token(&note.id)?;
        let renamed = is_twofold.then(|| Note { content_hash: Some(new_token()), parent_hash: None, ..note.clone() });
        let note = renamed.as_ref().unwrap_or(note);
        if self.has_state(note, note.content_hash.as_deref(), key)? {
            return Ok(false);
        }
        let standing = Standing { content_hash: note.content_hash.clone(), parent_hash: note.parent_hash.clone(), ..Default::default() };
        self.insert_snapshot(&uuid::Uuid::new_v4().to_string(), note, &standing, now, VersionReason::Sync, key)?;
        Ok(true)
    }

    /// Store a version from the server, as `version_from` gives it.
    pub fn insert_from_server(&self, version: &StoredVersion) -> Result<()> {
        self.insert_as_read(version, true)
    }

    /// Add a version to a copy of a note, to be sent with that, unless it's there. A sync of the copy
    /// can have given its id to another, and then it gets `other_key`.
    pub fn insert_unless_kept(&self, version: &StoredVersion, other_key: &str) -> Result<()> {
        let time_of = |version: &StoredVersion| version.created_at.parse::<DateTime<Utc>>().ok();
        let Some(held) = self.stored(&version.version_key)? else {
            return self.insert_as_read(version, false);
        };
        if held.content_hash == version.content_hash || time_of(&held) == time_of(version) || self.stored(other_key)?.is_some() {
            return Ok(());
        }
        self.insert_as_read(&StoredVersion { version_key: other_key.to_string(), ..version.clone() }, false)
    }

    fn insert_as_read(&self, version: &StoredVersion, is_pushed: bool) -> Result<()> {
        self.conn.execute(
            "INSERT INTO note_versions (
                version_key, note_id, version, created_at, synced_at, content, tags, attachments, syntax_language,
                word_wrap, show_preview, color, reason, content_hash, parent_hash, extra, pushed
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17)",
            params![
                &version.version_key,
                &version.note_id,
                version.version,
                &version.created_at,
                &version.synced_at,
                &version.content,
                &version.tags,
                &version.attachments,
                &version.syntax_language,
                version.word_wrap.map(|value| value as i32),
                version.show_preview.map(|value| value as i32),
                &version.color,
                &version.reason,
                &version.content_hash,
                &version.parent_hash,
                &version.extra,
                is_pushed,
            ],
        )?;
        Ok(())
    }

    pub fn set_number(&self, version_key: &str, number: i32) -> Result<()> {
        self.conn.execute("UPDATE note_versions SET version = ?1 WHERE version_key = ?2 AND version <> ?1", params![number, version_key])?;
        Ok(())
    }

    /// Another device used a version's id for another state, so this one goes on under a new
    /// id, and is to be sent.
    pub fn give_new_id(&self, version_key: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE note_versions SET version_key = ?1, pushed = 0 WHERE version_key = ?2",
            params![uuid::Uuid::new_v4().to_string(), version_key],
        )?;
        Ok(())
    }

    /// The ids of a note's versions that the server hasn't got and may have
    pub fn unsent_ids(&self, note_id: &str) -> Result<Vec<String>> {
        let mut stmt = self.conn.prepare(
            "SELECT version_key FROM note_versions
             WHERE pushed = 0 AND note_id = ?1 AND version_key NOT LIKE ?1 || ':local:%' ORDER BY version_key",
        )?;
        let ids = stmt.query_map(params![note_id], |row| row.get(0))?.collect::<rusqlite::Result<_>>()?;
        Ok(ids)
    }

    /// Every version of a note as stored, for the common ancestor of a conflict
    pub fn all_stored(&self, note_id: &str) -> Result<Vec<StoredVersion>> {
        let mut stmt = self.conn.prepare("SELECT version_key FROM note_versions WHERE note_id = ?1 AND content_hash IS NOT NULL")?;
        let ids = stmt.query_map(params![note_id], |row| row.get(0))?.collect::<rusqlite::Result<Vec<String>>>()?;
        ids.iter().filter_map(|id| self.stored(id).transpose()).collect()
    }
}

// ---------------------------------------------------------------- Saved searches

impl SavedSearchRepository<'_> {
    pub fn held(&self, id: &str, key: &[u8; 32]) -> Result<Option<HeldSearch>> {
        let Some(row) = self.stored(id)? else {
            return Ok(None);
        };
        let is_unsent = self.is_unsent(id)?;
        let is_only_missing = self.conn.query_row(
            &format!("SELECT EXISTS (SELECT 1 FROM saved_searches WHERE id = ?1 AND {ONLY_MISSING})"), params![id], |row| row.get(0),
        )?;
        let standing = Standing {
            content_hash: row.content_hash.clone(),
            parent_hash: row.parent_hash.clone(),
            hash_chain: read_chain(row.hash_chain.as_deref()),
            accepted_token: row.sync_hash.clone(),
        };
        let standing = standing.completed(is_unsent, || {
            SealedSyncRepository::new(self.conn).legacy_token(ItemKind::Search, id, date_for_token(&row.modified_at, row.sent_date.as_deref()), key)
        })?;
        Ok(Some(HeldSearch {
            chain: repair_chain(&standing.item()),
            token: standing.content_hash.context("Every search has a token by now")?,
            accepted: standing.accepted_token,
            is_unsent,
            is_only_missing,
            row,
        }))
    }

    /// Make a search a change of its own as it stands. False if there is none.
    pub fn put_forward(&self, id: &str, key: &[u8; 32]) -> Result<bool> {
        let Some(held) = self.held(id, key)? else {
            return Ok(false);
        };
        let standing = Standing {
            content_hash: Some(held.token), parent_hash: held.row.parent_hash, hash_chain: Some(held.chain), accepted_token: held.accepted,
        };
        self.revise(id, &standing)?;
        Ok(true)
    }

    /// The server has a search as it is here.
    pub fn mark_known(&self, id: &str, token: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE saved_searches SET content_hash = ?1, sync_hash = ?1 WHERE id = ?2 AND needs_sync = 0 AND sync_hash IS NULL",
            params![token, id],
        )?;
        Ok(())
    }

    /// One goes up as it is, which is no edit
    pub fn mark_only_missing(&self, id: &str) -> Result<()> {
        self.conn.execute("UPDATE saved_searches SET missing_hash = content_hash WHERE id = ?1", params![id])?;
        Ok(())
    }

    /// Store a row just as it is given: what a server has, or this device's own with another
    /// place in its chain.
    pub fn put(&self, search: &StoredSearch) -> Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO saved_searches (
                id, name, query, sort_order, created_at, modified_at, synced_at, deleted, deleted_at, version,
                needs_sync, content_hash, parent_hash, hash_chain, sync_hash, extra, brought, missing_hash
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16,
                COALESCE((SELECT brought FROM saved_searches WHERE id = ?1), 0),
                CASE WHEN ?11 = 1 THEN (SELECT missing_hash FROM saved_searches WHERE id = ?1) END)",
            params![
                &search.id,
                &search.name,
                &search.query,
                search.sort_order,
                &search.created_at,
                &search.modified_at,
                &search.synced_at,
                search.deleted as i32,
                &search.deleted_at,
                search.version,
                search.needs_sync as i32,
                &search.content_hash,
                &search.parent_hash,
                &search.hash_chain,
                &search.sync_hash,
                &search.extra,
            ],
        )?;
        Ok(())
    }
}
