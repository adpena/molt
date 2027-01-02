//! Intrinsics for the `sqlite3` stdlib module.
//!
//! Implements a CPython-compatible DB-API 2.0 driver on top of `rusqlite`,
//! gated behind the `sqlite` Cargo feature so that builds that do not need
//! SQLite (or that target environments where `rusqlite` cannot link) can
//! omit the dependency entirely.
//!
//! ## Architecture
//!
//! One RuntimeState-owned handle table encodes the connection/cursor state machine:
//!
//! * `connections` maps an `i64` connection handle to a `ConnectionState`
//!   that wraps a `rusqlite::Connection` plus DB-API metadata (autocommit,
//!   pending transaction flag, total_changes baseline).
//! * `cursors` maps an `i64` cursor handle to a `CursorState` that holds a
//!   reference to its parent connection by handle id, the buffered result
//!   set produced by the last `execute*` call, and the latest values for
//!   `description`, `rowcount`, and `lastrowid`.
//!
//! Results are buffered eagerly: `execute` runs the statement to completion,
//! materializes every row as a `Vec<MoltValue>`, and stashes it in the
//! cursor.  This keeps the lifetime story simple (no borrowed `Statement`
//! or `Rows` outliving its connection) and matches the typical usage of
//! the CPython driver — pysqlite also implements `description`/`rowcount`
//! via the same eager-buffering strategy.
//!
//! All Python-visible errors are raised as `RuntimeError` with a descriptive
//! prefix.  The Python-side `sqlite3/__init__.py` translates the prefixes
//! into the proper DB-API exception subclasses (`OperationalError`,
//! `IntegrityError`, `ProgrammingError`, …).

#![cfg(feature = "sqlite")]

use crate::BuiltinExc;
use crate::{
    MoltObject, PyToken, TYPE_ID_BYTES, TYPE_ID_LIST, TYPE_ID_TUPLE, alloc_bytes, alloc_list,
    alloc_string, alloc_tuple, bytes_data, bytes_len, dec_ref_bits, obj_from_bits, object_type_id,
    raise_exception, string_obj_to_owned, to_i64,
};
use molt_db::{SqliteConn, SqliteOpenMode, rusqlite};
use rusqlite::ErrorCode;
use rusqlite::ffi;
use rusqlite::types::{Value as SqlValue, ValueRef};
use std::collections::HashMap;
use std::ffi::{c_char, c_int};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Mutex, OnceLock};

// ---------------------------------------------------------------------------
// State containers
// ---------------------------------------------------------------------------

fn next_conn_id(_py: &PyToken<'_>) -> i64 {
    sqlite_state(_py)
        .next_conn_id
        .fetch_add(1, Ordering::Relaxed)
}

fn next_cursor_id(_py: &PyToken<'_>) -> i64 {
    sqlite_state(_py)
        .next_cursor_id
        .fetch_add(1, Ordering::Relaxed)
}

/// One row materialized from the SQLite result set, parameterized over
/// the storage type used for column values (typically `MoltValue`).
type MaterializedRow = Vec<MoltValue>;

/// Owned representation of a single column value returned by SQLite.
///
/// Decoupling from the runtime's NaN-boxed bits gives us a stable, lifetime-
/// free storage for buffered rows without juggling refcounts on the hot path.
/// The value is converted to runtime bits at fetch time inside the GIL.
#[derive(Clone, Debug)]
enum MoltValue {
    Null,
    Integer(i64),
    Real(f64),
    Text(String),
    Blob(Vec<u8>),
}

struct ConnectionState {
    conn: SqliteConn,
    /// Mirrors CPython's default isolation_level="" semantics: an implicit
    /// transaction is opened on the first DML statement after a commit/
    /// rollback and closed on `commit()` / `rollback()` / `close()`.
    in_transaction: bool,
    /// Snapshot of `connection.total_changes()` at connection open time.
    /// Used by Connection.total_changes to subtract the open-time baseline
    /// so the property reports per-connection-lifetime changes, matching
    /// CPython's sqlite3.Connection.total_changes semantics.
    last_total_changes: i64,
    closed: bool,
}

struct CursorState {
    /// Parent connection handle id.  We keep an id (not a reference) so the
    /// borrow checker stays out of our way; lookups go through the
    /// RuntimeState-owned `connections` map on each call.
    conn_id: i64,
    rows: Vec<MaterializedRow>,
    /// Index into `rows` of the next row to be returned by `fetchone` /
    /// `fetchmany`.
    cursor_pos: usize,
    /// Column metadata captured from the most recent statement.  Stored as
    /// `(name, type_code, display_size, internal_size, precision, scale, null_ok)`
    /// using DB-API 2.0 7-tuples.  We only fill the column name; everything
    /// else is `None`, matching CPython's pysqlite.
    description: Option<Vec<String>>,
    rowcount: i64,
    lastrowid: Option<i64>,
    closed: bool,
    /// Index of the next row in a `fetchall`/`fetchmany` iteration relative
    /// to `arraysize`.  Currently unused beyond `fetchmany(size)` parameter.
    arraysize: i64,
}

struct SqliteRuntimeState {
    next_conn_id: AtomicI64,
    next_cursor_id: AtomicI64,
    connections: Mutex<HashMap<i64, ConnectionState>>,
    cursors: Mutex<HashMap<i64, CursorState>>,
}

impl SqliteRuntimeState {
    fn new() -> Self {
        Self {
            next_conn_id: AtomicI64::new(1),
            next_cursor_id: AtomicI64::new(1),
            connections: Mutex::new(HashMap::new()),
            cursors: Mutex::new(HashMap::new()),
        }
    }

    fn clear(&self) {
        self.cursors.lock().unwrap().clear();
        self.connections.lock().unwrap().clear();
    }
}

unsafe extern "C" fn sqlite_runtime_state_init() -> *mut u8 {
    Box::into_raw(Box::new(SqliteRuntimeState::new())) as *mut u8
}

unsafe extern "C" fn sqlite_runtime_state_clear(__context: u64, ptr: *mut u8) {
    let _py = unsafe { crate::PyToken::from_attached_context(__context) };

    if ptr.is_null() {
        return;
    }
    unsafe {
        (&*(ptr as *const SqliteRuntimeState)).clear();
    }
}

unsafe extern "C" fn sqlite_runtime_state_drop(ptr: *mut u8) {
    if ptr.is_null() {
        return;
    }
    unsafe {
        drop(Box::from_raw(ptr as *mut SqliteRuntimeState));
    }
}

