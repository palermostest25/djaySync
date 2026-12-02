//! Minimal track descriptors. Only what is needed to identify and match an
//! entry is shared; never full local paths, bookmarks, cues or history.

use crate::ids::{AssetId, TrackId};
use crate::limits;
use crate::DomainError;
use serde::{Deserialize, Serialize};

/// Reference to a track on a streaming provider. Metadata only; audio is never
/// transferred for streaming references.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ProviderRef {
    /// Lower-case provider slug as observed in djay source URIs, e.g. `beatport`.
    pub provider: String,
    /// Exact provider-specific track identifier.
    pub id: String,
}

/// The minimal descriptor shared with collaborators for one logical track.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TrackDescriptor {
    pub track_id: TrackId,
    pub title: String,
    pub artist: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub album: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    /// Lower-case hex SHA-256 of the complete original file, when local.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub isrc: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<ProviderRef>,
    /// Original file extension (e.g. `mp3`), used to name downloaded files.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_ext: Option<String>,
    /// Set once an authorised upload for this playlist has been published.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asset_id: Option<AssetId>,
}

impl TrackDescriptor {
    pub fn validate(&self) -> Result<(), DomainError> {
        check_text("title", &self.title, limits::MAX_TEXT_FIELD)?;
        check_text("artist", &self.artist, limits::MAX_TEXT_FIELD)?;
        if let Some(a) = &self.album {
            check_text("album", a, limits::MAX_TEXT_FIELD)?;
        }
        if let Some(h) = &self.sha256 {
            if h.len() != 64
                || !h
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            {
                return Err(DomainError::Invalid(
                    "sha256 must be 64 lower-case hex characters".into(),
                ));
            }
            if self.size_bytes.is_none() {
                return Err(DomainError::Invalid("sha256 requires size_bytes".into()));
            }
        }
        if let Some(isrc) = &self.isrc {
            if isrc.len() > 32 || !isrc.bytes().all(|b| b.is_ascii_alphanumeric()) {
                return Err(DomainError::Invalid("isrc must be alphanumeric".into()));
            }
        }
        if let Some(p) = &self.provider {
            if p.provider.is_empty()
                || p.provider.len() > 32
                || !p
                    .provider
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
            {
                return Err(DomainError::Invalid("provider slug is invalid".into()));
            }
            check_text("provider id", &p.id, 256)?;
        }
        if let Some(ext) = &self.file_ext {
            if ext.is_empty() || ext.len() > 8 || !ext.bytes().all(|b| b.is_ascii_alphanumeric()) {
                return Err(DomainError::Invalid("file extension is invalid".into()));
            }
        }
        Ok(())
    }

    /// Whether the descriptor refers to an original local file.
    pub fn is_local_file(&self) -> bool {
        self.sha256.is_some()
    }
}

/// Validate a user-visible text field: bounded length (in characters, never
/// silently truncated), no control characters other than tab.
pub fn check_text(field: &str, value: &str, max_chars: usize) -> Result<(), DomainError> {
    if value.chars().count() > max_chars {
        return Err(DomainError::Invalid(format!(
            "{field} exceeds {max_chars} characters"
        )));
    }
    if value.chars().any(|c| c.is_control() && c != '\t') {
        return Err(DomainError::Invalid(format!(
            "{field} contains control characters"
        )));
    }
    Ok(())
}
