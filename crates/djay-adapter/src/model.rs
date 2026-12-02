//! Typed views over the TSAF classes the adapter needs. Views never discard
//! data: they keep the original [`Object`] and expose accessors, and edits are
//! applied in place so unknown fields and field order are preserved.

use crate::tsaf::{ArrayKind, Object, Value};
use serde::Serialize;
use std::path::PathBuf;

pub const CLASS_PLAYLIST: &str = "ADCMediaItemPlaylist";
pub const CLASS_PLAYLIST_ITEM: &str = "ADCMediaItemPlaylistItem";
pub const CLASS_LOCATION: &str = "ADCMediaItemLocation";
pub const CLASS_TITLE_ID: &str = "ADCMediaItemTitleID";

pub const COLL_PLAYLISTS: &str = "mediaItemPlaylists";
pub const COLL_PLAYLIST_ITEMS: &str = "mediaItemPlaylistItems";
pub const COLL_MEDIA_ITEMS: &str = "mediaItems";
pub const COLL_LOCAL_LOCATIONS: &str = "localMediaItemLocations";
pub const COLL_GLOBAL_LOCATIONS: &str = "globalMediaItemLocations";
pub const ROOT_PLAYLIST_KEY: &str = "mediaItemPlaylist-root";

#[derive(Debug, Clone, thiserror::Error, PartialEq, Eq)]
pub enum ModelError {
    #[error("expected class {expected}, found {found}")]
    WrongClass {
        expected: &'static str,
        found: String,
    },
    #[error("required field `{0}` missing or of unexpected type")]
    Missing(&'static str),
}

/// `ADCMediaItemPlaylist` record.
#[derive(Debug, Clone, PartialEq)]
pub struct PlaylistRecord {
    pub object: Object,
}

impl PlaylistRecord {
    pub fn from_object(object: Object) -> Result<Self, ModelError> {
        if object.class != CLASS_PLAYLIST {
            return Err(ModelError::WrongClass {
                expected: CLASS_PLAYLIST,
                found: object.class,
            });
        }
        let r = Self { object };
        r.uuid().ok_or(ModelError::Missing("uuid"))?;
        if let Some(v) = r.object.get("itemUUIDs") {
            let arr = v.as_array().ok_or(ModelError::Missing("itemUUIDs"))?;
            if arr.iter().any(|v| v.as_str().is_none()) {
                return Err(ModelError::Missing("itemUUIDs"));
            }
        }
        Ok(r)
    }
    pub fn uuid(&self) -> Option<&str> {
        self.object.get_str("uuid")
    }
    pub fn name(&self) -> Option<&str> {
        self.object.get_str("name")
    }
    pub fn parent_uuid(&self) -> Option<&str> {
        self.object.get_str("parentUUID")
    }
    pub fn type_token(&self) -> Option<&Value> {
        self.object.get("type")
    }
    pub fn item_uuids(&self) -> Vec<String> {
        self.object
            .get("itemUUIDs")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default()
    }
    /// Field names present (used for shape fingerprints and diagnostics).
    pub fn field_names(&self) -> Vec<String> {
        self.object.keys().map(str::to_string).collect()
    }
    pub fn set_name(&mut self, name: &str) -> Result<(), ModelError> {
        if self.object.replace("name", Value::Str(name.to_string())) {
            Ok(())
        } else {
            Err(ModelError::Missing("name"))
        }
    }
    /// Replace the ordered item list. Requires the field to exist already with
    /// a known array kind, or `kind_if_absent` to be supplied by a verified
    /// template profile.
    pub fn set_item_uuids(
        &mut self,
        items: &[String],
        kind_if_absent: Option<ArrayKind>,
    ) -> Result<(), ModelError> {
        let values: Vec<Value> = items.iter().map(|s| Value::Str(s.clone())).collect();
        match self.object.get_mut("itemUUIDs") {
            Some(Value::Array(kind, v)) => {
                let _ = kind;
                *v = values;
                Ok(())
            }
            Some(_) => Err(ModelError::Missing("itemUUIDs")),
            None => match kind_if_absent {
                Some(k) => {
                    self.object
                        .fields
                        .push(("itemUUIDs".into(), Value::Array(k, values)));
                    Ok(())
                }
                None => Err(ModelError::Missing("itemUUIDs")),
            },
        }
    }
}

/// `ADCMediaItemPlaylistItem` record: one occurrence of a media item.
#[derive(Debug, Clone, PartialEq)]
pub struct PlaylistItemRecord {
    pub object: Object,
}

impl PlaylistItemRecord {
    pub fn from_object(object: Object) -> Result<Self, ModelError> {
        if object.class != CLASS_PLAYLIST_ITEM {
            return Err(ModelError::WrongClass {
                expected: CLASS_PLAYLIST_ITEM,
                found: object.class,
            });
        }
        let r = Self { object };
        r.uuid().ok_or(ModelError::Missing("uuid"))?;
        r.playlist_uuid()
            .ok_or(ModelError::Missing("playlistUUID"))?;
        r.media_item_uuid()
            .ok_or(ModelError::Missing("mediaItemUUID"))?;
        Ok(r)
    }
    pub fn new(uuid: &str, playlist_uuid: &str, media_item_uuid: &str) -> Self {
        Self {
            object: Object::new(CLASS_PLAYLIST_ITEM)
                .with("uuid", Value::Str(uuid.into()))
                .with("playlistUUID", Value::Str(playlist_uuid.into()))
                .with("mediaItemUUID", Value::Str(media_item_uuid.into())),
        }
    }
    pub fn uuid(&self) -> Option<&str> {
        self.object.get_str("uuid")
    }
    pub fn playlist_uuid(&self) -> Option<&str> {
        self.object.get_str("playlistUUID")
    }
    pub fn media_item_uuid(&self) -> Option<&str> {
        self.object.get_str("mediaItemUUID")
    }
}

/// Decoded `ADCMediaItemTitleID` (embedded in locations and history).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TitleId {
    pub uuid: Option<String>,
    pub title: String,
    pub artist: String,
    pub album: Option<String>,
    pub duration_secs: Option<f64>,
    pub isrc: Option<String>,
}

