//! **Synthetic** djay-like library builder for tests and the development
//! harness. The layout models the YapDatabase tables reported by upstream
//! projects for djay Pro 5; it is NOT a copy of a real library and passing
//! tests against it proves nothing about djay itself. Every database built
//! here carries a `yap2` row (`djaysync-synthetic`, `marker`) so it can never
//! be mistaken for a real library.

use crate::model::*;
use crate::tsaf::{self, ArrayKind, Object, Value};
use rusqlite::{params, Connection};
use std::path::{Path, PathBuf};

pub const SCHEMA: &str = r#"
CREATE TABLE "database2" ("rowid" INTEGER PRIMARY KEY, "collection" CHAR NOT NULL, "key" CHAR NOT NULL, "data" BLOB, "metadata" BLOB);
CREATE UNIQUE INDEX "true_primary_key" ON "database2" ("collection", "key");
CREATE TABLE "yap2" ("extension" CHAR NOT NULL, "key" CHAR NOT NULL, "data" BLOB, PRIMARY KEY ("extension", "key"));
CREATE TABLE "relationship_relationship" ("rowid" INTEGER PRIMARY KEY, "name" CHAR NOT NULL, "src" INTEGER NOT NULL, "dst" BLOB NOT NULL, "rules" INTEGER, "manual" INTEGER);
CREATE TABLE "secondaryIndex_mediaItemPlaylistIndex" ("rowid" INTEGER PRIMARY KEY, "name" TEXT);
CREATE TABLE "view_mediaItemPlaylistView_map" ("rowid" INTEGER PRIMARY KEY, "pageKey" CHAR NOT NULL);
CREATE TABLE "view_mediaItemPlaylistView_page" ("pageKey" CHAR NOT NULL PRIMARY KEY, "group" CHAR NOT NULL, "prevPageKey" CHAR, "count" INTEGER, "data" BLOB);
CREATE TABLE "view_mediaItemPlaylistsView_map" ("rowid" INTEGER PRIMARY KEY, "pageKey" CHAR NOT NULL);
CREATE TABLE "view_mediaItemPlaylistsView_page" ("pageKey" CHAR NOT NULL PRIMARY KEY, "group" CHAR NOT NULL, "prevPageKey" CHAR, "count" INTEGER, "data" BLOB);
CREATE TABLE "historyUnrelated" ("rowid" INTEGER PRIMARY KEY, "note" TEXT);
"#;

pub struct SyntheticTrack {
    pub key: String,
    pub title: String,
    pub artist: String,
    pub duration: f32,
    /// Local file path, or a provider URI such as `beatport:track:1`.
    pub location: String,
}

pub struct SyntheticLibrary {
    pub db_path: PathBuf,
    pub conn: Connection,
}

fn hex_key(n: u64, salt: &str) -> String {
    use sha2::{Digest, Sha256};
    let h = Sha256::digest(format!("{salt}:{n}").as_bytes());
    hex::encode(&h[..16])
}

impl SyntheticLibrary {
    /// Create a new synthetic library in `dir` (which must exist).
    pub fn create(dir: &Path, wal: bool) -> rusqlite::Result<Self> {
        let db_path = dir.join("MediaLibrary.db");
        let conn = Connection::open(&db_path)?;
        if wal {
            conn.pragma_update(None, "journal_mode", "WAL")?;
        }
        conn.execute_batch(SCHEMA)?;
        conn.execute(
            "INSERT INTO yap2 (extension, key, data) VALUES ('', 'snapshot', 1)",
            [],
        )?;
        conn.execute("INSERT INTO yap2 (extension, key, data) VALUES ('djaysync-synthetic', 'marker', 'synthetic fixture')", [])?;
        conn.execute("INSERT INTO historyUnrelated (note) VALUES ('private history row that must never change')", [])?;
        let root = Object::new(CLASS_PLAYLIST)
            .with("uuid", Value::Str(ROOT_PLAYLIST_KEY.into()))
            .with("name", Value::Str("Playlists".into()))
            .with("type", Value::Enum(0));
        conn.execute(
            "INSERT INTO database2 (collection, key, data) VALUES (?1, ?2, ?3)",
            params![
                COLL_PLAYLISTS,
                ROOT_PLAYLIST_KEY,
                tsaf::encode(&Value::Object(root)).unwrap()
            ],
        )?;
        let root_rowid = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO view_mediaItemPlaylistsView_page (pageKey, \"group\", prevPageKey, count, data) VALUES ('ROOTPAGE', ?1, NULL, 0, x'')",
            [ROOT_PLAYLIST_KEY],
        )?;
        let _ = root_rowid;
        Ok(Self { db_path, conn })
    }

