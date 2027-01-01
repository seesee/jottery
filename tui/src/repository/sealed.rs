//! What a device that has joined a sealed account keeps about it: the sync key, how far it
//! has pulled, deletions as revisions, and what couldn't be read or wasn't accepted. A
//! note's, version's or search's own part is in its own row.
//!
//! docs/sync-protocol.md describes the account. An account of today has nothing here, and nothing in
//! this file changes what becomes of it. `joining` is about the rows of a device that changes over.

use anyhow::{bail, Context, Result};
use chrono::{DateTime, Utc};
use rusqlite::types::{FromSql, FromSqlError, FromSqlResult, ValueRef};
use rusqlite::{params, Connection, OptionalExtension};
use tracing::warn;
use zeroize::Zeroizing;

use super::atomically;
use crate::crypto::sealed::SyncKeys;
use crate::crypto::{CryptoService, EncryptedData};
use crate::models::{Attachment, UnknownFields};
use crate::sealed_body::token_date;

/// The answer to a push had no room for the server's copy, also when the item went by itself. Or
/// a version was skipped for its note, which the server says it has
pub const NO_HEAD: &str = "noHead";
/// The server refused an item for a state that it was told the item is built on
pub const CONTRADICTION: &str = "contradiction";

/// How many items that can't be verified are recorded. A server can make up any number of them,
/// and nobody reads more
const MAX_UNVERIFIED: i64 = 1_000;

/// What a record is about, by the protocol's name for it. Files have no kind there.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ItemKind {
    Note,
    Version,
    Search,
    File,
}

impl ItemKind {
    const ALL: [Self; 4] = [Self::Note, Self::Version, Self::Search, Self::File];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Note => "note",
            Self::Version => "version",
            Self::Search => "search",
            Self::File => "file",
        }
    }

    /// None if it's a kind that a later version has added
    pub fn of(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.as_str() == name)
    }
}

impl FromSql for ItemKind {
    fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
        Self::of(value.as_str()?).ok_or(FromSqlError::InvalidType)
    }
}

/// The device's side of a sealed account, without the key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SealedDevice {
    pub generation: u64,
    pub key_id: String,
    /// Where the next pull starts, as the server gave it. Today's sync has its own.
    pub cursor: Option<String>,
    pub last_full_pull: Option<DateTime<Utc>>,
    /// Whether a pull from the beginning was begun, which goes on from the cursor
    pub is_pulling_all: bool,
    /// How many of those were begun
    pub full_pulls: i64,
}

/// A note or a search deleted for good on this device. Its row stays, sent or not, until
/// the device leaves the account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredDeletion {
    pub kind: ItemKind,
    pub id: String,
    pub deleted_at: DateTime<Utc>,
    /// The deletion's own token. One from before the device joined has none.
    pub token: Option<String>,
    pub hash_chain: Option<Vec<String>>,
    /// The last token of the item that a server accepted, before the deletion
    pub accepted_token: Option<String>,
    pub sent: bool,
}

/// The columns every deletion query reads, in the order `StoredDeletion::read` expects.
const DELETION_COLUMNS: &str = "kind, id, deleted_at, token, hash_chain, synced, accepted_token";

impl StoredDeletion {
    fn read(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            kind: row.get(0)?,
            id: row.get(1)?,
            // One that is damaged is no reason for the deletion not to go. It has to be the same
            // each time, as a deletion without a token gets one from it
            deleted_at: stored_time(row, 2).unwrap_or(DateTime::UNIX_EPOCH),
            token: row.get(3)?,
            hash_chain: row.get::<_, Option<String>>(4)?.and_then(|json| serde_json::from_str(&json).ok()),
            sent: row.get::<_, i32>(5)? != 0,
            accepted_token: row.get(6)?,
        })
    }
}

/// Something the server sent that wasn't stored, because it didn't open or check out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnverifiedItem {
    pub kind: ItemKind,
    pub id: String,
    /// The server's name for the revision. None if that couldn't be read, or for a file
    pub rev: Option<String>,
    pub reason: String,
    /// The user chose to put this device's copy over it, which is still to go up
    pub is_replaced: bool,
    /// Of a version, if it's known
    pub note_id: Option<String>,
}

/// Something the server refused by itself, which isn't sent again until it changes or
/// enough time has passed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeldBackItem {
    pub kind: ItemKind,
    pub id: String,
    /// The refused revision. A file has none, because it never changes.
    pub token: Option<String>,
    pub reason: String,
    pub refused_at: DateTime<Utc>,
}

const HELD_BACK_COLUMNS: &str = "kind, id, token, reason, refused_at";

impl HeldBackItem {
    fn read(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            kind: row.get(0)?,
            id: row.get(1)?,
            token: row.get(2)?,
            reason: row.get(3)?,
            // A damaged date is long ago, so that the item is tried again
            refused_at: stored_time(row, 4).unwrap_or(DateTime::UNIX_EPOCH),
        })
    }
}

fn stored_time(row: &rusqlite::Row<'_>, index: usize) -> rusqlite::Result<DateTime<Utc>> {
    row.get::<_, String>(index)?.parse().map_err(|e: chrono::ParseError| {
        rusqlite::Error::FromSqlConversionFailure(index, rusqlite::types::Type::Text, Box::new(e))
    })
}

