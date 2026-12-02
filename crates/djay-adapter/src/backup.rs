//! Consistent, verified library backups with manifests and retention.

use crate::db::{self, DbError};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::Read;
use std::path::Path;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct BackupManifest {
    pub id: String,
    pub created_at_unix: u64,
    pub file: String,
    pub size_bytes: u64,
    pub sha256: String,
    pub quick_check: String,
    pub schema_fingerprint: String,
    pub adapter_version: String,
    pub app_version: Option<String>,
    pub reason: String,
}

#[derive(Debug, thiserror::Error)]
pub enum BackupError {
    #[error("not enough free space for a backup: {needed} bytes needed, {available} available")]
    InsufficientSpace { needed: u64, available: u64 },
    #[error("free space on the backup volume could not be determined")]
    UnknownSpace,
    #[error("the backup could not be verified: {0}")]
    Verification(String),
    #[error(transparent)]
    Db(#[from] DbError),
    #[error("backup i/o error: {0}")]
    Io(#[from] std::io::Error),
}

pub struct BackupConfig<'a> {
    pub dir: &'a Path,
    /// Bytes that must remain free on the backup volume afterwards.
    pub min_free_reserve: u64,
    pub app_version: Option<String>,
    pub reason: &'a str,
}

fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn sha256_file(p: &Path) -> Result<String, std::io::Error> {
    let mut f = std::fs::File::open(p)?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(hex::encode(h.finalize()))
}

/// Create a verified backup of the live database `live`.
/// Refuses (and leaves nothing behind) if space is insufficient or the copy
/// does not pass `quick_check`.
pub fn create_backup(live: &Path, cfg: &BackupConfig) -> Result<BackupManifest, BackupError> {
    std::fs::create_dir_all(cfg.dir)?;
    db::restrict_dir(cfg.dir);
    let src_size = std::fs::metadata(live).map_err(DbError::from)?.len();
    let mut wal = live.as_os_str().to_owned();
    wal.push("-wal");
    let wal_size = std::fs::metadata(Path::new(&wal))
        .map(|m| m.len())
        .unwrap_or(0);
    let needed = (src_size + wal_size) + (src_size + wal_size) / 5 + cfg.min_free_reserve;
    let available = db::free_space(cfg.dir).ok_or(BackupError::UnknownSpace)?;
    if available < needed {
        return Err(BackupError::InsufficientSpace { needed, available });
    }
    let id = format!(
        "{}-{}",
        now_unix(),
        &uuid::Uuid::new_v4().simple().to_string()[..8]
    );
    let file = format!("MediaLibrary-{id}.db");
    let partial = cfg.dir.join(format!("{file}.partial"));
    let final_path = cfg.dir.join(&file);

    let result = (|| -> Result<BackupManifest, BackupError> {
        let src = db::open_read_only(live)?;
        let fp = db::schema_fingerprint(&src)?;
        db::backup_to(&src, &partial)?;
        drop(src);
        let check = {
            let c = rusqlite::Connection::open_with_flags(
                &partial,
                rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
            )
            .map_err(DbError::from)?;
            db::quick_check(&c)?
        };
        if check != "ok" {
            return Err(BackupError::Verification(check));
        }
        std::fs::OpenOptions::new()
            .write(true)
            .open(&partial)?
            .sync_all()?; // Windows needs write access to flush
        let sha = sha256_file(&partial)?;
        let size = std::fs::metadata(&partial)?.len();
        std::fs::rename(&partial, &final_path)?;
        let m = BackupManifest {
            id: id.clone(),
            created_at_unix: now_unix(),
            file: file.clone(),
            size_bytes: size,
            sha256: sha,
            quick_check: check,
            schema_fingerprint: fp,
            adapter_version: env!("CARGO_PKG_VERSION").into(),
            app_version: cfg.app_version.clone(),
            reason: cfg.reason.into(),
        };
        write_json_atomic(
            &cfg.dir.join(format!("MediaLibrary-{id}.manifest.json")),
            &m,
        )?;
        Ok(m)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&partial);
        let _ = std::fs::remove_file(&final_path);
    }
    result
}

pub fn write_json_atomic<T: Serialize>(path: &Path, v: &T) -> Result<(), std::io::Error> {
    let tmp = path.with_extension("tmp");
    {
        let mut f = std::fs::File::create(&tmp)?;
        use std::io::Write;
        f.write_all(&serde_json::to_vec_pretty(v).map_err(std::io::Error::other)?)?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, path)?;
    if let Some(dir) = path.parent() {
        if let Ok(d) = std::fs::File::open(dir) {
            let _ = d.sync_all();
        }
    }
    Ok(())
}

/// List backups (newest first) with verified manifests.
pub fn list_backups(dir: &Path) -> Vec<BackupManifest> {
    let mut v: Vec<BackupManifest> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().ends_with(".manifest.json"))
        .filter_map(|e| serde_json::from_slice(&std::fs::read(e.path()).ok()?).ok())
        .collect();
    v.sort_by(|a: &BackupManifest, b| {
        b.created_at_unix
            .cmp(&a.created_at_unix)
            .then(b.id.cmp(&a.id))
    });
    v
}