fn sqlite_state(_py: &PyToken<'_>) -> &'static SqliteRuntimeState {
    let ptr = crate::state::runtime_extension_state_get_or_init(
        crate::state::runtime_state::runtime_state(_py),
        b"molt-runtime/sqlite3/v1",
        sqlite_runtime_state_init,
        sqlite_runtime_state_clear,
        sqlite_runtime_state_drop,
    );
    assert!(
        !ptr.is_null(),
        "molt sqlite runtime state initialization failed"
    );
    unsafe { &*(ptr as *const SqliteRuntimeState) }
}

// ---------------------------------------------------------------------------
// Host files
// ---------------------------------------------------------------------------

/// The functions of the host VFS that take a path. Every host VFS of SQLite has
/// these same four.
struct HostFiles {
    /// The address of the VFS that a name without `vfs=` selects.
    default: usize,
    open: unsafe extern "C" fn(
        *mut ffi::sqlite3_vfs,
        *const c_char,
        *mut ffi::sqlite3_file,
        c_int,
        *mut c_int,
    ) -> c_int,
    delete: unsafe extern "C" fn(*mut ffi::sqlite3_vfs, *const c_char, c_int) -> c_int,
    access: unsafe extern "C" fn(*mut ffi::sqlite3_vfs, *const c_char, c_int, *mut c_int) -> c_int,
    full_path:
        unsafe extern "C" fn(*mut ffi::sqlite3_vfs, *const c_char, c_int, *mut c_char) -> c_int,
}

static HOST_FILES: OnceLock<HostFiles> = OnceLock::new();

// The grants of the program, which never change after its start. SQLite calls a
// VFS also from its own sort threads, while the thread that holds the runtime
// lock waits for them. So these functions read the grants here and take no lock.
static READ_GRANTED: AtomicBool = AtomicBool::new(false);
static WRITE_GRANTED: AtomicBool = AtomicBool::new(false);

// A refusal is an extended code of `SQLITE_AUTH`. SQLite carries it from each of
// its threads to the caller. Nothing else gives these codes.
const REFUSED_READ: c_int = ffi::SQLITE_AUTH | (2 << 8);
const REFUSED_WRITE: c_int = ffi::SQLITE_AUTH | (3 << 8);

/// Put the file permission of the program before the functions through which
/// SQLite reaches a host path: a database, `ATTACH`, `VACUUM INTO`, a `file:`
/// URI, a journal, a temporary file or a directory in a pragma.
///
/// A URI can select any registered VFS by name, so each one that opens host
/// files gets the check. `memdb` opens none.
fn guard_host_files(py: &PyToken<'_>) {
    READ_GRANTED.store(
        crate::has_capability(py, crate::CapabilityId::FsRead),
        Ordering::Relaxed,
    );
    WRITE_GRANTED.store(
        crate::has_capability(py, crate::CapabilityId::FsWrite),
        Ordering::Relaxed,
    );
    HOST_FILES.get_or_init(|| {
        // SAFETY: SQLite owns each object of its VFS list for the whole process.
        // The list changes only through register and unregister, and an object is
        // written only while it is not registered. `connect` alone opens a
        // connection in this process and it waits here, so none is open yet.
        unsafe {
            let default = ffi::sqlite3_vfs_find(std::ptr::null());
            let host = HostFiles {
                default: default as usize,
                open: (*default).xOpen.expect("the host VFS opens files"),
                delete: (*default).xDelete.expect("the host VFS deletes files"),
                access: (*default).xAccess.expect("the host VFS tests paths"),
                full_path: (*default).xFullPathname.expect("the host VFS names paths"),
            };
            let mut registered = Vec::new();
            let mut next = default;
            while !next.is_null() {
                registered.push(next);
                next = (*next).pNext;
            }
            // Register in reverse, each one first, so the order stays.
            for vfs in registered.into_iter().rev() {
                ffi::sqlite3_vfs_unregister(vfs);
                if std::ffi::CStr::from_ptr((*vfs).zName) != c"memdb" {
                    assert!(
                        (*vfs)
                            .xOpen
                            .is_some_and(|other| std::ptr::fn_addr_eq(other, host.open))
                            && (*vfs)
                                .xDelete
                                .is_some_and(|other| std::ptr::fn_addr_eq(other, host.delete))
                            && (*vfs)
                                .xAccess
                                .is_some_and(|other| std::ptr::fn_addr_eq(other, host.access))
                            && (*vfs)
                                .xFullPathname
                                .is_some_and(|other| std::ptr::fn_addr_eq(other, host.full_path)),
                        "a VFS of SQLite reaches host files through a second function"
                    );
                    (*vfs).xOpen = Some(open_host_file);
                    (*vfs).xDelete = Some(delete_host_file);
                    (*vfs).xAccess = Some(test_host_path);
                    (*vfs).xFullPathname = Some(name_host_path);
                }
                assert_eq!(ffi::sqlite3_vfs_register(vfs, 1), ffi::SQLITE_OK);
            }
            host
        }
    });
}

fn host_files() -> &'static HostFiles {
    HOST_FILES
        .get()
        .expect("the guard holds the host functions")
}

unsafe extern "C" fn open_host_file(
    vfs: *mut ffi::sqlite3_vfs,
    name: *const c_char,
    file: *mut ffi::sqlite3_file,
    flags: c_int,
    out_flags: *mut c_int,
) -> c_int {
    let host = host_files();
    // The default VFS locks a file that it reads without a change on the host.
    // Another one can make a lock file or a lock directory.
    let reads_only = flags & ffi::SQLITE_OPEN_READONLY != 0 && vfs as usize == host.default;
    let read = READ_GRANTED.load(Ordering::Relaxed);
    let refused = if reads_only && !read {
        REFUSED_READ
    } else if !reads_only && !(read && WRITE_GRANTED.load(Ordering::Relaxed)) {
        REFUSED_WRITE
    } else {
        return unsafe { (host.open)(vfs, name, file, flags, out_flags) };
    };
    unsafe { (*file).pMethods = std::ptr::null() };
    refused
}

/// Recovery deletes a journal also for a connection that only reads.
unsafe extern "C" fn delete_host_file(
    vfs: *mut ffi::sqlite3_vfs,
    name: *const c_char,
    sync_directory: c_int,
) -> c_int {
    if !WRITE_GRANTED.load(Ordering::Relaxed) {
        return REFUSED_WRITE;
    }
    unsafe { (host_files().delete)(vfs, name, sync_directory) }
}

unsafe extern "C" fn test_host_path(
    vfs: *mut ffi::sqlite3_vfs,
    name: *const c_char,
    flags: c_int,
    result: *mut c_int,
) -> c_int {
    if !READ_GRANTED.load(Ordering::Relaxed) {
        return REFUSED_READ;
    }
    unsafe { (host_files().access)(vfs, name, flags, result) }
}

/// SQLite follows the links of a path before it opens the path. Without the
/// permission the name stays as it is, and the open gives the refusal.
unsafe extern "C" fn name_host_path(
    vfs: *mut ffi::sqlite3_vfs,
    name: *const c_char,
    size: c_int,
    out: *mut c_char,
) -> c_int {
    if READ_GRANTED.load(Ordering::Relaxed) {
        return unsafe { (host_files().full_path)(vfs, name, size, out) };
    }
    // SAFETY: SQLite gives a C string and a buffer of `size` bytes.
    unsafe {
        let name = std::ffi::CStr::from_ptr(name).to_bytes_with_nul();
        if name.len() > size as usize {
            return ffi::SQLITE_CANTOPEN;
        }
        std::ptr::copy_nonoverlapping(name.as_ptr().cast(), out, name.len());
    }
    ffi::SQLITE_OK
}

/// Raise the `PermissionError` of a host path that the program may not reach.
fn raise_refused_path(py: &PyToken<'_>, err: &rusqlite::Error) -> Option<u64> {
    let operation = match err.sqlite_extended_error_code()? {
        REFUSED_READ => crate::OperationId::IoOpenRead,
        REFUSED_WRITE => crate::OperationId::IoOpenReadwrite,
        _ => return None,
    };
    crate::require_operation::<u64>(py, operation, crate::audit::AuditArgs::None).err()
}

// ---------------------------------------------------------------------------
// Error translation
// ---------------------------------------------------------------------------