/// The unknown fields of an item as its row holds them: ciphertext, like its content. None
/// if there are none. Those of a file the item no longer has are left out.
pub fn encrypt_extra(
    crypto: &CryptoService,
    extra: &UnknownFields,
    attachments: &[Attachment],
    key: &[u8; 32],
) -> Result<Option<String>> {
    if extra.is_empty() {
        return Ok(None);
    }
    let kept = extra.of_present(attachments);
    if kept.is_empty() {
        return Ok(None);
    }
    Ok(Some(serde_json::to_string(&crypto.encrypt_json(&kept, key)?)?))
}

/// The unknown fields out of a row. Ones that won't open are no reason to lose the item, so
/// they read as none.
pub fn decrypt_extra(crypto: &CryptoService, stored: Option<&str>, key: &[u8; 32]) -> UnknownFields {
    read_extra(crypto, stored, key).unwrap_or_else(|e| {
        warn!("[SealedSyncRepository] {e:#}");
        UnknownFields::default()
    })
}

/// The same where losing them would lose them everywhere.
pub fn read_extra(crypto: &CryptoService, stored: Option<&str>, key: &[u8; 32]) -> Result<UnknownFields> {
    let Some(stored) = stored else {
        return Ok(UnknownFields::default());
    };
    serde_json::from_str::<EncryptedData>(stored)
        .map_err(anyhow::Error::from)
        .and_then(|encrypted| crypto.decrypt_json(&encrypted, key))
        .context("Unknown fields can't be read")
}

pub struct SealedSyncRepository<'a> {
    pub(super) conn: &'a Connection,
    crypto: CryptoService,
}

impl<'a> SealedSyncRepository<'a> {
    pub fn new(conn: &'a Connection) -> Self {
        Self { conn, crypto: CryptoService::new() }
    }

    /// Whether this device holds a sync key. The vault can be locked.
    pub fn is_joined(&self) -> Result<bool> {
        Ok(self.conn.query_row("SELECT EXISTS (SELECT 1 FROM sealed_sync)", [], |row| row.get(0))?)
    }

    /// Hold an account's sync key, encrypted under the vault's own. Whatever was known about
    /// another key or generation goes, the cursor included, so the next pull is a full one.
    /// No version or file counts as sent any more, as none has been sent under this key. A pending
    /// key has either become this one or lost its purpose.
    ///
    /// `key_updated_at` is the time of the wrapped key that it came from, if that is known.
    ///
    /// Only for `sealed_sync::join`, which makes sure that no sync runs.
    pub fn join(
        &self, sync_key: &[u8; 32], generation: u64, key_id: &str, key_updated_at: Option<&str>, local_key: &[u8; 32],
    ) -> Result<()> {
        if SyncKeys::derive(sync_key).key_id() != key_id {
            bail!("The key id isn't that of the sync key");
        }
        let stored = serde_json::to_string(&self.crypto.wrap_master_key(local_key, sync_key)?)?;

        atomically(self.conn, || {
            self.conn.execute(
                "INSERT OR REPLACE INTO sealed_sync (id, sync_key, generation, key_id, key_updated_at) VALUES (1, ?1, ?2, ?3, ?4)",
                params![stored, i64::try_from(generation)?, key_id, key_updated_at],
            )?;
            self.turn_to_joined_key(key_updated_at)?;
            if let Some(user_id) = self.user_id()? {
                self.see_joined(&user_id, generation)?;
            }
            self.forget_what_was_sent()?;
            self.forget_problems()
        })
    }

    /// Forget the sync key and everything about its account, in the caller's transaction if
    /// there is one. Notes, versions and searches keep all they have, their tokens and
    /// chains included, so that joining again builds on them. The highest generation seen stays.
    ///
    /// A device that hasn't joined has nothing to forget but a key it was going to give the
    /// account, and keeps what it always kept.
    pub fn leave(&self) -> Result<()> {
        atomically(self.conn, || {
            let has_joined = self.conn.execute("DELETE FROM sealed_sync", [])? > 0;
            self.forget_keys()?;
            if !has_joined {
                return Ok(());
            }
            self.forget_problems()?;
            // With version 1 an edit can leave the token as it is, so that says nothing any more
            self.forget_only_missing()?;
            // What the server had is a record of that server. The rest is still to be sent
            self.conn.execute("DELETE FROM note_deletions WHERE synced = 1", [])?;
            self.forget_what_was_sent()
        })
    }

    /// Files the server is owed stay so, or today's sync wouldn't send them by themselves.
    fn forget_what_was_sent(&self) -> Result<()> {
        self.conn.execute("UPDATE note_versions SET pushed = 0", [])?;
        self.conn.execute("UPDATE attachments SET pushed = 0 WHERE pushed = 1", [])?;
        Ok(())
    }

    /// What only this account's server had to do with
    fn forget_problems(&self) -> Result<()> {
        for table in ["unverified_items", "held_back_items", "lost_uploads", "waiting_versions"] {
            self.conn.execute(&format!("DELETE FROM {table}"), [])?;
        }
        self.conn.execute("UPDATE held_deletions SET token = NULL, hash_chain = NULL", [])?;
        Ok(())
    }

