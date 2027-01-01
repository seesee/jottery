use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use tracing::warn;
use rusqlite::{params, Connection, OptionalExtension};

use super::atomically;
use super::joining::ONLY_MISSING;
use super::sealed::{decrypt_extra, encrypt_extra, SealedSyncRepository};
use crate::crypto::{update_hash_chain, CryptoService, EncryptedData};
use crate::models::{sync::SentDate, Attachment, Note, SyntaxLanguage};

/// The columns every note query reads, in the order `StoredNote::read` expects.
const NOTE_COLUMNS: &str = "id, created_at, modified_at, synced_at, content, tags, attachments,
    pinned, archived, archived_at, locked, locked_at, deleted, deleted_at, sync_hash, version,
    word_wrap, syntax_language, color, content_hash, parent_hash, hash_chain,
    show_preview, needs_sync, attachments_complete, only_binned, deleted_elsewhere, accepted_token, extra, sent_date";

/// Notes that were read, and how many rows couldn't be.
///
/// A row is unreadable when it's stored under another key or it's damaged. Callers
/// that show the list should say so, because the vault otherwise just looks short.
#[derive(Debug, Default)]
pub struct NoteList {
    pub notes: Vec<Note>,
    pub unreadable: usize,
}

/// A notes row as stored, before any decryption.
pub struct StoredNote {
    pub id: String,
    pub created_at: String,
    pub modified_at: String,
    pub synced_at: Option<String>,
    pub content: String,
    pub tags: String,
    pub attachments: String,
    pub pinned: bool,
    pub archived: bool,
    pub archived_at: Option<String>,
    pub locked: bool,
    pub locked_at: Option<String>,
    pub deleted: bool,
    pub deleted_at: Option<String>,
    pub sync_hash: Option<String>,
    pub version: i32,
    pub word_wrap: bool,
    pub syntax_language: String,
    pub color: Option<String>,
    pub content_hash: Option<String>,
    pub parent_hash: Option<String>,
    pub hash_chain: Option<String>,
    pub show_preview: Option<bool>,
    pub needs_sync: bool,
    pub attachments_complete: bool,
    pub only_binned: bool,
    pub deleted_elsewhere: bool,
    pub accepted_token: Option<String>,
    pub extra: Option<String>,
    /// See `date_for_token`
    pub sent_date: Option<String>,
}

impl StoredNote {
    fn read(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get(0)?,
            created_at: row.get(1)?,
            modified_at: row.get(2)?,
            synced_at: row.get(3)?,
            content: row.get(4)?,
            tags: row.get(5)?,
            attachments: row.get(6)?,
            pinned: row.get::<_, i32>(7)? != 0,
            archived: row.get::<_, i32>(8)? != 0,
            archived_at: row.get(9)?,
            locked: row.get::<_, i32>(10)? != 0,
            locked_at: row.get(11)?,
            deleted: row.get::<_, i32>(12)? != 0,
            deleted_at: row.get(13)?,
            sync_hash: row.get(14)?,
            version: row.get(15)?,
            word_wrap: row.get::<_, i32>(16)? != 0,
            syntax_language: row.get(17)?,
            color: row.get(18)?,
            content_hash: row.get(19)?,
            parent_hash: row.get(20)?,
            hash_chain: row.get(21)?,
            show_preview: row.get::<_, Option<i32>>(22)?.map(|value| value != 0),
            needs_sync: row.get::<_, i32>(23)? != 0,
            attachments_complete: row.get::<_, i32>(24)? != 0,
            only_binned: row.get::<_, i32>(25)? != 0,
            deleted_elsewhere: row.get::<_, i32>(26)? != 0,
            accepted_token: row.get(27)?,
            extra: row.get(28)?,
            sent_date: row.get(29)?,
        })
    }

    fn decrypt(self, crypto: &CryptoService, key: &[u8; 32]) -> Result<Note> {
        let encrypted_content: EncryptedData = serde_json::from_str(&self.content)?;
        let encrypted_tags: EncryptedData = serde_json::from_str(&self.tags)?;

        // A stored timestamp that won't parse loses that timestamp, not the note.
        let optional_time = |text: Option<String>| text.and_then(|t| t.parse().ok());
        let (syntax_language, syntax_unknown) = SyntaxLanguage::from_stored(&self.syntax_language);

        Ok(Note {
            content: crypto.decrypt_text(&encrypted_content, key)?,
            tags: crypto.decrypt_json(&encrypted_tags, key)?,
            attachments: serde_json::from_str::<Vec<Attachment>>(&self.attachments)?,
            created_at: self.created_at.parse()?,
            modified_at: self.modified_at.parse()?,
            synced_at: optional_time(self.synced_at),
            archived_at: optional_time(self.archived_at),
            locked_at: optional_time(self.locked_at),
            deleted_at: optional_time(self.deleted_at),
            hash_chain: self.hash_chain.and_then(|json| serde_json::from_str(&json).ok()),
            syntax_language,
            syntax_unknown,
            id: self.id,
            pinned: self.pinned,
            archived: self.archived,
            locked: self.locked,
            deleted: self.deleted,
            sync_hash: self.sync_hash,
            version: self.version,
            word_wrap: self.word_wrap,
            color: self.color,
            content_hash: self.content_hash,
            parent_hash: self.parent_hash,
            show_preview: self.show_preview,
            needs_sync: self.needs_sync,
            attachments_complete: self.attachments_complete,
            only_binned: self.only_binned,
            deleted_elsewhere: self.deleted_elsewhere,
            accepted_token: self.accepted_token,
            extra: decrypt_extra(crypto, self.extra.as_deref(), key),
        })
    }
}

/// The date for a note that is to come back after it was permanently deleted elsewhere.
/// The server takes it only if it's later than the deletion, which this device's clock may
/// be behind.
///
/// It's never over a day ahead of this device's clock. The time comes from the server, and
/// one that made it up could otherwise date the note so far ahead that no honest server
/// would take it.
pub fn date_to_outlast(deleted_at: Option<DateTime<Utc>>) -> DateTime<Utc> {
    let now = Utc::now();
    let latest = now + chrono::Duration::hours(24);
    deleted_at
        .and_then(|at| at.checked_add_signed(chrono::Duration::milliseconds(1)))
        .map_or(now, |earliest| earliest.clamp(now, latest))
}

/// A note waiting for its conflict to be resolved. Its local side is only here.
pub(super) const IN_CONFLICT: &str =
    "notes.id IN (SELECT note_id FROM note_sync_metadata WHERE last_sync_status = 'conflict')";

/// A note with something the server hasn't got, which a deletion made on another device
/// mustn't remove. Being put in the bin doesn't count, if that is all that is unsent:
/// `delete` records the hash the server had in `sync_hash`, and `only_binned` for a token. Nor does
/// one that goes up only because the server lacks it.
fn has_unsent_change_sql() -> String {
    format!(
        "({IN_CONFLICT} OR (notes.needs_sync = 1 AND notes.only_binned = 0 AND NOT ({ONLY_MISSING}) AND (
            notes.deleted = 0 OR notes.content_hash IS NULL OR notes.content_hash IS NOT notes.sync_hash
        )))"
    )
}

/// Repository for note operations
pub struct NoteRepository<'a> {
    pub(super) conn: &'a Connection,
    pub(super) crypto: CryptoService,
}

/// A note's content hash, parent hash and hash chain, as stored in its row
type HashFields = (Option<String>, Option<String>, Option<Vec<String>>);

impl<'a> NoteRepository<'a> {
    /// Create a new note repository
    pub fn new(conn: &'a Connection) -> Self {
        Self {
            conn,
            crypto: CryptoService::new(),
        }
    }

    /// Create a note that was made on this device (encrypted).
    ///
    /// Once it has joined a sealed account, the note's state is always a new one, also if
    /// it's a copy of a note that has a token.
    pub fn create(&self, note: &Note, key: &[u8; 32]) -> Result<()> {
        atomically(self.conn, || {
            if !self.is_joined()? {
                return self.create_as_given(note, key);
            }
            let mut made = Note { synced_at: None, sync_hash: None, deleted_elsewhere: false, ..note.clone() };
            self.give_first_token(&mut made)?;
            self.insert(&made, key)
        })
    }

    /// Add a note as it comes: from a server, a backup, or this device if it hasn't joined.
    ///
    /// An unsent one without a hash starts its hash chain, so the server can tell later
    /// copies apart. One that already has a hash came from somewhere that gave it one.
    pub fn create_as_given(&self, note: &Note, key: &[u8; 32]) -> Result<()> {
        if !note.needs_sync || note.content_hash.is_some() {
            return self.insert(note, key);
        }
        atomically(self.conn, || {
            let mut made = note.clone();
            if self.is_joined()? {
                self.give_first_token(&mut made)?;
            } else {
                let hash = self.crypto.compute_content_hash(&made, key);
                made.hash_chain = Some(update_hash_chain(&hash, None));
                made.content_hash = Some(hash);
            }
            self.insert(&made, key)
        })
    }

