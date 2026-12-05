//! A thin safe layer over the dozen SQLite C functions the store needs.
//!
//! The C library is the SQLCipher amalgamation compiled by `build.rs`. Everything unsafe stays in this module.

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::path::Path;
use std::ptr;
use std::sync::OnceLock;

use crate::StoreError;

#[repr(C)]
struct Sqlite3 {
    _opaque: [u8; 0],
}

#[repr(C)]
struct Sqlite3Stmt {
    _opaque: [u8; 0],
}

type Destructor = isize;

const SQLITE_OK: c_int = 0;
const SQLITE_ROW: c_int = 100;
const SQLITE_DONE: c_int = 101;
pub(crate) const SQLITE_ERROR: c_int = 1;
pub(crate) const SQLITE_CORRUPT: c_int = 11;
pub(crate) const SQLITE_NOTADB: c_int = 26;
const SQLITE_NULL: c_int = 5;
const SQLITE_OPEN_READWRITE: c_int = 0x0000_0002;
const SQLITE_OPEN_CREATE: c_int = 0x0000_0004;
const SQLITE_OPEN_FULLMUTEX: c_int = 0x0001_0000;
/// SQLITE_TRANSIENT: SQLite copies the bound value before the bind call returns.
const SQLITE_TRANSIENT: Destructor = -1;

unsafe extern "C" {
    fn sqlite3_initialize() -> c_int;
    fn sqlite3_open_v2(
        filename: *const c_char,
        db: *mut *mut Sqlite3,
        flags: c_int,
        vfs: *const c_char,
    ) -> c_int;
    fn sqlite3_close_v2(db: *mut Sqlite3) -> c_int;
    fn sqlite3_exec(
        db: *mut Sqlite3,
        sql: *const c_char,
        callback: *const c_void,
        arg: *mut c_void,
        errmsg: *mut *mut c_char,
    ) -> c_int;
    fn sqlite3_key_v2(
        db: *mut Sqlite3,
        schema: *const c_char,
        key: *const c_void,
        bytes: c_int,
    ) -> c_int;
    #[cfg(test)]
    fn sqlite3_trace_v2(
        db: *mut Sqlite3,
        mask: u32,
        callback: Option<unsafe extern "C" fn(u32, *mut c_void, *mut c_void, *mut c_void) -> c_int>,
        context: *mut c_void,
    ) -> c_int;
    fn sqlite3_errmsg(db: *mut Sqlite3) -> *const c_char;
    fn sqlite3_extended_errcode(db: *mut Sqlite3) -> c_int;
    fn sqlite3_prepare_v2(
        db: *mut Sqlite3,
        sql: *const c_char,
        bytes: c_int,
        stmt: *mut *mut Sqlite3Stmt,
        tail: *mut *const c_char,
    ) -> c_int;
    fn sqlite3_bind_text(
        stmt: *mut Sqlite3Stmt,
        index: c_int,
        text: *const c_char,
        bytes: c_int,
        d: Destructor,
    ) -> c_int;
    fn sqlite3_bind_int64(stmt: *mut Sqlite3Stmt, index: c_int, value: i64) -> c_int;
    fn sqlite3_bind_null(stmt: *mut Sqlite3Stmt, index: c_int) -> c_int;
    fn sqlite3_step(stmt: *mut Sqlite3Stmt) -> c_int;
    fn sqlite3_column_type(stmt: *mut Sqlite3Stmt, column: c_int) -> c_int;
    fn sqlite3_column_int64(stmt: *mut Sqlite3Stmt, column: c_int) -> i64;
    fn sqlite3_column_text(stmt: *mut Sqlite3Stmt, column: c_int) -> *const u8;
    #[cfg(test)]
    fn sqlite3_column_blob(stmt: *mut Sqlite3Stmt, column: c_int) -> *const c_void;
    fn sqlite3_column_bytes(stmt: *mut Sqlite3Stmt, column: c_int) -> c_int;
    fn sqlite3_finalize(stmt: *mut Sqlite3Stmt) -> c_int;
    fn sqlite3_changes64(db: *mut Sqlite3) -> i64;
}

