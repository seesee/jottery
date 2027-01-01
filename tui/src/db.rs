use anyhow::{Context, Result};
use rusqlite::{Connection, ErrorCode, OpenFlags, Transaction, TransactionBehavior};
use rust_i18n::t;
use std::path::{Path, PathBuf};
use tracing::{debug, info};

/// Make the database file readable by this user alone, creating it if needed.
///
/// Without SQLCipher it holds the email, server address and metadata in the clear,
/// and even with it there's no reason for other users to read it.
#[cfg(unix)]
fn restrict_to_owner(path: &Path) -> Result<()> {
    use std::fs::{self, OpenOptions, Permissions};
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

    match fs::metadata(path) {
        Ok(metadata) if metadata.permissions().mode() & 0o077 != 0 => {
            fs::set_permissions(path, Permissions::from_mode(0o600))
                .context("Failed to restrict database permissions")?;
        }
        Ok(_) => {}
        Err(_) => {
            OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(path)
                .context("Failed to create database")?;
        }
    }
    Ok(())
}

#[cfg(not(unix))]
fn restrict_to_owner(_path: &Path) -> Result<()> {
    Ok(())
}

/// Database manager for Jottery TUI
pub struct Database {
    conn: Connection,
}

impl Database {
    /// Open or create a new encrypted database
    ///
    /// # Arguments
    /// * `path` - Path to the database file
    /// * `password` - Password for SQLCipher encryption (derived from user password)
    pub fn open<P: AsRef<Path>>(path: P, password: &str) -> Result<Self> {
        let path = path.as_ref();

        info!("Opening database at: {}", path.display());

        restrict_to_owner(path)?;

        let mut db = Self::connect(path, password)?;

        // Always run migrations (will skip already-applied migrations)
        db.run_migrations()?;

        Ok(db)
    }

    /// A second connection to a database this process already has open, for a thread of
    /// its own. It leaves migrations alone: reading the schema version while the first
    /// connection is busy could read as version 0, and start them all over again.
    pub fn open_another(path: &Path, password: &str) -> Result<Self> {
        Self::connect(path, password)
    }

    /// Open the file and give it its key.
    fn connect(path: &Path, password: &str) -> Result<Self> {
        let conn = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE,
        )
        .context("Failed to open database")?;

        // Enable SQLCipher encryption
        conn.pragma_update(None, "key", password)
            .context("Failed to set database encryption key")?;

        // Configure SQLCipher settings (matching web app security level)
        // Use SQLCipher 4.x defaults for compatibility
        conn.pragma_update(None, "cipher_page_size", 4096)?;
        conn.pragma_update(None, "kdf_iter", 256000)?; // PBKDF2 iterations

        // Verify the database is accessible (this will fail if wrong password)
        conn.pragma_query(None, "user_version", |_| Ok(()))
            .context("Failed to access database (wrong password or corrupted database)")?;

        Self::enforce_foreign_keys(&conn)?;

        debug!("Database open; file encryption (SQLCipher): {}", Self::encrypts_files());

