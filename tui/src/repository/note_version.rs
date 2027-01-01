use std::collections::HashMap;

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use rusqlite::{params, Connection, OptionalExtension};
use tracing::{debug, warn};

use super::change::{has_same_contents, has_same_files, Standing};
use super::sealed::{decrypt_extra, encrypt_extra};
use super::NoteRepository;
use crate::crypto::{CryptoService, EncryptedData};
use crate::models::{Attachment, Note, SyntaxLanguage, UnknownFields};

/// Note version snapshot for version history
#[derive(Debug, Clone)]
pub struct NoteVersion {
    pub version_key: String,      // `${note_id}:${version}`, or see `is_named_by_number`
    pub note_id: String,
    pub version: i32,
    pub created_at: DateTime<Utc>,
    pub synced_at: DateTime<Utc>,
    pub content: String,           // Decrypted content
    pub tags: Vec<String>,         // Decrypted tags
    pub attachments: Vec<Attachment>,
    pub syntax_language: Option<SyntaxLanguage>,
    pub word_wrap: Option<bool>,
    pub show_preview: Option<bool>, // Whether to show preview in version history
    pub color: Option<String>,  // Semantic color name
    pub reason: VersionReason,
    // Hash chain fields for git-like conflict detection
    pub content_hash: Option<String>,
    pub parent_hash: Option<String>,
    pub extra: UnknownFields,
}

impl NoteVersion {
    /// Whether its key is made from its number, as every version's was before sealed sync.
    ///
    /// Two other kinds of key exist. A version from a sealed account can have a UUID, and so
    /// has one out of a backup whose own key was taken. One whose number was taken when this
    /// device made it has `<note id>:local:<uuid>`, which `is_device_only` tells, and is in the
    /// history and nothing else: it's never sent, by sealed sync either, nor put in a backup.
    pub fn is_named_by_number(&self) -> bool {
        self.version_key == Self::key_for(&self.note_id, self.version)
    }

    /// Whether only this device may have it, as `is_named_by_number` explains
    pub fn is_device_only(&self) -> bool {
        self.version_key.strip_prefix(&self.note_id).is_some_and(|rest| rest.starts_with(":local:"))
    }

    /// Whether it holds the state a note is in, whose token is given: all that a version keeps.
    /// `type_name` is the version's type as its row has it, as `syntax_language` can't say which
    /// name another client gave it.
    fn holds(&self, type_name: Option<&str>, note: &Note, token: Option<&str>) -> bool {
        if token.is_some() && self.content_hash.as_deref() == token {
            return true;
        }
        type_name == Some(note.syntax_name().as_str())
            && self.content == note.content
            && self.tags == note.tags
            && has_same_files(&self.attachments, &note.attachments)
            && self.word_wrap == Some(note.word_wrap)
            && self.color == note.color
            && self.extra.of_present(&self.attachments) == note.extra.of_present(&note.attachments)
    }

    /// The type a row gets. It has one for every version, so one that came with none, or with
    /// one this client doesn't know, reads back as plain.
    fn stored_type(&self) -> SyntaxLanguage {
        self.syntax_language.unwrap_or(SyntaxLanguage::Plain)
    }

    /// The same for the word wrap
    fn stored_word_wrap(&self) -> bool {
        self.word_wrap.unwrap_or(true)
    }

    /// Whether two versions keep the same state of a note, whatever they are called and when they
    /// were made
    pub fn says_the_same(&self, other: &Self) -> bool {
        self.content == other.content
            && self.tags == other.tags
            && has_same_files(&self.attachments, &other.attachments)
            && self.stored_type() == other.stored_type()
            && self.stored_word_wrap() == other.stored_word_wrap()
            && self.color == other.color
            && self.extra.of_present(&self.attachments) == other.extra.of_present(&other.attachments)
    }

    /// Give it an id that no other version has, as its own is taken. As iOS does, it's one that
    /// a backup and sealed sync take along: this can be the only copy of its text.
    pub fn rename(&mut self) {
        self.version_key = uuid::Uuid::new_v4().to_string();
    }

    fn key_for(note_id: &str, number: i32) -> String {
        format!("{note_id}:{number}")
    }

    /// As iOS makes them
    pub(super) fn device_only_key(note_id: &str) -> String {
        format!("{note_id}:local:{}", uuid::Uuid::new_v4())
    }
}

/// Reason why a version was created
#[derive(Debug, Clone, Copy)]
pub enum VersionReason {
    Sync,
    ManualSync,
}

impl std::fmt::Display for VersionReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Sync => write!(f, "sync"),
            Self::ManualSync => write!(f, "manual-sync"),
        }
    }
}

impl std::str::FromStr for VersionReason {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "sync" => Ok(Self::Sync),
            "manual-sync" => Ok(Self::ManualSync),
            _ => Err(format!("Unknown version reason: {}", s)),
        }
    }
}

/// The columns every version query reads, in the order `StoredVersion::read` expects.
const VERSION_COLUMNS: &str = "version_key, note_id, version, created_at, synced_at, content, tags,
    attachments, syntax_language, word_wrap, show_preview, color, reason, content_hash, parent_hash, extra";