    fn insert(&self, note: &Note, key: &[u8; 32]) -> Result<()> {
        // Encrypt content and tags
        let encrypted_content = self.crypto.encrypt_text(&note.content, key)?;
        let encrypted_tags = self.crypto.encrypt_json(&note.tags, key)?;

        // Serialize attachments
        let attachments_json = serde_json::to_string(&note.attachments)
            .context("Failed to serialize attachments")?;

        // Serialize hash chain (if present)
        let hash_chain_json = note.hash_chain.as_ref()
            .map(serde_json::to_string)
            .transpose()
            .context("Failed to serialize hash chain")?;

        self.conn.execute(
            "INSERT INTO notes (
                id, created_at, modified_at, synced_at, content, tags, attachments,
                pinned, archived, archived_at, locked, locked_at, deleted, deleted_at, sync_hash, version, word_wrap, syntax_language, color,
                content_hash, parent_hash, hash_chain, show_preview, needs_sync, attachments_complete,
                only_binned, deleted_elsewhere, accepted_token, extra
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23, ?24, ?25, ?26, ?27, ?28, ?29)",
            params![
                &note.id,
                note.created_at.to_rfc3339(),
                note.modified_at.to_rfc3339(),
                note.synced_at.map(|dt| dt.to_rfc3339()),
                serde_json::to_string(&encrypted_content)?,
                serde_json::to_string(&encrypted_tags)?,
                attachments_json,
                note.pinned as i32,
                note.archived as i32,
                note.archived_at.map(|dt| dt.to_rfc3339()),
                note.locked as i32,
                note.locked_at.map(|dt| dt.to_rfc3339()),
                note.deleted as i32,
                note.deleted_at.map(|dt| dt.to_rfc3339()),
                &note.sync_hash,
                note.version,
                note.word_wrap as i32,
                note.syntax_name(),
                &note.color,
                &note.content_hash,
                &note.parent_hash,
                hash_chain_json,
                note.show_preview.map(|value| value as i32),
                note.needs_sync as i32,
                note.attachments_complete as i32,
                note.only_binned as i32,
                note.deleted_elsewhere as i32,
                &note.accepted_token,
                encrypt_extra(&self.crypto, &note.extra, &note.attachments, key)?,
            ],
        )?;