        Ok(Self { conn })
    }

    /// Deleting a note takes its versions and attachments with it through `ON DELETE
    /// CASCADE`, which SQLite only honours with this on. The bundled library is compiled
    /// with it on by default; a system SQLite or SQLCipher usually isn't.
    fn enforce_foreign_keys(conn: &Connection) -> Result<()> {
        conn.pragma_update(None, "foreign_keys", true)
            .context("Failed to turn on foreign keys")
    }

    /// Whether this build encrypts the database file.
    ///
    /// `PRAGMA key` does nothing on plain SQLite, so being asked for a password says
    /// nothing about it. Only SQLCipher answers `cipher_version`.
    pub fn encrypts_files() -> bool {
        Connection::open_in_memory().is_ok_and(|conn| {
            conn.query_row("PRAGMA cipher_version", [], |row| row.get::<_, String>(0)).is_ok()
        })
    }

    /// Create an in-memory database (for testing)
    #[cfg(test)]
    pub fn in_memory(password: &str) -> Result<Self> {
        info!("Creating in-memory database");

        let conn = Connection::open_in_memory()
            .context("Failed to create in-memory database")?;

        conn.pragma_update(None, "key", password)?;
        Self::enforce_foreign_keys(&conn)?;

        let mut db = Self { conn };
        db.run_migrations()?;

        Ok(db)
    }

    /// Run database migrations
    fn run_migrations(&mut self) -> Result<()> {
        self.migrate_to(i32::MAX)
    }

    /// Run migrations up to `target`. Each is one transaction, so a crash can't leave
    /// one half done, which on the next start would fail for good on its first ALTER.
    fn migrate_to(&mut self, target: i32) -> Result<()> {
        info!("Running database migrations...");

        // Get current schema version (0 if table doesn't exist)
        let current_version: i32 = self.conn
            .query_row("SELECT MAX(version) FROM schema_version", [], |row| row.get(0))
            .unwrap_or(0);

        info!("Current schema version: {}", current_version);

        // List of all migrations
        let migrations = vec![
            (1, include_str!("../migrations/001_initial.sql")),
            (2, include_str!("../migrations/002_add_auto_sync_interval.sql")),
            (3, include_str!("../migrations/003_add_remember_password.sql")),
            (4, include_str!("../migrations/004_update_syntax_default.sql")),
            (5, include_str!("../migrations/005_add_note_versions.sql")),
            (6, include_str!("../migrations/006_add_user_email.sql")),
            (7, include_str!("../migrations/007_add_conflict_data.sql")),
            (8, include_str!("../migrations/008_add_pending_registration.sql")),
            (9, include_str!("../migrations/009_add_note_colors.sql")),
            (10, include_str!("../migrations/010_add_archive_support.sql")),
            (11, include_str!("../migrations/011_add_lock_support.sql")),
            (12, include_str!("../migrations/012_add_deletions_tracking.sql")),
            (13, include_str!("../migrations/013_add_pending_device_name.sql")),
            (14, include_str!("../migrations/014_add_version_show_preview.sql")),
            (15, include_str!("../migrations/015_add_hash_chain.sql")),
            (16, include_str!("../migrations/016_add_envelope_encryption.sql")),
            (17, include_str!("../migrations/017_add_user_id.sql")),
            (18, include_str!("../migrations/018_add_server_key_state.sql")),
            (19, include_str!("../migrations/019_add_sync_state.sql")),
            (20, include_str!("../migrations/020_add_held_deletions.sql")),
            (21, include_str!("../migrations/021_language_follows_system.sql")),
            (22, include_str!("../migrations/022_add_saved_searches.sql")),
            (23, include_str!("../migrations/023_clear_stored_password.sql")),
            (24, include_str!("../migrations/024_restart_the_bins_clock.sql")),
            (25, include_str!("../migrations/025_add_default_note_type.sql")),
            (26, include_str!("../migrations/026_remember_asked_deletions.sql")),
            (27, include_str!("../migrations/027_add_sealed_sync_state.sql")),
            (28, include_str!("../migrations/028_add_sealed_vault_state.sql")),
        ];

        // Run pending migrations
        for (version, sql) in migrations {
            if version > current_version && version <= target {
                self.apply_migration(version, sql)?;
            }
        }

        info!("Migrations completed successfully");
        Ok(())
    }

    /// Apply one migration, unless another process has done it since this one looked.
    ///
    /// The CLI and the TUI can open a vault at the same moment. Taking the write lock before
    /// looking again makes the second wait for the first, and then find nothing to do.
    fn apply_migration(&self, version: i32, sql: &str) -> Result<()> {
        let transaction = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)
            .context(format!("Failed to start migration {}", version))?;

        if Self::recorded_version(&transaction)? >= version {
            info!("Migration {} has been applied already", version);
            return Ok(());
        }
        info!("Applying migration {}", version);

        // 11 and 15 may have run without recording it, in builds that ran them outside a
        // transaction
        let done_by_column = match version {
            11 => Some("locked"),
            15 => Some("content_hash"),
            _ => None,
        };
        let already_done = match done_by_column {
            Some(column) => transaction.query_row(
                "SELECT COUNT(*) > 0 FROM pragma_table_info('notes') WHERE name = ?1",
                [column],
                |row| row.get(0),
            )?,
            None => false,
        };

        if already_done {
            info!("Migration {}: its columns already exist, recording schema version only", version);
        } else {
            transaction
                .execute_batch(sql)
                .context(format!("Failed to apply migration {}", version))?;
        }
        // Each records itself, except 16
        transaction
            .execute("INSERT OR IGNORE INTO schema_version (version, applied_at) VALUES (?1, datetime('now'))", [version])
            .context(format!("Failed to record migration {} version", version))?;
        transaction.commit()?;
        info!("Migration {} applied successfully", version);
        Ok(())
    }

    /// The schema version, 0 for a database that has none yet. Anything that keeps it from
    /// being read is an error, not version 0.
    fn recorded_version(conn: &Connection) -> Result<i32> {
        let has_versions: bool = conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'schema_version')",
            [],
            |row| row.get(0),
        )?;
        if !has_versions {
            return Ok(0);
        }
        let version: Option<i32> = conn.query_row("SELECT MAX(version) FROM schema_version", [], |row| row.get(0))?;
        Ok(version.unwrap_or(0))
    }

    /// Get the current schema version
    #[cfg(test)]
    pub fn schema_version(&self) -> Result<i32> {
        let version: i32 = self
            .conn
            .query_row(
                "SELECT MAX(version) FROM schema_version",
                [],
                |row| row.get(0),
            )
            .context("Failed to get schema version")?;

        Ok(version)
    }

    /// Check if encryption metadata exists (i.e., if setup has been completed)
    #[cfg(test)]
    pub fn is_initialized(&self) -> Result<bool> {
        let count: i64 = self
            .conn
            .query_row(
                "SELECT COUNT(*) FROM encryption_metadata WHERE id = 1",
                [],
                |row| row.get(0),
            )
            .context("Failed to check initialization status")?;

        Ok(count > 0)
    }

    /// Get the inner connection (for repository use)
    pub fn connection(&self) -> &Connection {
        &self.conn
    }

    /// Change the vault's password: the file's, if this build encrypts it, and in the same
    /// transaction whatever `write` stores for it.
    ///
    /// One commit, so there's no moment at which the program can end with the two apart, and
    /// the vault open with neither password. `PRAGMA rekey` rewrites every page in the
    /// transaction that it finds open, and commits it. It doesn't say if that failed, as it
    /// does while another copy of the program is reading. Then the transaction is still open,
    /// and the commit after it does say so.
    ///
    /// A rekey that failed leaves the connection writing pages with the new key into a file
    /// that has the old one, so that connection is closed and the file opened again. There is
    /// no database if that can't be done now, and what to do is the caller's to decide.
    pub fn change_password(
        self,
        current: &str,
        new: &str,
        write: impl FnOnce(&Connection) -> Result<()>,
    ) -> (Option<Self>, Result<()>) {
        let mut is_rekeying = false;
        let changed = self.store_password(new, write, &mut is_rekeying);
        let path = self.conn.path().filter(|path| !path.is_empty()).map(PathBuf::from);
        let Err(error) = changed else {
            return (Some(self), Ok(()));
        };
        let db = match &path {
            Some(path) if is_rekeying => {
                drop(self);
                Self::connect(path, current).or_else(|_| Self::connect(path, new)).ok()
            }
            _ => Some(self),
        };
        // The journal is gone by now, and what it took of the disk is free again
        (db, Err(PasswordNotChanged::explain(error, path.as_deref())))
    }

    fn store_password(
        &self,
        new: &str,
        write: impl FnOnce(&Connection) -> Result<()>,
        is_rekeying: &mut bool,
    ) -> Result<()> {
        let transaction = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        write(&transaction)?;
        // What was just written goes to the file now, with the old key. In a vault larger than
        // the page cache, the rekey could otherwise make room by writing it with the new key,
        // and then fail to read it with the old one
        transaction.cache_flush()?;

        // Plain SQLite doesn't know this pragma, and ignores it
        *is_rekeying = true;
        transaction.pragma_update(None, "rekey", new)?;
        transaction.commit()?;
        Ok(())
    }

    /// Whether the password that opened this database is the one that its file is encrypted
    /// with. Plain SQLite opens its files with any, and so proves nothing.
    pub fn is_file_password_proven(conn: &Connection) -> bool {
        conn.path().is_some_and(|path| !path.is_empty())
            && conn.query_row("PRAGMA cipher_version", [], |row| row.get::<_, String>(0)).is_ok()
    }

    /// Count total notes (excluding deleted)
    #[cfg(test)]
    pub fn count_notes(&self, include_deleted: bool) -> Result<i64> {
        let query = if include_deleted {
            "SELECT COUNT(*) FROM notes"
        } else {
            "SELECT COUNT(*) FROM notes WHERE deleted = 0"
        };

        let count: i64 = self
            .conn
            .query_row(query, [], |row| row.get(0))
            .context("Failed to count notes")?;

        Ok(count)
    }

}

