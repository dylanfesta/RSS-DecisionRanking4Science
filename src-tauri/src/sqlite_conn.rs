//! Safe wrapper around `libsqlite3-sys` with WAL mode and foreign keys enabled.

use libsqlite3_sys as ffi;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::ffi::{CStr, CString};
use std::os::raw::{c_char, c_int};
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::atomic::{AtomicUsize, Ordering};

#[derive(Debug, Clone)]
pub enum SqlParam {
    Null,
    Int(i64),
    Float(f64),
    Text(String),
}

impl From<i64> for SqlParam {
    fn from(v: i64) -> Self {
        SqlParam::Int(v)
    }
}

impl From<i32> for SqlParam {
    fn from(v: i32) -> Self {
        SqlParam::Int(v as i64)
    }
}

impl From<f64> for SqlParam {
    fn from(v: f64) -> Self {
        SqlParam::Float(v)
    }
}

impl From<&str> for SqlParam {
    fn from(v: &str) -> Self {
        SqlParam::Text(v.to_string())
    }
}

impl From<String> for SqlParam {
    fn from(v: String) -> Self {
        SqlParam::Text(v)
    }
}

impl<T: Into<SqlParam>> From<Option<T>> for SqlParam {
    fn from(opt: Option<T>) -> Self {
        match opt {
            Some(v) => v.into(),
            None => SqlParam::Null,
        }
    }
}

pub struct SqliteConn {
    db: *mut ffi::sqlite3,
    db_path: PathBuf,
    temp_dir_guard: Option<PathBuf>,
}

static READONLY_SNAP_COUNTER: AtomicUsize = AtomicUsize::new(1);

fn encode_sqlite_uri_path(path: &Path) -> String {
    let raw = path.to_string_lossy().replace('\\', "/");
    let escaped = raw
        .replace('%', "%25")
        .replace('?', "%3f")
        .replace('#', "%23");
    if escaped.starts_with("//") {
        format!("file:{escaped}")
    } else if escaped.starts_with('/') {
        format!("file://{escaped}")
    } else if escaped.len() >= 2 && escaped.as_bytes()[1] == b':' {
        format!("file:///{escaped}")
    } else {
        format!("file:{escaped}")
    }
}

