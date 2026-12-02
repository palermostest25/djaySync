//! Fail-closed write pipeline for native playlist changes.
//!
//! The pipeline (docs/DB_ADAPTER.md, "Write safety") is:
//!
//! 1. capability gate (compatibility registry), shape gate, canonical gate;
//! 2. djay not running (probe failures count as running);
//! 3. exclusive agent operation lock;
//! 4. verified SQLite backup (refuse on failure / low space);
//! 5. durable recovery journal (`intent`);
//! 6. `BEGIN IMMEDIATE` with a bounded busy timeout; re-check djay;
//! 7. re-verify preconditions (no unsent native edits since planning);
//! 8. digest every unrelated table/row;
//! 9. apply the minimal row-level mutation;
//! 10. read back the exact intended state, `quick_check`, re-digest unrelated
//!     data, re-check djay; any mismatch rolls back;
//! 11. `COMMIT`, journal `committed`, verify again from a fresh read-only
//!     connection, journal `verified`.
//!
//! The YapDatabase auxiliary-table handling below models the layout observed
//! for djay Pro 5 by upstream projects (see docs/DB_ADAPTER.md). It is
//! exercised only against synthetic fixtures; no djay build is enabled for it
//! in the compatibility registry.

use crate::backup::{self, BackupConfig, BackupError, BackupManifest};
use crate::compat::Capabilities;
use crate::db::{self, DbError};
use crate::model::*;
use crate::process::DjayProbe;
use crate::reader::{self, NativeItem};
use crate::tsaf::{self, ArrayKind, Object, Value};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};

/// Field order of a playlist object created by this adapter. Must equal the
/// registry entry's `playlist_shape` for creation to be allowed.
pub const CREATE_SHAPE: &[&str] = &["uuid", "name", "parentUUID", "type", "itemUUIDs"];

const REL_ITEM: &str = "mediaItemPlaylistItem";
const REL_ITEM_PLAYLIST: &str = "mediaItemPlaylistItemPlaylist";
const REL_PARENT: &str = "mediaItemPlaylistParent";
const REL_CHILD: &str = "mediaItemPlaylistChild";
const T_REL: &str = "relationship_relationship";
const T_INDEX: &str = "secondaryIndex_mediaItemPlaylistIndex";
const T_PLV_MAP: &str = "view_mediaItemPlaylistView_map";
const T_PLV_PAGE: &str = "view_mediaItemPlaylistView_page";
const T_PLSV_MAP: &str = "view_mediaItemPlaylistsView_map";
const T_PLSV_PAGE: &str = "view_mediaItemPlaylistsView_page";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum NativeChange {
    CreatePlaylist {
        uuid: String,
        name: String,
        items: Vec<NativeItem>,
    },
    Rename {
        uuid: String,
        name: String,
    },
    SetItems {
        uuid: String,
        items: Vec<NativeItem>,
    },
}

impl NativeChange {
    pub fn playlist_uuid(&self) -> &str {
        match self {
            NativeChange::CreatePlaylist { uuid, .. }
            | NativeChange::Rename { uuid, .. }
            | NativeChange::SetItems { uuid, .. } => uuid,
        }
    }
}

/// Expected native state of a playlist before the write. `None` means the
/// playlist must not exist yet.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Precondition {
    pub playlist_uuid: String,
    pub content_hash: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WritePlan {
    pub changes: Vec<NativeChange>,
    pub preconditions: Vec<Precondition>,
}

