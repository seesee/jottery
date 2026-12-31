//! Keeps two syncs of one vault apart, in this program and in another copy of it on the same
//! database. The lock is on a file beside the database, and the system lets go of it when the
//! program ends, however that happens.

use std::fs::{File, TryLockError};
use std::path::PathBuf;

use rusqlite::Connection;

/// Beside the database. It's empty, and stays there, as removing it could let two syncs lock two
/// files of the same name.
pub const LOCK_SUFFIX: &str = ".sync-lock";

/// Nobody else syncs this vault while this is kept.
pub struct Alone(Option<File>);

impl Drop for Alone {
    fn drop(&mut self) {
        // Closing the file would do, but for a program that is being started just then: until it
        // runs, it has the file open too
        if let Some(file) = &self.0 {
            let _ = file.unlock();
        }
    }
}

/// None if another sync has the lock. A database in memory has nobody else, and a disk that
/// knows no locks doesn't keep anybody from syncing: each step stores only what is still so, so
/// two at once would do work twice.
pub fn alone(conn: &Connection) -> Option<Alone> {
    let Some(path) = conn.path().filter(|path| !path.is_empty()) else {
        return Some(Alone(None));
    };
    let path = PathBuf::from(format!("{path}{LOCK_SUFFIX}"));
    let Ok(file) = File::options().create(true).truncate(false).write(true).open(path) else {
        return Some(Alone(None));
    };
    match file.try_lock() {
        Err(TryLockError::WouldBlock) => None,
        Err(TryLockError::Error(_)) => Some(Alone(None)),
        Ok(()) => Some(Alone(Some(file))),
    }
}
