//! Safe SQLite access to djay's library database.
//!
//! * Live database: opened read-only (no `immutable=1`), never checkpointed.
//! * Reads are taken from a consistent online-backup snapshot written to a
//!   private directory, so a concurrently running djay and its WAL are never
//!   disturbed and the reader sees one committed state.

use rusqlite::{Connection, OpenFlags};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const SQLITE_HEADER: &[u8; 16] = b"SQLite format 3\0";

#[derive(Debug, thiserror::Error)]
pub enum DbError {
    #[error("the library database does not exist")]
    Missing,
    #[error("the library path is a symbolic link or not a regular file")]
    NotRegularFile,
    #[error("the file is not a SQLite 3 database")]
    NotSqlite,
    #[error("permission denied reading the library (grant folder access in djaySync)")]
    PermissionDenied,
    #[error("the library database is locked or busy")]
    Busy,
    #[error("database integrity check failed: {0}")]
    Integrity(String),
    #[error("the library schema is not a recognised YapDatabase layout: {0}")]
    Schema(String),
    #[error("sqlite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),
}

impl DbError {
    fn from_io(e: std::io::Error) -> Self {
        match e.kind() {
            std::io::ErrorKind::NotFound => DbError::Missing,
            std::io::ErrorKind::PermissionDenied => DbError::PermissionDenied,
            _ => DbError::Io(e),
        }
    }
}

/// Validate a candidate database path without creating or modifying anything.
pub fn validate_path(path: &Path) -> Result<PathBuf, DbError> {
    let meta = std::fs::symlink_metadata(path).map_err(DbError::from_io)?;
    if !meta.file_type().is_file() {
        return Err(DbError::NotRegularFile);
    }
    let mut f = std::fs::File::open(path).map_err(DbError::from_io)?;
    let mut hdr = [0u8; 16];
    use std::io::Read;
    f.read_exact(&mut hdr).map_err(|_| DbError::NotSqlite)?;
    if &hdr != SQLITE_HEADER {
        return Err(DbError::NotSqlite);
    }
    path.canonicalize().map_err(DbError::from_io)
}

/// Open the live database strictly read-only. Never creates a file.
pub fn open_read_only(path: &Path) -> Result<Connection, DbError> {
    let path = validate_path(path)?;
    let conn = Connection::open_with_flags(
        &path,
        OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | OpenFlags::SQLITE_OPEN_URI,
    )
    .map_err(map_open_err)?;
    conn.busy_timeout(Duration::from_secs(5))?;
    conn.pragma_update(None, "query_only", true)?;
    Ok(conn)
}

