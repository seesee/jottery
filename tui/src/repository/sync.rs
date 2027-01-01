use std::collections::HashMap;

use anyhow::Result;
use chrono::{DateTime, Utc};
use rusqlite::{params, Connection, OptionalExtension};

use super::{atomically, sealed::SealedSyncRepository};
use crate::models::sync::{ConflictData, NoteSyncMetadata, SyncMetadata, SyncStatus};

/// A timestamp column. A value that won't parse fails the query rather than
/// panicking, because this table holds whatever an older build wrote.
fn stored_time(row: &rusqlite::Row<'_>, index: usize) -> rusqlite::Result<DateTime<Utc>> {
    row.get::<_, String>(index)?.parse().map_err(|e: chrono::ParseError| {
        rusqlite::Error::FromSqlConversionFailure(index, rusqlite::types::Type::Text, Box::new(e))
    })
}

/// What tells one connection to an account from another, also from a later one to the same
/// account: a key is stored as ciphertext, which is never the same twice.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountConnection {
    endpoint: String,
    api_key: Option<String>,
    joining: Option<String>,
}

impl AccountConnection {
    /// The one of a device that hasn't joined a sealed account, as `metadata` has it.
    pub fn of(metadata: &SyncMetadata) -> Self {
        Self { endpoint: metadata.sync_endpoint.clone(), api_key: metadata.api_key.clone(), joining: None }
    }
}

/// Repository for sync metadata operations
pub struct SyncRepository<'a> {
    conn: &'a Connection,
}

impl<'a> SyncRepository<'a> {
    /// Create a new sync repository
    pub fn new(conn: &'a Connection) -> Self {
        Self { conn }
    }

    /// Get global sync metadata
    pub fn get_metadata(&self) -> Result<Option<SyncMetadata>> {
        let result = self.conn
            .query_row(
                "SELECT last_sync_at, last_push_at, last_pull_at, api_key, client_id,
                        sync_enabled, sync_endpoint, auto_sync_interval, user_email,
                        pending_registration_email, pending_device_name, user_id,
                        server_key_seen, server_key_stale, pull_cursor
                 FROM sync_metadata WHERE id = 1",
                [],
                |row| {
                    Ok(SyncMetadata {
                        last_sync_at: row
                            .get::<_, Option<String>>(0)?
                            .map(|s| s.parse())
                            .transpose()
                            .ok()
                            .flatten(),
                        last_push_at: row
                            .get::<_, Option<String>>(1)?
                            .map(|s| s.parse())
                            .transpose()
                            .ok()
                            .flatten(),
                        last_pull_at: row
                            .get::<_, Option<String>>(2)?
                            .map(|s| s.parse())
                            .transpose()
                            .ok()
                            .flatten(),
                        api_key: row.get(3)?,
                        client_id: row.get(4)?,
                        sync_enabled: row.get::<_, i32>(5)? != 0,
                        sync_endpoint: row.get(6)?,
                        auto_sync_interval: row.get(7)?,
                        user_email: row.get(8)?,
                        pending_registration_email: row.get(9)?,
                        pending_device_name: row.get(10)?,
                        user_id: row.get(11)?,
                        server_key_seen: row.get(12)?,
                        server_key_stale: row.get::<_, i32>(13)? != 0,
                        pull_cursor: row.get(14)?,
                    })
                },
            )
            .optional()?;

        Ok(result)
    }