/// Map a `rusqlite::Error` to the (exception_kind, message) pair raised on
/// the Python side.  The exception kind is encoded as a string prefix so the
/// Python wrapper can pick the correct DB-API subclass without needing
/// runtime support for richer exception types.
fn classify_sqlite_error(err: &rusqlite::Error) -> (&'static str, String) {
    let msg = err.to_string();
    match err {
        rusqlite::Error::SqliteFailure(ffi_err, _) => match ffi_err.code {
            ErrorCode::ConstraintViolation => ("__IntegrityError__", msg),
            ErrorCode::TypeMismatch => ("__InterfaceError__", msg),
            ErrorCode::ApiMisuse | ErrorCode::ParameterOutOfRange => ("__ProgrammingError__", msg),
            ErrorCode::DatabaseCorrupt | ErrorCode::NotADatabase | ErrorCode::SystemIoFailure => {
                ("__DatabaseError__", msg)
            }
            _ => ("__OperationalError__", msg),
        },
        rusqlite::Error::InvalidParameterName(_)
        | rusqlite::Error::InvalidParameterCount(_, _)
        | rusqlite::Error::InvalidColumnName(_)
        | rusqlite::Error::InvalidColumnIndex(_)
        | rusqlite::Error::InvalidQuery
        | rusqlite::Error::MultipleStatement
        | rusqlite::Error::ExecuteReturnedResults => ("__ProgrammingError__", msg),
        rusqlite::Error::ToSqlConversionFailure(_)
        | rusqlite::Error::FromSqlConversionFailure(_, _, _)
        | rusqlite::Error::IntegralValueOutOfRange(_, _)
        | rusqlite::Error::Utf8Error(_, _)
        | rusqlite::Error::InvalidColumnType(_, _, _) => ("__InterfaceError__", msg),
        _ => ("__DatabaseError__", msg),
    }
}

fn raise_sqlite_error(_py: &PyToken<'_>, err: &rusqlite::Error) -> u64 {
    if let Some(refused) = raise_refused_path(_py, err) {
        return refused;
    }
    let (kind, msg) = classify_sqlite_error(err);
    let formatted = format!("{kind} {msg}");
    raise_exception::<u64>(_py, BuiltinExc::RuntimeError, &formatted)
}

// ---------------------------------------------------------------------------
// Bit conversions
// ---------------------------------------------------------------------------

fn extract_text(bits: u64) -> Option<String> {
    string_obj_to_owned(obj_from_bits(bits))
}

fn extract_bytes(bits: u64) -> Option<Vec<u8>> {
    let ptr = obj_from_bits(bits).as_ptr()?;
    if unsafe { object_type_id(ptr) } != TYPE_ID_BYTES {
        return None;
    }
    let len = unsafe { bytes_len(ptr) };
    let data = unsafe { std::slice::from_raw_parts(bytes_data(ptr), len) };
    Some(data.to_vec())
}

/// Decode a single Python value into a SQLite `Value`.  Mirrors the type
/// coercion table from CPython's pysqlite default adapter:
///
/// | Python      | SQLite     |
/// | ----------- | ---------- |
/// | `None`      | `NULL`     |
/// | `int`       | `INTEGER`  |
/// | `bool`      | `INTEGER`  |
/// | `float`     | `REAL`     |
/// | `str`       | `TEXT`     |
/// | `bytes`     | `BLOB`     |
fn molt_to_sql_value(bits: u64) -> Result<SqlValue, String> {
    let obj = obj_from_bits(bits);
    if obj.is_none() {
        return Ok(SqlValue::Null);
    }
    if let Some(b) = obj.as_bool() {
        return Ok(SqlValue::Integer(if b { 1 } else { 0 }));
    }
    if let Some(i) = to_i64(obj) {
        return Ok(SqlValue::Integer(i));
    }
    if let Some(f) = obj.as_float() {
        return Ok(SqlValue::Real(f));
    }
    if let Some(s) = string_obj_to_owned(obj) {
        return Ok(SqlValue::Text(s));
    }
    if let Some(b) = extract_bytes(bits) {
        return Ok(SqlValue::Blob(b));
    }
    Err(format!(
        "unsupported parameter type for SQLite (bits=0x{bits:x})"
    ))
}

/// Decode a parameter sequence (list/tuple) into a Vec of SQLite values.
fn decode_param_seq(seq_bits: u64) -> Result<Vec<SqlValue>, String> {
    let obj = obj_from_bits(seq_bits);
    if obj.is_none() {
        return Ok(Vec::new());
    }
    let Some(ptr) = obj.as_ptr() else {
        return Err("parameters must be a list or tuple".into());
    };
    let tid = unsafe { object_type_id(ptr) };
    if tid != TYPE_ID_LIST && tid != TYPE_ID_TUPLE {
        return Err("parameters must be a list or tuple".into());
    }
    unsafe {
        crate::object::seq_access::with_borrowed(ptr, |elems| {
            let mut out = Vec::with_capacity(elems.len());
            for &elem_bits in elems {
                out.push(molt_to_sql_value(elem_bits)?);
            }
            Ok(out)
        })
    }
}

/// Convert a buffered `MoltValue` into runtime bits, allocating heap-backed
/// strings/bytes/lists as needed.  The caller is responsible for managing
/// the refcount of the returned bits (typically by stuffing them into a
/// tuple via `alloc_tuple`).
fn molt_value_to_bits(_py: &PyToken<'_>, value: &MoltValue) -> u64 {
    match value {
        MoltValue::Null => MoltObject::none().bits(),
        MoltValue::Integer(i) => MoltObject::from_int(*i).bits(),
        MoltValue::Real(f) => MoltObject::from_float(*f).bits(),
        MoltValue::Text(s) => {
            let ptr = alloc_string(_py, s.as_bytes());
            if ptr.is_null() {
                MoltObject::none().bits()
            } else {
                MoltObject::from_ptr(ptr).bits()
            }
        }
        MoltValue::Blob(b) => {
            let ptr = alloc_bytes(_py, b);
            if ptr.is_null() {
                MoltObject::none().bits()
            } else {
                MoltObject::from_ptr(ptr).bits()
            }
        }
    }
}

/// Convert a `ValueRef` from a row into our owned `MoltValue` representation.
fn value_ref_to_molt(value_ref: ValueRef<'_>) -> MoltValue {
    match value_ref {
        ValueRef::Null => MoltValue::Null,
        ValueRef::Integer(i) => MoltValue::Integer(i),
        ValueRef::Real(f) => MoltValue::Real(f),
        ValueRef::Text(bytes) => {
            // SQLite text is UTF-8 by spec.  Use lossy conversion to mirror
            // CPython's default text_factory=str behavior for non-strict text.
            MoltValue::Text(String::from_utf8_lossy(bytes).into_owned())
        }
        ValueRef::Blob(bytes) => MoltValue::Blob(bytes.to_vec()),
    }
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

fn with_connection<R>(
    _py: &PyToken<'_>,
    handle: i64,
    f: impl FnOnce(&mut ConnectionState) -> Result<R, rusqlite::Error>,
) -> Result<R, u64> {
    let result = {
        let sqlite = sqlite_state(_py);
        let mut connections = sqlite.connections.lock().unwrap();
        let state = match connections.get_mut(&handle) {
            Some(state) => state,
            None => {
                return Err(raise_exception::<u64>(
                    _py,
                    BuiltinExc::RuntimeError,
                    "Connection is not valid",
                ));
            }
        };
        if state.closed {
            return Err(raise_exception::<u64>(
                _py,
                BuiltinExc::RuntimeError,
                "__ProgrammingError__ Cannot operate on a closed database.",
            ));
        }
        f(state)
    };
    result.map_err(|err| raise_sqlite_error(_py, &err))
}

fn with_cursor<R>(
    _py: &PyToken<'_>,
    handle: i64,
    f: impl FnOnce(&mut CursorState) -> Result<R, &'static str>,
) -> Result<R, u64> {
    let result: Result<R, &'static str> = {
        let sqlite = sqlite_state(_py);
        let mut cursors = sqlite.cursors.lock().unwrap();
        match cursors.get_mut(&handle) {
            Some(state) if state.closed => {
                Err("__ProgrammingError__ Cannot operate on a closed cursor.")
            }
            Some(state) => f(state),
            None => Err("invalid cursor handle"),
        }
    };
    result.map_err(|msg| raise_exception::<u64>(_py, BuiltinExc::RuntimeError, msg))
}