/// How to open the file.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum OpenMode {
    /// The file must already exist.
    Existing,
    /// Create the file when it is missing.
    Create,
}

/// An open database handle. Closed on drop.
pub(crate) struct Connection {
    db: *mut Sqlite3,
}

// SAFETY: the library is built with SQLITE_THREADSAFE=1 and the handle opened with SQLITE_OPEN_FULLMUTEX
// (serialized mode), so the handle may move between threads. Statements never outlive the `&self` borrow
// that made them, so no statement crosses threads apart from its connection. `Connection` is not `Sync`.
unsafe impl Send for Connection {}

impl Connection {
    pub(crate) fn open(path: &Path, mode: OpenMode) -> Result<Self, StoreError> {
        let name = path.to_str().ok_or(StoreError::PathNotUtf8)?;
        let name = CString::new(name).map_err(|_| StoreError::PathNotUtf8)?;
        // SQLCipher's SQLITE_EXTRA_INIT hook runs after SQLite publishes its own initialized flag. Another
        // first open can otherwise skip that hook and key a database before its crypto provider is ready.
        // Wait for the *whole* call once, before any connection exists; later database operations stay parallel.
        // This crate never calls sqlite3_shutdown, so initialization lasts for the process lifetime.
        static INITIALIZED: OnceLock<c_int> = OnceLock::new();
        // SAFETY: SQLite initialization takes no pointers; the guard admits exactly one caller and keeps its
        // return code. All SQLite handles in this crate are created below, after the guard has completed.
        let initialized = *INITIALIZED.get_or_init(|| unsafe { sqlite3_initialize() });
        if initialized != SQLITE_OK {
            return Err(StoreError::Sqlite {
                code: initialized,
                message: "SQLCipher initialization failed".into(),
            });
        }
        let mut flags = SQLITE_OPEN_READWRITE | SQLITE_OPEN_FULLMUTEX;
        if mode == OpenMode::Create {
            flags |= SQLITE_OPEN_CREATE;
        }
        let mut db = ptr::null_mut();
        // SAFETY: `name` is a NUL-terminated string alive for the call, `db` is a valid out pointer, the default
        // VFS is requested with a null name.
        let rc = unsafe { sqlite3_open_v2(name.as_ptr(), &mut db, flags, ptr::null()) };
        // SQLite hands out a handle even when opening fails (except when out of memory); it must be closed.
        let connection = Connection { db };
        if rc != SQLITE_OK {
            return Err(if db.is_null() {
                StoreError::Sqlite {
                    code: rc,
                    message: "out of memory".into(),
                }
            } else {
                connection.error(rc)
            });
        }
        Ok(connection)
    }

    /// The error SQLite recorded for the last call on this handle.
    fn error(&self, rc: c_int) -> StoreError {
        // SAFETY: `self.db` is a live handle; sqlite3_errmsg returns a NUL-terminated UTF-8 string owned by
        // SQLite that stays valid until the next call on the handle, and it is copied out at once.
        let (code, message) = unsafe {
            let code = sqlite3_extended_errcode(self.db);
            let message = CStr::from_ptr(sqlite3_errmsg(self.db))
                .to_string_lossy()
                .into_owned();
            (if code == 0 { rc } else { code }, message)
        };
        StoreError::Sqlite { code, message }
    }

    /// Runs one or more statements without parameters, discarding any rows.
    pub(crate) fn exec(&self, sql: &str) -> Result<(), StoreError> {
        let sql = CString::new(sql).map_err(|_| StoreError::Sqlite {
            code: 0,
            message: "NUL in SQL".into(),
        })?;
        // SAFETY: `self.db` is live, `sql` is NUL-terminated and outlives the call; no callback and no error
        // string out pointer (the message is read with sqlite3_errmsg instead).
        let rc = unsafe {
            sqlite3_exec(
                self.db,
                sql.as_ptr(),
                ptr::null(),
                ptr::null_mut(),
                ptr::null_mut(),
            )
        };
        if rc != SQLITE_OK {
            return Err(self.error(rc));
        }
        Ok(())
    }

