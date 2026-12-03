// Ported from SQLx: sqlx-sqlite/src/statement/unlock_notify.rs

use std::ffi::c_void;
use std::os::raw::c_int;
use std::slice;
use std::sync::{Condvar, Mutex};

use libsqlite3_sys::{SQLITE_OK, sqlite3, sqlite3_unlock_notify};

use crate::sqlite::SqliteError;

/// Waits for an unlock notification (<https://www.sqlite.org/unlock_notify.html>).
///
/// # Safety
///
/// `conn` must be an open connection used only by the calling thread.
pub unsafe fn wait(conn: *mut sqlite3) -> Result<(), SqliteError> {
    let notify = Notify::new();

    // SAFETY: the caller guarantees `conn` is valid. `notify` outlives the registration: SQLite
    // calls back at most once, either before returning or from the thread that releases the
    // lock, and this function does not return until then.
    let status = unsafe {
        sqlite3_unlock_notify(
            conn,
            Some(unlock_notify_cb),
            &notify as *const Notify as *mut Notify as *mut _,
        )
    };
    if status != SQLITE_OK {
        // SAFETY: as above.
        return Err(unsafe { SqliteError::new(conn) });
    }

    notify.wait();

    Ok(())
}

unsafe extern "C" fn unlock_notify_cb(ptr: *mut *mut c_void, len: c_int) {
    let ptr = ptr as *mut &Notify;
    // We don't have a choice; we can't panic and unwind into FFI here.
    // SAFETY: SQLite passes an array of `len` context pointers, each a `&Notify` registered by
    // `wait`, whose callers are still blocked waiting on them.
    let slice = unsafe { slice::from_raw_parts(ptr, usize::try_from(len).unwrap_or(0)) };

    for notify in slice {
        notify.fire();
    }
}

struct Notify {
    mutex: Mutex<bool>,
    condvar: Condvar,
}

impl Notify {
    fn new() -> Self {
        Self {
            mutex: Mutex::new(false),
            condvar: Condvar::new(),
        }
    }

    fn wait(&self) {
        // We only want to wait until the lock is available again.
        #[allow(let_underscore_lock)]
        let _ = self
            .condvar
            .wait_while(self.mutex.lock().unwrap(), |fired| !*fired)
            .unwrap();
    }

    fn fire(&self) {
        let mut lock = self.mutex.lock().unwrap();
        *lock = true;
        self.condvar.notify_one();
    }
}
