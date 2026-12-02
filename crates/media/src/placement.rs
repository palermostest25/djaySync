//! Safe placement of downloaded audio in the user's chosen destination.
//! * Names are generated locally from sanitised metadata plus a hash prefix;
//!   server-supplied paths are never used.
//! * Data is written to `<dest>/.djaysync-partial/<sha>.part` on the
//!   destination volume and committed with a same-volume atomic rename, so a
//!   partial file never appears under a playable name.

use djaysync_core::TrackDescriptor;
use std::path::{Component, Path, PathBuf};

#[derive(Debug, thiserror::Error)]
pub enum PlacementError {
    #[error("destination is not available")]
    DestinationUnavailable,
    #[error("downloaded file failed verification")]
    Verification,
    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),
}

/// Replace characters that are unsafe in file names on macOS/Windows and
/// bound the length (in characters, on a char boundary).
pub fn sanitize_component(s: &str, max_chars: usize) -> String {
    let cleaned: String = s
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();
    let trimmed = cleaned.trim().trim_start_matches('.').trim();
    let mut out: String = trimmed.chars().take(max_chars).collect();
    if out.is_empty() {
        out = "Untitled".into();
    }
    out
}

/// Final file name for a track: `Artist - Title [abcdef12].ext`.
pub fn file_name(t: &TrackDescriptor) -> Option<String> {
    let sha = t.sha256.as_ref()?;
    let ext = t
        .file_ext
        .as_deref()
        .filter(|e| e.len() <= 8 && e.bytes().all(|b| b.is_ascii_alphanumeric()))
        .unwrap_or("bin");
    let base = format!(
        "{} - {}",
        sanitize_component(&t.artist, 60),
        sanitize_component(&t.title, 100)
    );
    Some(format!(
        "{} [{}].{}",
        base,
        &sha[..8],
        ext.to_ascii_lowercase()
    ))
}

/// Ensure a relative name stays inside `root` (no traversal, no absolute).
pub fn contained(root: &Path, name: &str) -> Option<PathBuf> {
    let p = Path::new(name);
    if p.components().any(|c| !matches!(c, Component::Normal(_))) {
        return None;
    }
    Some(root.join(p))
}

pub fn partial_dir(dest: &Path) -> PathBuf {
    dest.join(".djaysync-partial")
}

pub fn partial_path(dest: &Path, sha: &str) -> PathBuf {
    partial_dir(dest).join(format!("{sha}.part"))
}

/// Commit a verified partial file into place. Never overwrites an existing
/// file with different content; returns the final path.
pub fn commit(dest: &Path, part: &Path, t: &TrackDescriptor) -> Result<PathBuf, PlacementError> {
    let sha = t.sha256.as_deref().ok_or(PlacementError::Verification)?;
    let (h, n) = crate::hash::sha256_file(part)?;
    if h != sha || Some(n) != t.size_bytes {
        let _ = std::fs::remove_file(part);
        return Err(PlacementError::Verification);
    }
    let name = file_name(t).ok_or(PlacementError::Verification)?;
    let mut target = contained(dest, &name).ok_or(PlacementError::Verification)?;
    let mut i = 1;
    loop {
        match std::fs::symlink_metadata(&target) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => break,
            Ok(m) if m.file_type().is_file() => {
                // Identical content already in place: reuse it.
                if let Ok((eh, _)) = crate::hash::sha256_file(&target) {
                    if eh == sha {
                        let _ = std::fs::remove_file(part);
                        return Ok(target);
                    }
                }
            }
            Ok(_) => {}
            Err(e) => return Err(e.into()),
        }
        i += 1;
        let stem = name.rsplit_once('.').map(|(a, _)| a).unwrap_or(&name);
        let ext = name.rsplit_once('.').map(|(_, b)| b).unwrap_or("bin");
        target = dest.join(format!("{stem} ({i}).{ext}"));
        if i > 100 {
            return Err(PlacementError::Io(std::io::Error::other(
                "too many name collisions",
            )));
        }
    }
    // Same volume by construction (partial dir lives under dest).
    std::fs::hard_link(part, &target).or_else(|_| std::fs::rename(part, &target).map(|_| ()))?;
    let _ = std::fs::remove_file(part);
    if let Ok(f) = std::fs::File::open(dest) {
        let _ = f.sync_all();
    }
    Ok(target)
}

#[cfg(test)]
mod tests {
    use super::*;
    use djaysync_core::TrackId;

    fn t(sha: &str, size: u64) -> TrackDescriptor {
        TrackDescriptor {
            track_id: TrackId::new(),
            title: "../../etc/passwd: \"evil\"".into(),
            artist: "AC/DC".into(),
            album: None,
            duration_ms: None,
            sha256: Some(sha.into()),
            size_bytes: Some(size),
            isrc: None,
            provider: None,
            file_ext: Some("mp3".into()),
            asset_id: None,
        }
    }

    #[test]
    fn names_are_sanitised_and_contained() {
        let n = file_name(&t(&"a".repeat(64), 1)).unwrap();
        assert!(!n.contains('/') && !n.contains(':'));
        assert!(n.ends_with("[aaaaaaaa].mp3"));
        assert!(contained(Path::new("/x"), "../y").is_none());
        assert!(contained(Path::new("/x"), "/etc/passwd").is_none());
        assert_eq!(sanitize_component("...", 10), "Untitled");
        assert_eq!(sanitize_component("ÄÖÜ🎧éé", 3), "ÄÖÜ");
    }

    #[test]
    fn commit_verifies_and_never_overwrites_different_content() {
        let d = tempfile::tempdir().unwrap();
        let data = b"synthetic audio bytes";
        let (sha, n) = {
            let p = d.path().join("tmp");
            std::fs::write(&p, data).unwrap();
            crate::hash::sha256_file(&p).unwrap()
        };
        let desc = t(&sha, n);
        std::fs::create_dir_all(partial_dir(d.path())).unwrap();
        // Corrupt partial is rejected and removed.
        let part = partial_path(d.path(), &sha);
        std::fs::write(&part, b"corrupt").unwrap();
        assert!(matches!(
            commit(d.path(), &part, &desc),
            Err(PlacementError::Verification)
        ));
        assert!(!part.exists());
        // A different file already occupying the name is kept.
        let occupied = d.path().join(file_name(&desc).unwrap());
        std::fs::write(&occupied, b"user's own different file").unwrap();
        std::fs::write(&part, data).unwrap();
        let fin = commit(d.path(), &part, &desc).unwrap();
        assert_ne!(fin, occupied);
        assert_eq!(
            std::fs::read(&occupied).unwrap(),
            b"user's own different file"
        );
        assert_eq!(std::fs::read(&fin).unwrap(), data);
    }
}
