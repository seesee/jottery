//! Keeps two sealed syncs of one vault apart, and a device from joining while any sync runs, in
//! this program and in another copy of it on the same database. The lock is on a file beside the
//! database, and the system lets go of it when the program ends, however that happens. Another such
//! file says whether any copy has a note open.

use std::fs::{File, TryLockError};
use std::path::PathBuf;

use rusqlite::Connection;

/// Beside the database. It's empty, and stays there, as removing it could let two syncs lock two
/// files of the same name.
pub const LOCK_SUFFIX: &str = ".sync-lock";
/// The same for `while_a_note_is_open`
pub const NOTE_LOCK_SUFFIX: &str = ".note-lock";

/// The lock is held while this is kept.
pub struct SyncLock(Option<File>);

impl Drop for SyncLock {
    fn drop(&mut self) {
        // Closing the file would do, but for a program that is being started just then: until it
        // runs, it has the file open too
        if let Some(file) = &self.0 {
            let _ = file.unlock();
        }
    }
}

/// For a sealed sync, or for joining. None if another sync has the lock. A database in memory has
/// nobody else, and a disk that knows no locks doesn't keep anybody from syncing: each step stores
/// only what is still so, so two at once would do work twice.
pub fn alone(conn: &Connection) -> Option<SyncLock> {
    lock_with(conn, LOCK_SUFFIX, File::try_lock)
}

/// For whatever stores an answer of version 1. Those never kept each other out, and still don't.
/// None if the device is joining, or a sealed sync runs.
pub fn beside_others(conn: &Connection) -> Option<SyncLock> {
    lock_with(conn, LOCK_SUFFIX, File::try_lock_shared)
}

/// For as long as this copy of the program has a note open, whose text may show files that a sync
/// would remove. None if another copy is removing some just now.
pub fn while_a_note_is_open(conn: &Connection) -> Option<SyncLock> {
    lock_with(conn, NOTE_LOCK_SUFFIX, File::try_lock_shared)
}

/// For removing files that nothing stored names. None if a copy of the program, this one too, has a
/// note open.
pub fn while_no_note_is_open(conn: &Connection) -> Option<SyncLock> {
    lock_with(conn, NOTE_LOCK_SUFFIX, File::try_lock)
}

fn lock_with(conn: &Connection, suffix: &str, take: fn(&File) -> Result<(), TryLockError>) -> Option<SyncLock> {
    let Some(path) = conn.path().filter(|path| !path.is_empty()) else {
        return Some(SyncLock(None));
    };
    let path = PathBuf::from(format!("{path}{suffix}"));
    let Ok(file) = File::options().create(true).truncate(false).write(true).open(path) else {
        return Some(SyncLock(None));
    };
    match take(&file) {
        Err(TryLockError::WouldBlock) => None,
        Err(TryLockError::Error(_)) => Some(SyncLock(None)),
        Ok(()) => Some(SyncLock(Some(file))),
    }
}