impl TitleId {
    pub fn from_object(o: &Object) -> Option<Self> {
        if o.class != CLASS_TITLE_ID {
            return None;
        }
        Some(Self {
            uuid: o.get_str("uuid").map(str::to_string),
            title: o.get_str("title").unwrap_or_default().to_string(),
            artist: o.get_str("artist").unwrap_or_default().to_string(),
            album: o.get_str("album").map(str::to_string),
            duration_secs: o.get("duration").and_then(Value::as_f64),
            isrc: o.get_str("isrc").map(str::to_string),
        })
    }
}

/// Decoded `ADCMediaItemLocation`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LocationRecord {
    pub uuid: String,
    pub title_ids: Vec<TitleId>,
    pub source_uris: Vec<String>,
}

impl LocationRecord {
    pub fn from_object(o: &Object) -> Result<Self, ModelError> {
        if o.class != CLASS_LOCATION {
            return Err(ModelError::WrongClass {
                expected: CLASS_LOCATION,
                found: o.class.clone(),
            });
        }
        let uuid = o
            .get_str("uuid")
            .ok_or(ModelError::Missing("uuid"))?
            .to_string();
        let title_ids = o
            .get("titleIDs")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_object().and_then(TitleId::from_object))
                    .collect()
            })
            .unwrap_or_default();
        let source_uris = o
            .get("sourceURIs")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|v| match v {
                        Value::Url(s, _) => s.as_str().map(str::to_string),
                        Value::Str(s) => Some(s.clone()),
                        _ => None,
                    })
                    .collect()
            })
            .unwrap_or_default();
        Ok(Self {
            uuid,
            title_ids,
            source_uris,
        })
    }

    /// First local `file://` URI, decoded to a path (never shared off-device).
    pub fn local_path(&self) -> Option<PathBuf> {
        self.source_uris.iter().find_map(|u| file_uri_to_path(u))
    }

    /// First non-file provider URI, e.g. `beatport:track:123`.
    pub fn provider_ref(&self) -> Option<(String, String)> {
        self.source_uris.iter().find_map(|u| {
            if u.starts_with("file:") {
                return None;
            }
            let (provider, rest) = u.split_once(':')?;
            let id = rest.strip_prefix("track:").unwrap_or(rest);
            if provider.is_empty() || id.is_empty() {
                return None;
            }
            Some((provider.to_ascii_lowercase(), id.to_string()))
        })
    }
}