/// Determine whether a SQL statement is a DML/SELECT-style query that
/// implicitly opens a transaction in CPython's default isolation level.
/// We intentionally keep this conservative — anything other than SELECT,
/// EXPLAIN, or PRAGMA opens a transaction.  This matches the CPython
/// behavior of opening a transaction before INSERT/UPDATE/DELETE/REPLACE
/// (and any DDL inside an explicit transaction).
fn statement_starts_transaction(sql: &str) -> bool {
    let trimmed = sql.trim_start();
    let upper: String = trimmed
        .chars()
        .take(16)
        .flat_map(|c| c.to_uppercase())
        .collect();
    let upper_sliced = upper.trim_start();
    !(upper_sliced.starts_with("SELECT")
        || upper_sliced.starts_with("EXPLAIN")
        || upper_sliced.starts_with("PRAGMA")
        || upper_sliced.starts_with("BEGIN")
        || upper_sliced.starts_with("COMMIT")
        || upper_sliced.starts_with("END")
        || upper_sliced.starts_with("ROLLBACK")
        || upper_sliced.starts_with("SAVEPOINT")
        || upper_sliced.starts_with("RELEASE"))
}

fn statement_is_explicit_commit(sql: &str) -> bool {
    let trimmed = sql.trim_start().to_ascii_uppercase();
    trimmed.starts_with("COMMIT") || trimmed.starts_with("END")
}

fn statement_is_explicit_rollback(sql: &str) -> bool {
    let trimmed = sql.trim_start().to_ascii_uppercase();
    trimmed.starts_with("ROLLBACK")
}

fn statement_is_explicit_begin(sql: &str) -> bool {
    let trimmed = sql.trim_start().to_ascii_uppercase();
    trimmed.starts_with("BEGIN")
}

/// Run a single SQL statement against a connection state, materializing
/// the full result set into the provided cursor state.  Wraps the rusqlite
/// `Statement` lifetime so callers don't have to.
fn execute_statement(
    conn_state: &mut ConnectionState,
    sql: &str,
    params: &[SqlValue],
    cursor: &mut CursorState,
) -> Result<(), rusqlite::Error> {
    // Implicit transaction handling — match CPython's default isolation_level=""
    // (deferred): the first DML statement after a commit or rollback opens a
    // transaction implicitly.
    if statement_starts_transaction(sql) && !conn_state.in_transaction {
        conn_state.conn.connection().execute_batch("BEGIN")?;
        conn_state.in_transaction = true;
    }

    if statement_is_explicit_begin(sql) {
        conn_state.in_transaction = true;
    }

    let total_before = conn_state.conn.connection().total_changes();

    let conn_ref = conn_state.conn.connection();
    let mut stmt = conn_ref.prepare(sql)?;

    // Capture column metadata up front (before stepping rows).  Pysqlite's
    // description tuple is `(name, None, None, None, None, None, None)` for
    // every column — we only fill the name, leaving the rest as None.
    let column_names: Vec<String> = stmt.column_names().map(|s| s.to_string()).collect();
    cursor.description = if column_names.is_empty() {
        None
    } else {
        Some(column_names.clone())
    };

    let column_count = stmt.column_count();
    let mut materialized: Vec<MaterializedRow> = Vec::new();

    if column_count == 0 {
        // Pure DML/DDL — execute and skip iteration.
        stmt.execute(rusqlite::params_from_iter(params.iter()))?;
    } else {
        let mut rows = stmt.query(rusqlite::params_from_iter(params.iter()))?;
        while let Some(row) = rows.next()? {
            let mut record = Vec::with_capacity(column_count);
            for col in 0..column_count {
                let vref = row.get_ref(col)?;
                record.push(value_ref_to_molt(vref));
            }
            materialized.push(record);
        }
    }

    drop(stmt);

    let total_after = conn_state.conn.connection().total_changes();
    let delta = total_after.saturating_sub(total_before);
    cursor.rows = materialized;
    cursor.cursor_pos = 0;
    cursor.rowcount = if column_count == 0 {
        delta as i64
    } else {
        // CPython sets rowcount = -1 for SELECT until all rows are consumed,
        // then sets it to the total row count.  We have a fully materialized
        // set up front, so we can safely report it immediately.
        cursor.rows.len() as i64
    };
    cursor.lastrowid = if column_count == 0 && delta > 0 {
        Some(conn_state.conn.connection().last_insert_rowid())
    } else {
        cursor.lastrowid // preserve previous lastrowid across SELECTs
    };

    if statement_is_explicit_commit(sql) {
        conn_state.in_transaction = false;
    }
    if statement_is_explicit_rollback(sql) {
        conn_state.in_transaction = false;
    }

    Ok(())
}

// ---------------------------------------------------------------------------
// Connection intrinsics
// ---------------------------------------------------------------------------

pub(crate) fn molt_sqlite3_connect_attached_body(
    _py: &crate::PyToken<'_>,
    database_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let path_str = match extract_text(database_bits) {
            Some(s) => s,
            None => {
                return raise_exception::<u64>(
                    _py,
                    BuiltinExc::TypeError,
                    "database path must be a string",
                );
            }
        };

        guard_host_files(_py);
        let path = Path::new(&path_str);
        let conn = match SqliteConn::open(path, SqliteOpenMode::ReadWrite) {
            Ok(c) => c,
            Err(e) => {
                if let Some(refused) = raise_refused_path(_py, &e) {
                    return refused;
                }
                let (kind, msg) = classify_sqlite_error(&e);
                return raise_exception::<u64>(
                    _py,
                    BuiltinExc::RuntimeError,
                    &format!("{kind} unable to open database file: {msg}"),
                );
            }
        };

        // A large sort spills to a host file. Without the permission it stays
        // in memory, as the database of such a program does.
        if !(crate::has_capability(_py, crate::CapabilityId::FsRead)
            && crate::has_capability(_py, crate::CapabilityId::FsWrite))
            && let Err(e) = conn
                .connection()
                .pragma_update(None, "temp_store", "MEMORY")
        {
            return raise_sqlite_error(_py, &e);
        }

        let total_changes = conn.connection().total_changes() as i64;
        let id = next_conn_id(_py);
        sqlite_state(_py).connections.lock().unwrap().insert(
            id,
            ConnectionState {
                conn,
                in_transaction: false,
                last_total_changes: total_changes,
                closed: false,
            },
        );
        MoltObject::from_int(id).bits()
    })
}

pub(crate) fn molt_sqlite3_close_attached_body(_py: &crate::PyToken<'_>, handle_bits: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let id = match to_i64(obj_from_bits(handle_bits)) {
            Some(v) => v,
            None => {
                return raise_exception::<u64>(
                    _py,
                    BuiltinExc::TypeError,
                    "invalid connection handle",
                );
            }
        };

        // Drop the connection state, which in turn drops the rusqlite::Connection
        // and finalizes any prepared statements still attached to it.  Cursors
        // referencing this connection become "stale" — they'll surface a
        // ProgrammingError on next use, mirroring CPython.
        let state_was_present = sqlite_state(_py)
            .connections
            .lock()
            .unwrap()
            .remove(&id)
            .is_some();
        if !state_was_present {
            return raise_exception::<u64>(
                _py,
                BuiltinExc::RuntimeError,
                "__ProgrammingError__ Cannot operate on a closed database.",
            );
        }
        MoltObject::none().bits()
    })
}