/// A note_versions row as stored, before any decryption.
#[derive(Clone)]
pub struct StoredVersion {
    pub version_key: String,
    pub note_id: String,
    pub version: i32,
    pub created_at: String,
    pub synced_at: String,
    pub content: String,
    pub tags: String,
    pub attachments: String,
    pub syntax_language: Option<String>,
    pub word_wrap: Option<bool>,
    pub show_preview: Option<bool>,
    pub color: Option<String>,
    pub reason: String,
    pub content_hash: Option<String>,
    pub parent_hash: Option<String>,
    pub extra: Option<String>,
}

impl StoredVersion {
    fn read(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            version_key: row.get(0)?,
            note_id: row.get(1)?,
            version: row.get(2)?,
            created_at: row.get(3)?,
            synced_at: row.get(4)?,
            content: row.get(5)?,
            tags: row.get(6)?,
            attachments: row.get(7)?,
            syntax_language: row.get(8)?,
            word_wrap: row.get::<_, Option<i32>>(9)?.map(|value| value != 0),
            show_preview: row.get::<_, Option<i32>>(10)?.map(|value| value != 0),
            color: row.get(11)?,
            reason: row.get(12)?,
            content_hash: row.get(13)?,
            parent_hash: row.get(14)?,
            extra: row.get(15)?,
        })
    }

    fn decrypt(self, crypto: &CryptoService, key: &[u8; 32]) -> Result<NoteVersion> {
        let encrypted_content: EncryptedData = serde_json::from_str(&self.content)?;
        let encrypted_tags: EncryptedData = serde_json::from_str(&self.tags)?;

        Ok(NoteVersion {
            content: crypto.decrypt_text(&encrypted_content, key)?,
            tags: crypto.decrypt_json(&encrypted_tags, key)?,
            attachments: serde_json::from_str(&self.attachments)?,
            created_at: self.created_at.parse()?,
            synced_at: self.synced_at.parse()?,
            version_key: self.version_key,
            note_id: self.note_id,
            version: self.version,
            syntax_language: self.syntax_language.and_then(|name| name.parse().ok()),
            word_wrap: self.word_wrap,
            show_preview: self.show_preview,
            color: self.color,
            reason: self.reason.parse().unwrap_or(VersionReason::Sync),
            content_hash: self.content_hash,
            parent_hash: self.parent_hash,
            extra: decrypt_extra(crypto, self.extra.as_deref(), key),
        })
    }
}

/// Repository for note version operations
pub struct NoteVersionRepository<'a> {
    pub(super) conn: &'a Connection,
    crypto: CryptoService,
}

impl<'a> NoteVersionRepository<'a> {
    /// Create a new note version repository
    pub fn new(conn: &'a Connection) -> Self {
        Self {
            conn,
            crypto: CryptoService::new(),
        }
    }

    /// Create a new version snapshot of a note
    /// Includes deduplication - skips if content unchanged from latest version
    ///
    /// The number is always the note's own. If another state has the key that makes, as other
    /// clients choose numbers too, the snapshot stays on this device: under any other number
    /// it would take that one from the version another device makes with it later.
    ///
    /// Once the device has joined a sealed account, a version has a random id and the token of
    /// the state it holds, and that state goes into the history once, whichever version has it.
    /// A snapshot that stays on this device doesn't count: no other device or backup gets it.
    pub fn create_version(
        &self,
        note: &Note,
        synced_at: DateTime<Utc>,
        reason: VersionReason,
        key: &[u8; 32],
    ) -> Result<Option<String>> {
        let versions = self.get_versions_for_note(&note.id, key)?;
        let note_repo = NoteRepository::new(self.conn);
        if note_repo.is_joined()? {
            let standing = note_repo.standing(&note.id, key)?;
            if self.is_among(&versions, note, standing.content_hash.as_deref())? {
                debug!("Skipping duplicate version for note {}", note.id);
                return Ok(None);
            }
            let version_key = uuid::Uuid::new_v4().to_string();
            self.insert_snapshot(&version_key, note, &standing, synced_at, reason, key)?;
            return Ok(Some(version_key));
        }

        let latest = versions.first();
        let own_key = NoteVersion::key_for(&note.id, note.version);
        let is_taken = self.is_number_taken(note)?;

        // Deduplication check
        let is_kept = if is_taken {
            versions.iter()
                .filter(|version| version.version == note.version || version.version_key == own_key)
                .chain(latest)
                .any(|version| version.content == note.content && version.tags == note.tags)
        } else {
            // One that only this device has is never sent, so the text needs one that is
            versions.iter()
                .find(|version| !version.is_device_only())
                .is_some_and(|latest| latest.content == note.content)
        };
        if is_kept {
            debug!("Skipping duplicate version for note {}", note.id);
            return Ok(None);
        }

        let version_key = if is_taken { NoteVersion::device_only_key(&note.id) } else { own_key };
        let unjoined = Note { extra: UnknownFields::default(), ..note.clone() };
        self.insert_snapshot(&version_key, &unjoined, &Standing::default(), synced_at, reason, key)?;
        Ok(Some(version_key))
    }