    /// Gives SQLCipher the key of the main database with sqlite3_key_v2, then overwrites `key`. Unlike
    /// `PRAGMA key`, the key never passes through the SQL parser, which leaves copies of its tokens behind.
    pub(crate) fn key(&self, mut key: Vec<u8>) -> Result<(), StoreError> {
        let len = c_int::try_from(key.len()).map_err(|_| StoreError::TooLong)?;
        // SAFETY: `self.db` is live, the schema name is a NUL-terminated literal, `key` points at `len` readable
        // bytes; SQLCipher copies them into its own (wiped on free) memory before returning.
        let rc = unsafe { sqlite3_key_v2(self.db, c"main".as_ptr(), key.as_ptr().cast(), len) };
        wipe(&mut key);
        if rc != SQLITE_OK {
            return Err(self.error(rc));
        }
        Ok(())
    }

    pub(crate) fn prepare(&self, sql: &str) -> Result<Statement<'_>, StoreError> {
        let len = c_int::try_from(sql.len()).map_err(|_| StoreError::TooLong)?;
        let mut stmt = ptr::null_mut();
        // SAFETY: `self.db` is live, `sql` points at `len` readable bytes (no NUL needed when the length is
        // given), `stmt` is a valid out pointer, the tail is not wanted.
        let rc = unsafe {
            sqlite3_prepare_v2(
                self.db,
                sql.as_ptr().cast(),
                len,
                &mut stmt,
                ptr::null_mut(),
            )
        };
        if rc != SQLITE_OK {
            return Err(self.error(rc));
        }
        if stmt.is_null() {
            return Err(StoreError::Sqlite {
                code: 0,
                message: "empty statement".into(),
            });
        }
        Ok(Statement {
            connection: self,
            stmt,
        })
    }

    /// Rows changed by the last INSERT, UPDATE or DELETE on this handle.
    pub(crate) fn changes(&self) -> u64 {
        // SAFETY: `self.db` is a live handle.
        let n = unsafe { sqlite3_changes64(self.db) };
        u64::try_from(n).unwrap_or(0)
    }
}

#[cfg(test)]
impl Connection {
    /// Collects the SQL text of every statement run on this handle into `sink` (SQLITE_TRACE_STMT). `sink` must
    /// outlive the connection or [`Connection::untrace`] be called first.
    pub(crate) fn trace(&self, sink: &mut Vec<String>) {
        unsafe extern "C" fn collect(
            _kind: u32,
            context: *mut c_void,
            _stmt: *mut c_void,
            sql: *mut c_void,
        ) -> c_int {
            // SAFETY: `context` is the `Vec<String>` given to `trace`, alive while tracing; for SQLITE_TRACE_STMT
            // the last argument is the NUL-terminated SQL text.
            unsafe {
                let sink = &mut *context.cast::<Vec<String>>();
                sink.push(
                    CStr::from_ptr(sql.cast::<c_char>())
                        .to_string_lossy()
                        .into_owned(),
                );
            }
            0
        }
        // SAFETY: `self.db` is live; the callback matches the C signature; the context pointer stays valid while
        // tracing (see above).
        unsafe { sqlite3_trace_v2(self.db, 0x01, Some(collect), ptr::from_mut(sink).cast()) };
    }

    pub(crate) fn untrace(&self) {
        // SAFETY: `self.db` is live; a zero mask and no callback turn tracing off.
        unsafe { sqlite3_trace_v2(self.db, 0, None, ptr::null_mut()) };
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        if !self.db.is_null() {
            // SAFETY: the handle is live and every statement made from it has been finalized (statements borrow
            // the connection); close_v2 also copes with any that were not.
            unsafe { sqlite3_close_v2(self.db) };
        }
    }
}

/// Step result.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Step {
    Row,
    Done,
}

/// A prepared statement, finalized on drop.
pub(crate) struct Statement<'c> {
    connection: &'c Connection,
    stmt: *mut Sqlite3Stmt,
}