    /// What this device knows about its account, or None if it hasn't joined.
    pub fn device(&self) -> Result<Option<SealedDevice>> {
        Ok(self.conn
            .query_row("SELECT generation, key_id, cursor, last_full_pull, pulling_all, full_pulls FROM sealed_sync", [], |row| {
                Ok(SealedDevice {
                    generation: row.get::<_, i64>(0)?.try_into()
                        .map_err(|_| rusqlite::Error::IntegralValueOutOfRange(0, 0))?,
                    key_id: row.get(1)?,
                    cursor: row.get(2)?,
                    last_full_pull: row.get::<_, Option<String>>(3)?.and_then(|text| text.parse().ok()),
                    is_pulling_all: row.get::<_, i32>(4)? != 0,
                    full_pulls: row.get(5)?,
                })
            })
            .optional()?)
    }

    /// What tells this joining from another, also of the same account: the sync key as it's
    /// stored, which is ciphertext and never the same twice. None if this device hasn't joined.
    pub fn joining(&self) -> Result<Option<String>> {
        Ok(self.conn.query_row("SELECT sync_key FROM sealed_sync", [], |row| row.get(0)).optional()?)
    }

    /// The sync key, or None if this device hasn't joined.
    pub fn sync_key(&self, local_key: &[u8; 32]) -> Result<Option<Zeroizing<[u8; 32]>>> {
        self.joining()?
            .map(|stored| {
                serde_json::from_str::<EncryptedData>(&stored)
                    .map_err(anyhow::Error::from)
                    .and_then(|wrapped| self.crypto.unwrap_master_key(local_key, &wrapped))
                    .map(Zeroizing::new)
                    .context("The sync key doesn't open with this vault's key")
            })
            .transpose()
    }

    /// The token of an item from before there were hashes. Every device gives it the same one.
    /// `modified_at` is as its row has it, and `token_date` says how it goes into the token.
    pub fn legacy_token(&self, kind: ItemKind, id: &str, modified_at: &str, local_key: &[u8; 32]) -> Result<String> {
        let sync_key = self.sync_key(local_key)?.context("This device hasn't joined a sealed account")?;
        Ok(SyncKeys::derive(&sync_key).legacy_token(kind.as_str(), id, &token_date(modified_at))?)
    }

    /// Save how far the pull has got. This goes in one transaction with the page it follows.
    pub fn set_cursor(&self, cursor: Option<&str>) -> Result<()> {
        self.conn.execute("UPDATE sealed_sync SET cursor = ?1", params![cursor])?;
        Ok(())
    }

    pub fn set_last_full_pull(&self, at: DateTime<Utc>) -> Result<()> {
        self.conn.execute("UPDATE sealed_sync SET last_full_pull = ?1, pulling_all = 0", params![at.to_rfc3339()])?;
        Ok(())
    }

    /// Pull everything again from the beginning. What can't be verified is found again on the
    /// way, but for what the user chose to put this device's copy over.
    pub fn begin_full_pull(&self) -> Result<()> {
        self.conn.execute("UPDATE sealed_sync SET cursor = NULL, pulling_all = 1, full_pulls = full_pulls + 1, unrecorded = 0", [])?;
        self.forget_brought()?;
        self.conn.execute(
            "DELETE FROM unverified_items WHERE replaced = 0 AND reason NOT IN (?1, ?2)",
            params![NO_HEAD, CONTRADICTION],
        )?;
        Ok(())
    }

