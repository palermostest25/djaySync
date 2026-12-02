//! Agent settings (no secrets). Stored as JSON in Application Support and
//! written atomically.

use djaysync_platform::volume::VolumeRef;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

const GIB: u64 = 1024 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Settings {
    /// HTTPS origin of the djaySync server (set by the user, never by a link).
    pub server_url: Option<String>,
    /// djay `MediaLibrary.db` explicitly selected by the user; `None` means
    /// "use the only discovered library" (never guess between several).
    pub library_db: Option<PathBuf>,
    /// Final managed audio destination (no downloads until confirmed).
    pub music_dest: Option<PathBuf>,
    pub music_dest_volume: Option<VolumeRef>,
    /// Transfer staging / cache directory (default: ~/Library/Caches/djaySync).
    pub cache_dir: Option<PathBuf>,
    /// djay database backups (default: Application Support/djaySync/Backups).
    pub backup_dir: Option<PathBuf>,
    /// Additional read-only folders searched when matching tracks.
    pub scan_roots: Vec<PathBuf>,
    pub cache_quota_bytes: u64,
    /// `u64::MAX` means unlimited (explicit user choice).
    pub music_quota_bytes: u64,
    pub min_free_reserve_bytes: u64,
    pub backup_retention: usize,
    /// One-time informed consent for writing into djay's database. Writes
    /// additionally require a validated djay build.
    pub write_consent: bool,
    /// Also write into djay builds that haven't been validated yet
    /// (experimental; full safety pipeline still applies).
    pub experimental_writes: bool,
    pub paused: bool,
    /// During a set: no downloads, uploads, cache eviction or native writes.
    pub performance_lock: bool,
    pub sync_interval_secs: u64,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            server_url: None,
            library_db: None,
            music_dest: None,
            music_dest_volume: None,
            cache_dir: None,
            backup_dir: None,
            scan_roots: Vec::new(),
            cache_quota_bytes: 2 * GIB,
            music_quota_bytes: 10 * GIB,
            min_free_reserve_bytes: 5 * GIB,
            backup_retention: 10,
            write_consent: true,
            experimental_writes: true,
            paused: false,
            performance_lock: false,
            sync_interval_secs: 60,
        }
    }
}

impl Settings {
    pub fn load(path: &Path) -> Self {
        std::fs::read(path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        let tmp = path.with_extension("json.tmp");
        std::fs::write(
            &tmp,
            serde_json::to_vec_pretty(self).map_err(std::io::Error::other)?,
        )?;
        std::fs::rename(&tmp, path)
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.sync_interval_secs < 10 || self.sync_interval_secs > 3600 {
            return Err("sync interval must be between 10 seconds and 1 hour".into());
        }
        if self.backup_retention == 0 || self.backup_retention > 100 {
            return Err("keep between 1 and 100 backups".into());
        }
        if self.cache_quota_bytes < 100 * 1024 * 1024 {
            return Err("the cache limit must be at least 100 MB".into());
        }
        for p in [&self.music_dest, &self.cache_dir, &self.backup_dir]
            .into_iter()
            .flatten()
        {
            if !p.is_absolute() {
                return Err("folders must be absolute paths".into());
            }
        }
        if let (Some(m), Some(c)) = (&self.music_dest, &self.cache_dir) {
            if m == c {
                return Err("the music destination and the cache must be different folders".into());
            }
        }
        Ok(())
    }
}
