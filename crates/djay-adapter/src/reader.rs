//! Read native playlists and the tracks they reference from a consistent
//! snapshot. Reading is strict: a BLOB that does not decode under the
//! validated TSAF grammar is reported, and the affected playlist is marked as
//! not writable rather than guessed at.

use crate::db::DbError;
use crate::model::*;
use crate::tsaf::{self, Value};
use rusqlite::{Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;

/// Classification of a native playlist row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case", tag = "kind", content = "detail")]
pub enum PlaylistKind {
    /// The library root container (never shareable).
    Root,
    /// A static playlist with only known fields.
    Static,
    /// A container of other playlists (folders are not shared in v1).
    Folder,
    /// Unknown shape (e.g. smart playlist or a newer format); read-only.
    Unsupported(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NativeItem {
    /// Native playlist-item UUID (one occurrence).
    pub item_uuid: String,
    /// Native media-item key the occurrence points at.
    pub media_item_uuid: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct NativePlaylist {
    pub uuid: String,
    pub name: String,
    pub parent_uuid: Option<String>,
    pub kind: PlaylistKind,
    pub items: Vec<NativeItem>,
    /// Ordered field names of the TSAF object (shape fingerprint input).
    pub shape: Vec<String>,
    /// True when the item rows and the ordered `itemUUIDs` list agree.
    pub membership_consistent: bool,
    /// True when every BLOB involved decoded strictly and re-encodes
    /// byte-identically (a precondition for any write).
    pub canonical: bool,
    /// Stable hash of the logical content (name, order, media references).
    pub content_hash: String,
}

impl NativePlaylist {
    pub fn is_shareable(&self) -> bool {
        self.kind == PlaylistKind::Static && self.membership_consistent
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct NativeTrack {
    pub key: String,
    pub title: String,
    pub artist: String,
    pub album: Option<String>,
    pub duration_secs: Option<f64>,
    pub isrc: Option<String>,
    /// Local file path (device-private; never sent to the server).
    #[serde(skip_serializing)]
    pub local_path: Option<PathBuf>,
    pub provider: Option<(String, String)>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct ReadStats {
    pub playlists: usize,
    pub playlist_items: usize,
    pub tracks: usize,
    /// Decode failures by collection (counts only).
    pub decode_failures: BTreeMap<String, usize>,
    /// Non-canonical BLOB counts by collection.
    pub non_canonical: BTreeMap<String, usize>,
}

#[derive(Debug, Clone, Default)]
pub struct NativeLibrary {
    pub playlists: Vec<NativePlaylist>,
    pub tracks: HashMap<String, NativeTrack>,
    pub stats: ReadStats,
}

impl NativeLibrary {
    pub fn playlist(&self, uuid: &str) -> Option<&NativePlaylist> {
        self.playlists.iter().find(|p| p.uuid == uuid)
    }
}

/// Upper bound on rows scanned per collection.
pub const MAX_ROWS: usize = 2_000_000;

fn rows(conn: &Connection, collection: &str) -> Result<Vec<(i64, String, Vec<u8>)>, DbError> {
    let mut stmt = conn
        .prepare("SELECT rowid, key, data FROM database2 WHERE collection = ?1 ORDER BY rowid")?;
    let mut out = Vec::new();
    let mut q = stmt.query([collection])?;
    while let Some(r) = q.next()? {
        if out.len() >= MAX_ROWS {
            return Err(DbError::Schema(format!(
                "{collection} exceeds the row limit"
            )));
        }
        let data: Option<Vec<u8>> = r.get(2)?;
        out.push((r.get(0)?, r.get(1)?, data.unwrap_or_default()));
    }
    Ok(out)
}

const KNOWN_PLAYLIST_FIELDS: &[&str] = &["uuid", "name", "parentUUID", "type", "itemUUIDs"];

/// Read playlists, their items and referenced tracks.
pub fn read_library(conn: &Connection) -> Result<NativeLibrary, DbError> {
    crate::db::check_yap_layout(conn)?;
    let mut lib = NativeLibrary::default();

    // Playlist items, grouped by playlist.
    let mut items_by_uuid: HashMap<String, (String, String, bool)> = HashMap::new();
    for (_rowid, key, data) in rows(conn, COLL_PLAYLIST_ITEMS)? {
        let (doc, canonical) = match tsaf::decode(&data) {
            Ok(d) => {
                let canon = tsaf::encode(&d.root).map(|b| b == data).unwrap_or(false);
                (d, canon)
            }
            Err(_) => {
                *lib.stats
                    .decode_failures
                    .entry(COLL_PLAYLIST_ITEMS.into())
                    .or_default() += 1;
                continue;
            }
        };
        if !canonical {
            *lib.stats
                .non_canonical
                .entry(COLL_PLAYLIST_ITEMS.into())
                .or_default() += 1;
        }
        let Some(obj) = doc.root.as_object().cloned() else {
            continue;
        };
        match PlaylistItemRecord::from_object(obj) {
            Ok(rec) if rec.uuid() == Some(key.as_str()) => {
                items_by_uuid.insert(
                    key,
                    (
                        rec.playlist_uuid().unwrap().to_string(),
                        rec.media_item_uuid().unwrap().to_string(),
                        canonical,
                    ),
                );
            }
            _ => {
                *lib.stats
                    .decode_failures
                    .entry(COLL_PLAYLIST_ITEMS.into())
                    .or_default() += 1
            }
        }
    }
    lib.stats.playlist_items = items_by_uuid.len();

    let mut playlists = Vec::new();
    for (_rowid, key, data) in rows(conn, COLL_PLAYLISTS)? {
        let decoded = tsaf::decode(&data);
        let Ok(doc) = decoded else {
            *lib.stats
                .decode_failures
                .entry(COLL_PLAYLISTS.into())
                .or_default() += 1;
            // Still list it (read-only) so the user is not surprised it is missing.
            playlists.push(NativePlaylist {
                uuid: key.clone(),
                name: String::new(),
                parent_uuid: None,
                kind: PlaylistKind::Unsupported("record could not be decoded".into()),
                items: Vec::new(),
                shape: Vec::new(),
                membership_consistent: false,
                canonical: false,
                content_hash: String::new(),
            });
            continue;
        };
        let canonical = tsaf::encode(&doc.root).map(|b| b == data).unwrap_or(false);
        if !canonical {
            *lib.stats
                .non_canonical
                .entry(COLL_PLAYLISTS.into())
                .or_default() += 1;
        }
        let Some(obj) = doc.root.as_object().cloned() else {
            continue;
        };
        let rec = match PlaylistRecord::from_object(obj) {
            Ok(r) => r,
            Err(_) => {
                *lib.stats
                    .decode_failures
                    .entry(COLL_PLAYLISTS.into())
                    .or_default() += 1;
                continue;
            }
        };
        let uuid = rec.uuid().unwrap_or_default().to_string();
        let shape = rec.field_names();
        let unknown: Vec<&String> = shape
            .iter()
            .filter(|f| !KNOWN_PLAYLIST_FIELDS.contains(&f.as_str()))
            .collect();
        let kind = if key == ROOT_PLAYLIST_KEY {
            PlaylistKind::Root
        } else if uuid != key {
            PlaylistKind::Unsupported("record key and uuid differ".into())
        } else if !unknown.is_empty() {
            PlaylistKind::Unsupported(format!(
                "unrecognised fields: {}",
                unknown
                    .iter()
                    .map(|s| s.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ))
        } else if !matches!(rec.type_token(), Some(Value::Marker2E)) {
            PlaylistKind::Unsupported("unrecognised playlist type".into())
        } else {
            PlaylistKind::Static
        };

        // Resolve ordered membership.
        let ordered = rec.item_uuids();
        let mut items = Vec::with_capacity(ordered.len());
        let mut consistent = rec.object.get("itemUUIDs").is_some();
        let mut all_canonical = canonical;
        for iu in &ordered {
            match items_by_uuid.get(iu) {
                Some((pl, media, canon)) if *pl == uuid => {
                    all_canonical &= *canon;
                    items.push(NativeItem {
                        item_uuid: iu.clone(),
                        media_item_uuid: media.clone(),
                    });
                }
                _ => consistent = false,
            }
        }
        let rows_for_pl = items_by_uuid
            .values()
            .filter(|(pl, _, _)| *pl == uuid)
            .count();
        if rows_for_pl != items.len() {
            consistent = false;
        }
        let name = rec.name().unwrap_or_default().to_string();
        let content_hash = content_hash(&name, &items);
        playlists.push(NativePlaylist {
            uuid,
            name,
            parent_uuid: rec.parent_uuid().map(str::to_string),
            kind,
            items,
            shape,
            membership_consistent: consistent,
            canonical: all_canonical,
            content_hash,
        });
    }
    // Containers of other playlists are folders.
    let parents: std::collections::HashSet<String> = playlists
        .iter()
        .filter_map(|p| p.parent_uuid.clone())
        .collect();
    for p in playlists.iter_mut() {
        if p.kind == PlaylistKind::Static && parents.contains(&p.uuid) {
            p.kind = PlaylistKind::Folder;
        }
    }
    lib.stats.playlists = playlists.len();
    lib.playlists = playlists;

    // Tracks referenced by playlists, plus all locations (for matching).
    read_tracks(conn, &mut lib)?;
    Ok(lib)
}

fn read_tracks(conn: &Connection, lib: &mut NativeLibrary) -> Result<(), DbError> {
    for coll in [COLL_LOCAL_LOCATIONS, COLL_GLOBAL_LOCATIONS] {
        for (_rowid, key, data) in rows(conn, coll)? {
            let rec = tsaf::decode(&data).ok().and_then(|d| {
                d.root
                    .as_object()
                    .and_then(|o| LocationRecord::from_object(o).ok())
            });
            let Some(rec) = rec else {
                *lib.stats.decode_failures.entry(coll.into()).or_default() += 1;
                continue;
            };
            let tid = rec.title_ids.first().cloned();
            let t = lib
                .tracks
                .entry(key.clone())
                .or_insert_with(|| NativeTrack {
                    key: key.clone(),
                    title: String::new(),
                    artist: String::new(),
                    album: None,
                    duration_secs: None,
                    isrc: None,
                    local_path: None,
                    provider: None,
                });
            if let Some(tid) = tid {
                if t.title.is_empty() {
                    t.title = tid.title;
                    t.artist = tid.artist;
                }
                t.album = t.album.take().or(tid.album);
                t.duration_secs = t.duration_secs.or(tid.duration_secs);
                t.isrc = t.isrc.take().or(tid.isrc);
            }
            if coll == COLL_LOCAL_LOCATIONS {
                t.local_path = t.local_path.take().or_else(|| rec.local_path());
            } else {
                t.provider = t.provider.take().or_else(|| rec.provider_ref());
            }
        }
    }
    // Media items carry the display metadata; decode tolerantly field-wise.
    for (_rowid, key, data) in rows(conn, COLL_MEDIA_ITEMS)? {
        let Ok(doc) = tsaf::decode(&data) else {
            *lib.stats
                .decode_failures
                .entry(COLL_MEDIA_ITEMS.into())
                .or_default() += 1;
            continue;
        };
        let Some(o) = doc.root.as_object() else {
            continue;
        };
        let t = lib
            .tracks
            .entry(key.clone())
            .or_insert_with(|| NativeTrack {
                key: key.clone(),
                title: String::new(),
                artist: String::new(),
                album: None,
                duration_secs: None,
                isrc: None,
                local_path: None,
                provider: None,
            });
        if let Some(s) = o.get_str("title") {
            t.title = s.to_string();
        }
        if let Some(s) = o.get_str("artist") {
            t.artist = s.to_string();
        }
        if let Some(s) = o.get_str("album") {
            t.album = Some(s.to_string());
        }
        if let Some(d) = o.get("duration").and_then(Value::as_f64) {
            t.duration_secs = Some(d);
        }
    }
    lib.stats.tracks = lib.tracks.len();
    Ok(())
}

/// Stable hash of a playlist's logical content.
pub fn content_hash(name: &str, items: &[NativeItem]) -> String {
    let mut h = Sha256::new();
    h.update(name.as_bytes());
    h.update([0]);
    for it in items {
        h.update(it.item_uuid.as_bytes());
        h.update([1]);
        h.update(it.media_item_uuid.as_bytes());
        h.update([2]);
    }
    hex::encode(h.finalize())
}

/// Read one playlist row's raw BLOB (used by the writer's precondition check).
pub fn playlist_blob(conn: &Connection, uuid: &str) -> Result<Option<(i64, Vec<u8>)>, DbError> {
    Ok(conn
        .query_row(
            "SELECT rowid, data FROM database2 WHERE collection = ?1 AND key = ?2",
            [COLL_PLAYLISTS, uuid],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get::<_, Option<Vec<u8>>>(1)?.unwrap_or_default(),
                ))
            },
        )
        .optional()?)
}