/// What a change of the vault's password needs on the disk besides the file
const ROOM_TO_WORK: u64 = 4_000_000;

/// Why a vault couldn't be given another password, or be opened, for the person to read.
#[derive(Debug, thiserror::Error)]
pub enum PasswordNotChanged {
    /// With about how much is needed, in megabytes
    #[error("{}", t!("password.change_no_space", size = .0))]
    NoSpace(u64),
    #[error("{}", t!("password.change_in_use"))]
    InUse,
    #[error("{}", t!("password.change_disk_error"))]
    DiskError,
}

impl PasswordNotChanged {
    /// Put the reason in front of an error, if it's the database's.
    fn explain(error: anyhow::Error, path: Option<&Path>) -> anyhow::Error {
        if !error.chain().any(|cause| cause.is::<rusqlite::Error>()) {
            return error;
        }
        // SQLCipher doesn't say what made a rekey fail
        let reason = Self::given_by(&error, path).unwrap_or_else(|| Self::of_the_disk(path));
        error.context(reason)
    }

    /// A full disk can also show as an error of reading or writing
    fn of_the_disk(path: Option<&Path>) -> Self {
        let needed = Self::space_needed(path);
        if path.and_then(free_space).is_some_and(|free| free < needed) { Self::no_space(needed) } else { Self::DiskError }
    }

    /// The reason that an error of the database at `path` gives itself, if it's one of these.
    pub fn given_by(error: &anyhow::Error, path: Option<&Path>) -> Option<Self> {
        let error = error.chain().find_map(|cause| cause.downcast_ref::<rusqlite::Error>())?;
        match error.sqlite_error_code()? {
            ErrorCode::DiskFull => Some(Self::no_space(Self::space_needed(path))),
            ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked => Some(Self::InUse),
            ErrorCode::SystemIoFailure => Some(Self::of_the_disk(path)),
            _ => None,
        }
    }

    /// When the file is to be encrypted again, all of it goes into the journal, and into the file once
    /// more.
    fn space_needed(path: Option<&Path>) -> u64 {
        let file = path.filter(|_| Database::encrypts_files()).and_then(|path| std::fs::metadata(path).ok());
        file.map_or(0, |file| 2 * file.len()) + ROOM_TO_WORK
    }

    fn no_space(needed: u64) -> Self {
        Self::NoSpace(needed.div_ceil(1_000_000).max(1))
    }
}

/// How many bytes there's room for where this file is, if the system says.
pub(crate) fn free_space(path: &Path) -> Option<u64> {
    #[cfg(test)]
    if let Some(free) = FREE_SPACE.get() {
        return free;
    }
    #[cfg(unix)]
    let path = {
        use std::os::unix::ffi::OsStrExt;
        std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?
    };
    // `statvfs` counts blocks in 32 bits there, which is too few for a large disk
    #[cfg(target_os = "macos")]
    {
        let mut disk = std::mem::MaybeUninit::<libc::statfs>::uninit();
        if unsafe { libc::statfs(path.as_ptr(), disk.as_mut_ptr()) } != 0 {
            return None;
        }
        let disk = unsafe { disk.assume_init() };
        Some(disk.f_bavail * u64::from(disk.f_bsize))
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let mut disk = std::mem::MaybeUninit::<libc::statvfs>::uninit();
        if unsafe { libc::statvfs(path.as_ptr(), disk.as_mut_ptr()) } != 0 {
            return None;
        }
        let disk = unsafe { disk.assume_init() };
        // How wide these are differs between systems
        #[allow(clippy::unnecessary_cast)]
        Some(disk.f_bavail as u64 * disk.f_frsize as u64)
    }
    // Only the macOS release encrypts the file
    #[cfg(not(unix))]
    {
        let _ = path;
        None
    }
}

#[cfg(test)]
thread_local! {
    /// What a test has the disk of this thread say of its free space, if it says anything
    pub static FREE_SPACE: std::cell::Cell<Option<Option<u64>>> = const { std::cell::Cell::new(None) };
}

#[cfg(test)]
mod tests {
    use super::*;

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

    /// A database as the last release left it, with rows in it.
    fn database_before_sync_state() -> Database {
        let conn = Connection::open_in_memory().unwrap();
        let mut db = Database { conn };
        db.migrate_to(18).unwrap();
        db.conn.execute_batch(
            "INSERT INTO sync_metadata (id, last_sync_at, sync_enabled, sync_endpoint)
                 VALUES (1, '2026-06-01T00:00:00+00:00', 1, 'https://example.com');
             INSERT INTO notes (id, created_at, modified_at, content, tags, attachments, version)
                 VALUES ('old', '2026-01-01T00:00:00+00:00', '2026-01-01T00:00:00+00:00', 'c', 't', '[]', 1),
                        ('new', '2026-01-01T00:00:00+00:00', '2026-07-01T00:00:00+00:00', 'c', 't', '[]', 1);",
        ).unwrap();
        db
    }