pub(crate) fn molt_sqlite3_commit_attached_body(_py: &crate::PyToken<'_>, handle_bits: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let id = match to_i64(obj_from_bits(handle_bits)) {
            Some(v) => v,
            None => {
                return raise_exception::<u64>(
                    _py,
                    BuiltinExc::TypeError,
                    "invalid connection handle",
                );
            }
        };
        match with_connection(_py, id, |state| {
            if state.in_transaction {
                state.conn.connection().execute_batch("COMMIT")?;
                state.in_transaction = false;
            }
            Ok(())
        }) {
            Ok(()) => MoltObject::none().bits(),
            Err(bits) => bits,
        }
    })
}

pub(crate) fn molt_sqlite3_rollback_attached_body(
    _py: &crate::PyToken<'_>,
    handle_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let id = match to_i64(obj_from_bits(handle_bits)) {
            Some(v) => v,
            None => {
                return raise_exception::<u64>(
                    _py,
                    BuiltinExc::TypeError,
                    "invalid connection handle",
                );
            }
        };
        match with_connection(_py, id, |state| {
            if state.in_transaction {
                state.conn.connection().execute_batch("ROLLBACK")?;
                state.in_transaction = false;
            }
            Ok(())
        }) {
            Ok(()) => MoltObject::none().bits(),
            Err(bits) => bits,
        }
    })
}

pub(crate) fn molt_sqlite3_in_transaction_attached_body(
    _py: &crate::PyToken<'_>,
    handle_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let id = match to_i64(obj_from_bits(handle_bits)) {
            Some(v) => v,
            None => {
                return raise_exception::<u64>(
                    _py,
                    BuiltinExc::TypeError,
                    "invalid connection handle",
                );
            }
        };
        let in_txn = sqlite_state(_py)
            .connections
            .lock()
            .unwrap()
            .get(&id)
            .map(|s| s.in_transaction)
            .unwrap_or(false);
        MoltObject::from_bool(in_txn).bits()
    })
}

pub(crate) fn molt_sqlite3_total_changes_attached_body(
    _py: &crate::PyToken<'_>,
    handle_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let id = match to_i64(obj_from_bits(handle_bits)) {
            Some(v) => v,
            None => {
                return raise_exception::<u64>(
                    _py,
                    BuiltinExc::TypeError,
                    "invalid connection handle",
                );
            }
        };
        let total = match with_connection(_py, id, |state| {
            // Subtract the baseline captured at open time so the property
            // reflects per-connection lifetime changes (CPython parity).
            let now = state.conn.connection().total_changes() as i64;
            Ok(now.saturating_sub(state.last_total_changes))
        }) {
            Ok(v) => v,
            Err(bits) => return bits,
        };
        MoltObject::from_int(total).bits()
    })
}

// ---------------------------------------------------------------------------
// Cursor intrinsics
// ---------------------------------------------------------------------------

pub(crate) fn molt_sqlite3_cursor_attached_body(_py: &crate::PyToken<'_>, handle_bits: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let conn_id = match to_i64(obj_from_bits(handle_bits)) {
            Some(v) => v,
            None => {
                return raise_exception::<u64>(
                    _py,
                    BuiltinExc::TypeError,
                    "invalid connection handle",
                );
            }
        };
        // Validate the connection exists and is open.
        let exists = sqlite_state(_py)
            .connections
            .lock()
            .unwrap()
            .get(&conn_id)
            .map(|s| !s.closed)
            .unwrap_or(false);
        if !exists {
            return raise_exception::<u64>(
                _py,
                BuiltinExc::RuntimeError,
                "__ProgrammingError__ Cannot operate on a closed database.",
            );
        }
        let id = next_cursor_id(_py);
        sqlite_state(_py).cursors.lock().unwrap().insert(
            id,
            CursorState {
                conn_id,
                rows: Vec::new(),
                cursor_pos: 0,
                description: None,
                rowcount: -1,
                lastrowid: None,
                closed: false,
                arraysize: 1,
            },
        );
        MoltObject::from_int(id).bits()
    })
}

pub(crate) fn molt_sqlite3_cursor_close_attached_body(
    _py: &crate::PyToken<'_>,
    cursor_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let id = match to_i64(obj_from_bits(cursor_bits)) {
            Some(v) => v,
            None => {
                return raise_exception::<u64>(_py, BuiltinExc::TypeError, "invalid cursor handle");
            }
        };
        if let Some(state) = sqlite_state(_py).cursors.lock().unwrap().get_mut(&id) {
            state.closed = true;
            state.rows.clear();
            state.description = None;
        }
        MoltObject::none().bits()
    })
}

pub(crate) fn molt_sqlite3_cursor_drop_attached_body(
    _py: &crate::PyToken<'_>,
    cursor_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let id = match to_i64(obj_from_bits(cursor_bits)) {
            Some(v) => v,
            None => return MoltObject::none().bits(),
        };
        sqlite_state(_py).cursors.lock().unwrap().remove(&id);
        MoltObject::none().bits()
    })
}

pub(crate) fn molt_sqlite3_execute_attached_body(
    _py: &crate::PyToken<'_>,
    cursor_bits: u64,
    sql_bits: u64,
    params_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let cursor_id = match to_i64(obj_from_bits(cursor_bits)) {
            Some(v) => v,
            None => {
                return raise_exception::<u64>(_py, BuiltinExc::TypeError, "invalid cursor handle");
            }
        };
        let sql = match extract_text(sql_bits) {
            Some(s) => s,
            None => {
                return raise_exception::<u64>(_py, BuiltinExc::TypeError, "sql must be a string");
            }
        };
        let params = match decode_param_seq(params_bits) {
            Ok(p) => p,
            Err(msg) => {
                return raise_exception::<u64>(
                    _py,
                    BuiltinExc::RuntimeError,
                    &format!("__InterfaceError__ {msg}"),
                );
            }
        };

        // Look up the cursor's parent connection id without holding the
        // cursor borrow while we run the statement.
        let sqlite = sqlite_state(_py);
        let conn_id: Result<i64, u64> = {
            let cursors = sqlite.cursors.lock().unwrap();
            match cursors.get(&cursor_id) {
                Some(state) if state.closed => Err(raise_exception::<u64>(
                    _py,
                    BuiltinExc::RuntimeError,
                    "__ProgrammingError__ Cannot operate on a closed cursor.",
                )),
                Some(state) => Ok(state.conn_id),
                None => Err(raise_exception::<u64>(
                    _py,
                    BuiltinExc::RuntimeError,
                    "invalid cursor handle",
                )),
            }
        };
        let conn_id = match conn_id {
            Ok(v) => v,
            Err(bits) => return bits,
        };

        let exec_result: Result<(), rusqlite::Error> = (|| {
            let mut connections = sqlite.connections.lock().unwrap();
            let conn_state = connections.get_mut(&conn_id).ok_or_else(|| {
                rusqlite::Error::SqliteFailure(
                    rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_MISUSE),
                    Some("Connection is closed".into()),
                )
            })?;
            let mut cursors = sqlite.cursors.lock().unwrap();
            let cursor = cursors
                .get_mut(&cursor_id)
                .expect("cursor id was validated above");
            execute_statement(conn_state, &sql, &params, cursor)
        })();

        match exec_result {
            Ok(()) => MoltObject::from_int(cursor_id).bits(),
            Err(e) => raise_sqlite_error(_py, &e),
        }
    })
}