    pub fn track(&self, n: u64, salt: &str, location: impl Into<String>) -> SyntheticTrack {
        SyntheticTrack {
            key: hex_key(n, salt),
            title: format!("Synthetic Tone {n}"),
            artist: "djaySync Test Generator".into(),
            duration: 60.0 + n as f32,
            location: location.into(),
        }
    }

    pub fn add_track(&self, t: &SyntheticTrack) -> rusqlite::Result<()> {
        let title_id = Object::new(CLASS_TITLE_ID)
            .with("uuid", Value::Str(t.key.clone()))
            .with("title", Value::Str(t.title.clone()))
            .with("artist", Value::Str(t.artist.clone()))
            .with("duration", Value::F32(t.duration.to_bits()));
        let (coll, uri) = if t.location.starts_with('/') {
            (
                COLL_LOCAL_LOCATIONS,
                path_to_file_uri(Path::new(&t.location)).unwrap(),
            )
        } else {
            (COLL_GLOBAL_LOCATIONS, t.location.clone())
        };
        let loc = Object::new(CLASS_LOCATION)
            .with("uuid", Value::Str(t.key.clone()))
            .with(
                "titleIDs",
                Value::Array(ArrayKind::A, vec![Value::Object(title_id)]),
            )
            .with(
                "sourceURIs",
                Value::Array(
                    ArrayKind::A,
                    vec![Value::Url(Box::new(Value::Str(uri)), Box::new(Value::Null))],
                ),
            );
        self.conn.execute(
            "INSERT INTO database2 (collection, key, data) VALUES (?1, ?2, ?3)",
            params![coll, t.key, tsaf::encode(&Value::Object(loc)).unwrap()],
        )?;
        let mi = Object::new("ADCMediaItem")
            .with("uuid", Value::Str(t.key.clone()))
            .with("title", Value::Str(t.title.clone()))
            .with("artist", Value::Str(t.artist.clone()))
            .with("duration", Value::F32(t.duration.to_bits()));
        self.conn.execute(
            "INSERT INTO database2 (collection, key, data) VALUES (?1, ?2, ?3)",
            params![
                COLL_MEDIA_ITEMS,
                t.key,
                tsaf::encode(&Value::Object(mi)).unwrap()
            ],
        )?;
        Ok(())
    }

    /// Add a static playlist with the given media keys. Returns its UUID and
    /// the item UUIDs.
    pub fn add_playlist(
        &self,
        name: &str,
        media: &[&str],
    ) -> rusqlite::Result<(String, Vec<String>)> {
        let uuid = uuid::Uuid::new_v4().to_string().to_uppercase();
        let items: Vec<String> = media
            .iter()
            .map(|_| uuid::Uuid::new_v4().to_string().to_uppercase())
            .collect();
        let obj = Object::new(CLASS_PLAYLIST)
            .with("uuid", Value::Str(uuid.clone()))
            .with("name", Value::Str(name.into()))
            .with("parentUUID", Value::Str(ROOT_PLAYLIST_KEY.into()))
            .with("type", Value::Marker2E)
            .with(
                "itemUUIDs",
                Value::Array(
                    ArrayKind::B,
                    items.iter().map(|s| Value::Str(s.clone())).collect(),
                ),
            );
        self.conn.execute(
            "INSERT INTO database2 (collection, key, data) VALUES (?1, ?2, ?3)",
            params![
                COLL_PLAYLISTS,
                uuid,
                tsaf::encode(&Value::Object(obj)).unwrap()
            ],
        )?;
        let pl_rowid = self.conn.last_insert_rowid();
        let root_rowid: i64 = self.conn.query_row(
            "SELECT rowid FROM database2 WHERE key=?1",
            [ROOT_PLAYLIST_KEY],
            |r| r.get(0),
        )?;
        self.conn.execute(
            "INSERT INTO relationship_relationship (name,src,dst,rules,manual) VALUES ('mediaItemPlaylistParent',?1,?2,4,0)",
            params![pl_rowid, root_rowid],
        )?;
        self.conn.execute(
            "INSERT INTO relationship_relationship (name,src,dst,rules,manual) VALUES ('mediaItemPlaylistChild',?1,?2,2,0)",
            params![root_rowid, pl_rowid],
        )?;
        self.conn.execute(
            "INSERT INTO secondaryIndex_mediaItemPlaylistIndex (rowid,name) VALUES (?1,?2)",
            params![pl_rowid, name],
        )?;
        let page: Vec<u8> = self.conn.query_row(
            "SELECT data FROM view_mediaItemPlaylistsView_page WHERE pageKey='ROOTPAGE'",
            [],
            |r| r.get(0),
        )?;
        let mut page = page;
        page.extend_from_slice(&pl_rowid.to_le_bytes());
        self.conn.execute(
            "UPDATE view_mediaItemPlaylistsView_page SET data=?1, count=?2 WHERE pageKey='ROOTPAGE'",
            params![page, (page.len() / 8) as i64],
        )?;
        self.conn.execute(
            "INSERT INTO view_mediaItemPlaylistsView_map (rowid,pageKey) VALUES (?1,'ROOTPAGE')",
            [pl_rowid],
        )?;
        let mut item_rowids = Vec::new();
        for (iu, m) in items.iter().zip(media) {
            let rec = PlaylistItemRecord::new(iu, &uuid, m);
            self.conn.execute(
                "INSERT INTO database2 (collection, key, data) VALUES (?1, ?2, ?3)",
                params![
                    COLL_PLAYLIST_ITEMS,
                    iu,
                    tsaf::encode(&Value::Object(rec.object)).unwrap()
                ],
            )?;
            let r = self.conn.last_insert_rowid();
            item_rowids.push(r);
            self.conn.execute(
                "INSERT INTO relationship_relationship (name,src,dst,rules,manual) VALUES ('mediaItemPlaylistItem',?1,?2,2,0)",
                params![pl_rowid, r],
            )?;
            self.conn.execute(
                "INSERT INTO relationship_relationship (name,src,dst,rules,manual) VALUES ('mediaItemPlaylistItemPlaylist',?1,?2,4,0)",
                params![r, pl_rowid],
            )?;
        }
        if !item_rowids.is_empty() {
            let pk = format!("PAGE-{uuid}");
            let data: Vec<u8> = item_rowids.iter().flat_map(|r| r.to_le_bytes()).collect();
            self.conn.execute(
                "INSERT INTO view_mediaItemPlaylistView_page (pageKey,\"group\",prevPageKey,count,data) VALUES (?1,?2,NULL,?3,?4)",
                params![pk, uuid, item_rowids.len() as i64, data],
            )?;
            for r in &item_rowids {
                self.conn.execute(
                    "INSERT INTO view_mediaItemPlaylistView_map (rowid,pageKey) VALUES (?1,?2)",
                    params![r, pk],
                )?;
            }
        }
        Ok((uuid, items))
    }