    /// Update global sync metadata
    pub fn update_metadata(&self, metadata: &SyncMetadata) -> Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO sync_metadata (
                id, last_sync_at, last_push_at, last_pull_at, api_key, client_id,
                sync_enabled, sync_endpoint, auto_sync_interval, user_email,
                pending_registration_email, pending_device_name, user_id,
                server_key_seen, server_key_stale, pull_cursor
            ) VALUES (1, ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)",
            params![
                metadata.last_sync_at.map(|dt| dt.to_rfc3339()),
                metadata.last_push_at.map(|dt| dt.to_rfc3339()),
                metadata.last_pull_at.map(|dt| dt.to_rfc3339()),
                &metadata.api_key,
                &metadata.client_id,
                metadata.sync_enabled as i32,
                &metadata.sync_endpoint,
                metadata.auto_sync_interval,
                &metadata.user_email,
                &metadata.pending_registration_email,
                &metadata.pending_device_name,
                &metadata.user_id,
                &metadata.server_key_seen,
                metadata.server_key_stale as i32,
                &metadata.pull_cursor,
            ],
        )?;

        Ok(())
    }

    /// The account that this device is connected to now.
    pub fn connection(&self) -> Result<AccountConnection> {
        let (endpoint, api_key) = self.conn
            .query_row("SELECT sync_endpoint, api_key FROM sync_metadata WHERE id = 1", [], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })
            .optional()?
            .unwrap_or_default();
        Ok(AccountConnection { endpoint, api_key, joining: SealedSyncRepository::new(self.conn).joining()? })
    }

    /// Connect to another server or account. What belonged to the last one goes with it, a
    /// sealed account's sync key above all.
    pub fn switch_account(&self, metadata: &SyncMetadata) -> Result<()> {
        atomically(self.conn, || {
            SealedSyncRepository::new(self.conn).leave()?;
            self.update_metadata(metadata)
        })
    }

    /// Update specific sync metadata fields
    #[allow(dead_code)] // Only tests call this
    pub fn update_last_sync(&self, timestamp: DateTime<Utc>) -> Result<()> {
        self.conn.execute(
            "UPDATE sync_metadata SET last_sync_at = ?1 WHERE id = 1",
            params![timestamp.to_rfc3339()],
        )?;
        Ok(())
    }

    /// Record a finished sync. Only what a sync owns goes here. Settings and the server
    /// key's state can change while a sync runs, and this mustn't put them back.
    pub fn record_finished_sync(&self, metadata: &SyncMetadata) -> Result<()> {
        self.conn.execute(
            "UPDATE sync_metadata SET last_sync_at = ?1, last_push_at = ?2, last_pull_at = ?3, pull_cursor = ?4
             WHERE id = 1",
            params![
                metadata.last_sync_at.map(|dt| dt.to_rfc3339()),
                metadata.last_push_at.map(|dt| dt.to_rfc3339()),
                metadata.last_pull_at.map(|dt| dt.to_rfc3339()),
                &metadata.pull_cursor,
            ],
        )?;
        Ok(())
    }

    /// Record that a sealed account was pulled to its end. Its place is with the account, and
    /// version 1's stays what it is.
    pub fn record_sealed_pull(&self, now: DateTime<Utc>) -> Result<()> {
        self.conn.execute("UPDATE sync_metadata SET last_sync_at = ?1 WHERE id = 1", params![now.to_rfc3339()])?;
        Ok(())
    }

    /// Save how far the pull has got. A page and this go in one transaction, so a crash
    /// can only repeat a page, never lose one.
    pub fn set_pull_cursor(&self, cursor: Option<&str>) -> Result<()> {
        self.conn.execute(
            "UPDATE sync_metadata SET pull_cursor = ?1 WHERE id = 1",
            params![cursor],
        )?;
        Ok(())
    }

    /// Clear all sync metadata (for re-registration), and leave a sealed account. A conflict
    /// goes with it, and can be all that says its note is unsent, so that gets marked. Nobody has chosen,
    /// so the note doesn't pass for one that was built on the other side.
    /// `key`: the vault's, as such a side can have to go into the history
    pub fn clear_all(&self, key: &[u8; 32]) -> Result<()> {
        atomically(self.conn, || {
            let sealed = SealedSyncRepository::new(self.conn);
            sealed.part_open_conflicts(key)?;
            sealed.leave()?;
            self.conn.execute(
                "UPDATE notes SET needs_sync = 1
                 WHERE id IN (SELECT note_id FROM note_sync_metadata WHERE last_sync_status = 'conflict')",
                [],
            )?;
            self.conn.execute("DELETE FROM sync_metadata WHERE id = 1", [])?;
            self.conn.execute("DELETE FROM note_sync_metadata", [])?;
            Ok(())
        })
    }

    /// Get per-note sync metadata with conflict data
    pub fn get_note_sync(&self, note_id: &str) -> Result<Option<NoteSyncMetadata>> {
        let result = self.conn
            .query_row(
                "SELECT note_id, synced_at, sync_hash, server_version, last_sync_status, error_message, conflict_data
                 FROM note_sync_metadata WHERE note_id = ?1",
                params![note_id],
                |row| {
                    let conflict_json: Option<String> = row.get(6)?;
                    let conflict_data = conflict_json
                        .and_then(|json| serde_json::from_str(&json).ok());

                    Ok(NoteSyncMetadata {
                        note_id: row.get(0)?,
                        synced_at: stored_time(row, 1)?,
                        sync_hash: row.get(2)?,
                        server_version: row.get(3)?,
                        last_sync_status: parse_sync_status(&row.get::<_, String>(4)?),
                        error_message: row.get(5)?,
                        conflict_data,
                    })
                },
            )
            .optional()?;

        Ok(result)
    }

    /// Store conflict data for a note
    pub fn set_conflict(&self, note_id: &str, conflict_data: &ConflictData) -> Result<()> {
        let conflict_json = serde_json::to_string(conflict_data)?;
        SealedSyncRepository::new(self.conn).free_files_of_conflict(note_id)?;

        // First check if record exists
        let exists: bool = self.conn.query_row(
            "SELECT 1 FROM note_sync_metadata WHERE note_id = ?1",
            params![note_id],
            |_| Ok(true),
        ).unwrap_or(false);

        if exists {
            // Update existing record
            self.conn.execute(
                "UPDATE note_sync_metadata SET last_sync_status = 'conflict', conflict_data = ?1 WHERE note_id = ?2",
                params![conflict_json, note_id],
            )?;
        } else {
            // Insert new record
            self.conn.execute(
                "INSERT INTO note_sync_metadata (note_id, synced_at, sync_hash, server_version, last_sync_status, conflict_data)
                 VALUES (?1, ?2, '', 0, 'conflict', ?3)",
                params![note_id, Utc::now().to_rfc3339(), conflict_json],
            )?;
        }

        Ok(())
    }

    /// Clear conflict status for a note
    pub fn clear_conflict(&self, note_id: &str) -> Result<()> {
        SealedSyncRepository::new(self.conn).free_files_of_conflict(note_id)?;
        self.conn.execute(
            "UPDATE note_sync_metadata SET last_sync_status = 'pending', conflict_data = NULL WHERE note_id = ?1",
            params![note_id],
        )?;
        Ok(())
    }

    /// The notes that wait in a conflict, with its other side where that can be read. Nothing else of
    /// what is stored beside it has to be readable.
    pub fn open_conflicts(&self) -> Result<HashMap<String, Option<ConflictData>>> {
        let mut stmt = self.conn.prepare("SELECT note_id, conflict_data FROM note_sync_metadata WHERE last_sync_status = 'conflict'")?;
        let conflicts = stmt.query_map([], |row| {
            let conflict = row.get::<_, Option<String>>(1)?.and_then(|json| serde_json::from_str(&json).ok());
            Ok((row.get(0)?, conflict))
        })?;
        Ok(conflicts.collect::<rusqlite::Result<_>>()?)
    }

    /// Get all notes with conflict status
    pub fn get_conflict_note_ids(&self) -> Result<Vec<String>> {
        let mut stmt = self.conn.prepare(
            "SELECT note_id FROM note_sync_metadata WHERE last_sync_status = 'conflict'"
        )?;

        let note_ids = stmt
            .query_map([], |row| row.get(0))?
            .collect::<Result<Vec<String>, _>>()?;

        Ok(note_ids)
    }
}