    /// Record a deletion, over any earlier one of the same item.
    pub fn record_deletion(&self, deletion: &StoredDeletion) -> Result<()> {
        let chain = deletion.hash_chain.as_ref().map(serde_json::to_string).transpose()?;
        self.conn.execute(
            "INSERT OR REPLACE INTO note_deletions (id, deleted_at, synced, kind, token, hash_chain, accepted_token)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                &deletion.id,
                deletion.deleted_at.to_rfc3339(),
                deletion.sent as i32,
                deletion.kind.as_str(),
                &deletion.token,
                chain,
                &deletion.accepted_token,
            ],
        )?;
        Ok(())
    }

    /// Every deletion this device made, sent or not.
    #[cfg(test)]
    pub fn deletions(&self) -> Result<Vec<StoredDeletion>> {
        let mut stmt = self.conn.prepare(&format!("SELECT {DELETION_COLUMNS} FROM note_deletions ORDER BY id"))?;
        let rows = stmt.query_map([], StoredDeletion::read)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn deletion(&self, kind: ItemKind, id: &str) -> Result<Option<StoredDeletion>> {
        Ok(self.conn
            .query_row(
                &format!("SELECT {DELETION_COLUMNS} FROM note_deletions WHERE kind = ?1 AND id = ?2"),
                params![kind.as_str(), id],
                StoredDeletion::read,
            )
            .optional()?)
    }

    /// The deletion of an item that is to exist again, which is then no longer recorded.
    pub fn take_deletion(&self, kind: ItemKind, id: &str) -> Result<Option<StoredDeletion>> {
        let deletion = self.deletion(kind, id)?;
        self.conn.execute("DELETE FROM note_deletions WHERE kind = ?1 AND id = ?2", params![kind.as_str(), id])?;
        Ok(deletion)
    }

    /// Record an item that couldn't be verified. A sync can still be running when the user
    /// disconnects, so nothing is recorded once this device has left. What the user chose to do
    /// about this very revision stays chosen. False if there was no room for it.
    pub fn report_unverified(&self, kind: ItemKind, id: &str, rev: Option<&str>, reason: &str) -> Result<bool> {
        let recorded = self.conn.execute(
            "INSERT INTO unverified_items (kind, id, rev, reason)
             SELECT ?1, ?2, ?3, ?4 WHERE EXISTS (SELECT 1 FROM sealed_sync)
                AND (EXISTS (SELECT 1 FROM unverified_items WHERE kind = ?1 AND id = ?2)
                    OR (SELECT COUNT(*) FROM unverified_items) < ?5)
             ON CONFLICT (kind, id) DO UPDATE SET
                replaced = CASE WHEN rev IS excluded.rev THEN replaced ELSE 0 END, rev = excluded.rev, reason = excluded.reason",
            params![kind.as_str(), id, rev, reason, MAX_UNVERIFIED],
        )?;
        Ok(recorded > 0)
    }

    /// Count one that a pull brought and that there was no room for. The next pull won't bring it
    /// again, so the number stays until everything is pulled anew.
    pub fn count_unrecorded(&self) -> Result<()> {
        self.conn.execute("UPDATE sealed_sync SET unrecorded = unrecorded + 1", [])?;
        Ok(())
    }

    pub fn unrecorded(&self) -> Result<usize> {
        let count: Option<u32> = self.conn.query_row("SELECT unrecorded FROM sealed_sync", [], |row| row.get(0)).optional()?;
        Ok(count.unwrap_or(0) as usize)
    }

    /// Which note a version that couldn't be verified is of, as the server says
    pub fn name_note_of_unverified(&self, version_key: &str, note_id: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE unverified_items SET note_id = ?1 WHERE kind = 'version' AND id = ?2",
            params![note_id, version_key],
        )?;
        Ok(())
    }

    /// The user has this device's copy put over one that couldn't be verified. Until it has
    /// gone up, the push has to name the bad one, or the server would refuse it.
    pub fn mark_replaced(&self, kind: ItemKind, id: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE unverified_items SET replaced = 1 WHERE kind = ?1 AND id = ?2",
            params![kind.as_str(), id],
        )?;
        Ok(())
    }

    /// A pull brought a good copy, or starts anew. What the server did with this device's push is
    /// no fault of a copy, and that record goes only once nothing is unsent.
    pub fn forget_bad_copy(&self, kind: ItemKind, id: &str) -> Result<()> {
        self.conn.execute(
            "DELETE FROM unverified_items WHERE kind = ?1 AND id = ?2 AND reason NOT IN (?3, ?4)",
            params![kind.as_str(), id, NO_HEAD, CONTRADICTION],
        )?;
        Ok(())
    }

    /// The item has opened since, or is gone.
    pub fn forget_unverified(&self, kind: ItemKind, id: &str) -> Result<()> {
        self.conn.execute("DELETE FROM unverified_items WHERE kind = ?1 AND id = ?2", params![kind.as_str(), id])?;
        Ok(())
    }

    pub fn unverified(&self) -> Result<Vec<UnverifiedItem>> {
        let mut stmt = self.conn.prepare("SELECT kind, id, rev, reason, replaced, note_id FROM unverified_items ORDER BY kind, id")?;
        let rows = stmt.query_map([], |row| {
            Ok(UnverifiedItem {
                kind: row.get(0)?,
                id: row.get(1)?,
                rev: row.get(2)?,
                reason: row.get(3)?,
                is_replaced: row.get::<_, i32>(4)? != 0,
                note_id: row.get(5)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Record that the server refused an item, unless this device has left since.
    pub fn hold_back(
        &self,
        kind: ItemKind,
        id: &str,
        token: Option<&str>,
        reason: &str,
        refused_at: DateTime<Utc>,
    ) -> Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO held_back_items (kind, id, token, reason, refused_at)
             SELECT ?1, ?2, ?3, ?4, ?5 WHERE EXISTS (SELECT 1 FROM sealed_sync)",
            params![kind.as_str(), id, token, reason, refused_at.to_rfc3339()],
        )?;
        Ok(())
    }

    /// The server took it, or there is something else to send for it.
    pub fn release(&self, kind: ItemKind, id: &str) -> Result<()> {
        self.conn.execute("DELETE FROM held_back_items WHERE kind = ?1 AND id = ?2", params![kind.as_str(), id])?;
        Ok(())
    }

    pub fn held_back_item(&self, kind: ItemKind, id: &str) -> Result<Option<HeldBackItem>> {
        Ok(self.conn
            .query_row(
                &format!("SELECT {HELD_BACK_COLUMNS} FROM held_back_items WHERE kind = ?1 AND id = ?2"),
                params![kind.as_str(), id],
                HeldBackItem::read,
            )
            .optional()?)
    }

    /// The bad revision that the user has this device's copy put over, if it's about this item
    pub fn replaced_rev(&self, kind: ItemKind, id: &str) -> Result<Option<String>> {
        let rev: Option<Option<String>> = self.conn
            .query_row(
                "SELECT rev FROM unverified_items WHERE kind = ?1 AND id = ?2 AND replaced = 1",
                params![kind.as_str(), id],
                |row| row.get(0),
            )
            .optional()?;
        Ok(rev.flatten())
    }

    /// The upload of a file was lost, though the connection was there. Says how often in a row.
    pub fn count_lost_upload(&self, id: &str) -> Result<u32> {
        self.conn.execute(
            "INSERT INTO lost_uploads (id, lost) SELECT ?1, 1 WHERE EXISTS (SELECT 1 FROM sealed_sync)
             ON CONFLICT (id) DO UPDATE SET lost = lost + 1",
            params![id],
        )?;
        let lost = self.conn.query_row("SELECT lost FROM lost_uploads WHERE id = ?1", params![id], |row| row.get(0));
        Ok(lost.optional()?.unwrap_or(0))
    }

    pub fn forget_lost_uploads(&self, id: &str) -> Result<()> {
        self.conn.execute("DELETE FROM lost_uploads WHERE id = ?1", params![id])?;
        Ok(())
    }

    /// The files whose last upload was lost
    pub fn lost_uploads(&self) -> Result<Vec<String>> {
        let mut stmt = self.conn.prepare("SELECT id FROM lost_uploads")?;
        let ids = stmt.query_map([], |row| row.get(0))?.collect::<rusqlite::Result<_>>()?;
        Ok(ids)
    }

    /// Keep a version, sealed as it came, until its note comes: a version's row needs its note's.
    pub fn let_version_wait(&self, id: &str, note_id: &str, rev: &str, data: &[u8]) -> Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO waiting_versions (id, note_id, rev, data)
             SELECT ?1, ?2, ?3, ?4 WHERE EXISTS (SELECT 1 FROM sealed_sync)",
            params![id, note_id, rev, data],
        )?;
        Ok(())
    }

    /// The versions that waited for a note, which are then no longer kept here. Each is its id,
    /// its rev and the sealed data.
    pub fn take_waiting_versions(&self, note_id: &str) -> Result<Vec<(String, String, Vec<u8>)>> {
        let mut stmt = self.conn.prepare("SELECT id, rev, data FROM waiting_versions WHERE note_id = ?1 ORDER BY rowid")?;
        let waiting = stmt.query_map(params![note_id], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        if !waiting.is_empty() {
            self.conn.execute("DELETE FROM waiting_versions WHERE note_id = ?1", params![note_id])?;
        }
        Ok(waiting)
    }

    /// Notes that are here though versions still wait for them
    pub fn notes_no_longer_waited_for(&self) -> Result<Vec<String>> {
        let mut stmt = self.conn.prepare("SELECT DISTINCT note_id FROM waiting_versions WHERE note_id IN (SELECT id FROM notes)")?;
        let ids = stmt.query_map([], |row| row.get(0))?.collect::<rusqlite::Result<_>>()?;
        Ok(ids)
    }

    pub fn held_back(&self) -> Result<Vec<HeldBackItem>> {
        let mut stmt = self.conn.prepare(&format!("SELECT {HELD_BACK_COLUMNS} FROM held_back_items ORDER BY kind, id"))?;
        let rows = stmt.query_map([], HeldBackItem::read)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::sealed::generate_sync_key;
    use base64::{engine::general_purpose, Engine as _};
    use crate::db::Database;
    use crate::models::sync::SyncMetadata;
    use crate::models::Note;
    use crate::repository::{attachment::AttachmentRepository, sync::SyncRepository, NoteRepository, NoteVersionRepository, VersionReason};
    use serde_json::json;

    const GENERATION: u64 = 3;

    fn database() -> (Database, [u8; 32]) {
        let db = Database::in_memory(&uuid::Uuid::new_v4().to_string()).unwrap();
        (db, CryptoService::new().generate_master_key())
    }

    fn date(text: &str) -> DateTime<Utc> {
        text.parse().unwrap()
    }

    /// Join with a new sync key, returning it.
    fn join(repo: &SealedSyncRepository<'_>, local_key: &[u8; 32]) -> Zeroizing<[u8; 32]> {
        let sync_key = generate_sync_key();
        let key_id = SyncKeys::derive(&sync_key).key_id().to_string();
        repo.join(&sync_key, GENERATION, &key_id, None, local_key).unwrap();
        sync_key
    }

    fn deletion(kind: ItemKind, id: &str, sent: bool) -> StoredDeletion {
        StoredDeletion {
            kind,
            id: id.to_string(),
            deleted_at: date("2026-01-01T00:00:00Z"),
            token: Some("token".to_string()),
            hash_chain: Some(vec!["token".to_string(), "before".to_string()]),
            accepted_token: Some("before".to_string()),
            sent,
        }
    }

    #[test]
    fn a_new_vault_has_not_joined() {
        let (db, key) = database();
        let repo = SealedSyncRepository::new(db.connection());

        assert!(!repo.is_joined().unwrap());
        assert_eq!(repo.device().unwrap(), None);
        assert!(repo.sync_key(&key).unwrap().is_none());
        assert!(repo.unverified().unwrap().is_empty());
        assert!(repo.held_back().unwrap().is_empty());
        assert!(repo.deletions().unwrap().is_empty());
    }

    #[test]
    fn joining_stores_the_key_and_starts_from_the_beginning() {
        let (db, key) = database();
        let repo = SealedSyncRepository::new(db.connection());

        let sync_key = join(&repo, &key);

        assert!(repo.is_joined().unwrap());
        assert_eq!(repo.sync_key(&key).unwrap().unwrap(), sync_key);
        assert_eq!(repo.device().unwrap().unwrap(), SealedDevice {
            generation: GENERATION,
            key_id: SyncKeys::derive(&sync_key).key_id().to_string(),
            cursor: None,
            last_full_pull: None,
            is_pulling_all: false,
            full_pulls: 0,
        });
    }

    #[test]
    fn the_sync_key_is_stored_as_ciphertext_and_needs_the_local_key() {
        let (db, key) = database();
        let repo = SealedSyncRepository::new(db.connection());
        let sync_key = join(&repo, &key);

        let stored: String = db.connection()
            .query_row("SELECT sync_key FROM sealed_sync", [], |row| row.get(0)).unwrap();
        for form in [general_purpose::STANDARD.encode(*sync_key), general_purpose::URL_SAFE_NO_PAD.encode(*sync_key), hex::encode(*sync_key)] {
            assert!(!stored.contains(&form));
        }

        let error = repo.sync_key(&CryptoService::new().generate_master_key()).unwrap_err();
        assert!(!format!("{error:?}").contains(&stored));
        // Joined all the same: that is asked while the vault is locked
        assert!(repo.is_joined().unwrap());
    }

    /// Changing the password wraps the same master key again.
    #[test]
    fn the_sync_key_opens_after_a_change_of_password() {
        let (db, key) = database();
        let (conn, crypto) = (db.connection(), CryptoService::new());
        let password = || uuid::Uuid::new_v4().to_string();
        crate::vault::store_local_envelope(conn, &crypto, &password(), &key).unwrap();
        let repo = SealedSyncRepository::new(conn);
        let sync_key = join(&repo, &key);

        let changed = password();
        crate::vault::store_local_envelope(conn, &crypto, &changed, &key).unwrap();

        let unlocked = crate::vault::unlock(conn, &crypto, &changed).unwrap();
        assert_eq!(repo.sync_key(&unlocked).unwrap().unwrap(), sync_key);
    }

    /// The server is told the key id, so a wrong one would look like another key for good.
    #[test]
    fn a_key_id_that_is_not_the_keys_own_is_refused() {
        let (db, key) = database();
        let repo = SealedSyncRepository::new(db.connection());

        assert!(repo.join(&generate_sync_key(), GENERATION, "another", None, &key).is_err());

        assert!(!repo.is_joined().unwrap());
    }

    #[test]
    fn the_cursor_and_the_last_full_pull_are_kept() {
        let (db, key) = database();
        let repo = SealedSyncRepository::new(db.connection());
        join(&repo, &key);

        repo.set_cursor(Some("v2.3.40")).unwrap();
        repo.set_last_full_pull(date("2026-12-30T10:00:00Z")).unwrap();

        let device = repo.device().unwrap().unwrap();
        assert_eq!(device.cursor.as_deref(), Some("v2.3.40"));
        assert_eq!(device.last_full_pull, Some(date("2026-12-30T10:00:00Z")));

        // Settings are saved by writing all of sync_metadata again
        SyncRepository::new(db.connection()).update_metadata(&SyncMetadata::default()).unwrap();
        assert_eq!(repo.device().unwrap().unwrap(), device);
    }

    #[test]
    fn joining_again_with_another_key_starts_afresh() {
        let (db, key) = database();
        let repo = SealedSyncRepository::new(db.connection());
        join(&repo, &key);
        repo.set_cursor(Some("v2.3.40")).unwrap();
        repo.report_unverified(ItemKind::Note, "n", Some("rev"), "it didn't open").unwrap();
        repo.hold_back(ItemKind::File, "f", None, "too large", date("2026-12-30T10:00:00Z")).unwrap();

        let second = join(&repo, &key);

        assert_eq!(repo.sync_key(&key).unwrap().unwrap(), second);
        assert_eq!(repo.device().unwrap().unwrap().cursor, None);
        assert!(repo.unverified().unwrap().is_empty());
        assert!(repo.held_back().unwrap().is_empty());
    }

    #[test]
    fn leaving_clears_what_belonged_to_the_account_and_keeps_the_notes() {
        let (db, key) = database();
        let repo = SealedSyncRepository::new(db.connection());
        join(&repo, &key);
        let mut note = Note::new("Kept".to_string());
        note.content_hash = Some("token".to_string());
        note.hash_chain = Some(vec!["token".to_string(), "before".to_string()]);
        note.sync_hash = Some("before".to_string());
        let notes = NoteRepository::new(db.connection());
        notes.create_as_given(&note, &key).unwrap();
        repo.set_cursor(Some("v2.3.40")).unwrap();
        repo.report_unverified(ItemKind::Note, "n", Some("rev"), "it didn't open").unwrap();
        repo.hold_back(ItemKind::File, "f", None, "too large", date("2026-12-30T10:00:00Z")).unwrap();
        repo.record_deletion(&deletion(ItemKind::Note, "sent", true)).unwrap();
        repo.record_deletion(&deletion(ItemKind::Note, "unsent", false)).unwrap();

        repo.leave().unwrap();

        assert!(!repo.is_joined().unwrap());
        assert_eq!(repo.device().unwrap(), None);
        assert!(repo.sync_key(&key).unwrap().is_none());
        assert!(repo.unverified().unwrap().is_empty());
        assert!(repo.held_back().unwrap().is_empty());
        // The next server still has to hear of the one that never went
        assert_eq!(repo.deletions().unwrap(), [deletion(ItemKind::Note, "unsent", false)]);

        let kept = notes.get(&note.id, &key).unwrap().unwrap();
        assert_eq!(kept.content, "Kept");
        assert_eq!((kept.content_hash, kept.hash_chain, kept.sync_hash), (note.content_hash, note.hash_chain, note.sync_hash));
    }

    /// An account that isn't joined must behave exactly as before.
    #[test]
    fn leaving_does_nothing_on_a_device_that_has_not_joined() {
        let (db, _) = database();
        let repo = SealedSyncRepository::new(db.connection());
        repo.record_deletion(&deletion(ItemKind::Note, "sent", true)).unwrap();

        repo.leave().unwrap();

        assert_eq!(repo.deletions().unwrap().len(), 1);
    }

    /// Another account has none of the history or files this one took.
    #[test]
    fn leaving_forgets_which_versions_and_files_were_sent() {
        let (db, key) = database();
        let repo = SealedSyncRepository::new(db.connection());
        let note = Note::new("Text".to_string());
        NoteRepository::new(db.connection()).create(&note, &key).unwrap();
        let (versions, files) = (NoteVersionRepository::new(db.connection()), AttachmentRepository::new(db.connection()));
        let version = versions.create_version(&note, Utc::now(), VersionReason::Sync, &key).unwrap().unwrap();
        versions.mark_pushed(&[version]).unwrap();
        files.store("file", "f", "image/png", 1, b"f", &key).unwrap();
        files.mark_pushed("file").unwrap();

        // As before on a device that hasn't joined
        repo.leave().unwrap();
        assert!(versions.get_unpushed_versions(&note.id, &key).unwrap().is_empty());
        assert!(files.is_pushed("file").unwrap());

        join(&repo, &key);
        repo.leave().unwrap();
        assert_eq!(versions.get_unpushed_versions(&note.id, &key).unwrap().len(), 1);
        assert!(!files.is_pushed("file").unwrap());
    }

    /// A file wrongly taken for sent would be missing on every other device. One that is owed
    /// goes by itself, so it has to stay owed: nothing else may send it.
    #[test]
    fn joining_and_leaving_both_mark_every_version_and_file_as_not_sent() {
        let (db, key) = database();
        let repo = SealedSyncRepository::new(db.connection());
        let note = Note::new("Text".to_string());
        NoteRepository::new(db.connection()).create(&note, &key).unwrap();
        let versions = NoteVersionRepository::new(db.connection());
        let version = versions.create_version(&note, Utc::now(), VersionReason::Sync, &key).unwrap().unwrap();
        versions.mark_pushed(std::slice::from_ref(&version)).unwrap();
        let unsent_versions = || versions.get_unpushed_versions(&note.id, &key).unwrap().len();
        assert_eq!(unsent_versions(), 0);
        let files = AttachmentRepository::new(db.connection());
        for id in ["sent", "owed"] {
            files.store(id, "f", "image/png", 1, b"f", &key).unwrap();
        }
        files.mark_pushed("sent").unwrap();
        files.mark_owed("owed").unwrap();

        join(&repo, &key);
        assert_eq!(unsent_versions(), 1);
        assert!(!files.is_pushed("sent").unwrap());
        assert!(files.is_owed("owed").unwrap());

        versions.mark_pushed(&[version]).unwrap();
        files.mark_pushed("sent").unwrap();
        repo.leave().unwrap();
        assert_eq!(unsent_versions(), 1);
        assert!(!files.is_pushed("sent").unwrap());
        assert!(files.is_owed("owed").unwrap());
    }

    /// A sync can still be running when the user disconnects.
    #[test]
    fn nothing_is_recorded_about_an_account_that_was_left() {
        let (db, _) = database();
        let repo = SealedSyncRepository::new(db.connection());

        repo.set_cursor(Some("v2.3.40")).unwrap();
        repo.report_unverified(ItemKind::Note, "n", Some("rev"), "it didn't open").unwrap();
        repo.hold_back(ItemKind::File, "f", None, "too large", date("2026-12-30T10:00:00Z")).unwrap();

        assert!(!repo.is_joined().unwrap());
        assert!(repo.unverified().unwrap().is_empty());
        assert!(repo.held_back().unwrap().is_empty());
    }

    #[test]
    fn leaving_goes_with_the_callers_transaction() {
        let (db, key) = database();
        let repo = SealedSyncRepository::new(db.connection());
        join(&repo, &key);

        let transaction = db.connection().unchecked_transaction().unwrap();
        repo.leave().unwrap();
        drop(transaction);

        assert!(repo.is_joined().unwrap());
    }

    #[test]
    fn disconnecting_and_another_account_both_leave() {
        let (db, key) = database();
        let repo = SealedSyncRepository::new(db.connection());
        let sync = SyncRepository::new(db.connection());

        join(&repo, &key);
        sync.clear_all(&key).unwrap();
        assert!(!repo.is_joined().unwrap());

        join(&repo, &key);
        sync.switch_account(&SyncMetadata { sync_endpoint: "https://other.example.com".to_string(), ..Default::default() }).unwrap();
        assert!(!repo.is_joined().unwrap());
        assert_eq!(sync.get_metadata().unwrap().unwrap().sync_endpoint, "https://other.example.com");
    }

    #[test]
    fn a_deletion_keeps_its_token_and_chain_whether_or_not_it_was_sent() {
        let (db, _) = database();
        let repo = SealedSyncRepository::new(db.connection());
        let (note, search) = (deletion(ItemKind::Note, "a", false), deletion(ItemKind::Search, "b", false));
        repo.record_deletion(&note).unwrap();
        repo.record_deletion(&search).unwrap();

        NoteRepository::new(db.connection()).mark_deletions_synced(&["a".to_string()]).unwrap();

        assert_eq!(repo.deletions().unwrap(), [StoredDeletion { sent: true, ..note }, search]);
    }

    /// Today's sync knows only notes, and would delete whatever note had a search's id.
    #[test]
    fn todays_sync_sends_the_deletions_of_notes_alone() {
        let (db, _) = database();
        let repo = SealedSyncRepository::new(db.connection());
        repo.record_deletion(&deletion(ItemKind::Note, "a", false)).unwrap();
        repo.record_deletion(&deletion(ItemKind::Search, "b", false)).unwrap();

        let pending = NoteRepository::new(db.connection()).get_pending_deletions().unwrap();

        assert_eq!(pending, [("a".to_string(), "2026-01-01T00:00:00+00:00".to_string())]);
    }

    #[test]
    fn unverified_items_are_recorded_once_and_go_when_they_open() {
        let (db, key) = database();
        let repo = SealedSyncRepository::new(db.connection());
        join(&repo, &key);

        repo.report_unverified(ItemKind::Note, "n", Some("rev-1"), "it didn't open").unwrap();
        repo.report_unverified(ItemKind::Note, "n", Some("rev-2"), "another item's body").unwrap();
        repo.report_unverified(ItemKind::Version, "n", Some("rev-3"), "it didn't open").unwrap();
        assert_eq!(repo.unverified().unwrap(), [
            UnverifiedItem {
                kind: ItemKind::Note, id: "n".to_string(), rev: Some("rev-2".to_string()), reason: "another item's body".to_string(),
                is_replaced: false,
                note_id: None,
            },
            UnverifiedItem {
                kind: ItemKind::Version, id: "n".to_string(), rev: Some("rev-3".to_string()), reason: "it didn't open".to_string(),
                is_replaced: false,
                note_id: None,
            },
        ]);

        repo.forget_unverified(ItemKind::Note, "n").unwrap();
        assert_eq!(repo.unverified().unwrap().len(), 1);
    }

    #[test]
    fn what_was_refused_is_kept_with_its_token_and_when() {
        let (db, key) = database();
        let repo = SealedSyncRepository::new(db.connection());
        join(&repo, &key);
        let at = date("2026-12-30T10:00:00Z");

        repo.hold_back(ItemKind::Note, "n", Some("token"), "too large", at).unwrap();
        repo.hold_back(ItemKind::File, "f", None, "too large", at).unwrap();
        assert_eq!(repo.held_back().unwrap(), [
            HeldBackItem { kind: ItemKind::File, id: "f".to_string(), token: None, reason: "too large".to_string(), refused_at: at },
            HeldBackItem { kind: ItemKind::Note, id: "n".to_string(), token: Some("token".to_string()), reason: "too large".to_string(), refused_at: at },
        ]);

        repo.release(ItemKind::Note, "n").unwrap();
        assert_eq!(repo.held_back().unwrap().len(), 1);
    }

    #[test]
    fn unknown_fields_are_stored_as_ciphertext_and_only_for_files_the_item_has() {
        let (_, key) = database();
        let crypto = CryptoService::new();
        let fields = |value: serde_json::Value| value.as_object().unwrap().clone();
        let mut extra = UnknownFields { fields: fields(json!({ "later": { "secret": [1, null, "two"] } })), ..Default::default() };
        extra.attachments.insert("here".to_string(), fields(json!({ "width": 3 })));
        extra.attachments.insert("gone".to_string(), fields(json!({ "width": 4 })));
        let attachment = Attachment {
            id: "here".to_string(), filename: "f".to_string(), mime_type: "image/png".to_string(), size: 1,
            data: "here".to_string(), thumbnail_data: None,
        };

        let stored = encrypt_extra(&crypto, &extra, &[attachment], &key).unwrap().unwrap();

        assert!(!stored.contains("secret") && !stored.contains("width"));
        extra.attachments.remove("gone");
        assert_eq!(decrypt_extra(&crypto, Some(&stored), &key), extra);

        assert_eq!(encrypt_extra(&crypto, &UnknownFields::default(), &[], &key).unwrap(), None);
        assert_eq!(decrypt_extra(&crypto, None, &key), UnknownFields::default());
    }
}