pub(crate) fn molt_sqlite3_executemany_attached_body(
    _py: &crate::PyToken<'_>,
    cursor_bits: u64,
    sql_bits: u64,
    seq_of_params_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let cursor_id = match to_i64(obj_from_bits(cursor_bits)) {
            Some(v) => v,
            None => {
                return raise_exception::<u64>(_py, BuiltinExc::TypeError, "invalid cursor handle");
            }
        };
        let sql = match extract_text(sql_bits) {
            Some(s) => s,
            None => {
                return raise_exception::<u64>(_py, BuiltinExc::TypeError, "sql must be a string");
            }
        };
        let outer_obj = obj_from_bits(seq_of_params_bits);
        let outer_ptr = match outer_obj.as_ptr() {
            Some(p) => p,
            None => {
                return raise_exception::<u64>(
                    _py,
                    BuiltinExc::TypeError,
                    "executemany() requires an iterable of parameter sequences",
                );
            }
        };
        let outer_tid = unsafe { object_type_id(outer_ptr) };
        if outer_tid != TYPE_ID_LIST && outer_tid != TYPE_ID_TUPLE {
            return raise_exception::<u64>(
                _py,
                BuiltinExc::TypeError,
                "executemany() requires an iterable of parameter sequences",
            );
        }
        let Some(outer_elems) = (unsafe {
            crate::object::seq_access::snapshot(
                _py,
                outer_ptr,
                "sqlite parameter snapshot allocation failed",
            )
        }) else {
            return MoltObject::none().bits();
        };
        let mut all_params: Vec<Vec<SqlValue>> = Vec::with_capacity(outer_elems.len());
        for &elem in outer_elems.iter() {
            match decode_param_seq(elem) {
                Ok(p) => all_params.push(p),
                Err(msg) => {
                    return raise_exception::<u64>(
                        _py,
                        BuiltinExc::RuntimeError,
                        &format!("__InterfaceError__ {msg}"),
                    );
                }
            }
        }

        let sqlite = sqlite_state(_py);
        let conn_id: Result<i64, u64> = {
            let cursors = sqlite.cursors.lock().unwrap();
            match cursors.get(&cursor_id) {
                Some(state) if state.closed => Err(raise_exception::<u64>(
                    _py,
                    BuiltinExc::RuntimeError,
                    "__ProgrammingError__ Cannot operate on a closed cursor.",
                )),
                Some(state) => Ok(state.conn_id),
                None => Err(raise_exception::<u64>(
                    _py,
                    BuiltinExc::RuntimeError,
                    "invalid cursor handle",
                )),
            }
        };
        let conn_id = match conn_id {
            Ok(v) => v,
            Err(bits) => return bits,
        };

        let exec_result: Result<i64, rusqlite::Error> = (|| {
            let mut connections = sqlite.connections.lock().unwrap();
            let conn_state = connections.get_mut(&conn_id).ok_or_else(|| {
                rusqlite::Error::SqliteFailure(
                    rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_MISUSE),
                    Some("Connection is closed".into()),
                )
            })?;
            let mut cursors = sqlite.cursors.lock().unwrap();
            let cursor = cursors
                .get_mut(&cursor_id)
                .expect("cursor id was validated above");
            let mut total: i64 = 0;
            for params in all_params.iter() {
                execute_statement(conn_state, &sql, params, cursor)?;
                if cursor.rowcount > 0 {
                    total += cursor.rowcount;
                }
            }
            cursor.rowcount = total;
            cursor.rows.clear();
            cursor.cursor_pos = 0;
            Ok(total)
        })();

        match exec_result {
            Ok(_) => MoltObject::from_int(cursor_id).bits(),
            Err(e) => raise_sqlite_error(_py, &e),
        }
    })
}

pub(crate) fn molt_sqlite3_executescript_attached_body(
    _py: &crate::PyToken<'_>,
    cursor_bits: u64,
    script_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let cursor_id = match to_i64(obj_from_bits(cursor_bits)) {
            Some(v) => v,
            None => {
                return raise_exception::<u64>(_py, BuiltinExc::TypeError, "invalid cursor handle");
            }
        };
        let script = match extract_text(script_bits) {
            Some(s) => s,
            None => {
                return raise_exception::<u64>(
                    _py,
                    BuiltinExc::TypeError,
                    "script must be a string",
                );
            }
        };

        let sqlite = sqlite_state(_py);
        let conn_id: Result<i64, u64> = {
            let cursors = sqlite.cursors.lock().unwrap();
            match cursors.get(&cursor_id) {
                Some(state) if state.closed => Err(raise_exception::<u64>(
                    _py,
                    BuiltinExc::RuntimeError,
                    "__ProgrammingError__ Cannot operate on a closed cursor.",
                )),
                Some(state) => Ok(state.conn_id),
                None => Err(raise_exception::<u64>(
                    _py,
                    BuiltinExc::RuntimeError,
                    "invalid cursor handle",
                )),
            }
        };
        let conn_id = match conn_id {
            Ok(v) => v,
            Err(bits) => return bits,
        };

        // executescript implicitly commits any open transaction before running
        // the script (CPython parity).
        let res: Result<(), rusqlite::Error> = (|| {
            let mut connections = sqlite.connections.lock().unwrap();
            let conn_state = connections.get_mut(&conn_id).ok_or_else(|| {
                rusqlite::Error::SqliteFailure(
                    rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_MISUSE),
                    Some("Connection is closed".into()),
                )
            })?;
            if conn_state.in_transaction {
                conn_state.conn.connection().execute_batch("COMMIT")?;
                conn_state.in_transaction = false;
            }
            conn_state.conn.connection().execute_batch(&script)?;
            // execute_batch may leave us inside a fresh transaction if the
            // script contains explicit BEGIN.  Inspect the connection.
            conn_state.in_transaction = !conn_state.conn.connection().is_autocommit();
            Ok(())
        })();

        // Reset cursor result state so subsequent fetches return nothing.
        if let Some(cursor) = sqlite.cursors.lock().unwrap().get_mut(&cursor_id) {
            cursor.rows.clear();
            cursor.cursor_pos = 0;
            cursor.rowcount = -1;
            cursor.description = None;
        }

        match res {
            Ok(()) => MoltObject::from_int(cursor_id).bits(),
            Err(e) => raise_sqlite_error(_py, &e),
        }
    })
}

// ---------------------------------------------------------------------------
// Result fetchers
// ---------------------------------------------------------------------------

fn row_to_tuple_bits(_py: &PyToken<'_>, row: &MaterializedRow) -> u64 {
    let mut elems: Vec<u64> = Vec::with_capacity(row.len());
    for v in row.iter() {
        elems.push(molt_value_to_bits(_py, v));
    }
    let ptr = alloc_tuple(_py, &elems);
    // alloc_tuple incremented refs on the elems we copied in; release our
    // local refs to avoid leaking heap-backed strings/bytes.
    for b in &elems {
        dec_ref_bits(_py, *b);
    }
    if ptr.is_null() {
        MoltObject::none().bits()
    } else {
        MoltObject::from_ptr(ptr).bits()
    }
}

