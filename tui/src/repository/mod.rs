//! Repository pattern for database access
//! Provides clean abstraction over database operations

pub mod note;
pub mod note_version;
pub mod settings;
pub mod attachment;
pub mod sync;
pub mod encryption;
pub mod rekey;
pub mod saved_search;
pub mod sealed;

pub use note::NoteRepository;
pub use note_version::{NoteVersionRepository, NoteVersion, VersionReason};
pub use settings::SettingsRepository;
pub use encryption::EncryptionRepository;
pub use saved_search::{SavedSearch, SavedSearchRepository};

use anyhow::Result;
use rusqlite::Connection;

/// Run `work` as one transaction, which is the caller's if it has one open.
fn atomically(conn: &Connection, work: impl FnOnce() -> Result<()>) -> Result<()> {
    if !conn.is_autocommit() {
        return work();
    }
    let transaction = conn.unchecked_transaction()?;
    work()?;
    transaction.commit()?;
    Ok(())
}