/// Parse sync status string
fn parse_sync_status(s: &str) -> SyncStatus {
    match s.to_lowercase().as_str() {
        "synced" => SyncStatus::Synced,
        "pending" => SyncStatus::Pending,
        "conflict" => SyncStatus::Conflict,
        "error" => SyncStatus::Error,
        _ => SyncStatus::Pending,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Database;
    use crate::models::Note;
    use crate::repository::NoteRepository;

    /// As the release before sealed sync stored one.
    const TODAYS_CONFLICT: &str = r#"{"noteId":"n","serverContent":"c","serverTags":["t"],"serverModifiedAt":"2026-01-01T00:00:00Z","serverVersion":2,"serverAttachments":[],"serverPinned":false,"serverArchived":false,"serverArchivedAt":null,"serverLocked":false,"serverLockedAt":null,"serverSyntaxLanguage":"markdown","serverWordWrap":true,"serverShowPreview":null,"serverColor":null,"detectedAt":"2026-01-01T00:00:00Z","serverContentHash":"h","serverParentHash":"g","serverHashChain":["h","g"]}"#;

    fn conflicted_note(db: &Database) -> String {
        let note = Note::new("Local".to_string());
        NoteRepository::new(db.connection()).create(&note, &crate::crypto::CryptoService::new().generate_master_key()).unwrap();
        note.id
    }

    #[test]
    fn a_conflict_stored_by_the_last_release_is_read_and_written_as_it_was() {
        let conflict: ConflictData = serde_json::from_str(TODAYS_CONFLICT).unwrap();

        assert_eq!(conflict.server_extra, None);
        assert_eq!(serde_json::to_string(&conflict).unwrap(), TODAYS_CONFLICT);
    }

    #[test]
    fn a_conflict_keeps_the_rest_of_the_servers_side() {
        let db = Database::in_memory(&uuid::Uuid::new_v4().to_string()).unwrap();
        let repo = SyncRepository::new(db.connection());
        let id = conflicted_note(&db);
        let at: DateTime<Utc> = "2026-01-02T00:00:00Z".parse().unwrap();
        let conflict = ConflictData {
            server_created_at: Some(at),
            server_in_bin: Some(true),
            server_binned_at: Some(at),
            server_extra: Some("ciphertext".to_string()),
            server_key_id: None,
            server_generation: None,
            ..serde_json::from_str(TODAYS_CONFLICT).unwrap()
        };

        repo.set_conflict(&id, &conflict).unwrap();

        let read = repo.get_note_sync(&id).unwrap().unwrap().conflict_data.unwrap();
        assert_eq!(serde_json::to_value(&read).unwrap(), serde_json::to_value(&conflict).unwrap());
        assert_eq!(read.server_hash_chain, Some(vec!["h".to_string(), "g".to_string()]));
        assert_eq!((read.server_in_bin, read.server_binned_at, read.server_extra), (Some(true), Some(at), Some("ciphertext".to_string())));
    }

    /// A first sync sends notes with nothing marked as unsent, so a conflict can be all that
    /// says one is. The conflict goes when the user disconnects.
    #[test]
    fn disconnecting_leaves_a_note_in_conflict_marked_as_unsent() {
        let db = Database::in_memory(&uuid::Uuid::new_v4().to_string()).unwrap();
        let (sync, notes) = (SyncRepository::new(db.connection()), NoteRepository::new(db.connection()));
        let key = crate::crypto::CryptoService::new().generate_master_key();
        let ids: Vec<String> = ["In conflict", "Settled"].iter().map(|text| {
            let mut note = Note::new(text.to_string());
            note.needs_sync = false;
            note.synced_at = Some(Utc::now());
            notes.create(&note, &key).unwrap();
            note.id
        }).collect();
        sync.set_conflict(&ids[0], &serde_json::from_str(TODAYS_CONFLICT).unwrap()).unwrap();
        // This side wasn't built on the other, so its place stays as it is
        let place = || notes.stored_standing(&ids[0]).unwrap().map(|(standing, ..)| (standing.content_hash, standing.hash_chain));
        let before = place();

        sync.clear_all(&key).unwrap();

        assert_eq!(place(), before);

        assert!(sync.get_conflict_note_ids().unwrap().is_empty());
        let pending: Vec<String> = notes.get_pending(&key).unwrap().notes.into_iter().map(|note| note.id).collect();
        assert_eq!(pending, ids[..1]);
    }
}
