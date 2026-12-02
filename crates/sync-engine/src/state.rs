//! Device-local state, kept in its own SQLite database (never the djay DB):
//! links between shared and native playlists, the native shadow (baseline),
//! the last canonical snapshot, entry/track mappings, the durable outbox,
//! activity log, transfers and reservations.

use djaysync_core::{
    EntryId, OpKind, Operation, OperationId, PlaylistId, PlaylistState, Revision, Role, TrackId,
};
use djaysync_djay_adapter::reader::NativeItem;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::path::Path;

const SCHEMA_VERSION: i64 = 1;

const DDL: &str = r#"
CREATE TABLE IF NOT EXISTS kv (key TEXT PRIMARY KEY, value TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS links (
    playlist_id TEXT PRIMARY KEY,
    native_uuid TEXT,
    role TEXT NOT NULL,
    cursor INTEGER NOT NULL DEFAULT 0,
    canonical_json TEXT,
    baseline_json TEXT,
    media_policy TEXT NOT NULL DEFAULT 'metadata_only',
    upload_consent INTEGER NOT NULL DEFAULT 0,
    attention TEXT,
    created_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS entry_map (
    playlist_id TEXT NOT NULL,
    entry_id TEXT NOT NULL,
    native_item_uuid TEXT NOT NULL,
    PRIMARY KEY (playlist_id, entry_id),
    UNIQUE (playlist_id, native_item_uuid)
);
CREATE TABLE IF NOT EXISTS track_map (
    track_id TEXT PRIMARY KEY,
    native_key TEXT NOT NULL,
    source TEXT NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS track_map_key ON track_map(native_key);
CREATE TABLE IF NOT EXISTS outbox (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    playlist_id TEXT NOT NULL,
    op_id TEXT NOT NULL UNIQUE,
    op_json TEXT NOT NULL,
    created_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS activity (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    playlist_id TEXT NOT NULL,
    revision INTEGER,
    actor TEXT,
    summary TEXT NOT NULL,
    at TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS transfers (
    id TEXT PRIMARY KEY,
    playlist_id TEXT NOT NULL,
    track_id TEXT NOT NULL,
    direction TEXT NOT NULL CHECK (direction IN ('upload','download')),
    state TEXT NOT NULL,
    title TEXT NOT NULL,
    bytes_total INTEGER NOT NULL,
    bytes_done INTEGER NOT NULL DEFAULT 0,
    final_path TEXT,
    error TEXT,
    updated_at INTEGER NOT NULL,
    UNIQUE (playlist_id, track_id, direction)
);
"#;

/// The last native state observed or written by djaySync for a linked
/// playlist. Differences against it are the user's native edits.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NativeShadow {
    pub name: String,
    pub items: Vec<NativeItem>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MediaPolicy {
    MetadataOnly,
    Manual,
    Automatic,
}

impl MediaPolicy {
    pub fn as_str(self) -> &'static str {
        match self {
            MediaPolicy::MetadataOnly => "metadata_only",
            MediaPolicy::Manual => "manual",
            MediaPolicy::Automatic => "automatic",
        }
    }
    pub fn parse(s: &str) -> Self {
        match s {
            "manual" => MediaPolicy::Manual,
            "automatic" => MediaPolicy::Automatic,
            _ => MediaPolicy::MetadataOnly,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Link {
    pub playlist_id: PlaylistId,
    pub native_uuid: Option<String>,
    pub role: Role,
    pub cursor: Revision,
    pub canonical: Option<PlaylistState>,
    pub baseline: Option<NativeShadow>,
    pub media_policy: MediaPolicy,
    pub upload_consent: bool,
    pub attention: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Activity {
    pub playlist_id: PlaylistId,
    pub revision: Option<Revision>,
    pub actor: Option<String>,
    pub summary: String,
    pub at: String,
}

pub struct LocalState {
    pub conn: Connection,
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

impl LocalState {
    pub fn open(path: &Path) -> rusqlite::Result<Self> {
        let conn = Connection::open(path)?;
        Self::init(conn)
    }

    pub fn open_in_memory() -> rusqlite::Result<Self> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(conn: Connection) -> rusqlite::Result<Self> {
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "FULL")?;
        conn.execute_batch(DDL)?;
        conn.execute_batch(djaysync_media::hash::HashCache::DDL)?;
        conn.execute_batch(djaysync_media::quota::DDL)?;
        let v: Option<String> = conn
            .query_row(
                "SELECT value FROM kv WHERE key = 'schema_version'",
                [],
                |r| r.get(0),
            )
            .optional()?;
        match v.and_then(|s| s.parse::<i64>().ok()) {
            None => {
                conn.execute("INSERT OR REPLACE INTO kv (key, value) VALUES ('schema_version', ?1)", [SCHEMA_VERSION.to_string()])?;
            }
            Some(x) if x > SCHEMA_VERSION => {
                return Err(rusqlite::Error::InvalidParameterName(format!(
                    "local state was written by a newer djaySync (schema {x}); refusing to downgrade"
                )))
            }
            _ => {}
        }
        Ok(Self { conn })
    }

    pub fn kv_get(&self, key: &str) -> Option<String> {
        self.conn
            .query_row("SELECT value FROM kv WHERE key = ?1", [key], |r| r.get(0))
            .optional()
            .ok()
            .flatten()
    }
    pub fn kv_set(&self, key: &str, value: &str) -> rusqlite::Result<()> {
        self.conn
            .execute(
                "INSERT OR REPLACE INTO kv (key, value) VALUES (?1, ?2)",
                params![key, value],
            )
            .map(|_| ())
    }

    // ------------------------------------------------------------ links

    pub fn upsert_link(&self, l: &Link) -> rusqlite::Result<()> {
        self.conn.execute(
            "INSERT INTO links (playlist_id, native_uuid, role, cursor, canonical_json, baseline_json, media_policy, upload_consent, attention, created_at)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)
             ON CONFLICT(playlist_id) DO UPDATE SET native_uuid=excluded.native_uuid, role=excluded.role, cursor=excluded.cursor,
               canonical_json=excluded.canonical_json, baseline_json=excluded.baseline_json, media_policy=excluded.media_policy,
               upload_consent=excluded.upload_consent, attention=excluded.attention",
            params![
                l.playlist_id.to_string(),
                l.native_uuid,
                l.role.as_str(),
                l.cursor as i64,
                l.canonical.as_ref().map(|c| serde_json::to_string(c).unwrap_or_default()),
                l.baseline.as_ref().map(|b| serde_json::to_string(b).unwrap_or_default()),
                l.media_policy.as_str(),
                l.upload_consent,
                l.attention,
                now()
            ],
        )?;
        Ok(())
    }

    pub fn links(&self) -> rusqlite::Result<Vec<Link>> {
        let mut st = self.conn.prepare(
            "SELECT playlist_id, native_uuid, role, cursor, canonical_json, baseline_json, media_policy, upload_consent, attention FROM links ORDER BY created_at",
        )?;
        let rows = st.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, Option<String>>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, i64>(3)?,
                r.get::<_, Option<String>>(4)?,
                r.get::<_, Option<String>>(5)?,
                r.get::<_, String>(6)?,
                r.get::<_, bool>(7)?,
                r.get::<_, Option<String>>(8)?,
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (pid, native, role, cursor, canon, base, policy, consent, attention) = row?;
            let Ok(playlist_id) = pid.parse() else {
                continue;
            };
            out.push(Link {
                playlist_id,
                native_uuid: native,
                role: Role::parse(&role).unwrap_or(Role::Viewer),
                cursor: cursor as u64,
                canonical: canon.and_then(|j| serde_json::from_str(&j).ok()),
                baseline: base.and_then(|j| serde_json::from_str(&j).ok()),
                media_policy: MediaPolicy::parse(&policy),
                upload_consent: consent,
                attention,
            });
        }
        Ok(out)
    }

    pub fn link(&self, p: PlaylistId) -> rusqlite::Result<Option<Link>> {
        Ok(self.links()?.into_iter().find(|l| l.playlist_id == p))
    }

    /// Remove the link and its mappings; the native playlist is untouched.
    pub fn detach(&self, p: PlaylistId) -> rusqlite::Result<()> {
        let id = p.to_string();
        self.conn
            .execute("DELETE FROM links WHERE playlist_id = ?1", [&id])?;
        self.conn
            .execute("DELETE FROM entry_map WHERE playlist_id = ?1", [&id])?;
        self.conn
            .execute("DELETE FROM outbox WHERE playlist_id = ?1", [&id])?;
        Ok(())
    }

    // ------------------------------------------------------------ mappings

    pub fn entry_for_item(&self, p: PlaylistId, item: &str) -> Option<EntryId> {
        self.conn
            .query_row(
                "SELECT entry_id FROM entry_map WHERE playlist_id = ?1 AND native_item_uuid = ?2",
                params![p.to_string(), item],
                |r| r.get::<_, String>(0),
            )
            .optional()
            .ok()
            .flatten()
            .and_then(|s| s.parse().ok())
    }

    pub fn item_for_entry(&self, p: PlaylistId, e: EntryId) -> Option<String> {
        self.conn
            .query_row(
                "SELECT native_item_uuid FROM entry_map WHERE playlist_id = ?1 AND entry_id = ?2",
                params![p.to_string(), e.to_string()],
                |r| r.get(0),
            )
            .optional()
            .ok()
            .flatten()
    }

    pub fn map_entry(&self, p: PlaylistId, e: EntryId, item: &str) -> rusqlite::Result<()> {
        self.conn
            .execute(
                "INSERT OR REPLACE INTO entry_map (playlist_id, entry_id, native_item_uuid) VALUES (?1, ?2, ?3)",
                params![p.to_string(), e.to_string(), item],
            )
            .map(|_| ())
    }

    pub fn native_key_for_track(&self, t: TrackId) -> Option<String> {
        self.conn
            .query_row(
                "SELECT native_key FROM track_map WHERE track_id = ?1",
                [t.to_string()],
                |r| r.get(0),
            )
            .optional()
            .ok()
            .flatten()
    }

    pub fn tracks_for_native_key(&self, key: &str) -> Vec<TrackId> {
        let Ok(mut st) = self
            .conn
            .prepare("SELECT track_id FROM track_map WHERE native_key = ?1")
        else {
            return vec![];
        };
        st.query_map([key], |r| r.get::<_, String>(0))
            .map(|it| it.filter_map(|x| x.ok()?.parse().ok()).collect())
            .unwrap_or_default()
    }

    pub fn map_track(&self, t: TrackId, key: &str, source: &str) -> rusqlite::Result<()> {
        self.conn
            .execute(
                "INSERT OR REPLACE INTO track_map (track_id, native_key, source, updated_at) VALUES (?1, ?2, ?3, ?4)",
                params![t.to_string(), key, source, now()],
            )
            .map(|_| ())
    }

    pub fn unmap_track(&self, t: TrackId) -> rusqlite::Result<()> {
        self.conn
            .execute("DELETE FROM track_map WHERE track_id = ?1", [t.to_string()])
            .map(|_| ())
    }

    // ------------------------------------------------------------ outbox

    pub fn enqueue(&self, p: PlaylistId, kind: OpKind) -> rusqlite::Result<OperationId> {
        let op = Operation {
            op_id: OperationId::new(),
            kind,
        };
        self.conn.execute(
            "INSERT INTO outbox (playlist_id, op_id, op_json, created_at) VALUES (?1, ?2, ?3, ?4)",
            params![
                p.to_string(),
                op.op_id.to_string(),
                serde_json::to_string(&op).unwrap_or_default(),
                now()
            ],
        )?;
        Ok(op.op_id)
    }

    pub fn pending(&self, p: PlaylistId) -> rusqlite::Result<Vec<Operation>> {
        let mut st = self
            .conn
            .prepare("SELECT op_json FROM outbox WHERE playlist_id = ?1 ORDER BY seq")?;
        let v = st
            .query_map([p.to_string()], |r| r.get::<_, String>(0))?
            .filter_map(|r| r.ok().and_then(|j| serde_json::from_str(&j).ok()))
            .collect();
        Ok(v)
    }

    pub fn pending_count(&self) -> i64 {
        self.conn
            .query_row("SELECT COUNT(*) FROM outbox", [], |r| r.get(0))
            .unwrap_or(0)
    }

    pub fn ack(&self, op: OperationId) -> rusqlite::Result<()> {
        self.conn
            .execute("DELETE FROM outbox WHERE op_id = ?1", [op.to_string()])
            .map(|_| ())
    }

    // ------------------------------------------------------------ activity

    pub fn log(&self, a: &Activity) -> rusqlite::Result<()> {
        self.conn.execute(
            "INSERT INTO activity (playlist_id, revision, actor, summary, at) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![a.playlist_id.to_string(), a.revision.map(|r| r as i64), a.actor, a.summary, a.at],
        )?;
        // Bounded history.
        self.conn.execute(
            "DELETE FROM activity WHERE id <= (SELECT MAX(id) FROM activity) - 5000",
            [],
        )?;
        Ok(())
    }

    pub fn activity(&self, p: Option<PlaylistId>, limit: i64) -> rusqlite::Result<Vec<Activity>> {
        let mut st = self.conn.prepare(
            "SELECT playlist_id, revision, actor, summary, at FROM activity WHERE (?1 IS NULL OR playlist_id = ?1) ORDER BY id DESC LIMIT ?2",
        )?;
        let v = st
            .query_map(params![p.map(|x| x.to_string()), limit], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<i64>>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                ))
            })?
            .filter_map(|r| r.ok())
            .filter_map(|(p, rev, actor, s, at)| {
                Some(Activity {
                    playlist_id: p.parse().ok()?,
                    revision: rev.map(|r| r as u64),
                    actor,
                    summary: s,
                    at,
                })
            })
            .collect();
        Ok(v)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn outbox_survives_reopen() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("state.sqlite3");
        let pid = PlaylistId::new();
        {
            let s = LocalState::open(&p).unwrap();
            s.enqueue(pid, OpKind::PlaylistRename { name: "x".into() })
                .unwrap();
        }
        let s = LocalState::open(&p).unwrap();
        assert_eq!(s.pending(pid).unwrap().len(), 1);
        let op = s.pending(pid).unwrap()[0].op_id;
        s.ack(op).unwrap();
        assert_eq!(s.pending_count(), 0);
    }
}