pub struct WriteEnv<'a> {
    pub live: &'a Path,
    pub capabilities: Capabilities,
    /// Ordered playlist field names validated for this build.
    pub validated_shape: Option<Vec<String>>,
    pub probe: &'a dyn DjayProbe,
    pub backup_dir: &'a Path,
    pub journal_dir: &'a Path,
    pub min_free_reserve: u64,
    pub app_version: Option<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum WriteError {
    #[error("writing into djay is not enabled for this djay version: {0}")]
    Blocked(String),
    #[error("djay is running; changes will be applied after djay is quit")]
    DjayRunning,
    #[error("djay was launched while changes were being applied; nothing was changed")]
    DjayLaunchedDuringWrite,
    #[error("could not check whether djay is running ({0}); nothing was changed")]
    Probe(String),
    #[error("the playlist changed in djay since it was last read; re-syncing first")]
    Precondition(String),
    #[error("another djaySync operation is in progress")]
    Locked,
    #[error("backup failed, so nothing was changed: {0}")]
    Backup(#[from] BackupError),
    #[error("database error: {0}")]
    Db(#[from] DbError),
    #[error("verification failed, changes were rolled back: {0}")]
    Verification(String),
    #[error("unsupported library structure: {0}")]
    Unsupported(String),
    #[error("journal error: {0}")]
    Journal(#[from] std::io::Error),
    #[error("a previous write needs attention before new writes are allowed: {0}")]
    RecoveryRequired(String),
}

impl From<rusqlite::Error> for WriteError {
    fn from(e: rusqlite::Error) -> Self {
        WriteError::Db(DbError::Sqlite(e))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WriteOutcome {
    pub journal_id: String,
    pub backup: BackupManifest,
    pub post_hashes: BTreeMap<String, String>,
}

// ---------------------------------------------------------------- journal

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JournalState {
    Intent,
    Committed,
    Verified,
    Aborted,
    /// Could not determine the outcome; writes stay disabled until resolved.
    Uncertain,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JournalRecord {
    pub id: String,
    pub state: JournalState,
    pub plan: WritePlan,
    /// Expected content hash per touched playlist after the write.
    pub post_hashes: BTreeMap<String, String>,
    pub backup_id: Option<String>,
    pub note: Option<String>,
}

fn journal_path(dir: &Path, id: &str) -> PathBuf {
    dir.join(format!("write-{id}.json"))
}

fn save_journal(dir: &Path, rec: &JournalRecord) -> Result<(), std::io::Error> {
    backup::write_json_atomic(&journal_path(dir, &rec.id), rec)
}

pub fn load_journals(dir: &Path) -> Vec<JournalRecord> {
    let mut v: Vec<JournalRecord> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with("write-"))
        .filter_map(|e| serde_json::from_slice(&std::fs::read(e.path()).ok()?).ok())
        .collect();
    v.sort_by(|a, b| a.id.cmp(&b.id));
    v
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RecoveryResult {
    pub journal_id: String,
    pub resolved_as: JournalState,
}

/// Reconcile unfinished journals with the actual database state. Never
/// replays or restores; only classifies. Uncertain records block writes.
pub fn recover(
    live: &Path,
    journal_dir: &Path,
    snapshot_dir: &Path,
) -> Result<Vec<RecoveryResult>, WriteError> {
    let pending: Vec<JournalRecord> = load_journals(journal_dir)
        .into_iter()
        .filter(|r| matches!(r.state, JournalState::Intent | JournalState::Committed))
        .collect();
    if pending.is_empty() {
        return Ok(vec![]);
    }
    let snap = db::Snapshot::take(live, snapshot_dir)?;
    let lib = reader::read_library(snap.conn())?;
    let mut out = Vec::new();
    for mut rec in pending {
        let current: BTreeMap<String, Option<String>> = rec
            .plan
            .preconditions
            .iter()
            .map(|p| {
                (
                    p.playlist_uuid.clone(),
                    lib.playlist(&p.playlist_uuid)
                        .map(|x| x.content_hash.clone()),
                )
            })
            .collect();
        let is_post = rec
            .post_hashes
            .iter()
            .all(|(u, h)| current.get(u).cloned().flatten().as_deref() == Some(h));
        let is_pre = rec
            .plan
            .preconditions
            .iter()
            .all(|p| current.get(&p.playlist_uuid).cloned().flatten() == p.content_hash);
        rec.state = if is_post {
            JournalState::Verified
        } else if is_pre {
            JournalState::Aborted
        } else {
            JournalState::Uncertain
        };
        rec.note = Some("resolved by recovery".into());
        save_journal(journal_dir, &rec)?;
        out.push(RecoveryResult {
            journal_id: rec.id.clone(),
            resolved_as: rec.state,
        });
    }
    Ok(out)
}

pub fn uncertain_journals(journal_dir: &Path) -> Vec<JournalRecord> {
    load_journals(journal_dir)
        .into_iter()
        .filter(|r| r.state == JournalState::Uncertain)
        .collect()
}

// ---------------------------------------------------------------- lock

pub struct OpLock {
    _file: std::fs::File,
    #[cfg(not(unix))]
    path: PathBuf,
}

impl OpLock {
    pub fn acquire(dir: &Path) -> Result<Self, WriteError> {
        std::fs::create_dir_all(dir)?;
        let path = dir.join("write.lock");
        #[cfg(unix)]
        {
            use std::os::unix::io::AsRawFd;
            let f = std::fs::OpenOptions::new()
                .create(true)
                .truncate(false)
                .write(true)
                .open(&path)?;
            // SAFETY: valid fd owned by `f`.
            let rc = unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
            if rc != 0 {
                return Err(WriteError::Locked);
            }
            Ok(Self { _file: f })
        }
        #[cfg(not(unix))]
        {
            let f = std::fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(&path)
                .map_err(|_| WriteError::Locked)?;
            Ok(Self { _file: f, path })
        }
    }
}

#[cfg(not(unix))]
impl Drop for OpLock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

// ---------------------------------------------------------------- gates

fn check_capabilities(env: &WriteEnv, plan: &WritePlan) -> Result<(), WriteError> {
    let c = &env.capabilities;
    for ch in &plan.changes {
        let ok = match ch {
            NativeChange::CreatePlaylist { .. } => c.create_playlist,
            NativeChange::Rename { .. } => c.rename_playlist,
            NativeChange::SetItems { .. } => c.write_membership,
        };
        if !ok {
            return Err(WriteError::Blocked(format!(
                "capability for {} is not validated",
                change_label(ch)
            )));
        }
    }
    if plan
        .changes
        .iter()
        .any(|c| matches!(c, NativeChange::CreatePlaylist { .. }))
    {
        let shape = env
            .validated_shape
            .as_ref()
            .ok_or_else(|| WriteError::Blocked("no validated playlist shape".into()))?;
        if shape
            .iter()
            .map(String::as_str)
            .ne(CREATE_SHAPE.iter().copied())
        {
            return Err(WriteError::Blocked(
                "validated playlist shape differs from the creation template".into(),
            ));
        }
    }
    // Every touched playlist needs a precondition.
    let pre: BTreeSet<&str> = plan
        .preconditions
        .iter()
        .map(|p| p.playlist_uuid.as_str())
        .collect();
    for ch in &plan.changes {
        if !pre.contains(ch.playlist_uuid()) {
            return Err(WriteError::Precondition(format!(
                "no precondition for {}",
                ch.playlist_uuid()
            )));
        }
        validate_change(ch)?;
    }
    Ok(())
}

fn change_label(c: &NativeChange) -> &'static str {
    match c {
        NativeChange::CreatePlaylist { .. } => "creating playlists",
        NativeChange::Rename { .. } => "renaming playlists",
        NativeChange::SetItems { .. } => "changing playlist entries",
    }
}

fn validate_change(c: &NativeChange) -> Result<(), WriteError> {
    let check_uuid = |s: &str| {
        if s.is_empty()
            || s.len() > 64
            || !s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            Err(WriteError::Unsupported("invalid identifier".into()))
        } else {
            Ok(())
        }
    };
    check_uuid(c.playlist_uuid())?;
    let (name, items): (Option<&String>, Option<&Vec<NativeItem>>) = match c {
        NativeChange::CreatePlaylist { name, items, .. } => (Some(name), Some(items)),
        NativeChange::Rename { name, .. } => (Some(name), None),
        NativeChange::SetItems { items, .. } => (None, Some(items)),
    };
    if let Some(n) = name {
        djaysync_name_check(n)?;
    }
    if let Some(items) = items {
        let mut seen = BTreeSet::new();
        for it in items {
            check_uuid(&it.item_uuid)?;
            check_uuid(&it.media_item_uuid)?;
            if !seen.insert(&it.item_uuid) {
                return Err(WriteError::Unsupported("duplicate item id in plan".into()));
            }
        }
    }
    Ok(())
}

fn djaysync_name_check(n: &str) -> Result<(), WriteError> {
    if n.trim().is_empty()
        || n.chars().count() > 255
        || n.contains('\0')
        || n.chars().any(|c| c.is_control())
    {
        return Err(WriteError::Unsupported(
            "playlist name is not valid for djay".into(),
        ));
    }
    Ok(())
}

// ---------------------------------------------------------------- digest

/// Order-independent digest of every table, excluding rows the plan is
/// allowed to touch. Virtual tables are skipped (their shadow tables count).
fn unrelated_digest(
    conn: &Connection,
    touched_keys: &BTreeSet<(String, String)>,
) -> Result<String, WriteError> {
    let mut stmt = conn.prepare(
        "SELECT name, COALESCE(sql,'') FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name",
    )?;
    let tables: Vec<(String, String)> = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?;
    let mut top = Sha256::new();
    for (t, sql) in tables {
        if sql.to_ascii_uppercase().contains("VIRTUAL TABLE") {
            continue;
        }
        if [T_PLV_MAP, T_PLV_PAGE, T_PLSV_MAP, T_PLSV_PAGE, T_INDEX].contains(&t.as_str()) {
            continue; // derived index/view tables rewritten by the plan
        }
        let q = format!("SELECT * FROM \"{}\"", t.replace('"', "\"\""));
        let mut s = conn.prepare(&q)?;
        let cols = s.column_count();
        let names: Vec<String> = s.column_names().map(|s| s.to_string()).collect();
        let mut row_hashes = Vec::new();
        let mut rows = s.query([])?;
        while let Some(r) = rows.next()? {
            if t == "database2" {
                let c: String = r.get(names.iter().position(|n| n == "collection").unwrap_or(1))?;
                let k: String = r.get(names.iter().position(|n| n == "key").unwrap_or(2))?;
                if touched_keys.contains(&(c, k)) {
                    continue;
                }
            }
            if t == T_REL {
                let n: String = r.get(names.iter().position(|n| n == "name").unwrap_or(1))?;
                if [REL_ITEM, REL_ITEM_PLAYLIST, REL_PARENT, REL_CHILD].contains(&n.as_str()) {
                    continue;
                }
            }
            if t == "yap2" {
                let e: String = r.get(0)?;
                let k: String = r.get(1)?;
                if e.is_empty() && k == "snapshot" {
                    continue;
                }
            }
            let mut h = Sha256::new();
            for i in 0..cols {
                match r.get_ref(i)? {
                    rusqlite::types::ValueRef::Null => h.update([0]),
                    rusqlite::types::ValueRef::Integer(v) => {
                        h.update([1]);
                        h.update(v.to_le_bytes())
                    }
                    rusqlite::types::ValueRef::Real(v) => {
                        h.update([2]);
                        h.update(v.to_bits().to_le_bytes())
                    }
                    rusqlite::types::ValueRef::Text(v) => {
                        h.update([3]);
                        h.update((v.len() as u64).to_le_bytes());
                        h.update(v)
                    }
                    rusqlite::types::ValueRef::Blob(v) => {
                        h.update([4]);
                        h.update((v.len() as u64).to_le_bytes());
                        h.update(v)
                    }
                }
            }
            row_hashes.push(h.finalize());
        }
        row_hashes.sort();
        top.update(t.as_bytes());
        top.update([0]);
        for rh in row_hashes {
            top.update(rh);
        }
    }
    Ok(hex::encode(top.finalize()))
}

// ---------------------------------------------------------------- apply

/// Apply a plan following every safety gate. See module docs.
pub fn apply(
    env: &WriteEnv,
    plan: &WritePlan,
    snapshot_dir: &Path,
) -> Result<WriteOutcome, WriteError> {
    check_capabilities(env, plan)?;
    if !uncertain_journals(env.journal_dir).is_empty() {
        return Err(WriteError::RecoveryRequired(
            "an earlier write could not be confirmed".into(),
        ));
    }
    ensure_not_running(env)?;
    let _lock = OpLock::acquire(env.journal_dir)?;
    // Resolve any unfinished journals first (crash recovery).
    recover(env.live, env.journal_dir, snapshot_dir)?;
    if !uncertain_journals(env.journal_dir).is_empty() {
        return Err(WriteError::RecoveryRequired(
            "an earlier write could not be confirmed".into(),
        ));
    }
    ensure_not_running(env)?;

    // Verify preconditions against a consistent snapshot before backing up.
    let post_hashes = {
        let snap = db::Snapshot::take(env.live, snapshot_dir)?;
        let lib = reader::read_library(snap.conn())?;
        check_preconditions(&lib, plan)?;
        check_targets_writable(&lib, plan)?;
        expected_post_hashes(&lib, plan)
    };

    let manifest = backup::create_backup(
        env.live,
        &BackupConfig {
            dir: env.backup_dir,
            min_free_reserve: env.min_free_reserve,
            app_version: env.app_version.clone(),
            reason: "before applying shared playlist changes",
        },
    )?;

    let id = format!(
        "{}-{}",
        now_unix(),
        &uuid::Uuid::new_v4().simple().to_string()[..8]
    );
    let mut journal = JournalRecord {
        id: id.clone(),
        state: JournalState::Intent,
        plan: plan.clone(),
        post_hashes: post_hashes.clone(),
        backup_id: Some(manifest.id.clone()),
        note: None,
    };
    save_journal(env.journal_dir, &journal)?;

    let result = apply_in_transaction(env, plan, &post_hashes);
    match result {
        Ok(()) => {
            journal.state = JournalState::Committed;
            save_journal(env.journal_dir, &journal)?;
        }
        Err(e) => {
            journal.state = JournalState::Aborted;
            journal.note = Some(e.to_string());
            save_journal(env.journal_dir, &journal)?;
            return Err(e);
        }
    }

    // Independent verification from a fresh connection.
    let snap = db::Snapshot::take(env.live, snapshot_dir)?;
    let lib = reader::read_library(snap.conn())?;
    for (u, h) in &post_hashes {
        if lib.playlist(u).map(|p| &p.content_hash) != Some(h) {
            journal.state = JournalState::Uncertain;
            journal.note = Some(format!("post-commit verification failed for {u}"));
            save_journal(env.journal_dir, &journal)?;
            return Err(WriteError::RecoveryRequired(
                "post-commit verification failed".into(),
            ));
        }
    }
    journal.state = JournalState::Verified;
    save_journal(env.journal_dir, &journal)?;
    Ok(WriteOutcome {
        journal_id: id,
        backup: manifest,
        post_hashes,
    })
}

fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn ensure_not_running(env: &WriteEnv) -> Result<(), WriteError> {
    match env.probe.is_running() {
        Ok(false) => Ok(()),
        Ok(true) => Err(WriteError::DjayRunning),
        Err(e) => Err(WriteError::Probe(e.to_string())),
    }
}

fn check_preconditions(lib: &reader::NativeLibrary, plan: &WritePlan) -> Result<(), WriteError> {
    for p in &plan.preconditions {
        let cur = lib
            .playlist(&p.playlist_uuid)
            .map(|x| x.content_hash.clone());
        if cur != p.content_hash {
            return Err(WriteError::Precondition(p.playlist_uuid.clone()));
        }
    }
    Ok(())
}

fn check_targets_writable(lib: &reader::NativeLibrary, plan: &WritePlan) -> Result<(), WriteError> {
    for ch in &plan.changes {
        if let NativeChange::Rename { uuid, .. } | NativeChange::SetItems { uuid, .. } = ch {
            let p = lib
                .playlist(uuid)
                .ok_or_else(|| WriteError::Precondition(uuid.clone()))?;
            if !p.is_shareable() || !p.canonical {
                return Err(WriteError::Unsupported(format!(
                    "playlist has a structure djaySync cannot safely rewrite ({:?})",
                    p.kind
                )));
            }
        }
        let media: Vec<&str> = match ch {
            NativeChange::CreatePlaylist { items, .. } | NativeChange::SetItems { items, .. } => {
                items.iter().map(|i| i.media_item_uuid.as_str()).collect()
            }
            _ => vec![],
        };
        for m in media {
            if !lib.tracks.contains_key(m) {
                return Err(WriteError::Unsupported(
                    "plan references a track that is not in this library".into(),
                ));
            }
        }
    }
    Ok(())
}

fn expected_post_hashes(lib: &reader::NativeLibrary, plan: &WritePlan) -> BTreeMap<String, String> {
    let mut names: HashMap<String, String> = HashMap::new();
    let mut items: HashMap<String, Vec<NativeItem>> = HashMap::new();
    for p in &lib.playlists {
        names.insert(p.uuid.clone(), p.name.clone());
        items.insert(p.uuid.clone(), p.items.clone());
    }
    for ch in &plan.changes {
        match ch {
            NativeChange::CreatePlaylist {
                uuid,
                name,
                items: it,
            } => {
                names.insert(uuid.clone(), name.clone());
                items.insert(uuid.clone(), it.clone());
            }
            NativeChange::Rename { uuid, name } => {
                names.insert(uuid.clone(), name.clone());
            }
            NativeChange::SetItems { uuid, items: it } => {
                items.insert(uuid.clone(), it.clone());
            }
        }
    }
    let touched: BTreeSet<&str> = plan.changes.iter().map(|c| c.playlist_uuid()).collect();
    touched
        .into_iter()
        .filter_map(|u| {
            Some((
                u.to_string(),
                reader::content_hash(names.get(u)?, items.get(u)?),
            ))
        })
        .collect()
}

fn apply_in_transaction(
    env: &WriteEnv,
    plan: &WritePlan,
    post: &BTreeMap<String, String>,
) -> Result<(), WriteError> {
    let mut conn = db::open_read_write(env.live)?;
    db::check_yap_layout(&conn)?;
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|e| match &e {
            rusqlite::Error::SqliteFailure(f, _)
                if matches!(
                    f.code,
                    rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked
                ) =>
            {
                WriteError::Db(DbError::Busy)
            }
            _ => e.into(),
        })?;
    if env
        .probe
        .is_running()
        .map_err(|e| WriteError::Probe(e.to_string()))?
    {
        return Err(WriteError::DjayLaunchedDuringWrite);
    }
    // Preconditions inside the write lock.
    let lib = reader::read_library(&tx)?;
    check_preconditions(&lib, plan)?;
    check_targets_writable(&lib, plan)?;

    let touched = touched_keys(&tx, plan)?;
    let before = unrelated_digest(&tx, &touched)?;

    for ch in &plan.changes {
        apply_change(&tx, ch)?;
    }
    // Read back.
    let after_lib = reader::read_library(&tx)?;
    for ch in &plan.changes {
        let u = ch.playlist_uuid();
        let p = after_lib
            .playlist(u)
            .ok_or_else(|| WriteError::Verification(format!("{u} missing after write")))?;
        if !p.is_shareable() || !p.canonical {
            return Err(WriteError::Verification(format!(
                "{u} is not a consistent static playlist after write"
            )));
        }
        match ch {
            NativeChange::CreatePlaylist { name, items, .. } => {
                if &p.name != name || &p.items != items {
                    return Err(WriteError::Verification(
                        "created playlist differs from plan".into(),
                    ));
                }
            }
            NativeChange::Rename { name, .. } => {
                if &p.name != name {
                    return Err(WriteError::Verification("rename not applied".into()));
                }
            }
            NativeChange::SetItems { items, .. } => {
                if &p.items != items {
                    return Err(WriteError::Verification("entries differ from plan".into()));
                }
            }
        }
        if post.get(u) != Some(&p.content_hash) {
            return Err(WriteError::Verification(
                "content hash differs from plan".into(),
            ));
        }
    }
    let qc = db::quick_check(&tx)?;
    if qc != "ok" {
        return Err(WriteError::Verification(format!("quick_check: {qc}")));
    }
    let after = unrelated_digest(&tx, &touched_keys(&tx, plan)?)?;
    if before != after {
        return Err(WriteError::Verification(
            "unrelated library data would change".into(),
        ));
    }
    if env
        .probe
        .is_running()
        .map_err(|e| WriteError::Probe(e.to_string()))?
    {
        return Err(WriteError::DjayLaunchedDuringWrite);
    }
    tx.commit()?;
    Ok(())
}

/// database2 (collection, key) pairs that the plan may change.
fn touched_keys(
    conn: &Connection,
    plan: &WritePlan,
) -> Result<BTreeSet<(String, String)>, WriteError> {
    let mut s = BTreeSet::new();
    for ch in &plan.changes {
        let u = ch.playlist_uuid().to_string();
        s.insert((COLL_PLAYLISTS.to_string(), u.clone()));
        // Existing items of the playlist and planned items.
        let mut stmt = conn.prepare("SELECT key, data FROM database2 WHERE collection = ?1")?;
        let mut rows = stmt.query([COLL_PLAYLIST_ITEMS])?;
        while let Some(r) = rows.next()? {
            let key: String = r.get(0)?;
            let data: Vec<u8> = r.get::<_, Option<Vec<u8>>>(1)?.unwrap_or_default();
            if let Ok(d) = tsaf::decode(&data) {
                if d.root.as_object().and_then(|o| o.get_str("playlistUUID")) == Some(u.as_str()) {
                    s.insert((COLL_PLAYLIST_ITEMS.to_string(), key));
                }
            }
        }
        if let NativeChange::CreatePlaylist { items, .. } | NativeChange::SetItems { items, .. } =
            ch
        {
            for it in items {
                s.insert((COLL_PLAYLIST_ITEMS.to_string(), it.item_uuid.clone()));
            }
        }
    }
    Ok(s)
}

fn rowid_of(conn: &Connection, coll: &str, key: &str) -> Result<Option<i64>, WriteError> {
    Ok(conn
        .query_row(
            "SELECT rowid FROM database2 WHERE collection=?1 AND key=?2",
            [coll, key],
            |r| r.get(0),
        )
        .optional()?)
}

fn apply_change(conn: &Connection, ch: &NativeChange) -> Result<(), WriteError> {
    match ch {
        NativeChange::CreatePlaylist { uuid, name, items } => {
            if rowid_of(conn, COLL_PLAYLISTS, uuid)?.is_some() {
                return Err(WriteError::Precondition("playlist already exists".into()));
            }
            let root_rowid = rowid_of(conn, COLL_PLAYLISTS, ROOT_PLAYLIST_KEY)?
                .ok_or_else(|| WriteError::Unsupported("djay's library has no playlist root yet. Create any playlist in djay once, quit djay, and sync again.".into()))?;
            let obj = Object::new(CLASS_PLAYLIST)
                .with("uuid", Value::Str(uuid.clone()))
                .with("name", Value::Str(name.clone()))
                .with("parentUUID", Value::Str(ROOT_PLAYLIST_KEY.into()))
                .with("type", Value::Marker2E)
                .with("itemUUIDs", Value::Array(ArrayKind::B, vec![]));
            let blob = tsaf::encode(&Value::Object(obj))
                .map_err(|e| WriteError::Unsupported(e.to_string()))?;
            conn.execute(
                "INSERT INTO database2 (collection, key, data, metadata) VALUES (?1, ?2, ?3, NULL)",
                params![COLL_PLAYLISTS, uuid, blob],
            )?;
            let pl_rowid = conn.last_insert_rowid();
            if db::table_exists(conn, T_REL)? {
                conn.execute(
                    &format!("INSERT INTO {T_REL} (name, src, dst, rules, manual) VALUES (?1, ?2, ?3, 4, 0)"),
                    params![REL_PARENT, pl_rowid, root_rowid],
                )?;
                conn.execute(
                    &format!("INSERT INTO {T_REL} (name, src, dst, rules, manual) VALUES (?1, ?2, ?3, 2, 0)"),
                    params![REL_CHILD, root_rowid, pl_rowid],
                )?;
            }
            if db::table_exists(conn, T_INDEX)? {
                conn.execute(
                    &format!("INSERT INTO {T_INDEX} (rowid, name) VALUES (?1, ?2)"),
                    params![pl_rowid, name],
                )?;
            }
            if db::table_exists(conn, T_PLSV_PAGE)? {
                append_to_single_page(conn, T_PLSV_MAP, T_PLSV_PAGE, ROOT_PLAYLIST_KEY, pl_rowid)?;
            }
            set_items(conn, uuid, pl_rowid, items)?;
        }
        NativeChange::Rename { uuid, name } => {
            let (rowid, blob) = reader::playlist_blob(conn, uuid)?
                .ok_or_else(|| WriteError::Precondition(uuid.clone()))?;
            let doc = tsaf::decode_canonical(&blob)
                .map_err(|e| WriteError::Unsupported(e.to_string()))?;
            let mut rec = PlaylistRecord::from_object(
                doc.root.as_object().cloned().unwrap_or(Object::new("")),
            )
            .map_err(|e| WriteError::Unsupported(e.to_string()))?;
            rec.set_name(name)
                .map_err(|e| WriteError::Unsupported(e.to_string()))?;
            let out = tsaf::encode(&Value::Object(rec.object))
                .map_err(|e| WriteError::Unsupported(e.to_string()))?;
            conn.execute(
                "UPDATE database2 SET data = ?1 WHERE rowid = ?2",
                params![out, rowid],
            )?;
            if db::table_exists(conn, T_INDEX)? {
                conn.execute(
                    &format!("INSERT OR REPLACE INTO {T_INDEX} (rowid, name) VALUES (?1, ?2)"),
                    params![rowid, name],
                )?;
            }
        }
        NativeChange::SetItems { uuid, items } => {
            let rowid = rowid_of(conn, COLL_PLAYLISTS, uuid)?
                .ok_or_else(|| WriteError::Precondition(uuid.clone()))?;
            set_items(conn, uuid, rowid, items)?;
        }
    }
    bump_snapshot(conn)?;
    Ok(())
}

/// Replace the ordered membership of a playlist: keeps item rows that remain,
/// deletes removed ones, inserts new ones, rewrites `itemUUIDs`, relationship
/// edges and the membership view page.
fn set_items(
    conn: &Connection,
    uuid: &str,
    pl_rowid: i64,
    items: &[NativeItem],
) -> Result<(), WriteError> {
    let (_, blob) =
        reader::playlist_blob(conn, uuid)?.ok_or_else(|| WriteError::Precondition(uuid.into()))?;
    let doc = tsaf::decode_canonical(&blob).map_err(|e| WriteError::Unsupported(e.to_string()))?;
    let mut rec =
        PlaylistRecord::from_object(doc.root.as_object().cloned().unwrap_or(Object::new("")))
            .map_err(|e| WriteError::Unsupported(e.to_string()))?;
    let old: Vec<String> = rec.item_uuids();
    let wanted: BTreeSet<&str> = items.iter().map(|i| i.item_uuid.as_str()).collect();

    // Delete removed item rows and their edges.
    for o in &old {
        if !wanted.contains(o.as_str()) {
            if let Some(r) = rowid_of(conn, COLL_PLAYLIST_ITEMS, o)? {
                delete_item_row(conn, r)?;
            }
        }
    }
    // Insert or verify kept/new items.
    let mut rowids = Vec::with_capacity(items.len());
    for it in items {
        match rowid_of(conn, COLL_PLAYLIST_ITEMS, &it.item_uuid)? {
            Some(r) => {
                // Existing item: must belong to this playlist and the same media item.
                let data: Vec<u8> =
                    conn.query_row("SELECT data FROM database2 WHERE rowid=?1", [r], |x| {
                        x.get(0)
                    })?;
                let d = tsaf::decode_canonical(&data)
                    .map_err(|e| WriteError::Unsupported(e.to_string()))?;
                let ir = PlaylistItemRecord::from_object(
                    d.root.as_object().cloned().unwrap_or(Object::new("")),
                )
                .map_err(|e| WriteError::Unsupported(e.to_string()))?;
                if ir.playlist_uuid() != Some(uuid)
                    || ir.media_item_uuid() != Some(it.media_item_uuid.as_str())
                {
                    return Err(WriteError::Unsupported(
                        "item id collides with an unrelated item".into(),
                    ));
                }
                rowids.push(r);
            }
            None => {
                let rec = PlaylistItemRecord::new(&it.item_uuid, uuid, &it.media_item_uuid);
                let b = tsaf::encode(&Value::Object(rec.object))
                    .map_err(|e| WriteError::Unsupported(e.to_string()))?;
                conn.execute(
                    "INSERT INTO database2 (collection, key, data, metadata) VALUES (?1, ?2, ?3, NULL)",
                    params![COLL_PLAYLIST_ITEMS, it.item_uuid, b],
                )?;
                let r = conn.last_insert_rowid();
                if db::table_exists(conn, T_REL)? {
                    conn.execute(
                        &format!("INSERT INTO {T_REL} (name, src, dst, rules, manual) VALUES (?1, ?2, ?3, 2, 0)"),
                        params![REL_ITEM, pl_rowid, r],
                    )?;
                    conn.execute(
                        &format!("INSERT INTO {T_REL} (name, src, dst, rules, manual) VALUES (?1, ?2, ?3, 4, 0)"),
                        params![REL_ITEM_PLAYLIST, r, pl_rowid],
                    )?;
                }
                rowids.push(r);
            }
        }
    }
    let ids: Vec<String> = items.iter().map(|i| i.item_uuid.clone()).collect();
    rec.set_item_uuids(&ids, None)
        .map_err(|e| WriteError::Unsupported(e.to_string()))?;
    let out = tsaf::encode(&Value::Object(rec.object))
        .map_err(|e| WriteError::Unsupported(e.to_string()))?;
    conn.execute(
        "UPDATE database2 SET data = ?1 WHERE rowid = ?2",
        params![out, pl_rowid],
    )?;

    if db::table_exists(conn, T_PLV_PAGE)? {
        rewrite_group_page(conn, T_PLV_MAP, T_PLV_PAGE, uuid, &rowids)?;
    }
    Ok(())
}

fn delete_item_row(conn: &Connection, rowid: i64) -> Result<(), WriteError> {
    conn.execute("DELETE FROM database2 WHERE rowid = ?1", [rowid])?;
    if db::table_exists(conn, T_REL)? {
        conn.execute(
            &format!("DELETE FROM {T_REL} WHERE name IN (?1, ?2) AND (src = ?3 OR dst = ?3)"),
            params![REL_ITEM, REL_ITEM_PLAYLIST, rowid],
        )?;
    }
    if db::table_exists(conn, T_PLV_MAP)? {
        conn.execute(
            &format!("DELETE FROM {T_PLV_MAP} WHERE rowid = ?1"),
            [rowid],
        )?;
    }
    Ok(())
}

fn group_pages(
    conn: &Connection,
    page_table: &str,
    group: &str,
) -> Result<Vec<(String, Vec<u8>)>, WriteError> {
    let mut s = conn.prepare(&format!(
        "SELECT pageKey, data FROM {page_table} WHERE \"group\" = ?1"
    ))?;
    let v = s
        .query_map([group], |r| {
            Ok((
                r.get(0)?,
                r.get::<_, Option<Vec<u8>>>(1)?.unwrap_or_default(),
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(v)
}

fn pack(rowids: &[i64]) -> Vec<u8> {
    rowids.iter().flat_map(|r| r.to_le_bytes()).collect()
}

fn unpack(data: &[u8]) -> Option<Vec<i64>> {
    if !data.len().is_multiple_of(8) {
        return None;
    }
    Some(
        data.as_chunks::<8>()
            .0
            .iter()
            .map(|c| i64::from_le_bytes(*c))
            .collect(),
    )
}

fn append_to_single_page(
    conn: &Connection,
    map: &str,
    page: &str,
    group: &str,
    rowid: i64,
) -> Result<(), WriteError> {
    let pages = group_pages(conn, page, group)?;
    if pages.len() != 1 {
        return Err(WriteError::Unsupported(format!(
            "{} view pages for the playlist list",
            pages.len()
        )));
    }
    let (pk, data) = &pages[0];
    let mut ids = unpack(data)
        .ok_or_else(|| WriteError::Unsupported("unexpected view page encoding".into()))?;
    ids.push(rowid);
    conn.execute(
        &format!("UPDATE {page} SET count = ?1, data = ?2 WHERE pageKey = ?3"),
        params![ids.len() as i64, pack(&ids), pk],
    )?;
    conn.execute(
        &format!("INSERT INTO {map} (rowid, pageKey) VALUES (?1, ?2)"),
        params![rowid, pk],
    )?;
    Ok(())
}

fn rewrite_group_page(
    conn: &Connection,
    map: &str,
    page: &str,
    group: &str,
    rowids: &[i64],
) -> Result<(), WriteError> {
    let pages = group_pages(conn, page, group)?;
    if pages.len() > 1 {
        return Err(WriteError::Unsupported(
            "playlist view spans several pages".into(),
        ));
    }
    if let Some((pk, data)) = pages.first() {
        let old = unpack(data)
            .ok_or_else(|| WriteError::Unsupported("unexpected view page encoding".into()))?;
        for r in old {
            conn.execute(
                &format!("DELETE FROM {map} WHERE rowid = ?1 AND pageKey = ?2"),
                params![r, pk],
            )?;
        }
        if rowids.is_empty() {
            conn.execute(&format!("DELETE FROM {page} WHERE pageKey = ?1"), [pk])?;
        } else {
            conn.execute(
                &format!("UPDATE {page} SET count = ?1, data = ?2 WHERE pageKey = ?3"),
                params![rowids.len() as i64, pack(rowids), pk],
            )?;
            for r in rowids {
                conn.execute(
                    &format!("INSERT OR REPLACE INTO {map} (rowid, pageKey) VALUES (?1, ?2)"),
                    params![r, pk],
                )?;
            }
        }
    } else if !rowids.is_empty() {
        let pk = uuid::Uuid::new_v4().to_string().to_uppercase();
        conn.execute(
            &format!("INSERT INTO {page} (pageKey, \"group\", prevPageKey, count, data) VALUES (?1, ?2, NULL, ?3, ?4)"),
            params![pk, group, rowids.len() as i64, pack(rowids)],
        )?;
        for r in rowids {
            conn.execute(
                &format!("INSERT OR REPLACE INTO {map} (rowid, pageKey) VALUES (?1, ?2)"),
                params![r, pk],
            )?;
        }
    }
    Ok(())
}

fn bump_snapshot(conn: &Connection) -> Result<(), WriteError> {
    if !db::table_exists(conn, "yap2")? {
        return Ok(());
    }
    let ty: Option<String> = conn
        .query_row(
            "SELECT typeof(data) FROM yap2 WHERE extension = '' AND key = 'snapshot'",
            [],
            |r| r.get(0),
        )
        .optional()?;
    match ty.as_deref() {
        Some("integer") => {
            conn.execute(
                "UPDATE yap2 SET data = data + 1 WHERE extension = '' AND key = 'snapshot'",
                [],
            )?;
            Ok(())
        }
        None => Ok(()),
        Some(other) => Err(WriteError::Unsupported(format!(
            "unexpected yap2 snapshot type {other}"
        ))),
    }
}