pub(crate) fn molt_sqlite3_fetchone_attached_body(
    _py: &crate::PyToken<'_>,
    cursor_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let cursor_id = match to_i64(obj_from_bits(cursor_bits)) {
            Some(v) => v,
            None => {
                return raise_exception::<u64>(_py, BuiltinExc::TypeError, "invalid cursor handle");
            }
        };
        let row_opt = match with_cursor(_py, cursor_id, |cur| {
            if cur.cursor_pos < cur.rows.len() {
                let row = cur.rows[cur.cursor_pos].clone();
                cur.cursor_pos += 1;
                Ok(Some(row))
            } else {
                Ok(None)
            }
        }) {
            Ok(opt) => opt,
            Err(bits) => return bits,
        };
        match row_opt {
            Some(row) => row_to_tuple_bits(_py, &row),
            None => MoltObject::none().bits(),
        }
    })
}

pub(crate) fn molt_sqlite3_fetchall_attached_body(
    _py: &crate::PyToken<'_>,
    cursor_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let cursor_id = match to_i64(obj_from_bits(cursor_bits)) {
            Some(v) => v,
            None => {
                return raise_exception::<u64>(_py, BuiltinExc::TypeError, "invalid cursor handle");
            }
        };
        let drained = match with_cursor(_py, cursor_id, |cur| {
            let drained: Vec<MaterializedRow> = cur.rows.drain(cur.cursor_pos..).collect();
            cur.cursor_pos = cur.rows.len();
            Ok(drained)
        }) {
            Ok(v) => v,
            Err(bits) => return bits,
        };

        let mut bits_vec: Vec<u64> = Vec::with_capacity(drained.len());
        for row in &drained {
            bits_vec.push(row_to_tuple_bits(_py, row));
        }
        let list_ptr = alloc_list(_py, &bits_vec);
        for b in &bits_vec {
            dec_ref_bits(_py, *b);
        }
        if list_ptr.is_null() {
            MoltObject::none().bits()
        } else {
            MoltObject::from_ptr(list_ptr).bits()
        }
    })
}

pub(crate) fn molt_sqlite3_fetchmany_attached_body(
    _py: &crate::PyToken<'_>,
    cursor_bits: u64,
    size_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let cursor_id = match to_i64(obj_from_bits(cursor_bits)) {
            Some(v) => v,
            None => {
                return raise_exception::<u64>(_py, BuiltinExc::TypeError, "invalid cursor handle");
            }
        };
        let size = match to_i64(obj_from_bits(size_bits)) {
            Some(v) if v > 0 => v as usize,
            Some(_) => 0,
            None => {
                return raise_exception::<u64>(
                    _py,
                    BuiltinExc::TypeError,
                    "size must be an integer",
                );
            }
        };

        let drained = match with_cursor(_py, cursor_id, |cur| {
            let take = size.min(cur.rows.len().saturating_sub(cur.cursor_pos));
            let end = cur.cursor_pos + take;
            let drained: Vec<MaterializedRow> = cur.rows[cur.cursor_pos..end].to_vec();
            cur.cursor_pos = end;
            Ok(drained)
        }) {
            Ok(v) => v,
            Err(bits) => return bits,
        };

        let mut bits_vec: Vec<u64> = Vec::with_capacity(drained.len());
        for row in &drained {
            bits_vec.push(row_to_tuple_bits(_py, row));
        }
        let list_ptr = alloc_list(_py, &bits_vec);
        for b in &bits_vec {
            dec_ref_bits(_py, *b);
        }
        if list_ptr.is_null() {
            MoltObject::none().bits()
        } else {
            MoltObject::from_ptr(list_ptr).bits()
        }
    })
}

// ---------------------------------------------------------------------------
// Cursor metadata
// ---------------------------------------------------------------------------

pub(crate) fn molt_sqlite3_lastrowid_attached_body(
    _py: &crate::PyToken<'_>,
    cursor_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let cursor_id = match to_i64(obj_from_bits(cursor_bits)) {
            Some(v) => v,
            None => {
                return raise_exception::<u64>(_py, BuiltinExc::TypeError, "invalid cursor handle");
            }
        };
        let val = sqlite_state(_py)
            .cursors
            .lock()
            .unwrap()
            .get(&cursor_id)
            .and_then(|s| s.lastrowid);
        match val {
            Some(v) => MoltObject::from_int(v).bits(),
            None => MoltObject::none().bits(),
        }
    })
}

pub(crate) fn molt_sqlite3_rowcount_attached_body(
    _py: &crate::PyToken<'_>,
    cursor_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let cursor_id = match to_i64(obj_from_bits(cursor_bits)) {
            Some(v) => v,
            None => {
                return raise_exception::<u64>(_py, BuiltinExc::TypeError, "invalid cursor handle");
            }
        };
        let val = sqlite_state(_py)
            .cursors
            .lock()
            .unwrap()
            .get(&cursor_id)
            .map(|s| s.rowcount)
            .unwrap_or(-1);
        MoltObject::from_int(val).bits()
    })
}

pub(crate) fn molt_sqlite3_arraysize_set_attached_body(
    _py: &crate::PyToken<'_>,
    cursor_bits: u64,
    size_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let cursor_id = match to_i64(obj_from_bits(cursor_bits)) {
            Some(v) => v,
            None => {
                return raise_exception::<u64>(_py, BuiltinExc::TypeError, "invalid cursor handle");
            }
        };
        let size = match to_i64(obj_from_bits(size_bits)) {
            Some(v) => v,
            None => {
                return raise_exception::<u64>(
                    _py,
                    BuiltinExc::TypeError,
                    "size must be an integer",
                );
            }
        };
        if let Some(s) = sqlite_state(_py)
            .cursors
            .lock()
            .unwrap()
            .get_mut(&cursor_id)
        {
            s.arraysize = size.max(1);
        }
        MoltObject::none().bits()
    })
}

pub(crate) fn molt_sqlite3_description_attached_body(
    _py: &crate::PyToken<'_>,
    cursor_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let cursor_id = match to_i64(obj_from_bits(cursor_bits)) {
            Some(v) => v,
            None => {
                return raise_exception::<u64>(_py, BuiltinExc::TypeError, "invalid cursor handle");
            }
        };
        let names = sqlite_state(_py)
            .cursors
            .lock()
            .unwrap()
            .get(&cursor_id)
            .and_then(|s| s.description.clone());
        let Some(names) = names else {
            return MoltObject::none().bits();
        };

        // Build a tuple of 7-tuples: (name, None, None, None, None, None, None).
        let none_bits = MoltObject::none().bits();
        let mut entry_bits: Vec<u64> = Vec::with_capacity(names.len());
        for name in &names {
            let name_ptr = alloc_string(_py, name.as_bytes());
            let name_bits = if name_ptr.is_null() {
                none_bits
            } else {
                MoltObject::from_ptr(name_ptr).bits()
            };
            let inner: [u64; 7] = [
                name_bits, none_bits, none_bits, none_bits, none_bits, none_bits, none_bits,
            ];
            let inner_ptr = alloc_tuple(_py, &inner);
            // alloc_tuple incremented the name ref; drop our local copy.
            dec_ref_bits(_py, name_bits);
            if inner_ptr.is_null() {
                entry_bits.push(none_bits);
            } else {
                entry_bits.push(MoltObject::from_ptr(inner_ptr).bits());
            }
        }
        let outer_ptr = alloc_tuple(_py, &entry_bits);
        for b in &entry_bits {
            dec_ref_bits(_py, *b);
        }
        if outer_ptr.is_null() {
            MoltObject::none().bits()
        } else {
            MoltObject::from_ptr(outer_ptr).bits()
        }
    })
}

// ---------------------------------------------------------------------------
// Module-level helpers
// ---------------------------------------------------------------------------