        Ok(())
    }

    /// Get a note by ID (decrypted)
    pub fn get(&self, id: &str, key: &[u8; 32]) -> Result<Option<Note>> {
        let sql = format!("SELECT {NOTE_COLUMNS} FROM notes WHERE id = ?1");
        let stored = self.conn
            .query_row(&sql, params![id], StoredNote::read)
            .optional()?;

        stored.map(|note| note.decrypt(&self.crypto, key)).transpose()
    }

    /// The same, and none too if its row is damaged and won't open, now or later. An error is one
    /// of the database, which says nothing about the note.
    pub fn get_if_readable(&self, id: &str, key: &[u8; 32]) -> Result<Option<Note>> {
        self.get(id, key).or_else(|error| match error.downcast_ref::<rusqlite::Error>() {
            Some(rusqlite::Error::SqliteFailure(..) | rusqlite::Error::SqlInputError { .. }) => Err(error),
            _ => Ok(None),
        })
    }

    /// A note's row as it is, for sealing: what `get` leaves out because it can't be read has
    /// to be known there.
    pub fn stored(&self, id: &str) -> Result<Option<StoredNote>> {
        let sql = format!("SELECT {NOTE_COLUMNS} FROM notes WHERE id = ?1");
        Ok(self.conn.query_row(&sql, params![id], StoredNote::read).optional()?)
    }

    /// Remember how the server wrote the date of a note that it just sent.
    pub fn keep_sent_date(&self, id: &str, date: &SentDate) -> Result<()> {
        self.conn.execute(
            "UPDATE notes SET sent_date = ?1 WHERE id = ?2 AND sent_date IS NOT ?1",
            params![date.text_to_keep(), id],
        )?;
        Ok(())
    }

    /// Run a note query, keeping every row that can be read and counting the rest.
    fn query_notes(&self, filter: &str, params: impl rusqlite::Params, key: &[u8; 32]) -> Result<NoteList> {
        let sql = format!("SELECT {NOTE_COLUMNS} FROM notes {filter}");
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(params, StoredNote::read)?;

        let mut list = NoteList::default();
        for row in rows {
            let stored = match row {
                Ok(stored) => stored,
                Err(e) => {
                    warn!("[NoteRepository] Skipping row with read error: {e}");
                    list.unreadable += 1;
                    continue;
                }
            };

            let note_id = stored.id.clone();
            match stored.decrypt(&self.crypto, key) {
                Ok(note) => list.notes.push(note),
                Err(e) => {
                    warn!("[NoteRepository] Skipping undecryptable note {note_id}: {e}");
                    list.unreadable += 1;
                }
            }
        }
        if list.unreadable > 0 {
            warn!("[NoteRepository] {} notes could not be read", list.unreadable);
        }

        Ok(list)
    }

    /// The stored hash fields, with this version of the note added on top if it differs.
    ///
    /// These come from the row, not from `note`, which may be an older copy from memory.
    fn advance_hash_chain(&self, note: &Note, key: &[u8; 32]) -> Result<HashFields> {
        let stored: Option<(Option<String>, Option<String>, Option<String>)> = self.conn
            .query_row(
                "SELECT content_hash, parent_hash, hash_chain FROM notes WHERE id = ?1",
                params![&note.id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;

        let (stored_hash, stored_parent, stored_chain) = stored.unwrap_or_default();
        let stored_chain: Option<Vec<String>> = stored_chain.and_then(|json| serde_json::from_str(&json).ok());

        let hash = self.crypto.compute_content_hash(note, key);
        if stored_hash.as_deref() == Some(hash.as_str()) {
            return Ok((stored_hash, stored_parent, stored_chain));
        }

        let chain = update_hash_chain(&hash, stored_chain.as_deref());
        Ok((Some(hash), stored_hash, Some(chain)))
    }

    /// Not joined: what a change does to a note's sync state.
    ///
    /// What sealed sync keeps comes from the row, like the hashes. Any edit is more than being
    /// in the bin. A note that was deleted elsewhere stays so, out of the bin too, until a
    /// server accepts the change.
    pub(super) fn stamp_unjoined(&self, changed: &mut Note, key: &[u8; 32]) -> Result<()> {
        let (content_hash, parent_hash, hash_chain) = self.advance_hash_chain(changed, key)?;
        let (deleted_elsewhere, accepted_token, extra): (bool, Option<String>, Option<String>) = self.conn
            .query_row(
                "SELECT deleted_elsewhere, accepted_token, extra FROM notes WHERE id = ?1",
                params![&changed.id],
                |row| Ok((row.get::<_, i32>(0)? != 0, row.get(1)?, row.get(2)?)),
            )
            .optional()?
            .unwrap_or_default();

        changed.content_hash = content_hash;
        changed.parent_hash = parent_hash;
        changed.hash_chain = hash_chain;
        changed.needs_sync = true;
        changed.only_binned = false;
        changed.deleted_elsewhere = deleted_elsewhere;
        changed.accepted_token = accepted_token;
        changed.extra = decrypt_extra(&self.crypto, extra.as_deref(), key);
        Ok(())
    }

    /// A change to every field that differs, as an edit makes it
    #[cfg(test)]
    pub fn update(&self, note: &Note, key: &[u8; 32]) -> Result<()> {
        self.change(note, key, super::History::Unchanged, |stored| {
            *stored = Note { extra: stored.extra.clone(), ..note.clone() };
            Ok(())
        })?;
        Ok(())
    }

    /// Write a note exactly as given, hash fields and sync state included. This is for
    /// what arrives from elsewhere. A change made here goes through `change`.
    pub fn store_as_given(&self, note: &Note, key: &[u8; 32]) -> Result<()> {
        // Encrypt content and tags
        let encrypted_content = self.crypto.encrypt_text(&note.content, key)?;
        let encrypted_tags = self.crypto.encrypt_json(&note.tags, key)?;

        let attachments_json = serde_json::to_string(&note.attachments)?;

        // Serialize hash chain (if present)
        let hash_chain_json = note.hash_chain.as_ref()
            .map(serde_json::to_string)
            .transpose()
            .context("Failed to serialize hash chain")?;

        self.conn.execute(
            "UPDATE notes SET
                modified_at = ?1, synced_at = ?2, content = ?3, tags = ?4, attachments = ?5,
                pinned = ?6, archived = ?7, archived_at = ?8, locked = ?9, locked_at = ?10,
                deleted = ?11, deleted_at = ?12, sync_hash = ?13, version = ?14,
                word_wrap = ?15, syntax_language = ?16, color = ?17,
                content_hash = ?18, parent_hash = ?19, hash_chain = ?20,
                show_preview = ?21, needs_sync = ?22, attachments_complete = ?23,
                remote_deleted_at = CASE WHEN ?11 = 0 THEN NULL ELSE remote_deleted_at END,
                only_binned = ?24, deleted_elsewhere = ?25, accepted_token = ?26, extra = ?27
             WHERE id = ?28",
            params![
                note.modified_at.to_rfc3339(),
                note.synced_at.map(|dt| dt.to_rfc3339()),
                serde_json::to_string(&encrypted_content)?,
                serde_json::to_string(&encrypted_tags)?,
                attachments_json,
                note.pinned as i32,
                note.archived as i32,
                note.archived_at.map(|dt| dt.to_rfc3339()),
                note.locked as i32,
                note.locked_at.map(|dt| dt.to_rfc3339()),
                note.deleted as i32,
                note.deleted_at.map(|dt| dt.to_rfc3339()),
                &note.sync_hash,
                note.version,
                note.word_wrap as i32,
                note.syntax_name(),
                &note.color,
                &note.content_hash,
                &note.parent_hash,
                hash_chain_json,
                note.show_preview.map(|value| value as i32),
                note.needs_sync as i32,
                note.attachments_complete as i32,
                note.only_binned as i32,
                note.deleted_elsewhere as i32,
                &note.accepted_token,
                encrypt_extra(&self.crypto, &note.extra, &note.attachments, key)?,
                &note.id,
            ],
        )?;

        Ok(())
    }

    /// Hard delete a note (records deletion for sync)
    #[cfg(test)]
    pub fn hard_delete(&self, id: &str) -> Result<()> {
        let now = Utc::now();

        // Record the deletion for sync before removing the note
        self.conn.execute(
            "INSERT OR REPLACE INTO note_deletions (id, deleted_at, synced) VALUES (?1, ?2, 0)",
            params![id, now.to_rfc3339()],
        )?;

        // Now delete the note
        self.conn.execute("DELETE FROM notes WHERE id = ?1", params![id])?;
        Ok(())
    }

    /// List all notes (excluding deleted and archived by default)
    pub fn list(&self, include_deleted: bool, key: &[u8; 32]) -> Result<Vec<Note>> {
        let filter = if include_deleted {
            "ORDER BY modified_at DESC"
        } else {
            "WHERE deleted = 0 AND archived = 0 ORDER BY modified_at DESC"
        };
        Ok(self.query_notes(filter, [], key)?.notes)
    }

    /// Every note that isn't deleted, archived ones included, and a count of rows
    /// that couldn't be read.
    pub fn list_not_deleted(&self, key: &[u8; 32]) -> Result<NoteList> {
        self.query_notes("WHERE deleted = 0 ORDER BY modified_at DESC", [], key)
    }

    /// Every note in the vault, deleted or not, and a count of rows that couldn't
    /// be read. Whatever copies the whole vault needs that count.
    pub fn list_everything(&self, key: &[u8; 32]) -> Result<NoteList> {
        self.query_notes("ORDER BY modified_at DESC", [], key)
    }

    /// Get notes modified after a specific timestamp (for sync)
    #[allow(dead_code)] // Only tests call this
    pub fn get_modified_after(
        &self,
        timestamp: DateTime<Utc>,
        key: &[u8; 32],
    ) -> Result<Vec<Note>> {
        let list = self.query_notes(
            "WHERE modified_at > ?1 ORDER BY modified_at DESC",
            params![timestamp.to_rfc3339()],
            key,
        )?;
        Ok(list.notes)
    }

    /// Notes with a change for the server. A note waiting for its conflict to be
    /// resolved stays here, because pushing it again would only be refused again.
    pub fn get_pending(&self, key: &[u8; 32]) -> Result<NoteList> {
        self.query_notes(
            "WHERE needs_sync = 1 AND id NOT IN (
                SELECT note_id FROM note_sync_metadata WHERE last_sync_status = 'conflict'
             ) ORDER BY modified_at ASC",
            [],
            key,
        )
    }

    /// How many notes [`get_pending`](Self::get_pending) would return, without reading them
    pub fn count_pending(&self) -> Result<usize> {
        let count: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM notes WHERE needs_sync = 1 AND id NOT IN (
                SELECT note_id FROM note_sync_metadata WHERE last_sync_status = 'conflict'
             )",
            [],
            |row| row.get(0),
        )?;
        Ok(count as usize)
    }

    /// The server has this note as `pushed`. If it changed again since being read for
    /// the push, that later change still counts as pending. A pin or a colour leaves
    /// modified_at alone, so the hash has to match too, and nobody's hash covers deleted.
    pub fn mark_pushed(&self, pushed: &Note, synced_at: DateTime<Utc>) -> Result<()> {
        self.conn.execute(
            "UPDATE notes SET needs_sync = 0, synced_at = ?1, only_binned = 0
             WHERE id = ?2 AND modified_at = ?3 AND content_hash IS ?4 AND deleted = ?5",
            params![
                synced_at.to_rfc3339(),
                &pushed.id,
                pushed.modified_at.to_rfc3339(),
                &pushed.content_hash,
                pushed.deleted as i32,
            ],
        )?;
        // This the server has, whatever has changed here since
        self.conn.execute(
            "UPDATE notes SET accepted_token = ?1, deleted_elsewhere = 0 WHERE id = ?2",
            params![&pushed.content_hash, &pushed.id],
        )?;
        self.forget_held_deletion(&pushed.id)
    }

    /// The server has this note, so a deletion of it waiting for the user's answer is out
    /// of date, and a yes mustn't take the note away.
    pub fn forget_held_deletion(&self, id: &str) -> Result<()> {
        self.conn.execute("DELETE FROM held_deletions WHERE id = ?1", params![id])?;
        Ok(())
    }

    /// The server won't take this note, which has nothing else unsent, because it was
    /// permanently deleted after this change. Stop sending it, and treat it as any other
    /// deletion from the server, unless it's changed since it was read for the push: an
    /// edit later than the deletion beats the deletion, so that one goes on the next push.
    pub fn hold_skipped_note(&self, pushed: &Note) -> Result<()> {
        let unchanged = self.conn.execute(
            "UPDATE notes SET needs_sync = 0, only_binned = 0
             WHERE id = ?1 AND modified_at = ?2 AND content_hash IS ?3 AND deleted = ?4",
            params![&pushed.id, pushed.modified_at.to_rfc3339(), &pushed.content_hash, pushed.deleted as i32],
        )?;

        if unchanged > 0 {
            self.hold_deletion(&pushed.id)?;
        }
        Ok(())
    }

    /// Give a note from an older build its first hash, unless it's changed and got one.
    pub fn set_first_hash(&self, id: &str, hash: &str, chain: &[String]) -> Result<()> {
        self.conn.execute(
            "UPDATE notes SET content_hash = ?1, hash_chain = ?2 WHERE id = ?3 AND content_hash IS NULL",
            params![hash, serde_json::to_string(chain)?, id],
        )?;
        Ok(())
    }

    /// Whether this vault has a row for this note, readable or not
    pub fn exists(&self, id: &str) -> Result<bool> {
        Ok(self.conn
            .query_row("SELECT 1 FROM notes WHERE id = ?1", params![id], |_| Ok(()))
            .optional()?
            .is_some())
    }

    /// The notes with nothing unsent, for a first sync, which sends those too. What another
    /// device deleted stays out: the server has that already, or let it go.
    pub fn get_settled(&self, key: &[u8; 32]) -> Result<NoteList> {
        self.query_notes(
            &format!(
                "WHERE needs_sync = 0 AND NOT (deleted = 1 AND remote_deleted_at IS NOT NULL)
                 AND NOT {IN_CONFLICT} ORDER BY modified_at ASC"
            ),
            [],
            key,
        )
    }

    /// Mark as pending the notes a first sync sent and got no answer about, so that they go
    /// again. One since deleted elsewhere has nowhere to go.
    pub fn mark_undelivered_pending<'b>(&self, ids: impl IntoIterator<Item = &'b String>) -> Result<()> {
        for id in ids {
            self.conn.execute(
                "UPDATE notes SET needs_sync = 1
                 WHERE id = ?1 AND NOT (deleted = 1 AND remote_deleted_at IS NOT NULL)
                    AND id NOT IN (SELECT id FROM held_deletions)",
                params![id],
            )?;
        }
        Ok(())
    }

    /// Whether this note has something the server hasn't got, apart from being in the bin.
    pub fn has_unsent_change(&self, id: &str) -> Result<bool> {
        Ok(self.conn.query_row(
            &format!("SELECT EXISTS (SELECT 1 FROM notes WHERE id = ?1 AND {})", has_unsent_change_sql()),
            params![id],
            |row| row.get(0),
        )?)
    }

    /// Whether this note has something no server has accepted: it's marked as changed, or in a
    /// conflict nobody has settled, or was never accepted at all. Being in the bin counts,
    /// unlike for `has_unsent_change`.
    pub fn is_unsent(&self, id: &str) -> Result<bool> {
        Ok(self.conn.query_row(
            &format!(
                "SELECT EXISTS (SELECT 1 FROM notes
                 WHERE id = ?1 AND (needs_sync = 1 OR synced_at IS NULL OR {IN_CONFLICT}))"
            ),
            params![id],
            |row| row.get(0),
        )?)
    }

    /// The last revision a server accepted, or that was taken from one, if that is known.
    #[cfg(test)]
    pub fn accepted_token(&self, id: &str) -> Result<Option<String>> {
        Ok(self.conn
            .query_row("SELECT accepted_token FROM notes WHERE id = ?1", params![id], |row| row.get(0))
            .optional()?
            .flatten())
    }

    /// Whether another device deleted this note for good, though it's still here. That takes
    /// in one the user is being asked about, which isn't in the bin yet.
    pub fn is_deleted_elsewhere(&self, id: &str) -> Result<bool> {
        Ok(self.conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM notes
             WHERE id = ?1 AND (deleted_elsewhere = 1 OR id IN (SELECT id FROM held_deletions)))",
            params![id],
            |row| row.get(0),
        )?)
    }

    /// Keep a note that was deleted elsewhere at `deleted_at`, or no earlier than that, for
    /// its unsent change. The server takes back only a note modified later than its deletion,
    /// so unless it was, it gets a later date. A conflict is left for the user to resolve.
    ///
    /// The server dropped the note's history with it, so all of that goes back too.
    pub fn outlast_deletion(&self, id: &str, deleted_at: DateTime<Utc>) -> Result<()> {
        let modified_at: Option<String> = self.conn
            .query_row(
                &format!("SELECT modified_at FROM notes WHERE id = ?1 AND NOT {IN_CONFLICT}"),
                params![id],
                |row| row.get(0),
            )
            .optional()?;

        if modified_at.is_some_and(|text| text.parse::<DateTime<Utc>>().map_or(true, |at| at <= deleted_at)) {
            self.conn.execute(
                "UPDATE notes SET modified_at = ?1, needs_sync = 1 WHERE id = ?2",
                params![date_to_outlast(Some(deleted_at)).to_rfc3339(), id],
            )?;
        }
        self.conn.execute("UPDATE note_versions SET pushed = 0 WHERE note_id = ?1", params![id])?;
        Ok(())
    }

    /// Mark as pending every note changed since the last sync, which is how a restore
    /// decides what the server hasn't seen. A device that hasn't synced marks none: its
    /// first sync sends every note anyway, and a restored note isn't an edit, which would
    /// outlast a deletion made elsewhere since the backup.
    pub fn mark_changed_since_last_sync(&self) -> Result<usize> {
        Ok(self.conn.execute(
            "UPDATE notes SET needs_sync = 1
             WHERE modified_at > (SELECT last_sync_at FROM sync_metadata WHERE id = 1)",
            [],
        )?)
    }

    /// Count notes (excluding deleted and archived by default)
    #[allow(dead_code)] // Only tests call this
    pub fn count(&self, include_deleted: bool) -> Result<i64> {
        let query = if include_deleted {
            "SELECT COUNT(*) FROM notes"
        } else {
            "SELECT COUNT(*) FROM notes WHERE deleted = 0 AND archived = 0"
        };

        let count: i64 = self.conn.query_row(query, [], |row| row.get(0))?;
        Ok(count)
    }

    /// Get only deleted notes (for recycle bin)
    pub fn get_deleted(&self, key: &[u8; 32]) -> Result<Vec<Note>> {
        Ok(self.query_notes("WHERE deleted = 1 ORDER BY deleted_at DESC", [], key)?.notes)
    }

    /// Get only archived notes
    pub fn get_archived(&self, key: &[u8; 32]) -> Result<Vec<Note>> {
        Ok(self.query_notes("WHERE archived = 1 AND deleted = 0 ORDER BY archived_at DESC", [], key)?.notes)
    }

    /// Get pending deletions that need to be synced to server
    /// Deletions of notes to send, to a server that knows of no others. A hard delete
    /// removes the note, so one whose note exists again is stale: the note came back from a
    /// backup or an import, and sending it would delete the note again, on every device.
    pub fn get_pending_deletions(&self) -> Result<Vec<(String, String)>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, deleted_at FROM note_deletions
             WHERE synced = 0 AND kind = 'note' AND id NOT IN (SELECT id FROM notes)"
        )?;

        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
            ))
        })?;

        let mut deletions = Vec::new();
        for row in rows {
            deletions.push(row?);
        }

        Ok(deletions)
    }

    /// Mark deletions as synced after successful push
    pub fn mark_deletions_synced(&self, ids: &[String]) -> Result<()> {
        for id in ids {
            self.conn.execute(
                "UPDATE note_deletions SET synced = 1 WHERE id = ?1",
                params![id],
            )?;
        }
        Ok(())
    }

    /// Stop sending deletions the server has refused. The note comes back through a
    /// pull, so there's nothing else to do.
    pub fn forget_deletions(&self, ids: &[String]) -> Result<()> {
        for id in ids {
            self.conn.execute("DELETE FROM note_deletions WHERE id = ?1", params![id])?;
        }
        Ok(())
    }

    /// Note that the server says this note was permanently deleted. Nothing happens to
    /// it yet: `apply_held_deletions` or `refuse_held_deletions` settles that.
    pub fn hold_deletion(&self, id: &str) -> Result<()> {
        self.conn.execute("INSERT OR IGNORE INTO held_deletions (id) VALUES (?1)", params![id])?;
        Ok(())
    }

    /// How many notes still visible here the held deletions would take away.
    pub fn count_held_deletions(&self) -> Result<usize> {
        let count: i64 = self.conn.query_row(
            &format!(
                "SELECT COUNT(*) FROM held_deletions
                 JOIN notes ON notes.id = held_deletions.id
                 WHERE notes.deleted = 0 AND NOT {}",
                has_unsent_change_sql()
            ),
            [],
            |row| row.get(0),
        )?;
        Ok(count as usize)
    }

    /// Whether the user has been asked about deletions and hasn't answered yet.
    pub fn has_unanswered_deletions(&self) -> Result<bool> {
        Ok(self.conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM held_deletions WHERE asked = 1)",
            [],
            |row| row.get(0),
        )?)
    }

    /// Note that the user is being asked about everything held. It stays held until
    /// they answer, whatever happens to some of it in the meantime.
    pub fn mark_held_deletions_asked(&self) -> Result<()> {
        self.conn.execute("UPDATE held_deletions SET asked = 1", [])?;
        Ok(())
    }

    /// How many notes have reached the bin from elsewhere since `since`, by this device's
    /// clock. A server staying under the limit on each sync adds up here.
    pub fn count_arrived_in_bin_since(&self, since: DateTime<Utc>) -> Result<usize> {
        let count: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM notes WHERE deleted = 1 AND remote_deleted_at >= ?1",
            params![since.to_rfc3339()],
            |row| row.get(0),
        )?;
        Ok(count as usize)
    }

    /// Move held deletions into the bin, returning how many notes went there. A note with
    /// an unsent change stays, including one made since the deletion was held.
    ///
    /// The server's word isn't proof that one of this user's devices asked for this, so
    /// these stay restorable. The time is this device's, so the server can't say the
    /// note has been there for months. No deletion is recorded: it came from the server.
    pub fn apply_held_deletions(&self, now: DateTime<Utc>) -> Result<usize> {
        let mut of_sealed = 0;
        for (id, chain) in self.held_sealed_deletions()? {
            if !self.has_unsent_change(&id)? {
                of_sealed += self.exists(&id)? as usize;
                self.bin_as_deleted(&id, &chain, now)?;
            }
        }
        let now = now.to_rfc3339();

        let moved = self.conn.execute(
            &format!(
                "UPDATE notes SET deleted = 1, deleted_at = ?1, needs_sync = 0, only_binned = 0, deleted_elsewhere = 1
                 WHERE deleted = 0 AND id IN (SELECT id FROM held_deletions) AND NOT {}",
                has_unsent_change_sql()
            ),
            params![now],
        )?;
        self.conn.execute(
            &format!(
                "UPDATE notes SET remote_deleted_at = COALESCE(remote_deleted_at, ?1), needs_sync = 0,
                    only_binned = 0, deleted_elsewhere = 1
                 WHERE deleted = 1 AND id IN (SELECT id FROM held_deletions) AND NOT {}",
                has_unsent_change_sql()
            ),
            params![now],
        )?;
        self.conn.execute("DELETE FROM held_deletions", [])?;

        Ok(moved + of_sealed)
    }

    /// Note that a note arrived in the bin from elsewhere, which starts its 30 days now.
    pub fn mark_arrived_in_bin(&self, id: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE notes SET remote_deleted_at = COALESCE(remote_deleted_at, ?1) WHERE id = ?2 AND deleted = 1",
            params![Utc::now().to_rfc3339(), id],
        )?;
        Ok(())
    }

    /// The ids of the notes matching `condition`, readable or not
    pub(super) fn matching(&self, condition: &str, parameters: &[&dyn rusqlite::ToSql]) -> Result<Vec<String>> {
        let mut stmt = self.conn.prepare(&format!("SELECT id FROM notes WHERE {condition}"))?;
        let ids = stmt.query_map(parameters, |row| row.get(0))?.collect::<rusqlite::Result<_>>()?;
        Ok(ids)
    }

    /// Remove the notes matching `condition`, and everything that only they needed: their
    /// versions, their sync state with the other side of a conflict, and any file nothing else
    /// refers to. Nothing else does this, as the database has no foreign keys.
    pub(super) fn remove_for_good(&self, condition: &str, parameters: &[&dyn rusqlite::ToSql]) -> Result<usize> {
        let (count, attachment_ids) = self.remove_but_for_files(condition, parameters)?;
        for attachment_id in attachment_ids {
            if !self.attachment_in_use(&attachment_id)? {
                self.conn.execute("DELETE FROM attachments WHERE id = ?1", params![&attachment_id])?;
            }
        }
        Ok(count)
    }

    /// The same without the files, which it names: whether anything else refers to one takes
    /// reading every note.
    pub(super) fn remove_but_for_files(
        &self,
        condition: &str,
        parameters: &[&dyn rusqlite::ToSql],
    ) -> Result<(usize, std::collections::HashSet<String>)> {
        let ids = self.matching(condition, parameters)?;

        // Only a sealed sync fetches the files of the other side of a conflict
        let is_joined = self.is_joined()?;
        let mut attachment_ids = std::collections::HashSet::new();
        for id in &ids {
            if is_joined {
                attachment_ids.extend(SealedSyncRepository::new(self.conn).files_of_conflict(id)?);
            }
            let mut lists = self.conn.prepare(
                "SELECT attachments FROM notes WHERE id = ?1
                 UNION ALL SELECT attachments FROM note_versions WHERE note_id = ?1",
            )?;
            for list in lists.query_map(params![id], |row| row.get::<_, String>(0))? {
                let attachments: Vec<crate::models::Attachment> = serde_json::from_str(&list?).unwrap_or_default();
                attachment_ids.extend(attachments.into_iter().map(|attachment| attachment.id));
            }

            self.conn.execute("DELETE FROM note_versions WHERE note_id = ?1", params![id])?;
            self.conn.execute("DELETE FROM note_sync_metadata WHERE note_id = ?1", params![id])?;
            self.conn.execute("DELETE FROM notes WHERE id = ?1", params![id])?;
        }

        Ok((ids.len(), attachment_ids))
    }

    /// Whether any note or version still refers to this attachment. Notes can share one,
    /// and restoring a version needs what it had. Once this device has joined, so does the
    /// other side of a conflict, which the user may keep.
    pub fn attachment_in_use(&self, attachment_id: &str) -> Result<bool> {
        Ok(self.conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM notes WHERE instr(attachments, ?1) > 0)
                 OR EXISTS (SELECT 1 FROM note_versions WHERE instr(attachments, ?1) > 0)
                 OR (?2 AND EXISTS (
                    SELECT 1 FROM note_sync_metadata WHERE last_sync_status = 'conflict' AND instr(conflict_data, ?1) > 0
                 ))",
            params![attachment_id, self.is_joined()?],
            |row| row.get(0),
        )?)
    }

}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Database;

    /// Get test password from environment variable or use default.
    /// Set JOTTERY_TEST_PASSWORD env var to override.
    fn test_password() -> String {
        static PASSWORD: std::sync::OnceLock<String> = std::sync::OnceLock::new();
        PASSWORD
            .get_or_init(|| {
                std::env::var("JOTTERY_TEST_PASSWORD")
                    .unwrap_or_else(|_| uuid::Uuid::new_v4().to_string())
            })
            .clone()
    }

    /// A row whose timestamps can't be parsed, as a damaged database could hold.
    fn damage_timestamps(db: &Database, id: &str) {
        db.connection()
            .execute("UPDATE notes SET created_at = 'not a date', modified_at = 'nor this' WHERE id = ?1", params![id])
            .unwrap();
    }

    #[test]
    fn a_stored_date_that_will_not_parse_costs_that_row_and_nothing_else() {
        let (db, key) = setup_test_db();
        let repo = NoteRepository::new(db.connection());

        let mut bad = Note::new("Bad row".to_string());
        bad.deleted = true;
        let mut good = Note::new("Good row".to_string());
        good.deleted = true;
        repo.create(&bad, &key).unwrap();
        repo.create(&good, &key).unwrap();
        damage_timestamps(&db, &bad.id);

        let deleted = repo.get_deleted(&key).unwrap();
        assert_eq!(deleted.len(), 1);
        assert_eq!(deleted[0].content, "Good row");
    }

    #[test]
    fn archived_notes_survive_a_damaged_neighbour_too() {
        let (db, key) = setup_test_db();
        let repo = NoteRepository::new(db.connection());

        let mut bad = Note::new("Bad row".to_string());
        bad.archived = true;
        repo.create(&bad, &key).unwrap();
        damage_timestamps(&db, &bad.id);

        assert!(repo.get_archived(&key).unwrap().is_empty());
    }

    #[test]
    fn the_bin_keeps_a_notes_hash_chain() {
        let (db, key) = setup_test_db();
        let repo = NoteRepository::new(db.connection());

        let mut note = Note::new("Hashed".to_string());
        note.deleted = true;
        note.content_hash = Some("abc".to_string());
        note.hash_chain = Some(vec!["abc".to_string()]);
        repo.create(&note, &key).unwrap();

        // Restoring from the bin writes back what was read here.
        let read = repo.get_deleted(&key).unwrap().remove(0);
        assert_eq!(read.content_hash.as_deref(), Some("abc"));
        assert_eq!(read.hash_chain, Some(vec!["abc".to_string()]));
    }

    #[test]
    fn a_new_note_starts_its_hash_chain() {
        let (db, key) = setup_test_db();
        let repo = NoteRepository::new(db.connection());
        let note = Note::new("First".to_string());

        repo.create(&note, &key).unwrap();

        let stored = repo.get(&note.id, &key).unwrap().unwrap();
        let hash = stored.content_hash.clone().unwrap();
        assert_eq!(stored.hash_chain, Some(vec![hash]));
        assert_eq!(stored.parent_hash, None);
    }

    #[test]
    fn saving_a_change_adds_to_the_hash_chain() {
        let (db, key) = setup_test_db();
        let repo = NoteRepository::new(db.connection());
        let mut note = Note::new("First".to_string());
        repo.create(&note, &key).unwrap();
        let first = repo.get(&note.id, &key).unwrap().unwrap().content_hash.unwrap();

        note.content = "Second".to_string();
        repo.update(&note, &key).unwrap();

        let stored = repo.get(&note.id, &key).unwrap().unwrap();
        let second = stored.content_hash.clone().unwrap();
        assert_ne!(second, first);
        assert_eq!(stored.parent_hash, Some(first.clone()));
        assert_eq!(stored.hash_chain, Some(vec![second, first]));
    }

    #[test]
    fn saving_with_nothing_changed_leaves_the_hash_chain_alone() {
        let (db, key) = setup_test_db();
        let repo = NoteRepository::new(db.connection());
        let note = Note::new("Same".to_string());
        repo.create(&note, &key).unwrap();
        let before = repo.get(&note.id, &key).unwrap().unwrap();

        repo.update(&note, &key).unwrap();

        let after = repo.get(&note.id, &key).unwrap().unwrap();
        assert_eq!(after.content_hash, before.content_hash);
        assert_eq!(after.hash_chain, before.hash_chain);
    }

    /// A list in memory can hold a copy from before the last save. The chain comes from
    /// the row, or an older copy would drop the hashes in between.
    #[test]
    fn a_stale_copy_in_memory_does_not_cut_the_hash_chain() {
        let (db, key) = setup_test_db();
        let repo = NoteRepository::new(db.connection());
        let mut stale = Note::new("First".to_string());
        repo.create(&stale, &key).unwrap();

        let mut other = repo.get(&stale.id, &key).unwrap().unwrap();
        other.content = "Second".to_string();
        repo.update(&other, &key).unwrap();

        stale.content = "Third".to_string();
        repo.update(&stale, &key).unwrap();

        let stored = repo.get(&stale.id, &key).unwrap().unwrap();
        assert_eq!(stored.hash_chain.unwrap().len(), 3);
    }

    #[test]
    fn a_change_made_while_pushing_stays_pending() {
        let (db, key) = setup_test_db();
        let repo = NoteRepository::new(db.connection());
        let note = Note::new("Sent".to_string());
        repo.create(&note, &key).unwrap();

        let mut later = repo.get(&note.id, &key).unwrap().unwrap();
        later.content = "Changed while the push was out".to_string();
        later.touch();
        repo.update(&later, &key).unwrap();

        repo.mark_pushed(&note, Utc::now()).unwrap();

        assert!(repo.get(&note.id, &key).unwrap().unwrap().needs_sync);
    }

    /// A pin leaves modified_at alone, so that can't be what tells the two apart.
    #[test]
    fn a_pin_made_while_pushing_stays_pending() {
        let (db, key) = setup_test_db();
        let repo = NoteRepository::new(db.connection());
        repo.create(&Note::new("Sent".to_string()), &key).unwrap();
        let sent = repo.get_pending(&key).unwrap().notes.remove(0);

        let mut pinned = sent.clone();
        pinned.pinned = true;
        repo.update(&pinned, &key).unwrap();

        repo.mark_pushed(&sent, Utc::now()).unwrap();

        assert!(repo.get(&sent.id, &key).unwrap().unwrap().needs_sync);
    }

    #[test]
    fn a_note_unchanged_since_the_push_is_no_longer_pending() {
        let (db, key) = setup_test_db();
        let repo = NoteRepository::new(db.connection());
        repo.create(&Note::new("Sent".to_string()), &key).unwrap();
        let sent = repo.get_pending(&key).unwrap().notes.remove(0);

        repo.mark_pushed(&sent, Utc::now()).unwrap();

        assert!(!repo.get(&sent.id, &key).unwrap().unwrap().needs_sync);
    }

    #[test]
    fn the_pending_count_is_what_the_next_push_would_send() {
        let (db, key) = setup_test_db();
        let repo = NoteRepository::new(db.connection());
        assert_eq!(repo.count_pending().unwrap(), 0);

        repo.create(&Note::new("One".to_string()), &key).unwrap();
        repo.create(&Note::new("Two".to_string()), &key).unwrap();
        assert_eq!(repo.count_pending().unwrap(), 2);

        let sent = repo.get_pending(&key).unwrap().notes.remove(0);
        repo.mark_pushed(&sent, Utc::now()).unwrap();
        assert_eq!(repo.count_pending().unwrap(), 1);
    }

    fn binned_note(repo: &NoteRepository<'_>, key: &[u8; 32], deleted_at: DateTime<Utc>) -> Note {
        let mut note = Note::new("In the bin".to_string());
        note.deleted = true;
        note.deleted_at = Some(deleted_at);
        repo.create(&note, key).unwrap();
        repo.store_as_given(&note, key).unwrap();
        note
    }

    #[test]
    fn a_note_past_its_time_in_the_bin_goes_and_the_server_hears() {
        let (db, key) = setup_test_db();
        let repo = NoteRepository::new(db.connection());
        let now = Utc::now();
        let old = binned_note(&repo, &key, now - chrono::Duration::days(31));
        let recent = binned_note(&repo, &key, now - chrono::Duration::days(29));

        let purged = repo.purge_expired_bin(now - chrono::Duration::days(30), &key).unwrap();

        assert_eq!(purged, 1);
        assert!(repo.get(&old.id, &key).unwrap().is_none());
        assert!(repo.get(&recent.id, &key).unwrap().is_some());
        let pending: Vec<String> = repo.get_pending_deletions().unwrap().into_iter().map(|(id, _)| id).collect();
        assert_eq!(pending, [old.id]);
    }

    /// If the note comes back before the next push, from a backup or an import,
    /// sending the deletion would delete it again, on every device.
    #[test]
    fn a_deletion_is_not_sent_for_a_note_that_came_back() {
        let (db, key) = setup_test_db();
        let repo = NoteRepository::new(db.connection());
        let note = Note::new("worth keeping".to_string());
        repo.create(&note, &key).unwrap();

        repo.hard_delete(&note.id).unwrap();
        assert_eq!(repo.get_pending_deletions().unwrap().len(), 1);

        repo.create(&note, &key).unwrap();

        assert!(repo.get_pending_deletions().unwrap().is_empty());
    }

    /// A compromised server could date a note decades ago. That must not empty the bin.
    #[test]
    fn a_date_from_a_server_cannot_empty_the_bin() {
        let (db, key) = setup_test_db();
        let repo = NoteRepository::new(db.connection());
        let now = Utc::now();
        let arrived = binned_note(&repo, &key, now - chrono::Duration::days(3650));
        repo.mark_arrived_in_bin(&arrived.id).unwrap();

        repo.purge_expired_bin(now - chrono::Duration::days(30), &key).unwrap();
        repo.purge_remote_deletions(now - chrono::Duration::days(30), &key).unwrap();

        assert!(repo.get(&arrived.id, &key).unwrap().is_some());
        assert!(repo.get_pending_deletions().unwrap().is_empty());
    }

    #[test]
    fn a_note_removed_for_good_takes_its_versions_and_only_its_own_files() {
        use crate::repository::{attachment::AttachmentRepository, NoteVersionRepository, VersionReason};
        use crate::models::Attachment;

        let (db, key) = setup_test_db();
        let repo = NoteRepository::new(db.connection());
        let attachments = AttachmentRepository::new(db.connection());
        let reference = |id: &str| Attachment {
            id: id.to_string(),
            filename: "file.txt".to_string(),
            mime_type: "text/plain".to_string(),
            size: 1,
            data: id.to_string(),
            thumbnail_data: None,
        };
        attachments.store("only-here", "file.txt", "text/plain", 1, b"a", &key).unwrap();
        attachments.store("shared", "file.txt", "text/plain", 1, b"b", &key).unwrap();

        let mut doomed = binned_note(&repo, &key, Utc::now() - chrono::Duration::days(31));
        doomed.attachments = vec![reference("only-here"), reference("shared")];
        repo.store_as_given(&doomed, &key).unwrap();
        NoteVersionRepository::new(db.connection()).create_version(&doomed, Utc::now(), VersionReason::Sync, &key).unwrap();

        let mut kept = Note::new("Keeps its file".to_string());
        kept.attachments = vec![reference("shared")];
        repo.create(&kept, &key).unwrap();

        repo.empty_trash(&key).unwrap();

        let versions = NoteVersionRepository::new(db.connection()).get_versions_for_note(&doomed.id, &key).unwrap();
        assert!(versions.is_empty());
        assert_eq!(attachments.list_ids().unwrap(), ["shared"]);
    }

    #[test]
    fn rows_under_another_key_are_counted() {
        let (db, key) = setup_test_db();
        let repo = NoteRepository::new(db.connection());
        let other_key = CryptoService::new().generate_master_key();

        repo.create(&Note::new("Mine".to_string()), &key).unwrap();
        repo.create(&Note::new("Not mine".to_string()), &other_key).unwrap();

        let list = repo.list_everything(&key).unwrap();
        assert_eq!(list.notes.len(), 1);
        assert_eq!(list.unreadable, 1);
    }

    fn setup_test_db() -> (Database, [u8; 32]) {
        let password = test_password();
        let db = Database::in_memory(&password).unwrap();
        let crypto = CryptoService::new();
        let salt = crypto.generate_salt();
        let key = crypto.derive_key(&password, &salt, 100_000).unwrap();
        (db, key)
    }

    // ===== CRUD Operations =====

    #[test]
    fn test_create_note() {
        let (db, key) = setup_test_db();
        let repo = NoteRepository::new(db.connection());

        let note = Note::new("Test content".to_string());
        let result = repo.create(&note, &key);

        assert!(result.is_ok());
    }

    #[test]
    fn test_get_note() {
        let (db, key) = setup_test_db();
        let repo = NoteRepository::new(db.connection());

        let note = Note::new("Test content".to_string());
        repo.create(&note, &key).unwrap();

        let retrieved = repo.get(&note.id, &key).unwrap();
        assert!(retrieved.is_some());

        let retrieved = retrieved.unwrap();
        assert_eq!(retrieved.id, note.id);
        assert_eq!(retrieved.content, "Test content");
    }

    #[test]
    fn test_get_nonexistent_note() {
        let (db, key) = setup_test_db();
        let repo = NoteRepository::new(db.connection());

        let retrieved = repo.get("nonexistent-id", &key).unwrap();
        assert!(retrieved.is_none());
    }

    #[test]
    fn test_update_note() {
        let (db, key) = setup_test_db();
        let repo = NoteRepository::new(db.connection());

        let mut note = Note::new("Original content".to_string());
        repo.create(&note, &key).unwrap();

        note.content = "Updated content".to_string();
        repo.update(&note, &key).unwrap();

        let retrieved = repo.get(&note.id, &key).unwrap().unwrap();
        assert_eq!(retrieved.content, "Updated content");
    }

    #[test]
    fn test_delete_note_soft() {
        let (db, key) = setup_test_db();
        let repo = NoteRepository::new(db.connection());

        let note = Note::new("Test".to_string());
        repo.create(&note, &key).unwrap();

        repo.delete(&note.id, &key).unwrap();

        // Note should still exist but be marked deleted
        let retrieved = repo.get(&note.id, &key).unwrap().unwrap();
        assert!(retrieved.deleted);
        assert!(retrieved.deleted_at.is_some());
    }

    #[test]
    fn test_restore_note_via_update() {
        let (db, key) = setup_test_db();
        let repo = NoteRepository::new(db.connection());

        let mut note = Note::new("Test".to_string());
        repo.create(&note, &key).unwrap();

        repo.delete(&note.id, &key).unwrap();

        // Restore by updating with deleted=false
        note.deleted = false;
        note.deleted_at = None;
        repo.update(&note, &key).unwrap();

        let retrieved = repo.get(&note.id, &key).unwrap().unwrap();
        assert!(!retrieved.deleted);
        assert!(retrieved.deleted_at.is_none());
    }

    #[test]
    fn test_hard_delete() {
        let (db, key) = setup_test_db();
        let repo = NoteRepository::new(db.connection());

        let note = Note::new("Test".to_string());
        repo.create(&note, &key).unwrap();

        repo.hard_delete(&note.id).unwrap();

        let retrieved = repo.get(&note.id, &key).unwrap();
        assert!(retrieved.is_none());
    }

    // ===== List Operations =====

    #[test]
    fn test_list_excludes_deleted() {
        let (db, key) = setup_test_db();
        let repo = NoteRepository::new(db.connection());

        let note1 = Note::new("Note 1".to_string());
        let note2 = Note::new("Note 2".to_string());

        repo.create(&note1, &key).unwrap();
        repo.create(&note2, &key).unwrap();
        repo.delete(&note2.id, &key).unwrap();

        let notes = repo.list(false, &key).unwrap();
        assert_eq!(notes.len(), 1);
        assert_eq!(notes[0].id, note1.id);
    }

    #[test]
    fn test_list_includes_deleted() {
        let (db, key) = setup_test_db();
        let repo = NoteRepository::new(db.connection());

        let note1 = Note::new("Note 1".to_string());
        let note2 = Note::new("Note 2".to_string());

        repo.create(&note1, &key).unwrap();
        repo.create(&note2, &key).unwrap();
        repo.delete(&note2.id, &key).unwrap();

        let notes = repo.list(true, &key).unwrap();
        assert_eq!(notes.len(), 2);
    }

    #[test]
    fn test_get_deleted_notes() {
        let (db, key) = setup_test_db();
        let repo = NoteRepository::new(db.connection());

        let note1 = Note::new("Note 1".to_string());
        let note2 = Note::new("Note 2".to_string());

        repo.create(&note1, &key).unwrap();
        repo.create(&note2, &key).unwrap();
        repo.delete(&note2.id, &key).unwrap();

        let deleted = repo.get_deleted(&key).unwrap();
        assert_eq!(deleted.len(), 1);
        assert_eq!(deleted[0].id, note2.id);
    }

    // ===== Pin Operations (via update) =====

    #[test]
    fn test_pin_via_update() {
        let (db, key) = setup_test_db();
        let repo = NoteRepository::new(db.connection());

        let mut note = Note::new("Test".to_string());
        repo.create(&note, &key).unwrap();

        assert!(!repo.get(&note.id, &key).unwrap().unwrap().pinned);

        // Pin via update
        note.pinned = true;
        repo.update(&note, &key).unwrap();
        assert!(repo.get(&note.id, &key).unwrap().unwrap().pinned);

        // Unpin via update
        note.pinned = false;
        repo.update(&note, &key).unwrap();
        assert!(!repo.get(&note.id, &key).unwrap().unwrap().pinned);
    }

    // ===== Archive Operations =====

    #[test]
    fn test_get_archived() {
        let (db, key) = setup_test_db();
        let repo = NoteRepository::new(db.connection());

        let note1 = Note::new("Note 1".to_string());
        let note2 = Note::new("Note 2".to_string());

        repo.create(&note1, &key).unwrap();
        repo.create(&note2, &key).unwrap();
        let mut stored = repo.get(&note2.id, &key).unwrap().unwrap();
        stored.archived = true;
        stored.archived_at = Some(Utc::now());
        repo.update(&stored, &key).unwrap();

        let archived = repo.get_archived(&key).unwrap();
        assert_eq!(archived.len(), 1);
        assert_eq!(archived[0].id, note2.id);
    }

    // ===== Note with Tags =====

    #[test]
    fn test_note_with_tags() {
        let (db, key) = setup_test_db();
        let repo = NoteRepository::new(db.connection());

        let mut note = Note::new("Test".to_string());
        note.tags = vec!["work".to_string(), "important".to_string()];
        repo.create(&note, &key).unwrap();

        let retrieved = repo.get(&note.id, &key).unwrap().unwrap();
        assert_eq!(retrieved.tags.len(), 2);
        assert!(retrieved.tags.contains(&"work".to_string()));
        assert!(retrieved.tags.contains(&"important".to_string()));
    }

    // ===== Syntax Language =====

    #[test]
    fn test_note_with_syntax_language() {
        let (db, key) = setup_test_db();
        let repo = NoteRepository::new(db.connection());

        let mut note = Note::new("let x = 1;".to_string());
        note.syntax_language = SyntaxLanguage::Javascript;
        repo.create(&note, &key).unwrap();

        let retrieved = repo.get(&note.id, &key).unwrap().unwrap();
        assert_eq!(retrieved.syntax_language, SyntaxLanguage::Javascript);
    }

    // ===== Counting =====

    #[test]
    fn test_count_notes() {
        let (db, key) = setup_test_db();
        let repo = NoteRepository::new(db.connection());

        assert_eq!(repo.count(false).unwrap(), 0);

        repo.create(&Note::new("1".to_string()), &key).unwrap();
        repo.create(&Note::new("2".to_string()), &key).unwrap();

        assert_eq!(repo.count(false).unwrap(), 2);
    }

    #[test]
    fn test_count_excludes_deleted() {
        let (db, key) = setup_test_db();
        let repo = NoteRepository::new(db.connection());

        let note = Note::new("Test".to_string());
        repo.create(&note, &key).unwrap();
        repo.delete(&note.id, &key).unwrap();

        assert_eq!(repo.count(false).unwrap(), 0);
        assert_eq!(repo.count(true).unwrap(), 1);
    }

    // ===== Modified After (for sync) =====

    #[test]
    fn test_get_modified_after() {
        let (db, key) = setup_test_db();
        let repo = NoteRepository::new(db.connection());

        let note = Note::new("Test".to_string());
        repo.create(&note, &key).unwrap();

        // Boundaries come from the note's own timestamp, not a second
        // Utc::now(): on macOS the clock ticks in microseconds, so a
        // `before = Utc::now()` taken just ahead of Note::new() was often
        // equal to modified_at, and the strict comparison then (correctly)
        // left the note out, failing the test intermittently.

        // A note modified after the timestamp is returned...
        let just_before = note.modified_at - chrono::Duration::microseconds(1);
        let modified = repo.get_modified_after(just_before, &key).unwrap();
        assert_eq!(modified.len(), 1);

        // ...but not one modified exactly at it: the comparison is strict.
        let modified = repo.get_modified_after(note.modified_at, &key).unwrap();
        assert_eq!(modified.len(), 0);

        // Notes modified before a future timestamp are not returned
        let far_future = Utc::now() + chrono::Duration::hours(1);
        let modified = repo.get_modified_after(far_future, &key).unwrap();
        assert_eq!(modified.len(), 0);
    }

    // ===== Empty Trash =====

    #[test]
    fn test_empty_trash() {
        let (db, key) = setup_test_db();
        let repo = NoteRepository::new(db.connection());

        let note1 = Note::new("Note 1".to_string());
        let note2 = Note::new("Note 2".to_string());
        let note3 = Note::new("Note 3".to_string());

        repo.create(&note1, &key).unwrap();
        repo.create(&note2, &key).unwrap();
        repo.create(&note3, &key).unwrap();

        repo.delete(&note1.id, &key).unwrap();
        repo.delete(&note2.id, &key).unwrap();

        // Empty trash should remove deleted notes and return count
        let deleted_count = repo.empty_trash(&key).unwrap();
        assert_eq!(deleted_count, 2);

        // Deleted notes should be gone
        assert!(repo.get(&note1.id, &key).unwrap().is_none());
        assert!(repo.get(&note2.id, &key).unwrap().is_none());

        // Non-deleted note should remain
        assert!(repo.get(&note3.id, &key).unwrap().is_some());
    }

    // ===== Note Color =====

    #[test]
    fn test_note_with_color() {
        let (db, key) = setup_test_db();
        let repo = NoteRepository::new(db.connection());

        let mut note = Note::new("Test".to_string());
        note.color = Some("red".to_string());
        repo.create(&note, &key).unwrap();

        let retrieved = repo.get(&note.id, &key).unwrap().unwrap();
        assert_eq!(retrieved.color, Some("red".to_string()));
    }

    // ===== Word Wrap =====

    #[test]
    fn test_note_word_wrap() {
        let (db, key) = setup_test_db();
        let repo = NoteRepository::new(db.connection());

        let mut note = Note::new("Test".to_string());
        note.word_wrap = false;
        repo.create(&note, &key).unwrap();

        let retrieved = repo.get(&note.id, &key).unwrap().unwrap();
        assert!(!retrieved.word_wrap);
    }

    // ===== Sync Operations =====

    #[test]
    fn a_held_deletion_moves_a_note_to_the_bin_with_this_devices_time() {
        let (db, key) = setup_test_db();
        let repo = NoteRepository::new(db.connection());

        let mut note = Note::new("Test".to_string());
        note.needs_sync = false;
        repo.create(&note, &key).unwrap();

        repo.hold_deletion(&note.id).unwrap();
        assert_eq!(repo.count_held_deletions().unwrap(), 1);
        assert_eq!(repo.apply_held_deletions(Utc::now()).unwrap(), 1);

        let binned = repo.get(&note.id, &key).unwrap().unwrap();
        assert!(binned.deleted);
        assert!(!binned.needs_sync);
        assert_eq!(repo.count_held_deletions().unwrap(), 0);
    }

    #[test]
    fn a_note_already_in_the_bin_is_not_counted_as_a_loss() {
        let (db, key) = setup_test_db();
        let repo = NoteRepository::new(db.connection());

        let mut note = Note::new("Test".to_string());
        note.needs_sync = false;
        note.content_hash = Some("as-the-server-has-it".to_string());
        repo.create(&note, &key).unwrap();
        repo.delete(&note.id, &key).unwrap();
        repo.hold_deletion(&note.id).unwrap();

        assert_eq!(repo.count_held_deletions().unwrap(), 0);
        assert_eq!(repo.apply_held_deletions(Utc::now()).unwrap(), 0);

        // It still leaves in time, because the server says it's gone
        assert_eq!(repo.purge_remote_deletions(Utc::now() + chrono::Duration::days(1), &key).unwrap(), 1);
    }

    #[test]
    fn a_purge_takes_the_versions_with_the_note() {
        let (db, key) = setup_test_db();
        let repo = NoteRepository::new(db.connection());
        let mut note = Note::new("Test".to_string());
        note.needs_sync = false;
        repo.create(&note, &key).unwrap();
        let versions = crate::repository::NoteVersionRepository::new(db.connection());
        versions.create_version(&note, Utc::now(), crate::repository::VersionReason::Sync, &key).unwrap();
        // Another state with that number, which only this device has
        note.content = "Later".to_string();
        versions.create_version(&note, Utc::now(), crate::repository::VersionReason::Sync, &key).unwrap();
        assert_eq!(versions.count_versions_for_note(&note.id).unwrap(), 2);

        repo.hold_deletion(&note.id).unwrap();
        repo.apply_held_deletions(Utc::now()).unwrap();
        repo.purge_remote_deletions(Utc::now() + chrono::Duration::days(1), &key).unwrap();

        assert_eq!(versions.count_versions_for_note(&note.id).unwrap(), 0);
    }

    // ===== Locked Notes (via update) =====

    #[test]
    fn test_lock_unlock_note_via_update() {
        let (db, key) = setup_test_db();
        let repo = NoteRepository::new(db.connection());

        let mut note = Note::new("Secret".to_string());
        repo.create(&note, &key).unwrap();

        // Lock the note via update
        note.locked = true;
        note.locked_at = Some(Utc::now());
        repo.update(&note, &key).unwrap();

        let locked = repo.get(&note.id, &key).unwrap().unwrap();
        assert!(locked.locked);
        assert!(locked.locked_at.is_some());

        // Unlock the note via update
        note.locked = false;
        note.locked_at = None;
        repo.update(&note, &key).unwrap();

        let unlocked = repo.get(&note.id, &key).unwrap().unwrap();
        assert!(!unlocked.locked);
        assert!(unlocked.locked_at.is_none());
    }

    fn unknown(value: serde_json::Value) -> crate::models::UnknownFields {
        crate::models::UnknownFields { fields: value.as_object().unwrap().clone(), ..Default::default() }
    }

    #[test]
    fn what_sealed_sync_adds_to_a_note_is_stored_and_the_unknown_fields_are_ciphertext() {
        let (db, key) = setup_test_db();
        let repo = NoteRepository::new(db.connection());
        let mut note = Note::new("Text".to_string());
        note.only_binned = true;
        note.deleted_elsewhere = true;
        note.extra = unknown(serde_json::json!({ "later": "a secret" }));

        repo.create(&note, &key).unwrap();
        let read = repo.get(&note.id, &key).unwrap().unwrap();
        assert_eq!((read.only_binned, read.deleted_elsewhere, &read.extra), (true, true, &note.extra));

        note.only_binned = false;
        note.deleted_elsewhere = false;
        note.extra = unknown(serde_json::json!({ "later": "another secret" }));
        repo.store_as_given(&note, &key).unwrap();
        let read = repo.get(&note.id, &key).unwrap().unwrap();
        assert_eq!((read.only_binned, read.deleted_elsewhere, &read.extra), (false, false, &note.extra));

        let stored: String = db.connection().query_row("SELECT extra FROM notes", [], |row| row.get(0)).unwrap();
        assert!(!stored.contains("secret") && !stored.contains("later"));
    }

    /// The list in memory can be older than the row, and an import knows none of these.
    #[test]
    fn an_edit_keeps_what_the_row_says_of_sealed_sync() {
        let (db, key) = setup_test_db();
        let repo = NoteRepository::new(db.connection());
        let mut note = Note::new("Before".to_string());
        note.deleted = true;
        note.only_binned = true;
        note.deleted_elsewhere = true;
        note.extra = unknown(serde_json::json!({ "later": 1 }));
        repo.create(&note, &key).unwrap();

        let mut stale = Note::new("After".to_string());
        stale.id = note.id.clone();
        stale.deleted = true;
        stale.only_binned = true;
        repo.update(&stale, &key).unwrap();

        let read = repo.get(&note.id, &key).unwrap().unwrap();
        assert_eq!(read.content, "After");
        assert_eq!(read.extra, note.extra);
        assert!(read.deleted_elsewhere);
        // An edit is more than being in the bin
        assert!(!read.only_binned);
    }

    #[test]
    fn unknown_fields_that_will_not_open_do_not_cost_the_note() {
        let (db, key) = setup_test_db();
        let repo = NoteRepository::new(db.connection());
        let note = Note::new("Still here".to_string());
        repo.create(&note, &key).unwrap();
        db.connection().execute("UPDATE notes SET extra = 'damaged'", []).unwrap();

        let read = repo.get(&note.id, &key).unwrap().unwrap();

        assert_eq!(read.content, "Still here");
        assert!(read.extra.is_empty());
    }

    /// A note as today's sync leaves it once the server has it.
    fn accepted_note(repo: &NoteRepository<'_>, key: &[u8; 32]) -> Note {
        repo.create(&Note::new("Accepted".to_string()), key).unwrap();
        let sent = repo.get_pending(key).unwrap().notes.pop().unwrap();
        repo.mark_pushed(&sent, Utc::now()).unwrap();
        repo.get(&sent.id, key).unwrap().unwrap()
    }

    #[test]
    fn a_note_is_unsent_if_it_changed_or_is_in_conflict_or_was_never_accepted() {
        let (db, key) = setup_test_db();
        let repo = NoteRepository::new(db.connection());
        let accepted = accepted_note(&repo, &key);
        assert!(!repo.is_unsent(&accepted.id).unwrap());
        assert!(!repo.is_unsent("no such note").unwrap());

        // Changed
        let changed = accepted_note(&repo, &key);
        repo.delete(&changed.id, &key).unwrap();
        assert!(repo.is_unsent(&changed.id).unwrap());

        // In a conflict nobody has settled, though nothing marks it as changed
        let conflict = accepted_note(&repo, &key);
        let set_status = |status: &str| {
            db.connection().execute(
                "INSERT OR REPLACE INTO note_sync_metadata (note_id, synced_at, sync_hash, server_version, last_sync_status) VALUES (?1, '', '', 0, ?2)",
                params![&conflict.id, status],
            ).unwrap();
        };
        set_status("conflict");
        assert!(repo.is_unsent(&conflict.id).unwrap());
        set_status("pending");
        assert!(!repo.is_unsent(&conflict.id).unwrap());

        // Never accepted, as a restored note can be, though nothing marks it as changed
        let mut restored = Note::new("Restored".to_string());
        restored.needs_sync = false;
        repo.create(&restored, &key).unwrap();
        assert!(repo.is_unsent(&restored.id).unwrap());
        restored.synced_at = Some(Utc::now());
        repo.store_as_given(&restored, &key).unwrap();
        assert!(!repo.is_unsent(&restored.id).unwrap());
    }

    /// What today's sync does when the server takes the note as it is now.
    fn push(repo: &NoteRepository<'_>, id: &str, key: &[u8; 32]) -> Option<String> {
        let sent = repo.get(id, key).unwrap().unwrap();
        repo.mark_pushed(&sent, Utc::now()).unwrap();
        sent.content_hash
    }

    fn edit(repo: &NoteRepository<'_>, id: &str, key: &[u8; 32], change: impl FnOnce(&mut Note)) {
        let mut note = repo.get(id, key).unwrap().unwrap();
        change(&mut note);
        note.touch();
        repo.update(&note, key).unwrap();
    }

    #[test]
    fn the_accepted_token_is_the_last_one_a_server_took_through_any_number_of_edits() {
        let (db, key) = setup_test_db();
        let repo = NoteRepository::new(db.connection());
        let note = Note::new("One".to_string());
        repo.create(&note, &key).unwrap();
        assert_eq!(repo.accepted_token(&note.id).unwrap(), None);
        assert_eq!(repo.accepted_token("no such note").unwrap(), None);

        let first = push(&repo, &note.id, &key);
        assert!(first.is_some());
        assert_eq!(repo.accepted_token(&note.id).unwrap(), first);

        for text in ["Two", "Three"] {
            edit(&repo, &note.id, &key, |note| note.content = text.to_string());
            assert_eq!(repo.accepted_token(&note.id).unwrap(), first);
        }
        let third = push(&repo, &note.id, &key);
        assert_ne!(third, first);
        assert_eq!(repo.accepted_token(&note.id).unwrap(), third);
    }

    #[test]
    fn a_note_isn_t_taken_for_a_damaged_one_when_the_database_fails() {
        let (db, key) = setup_test_db();
        let repo = NoteRepository::new(db.connection());
        let note = Note::new("Whole".to_string());
        repo.create(&note, &key).unwrap();
        assert_eq!(repo.get_if_readable(&note.id, &key).unwrap().unwrap().content, "Whole");
        assert!(repo.get_if_readable("another", &key).unwrap().is_none());

        for (damage, mend) in [
            ("UPDATE notes SET content = 'damaged'", None),
            ("UPDATE notes SET content = x'00'", None),
            ("ALTER TABLE notes RENAME COLUMN color TO colour", Some("ALTER TABLE notes RENAME COLUMN colour TO color")),
        ] {
            db.connection().execute_batch(damage).unwrap();
            let read = repo.get_if_readable(&note.id, &key);
            assert_eq!(read.is_err(), mend.is_some(), "{damage}");
            assert!(!read.is_ok_and(|note| note.is_some()), "{damage}");
            db.connection().execute_batch(mend.unwrap_or_default()).unwrap();
        }
    }

    /// `delete` keeps the first hash in `sync_hash`, and nothing takes it away again.
    #[test]
    fn the_accepted_token_moves_on_after_a_note_was_in_the_bin() {
        let (db, key) = setup_test_db();
        let repo = NoteRepository::new(db.connection());
        let note = accepted_note(&repo, &key);
        repo.delete(&note.id, &key).unwrap();
        assert_eq!(repo.accepted_token(&note.id).unwrap(), note.content_hash);
        push(&repo, &note.id, &key);

        edit(&repo, &note.id, &key, |note| {
            note.restore();
            note.content = "Second".to_string();
        });
        let second = push(&repo, &note.id, &key);
        edit(&repo, &note.id, &key, |note| note.content = "Third".to_string());

        assert_eq!(repo.get(&note.id, &key).unwrap().unwrap().sync_hash, note.content_hash);
        assert_eq!(repo.accepted_token(&note.id).unwrap(), second);
    }

    /// The server has what was sent, whatever was typed while it was on its way.
    #[test]
    fn a_note_edited_during_the_push_still_records_what_the_server_took() {
        let (db, key) = setup_test_db();
        let repo = NoteRepository::new(db.connection());
        let note = accepted_note(&repo, &key);
        edit(&repo, &note.id, &key, |note| note.content = "Sent".to_string());
        let sent = repo.get(&note.id, &key).unwrap().unwrap();
        edit(&repo, &note.id, &key, |note| note.content = "Typed meanwhile".to_string());

        repo.mark_pushed(&sent, Utc::now()).unwrap();

        assert!(repo.is_unsent(&note.id).unwrap());
        assert_eq!(repo.accepted_token(&note.id).unwrap(), sent.content_hash);
    }

    #[test]
    fn a_refused_deletion_leaves_the_accepted_token_as_it_was() {
        let (db, key) = setup_test_db();
        let repo = NoteRepository::new(db.connection());
        let note = accepted_note(&repo, &key);
        edit(&repo, &note.id, &key, |note| note.content = "Second".to_string());
        let second = push(&repo, &note.id, &key);

        repo.hold_deletion(&note.id).unwrap();
        repo.refuse_held_deletions(&key).unwrap();
        assert_eq!(repo.accepted_token(&note.id).unwrap(), second);

        edit(&repo, &note.id, &key, |note| note.content = "Third".to_string());
        assert_eq!(repo.accepted_token(&note.id).unwrap(), second);
    }

    /// Today's sync carries on until the account is moved, so what it learns has to be there
    /// by then.
    #[test]
    fn a_note_another_device_deleted_is_marked_until_a_server_accepts_a_change() {
        let (db, key) = setup_test_db();
        let repo = NoteRepository::new(db.connection());
        let delete_elsewhere = || {
            let note = accepted_note(&repo, &key);
            repo.hold_deletion(&note.id).unwrap();
            assert!(!repo.get(&note.id, &key).unwrap().unwrap().deleted_elsewhere);
            repo.apply_held_deletions(Utc::now()).unwrap();
            repo.get(&note.id, &key).unwrap().unwrap()
        };

        let mut restored = delete_elsewhere();
        assert!(restored.deleted_elsewhere);
        restored.restore();
        repo.update(&restored, &key).unwrap();
        // Out of the bin, but until it's sent every other device still has it deleted
        let sent = repo.get(&restored.id, &key).unwrap().unwrap();
        assert!(sent.deleted_elsewhere && !sent.deleted);
        repo.mark_pushed(&sent, Utc::now()).unwrap();
        assert!(!repo.get(&restored.id, &key).unwrap().unwrap().deleted_elsewhere);

        // Tagged in the bin, and the server took that
        let mut tagged = delete_elsewhere();
        tagged.tags.push("still here".to_string());
        repo.update(&tagged, &key).unwrap();
        let sent = repo.get(&tagged.id, &key).unwrap().unwrap();
        assert!(sent.deleted_elsewhere);
        repo.mark_pushed(&sent, Utc::now()).unwrap();
        assert!(!repo.get(&tagged.id, &key).unwrap().unwrap().deleted_elsewhere);
    }

    #[test]
    fn a_deletion_the_user_has_not_answered_counts_as_deleted_elsewhere() {
        let (db, key) = setup_test_db();
        let repo = NoteRepository::new(db.connection());
        let note = accepted_note(&repo, &key);
        assert!(!repo.is_deleted_elsewhere(&note.id).unwrap());

        repo.hold_deletion(&note.id).unwrap();
        assert!(repo.is_deleted_elsewhere(&note.id).unwrap());
        // The user keeps it, which the server has still to accept
        repo.refuse_held_deletions(&key).unwrap();
        assert!(repo.is_deleted_elsewhere(&note.id).unwrap());
        push(&repo, &note.id, &key);
        assert!(!repo.is_deleted_elsewhere(&note.id).unwrap());

        repo.hold_deletion(&note.id).unwrap();
        repo.mark_pushed(&repo.get(&note.id, &key).unwrap().unwrap(), Utc::now()).unwrap();
        repo.hold_deletion(&note.id).unwrap();
        repo.apply_held_deletions(Utc::now()).unwrap();
        assert!(repo.is_deleted_elsewhere(&note.id).unwrap());
    }
}
