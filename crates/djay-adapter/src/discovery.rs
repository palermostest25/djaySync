//! Locate djay installations and libraries without creating or migrating
//! anything. When several libraries exist the caller must ask the user.

use serde::Serialize;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct AppInstall {
    pub bundle_path: PathBuf,
    pub version: Option<String>,
    pub build: Option<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct LibraryCandidate {
    /// Path to `MediaLibrary.db`.
    pub db_path: PathBuf,
    pub exists: bool,
    pub size_bytes: Option<u64>,
    pub has_wal: bool,
}

/// Platform default database paths (hints, not guarantees).
pub fn default_db_paths(home: &Path) -> Vec<PathBuf> {
    let root = home.join("Music").join("djay");
    if cfg!(target_os = "windows") {
        vec![root.join("djay Media Library").join("MediaLibrary.db")]
    } else {
        vec![root
            .join("djay Media Library.djayMediaLibrary")
            .join("MediaLibrary.db")]
    }
}

/// Find candidate libraries: defaults plus any `*.djayMediaLibrary` bundle
/// directly under `~/Music/djay`. Does not follow symlinked bundles.
pub fn find_libraries(home: &Path) -> Vec<LibraryCandidate> {
    let mut paths = default_db_paths(home);
    let dir = home.join("Music").join("djay");
    if let Ok(rd) = std::fs::read_dir(&dir) {
        for e in rd.flatten() {
            let p = e.path();
            let is_bundle = p
                .extension()
                .map(|x| x == "djayMediaLibrary")
                .unwrap_or(false);
            let is_dir = e.file_type().map(|t| t.is_dir()).unwrap_or(false);
            if is_bundle && is_dir {
                let db = p.join("MediaLibrary.db");
                if !paths.contains(&db) {
                    paths.push(db);
                }
            }
        }
    }
    paths.into_iter().map(|p| describe(&p)).collect()
}

pub fn describe(db: &Path) -> LibraryCandidate {
    let meta = std::fs::symlink_metadata(db)
        .ok()
        .filter(|m| m.file_type().is_file());
    let mut wal = db.as_os_str().to_owned();
    wal.push("-wal");
    LibraryCandidate {
        db_path: db.to_path_buf(),
        exists: meta.is_some(),
        size_bytes: meta.map(|m| m.len()),
        has_wal: Path::new(&wal).exists(),
    }
}

/// Candidate app bundle locations on macOS.
pub fn app_bundle_candidates(home: &Path) -> Vec<PathBuf> {
    let mut v = Vec::new();
    for base in [PathBuf::from("/Applications"), home.join("Applications")] {
        for name in ["djay Pro.app", "djay Pro AI.app", "djay.app"] {
            v.push(base.join(name));
        }
    }
    v
}

/// Detect installed djay app bundles and their versions (macOS). Reads the
/// bundle's Info.plist through `plutil`, which handles binary plists.
pub fn detect_apps(home: &Path) -> Vec<AppInstall> {
    app_bundle_candidates(home)
        .into_iter()
        .filter(|p| p.is_dir())
        .map(|p| {
            let plist = p.join("Contents").join("Info.plist");
            AppInstall {
                version: plist_value(&plist, "CFBundleShortVersionString"),
                build: plist_value(&plist, "CFBundleVersion"),
                bundle_path: p,
            }
        })
        .collect()
}

fn plist_value(plist: &Path, key: &str) -> Option<String> {
    if !plist.is_file() {
        return None;
    }
    let out = std::process::Command::new("/usr/bin/plutil")
        .args(["-extract", key, "raw", "-o", "-"])
        .arg(plist)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let v = String::from_utf8(out.stdout).ok()?.trim().to_string();
    (!v.is_empty()
        && v.len() < 64
        && v.chars()
            .all(|c| c.is_ascii_alphanumeric() || ".-_ ".contains(c)))
    .then_some(v)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn finds_bundles_without_creating() {
        let d = tempfile::tempdir().unwrap();
        let home = d.path();
        let libs = find_libraries(home);
        assert!(!libs.is_empty());
        assert!(libs.iter().all(|l| !l.exists));
        assert!(
            !home.join("Music").exists(),
            "discovery must not create directories"
        );
        std::fs::create_dir_all(home.join("Music/djay/Other.djayMediaLibrary")).unwrap();
        let libs = find_libraries(home);
        assert!(libs.iter().any(|l| l
            .db_path
            .ends_with("Other.djayMediaLibrary/MediaLibrary.db")));
    }
}