/// Open the live database read-write for a gated write. Never creates a file.
pub(crate) fn open_read_write(path: &Path) -> Result<Connection, DbError> {
    let path = validate_path(path)?;
    let conn = Connection::open_with_flags(
        &path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(map_open_err)?;
    conn.busy_timeout(Duration::from_millis(2000))?;
    Ok(conn)
}

fn map_open_err(e: rusqlite::Error) -> DbError {
    if let rusqlite::Error::SqliteFailure(f, _) = &e {
        match f.code {
            rusqlite::ErrorCode::CannotOpen | rusqlite::ErrorCode::PermissionDenied => {
                return DbError::PermissionDenied
            }
            rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked => {
                return DbError::Busy
            }
            rusqlite::ErrorCode::NotADatabase => return DbError::NotSqlite,
            _ => {}
        }
    }
    DbError::Sqlite(e)
}

/// Copy a consistent snapshot of `src` into `dest` using the SQLite online
/// backup API (reads committed WAL frames; does not checkpoint the source).
pub fn backup_to(src: &Connection, dest: &Path) -> Result<(), DbError> {
    let mut dst = Connection::open_with_flags(
        dest,
        OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_CREATE
            | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    {
        let b = rusqlite::backup::Backup::new(src, &mut dst)?;
        b.run_to_completion(512, Duration::from_millis(5), None)?;
    }
    // A self-contained snapshot file; no WAL side files.
    dst.pragma_update(None, "journal_mode", "DELETE")?;
    Ok(())
}

/// A private, consistent, read-only copy of the library. Deleted on drop.
pub struct Snapshot {
    conn: Option<Connection>,
    path: PathBuf,
}

impl Snapshot {
    /// Take a snapshot of the live database at `live` into `private_dir`.
    pub fn take(live: &Path, private_dir: &Path) -> Result<Self, DbError> {
        std::fs::create_dir_all(private_dir)?;
        restrict_dir(private_dir);
        let src = open_read_only(live)?;
        let name = format!("snapshot-{}.sqlite", uuid::Uuid::new_v4());
        let path = private_dir.join(name);
        let res = backup_to(&src, &path);
        drop(src);
        if let Err(e) = res {
            let _ = std::fs::remove_file(&path);
            return Err(e);
        }
        let conn = Connection::open_with_flags(
            &path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        conn.pragma_update(None, "query_only", true)?;
        let qc = quick_check(&conn)?;
        if qc != "ok" {
            drop(conn);
            let _ = std::fs::remove_file(&path);
            return Err(DbError::Integrity(qc));
        }
        Ok(Self {
            conn: Some(conn),
            path,
        })
    }

    pub fn conn(&self) -> &Connection {
        self.conn.as_ref().expect("snapshot connection")
    }
}

impl Drop for Snapshot {
    fn drop(&mut self) {
        self.conn.take();
        let _ = std::fs::remove_file(&self.path);
    }
}

pub fn quick_check(conn: &Connection) -> Result<String, DbError> {
    let mut stmt = conn.prepare("PRAGMA quick_check")?;
    let rows: Vec<String> = stmt
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<Result<_, _>>()?;
    Ok(rows.join("; "))
}

pub fn integrity_check(conn: &Connection) -> Result<String, DbError> {
    let mut stmt = conn.prepare("PRAGMA integrity_check")?;
    let rows: Vec<String> = stmt
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<Result<_, _>>()?;
    Ok(rows.join("; "))
}

/// SHA-256 over the schema definition (`sqlite_master`), excluding SQLite's
/// internal objects. Contains no user data.
pub fn schema_fingerprint(conn: &Connection) -> Result<String, DbError> {
    let mut stmt = conn.prepare(
        "SELECT type, name, tbl_name, COALESCE(sql,'') FROM sqlite_master \
         WHERE name NOT LIKE 'sqlite_%' ORDER BY type, name",
    )?;
    let mut h = Sha256::new();
    let mut rows = stmt.query([])?;
    while let Some(r) = rows.next()? {
        for i in 0..4 {
            let s: String = r.get(i)?;
            h.update(s.as_bytes());
            h.update([0u8]);
        }
        h.update(b"\n");
    }
    Ok(hex::encode(h.finalize()))
}

pub fn table_exists(conn: &Connection, name: &str) -> Result<bool, DbError> {
    Ok(conn
        .query_row(
            "SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1",
            [name],
            |_| Ok(()),
        )
        .map(|_| true)
        .or_else(|e| {
            if matches!(e, rusqlite::Error::QueryReturnedNoRows) {
                Ok(false)
            } else {
                Err(e)
            }
        })?)
}

/// Check the minimal YapDatabase layout the adapter relies on.
pub fn check_yap_layout(conn: &Connection) -> Result<(), DbError> {
    if !table_exists(conn, "database2")? {
        return Err(DbError::Schema("table database2 is missing".into()));
    }
    let mut stmt = conn.prepare("PRAGMA table_info(database2)")?;
    let cols: Vec<String> = stmt
        .query_map([], |r| r.get::<_, String>(1))?
        .collect::<Result<_, _>>()?;
    for need in ["rowid", "collection", "key", "data"] {
        if !cols.iter().any(|c| c == need) {
            return Err(DbError::Schema(format!("database2.{need} is missing")));
        }
    }
    Ok(())
}

/// Row counts per collection (no keys or values).
pub fn collection_counts(conn: &Connection) -> Result<Vec<(String, i64)>, DbError> {
    let mut stmt = conn.prepare(
        "SELECT collection, COUNT(*) FROM database2 GROUP BY collection ORDER BY collection",
    )?;
    let v = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?;
    Ok(v)
}

#[cfg(unix)]
pub(crate) fn restrict_dir(p: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o700));
}
#[cfg(not(unix))]
pub(crate) fn restrict_dir(_p: &Path) {}

/// Bytes available to the current user on the volume holding `p`.
#[cfg(unix)]
pub fn free_space(p: &Path) -> Option<u64> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let c = CString::new(p.as_os_str().as_bytes()).ok()?;
    let mut s: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: valid NUL-terminated path and a properly sized out-parameter.
    let rc = unsafe { libc::statvfs(c.as_ptr(), &mut s) };
    if rc != 0 {
        return None;
    }
    Some((s.f_bavail as u64).saturating_mul(s.f_frsize as u64))
}
#[cfg(windows)]
pub fn free_space(p: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    let wide: Vec<u16> = p
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let mut avail: u64 = 0;
    // SAFETY: NUL-terminated UTF-16 path; out-pointer to a u64; others null.
    let ok = unsafe {
        windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW(
            wide.as_ptr(),
            &mut avail,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    (ok != 0).then_some(avail)
}
#[cfg(not(any(unix, windows)))]
pub fn free_space(_p: &Path) -> Option<u64> {
    None
}