    /// Before joining: put a note that a backup's copy replaces into its history, unless that copy
    /// or a version there keeps the same. `NoteRepository::restore_joined` does it once joined.
    ///
    /// The version stays on this device. Under the note's number, it could keep out one that the
    /// backup has.
    pub fn keep_replaced_by_backup(&self, note: &Note, by: &Note, now: DateTime<Utc>, key: &[u8; 32]) -> Result<()> {
        self.keep_replaced(&NoteVersion::device_only_key(&note.id), note, by, now, VersionReason::Sync, key)
    }

    /// The same for what a file replaces. As for an edit, the version has the note's number and is
    /// sent, unless another has that number.
    pub(super) fn keep_replaced_by_file(&self, note: &Note, by: &Note, now: DateTime<Utc>, key: &[u8; 32]) -> Result<()> {
        let version_key = match self.is_number_taken(note)? {
            true => NoteVersion::device_only_key(&note.id),
            false => NoteVersion::key_for(&note.id, note.version),
        };
        self.keep_replaced(&version_key, note, by, now, VersionReason::ManualSync, key)
    }

    /// Before joining: the same for the server's side of a conflict that `mine` is about to replace.
    /// As its number is the server's, the version is sent unless another has that number here, and
    /// one that only this device has is no reason not to send it.
    pub fn keep_servers_side(&self, theirs: &Note, mine: &Note, now: DateTime<Utc>, key: &[u8; 32]) -> Result<()> {
        // Today's sync brings nothing that this client doesn't know
        let mine = Note { extra: UnknownFields::default(), ..mine.clone() };
        if self.is_number_taken(theirs)? {
            return self.keep_replaced(&NoteVersion::device_only_key(&theirs.id), theirs, &mine, now, VersionReason::Sync, key);
        }
        if has_same_contents(theirs, &mine) || self.has_state(theirs, None, key)? {
            return Ok(());
        }
        self.insert_snapshot(&NoteVersion::key_for(&theirs.id, theirs.version), theirs, &Standing::default(), now, VersionReason::Sync, key)
    }

    fn keep_replaced(
        &self,
        version_key: &str,
        note: &Note,
        by: &Note,
        now: DateTime<Utc>,
        reason: VersionReason,
        key: &[u8; 32],
    ) -> Result<()> {
        if has_same_contents(note, by) || self.is_in_history(note, key)? {
            return Ok(());
        }
        self.insert_snapshot(version_key, note, &Standing::default(), now, reason, key)
    }

    /// Whether any version at all of a note keeps this state of it
    fn is_in_history(&self, note: &Note, key: &[u8; 32]) -> Result<bool> {
        let type_names = self.type_names(&note.id)?;
        Ok(self.get_versions_for_note(&note.id, key)?.iter().any(|version| {
            let type_name = type_names.get(&version.version_key).and_then(|name| name.as_deref());
            version.holds(type_name, note, None)
        }))
    }