    /// Older releases left this here, encrypted with a constant from the public source.
    #[test]
    fn upgrading_clears_a_password_left_in_the_settings() {
        let conn = Connection::open_in_memory().unwrap();
        let mut db = Database { conn };
        db.migrate_to(22).unwrap();
        db.conn.execute(
            "INSERT OR REPLACE INTO settings (id, stored_password) VALUES (1, ?1)",
            [uuid::Uuid::new_v4().to_string()],
        ).unwrap();

        db.run_migrations().unwrap();

        let stored: Option<String> = db.conn
            .query_row("SELECT stored_password FROM settings WHERE id = 1", [], |row| row.get(0))
            .unwrap();
        assert_eq!(stored, None);
    }

    /// A synced note's deletion date is the server's word, so it can't start the clock.
    #[test]
    fn upgrading_restarts_the_bins_clock_for_what_a_server_could_have_dated() {
        let conn = Connection::open_in_memory().unwrap();
        let mut db = Database { conn };
        db.migrate_to(23).unwrap();
        db.conn.execute_batch(
            "INSERT INTO notes (id, created_at, modified_at, content, tags, attachments, version, deleted, deleted_at, synced_at)
                 VALUES ('synced', '2020-01-01T00:00:00+00:00', '2020-01-01T00:00:00+00:00', 'c', 't', '[]', 1, 1, '2020-01-02T00:00:00+00:00', '2020-01-02T00:00:00+00:00'),
                        ('local', '2020-01-01T00:00:00+00:00', '2020-01-01T00:00:00+00:00', 'c', 't', '[]', 1, 1, '2020-01-02T00:00:00+00:00', NULL);",
        ).unwrap();

        db.run_migrations().unwrap();

        let clock = |id: &str| -> Option<String> {
            db.conn.query_row("SELECT remote_deleted_at FROM notes WHERE id = ?1", [id], |row| row.get(0)).unwrap()
        };
        assert!(clock("synced").is_some());
        assert_eq!(clock("local"), None);
    }

