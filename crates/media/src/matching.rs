//! Match a shared track to the recipient's own library record.
//!
//! Order: exact full-file SHA-256 + size (candidates pre-filtered by size,
//! so only same-size files are hashed) → exact provider ID → fuzzy
//! suggestions (never applied automatically). Different edits/remixes with
//! the same title never auto-match because only byte-identical files or
//! exact provider IDs are accepted.

use djaysync_core::TrackDescriptor;
use serde::Serialize;
use std::path::PathBuf;

/// A local library record the matcher can choose from.
#[derive(Debug, Clone)]
pub struct LocalTrack {
    /// Native media-item key.
    pub key: String,
    pub title: String,
    pub artist: String,
    pub duration_secs: Option<f64>,
    pub path: Option<PathBuf>,
    pub provider: Option<(String, String)>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MatchResult {
    ExactFile {
        key: String,
    },
    Provider {
        key: String,
    },
    /// Possible matches for the user to review; never auto-applied.
    Suggestions {
        keys: Vec<String>,
    },
    None,
}

/// Normalise text for suggestion scoring only (never for identity).
pub fn normalize(s: &str) -> String {
    s.to_lowercase()
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { ' ' })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn match_track(
    t: &TrackDescriptor,
    local: &[LocalTrack],
    mut hash_of: impl FnMut(&std::path::Path) -> Option<(String, u64)>,
) -> MatchResult {
    if let (Some(sha), Some(size)) = (&t.sha256, t.size_bytes) {
        for l in local {
            let Some(p) = &l.path else { continue };
            let Ok(m) = std::fs::metadata(p) else {
                continue;
            };
            if m.len() != size {
                continue;
            }
            if let Some((h, n)) = hash_of(p) {
                if &h == sha && n == size {
                    return MatchResult::ExactFile { key: l.key.clone() };
                }
            }
        }
    }
    if let Some(pr) = &t.provider {
        if let Some(l) = local
            .iter()
            .find(|l| l.provider.as_ref() == Some(&(pr.provider.clone(), pr.id.clone())))
        {
            return MatchResult::Provider { key: l.key.clone() };
        }
    }
    let (nt, na) = (normalize(&t.title), normalize(&t.artist));
    let mut keys: Vec<String> = local
        .iter()
        .filter(|l| normalize(&l.title) == nt && normalize(&l.artist) == na)
        .filter(|l| match (t.duration_ms, l.duration_secs) {
            (Some(ms), Some(s)) => ((ms as f64 / 1000.0) - s).abs() <= 3.0,
            _ => true,
        })
        .map(|l| l.key.clone())
        .collect();
    keys.truncate(10);
    if keys.is_empty() {
        MatchResult::None
    } else {
        MatchResult::Suggestions { keys }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use djaysync_core::{ProviderRef, TrackId};

    fn desc(sha: Option<&str>, size: Option<u64>) -> TrackDescriptor {
        TrackDescriptor {
            track_id: TrackId::new(),
            title: "Same Title".into(),
            artist: "Artist".into(),
            album: None,
            duration_ms: Some(200_000),
            sha256: sha.map(str::to_string),
            size_bytes: size,
            isrc: None,
            provider: None,
            file_ext: None,
            asset_id: None,
        }
    }

    #[test]
    fn exact_file_beats_title_and_remixes_never_auto_match() {
        let d = tempfile::tempdir().unwrap();
        let orig = d.path().join("elsewhere/orig.mp3");
        let remix = d.path().join("remix.mp3");
        std::fs::create_dir_all(orig.parent().unwrap()).unwrap();
        std::fs::write(&orig, b"original-master").unwrap();
        std::fs::write(&remix, b"extended-remix-bytes").unwrap();
        let (sha, n) = crate::hash::sha256_file(&orig).unwrap();
        let local = vec![
            LocalTrack {
                key: "remix".into(),
                title: "Same Title".into(),
                artist: "Artist".into(),
                duration_secs: Some(200.0),
                path: Some(remix.clone()),
                provider: None,
            },
            LocalTrack {
                key: "orig".into(),
                title: "Different tags".into(),
                artist: "x".into(),
                duration_secs: None,
                path: Some(orig.clone()),
                provider: None,
            },
        ];
        let hasher = |p: &std::path::Path| crate::hash::sha256_file(p).ok();
        assert_eq!(
            match_track(&desc(Some(&sha), Some(n)), &local, hasher),
            MatchResult::ExactFile { key: "orig".into() }
        );
        // Without the original present, the same-title remix is only a suggestion.
        let only_remix = vec![local[0].clone()];
        assert_eq!(
            match_track(&desc(Some(&sha), Some(n)), &only_remix, hasher),
            MatchResult::Suggestions {
                keys: vec!["remix".into()]
            }
        );
    }

    #[test]
    fn provider_ids_must_match_exactly() {
        let mut t = desc(None, None);
        t.provider = Some(ProviderRef {
            provider: "beatport".into(),
            id: "123".into(),
        });
        let local = vec![
            LocalTrack {
                key: "a".into(),
                title: "x".into(),
                artist: "y".into(),
                duration_secs: None,
                path: None,
                provider: Some(("beatport".into(), "1234".into())),
            },
            LocalTrack {
                key: "b".into(),
                title: "x".into(),
                artist: "y".into(),
                duration_secs: None,
                path: None,
                provider: Some(("beatport".into(), "123".into())),
            },
        ];
        assert_eq!(
            match_track(&t, &local, |_| None),
            MatchResult::Provider { key: "b".into() }
        );
    }
}