/// Convert a `file://` URI to a local path. Handles percent-encoding and
/// Windows drive letters (`file:///D:%5C...`).
pub fn file_uri_to_path(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    let rest = rest.strip_prefix("localhost").unwrap_or(rest);
    let decoded = percent_encoding::percent_decode_str(rest)
        .decode_utf8()
        .ok()?
        .into_owned();
    if decoded.len() >= 3 && decoded.as_bytes()[0] == b'/' && decoded.as_bytes()[2] == b':' {
        // `/C:/...` or `/D:\...`
        return Some(PathBuf::from(decoded[1..].replace('\\', "/")));
    }
    if !decoded.starts_with('/') {
        return None;
    }
    Some(PathBuf::from(decoded))
}

/// Convert an absolute local path to a `file://` URI using RFC 3986 encoding
/// consistent with Foundation's `NSURL fileURLWithPath:`.
pub fn path_to_file_uri(path: &std::path::Path) -> Option<String> {
    use percent_encoding::{utf8_percent_encode, AsciiSet, CONTROLS};
    const SET: &AsciiSet = &CONTROLS
        .add(b' ')
        .add(b'"')
        .add(b'#')
        .add(b'%')
        .add(b'<')
        .add(b'>')
        .add(b'?')
        .add(b'[')
        .add(b'\\')
        .add(b']')
        .add(b'^')
        .add(b'`')
        .add(b'{')
        .add(b'|')
        .add(b'}');
    let s = path.to_str()?;
    // Windows drive paths (`C:\x` or `C:/x`) become `file:///C:/x`.
    let b = s.as_bytes();
    if b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'\\' || b[2] == b'/')
    {
        let fwd = s.replace('\\', "/");
        return Some(format!(
            "file:///{}",
            utf8_percent_encode(&fwd, SET)
                .to_string()
                .replacen("%3A", ":", 1)
        ));
    }
    if !s.starts_with('/') {
        return None;
    }
    Some(format!("file://{}", utf8_percent_encode(s, SET)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_uris() {
        assert_eq!(
            file_uri_to_path("file:///Users/x/Music/A%20B.mp3").unwrap(),
            PathBuf::from("/Users/x/Music/A B.mp3")
        );
        assert_eq!(
            file_uri_to_path("file:///D:%5CNP3%5Cx.mp3").unwrap(),
            PathBuf::from("D:/NP3/x.mp3")
        );
        assert!(file_uri_to_path("spotify:track:1").is_none());
        let p = std::path::Path::new("/Users/x/Music/Ünï #1.mp3");
        let u = path_to_file_uri(p).unwrap();
        assert_eq!(file_uri_to_path(&u).unwrap(), p);
        let w = path_to_file_uri(std::path::Path::new("D:\\Music\\A B.mp3")).unwrap();
        assert_eq!(w, "file:///D:/Music/A%20B.mp3");
        assert_eq!(
            file_uri_to_path(&w).unwrap(),
            PathBuf::from("D:/Music/A B.mp3")
        );
        assert!(path_to_file_uri(std::path::Path::new("relative/x.mp3")).is_none());
    }
}