/// Delete backups beyond `keep` newest, never touching `protected` IDs.
/// Returns removed IDs.
pub fn prune(dir: &Path, keep: usize, protected: &[String]) -> Vec<String> {
    let mut removed = Vec::new();
    for m in list_backups(dir).into_iter().skip(keep.max(1)) {
        if protected.contains(&m.id) {
            continue;
        }
        let _ = std::fs::remove_file(dir.join(&m.file));
        let _ = std::fs::remove_file(dir.join(format!("MediaLibrary-{}.manifest.json", m.id)));
        removed.push(m.id);
    }
    removed
}

/// Verify a backup file against its manifest.
pub fn verify(dir: &Path, m: &BackupManifest) -> Result<(), BackupError> {
    let p = dir.join(&m.file);
    let sha = sha256_file(&p)?;
    if sha != m.sha256 {
        return Err(BackupError::Verification("checksum mismatch".into()));
    }
    Ok(())
}

/// Restore a backup over the live library. Only call after explicit user
/// confirmation and only when djay is not running (checked here too). A
/// safety backup of the current state is taken first.
pub fn restore(
    dir: &Path,
    m: &BackupManifest,
    live: &Path,
    probe: &dyn crate::process::DjayProbe,
    reserve: u64,
) -> Result<BackupManifest, crate::writer::WriteError> {
    use crate::writer::WriteError;
    if probe
        .is_running()
        .map_err(|e| WriteError::Probe(e.to_string()))?
    {
        return Err(WriteError::DjayRunning);
    }
    verify(dir, m).map_err(WriteError::Backup)?;
    let safety = create_backup(
        live,
        &BackupConfig {
            dir,
            min_free_reserve: reserve,
            app_version: None,
            reason: "pre-restore",
        },
    )
    .map_err(WriteError::Backup)?;
    let src = rusqlite::Connection::open_with_flags(
        dir.join(&m.file),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .map_err(|e| WriteError::Db(e.into()))?;
    let mut dst = db::open_read_write(live).map_err(WriteError::Db)?;
    if probe
        .is_running()
        .map_err(|e| WriteError::Probe(e.to_string()))?
    {
        return Err(WriteError::DjayRunning);
    }
    {
        let b =
            rusqlite::backup::Backup::new(&src, &mut dst).map_err(|e| WriteError::Db(e.into()))?;
        b.run_to_completion(512, std::time::Duration::from_millis(5), None)
            .map_err(|e| WriteError::Db(e.into()))?;
    }
    let qc = db::quick_check(&dst).map_err(WriteError::Db)?;
    if qc != "ok" {
        return Err(WriteError::Verification(format!(
            "restored database failed quick_check: {qc}"
        )));
    }
    Ok(safety)
}