pub fn describe_db_path_condition(path: &Path) -> String {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));

    match std::fs::metadata(path) {
        Ok(meta) => {
            if meta.is_dir() {
                return format!(
                    "database path '{}' is a directory, not a file",
                    path.display()
                );
            }
            if meta.permissions().readonly() {
                return format!(
                    "database file '{}' has read-only permissions (and may be on a read-only sandbox mount)",
                    path.display()
                );
            }
            if let Ok(pmeta) = std::fs::metadata(parent) {
                if pmeta.permissions().readonly() {
                    return format!(
                        "data directory '{}' is read-only (cannot create SQLite -wal/-shm lock files alongside '{}')",
                        parent.display(),
                        path.display()
                    );
                }
            }
            match std::fs::OpenOptions::new().read(true).write(true).open(path) {
                Ok(_) => {
                    let probe = parent.join(format!(
                        ".rss_dr4s_write_probe_{}",
                        std::process::id()
                    ));
                    match std::fs::OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .open(&probe)
                    {
                        Ok(_) => {
                            let _ = std::fs::remove_file(&probe);
                            format!(
                                "database file '{}' exists ({} bytes)",
                                path.display(),
                                meta.len()
                            )
                        }
                        Err(dir_err) => format!(
                            "data directory '{}' is not writable ({}: {:?}) — likely mounted read-only by an AI agent sandbox",
                            parent.display(),
                            dir_err,
                            dir_err.kind()
                        ),
                    }
                }
                Err(file_err) => format!(
                    "database file '{}' cannot be opened for writing ({}: {:?}) — likely mounted read-only or restricted by an AI agent sandbox",
                    path.display(),
                    file_err,
                    file_err.kind()
                ),
            }
        }
        Err(err) => {
            let parent_diag = match std::fs::metadata(parent) {
                Ok(pmeta) => {
                    if !pmeta.is_dir() {
                        format!("parent '{}' is not a directory", parent.display())
                    } else if pmeta.permissions().readonly() {
                        format!("parent directory '{}' is read-only", parent.display())
                    } else {
                        let probe =
                            parent.join(format!(".rss_dr4s_write_probe_{}", std::process::id()));
                        match std::fs::OpenOptions::new()
                            .write(true)
                            .create_new(true)
                            .open(&probe)
                        {
                            Ok(_) => {
                                let _ = std::fs::remove_file(&probe);
                                format!(
                                    "parent directory '{}' exists and is writable",
                                    parent.display()
                                )
                            }
                            Err(pe) => format!(
                                "parent directory '{}' is not writable ({}: {:?})",
                                parent.display(),
                                pe,
                                pe.kind()
                            ),
                        }
                    }
                }
                Err(pe) => {
                    let mut anc = parent.parent();
                    let mut anc_note = format!(
                        "parent directory '{}' is missing or inaccessible ({}: {:?})",
                        parent.display(),
                        pe,
                        pe.kind()
                    );
                    while let Some(a) = anc {
                        if a.as_os_str().is_empty() {
                            break;
                        }
                        if std::fs::metadata(a).is_ok() {
                            let probe =
                                a.join(format!(".rss_dr4s_write_probe_{}", std::process::id()));
                            match std::fs::OpenOptions::new()
                                .write(true)
                                .create_new(true)
                                .open(&probe)
                            {
                                Ok(_) => {
                                    let _ = std::fs::remove_file(&probe);
                                }
                                Err(ae) => {
                                    anc_note = format!(
                                        "directory '{}' does not exist and ancestor '{}' is not writable ({}: {:?}) — likely outside the AI agent's writable workspace sandbox",
                                        parent.display(),
                                        a.display(),
                                        ae,
                                        ae.kind()
                                    );
                                }
                            }
                            break;
                        }
                        anc = a.parent();
                    }
                    anc_note
                }
            };
            format!(
                "database file '{}' is missing or inaccessible ({}: {:?}; {}). If running inside a sandboxed AI agent, run outside the sandbox or pass `--data-dir <writable_folder>` (or set `RSS_DR4S_DATA_DIR`)",
                path.display(),
                err,
                err.kind(),
                parent_diag
            )
        }
    }
}