pub(crate) fn molt_sqlite3_library_version_attached_body(_py: &crate::PyToken<'_>) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let v = rusqlite::version();
        let ptr = alloc_string(_py, v.as_bytes());
        if ptr.is_null() {
            MoltObject::none().bits()
        } else {
            MoltObject::from_ptr(ptr).bits()
        }
    })
}

pub(crate) fn molt_sqlite3_complete_statement_attached_body(
    _py: &crate::PyToken<'_>,
    sql_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let sql = match extract_text(sql_bits) {
            Some(s) => s,
            None => {
                return raise_exception::<u64>(_py, BuiltinExc::TypeError, "sql must be a string");
            }
        };
        let cstr = match std::ffi::CString::new(sql) {
            Ok(c) => c,
            Err(_) => return MoltObject::from_bool(false).bits(),
        };
        // SAFETY: rusqlite re-exports the libsqlite3-sys bindings; calling
        // sqlite3_complete on a NUL-terminated string is well-defined.
        let rc = unsafe { rusqlite::ffi::sqlite3_complete(cstr.as_ptr()) };
        MoltObject::from_bool(rc != 0).bits()
    })
}

include!("../attached_exports_generated/builtins/sqlite3.rs");

#[cfg(test)]
mod tests {
    use super::*;
    use crate::builtins::exceptions::{
        exception_matches_kind, format_exception_message, molt_exception_clear_attached_body,
        molt_exception_last_pending_attached_body,
    };
    use crate::test_support::RuntimeTestTransaction;

    fn text(py: &PyToken<'_>, text: &str) -> u64 {
        MoltObject::from_ptr(alloc_string(py, text.as_bytes())).bits()
    }

    /// The text of the pending `PermissionError`, or nothing. Another error has
    /// `other: ` before its text.
    fn refusal(py: &PyToken<'_>) -> Option<String> {
        if !crate::exception_pending(py) {
            return None;
        }
        let error = molt_exception_last_pending_attached_body(py);
        let mut message = format_exception_message(py, obj_from_bits(error).as_ptr().unwrap());
        if !exception_matches_kind(py, error, BuiltinExc::PermissionError) {
            message.insert_str(0, "other: ");
        }
        molt_exception_clear_attached_body(py);
        dec_ref_bits(py, error);
        Some(message)
    }

    fn connect(py: &PyToken<'_>, name: &str) -> Result<u64, String> {
        let name = text(py, name);
        let handle = molt_sqlite3_connect_attached_body(py, name);
        dec_ref_bits(py, name);
        refusal(py).map_or(Ok(handle), Err)
    }

    fn run(py: &PyToken<'_>, connection: u64, sql: &str) -> Result<(), String> {
        let cursor = molt_sqlite3_cursor_attached_body(py, connection);
        let sql = text(py, sql);
        molt_sqlite3_executescript_attached_body(py, cursor, sql);
        dec_ref_bits(py, sql);
        refusal(py).map_or(Ok(()), Err)
    }

    /// A sort that a second thread writes to a temporary file.
    const THREADED_SORT: &str = "pragma temp_store = file; pragma cache_size = 10;
        pragma threads = 2; create table big(a);
        with recursive n(i) as (select 1 union all select i + 1 from n where i < 8000)
        insert into big select hex(randomblob(400)) from n;
        create index big_a on big(a)";

    const WRITE: &str = "missing [fs.write] capabilities for 'io.open.readwrite'";
    const NEITHER: &str = "missing [fs.read, fs.write] capabilities for 'io.open.readwrite'";

    #[test]
    fn no_form_of_sqlite_opens_a_host_file_without_the_file_permission() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().to_str().unwrap();
        RuntimeTestTransaction::with_explicit_capabilities("", |py| {
            for name in [
                format!("{root}/plain.db"),
                format!("file:{root}/uri.db"),
                format!("file:{root}/other.db?vfs=unix-none"),
                // The host refuses to look below this path, and that tells of it.
                "/dev/null/plain.db".to_owned(),
            ] {
                assert_eq!(connect(py, &name), Err(NEITHER.to_owned()), "{name}");
            }
            assert_eq!(
                connect(py, &format!("file:{root}/read.db?mode=ro")),
                Err("missing [fs.read] capabilities for 'io.open.read'".to_owned())
            );
            let memory = connect(py, ":memory:").unwrap();
            run(py, memory, "create table t(a); insert into t values (1)").unwrap();
            for sql in [
                format!("attach '{root}/attached.db' as one"),
                format!("attach '{root}' || '/computed.db' as two"),
                format!("vacuum into '{root}/vacuum.db'"),
                // The program may move its temporary files back to the host. SQLite
                // opens one when the rows are more than its cache holds.
                "pragma temp_store = file; pragma temp.cache_size = 10;
                 create temp table s(a);
                 with recursive n(i) as (select 1 union all select i + 1 from n where i < 200)
                 insert into s select hex(randomblob(400)) from n"
                    .to_owned(),
            ] {
                assert_eq!(run(py, memory, &sql), Err(NEITHER.to_owned()), "{sql}");
            }
            assert_eq!(run(py, memory, THREADED_SORT), Err(NEITHER.to_owned()));
            // The answer does not tell which directory is on the host.
            let answers = [root, "/no/such/directory"].map(|path| {
                let sql = format!("pragma temp_store_directory = '{path}'");
                run(py, memory, &sql)
            });
            assert!(answers[0].is_err());
            assert_eq!(answers[0], answers[1]);
            run(py, memory, "insert into t values (2)").unwrap();
            molt_sqlite3_close_attached_body(py, memory);
        });
        assert_eq!(std::fs::read_dir(root).unwrap().count(), 0);
    }

    #[test]
    fn sqlite_opens_a_host_file_with_exactly_the_permission_it_needs() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().to_str().unwrap();
        RuntimeTestTransaction::with_explicit_capabilities("fs.read,fs.write", |py| {
            let connection = connect(py, &format!("{root}/plain.db")).unwrap();
            run(
                py,
                connection,
                "create table t(a); insert into t values (1)",
            )
            .unwrap();
            let sql = format!("attach '{root}/attached.db' as one; create table one.t(a)");
            run(py, connection, &sql).unwrap();
            run(py, connection, THREADED_SORT).unwrap();
            molt_sqlite3_close_attached_body(py, connection);
        });
        assert!(
            std::fs::metadata(format!("{root}/attached.db"))
                .unwrap()
                .len()
                > 0
        );
        RuntimeTestTransaction::with_explicit_capabilities("fs.read", |py| {
            let connection = connect(py, &format!("file:{root}/plain.db?mode=ro")).unwrap();
            run(py, connection, "select a from t").unwrap();
            molt_sqlite3_close_attached_body(py, connection);
            assert_eq!(
                connect(py, &format!("{root}/plain.db")),
                Err(WRITE.to_owned())
            );
            // This VFS locks a database with a directory beside it.
            #[cfg(unix)]
            assert_eq!(
                connect(
                    py,
                    &format!("file:{root}/plain.db?mode=ro&vfs=unix-dotfile")
                ),
                Err(WRITE.to_owned())
            );
            // The log of an empty database is stale, and the first read deletes it.
            let log = format!("{root}/empty.db-wal");
            std::fs::write(format!("{root}/empty.db"), "").unwrap();
            std::fs::write(&log, "log").unwrap();
            let empty = connect(py, &format!("file:{root}/empty.db?mode=ro"))
                .and_then(|empty| run(py, empty, "select * from sqlite_master"));
            assert_eq!(empty, Err(WRITE.to_owned()));
            assert!(std::fs::exists(&log).unwrap());
        });
    }
}