    /// Simulate a native edit made inside "djay": reorder/remove/add items by
    /// rewriting rows exactly as the synthetic layout expects.
    pub fn native_set_items(
        &self,
        playlist: &str,
        media: &[(&str, Option<&str>)],
    ) -> rusqlite::Result<Vec<String>> {
        // (media key, existing item uuid) pairs.
        let data: Vec<u8> = self.conn.query_row(
            "SELECT data FROM database2 WHERE collection=?1 AND key=?2",
            params![COLL_PLAYLISTS, playlist],
            |r| r.get(0),
        )?;
        let doc = tsaf::decode(&data).unwrap();
        let mut rec = PlaylistRecord::from_object(doc.root.as_object().unwrap().clone()).unwrap();
        let old = rec.item_uuids();
        let mut new_ids = Vec::new();
        for (m, existing) in media {
            let id = match existing {
                Some(e) => e.to_string(),
                None => {
                    let id = uuid::Uuid::new_v4().to_string().to_uppercase();
                    let r = PlaylistItemRecord::new(&id, playlist, m);
                    self.conn.execute(
                        "INSERT INTO database2 (collection, key, data) VALUES (?1, ?2, ?3)",
                        params![
                            COLL_PLAYLIST_ITEMS,
                            id,
                            tsaf::encode(&Value::Object(r.object)).unwrap()
                        ],
                    )?;
                    id
                }
            };
            new_ids.push(id);
        }
        for o in old {
            if !new_ids.contains(&o) {
                self.conn.execute(
                    "DELETE FROM database2 WHERE collection=?1 AND key=?2",
                    params![COLL_PLAYLIST_ITEMS, o],
                )?;
            }
        }
        rec.set_item_uuids(&new_ids, None).unwrap();
        self.conn.execute(
            "UPDATE database2 SET data=?1 WHERE collection=?2 AND key=?3",
            params![
                tsaf::encode(&Value::Object(rec.object)).unwrap(),
                COLL_PLAYLISTS,
                playlist
            ],
        )?;
        Ok(new_ids)
    }

    pub fn native_rename(&self, playlist: &str, name: &str) -> rusqlite::Result<()> {
        let data: Vec<u8> = self.conn.query_row(
            "SELECT data FROM database2 WHERE collection=?1 AND key=?2",
            params![COLL_PLAYLISTS, playlist],
            |r| r.get(0),
        )?;
        let doc = tsaf::decode(&data).unwrap();
        let mut rec = PlaylistRecord::from_object(doc.root.as_object().unwrap().clone()).unwrap();
        rec.set_name(name).unwrap();
        self.conn.execute(
            "UPDATE database2 SET data=?1 WHERE collection=?2 AND key=?3",
            params![
                tsaf::encode(&Value::Object(rec.object)).unwrap(),
                COLL_PLAYLISTS,
                playlist
            ],
        )?;
        Ok(())
    }
}
