//! Repository pattern for database access
//! Provides clean abstraction over database operations

pub mod account_answers;
mod change;
pub mod joining;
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
pub mod sealed_key;
pub mod sealed_move;
pub mod sealed_state;
pub mod sealed_work;

pub use change::{History, ServersSide, Settled};
pub(crate) use change::has_same_contents;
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
    #[cfg(test)]
    if let Some(act) = AFTER_COMMIT.with(|after| after.borrow_mut().take()) {
        act(conn);
    }
    Ok(done)
}

/// Whether an error says that something is wrong with the database, and not with what was to be read or stored. Within a
/// transaction it has to be given back: SQLite may have ended that, and what is stored after it is stored on its own.
pub fn is_about_the_database(error: &anyhow::Error) -> bool {
    use rusqlite::ErrorCode as C;
    error.chain().filter_map(|cause| cause.downcast_ref::<rusqlite::Error>()).any(|error| {
        matches!(
            error.sqlite_error_code(),
            Some(
                C::DatabaseBusy | C::DatabaseLocked | C::DiskFull | C::SystemIoFailure | C::CannotOpen | C::ReadOnly
                    | C::OutOfMemory | C::DatabaseCorrupt | C::NotADatabase | C::PermissionDenied | C::OperationInterrupted
                    | C::FileLockingProtocolFailed
            )
        )
    })
}

#[cfg(test)]
type AfterCommit = Box<dyn FnOnce(&Connection)>;

#[cfg(test)]
thread_local! {
    /// What a test does once, right after the next transaction, as another copy of the program could
    pub static AFTER_COMMIT: std::cell::RefCell<Option<AfterCommit>> = const { std::cell::RefCell::new(None) };
}