impl Statement<'_> {
    fn check(&self, rc: c_int) -> Result<(), StoreError> {
        if rc == SQLITE_OK {
            Ok(())
        } else {
            Err(self.connection.error(rc))
        }
    }

    /// Binds text to the 1-based parameter `index`.
    pub(crate) fn bind_text(&mut self, index: i32, text: &str) -> Result<(), StoreError> {
        let len = c_int::try_from(text.len()).map_err(|_| StoreError::TooLong)?;
        // SAFETY: `self.stmt` is live, `text` points at `len` bytes of UTF-8; SQLITE_TRANSIENT makes SQLite copy
        // them before returning, so the borrow may end afterwards.
        let rc = unsafe {
            sqlite3_bind_text(
                self.stmt,
                index,
                text.as_ptr().cast(),
                len,
                SQLITE_TRANSIENT,
            )
        };
        self.check(rc)
    }

    pub(crate) fn bind_int64(&mut self, index: i32, value: i64) -> Result<(), StoreError> {
        // SAFETY: `self.stmt` is a live statement.
        let rc = unsafe { sqlite3_bind_int64(self.stmt, index, value) };
        self.check(rc)
    }

    pub(crate) fn bind_null(&mut self, index: i32) -> Result<(), StoreError> {
        // SAFETY: `self.stmt` is a live statement.
        let rc = unsafe { sqlite3_bind_null(self.stmt, index) };
        self.check(rc)
    }

    pub(crate) fn step(&mut self) -> Result<Step, StoreError> {
        // SAFETY: `self.stmt` is a live statement whose bound text SQLite owns (SQLITE_TRANSIENT).
        match unsafe { sqlite3_step(self.stmt) } {
            SQLITE_ROW => Ok(Step::Row),
            SQLITE_DONE => Ok(Step::Done),
            rc => Err(self.connection.error(rc)),
        }
    }

    /// Steps until the statement is done.
    pub(crate) fn run(&mut self) -> Result<(), StoreError> {
        while self.step()? == Step::Row {}
        Ok(())
    }

    // The column readers below are only called after `step` returned `Row`, with an index inside the result.

    pub(crate) fn column_int64(&self, column: i32) -> i64 {
        // SAFETY: `self.stmt` is live and positioned on a row.
        unsafe { sqlite3_column_int64(self.stmt, column) }
    }

    pub(crate) fn column_is_null(&self, column: i32) -> bool {
        // SAFETY: `self.stmt` is live and positioned on a row.
        unsafe { sqlite3_column_type(self.stmt, column) == SQLITE_NULL }
    }

    pub(crate) fn column_text(&self, column: i32) -> String {
        // SAFETY: `self.stmt` is live and positioned on a row. column_text is called before column_bytes, as the
        // SQLite documentation asks, so the length is that of the UTF-8 text; the pointer stays valid until the
        // next step or finalize, and the bytes are copied out at once. A null pointer means NULL or no memory.
        unsafe {
            let text = sqlite3_column_text(self.stmt, column);
            if text.is_null() {
                return String::new();
            }
            let len = usize::try_from(sqlite3_column_bytes(self.stmt, column)).unwrap_or(0);
            String::from_utf8_lossy(std::slice::from_raw_parts(text, len)).into_owned()
        }
    }

    #[cfg(test)]
    pub(crate) fn column_blob(&self, column: i32) -> Vec<u8> {
        // SAFETY: as in `column_text`, with column_blob before column_bytes.
        unsafe {
            let blob = sqlite3_column_blob(self.stmt, column);
            if blob.is_null() {
                return Vec::new();
            }
            let len = usize::try_from(sqlite3_column_bytes(self.stmt, column)).unwrap_or(0);
            std::slice::from_raw_parts(blob.cast::<u8>(), len).to_vec()
        }
    }
}

impl Drop for Statement<'_> {
    fn drop(&mut self) {
        // SAFETY: `self.stmt` is live and finalized exactly once, here.
        unsafe { sqlite3_finalize(self.stmt) };
    }
}

/// Overwrites a buffer that held a secret, in a way the optimizer keeps.
pub(crate) fn wipe(buffer: &mut [u8]) {
    for byte in buffer.iter_mut() {
        // SAFETY: `byte` is a valid, aligned, exclusive reference.
        unsafe { ptr::write_volatile(byte, 0) };
    }
    std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
}