impl SqliteConn {
    pub fn open(path: &Path) -> Result<Self, String> {
        let mut mkdir_err_note: Option<String> = None;
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                if let Err(e) = std::fs::create_dir_all(parent) {
                    mkdir_err_note = Some(format!(
                        "could not create parent directory '{}': {} ({:?})",
                        parent.display(),
                        e,
                        e.kind()
                    ));
                }
            }
        }
        let path_str = path.to_string_lossy();
        let c_path = CString::new(path_str.as_bytes()).map_err(|e| e.to_string())?;
        let mut db: *mut ffi::sqlite3 = ptr::null_mut();
        let flags =
            ffi::SQLITE_OPEN_READWRITE | ffi::SQLITE_OPEN_CREATE | ffi::SQLITE_OPEN_FULLMUTEX;

        let rc = unsafe { ffi::sqlite3_open_v2(c_path.as_ptr(), &mut db, flags, ptr::null()) };
        if rc != ffi::SQLITE_OK {
            let err = Self::err_msg_raw(db);
            if !db.is_null() {
                unsafe {
                    ffi::sqlite3_close(db);
                }
            }
            let cond = describe_db_path_condition(path);
            let mkdir_part = mkdir_err_note.map(|m| format!("; {m}")).unwrap_or_default();
            return Err(format!(
                "Failed to open SQLite database at '{}' (read-write): {} [{}{}]",
                path.display(),
                err,
                cond,
                mkdir_part
            ));
        }

        unsafe {
            ffi::sqlite3_busy_timeout(db, 5000);
        }

        let conn = Self {
            db,
            db_path: path.to_path_buf(),
            temp_dir_guard: None,
        };
        conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA foreign_keys=ON;")
            .map_err(|pragma_err| {
                let cond = describe_db_path_condition(path);
                format!(
                    "Failed to initialize WAL mode on SQLite database at '{}': {} [{}]. If running inside a sandboxed AI agent, run outside the sandbox for write commands or use read-only commands (`workspace status`, `entries list`, `entries get`).",
                    path.display(),
                    pragma_err,
                    cond
                )
            })?;
        Ok(conn)
    }

    pub fn open_existing_no_pragma(path: &Path) -> Result<Self, String> {
        let path_str = path.to_string_lossy();
        let c_path = CString::new(path_str.as_bytes()).map_err(|e| e.to_string())?;
        let mut db: *mut ffi::sqlite3 = ptr::null_mut();
        let flags = ffi::SQLITE_OPEN_READWRITE | ffi::SQLITE_OPEN_FULLMUTEX;

        let rc = unsafe { ffi::sqlite3_open_v2(c_path.as_ptr(), &mut db, flags, ptr::null()) };
        if rc != ffi::SQLITE_OK {
            let err = Self::err_msg_raw(db);
            if !db.is_null() {
                unsafe {
                    ffi::sqlite3_close(db);
                }
            }
            return Err(format!(
                "Failed to open existing SQLite database at '{}': {} [{}]",
                path.display(),
                err,
                describe_db_path_condition(path)
            ));
        }

        unsafe {
            ffi::sqlite3_busy_timeout(db, 5000);
        }

        Ok(Self {
            db,
            db_path: path.to_path_buf(),
            temp_dir_guard: None,
        })
    }

    /// Opens an existing SQLite database strictly for reading, succeeding even when the
    /// database file and its parent directory reside on a read-only mount (`0555` / `EROFS`)
    /// and even when the database header is in WAL mode (with or without `-wal` / `-shm` files).
    pub fn open_readonly(path: &Path) -> Result<Self, String> {
        let meta = std::fs::metadata(path).map_err(|e| {
            format!(
                "Cannot read SQLite database at '{}': {} ({:?}) [{}]",
                path.display(),
                e,
                e.kind(),
                describe_db_path_condition(path)
            )
        })?;
        if meta.is_dir() {
            return Err(format!(
                "Cannot read SQLite database at '{}': path is a directory.",
                path.display()
            ));
        }
        if meta.len() == 0 {
            return Err(format!(
                "Cannot read SQLite database at '{}': file is empty (0 bytes).",
                path.display()
            ));
        }

        let wal_path = PathBuf::from(format!("{}-wal", path.display()));
        let shm_path = PathBuf::from(format!("{}-shm", path.display()));
        let wal_non_empty = std::fs::metadata(&wal_path)
            .map(|m| m.len() > 0)
            .unwrap_or(false);
        let shm_exists = shm_path.exists();

        // 1. If a non-empty `-wal` exists WITHOUT `-shm` on a read-only directory, `mode=ro` fails
        //    because SQLite cannot create `-shm`, while `immutable=1` would ignore the uncheckpointed `-wal`.
        //    Stage a private temporary copy of `.db` + `-wal` so SQLite replays all WAL frames cleanly.
        if wal_non_empty && !shm_exists {
            if let Ok(ro_direct) = Self::try_open_uri_and_verify(path, "mode=ro") {
                return Ok(ro_direct);
            }
            if let Ok(snap_conn) = Self::open_readonly_via_temp_wal_snapshot(path, &wal_path) {
                return Ok(snap_conn);
            }
        }

        // 2. Try standard `mode=ro` first (reads live `-wal` + `-shm` when present, or rollback-journal DBs).
        if let Ok(ro_conn) = Self::try_open_uri_and_verify(path, "mode=ro") {
            return Ok(ro_conn);
        }

        // 3. If a non-empty `-wal` exists and `mode=ro` failed (e.g. read-only `-shm` lock failure),
        //    prefer a temp WAL snapshot before `immutable=1` so uncheckpointed WAL frames aren't dropped.
        if wal_non_empty {
            if let Ok(snap_conn) = Self::open_readonly_via_temp_wal_snapshot(path, &wal_path) {
                return Ok(snap_conn);
            }
        }

        // 4. Fallback to `immutable=1` (succeeds on cleanly closed WAL-mode databases on read-only mounts
        //    where neither `-wal` nor `-shm` exists and the directory is non-writable).
        match Self::try_open_uri_and_verify(path, "immutable=1") {
            Ok(imm_conn) => Ok(imm_conn),
            Err(err) => Err(format!(
                "Failed to open SQLite database at '{}' in read-only mode: {} [{}]",
                path.display(),
                err,
                describe_db_path_condition(path)
            )),
        }
    }

    fn try_open_uri_and_verify(path: &Path, query: &str) -> Result<Self, String> {
        let uri = format!("{}?{}", encode_sqlite_uri_path(path), query);
        let c_uri = CString::new(uri.as_bytes()).map_err(|e| e.to_string())?;
        let mut db: *mut ffi::sqlite3 = ptr::null_mut();
        let flags = ffi::SQLITE_OPEN_READONLY | ffi::SQLITE_OPEN_URI | ffi::SQLITE_OPEN_FULLMUTEX;

        let rc = unsafe { ffi::sqlite3_open_v2(c_uri.as_ptr(), &mut db, flags, ptr::null()) };
        if rc != ffi::SQLITE_OK {
            let err = Self::err_msg_raw(db);
            if !db.is_null() {
                unsafe {
                    ffi::sqlite3_close(db);
                }
            }
            return Err(err);
        }

        unsafe {
            ffi::sqlite3_busy_timeout(db, 5000);
        }

        let conn = Self {
            db,
            db_path: path.to_path_buf(),
            temp_dir_guard: None,
        };
        // Force SQLite to read page 1 / WAL index now; WAL-without-SHM on a read-only directory
        // only fails on the first statement execution rather than `sqlite3_open_v2`.
        conn.query_rows("SELECT count(*) FROM sqlite_master", &[])?;
        Ok(conn)
    }

    fn open_readonly_via_temp_wal_snapshot(src_db: &Path, src_wal: &Path) -> Result<Self, String> {
        let seq = READONLY_SNAP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let snap_dir =
            std::env::temp_dir().join(format!("rss_dr4s_ro_snap_{}_{}", std::process::id(), seq));
        std::fs::create_dir_all(&snap_dir).map_err(|e| e.to_string())?;

        let dst_db = snap_dir.join("rss_ranking.db");
        if let Err(e) = copy_bytes_writable(src_db, &dst_db) {
            let _ = std::fs::remove_dir_all(&snap_dir);
            return Err(e);
        }
        if src_wal.exists() {
            let dst_wal = snap_dir.join("rss_ranking.db-wal");
            if let Err(e) = copy_bytes_writable(src_wal, &dst_wal) {
                let _ = std::fs::remove_dir_all(&snap_dir);
                return Err(e);
            }
        }

        let c_path = CString::new(dst_db.to_string_lossy().as_bytes()).map_err(|e| {
            let _ = std::fs::remove_dir_all(&snap_dir);
            e.to_string()
        })?;
        let mut db: *mut ffi::sqlite3 = ptr::null_mut();
        let flags = ffi::SQLITE_OPEN_READWRITE | ffi::SQLITE_OPEN_FULLMUTEX;
        let rc = unsafe { ffi::sqlite3_open_v2(c_path.as_ptr(), &mut db, flags, ptr::null()) };
        if rc != ffi::SQLITE_OK {
            let err = Self::err_msg_raw(db);
            if !db.is_null() {
                unsafe {
                    ffi::sqlite3_close(db);
                }
            }
            let _ = std::fs::remove_dir_all(&snap_dir);
            return Err(err);
        }
        unsafe {
            ffi::sqlite3_busy_timeout(db, 5000);
        }
        let conn = Self {
            db,
            db_path: src_db.to_path_buf(),
            temp_dir_guard: Some(snap_dir.clone()),
        };
        if let Err(e) = conn.query_rows("SELECT count(*) FROM sqlite_master", &[]) {
            drop(conn);
            return Err(e);
        }
        let _ = conn.execute_batch("PRAGMA query_only=ON;");
        Ok(conn)
    }

    fn err_msg_raw(db: *mut ffi::sqlite3) -> String {
        if db.is_null() {
            return "Unknown SQLite error".to_string();
        }
        unsafe {
            let ptr = ffi::sqlite3_errmsg(db);
            if ptr.is_null() {
                "Unknown SQLite error".to_string()
            } else {
                CStr::from_ptr(ptr).to_string_lossy().into_owned()
            }
        }
    }

    fn err_msg(&self) -> String {
        self.decorate_runtime_err(Self::err_msg_raw(self.db))
    }

    fn decorate_runtime_err(&self, raw: String) -> String {
        let lower = raw.to_lowercase();
        let needs_path_context = lower.contains("readonly database")
            || lower.contains("unable to open database")
            || lower.contains("disk i/o error")
            || lower.contains("database is locked")
            || lower.contains("database table is locked");
        if needs_path_context && !raw.contains(&*self.db_path.to_string_lossy()) {
            format!(
                "SQLite error on '{}': {} [{}]",
                self.db_path.display(),
                raw,
                describe_db_path_condition(&self.db_path)
            )
        } else {
            raw
        }
    }

    pub fn execute_batch(&self, sql: &str) -> Result<(), String> {
        let c_sql = CString::new(sql).map_err(|e| e.to_string())?;
        let mut err_msg: *mut c_char = ptr::null_mut();
        let rc = unsafe {
            ffi::sqlite3_exec(self.db, c_sql.as_ptr(), None, ptr::null_mut(), &mut err_msg)
        };
        if rc != ffi::SQLITE_OK {
            let msg = if !err_msg.is_null() {
                let s = unsafe { CStr::from_ptr(err_msg).to_string_lossy().into_owned() };
                unsafe {
                    ffi::sqlite3_free(err_msg as *mut _);
                }
                self.decorate_runtime_err(s)
            } else {
                self.err_msg()
            };
            return Err(msg);
        }
        Ok(())
    }

    unsafe fn bind_params(stmt: *mut ffi::sqlite3_stmt, params: &[SqlParam]) -> Result<(), String> {
        for (idx, param) in params.iter().enumerate() {
            let pos = (idx + 1) as c_int;
            let rc = match param {
                SqlParam::Null => ffi::sqlite3_bind_null(stmt, pos),
                SqlParam::Int(v) => ffi::sqlite3_bind_int64(stmt, pos, *v),
                SqlParam::Float(v) => ffi::sqlite3_bind_double(stmt, pos, *v),
                SqlParam::Text(s) => {
                    let bytes = s.as_bytes();
                    ffi::sqlite3_bind_text(
                        stmt,
                        pos,
                        bytes.as_ptr() as *const c_char,
                        bytes.len() as c_int,
                        ffi::SQLITE_TRANSIENT(),
                    )
                }
            };
            if rc != ffi::SQLITE_OK {
                return Err(format!("Failed to bind SQLite parameter at index {pos}"));
            }
        }
        Ok(())
    }

    pub fn execute(&self, sql: &str, params: &[SqlParam]) -> Result<usize, String> {
        let c_sql = CString::new(sql).map_err(|e| e.to_string())?;
        let mut stmt: *mut ffi::sqlite3_stmt = ptr::null_mut();
        let rc = unsafe {
            ffi::sqlite3_prepare_v2(self.db, c_sql.as_ptr(), -1, &mut stmt, ptr::null_mut())
        };
        if rc != ffi::SQLITE_OK {
            return Err(self.err_msg());
        }

        unsafe {
            if let Err(e) = Self::bind_params(stmt, params) {
                ffi::sqlite3_finalize(stmt);
                return Err(e);
            }
            let step_rc = ffi::sqlite3_step(stmt);
            if step_rc != ffi::SQLITE_DONE && step_rc != ffi::SQLITE_ROW {
                let err = self.err_msg();
                ffi::sqlite3_finalize(stmt);
                return Err(err);
            }
            let changes = ffi::sqlite3_changes(self.db) as usize;
            ffi::sqlite3_finalize(stmt);
            Ok(changes)
        }
    }

    pub fn insert(&self, sql: &str, params: &[SqlParam]) -> Result<i64, String> {
        self.execute(sql, params)?;
        let rowid = unsafe { ffi::sqlite3_last_insert_rowid(self.db) };
        Ok(rowid)
    }

    pub fn query_rows(
        &self,
        sql: &str,
        params: &[SqlParam],
    ) -> Result<Vec<HashMap<String, Value>>, String> {
        let c_sql = CString::new(sql).map_err(|e| e.to_string())?;
        let mut stmt: *mut ffi::sqlite3_stmt = ptr::null_mut();
        let rc = unsafe {
            ffi::sqlite3_prepare_v2(self.db, c_sql.as_ptr(), -1, &mut stmt, ptr::null_mut())
        };
        if rc != ffi::SQLITE_OK {
            return Err(self.err_msg());
        }

        unsafe {
            if let Err(e) = Self::bind_params(stmt, params) {
                ffi::sqlite3_finalize(stmt);
                return Err(e);
            }

            let col_count = ffi::sqlite3_column_count(stmt);
            let mut col_names = Vec::with_capacity(col_count as usize);
            for i in 0..col_count {
                let name_ptr = ffi::sqlite3_column_name(stmt, i);
                let name = if name_ptr.is_null() {
                    format!("col_{i}")
                } else {
                    CStr::from_ptr(name_ptr).to_string_lossy().into_owned()
                };
                col_names.push(name);
            }

            let mut rows = Vec::new();
            loop {
                let step_rc = ffi::sqlite3_step(stmt);
                if step_rc == ffi::SQLITE_ROW {
                    let mut map = HashMap::with_capacity(col_count as usize);
                    for (i, col_name) in col_names.iter().enumerate() {
                        let col_idx = i as c_int;
                        let col_type = ffi::sqlite3_column_type(stmt, col_idx);
                        let val = match col_type {
                            ffi::SQLITE_INTEGER => {
                                let v = ffi::sqlite3_column_int64(stmt, col_idx);
                                json!(v)
                            }
                            ffi::SQLITE_FLOAT => {
                                let v = ffi::sqlite3_column_double(stmt, col_idx);
                                json!(v)
                            }
                            ffi::SQLITE_TEXT => {
                                let ptr = ffi::sqlite3_column_text(stmt, col_idx);
                                let len = ffi::sqlite3_column_bytes(stmt, col_idx);
                                if ptr.is_null() || len <= 0 {
                                    json!("")
                                } else {
                                    let slice = std::slice::from_raw_parts(ptr, len as usize);
                                    let s = String::from_utf8_lossy(slice).into_owned();
                                    json!(s)
                                }
                            }
                            _ => Value::Null,
                        };
                        map.insert(col_name.clone(), val);
                    }
                    rows.push(map);
                } else if step_rc == ffi::SQLITE_DONE {
                    break;
                } else {
                    let err = self.err_msg();
                    ffi::sqlite3_finalize(stmt);
                    return Err(err);
                }
            }

            ffi::sqlite3_finalize(stmt);
            Ok(rows)
        }
    }
}

fn copy_bytes_writable(src: &Path, dst: &Path) -> Result<(), String> {
    let mut reader = std::fs::File::open(src).map_err(|e| e.to_string())?;
    let mut writer = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(dst)
        .map_err(|e| e.to_string())?;
    std::io::copy(&mut reader, &mut writer).map_err(|e| e.to_string())?;
    Ok(())
}

impl Drop for SqliteConn {
    fn drop(&mut self) {
        if !self.db.is_null() {
            unsafe {
                ffi::sqlite3_close(self.db);
            }
            self.db = ptr::null_mut();
        }
        if let Some(dir) = self.temp_dir_guard.take() {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}