    #[test]
    fn upgrading_keeps_every_note_and_finds_what_was_waiting_to_be_pushed() {
        let mut db = database_before_sync_state();

        db.run_migrations().unwrap();

        let pending: Vec<(String, i32)> = db.conn
            .prepare("SELECT id, needs_sync FROM notes ORDER BY id").unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?))).unwrap()
            .collect::<rusqlite::Result<_>>().unwrap();
        assert_eq!(pending, vec![("new".to_string(), 1), ("old".to_string(), 0)]);
    }

    /// Older builds could empty an attachment list by mistake, so nothing from before
    /// the upgrade can claim to be complete.
    #[test]
    fn upgrading_vouches_for_no_attachment_list() {
        let mut db = database_before_sync_state();

        db.run_migrations().unwrap();

        let vouched: i64 = db.conn
            .query_row("SELECT COUNT(*) FROM notes WHERE attachments_complete = 1", [], |row| row.get(0))
            .unwrap();
        assert_eq!(vouched, 0);
    }

    /// Fill a database with what the release before sealed sync could leave in one, at its
    /// most awkward. The schema has to be that release's, which was 26, as it is from 1.5.0 to 1.6.2.
    fn fill_before_sealed_sync(conn: &Connection) {
        conn.execute_batch(
            r#"INSERT INTO sync_metadata (id, last_sync_at, last_pull_at, api_key, client_id, sync_enabled, sync_endpoint, user_id, pull_cursor, server_key_seen)
                 VALUES (1, '2026-12-01T00:00:00+00:00', '2026-12-01T00:00:00+00:00', 'api', 'client', 1, 'https://example.com', 'user', 'v1.42', 'seen');
             INSERT INTO notes (id, created_at, modified_at, synced_at, content, tags, attachments, deleted, deleted_at, sync_hash, version,
                                content_hash, parent_hash, hash_chain, needs_sync, remote_deleted_at)
                 VALUES ('live',      '2026-01-01T00:00:00+00:00', '2026-01-02T00:00:00+00:00', '2026-01-02T00:00:00+00:00', 'c1', 't1', '[]', 0, NULL, NULL, 3, 'h2', 'h1', '["h2","h1"]', 0, NULL),
                        ('hashless',  '2025-01-01T00:00:00+00:00', '2025-01-02T00:00:00+00:00', '2025-01-02T00:00:00+00:00', 'c2', 't2', '[]', 0, NULL, NULL, 1, NULL, NULL, NULL, 0, NULL),
                        ('conflict',  '2026-01-01T00:00:00+00:00', '2026-01-03T00:00:00+00:00', '2026-01-02T00:00:00+00:00', 'c3', 't3', '[]', 0, NULL, NULL, 4, 'h3', 'h1', '["h3","h1"]', 1, NULL),
                        ('binned',    '2026-01-01T00:00:00+00:00', '2026-01-04T00:00:00+00:00', '2026-01-02T00:00:00+00:00', 'c4', 't4', '[]', 1, '2026-01-04T00:00:00+00:00', 'h4', 2, 'h4', NULL, '["h4"]', 1, NULL),
                        ('elsewhere', '2026-01-01T00:00:00+00:00', '2026-01-02T00:00:00+00:00', '2026-01-02T00:00:00+00:00', 'c5', 't5', '[]', 1, '2026-01-05T00:00:00+00:00', NULL, 2, 'h5', NULL, '["h5"]', 0, '2026-01-05T00:00:00+00:00'),
                        ('restored',  '2026-01-01T00:00:00+00:00', '2026-01-02T00:00:00+00:00', NULL, 'c6', 't6', '[]', 1, '2026-01-05T00:00:00+00:00', 'h6', 2, 'h6', NULL, '["h6"]', 1, '2026-01-06T00:00:00+00:00'),
                        ('held',      '2026-01-01T00:00:00+00:00', '2026-01-02T00:00:00+00:00', '2026-01-02T00:00:00+00:00', 'c7', 't7', '[]', 0, NULL, NULL, 2, 'h7', NULL, '["h7"]', 0, NULL);
             INSERT INTO note_versions (version_key, note_id, version, created_at, synced_at, content, tags, attachments, reason, pushed)
                 VALUES ('live:1', 'live', 1, '2026-01-01T00:00:00+00:00', '2026-01-01T00:00:00+00:00', 'v1', 't', '[]', 'sync', 1),
                        ('live:2', 'live', 2, '2026-01-01T00:00:00+00:00', '2026-01-01T00:00:00+00:00', 'v2', 't', '[]', 'manual-sync', 0),
                        ('held:1', 'held', 1, '2026-01-01T00:00:00+00:00', '2026-01-01T00:00:00+00:00', 'v3', 't', '[]', 'sync', 0);
             INSERT INTO attachments (id, filename, mime_type, size, data, pushed)
                 VALUES ('file', 'f', 'image/png', 3, 'blob', 2);
             INSERT INTO saved_searches (id, name, query, created_at, modified_at, deleted, needs_sync)
                 VALUES ('search', 'n', 'q', '2026-01-01T00:00:00+00:00', '2026-01-01T00:00:00+00:00', 0, 1),
                        ('gone',   'n', 'q', '2026-01-01T00:00:00+00:00', '2026-01-01T00:00:00+00:00', 1, 0);
             INSERT INTO note_deletions (id, deleted_at, synced)
                 VALUES ('sent', '2026-01-01T00:00:00+00:00', 1), ('unsent', '2026-01-01T00:00:00+00:00', 0);
             INSERT INTO held_deletions (id, asked) VALUES ('held', 1);
             INSERT INTO note_sync_metadata (note_id, synced_at, sync_hash, server_version, last_sync_status, conflict_data)
                 VALUES ('conflict', '2026-01-02T00:00:00+00:00', '', 0, 'conflict', '{"noteId":"conflict"}');"#,
        ).unwrap();
    }

    /// Every row of every table, by the columns named in `columns`, in a stable order.
    fn contents(conn: &Connection, columns: &[(String, Vec<String>)]) -> Vec<String> {
        columns.iter().flat_map(|(table, names)| {
            let list = names.iter().map(|name| format!("quote({name})")).collect::<Vec<_>>().join(" || '|' || ");
            conn.prepare(&format!("SELECT {list} FROM {table} ORDER BY 1")).unwrap()
                .query_map([], |row| row.get::<_, String>(0)).unwrap()
                .map(|row| format!("{table}: {}", row.unwrap()))
                .collect::<Vec<_>>()
        }).collect()
    }

    /// The tables, but for the schema's own, and their columns.
    fn tables(conn: &Connection) -> Vec<(String, Vec<String>)> {
        let names: Vec<String> = conn
            .prepare("SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT IN ('schema_version', 'sqlite_sequence') ORDER BY name").unwrap()
            .query_map([], |row| row.get(0)).unwrap()
            .collect::<rusqlite::Result<_>>().unwrap();
        names.into_iter().map(|table| {
            let columns = conn.prepare("SELECT name FROM pragma_table_info(?1) ORDER BY cid").unwrap()
                .query_map([&table], |row| row.get(0)).unwrap()
                .collect::<rusqlite::Result<_>>().unwrap();
            (table, columns)
        }).collect()
    }

    #[test]
    fn a_vault_from_before_sealed_sync_keeps_every_row_as_it_was() {
        let mut db = Database { conn: Connection::open_in_memory().unwrap() };
        Database::enforce_foreign_keys(&db.conn).unwrap();
        db.migrate_to(26).unwrap();
        fill_before_sealed_sync(&db.conn);
        let columns = tables(&db.conn);
        let before = contents(&db.conn, &columns);
        assert!(before.len() > 15, "the vault should hold something of everything");

        db.run_migrations().unwrap();

        assert_eq!(db.schema_version().unwrap(), 28);
        assert_eq!(contents(&db.conn, &columns), before);
    }

    /// Fill what the last migration but one added, as a device that has joined an account and has
    /// something of everything to sort out.
    fn fill_what_a_joined_device_has(conn: &Connection) {
        conn.execute_batch(
            r#"UPDATE notes SET only_binned = 1, extra = 'e', accepted_token = 'h4' WHERE id = 'binned';
             UPDATE note_versions SET extra = 'e';
             UPDATE saved_searches SET content_hash = 'h', parent_hash = 'g', hash_chain = '["h","g"]', sync_hash = 'g', extra = 'e';
             UPDATE note_deletions SET token = 't', hash_chain = '["t"]', accepted_token = 'a';
             UPDATE held_deletions SET token = 't', hash_chain = '["t"]';
             INSERT INTO sealed_sync (id, sync_key, generation, key_id, cursor, last_full_pull, pulling_all, full_pulls)
                 VALUES (1, 'ciphertext', 4, 'key', 'v2.4.7', '2026-12-30T00:00:00+00:00', 1, 3);
             INSERT INTO unverified_items (kind, id, rev, reason, replaced, note_id) VALUES ('version', 'v', 'r', 'unreadable', 1, 'live');
             INSERT INTO held_back_items (kind, id, token, reason, refused_at) VALUES ('note', 'live', 't', 'tooLarge', '2026-12-30T00:00:00+00:00');
             INSERT INTO lost_uploads (id, lost) VALUES ('file', 2);
             INSERT INTO waiting_versions (id, note_id, rev, data) VALUES ('w', 'later', 'r', x'0102');
             INSERT INTO freed_files (id) VALUES ('freed');"#,
        ).unwrap();
    }

    #[test]
    fn a_joined_vault_keeps_every_row_as_it_was() {
        let mut db = Database { conn: Connection::open_in_memory().unwrap() };
        Database::enforce_foreign_keys(&db.conn).unwrap();
        db.migrate_to(26).unwrap();
        fill_before_sealed_sync(&db.conn);
        db.conn.execute_batch(
            "INSERT OR REPLACE INTO settings (id, color_palette) VALUES (1, '[]');
             INSERT INTO encryption_metadata (id, salt, iterations, created_at) VALUES (1, 's', 1, '2026-01-01T00:00:00+00:00');",
        ).unwrap();
        db.migrate_to(27).unwrap();
        fill_what_a_joined_device_has(&db.conn);
        let columns = tables(&db.conn);
        let before = contents(&db.conn, &columns);
        for (table, _) in &columns {
            assert!(before.iter().any(|row| row.starts_with(&format!("{table}: "))), "nothing in {table}");
        }

        db.run_migrations().unwrap();

        assert_eq!(db.schema_version().unwrap(), 28);
        assert_eq!(contents(&db.conn, &columns), before);
        let count = |sql: &str| -> i64 { db.conn.query_row(sql, [], |row| row.get(0)).unwrap() };
        assert_eq!(count("SELECT COUNT(*) FROM sealed_sync WHERE unrecorded = 0 AND key_updated_at IS NULL AND joining IS NULL AND password_elsewhere = 0 AND password_told = 0 AND key_damaged = 0"), 1);
        assert_eq!(count("SELECT COUNT(*) FROM notes WHERE brought = 0 AND sent_date IS NULL AND missing_hash IS NULL AND lost_hash IS NULL AND twofold_token IS NULL"), 7);
        assert_eq!(count("SELECT COUNT(*) FROM saved_searches WHERE brought = 0 AND sent_date IS NULL AND missing_hash IS NULL"), 2);
        for table in ["sealed_accounts", "owed_keys", "own_wrappings", "pending_key", "move_items"] {
            assert_eq!(count(&format!("SELECT COUNT(*) FROM {table}")), 0, "{table}");
        }
    }

    /// The oldest release that people still update from is 1.3.1, whose schema was 17.
    #[test]
    fn a_vault_of_an_older_release_keeps_what_it_holds() {
        let mut db = Database { conn: Connection::open_in_memory().unwrap() };
        Database::enforce_foreign_keys(&db.conn).unwrap();
        db.migrate_to(17).unwrap();
        db.conn.execute_batch(
            r#"INSERT INTO notes (id, created_at, modified_at, synced_at, content, tags, attachments, deleted, deleted_at, content_hash, hash_chain)
                 VALUES ('live', '2026-01-01T00:00:00+00:00', '2026-01-02T00:00:00+00:00', '2026-01-02T00:00:00+00:00', 'c1', 't1', '[]', 0, NULL, 'h1', '["h1"]'),
                        ('binned', '2026-01-01T00:00:00+00:00', '2026-01-02T00:00:00+00:00', NULL, 'c2', 't2', '[]', 1, '2026-01-02T00:00:00+00:00', NULL, NULL);
             INSERT INTO attachments (id, filename, mime_type, size, data) VALUES ('file', 'f', 'image/png', 3, 'blob');
             INSERT OR REPLACE INTO settings (id, theme, color_palette) VALUES (1, 'dark', '[]');
             INSERT INTO encryption_metadata (id, salt, iterations, created_at, envelope_version, local_wrapped_master)
                 VALUES (1, 's', 1, '2026-01-01T00:00:00+00:00', 1, 'wrapped');
             INSERT INTO sync_metadata (id, last_sync_at, api_key, client_id, sync_enabled, sync_endpoint, user_id)
                 VALUES (1, '2026-11-04T00:00:00+00:00', 'api', 'client', 1, 'https://example.com', 'user');
             INSERT INTO note_versions (version_key, note_id, version, created_at, synced_at, content, tags, attachments, reason)
                 VALUES ('live:1', 'live', 1, '2026-01-01T00:00:00+00:00', '2026-01-01T00:00:00+00:00', 'v1', 't', '[]', 'sync');
             INSERT INTO note_deletions (id, deleted_at, synced) VALUES ('gone', '2026-01-01T00:00:00+00:00', 0);
             INSERT INTO note_sync_metadata (note_id, synced_at, sync_hash, server_version, last_sync_status, conflict_data)
                 VALUES ('live', '2026-01-02T00:00:00+00:00', '', 0, 'conflict', '{"noteId":"live"}');"#,
        ).unwrap();
        // Later releases show the app in the system's language, and that is all they change here
        let columns: Vec<_> = tables(&db.conn).into_iter()
            .map(|(table, names)| (table, names.into_iter().filter(|name| name != "language").collect::<Vec<_>>())).collect();
        let before = contents(&db.conn, &columns);
        for (table, _) in &columns {
            assert!(before.iter().any(|row| row.starts_with(&format!("{table}: "))), "nothing in {table}");
        }

        db.run_migrations().unwrap();

        assert_eq!(db.schema_version().unwrap(), 28);
        assert_eq!(contents(&db.conn, &columns), before);
    }

    #[test]
    fn what_sealed_sync_adds_starts_at_its_defaults() {
        let mut db = Database { conn: Connection::open_in_memory().unwrap() };
        db.migrate_to(26).unwrap();
        fill_before_sealed_sync(&db.conn);

        db.run_migrations().unwrap();

        let count = |sql: &str| -> i64 { db.conn.query_row(sql, [], |row| row.get(0)).unwrap() };
        assert_eq!(count("SELECT COUNT(*) FROM notes WHERE only_binned = 0 AND extra IS NULL"), 7);
        assert_eq!(count("SELECT COUNT(*) FROM note_versions WHERE extra IS NULL"), 3);
        assert_eq!(count("SELECT COUNT(*) FROM saved_searches WHERE content_hash IS NULL AND parent_hash IS NULL AND hash_chain IS NULL AND sync_hash IS NULL AND extra IS NULL"), 2);
        assert_eq!(count("SELECT COUNT(*) FROM note_deletions WHERE kind = 'note' AND token IS NULL AND hash_chain IS NULL"), 2);
        assert_eq!(count("SELECT (SELECT COUNT(*) FROM sealed_sync) + (SELECT COUNT(*) FROM unverified_items) + (SELECT COUNT(*) FROM held_back_items)"), 0);

        // What today's first sync already leaves out, as deleted by another device. Not the
        // one a restore put in the bin, which is waiting to be sent
        let elsewhere: Vec<String> = db.conn.prepare("SELECT id FROM notes WHERE deleted_elsewhere = 1").unwrap()
            .query_map([], |row| row.get(0)).unwrap()
            .collect::<rusqlite::Result<_>>().unwrap();
        assert_eq!(elsewhere, ["elsewhere"]);
    }

    fn accepted_tokens(db: &Database) -> Vec<(String, String)> {
        db.conn.prepare("SELECT id, accepted_token FROM notes WHERE accepted_token IS NOT NULL ORDER BY id").unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?))).unwrap()
            .collect::<rusqlite::Result<_>>().unwrap()
    }

    /// Only a note with nothing unsent is known to be what the server has.
    #[test]
    fn upgrading_records_the_accepted_token_only_where_it_is_certain() {
        let token = |id: &str, token: &str| (id.to_string(), token.to_string());
        let mut db = Database { conn: Connection::open_in_memory().unwrap() };
        db.migrate_to(26).unwrap();
        fill_before_sealed_sync(&db.conn);
        db.run_migrations().unwrap();
        assert_eq!(accepted_tokens(&db), [token("elsewhere", "h5"), token("held", "h7"), token("live", "h2")]);

        // In a conflict from a first sync, which doesn't mark the note as changed
        let mut db = Database { conn: Connection::open_in_memory().unwrap() };
        db.migrate_to(26).unwrap();
        fill_before_sealed_sync(&db.conn);
        db.conn.execute("UPDATE notes SET needs_sync = 0 WHERE id = 'conflict'", []).unwrap();
        db.run_migrations().unwrap();
        assert_eq!(accepted_tokens(&db).len(), 3);

        // Restored from a backup and never synced, so nothing is marked as unsent
        let mut db = Database { conn: Connection::open_in_memory().unwrap() };
        db.migrate_to(26).unwrap();
        fill_before_sealed_sync(&db.conn);
        db.conn.execute("UPDATE sync_metadata SET last_sync_at = NULL", []).unwrap();
        db.run_migrations().unwrap();
        assert!(accepted_tokens(&db).is_empty());
    }

    #[test]
    fn two_versions_with_one_number_can_be_stored() {
        let mut db = Database { conn: Connection::open_in_memory().unwrap() };
        db.migrate_to(26).unwrap();
        fill_before_sealed_sync(&db.conn);
        db.run_migrations().unwrap();

        db.conn.execute(
            "INSERT INTO note_versions (version_key, note_id, version, created_at, synced_at, content, tags, attachments, reason)
             VALUES ('another', 'live', 2, '2026-01-01T00:00:00+00:00', '2026-01-01T00:00:00+00:00', 'v', 't', '[]', 'sync')",
            [],
        ).unwrap();
    }

    /// Stopped anywhere, a migration has either happened or not.
    #[test]
    fn a_migration_that_fails_part_way_leaves_nothing_behind() {
        let mut db = Database { conn: Connection::open_in_memory().unwrap() };
        db.migrate_to(26).unwrap();
        fill_before_sealed_sync(&db.conn);
        // The last table the migration makes is already there
        db.conn.execute_batch("CREATE TABLE held_back_items (in_the_way TEXT)").unwrap();
        let columns = tables(&db.conn);
        let before = contents(&db.conn, &columns);

        assert!(db.run_migrations().is_err());

        assert_eq!(db.schema_version().unwrap(), 26);
        assert_eq!(tables(&db.conn), columns);
        assert_eq!(contents(&db.conn, &columns), before);

        db.conn.execute_batch("DROP TABLE held_back_items").unwrap();
        db.run_migrations().unwrap();
        assert_eq!(db.schema_version().unwrap(), 28);
    }

    #[test]
    fn a_large_vault_is_upgraded_without_touching_what_its_notes_say() {
        let mut db = Database { conn: Connection::open_in_memory().unwrap() };
        db.migrate_to(26).unwrap();
        db.conn.execute_batch(
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 20000)
             INSERT INTO notes (id, created_at, modified_at, synced_at, content, tags, attachments, version, content_hash, needs_sync)
                 SELECT 'note-' || i, '2026-01-01T00:00:00+00:00', '2026-01-01T00:00:00+00:00', '2026-01-01T00:00:00+00:00',
                     hex(randomblob(500)), 't', '[]', 1, 'h' || i, 0 FROM n;
             INSERT INTO sync_metadata (id, last_sync_at) VALUES (1, '2026-01-01T00:00:00+00:00');",
        ).unwrap();
        // Any write to these fails, so the upgrade can only pass by making none
        db.conn.execute_batch(
            "CREATE TRIGGER nothing_is_written BEFORE UPDATE OF content, tags, attachments, modified_at, content_hash ON notes
             BEGIN SELECT RAISE(ABORT, 'a note was written'); END;",
        ).unwrap();

        db.run_migrations().unwrap();

        assert_eq!(accepted_tokens(&db).len(), 20_000);
    }

    /// Upgrade the vault at `path` over several connections at once, each of which has
    /// already found it out of date.
    fn upgrade_at_once(path: &Path, password: &str) {
        let mut openers: Vec<Database> = (0..4).map(|_| Database::connect(path, password).unwrap()).collect();
        let together = std::sync::Barrier::new(openers.len());
        std::thread::scope(|scope| {
            for db in &mut openers {
                let together = &together;
                scope.spawn(move || {
                    together.wait();
                    db.run_migrations().unwrap();
                });
            }
        });
    }

    /// The CLI and the TUI can be started at the same moment on a vault that needs upgrading.
    #[test]
    fn several_processes_can_upgrade_one_vault_at_once() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.db");
        let password = test_password();
        let mut old = Database::connect(&path, &password).unwrap();
        old.migrate_to(26).unwrap();
        fill_before_sealed_sync(&old.conn);

        upgrade_at_once(&path, &password);

        assert_eq!(old.schema_version().unwrap(), 28);
        // The one that had it open all along carries on
        assert_eq!(old.count_notes(true).unwrap(), 7);
    }

    /// Migration 16 doesn't record itself, so it is the one most easily run twice.
    #[test]
    fn several_processes_can_make_one_vault_at_once() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.db");
        let password = test_password();

        upgrade_at_once(&path, &password);

        let db = Database::connect(&path, &password).unwrap();
        let applied: i32 = db.conn.query_row("SELECT COUNT(*) FROM schema_version", [], |row| row.get(0)).unwrap();
        assert_eq!((db.schema_version().unwrap(), applied), (28, 28));
    }

    fn foreign_keys(db: &Database) -> bool {
        db.conn.query_row("PRAGMA foreign_keys", [], |row| row.get(0)).unwrap()
    }

    /// Whatever the SQLite library was compiled to default to. A note deleted for good
    /// relies on this to take its versions with it.
    #[test]
    fn every_connection_enforces_foreign_keys() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.db");
        let password = test_password();

        assert!(foreign_keys(&Database::open(&path, &password).unwrap()));
        assert!(foreign_keys(&Database::open_another(&path, &password).unwrap()));
        assert!(foreign_keys(&Database::in_memory(&password).unwrap()));
    }

    #[test]
    fn deleting_a_note_takes_its_versions_with_it() {
        let db = Database::in_memory(&test_password()).unwrap();
        db.conn.execute_batch(
            "PRAGMA foreign_keys = OFF;
             INSERT INTO notes (id, created_at, modified_at, content, tags, attachments, version)
                 VALUES ('n', '2026-01-01T00:00:00+00:00', '2026-01-01T00:00:00+00:00', 'c', 't', '[]', 1);",
        ).unwrap();
        // As a library without the compile-time default would start
        Database::enforce_foreign_keys(&db.conn).unwrap();
        let columns: Vec<String> = db.conn
            .prepare("SELECT name FROM pragma_table_info('note_versions') WHERE \"notnull\" = 1 AND dflt_value IS NULL")
            .unwrap()
            .query_map([], |row| row.get(0)).unwrap()
            .collect::<rusqlite::Result<_>>().unwrap();
        let values: Vec<String> = columns.iter()
            .map(|column| if column == "note_id" { "'n'".to_string() } else { "'1'".to_string() })
            .collect();
        db.conn.execute(
            &format!("INSERT INTO note_versions ({}) VALUES ({})", columns.join(", "), values.join(", ")),
            [],
        ).unwrap();

        db.conn.execute("DELETE FROM notes WHERE id = 'n'", []).unwrap();

        let left: i64 = db.conn.query_row("SELECT COUNT(*) FROM note_versions", [], |row| row.get(0)).unwrap();
        assert_eq!(left, 0);
    }

    #[test]
    fn test_in_memory_database() {
        let db = Database::in_memory(&test_password()).unwrap();
        assert!(!db.is_initialized().unwrap());
        assert_eq!(db.schema_version().unwrap(), 28);
        assert_eq!(db.count_notes(false).unwrap(), 0);
    }

    #[test]
    #[cfg(feature = "sqlcipher")]
    fn test_wrong_password() {
        let temp_dir = tempfile::tempdir().unwrap();
        let db_path = temp_dir.path().join("test.db");
        let password = test_password();

        // Create database with password
        {
            let _db = Database::open(&db_path, &password).unwrap();
        }

        // Try to open with wrong password - intentionally incorrect for test
        let result = Database::open(&db_path, "intentionally_wrong_password");
        assert!(result.is_err());
    }

    #[test]
    fn the_build_knows_whether_it_encrypts_files() {
        assert_eq!(Database::encrypts_files(), cfg!(feature = "sqlcipher"));
    }

    #[cfg(unix)]
    #[test]
    fn a_new_database_is_private_to_its_owner() {
        use std::os::unix::fs::PermissionsExt;
        let temp_dir = tempfile::tempdir().unwrap();
        let db_path = temp_dir.path().join("test.db");

        Database::open(&db_path, &test_password()).unwrap();

        let mode = std::fs::metadata(&db_path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[cfg(unix)]
    #[test]
    fn an_existing_database_with_loose_permissions_is_tightened() {
        use std::os::unix::fs::PermissionsExt;
        let temp_dir = tempfile::tempdir().unwrap();
        let db_path = temp_dir.path().join("test.db");
        Database::open(&db_path, &test_password()).unwrap();
        std::fs::set_permissions(&db_path, std::fs::Permissions::from_mode(0o644)).unwrap();

        Database::open(&db_path, &test_password()).unwrap();

        let mode = std::fs::metadata(&db_path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[test]
    fn test_database_persistence() {
        let temp_dir = tempfile::tempdir().unwrap();
        let db_path = temp_dir.path().join("test.db");
        let password = test_password();

        // Create and close database
        {
            let db = Database::open(&db_path, &password).unwrap();
            assert_eq!(db.schema_version().unwrap(), 28);
        }

        // Reopen and verify
        {
            let db = Database::open(&db_path, &password).unwrap();
            assert_eq!(db.schema_version().unwrap(), 28);
        }
    }
}
