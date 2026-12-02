use std::path::{Path, PathBuf};

/// Per-user application directories.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppPaths {
    /// Durable state, journal, settings (never purgeable).
    pub support: PathBuf,
    /// Disposable transfer staging and cache (default; user-selectable).
    pub cache: PathBuf,
    pub logs: PathBuf,
}

impl AppPaths {
    /// Standard locations. `DJAYSYNC_HOME` overrides everything (tests, dev).
    pub fn standard() -> Option<Self> {
        if let Some(h) = std::env::var_os("DJAYSYNC_HOME") {
            return Some(Self::under(Path::new(&h)));
        }
        let home = home_dir()?;
        Some(Self::for_home(&home))
    }

    pub fn for_home(home: &Path) -> Self {
        if cfg!(target_os = "macos") {
            Self {
                support: home.join("Library/Application Support/djaySync"),
                cache: home.join("Library/Caches/djaySync"),
                logs: home.join("Library/Logs/djaySync"),
            }
        } else if cfg!(windows) {
            let appdata = std::env::var_os("APPDATA")
                .map(PathBuf::from)
                .unwrap_or_else(|| home.join("AppData/Roaming"));
            let local = std::env::var_os("LOCALAPPDATA")
                .map(PathBuf::from)
                .unwrap_or_else(|| home.join("AppData/Local"));
            Self {
                support: appdata.join("djaySync"),
                cache: local.join("djaySync/Cache"),
                logs: local.join("djaySync/Logs"),
            }
        } else {
            let data = std::env::var_os("XDG_DATA_HOME")
                .map(PathBuf::from)
                .unwrap_or_else(|| home.join(".local/share"));
            let cache = std::env::var_os("XDG_CACHE_HOME")
                .map(PathBuf::from)
                .unwrap_or_else(|| home.join(".cache"));
            Self {
                support: data.join("djaysync"),
                cache: cache.join("djaysync"),
                logs: data.join("djaysync/logs"),
            }
        }
    }

    pub fn under(root: &Path) -> Self {
        Self {
            support: root.join("support"),
            cache: root.join("cache"),
            logs: root.join("logs"),
        }
    }

    pub fn state_db(&self) -> PathBuf {
        self.support.join("state.sqlite3")
    }
    pub fn settings_file(&self) -> PathBuf {
        self.support.join("settings.json")
    }
    pub fn journal_dir(&self) -> PathBuf {
        self.support.join("journal")
    }
    pub fn snapshot_dir(&self) -> PathBuf {
        self.support.join("snapshots")
    }
    pub fn default_backup_dir(&self) -> PathBuf {
        self.support.join("Backups")
    }
    pub fn socket(&self) -> PathBuf {
        self.support.join("agent.sock")
    }

    /// Create the directories with owner-only permissions.
    pub fn ensure(&self) -> std::io::Result<()> {
        for d in [&self.support, &self.cache, &self.logs] {
            std::fs::create_dir_all(d)?;
            restrict(d);
        }
        Ok(())
    }
}

pub fn home_dir() -> Option<PathBuf> {
    std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from)
}

#[cfg(unix)]
pub fn restrict(p: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o700));
}
#[cfg(not(unix))]
pub fn restrict(_p: &Path) {}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn layout() {
        let p = AppPaths::under(Path::new("/tmp/x"));
        assert_eq!(p.state_db(), PathBuf::from("/tmp/x/support/state.sqlite3"));
        let h = AppPaths::for_home(Path::new("/Users/a"));
        if cfg!(target_os = "macos") {
            assert!(h.cache.ends_with("Library/Caches/djaySync"));
        }
    }
}
