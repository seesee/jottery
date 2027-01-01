//! The disk under SQLite, with a test looking at each thing done to it before it's done. The
//! test can copy the files as they are then, which is what a program killed there leaves, or
//! have the disk refuse.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::{c_char, c_int, c_void, CStr};
use std::sync::{Mutex, Once};

use rusqlite::ffi;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Act {
    WriteJournal,
    WriteDatabase,
    Sync,
    DeleteJournal,
}

type Watcher = Box<dyn FnMut(Act) -> bool>;

thread_local! {
    static WATCHER: RefCell<Option<Watcher>> = const { RefCell::new(None) };
}

/// Show `watcher` all that SQLite does to a disk on this thread, until what this returns is
/// dropped. The disk refuses what it answers with false. Only databases that were opened
/// after `install` are watched.
pub fn watched(watcher: impl FnMut(Act) -> bool + 'static) -> Watch {
    WATCHER.with(|current| *current.borrow_mut() = Some(Box::new(watcher)));
    Watch
}

pub struct Watch;

impl Drop for Watch {
    fn drop(&mut self) {
        WATCHER.with(|current| *current.borrow_mut() = None);
    }
}

/// Taken out while it runs, so that it can use SQLite itself
fn allows(act: Act) -> bool {
    let Some(mut watcher) = WATCHER.with(|current| current.borrow_mut().take()) else {
        return true;
    };
    let allowed = watcher(act);
    WATCHER.with(|current| *current.borrow_mut() = Some(watcher));
    allowed
}

/// SQLite's own methods of a file, with some put in front. SQLite sees only the first field.
#[repr(C)]
struct Methods {
    ours: ffi::sqlite3_io_methods,
    theirs: *const ffi::sqlite3_io_methods,
    is_journal: bool,
}

unsafe fn methods<'a>(file: *mut ffi::sqlite3_file) -> &'a Methods {
    unsafe { &*(*file).pMethods.cast::<Methods>() }
}

unsafe extern "C" fn write(file: *mut ffi::sqlite3_file, data: *const c_void, length: c_int, at: i64) -> c_int {
    unsafe {
        let methods = methods(file);
        if !allows(if methods.is_journal { Act::WriteJournal } else { Act::WriteDatabase }) {
            return ffi::SQLITE_FULL;
        }
        (*methods.theirs).xWrite.unwrap()(file, data, length, at)
    }
}

unsafe extern "C" fn sync(file: *mut ffi::sqlite3_file, flags: c_int) -> c_int {
    unsafe {
        if !allows(Act::Sync) {
            return ffi::SQLITE_IOERR_FSYNC;
        }
        (*methods(file).theirs).xSync.unwrap()(file, flags)
    }
}

unsafe extern "C" fn open(
    vfs: *mut ffi::sqlite3_vfs,
    name: *const c_char,
    file: *mut ffi::sqlite3_file,
    flags: c_int,
    out: *mut c_int,
) -> c_int {
    unsafe {
        let real = real(vfs);
        let code = (*real).xOpen.unwrap()(real, name, file, flags, out);
        let theirs = (*file).pMethods;
        if code == ffi::SQLITE_OK && !theirs.is_null() {
            (*file).pMethods = in_front_of(theirs, flags & ffi::SQLITE_OPEN_MAIN_JOURNAL != 0);
        }
        code
    }
}

unsafe extern "C" fn delete(vfs: *mut ffi::sqlite3_vfs, name: *const c_char, sync: c_int) -> c_int {
    unsafe {
        if !allows(Act::DeleteJournal) {
            return ffi::SQLITE_IOERR_DELETE;
        }
        let real = real(vfs);
        (*real).xDelete.unwrap()(real, name, sync)
    }
}

unsafe fn real(vfs: *mut ffi::sqlite3_vfs) -> *mut ffi::sqlite3_vfs {
    unsafe { (*vfs).pAppData.cast() }
}

/// One of each is made and kept, as files of every thread use them
fn in_front_of(theirs: *const ffi::sqlite3_io_methods, is_journal: bool) -> *const ffi::sqlite3_io_methods {
    static MADE: Mutex<Option<HashMap<(usize, bool), usize>>> = Mutex::new(None);
    let mut made = MADE.lock().unwrap();
    let address = *made.get_or_insert_default().entry((theirs as usize, is_journal)).or_insert_with(|| {
        let mut ours = unsafe { std::ptr::read(theirs) };
        ours.xWrite = Some(write);
        ours.xSync = Some(sync);
        Box::into_raw(Box::new(Methods { ours, theirs, is_journal })) as usize
    });
    address as *const ffi::sqlite3_io_methods
}

/// From here on every database that this process opens goes through the above, which does
/// nothing on a thread without a watcher.
pub fn install() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| unsafe {
        assert_eq!(ffi::sqlite3_initialize(), ffi::SQLITE_OK);
        let real = ffi::sqlite3_vfs_find(std::ptr::null());
        let mut ours = std::ptr::read(real);
        const NAME: &CStr = c"watched";
        ours.zName = NAME.as_ptr();
        ours.pNext = std::ptr::null_mut();
        ours.pAppData = real.cast();
        ours.xOpen = Some(open);
        ours.xDelete = Some(delete);
        assert_eq!(ffi::sqlite3_vfs_register(Box::into_raw(Box::new(ours)), 1), ffi::SQLITE_OK);
    });
}
