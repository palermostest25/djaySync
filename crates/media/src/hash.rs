//! Streaming SHA-256 with a cache keyed by file identity.

use rusqlite::{params, Connection, OptionalExtension};
use sha2::{Digest, Sha256};
use std::io::Read;
use std::path::Path;

/// Stream a file through SHA-256 with a bounded buffer.
pub fn sha256_file(p: &Path) -> std::io::Result<(String, u64)> {
    let mut f = std::fs::File::open(p)?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    let mut n_total = 0u64;
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
        n_total += n as u64;
    }
    Ok((hex::encode(h.finalize()), n_total))
}

/// Identity used to invalidate cached hashes: size, mtime (ns) and inode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileStamp {
    pub size: u64,
    pub mtime_ns: i64,
    pub inode: u64,
}

pub fn stamp(p: &Path) -> std::io::Result<FileStamp> {
    let m = std::fs::metadata(p)?;
    let mtime_ns = m
        .modified()?
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as i64)
        .unwrap_or(0);
    #[cfg(unix)]
    let inode = std::os::unix::fs::MetadataExt::ino(&m);
    #[cfg(not(unix))]
    let inode = 0;
    Ok(FileStamp {
        size: m.len(),
        mtime_ns,
        inode,
    })
}

pub struct HashCache<'a> {
    conn: &'a Connection,
}

impl<'a> HashCache<'a> {
    pub const DDL: &'static str = "CREATE TABLE IF NOT EXISTS file_hashes (
        path TEXT PRIMARY KEY, size INTEGER NOT NULL, mtime_ns INTEGER NOT NULL, inode INTEGER NOT NULL,
        sha256 TEXT NOT NULL, hashed_at INTEGER NOT NULL)";

    pub fn new(conn: &'a Connection) -> rusqlite::Result<Self> {
        conn.execute_batch(Self::DDL)?;
        Ok(Self { conn })
    }

    /// Cached hash if the file is unchanged.
    pub fn cached(&self, p: &Path) -> Option<String> {
        let st = stamp(p).ok()?;
        let key = p.to_string_lossy();
        self.conn
            .query_row(
                "SELECT sha256 FROM file_hashes WHERE path = ?1 AND size = ?2 AND mtime_ns = ?3 AND inode = ?4",
                params![key, st.size as i64, st.mtime_ns, st.inode as i64],
                |r| r.get(0),
            )
            .optional()
            .ok()
            .flatten()
    }

    /// Hash (or reuse the cached hash of) a file. Detects modification while
    /// hashing by comparing stamps before and after.
    pub fn hash(&self, p: &Path) -> std::io::Result<(String, u64)> {
        if let Some(h) = self.cached(p) {
            return Ok((h, stamp(p)?.size));
        }
        let before = stamp(p)?;
        let (h, n) = sha256_file(p)?;
        let after = stamp(p)?;
        if before != after || n != after.size {
            return Err(std::io::Error::other(
                "file changed while it was being read",
            ));
        }
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        let _ = self.conn.execute(
            "INSERT OR REPLACE INTO file_hashes (path, size, mtime_ns, inode, sha256, hashed_at) VALUES (?1,?2,?3,?4,?5,?6)",
            params![p.to_string_lossy(), after.size as i64, after.mtime_ns, after.inode as i64, h, now],
        );
        Ok((h, n))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cache_invalidates_on_change() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("a.wav");
        std::fs::write(&f, b"one").unwrap();
        let c = Connection::open_in_memory().unwrap();
        let hc = HashCache::new(&c).unwrap();
        let (h1, n) = hc.hash(&f).unwrap();
        assert_eq!(n, 3);
        assert_eq!(hc.cached(&f), Some(h1.clone()));
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(&f, b"two!").unwrap();
        assert_eq!(hc.cached(&f), None);
        let (h2, _) = hc.hash(&f).unwrap();
        assert_ne!(h1, h2);
    }
}
