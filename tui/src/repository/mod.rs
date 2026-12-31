//! Repository pattern for database access
//! Provides clean abstraction over database operations

mod change;
pub mod note;
pub mod note_version;
pub mod settings;
pub mod attachment;
pub mod sync;
pub mod encryption;
pub mod rekey;
mod restored;
pub mod saved_search;
pub mod sealed;
pub mod sealed_state;
pub mod sealed_work;

pub use change::{History, ServersSide, Settled};
pub use note::{NoteRepository, StoredNote};
pub use note_version::{NoteVersionRepository, NoteVersion, StoredVersion, VersionReason};
pub use settings::SettingsRepository;
pub use encryption::EncryptionRepository;
pub use saved_search::{SavedSearch, SavedSearchRepository, StoredSearch};

use anyhow::Result;
use rusqlite::{Connection, Transaction, TransactionBehavior};

/// Run `work` as one transaction, which is the caller's if it has one open.
///
/// It takes the database for writing from the start, so nothing that `work` reads can
/// change before it writes.
pub fn atomically<T>(conn: &Connection, work: impl FnOnce() -> Result<T>) -> Result<T> {
    if !conn.is_autocommit() {
        return work();
    }
    let transaction = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
    let done = work()?;
    transaction.commit()?;
    Ok(done)
}