    /// A backup's version is stored now, so one that `keep_replaced_by_backup` made of the same
    /// state would be there twice.
    pub fn drop_replaced_like(&self, version: &NoteVersion, key: &[u8; 32]) -> Result<()> {
        let is_kept_here: bool = self.conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM note_versions WHERE note_id = ?1 AND version_key LIKE ?1 || ':local:%')",
            params![version.note_id],
            |row| row.get(0),
        )?;
        if !is_kept_here {
            return Ok(());
        }
        for kept in self.get_versions_for_note(&version.note_id, key)? {
            if kept.is_device_only() && kept.says_the_same(version) {
                self.conn.execute("DELETE FROM note_versions WHERE version_key = ?1", params![kept.version_key])?;
            }
        }
        Ok(())
    }

    /// Whether one of a note's versions holds this state of it, whose token is given. One that
    /// stays on this device doesn't count.
    fn is_among(&self, versions: &[NoteVersion], note: &Note, token: Option<&str>) -> Result<bool> {
        let type_names = self.type_names(&note.id)?;
        Ok(versions.iter().filter(|version| !version.is_device_only()).any(|version| {
            let type_name = type_names.get(&version.version_key).and_then(|name| name.as_deref());
            version.holds(type_name, note, token)
        }))
    }

    pub(super) fn has_state(&self, note: &Note, token: Option<&str>, key: &[u8; 32]) -> Result<bool> {
        self.is_among(&self.get_versions_for_note(&note.id, key)?, note, token)
    }

    pub(super) fn insert_snapshot(
        &self,
        version_key: &str,
        note: &Note,
        standing: &Standing,
        synced_at: DateTime<Utc>,
        reason: VersionReason,
        key: &[u8; 32],
    ) -> Result<()> {
        // Encrypt content and tags
        let encrypted_content = self.crypto.encrypt_text(&note.content, key)?;
        let encrypted_tags = self.crypto.encrypt_json(&note.tags, key)?;

        // Serialize attachments
        let attachments_json = serde_json::to_string(&note.attachments)
            .context("Failed to serialize attachments")?;

        self.conn.execute(
            "INSERT INTO note_versions (
                version_key, note_id, version, created_at, synced_at, content, tags,
                attachments, syntax_language, word_wrap, show_preview, color, reason, content_hash, parent_hash, extra
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)",
            params![
                version_key,
                &note.id,
                note.version,
                Utc::now().to_rfc3339(),
                synced_at.to_rfc3339(),
                serde_json::to_string(&encrypted_content)?,
                serde_json::to_string(&encrypted_tags)?,
                attachments_json,
                note.syntax_name(),
                note.word_wrap as i32,
                1i32, // show_preview defaults to true
                note.color.as_ref(),
                reason.to_string(),
                &standing.content_hash,
                &standing.parent_hash,
                encrypt_extra(&self.crypto, &note.extra, &note.attachments, key)?,
            ],
        )?;

        debug!("Created version {} for note {}", note.version, note.id);
        Ok(())
    }

    /// The type of each of a note's versions, by key, as its row has it.
    fn type_names(&self, note_id: &str) -> Result<HashMap<String, Option<String>>> {
        let mut statement = self.conn.prepare("SELECT version_key, syntax_language FROM note_versions WHERE note_id = ?1")?;
        let names = statement.query_map(params![note_id], |row| Ok((row.get(0)?, row.get(1)?)))?;
        Ok(names.collect::<rusqlite::Result<_>>()?)
    }

    /// Whether a version has the key that the note's number makes.
    pub fn is_number_taken(&self, note: &Note) -> Result<bool> {
        Ok(self.get_version_by_key(&NoteVersion::key_for(&note.id, note.version))?.is_some())
    }

    /// Get all versions for a note, sorted by version number (newest first). Two devices can
    /// give one number, so then it's by date, and by key, to be the same order every time.
    pub fn get_versions_for_note(&self, note_id: &str, key: &[u8; 32]) -> Result<Vec<NoteVersion>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {VERSION_COLUMNS} FROM note_versions
             WHERE note_id = ?1
             ORDER BY version DESC, created_at DESC, version_key DESC"
        ))?;

        let mut result = Vec::new();
        let mut fail_count = 0usize;
        for row in stmt.query_map(params![note_id], StoredVersion::read)? {
            let stored = match row {
                Ok(stored) => stored,
                Err(e) => {
                    warn!("[NoteVersionRepository] Skipping version row with read error: {e}");
                    fail_count += 1;
                    continue;
                }
            };

            let version_key = stored.version_key.clone();
            match stored.decrypt(&self.crypto, key) {
                Ok(version) => result.push(version),
                Err(e) => {
                    warn!("[NoteVersionRepository] Skipping undecryptable version {version_key}: {e}");
                    fail_count += 1;
                }
            }
        }
        if fail_count > 0 {
            warn!("[NoteVersionRepository] {fail_count} versions failed to decrypt for note {note_id}");
        }

        Ok(result)
    }

    /// A note's versions the server hasn't been sent yet.
    pub fn get_unpushed_versions(&self, note_id: &str, key: &[u8; 32]) -> Result<Vec<NoteVersion>> {
        let mut stmt = self.conn.prepare(
            "SELECT version_key FROM note_versions WHERE note_id = ?1 AND pushed = 0"
        )?;
        let unpushed: std::collections::HashSet<String> = stmt
            .query_map(params![note_id], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;

        if unpushed.is_empty() {
            return Ok(Vec::new());
        }

        Ok(self.get_versions_for_note(note_id, key)?
            .into_iter()
            .filter(|version| unpushed.contains(&version.version_key))
            .collect())
    }

    /// Note that the server has these versions.
    pub fn mark_pushed(&self, version_keys: &[String]) -> Result<()> {
        for version_key in version_keys {
            self.conn.execute(
                "UPDATE note_versions SET pushed = 1 WHERE version_key = ?1",
                params![version_key],
            )?;
        }
        Ok(())
    }

    /// Forget what the server has, after a restore has replaced what's here.
    pub fn mark_all_unpushed(&self) -> Result<()> {
        self.conn.execute("UPDATE note_versions SET pushed = 0", [])?;
        Ok(())
    }

    /// Get the version of a note that this client made with this number
    #[allow(dead_code)] // Only tests call this
    pub fn get_version(&self, note_id: &str, version: i32, key: &[u8; 32]) -> Result<Option<NoteVersion>> {
        self.get_version_with_key(&format!("{}:{}", note_id, version), key)
    }

    /// Get a specific version by its key
    pub fn get_version_with_key(&self, version_key: &str, key: &[u8; 32]) -> Result<Option<NoteVersion>> {
        self.conn
            .query_row(
                &format!("SELECT {VERSION_COLUMNS} FROM note_versions WHERE version_key = ?1"),
                params![version_key],
                StoredVersion::read,
            )
            .optional()?
            .map(|stored| stored.decrypt(&self.crypto, key))
            .transpose()
    }

    /// A version's row as it is, for sealing: `NoteVersion` has no place for a language or a
    /// reason that this client doesn't know.
    pub fn stored(&self, version_key: &str) -> Result<Option<StoredVersion>> {
        let sql = format!("SELECT {VERSION_COLUMNS} FROM note_versions WHERE version_key = ?1");
        Ok(self.conn.query_row(&sql, params![version_key], StoredVersion::read).optional()?)
    }

    /// Get the latest version for a note
    #[allow(dead_code)] // Only tests call this
    pub fn get_latest_version(&self, note_id: &str, key: &[u8; 32]) -> Result<Option<NoteVersion>> {
        let versions = self.get_versions_for_note(note_id, key)?;
        Ok(versions.into_iter().next())
    }

    /// Delete all versions for a note (cascade delete when note is permanently deleted)
    #[allow(dead_code)] // Only tests call this
    pub fn delete_versions_for_note(&self, note_id: &str) -> Result<usize> {
        let deleted = self.conn.execute(
            "DELETE FROM note_versions WHERE note_id = ?1",
            params![note_id],
        )?;

        debug!("Deleted {} versions for note {}", deleted, note_id);
        Ok(deleted)
    }

    /// Count total versions for a note
    #[allow(dead_code)] // Only tests call this
    pub fn count_versions_for_note(&self, note_id: &str) -> Result<i32> {
        let count: i32 = self.conn.query_row(
            "SELECT COUNT(*) FROM note_versions WHERE note_id = ?1",
            params![note_id],
            |row| row.get(0),
        )?;

        Ok(count)
    }

    /// Check if a version exists by version_key
    pub fn get_version_by_key(&self, version_key: &str) -> Result<Option<String>> {
        let result = self.conn.query_row(
            "SELECT version_key FROM note_versions WHERE version_key = ?1",
            params![version_key],
            |row| row.get::<_, String>(0),
        );

        match result {
            Ok(key) => Ok(Some(key)),
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    /// Insert a version from sync server (already decrypted)
    /// Used during pull to store versions received from server
    pub fn insert_version_from_sync(
        &self,
        version: &NoteVersion,
        key: &[u8; 32],
    ) -> Result<()> {
        // Encrypt content and tags for storage
        let encrypted_content = self.crypto.encrypt_text(&version.content, key)?;
        let encrypted_tags = self.crypto.encrypt_json(&version.tags, key)?;

        // Serialize attachments
        let attachments_json = serde_json::to_string(&version.attachments)
            .context("Failed to serialize attachments")?;

        // Convert fields for database
        let syntax_language_str = version.stored_type().to_string();

        let word_wrap_int = version.stored_word_wrap() as i32;

        let show_preview_int = version.show_preview.map(|v| v as i32);

        self.conn.execute(
            "INSERT INTO note_versions (
                version_key, note_id, version, created_at, synced_at, content, tags,
                attachments, syntax_language, word_wrap, show_preview, color, reason, pushed,
                content_hash, parent_hash, extra
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, 1, ?14, ?15, ?16)
            ON CONFLICT(version_key) DO NOTHING",
            params![
                &version.version_key,
                &version.note_id,
                version.version,
                version.created_at.to_rfc3339(),
                version.synced_at.to_rfc3339(),
                serde_json::to_string(&encrypted_content)?,
                serde_json::to_string(&encrypted_tags)?,
                attachments_json,
                syntax_language_str,
                word_wrap_int,
                show_preview_int,
                version.color.as_ref(),
                version.reason.to_string(),
                &version.content_hash,
                &version.parent_hash,
                encrypt_extra(&self.crypto, &version.extra, &version.attachments, key)?,
            ],
        )?;

        debug!("Inserted version from sync: {}", version.version_key);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Database;
    use crate::models::Note;
    use crate::repository::NoteRepository;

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

    fn setup_test_db() -> (Database, [u8; 32]) {
        let password = test_password();
        let db = Database::in_memory(&password).unwrap();
        let crypto = CryptoService::new();
        let salt = crypto.generate_salt();
        let key = crypto.derive_key(&password, &salt, 100_000).unwrap();
        (db, key)
    }

    #[test]
    fn test_create_version_basic() {
        let (db, key) = setup_test_db();
        let note_repo = NoteRepository::new(db.connection());
        let version_repo = NoteVersionRepository::new(db.connection());

        // Create a note first
        let note = Note::new("Test content".to_string());
        note_repo.create(&note, &key).unwrap();

        // Create a version
        let result = version_repo.create_version(&note, Utc::now(), VersionReason::Sync, &key);
        assert!(result.is_ok());

        let version_key = result.unwrap();
        assert!(version_key.is_some());
        assert!(version_key.unwrap().starts_with(&note.id));
    }

    #[test]
    fn test_create_version_deduplication() {
        let (db, key) = setup_test_db();
        let note_repo = NoteRepository::new(db.connection());
        let version_repo = NoteVersionRepository::new(db.connection());

        let note = Note::new("Test content".to_string());
        note_repo.create(&note, &key).unwrap();

        // Create first version
        let first = version_repo.create_version(&note, Utc::now(), VersionReason::Sync, &key).unwrap();
        assert!(first.is_some());

        // Try to create duplicate version (same content)
        let duplicate = version_repo.create_version(&note, Utc::now(), VersionReason::Sync, &key).unwrap();
        // Should be None due to deduplication
        assert!(duplicate.is_none());
    }

    /// Nothing sends a version that stays on this device, so its text still needs one that goes.
    #[test]
    fn a_text_kept_on_this_device_alone_still_gets_its_numbered_version() {
        let (db, key) = setup_test_db();
        let repo = NoteVersionRepository::new(db.connection());
        let mut note = Note { version: 2, ..Note::new("Mine".to_string()) };
        NoteRepository::new(db.connection()).create(&note, &key).unwrap();
        repo.insert_version_from_sync(&pulled_version(&note, &format!("{}:2", note.id), 2, "2026-01-01T00:00:00Z", "Theirs"), &key).unwrap();
        let snapshot = |note: &Note| repo.create_version(note, Utc::now(), VersionReason::Sync, &key).unwrap();
        assert!(snapshot(&note).unwrap().contains(":local:"));

        note.version = 3;

        assert_eq!(snapshot(&note), Some(format!("{}:3", note.id)));
        note.version = 4;
        assert_eq!(snapshot(&note), None);
    }

    /// The web app can choose a number that this device then reaches by itself, and gives one
    /// number to several states while a note is being written.
    #[test]
    fn a_snapshot_whose_key_is_taken_stays_on_this_device_under_its_own_number() {
        let (db, key) = setup_test_db();
        let repo = NoteVersionRepository::new(db.connection());
        let mut note = Note { version: 2, ..Note::new("Mine".to_string()) };
        NoteRepository::new(db.connection()).create(&note, &key).unwrap();
        let own_key = format!("{}:2", note.id);
        for (version_key, number, text) in [(own_key.clone(), 2, "Theirs"), (format!("{}:7", note.id), 7, "Later")] {
            repo.insert_version_from_sync(&pulled_version(&note, &version_key, number, "2026-01-01T00:00:00Z", text), &key).unwrap();
        }
        let snapshot = |note: &Note| repo.create_version(note, Utc::now(), VersionReason::Sync, &key).unwrap();

        let made = snapshot(&note).unwrap();

        let id = made.strip_prefix(&format!("{}:local:", note.id)).unwrap();
        assert!(uuid::Uuid::parse_str(id).is_ok());
        let stored = repo.get_version_with_key(&made, &key).unwrap().unwrap();
        assert_eq!((stored.version, stored.content.as_str()), (2, "Mine"));
        assert_eq!(repo.get_version_with_key(&own_key, &key).unwrap().unwrap().content, "Theirs");

        // Once is enough, whatever is shown as the latest
        assert_eq!(snapshot(&note), None);
        assert_eq!(repo.count_versions_for_note(&note.id).unwrap(), 3);

        // Another state with that number is kept as well, and other tags make one
        note.tags = vec!["tag".to_string()];
        assert!(snapshot(&note).is_some_and(|version_key| version_key != made));
        assert_eq!(repo.count_versions_for_note(&note.id).unwrap(), 4);
    }

    #[test]
    fn a_snapshot_of_the_state_that_has_its_key_is_not_stored_again() {
        let (db, key) = setup_test_db();
        let repo = NoteVersionRepository::new(db.connection());
        let mut note = Note { version: 2, ..Note::new("The same".to_string()) };
        note.tags = vec!["tag".to_string()];
        note.content_hash = Some("one".to_string());
        NoteRepository::new(db.connection()).create(&note, &key).unwrap();
        let mut same = pulled_version(&note, &format!("{}:2", note.id), 2, "2026-01-01T00:00:00Z", "The same");
        same.tags = note.tags.clone();
        same.content_hash = Some("two".to_string());
        repo.insert_version_from_sync(&same, &key).unwrap();
        repo.insert_version_from_sync(&pulled_version(&note, &format!("{}:7", note.id), 7, "2026-01-01T00:00:00Z", "Later"), &key).unwrap();

        assert_eq!(repo.create_version(&note, Utc::now(), VersionReason::Sync, &key).unwrap(), None);

        // An equal hash doesn't make another text the same
        note.content = "Not the same".to_string();
        note.content_hash = same.content_hash;
        assert!(repo.create_version(&note, Utc::now(), VersionReason::Sync, &key).unwrap().is_some());
    }

    #[test]
    fn test_get_versions_for_note() {
        let (db, key) = setup_test_db();
        let note_repo = NoteRepository::new(db.connection());
        let version_repo = NoteVersionRepository::new(db.connection());

        let mut note = Note::new("Version 1".to_string());
        note_repo.create(&note, &key).unwrap();

        // Create first version
        version_repo.create_version(&note, Utc::now(), VersionReason::Sync, &key).unwrap();

        // Modify and create second version
        note.content = "Version 2".to_string();
        note.version = 2;
        version_repo.create_version(&note, Utc::now(), VersionReason::Sync, &key).unwrap();

        // Get all versions
        let versions = version_repo.get_versions_for_note(&note.id, &key).unwrap();
        assert_eq!(versions.len(), 2);

        // Versions should be sorted newest first
        assert_eq!(versions[0].version, 2);
        assert_eq!(versions[1].version, 1);
    }

    #[test]
    fn test_get_specific_version() {
        let (db, key) = setup_test_db();
        let note_repo = NoteRepository::new(db.connection());
        let version_repo = NoteVersionRepository::new(db.connection());

        let note = Note::new("Test content".to_string());
        note_repo.create(&note, &key).unwrap();
        version_repo.create_version(&note, Utc::now(), VersionReason::Sync, &key).unwrap();

        // Get specific version
        let version = version_repo.get_version(&note.id, note.version, &key).unwrap();
        assert!(version.is_some());

        let v = version.unwrap();
        assert_eq!(v.note_id, note.id);
        assert_eq!(v.content, "Test content");
    }

    #[test]
    fn test_get_nonexistent_version() {
        let (db, key) = setup_test_db();
        let version_repo = NoteVersionRepository::new(db.connection());

        let version = version_repo.get_version("nonexistent", 1, &key).unwrap();
        assert!(version.is_none());
    }

    #[test]
    fn test_get_latest_version() {
        let (db, key) = setup_test_db();
        let note_repo = NoteRepository::new(db.connection());
        let version_repo = NoteVersionRepository::new(db.connection());

        let mut note = Note::new("Version 1".to_string());
        note_repo.create(&note, &key).unwrap();
        version_repo.create_version(&note, Utc::now(), VersionReason::Sync, &key).unwrap();

        note.content = "Version 2".to_string();
        note.version = 2;
        version_repo.create_version(&note, Utc::now(), VersionReason::Sync, &key).unwrap();

        let latest = version_repo.get_latest_version(&note.id, &key).unwrap();
        assert!(latest.is_some());
        assert_eq!(latest.unwrap().version, 2);
    }

    #[test]
    fn test_count_versions() {
        let (db, key) = setup_test_db();
        let note_repo = NoteRepository::new(db.connection());
        let version_repo = NoteVersionRepository::new(db.connection());

        let mut note = Note::new("Version 1".to_string());
        note_repo.create(&note, &key).unwrap();

        assert_eq!(version_repo.count_versions_for_note(&note.id).unwrap(), 0);

        version_repo.create_version(&note, Utc::now(), VersionReason::Sync, &key).unwrap();
        assert_eq!(version_repo.count_versions_for_note(&note.id).unwrap(), 1);

        note.content = "Version 2".to_string();
        note.version = 2;
        version_repo.create_version(&note, Utc::now(), VersionReason::Sync, &key).unwrap();
        assert_eq!(version_repo.count_versions_for_note(&note.id).unwrap(), 2);
    }

    #[test]
    fn test_delete_versions_for_note() {
        let (db, key) = setup_test_db();
        let note_repo = NoteRepository::new(db.connection());
        let version_repo = NoteVersionRepository::new(db.connection());

        let mut note = Note::new("Content".to_string());
        note_repo.create(&note, &key).unwrap();
        version_repo.create_version(&note, Utc::now(), VersionReason::Sync, &key).unwrap();

        note.content = "Modified".to_string();
        note.version = 2;
        version_repo.create_version(&note, Utc::now(), VersionReason::Sync, &key).unwrap();

        assert_eq!(version_repo.count_versions_for_note(&note.id).unwrap(), 2);

        let deleted = version_repo.delete_versions_for_note(&note.id).unwrap();
        assert_eq!(deleted, 2);
        assert_eq!(version_repo.count_versions_for_note(&note.id).unwrap(), 0);
    }

    #[test]
    fn test_version_with_tags() {
        let (db, key) = setup_test_db();
        let note_repo = NoteRepository::new(db.connection());
        let version_repo = NoteVersionRepository::new(db.connection());

        let mut note = Note::new("Test content".to_string());
        note.tags = vec!["tag1".to_string(), "tag2".to_string()];
        note_repo.create(&note, &key).unwrap();
        version_repo.create_version(&note, Utc::now(), VersionReason::Sync, &key).unwrap();

        let version = version_repo.get_version(&note.id, note.version, &key).unwrap().unwrap();
        assert_eq!(version.tags, vec!["tag1".to_string(), "tag2".to_string()]);
    }

    #[test]
    fn test_version_reason_manual_sync() {
        let (db, key) = setup_test_db();
        let note_repo = NoteRepository::new(db.connection());
        let version_repo = NoteVersionRepository::new(db.connection());

        let note = Note::new("Test".to_string());
        note_repo.create(&note, &key).unwrap();
        version_repo.create_version(&note, Utc::now(), VersionReason::ManualSync, &key).unwrap();

        let version = version_repo.get_version(&note.id, note.version, &key).unwrap().unwrap();
        assert!(matches!(version.reason, VersionReason::ManualSync));
    }

    #[test]
    fn test_get_version_by_key() {
        let (db, key) = setup_test_db();
        let note_repo = NoteRepository::new(db.connection());
        let version_repo = NoteVersionRepository::new(db.connection());

        let note = Note::new("Test".to_string());
        note_repo.create(&note, &key).unwrap();
        let version_key = version_repo.create_version(&note, Utc::now(), VersionReason::Sync, &key)
            .unwrap()
            .unwrap();

        // Should find existing version
        let found = version_repo.get_version_by_key(&version_key).unwrap();
        assert!(found.is_some());
        assert_eq!(found.unwrap(), version_key);

        // Should not find nonexistent version
        let not_found = version_repo.get_version_by_key("nonexistent:1").unwrap();
        assert!(not_found.is_none());
    }

    fn pulled_version(note: &Note, key: &str, number: i32, created_at: &str, text: &str) -> NoteVersion {
        NoteVersion {
            version_key: key.to_string(),
            note_id: note.id.clone(),
            version: number,
            created_at: created_at.parse().unwrap(),
            synced_at: created_at.parse().unwrap(),
            content: text.to_string(),
            tags: Vec::new(),
            attachments: Vec::new(),
            syntax_language: None,
            word_wrap: None,
            show_preview: None,
            color: None,
            reason: VersionReason::Sync,
            content_hash: None,
            parent_hash: None,
            extra: Default::default(),
        }
    }

    #[test]
    fn versions_with_one_number_are_all_kept_in_an_order_that_never_changes() {
        let (db, key) = setup_test_db();
        let repo = NoteVersionRepository::new(db.connection());
        let note = Note::new("Text".to_string());
        NoteRepository::new(db.connection()).create(&note, &key).unwrap();
        let numbered = format!("{}:2", note.id);
        let versions = [
            pulled_version(&note, "bbbb", 2, "2026-01-02T00:00:00Z", "same time, b"),
            pulled_version(&note, &numbered, 2, "2026-01-01T00:00:00Z", "earliest"),
            pulled_version(&note, "cccc", 3, "2026-01-01T00:00:00Z", "newest number"),
            pulled_version(&note, "aaaa", 2, "2026-01-02T00:00:00Z", "same time, a"),
        ];

        let mut orders = Vec::new();
        for reversed in [false, true] {
            db.connection().execute("DELETE FROM note_versions", []).unwrap();
            let mut stored: Vec<_> = versions.iter().collect();
            if reversed {
                stored.reverse();
            }
            for version in stored {
                repo.insert_version_from_sync(version, &key).unwrap();
            }
            let texts: Vec<String> = repo.get_versions_for_note(&note.id, &key).unwrap()
                .into_iter().map(|version| version.content).collect();
            orders.push(texts);
        }

        assert_eq!(orders[0], ["newest number", "same time, b", "same time, a", "earliest"]);
        assert_eq!(orders[1], orders[0]);

        // Each can be had by its own key, since the number no longer names one
        assert_eq!(repo.get_version_with_key("aaaa", &key).unwrap().unwrap().content, "same time, a");
        assert_eq!(repo.get_version(&note.id, 2, &key).unwrap().unwrap().content, "earliest");
    }

    #[test]
    fn a_version_keeps_its_hashes_and_unknown_fields_and_one_without_has_none() {
        let (db, key) = setup_test_db();
        let repo = NoteVersionRepository::new(db.connection());
        let note = Note::new("Text".to_string());
        NoteRepository::new(db.connection()).create(&note, &key).unwrap();
        let mut with = pulled_version(&note, "with", 1, "2026-01-01T00:00:00Z", "a");
        with.content_hash = Some("token".to_string());
        with.parent_hash = Some("before".to_string());
        with.extra.fields.insert("later".to_string(), serde_json::json!("a secret"));

        repo.insert_version_from_sync(&with, &key).unwrap();
        repo.insert_version_from_sync(&pulled_version(&note, "without", 2, "2026-01-01T00:00:00Z", "b"), &key).unwrap();

        let read = repo.get_version_with_key("with", &key).unwrap().unwrap();
        assert_eq!((read.content_hash, read.parent_hash, read.extra), (with.content_hash, with.parent_hash, with.extra));
        let stored: String = db.connection()
            .query_row("SELECT extra FROM note_versions WHERE version_key = 'with'", [], |row| row.get(0)).unwrap();
        assert!(!stored.contains("secret"));

        let read = repo.get_version_with_key("without", &key).unwrap().unwrap();
        assert_eq!((read.content_hash, read.parent_hash), (None, None));
        assert!(read.extra.is_empty());
    }

    /// The token of a version without a hash is made from this date.
    #[test]
    fn a_versions_date_is_kept_to_the_last_digit() {
        let (db, key) = setup_test_db();
        let repo = NoteVersionRepository::new(db.connection());
        let note = Note::new("Text".to_string());
        NoteRepository::new(db.connection()).create(&note, &key).unwrap();

        for (index, date) in [
            "2026-01-01T00:00:00Z", "2026-01-01T00:00:00.120Z", "2026-01-01T00:00:00.123456Z", "2026-01-01T00:00:00.123456789Z",
        ].into_iter().enumerate() {
            let id = index.to_string();
            repo.insert_version_from_sync(&pulled_version(&note, &id, index as i32, date, date), &key).unwrap();

            let read = repo.get_version_with_key(&id, &key).unwrap().unwrap();
            assert_eq!(serde_json::json!(read.created_at), date);
        }
    }
}
