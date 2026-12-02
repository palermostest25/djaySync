//! The agent: owns the sync engine, runs cycles and transfers, and serves
//! IPC requests from the macOS app.

use crate::native::{self, AdapterWriter, NativeContext};
use crate::settings::Settings;
use djaysync_core::*;
use djaysync_djay_adapter::reader::{NativeLibrary, PlaylistKind};
use djaysync_platform::{volume, AppPaths, CredentialStore};
use djaysync_protocol::*;
use djaysync_sync_engine::state::MediaPolicy;
use djaysync_sync_engine::{
    transfer, ApiClient, CycleReport, Engine, LocalState, NativeWriter, PlaylistStatus,
    WriteAvailability,
};
use serde::Serialize;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::{Arc, RwLock};
use tokio::sync::{Mutex, Notify};

#[derive(Debug, Clone, Serialize, Default)]
pub struct AgentStatus {
    pub server_url: Option<String>,
    pub signed_in: bool,
    pub username: Option<String>,
    pub online: bool,
    pub last_sync_unix: Option<u64>,
    pub syncing: bool,
    pub paused: bool,
    pub performance_lock: bool,
    pub djay_running: bool,
    pub library_path: Option<String>,
    pub djay_version: Option<String>,
    pub compat_status: Option<String>,
    pub compat_reasons: Vec<String>,
    pub writes_enabled: bool,
    pub write_block_reason: Option<String>,
    pub pending_ops: i64,
    pub report: CycleReport,
    pub transfers: Vec<TransferRow>,
    pub library_error: Option<String>,
    /// Drives the menu bar icon badge.
    pub needs_attention: bool,
    /// Transient message, e.g. while djay is held during a sync.
    pub notice: Option<String>,
    /// True while djaySync is writing into djay's library.
    pub writing: bool,
    /// verified | experimental | read-only
    pub write_mode: String,
    pub version: String,
    /// Newer release available on GitHub (version), if any.
    pub update_available: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct TransferRow {
    pub id: String,
    pub playlist_id: String,
    pub direction: String,
    pub state: String,
    pub title: String,
    pub bytes_total: i64,
    pub bytes_done: i64,
    pub error: Option<String>,
}

pub struct Agent {
    pub paths: AppPaths,
    pub settings: RwLock<Settings>,
    pub store: Arc<dyn CredentialStore>,
    pub engine: Mutex<Option<Engine>>,
    pub native: Arc<RwLock<NativeContext>>,
    pub status: RwLock<AgentStatus>,
    pub trigger: Notify,
    pub shutdown: Notify,
    pub last_lib: RwLock<Option<Arc<NativeLibrary>>>,
}

fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn err(m: impl std::fmt::Display) -> String {
    m.to_string()
}

impl Agent {
    pub fn new(paths: AppPaths, store: Arc<dyn CredentialStore>) -> anyhow::Result<Arc<Self>> {
        paths.ensure()?;
        let settings = Settings::load(&paths.settings_file());
        let native = Arc::new(RwLock::new(NativeContext {
            backup_dir: settings
                .backup_dir
                .clone()
                .unwrap_or_else(|| paths.default_backup_dir()),
            journal_dir: paths.journal_dir(),
            snapshot_dir: paths.snapshot_dir(),
            min_free_reserve: settings.min_free_reserve_bytes,
            backup_retention: settings.backup_retention,
            write_consent: settings.write_consent,
            experimental_writes: settings.experimental_writes,
            performance_lock: settings.performance_lock,
            ..Default::default()
        }));
        let a = Arc::new(Self {
            paths,
            settings: RwLock::new(settings),
            store,
            engine: Mutex::new(None),
            native,
            status: RwLock::new(AgentStatus::default()),
            trigger: Notify::new(),
            shutdown: Notify::new(),
            last_lib: RwLock::new(None),
        });
        Ok(a)
    }

    /// (Re)create the engine for the configured server.
    pub async fn connect_engine(&self) -> Result<(), String> {
        let url = self
            .settings
            .read()
            .unwrap()
            .server_url
            .clone()
            .ok_or("No server is configured.")?;
        let client = Arc::new(ApiClient::new(&url, self.store.clone()).map_err(err)?);
        client.restore();
        let state = LocalState::open(&self.paths.state_db()).map_err(err)?;
        let writer: Arc<dyn NativeWriter> = Arc::new(AdapterWriter {
            ctx: self.native.clone(),
        });
        *self.engine.lock().await = Some(Engine::new(state, client, writer));
        Ok(())
    }

    fn save_settings(&self) -> Result<(), String> {
        let s = self.settings.read().unwrap().clone();
        s.validate()?;
        s.save(&self.paths.settings_file()).map_err(err)?;
        let mut n = self.native.write().unwrap();
        n.backup_dir = s
            .backup_dir
            .clone()
            .unwrap_or_else(|| self.paths.default_backup_dir());
        n.min_free_reserve = s.min_free_reserve_bytes;
        n.backup_retention = s.backup_retention;
        n.write_consent = s.write_consent;
        n.experimental_writes = s.experimental_writes;
        n.performance_lock = s.performance_lock;
        Ok(())
    }

    // ------------------------------------------------------------ cycle

    pub async fn run_cycle(&self) {
        {
            let mut st = self.status.write().unwrap();
            st.syncing = true;
        }
        let selected = self.settings.read().unwrap().library_db.clone();
        let native_ctx = self.native.clone();
        let lib =
            tokio::task::spawn_blocking(move || native::refresh(&native_ctx, selected.as_ref()))
                .await
                .ok()
                .flatten();
        let running = tokio::task::spawn_blocking(native::djay_running)
            .await
            .unwrap_or(true);
        let lib = lib.map(Arc::new);
        *self.last_lib.write().unwrap() = lib.clone();
        let mut guard = self.engine.lock().await;
        let report = match guard.as_mut() {
            Some(engine) => {
                let r = engine.cycle(lib.as_deref(), running).await;
                if let Some(lib) = lib.as_deref() {
                    self.run_transfers(engine, lib, &r).await;
                }
                Some((
                    r,
                    engine.state.pending_count(),
                    engine.client.session().map(|s| s.username),
                ))
            }
            None => None,
        };
        drop(guard);
        self.update_status(report, running).await;
    }

    async fn update_status(
        &self,
        report: Option<(CycleReport, i64, Option<String>)>,
        running: bool,
    ) {
        let transfers = self.transfer_rows().await;
        let s = self.settings.read().unwrap().clone();
        let n = self.native.read().unwrap().clone();
        let writer = AdapterWriter {
            ctx: self.native.clone(),
        };
        let avail = writer.availability();
        let mut st = self.status.write().unwrap();
        st.server_url = s.server_url.clone();
        st.paused = s.paused;
        st.performance_lock = s.performance_lock;
        st.djay_running = running;
        st.library_path = n.library.as_ref().map(|p| p.to_string_lossy().to_string());
        st.djay_version = n.app.as_ref().and_then(|a| a.version.clone());
        st.compat_status = n
            .report
            .as_ref()
            .map(|r| format!("{:?}", r.verdict.status).to_lowercase());
        st.compat_reasons = n
            .report
            .as_ref()
            .map(|r| r.verdict.reasons.clone())
            .unwrap_or_default();
        st.library_error = n.error.clone();
        st.writes_enabled = matches!(avail, WriteAvailability::Enabled(_));
        st.write_block_reason = match avail {
            WriteAvailability::Disabled(r) => Some(r),
            _ => None,
        };
        st.transfers = transfers;
        st.syncing = false;
        if let Some((r, pending, user)) = report {
            st.online = r.online;
            st.signed_in = r.signed_in;
            st.username = user;
            st.pending_ops = pending;
            if r.online {
                st.last_sync_unix = Some(now_unix());
            }
            st.report = r;
        }
        st.needs_attention = needs_attention(&st);
        st.write_mode = writer.mode().into();
        st.version = crate::VERSION.into();
    }

    async fn transfer_rows(&self) -> Vec<TransferRow> {
        let g = self.engine.lock().await;
        let Some(e) = g.as_ref() else { return vec![] };
        let Ok(mut st) = e.state.conn.prepare(
            "SELECT id, playlist_id, direction, state, title, bytes_total, bytes_done, error FROM transfers ORDER BY updated_at DESC LIMIT 200",
        ) else {
            return vec![];
        };
        st.query_map([], |r| {
            Ok(TransferRow {
                id: r.get(0)?,
                playlist_id: r.get(1)?,
                direction: r.get(2)?,
                state: r.get(3)?,
                title: r.get(4)?,
                bytes_total: r.get(5)?,
                bytes_done: r.get(6)?,
                error: r.get(7)?,
            })
        })
        .map(|it| it.filter_map(|x| x.ok()).collect())
        .unwrap_or_default()
    }

    /// Automatic transfers after a cycle (never during a performance lock).
    async fn run_transfers(&self, engine: &mut Engine, lib: &NativeLibrary, r: &CycleReport) {
        let s = self.settings.read().unwrap().clone();
        if s.performance_lock || s.paused {
            return;
        }
        for p in &r.playlists {
            let Ok(Some(link)) = engine.state.link(p.playlist_id) else {
                continue;
            };
            let Some(canon) = link.canonical.clone() else {
                continue;
            };
            // Downloads: automatic policy, permission, confirmed destination.
            if p.media_policy == MediaPolicy::Automatic && p.can_download {
                for m in p.missing.iter().filter(|m| m.asset_available) {
                    if let Some(t) = canon.tracks.get(&m.track_id) {
                        let _ = self.download_one(engine, p.playlist_id, t, &s).await;
                    }
                }
            }
            // Uploads: sender consent and permission; only files this device has.
            if link.upload_consent && p.can_upload {
                for e in &canon.entries {
                    let t = &canon.tracks[&e.track_id];
                    if t.asset_id.is_some() || t.sha256.is_none() {
                        continue;
                    }
                    let Some(key) = engine.state.native_key_for_track(t.track_id) else {
                        continue;
                    };
                    let Some(path) = lib.tracks.get(&key).and_then(|nt| nt.local_path.clone())
                    else {
                        continue;
                    };
                    let _ = self.upload_one(engine, p.playlist_id, t, &path).await;
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn record_transfer(
        engine: &Engine,
        p: PlaylistId,
        t: &TrackDescriptor,
        dir: &str,
        state: &str,
        done: u64,
        error: Option<String>,
        final_path: Option<&PathBuf>,
    ) {
        let id = format!("{dir}:{p}:{}", t.track_id);
        let _ = engine.state.conn.execute(
            "INSERT INTO transfers (id, playlist_id, track_id, direction, state, title, bytes_total, bytes_done, final_path, error, updated_at)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)
             ON CONFLICT(id) DO UPDATE SET state=excluded.state, bytes_done=excluded.bytes_done, final_path=COALESCE(excluded.final_path, final_path),
               error=excluded.error, updated_at=excluded.updated_at",
            rusqlite::params![
                id,
                p.to_string(),
                t.track_id.to_string(),
                dir,
                state,
                format!("{} – {}", t.artist, t.title),
                t.size_bytes.unwrap_or(0) as i64,
                done as i64,
                final_path.map(|p| p.to_string_lossy().to_string()),
                error,
                now_unix() as i64
            ],
        );
    }

    async fn download_one(
        &self,
        engine: &mut Engine,
        p: PlaylistId,
        t: &TrackDescriptor,
        s: &Settings,
    ) -> Result<PathBuf, String> {
        let (Some(dest), Some(vol)) = (s.music_dest.clone(), s.music_dest_volume.clone()) else {
            return Err("Choose where shared tracks are saved in Settings › Storage first.".into());
        };
        let used = managed_bytes(engine);
        Self::record_transfer(engine, p, t, "download", "active", 0, None, None);
        let client = engine.client.clone();
        let res = transfer::download(
            &client,
            &mut engine.state.conn,
            p,
            t,
            &transfer::DownloadTarget {
                dest: &dest,
                volume: &vol,
                min_free_reserve: s.min_free_reserve_bytes,
                music_used: used,
                music_limit: s.music_quota_bytes,
            },
            &|_, _| {},
        )
        .await;
        match res {
            Ok(path) => {
                Self::record_transfer(
                    engine,
                    p,
                    t,
                    "download",
                    "completed",
                    t.size_bytes.unwrap_or(0),
                    None,
                    Some(&path),
                );
                Ok(path)
            }
            Err(e) => {
                let state = match &e {
                    transfer::TransferError::DestinationDisconnected => "paused",
                    transfer::TransferError::Space(_) => "paused",
                    _ => "failed",
                };
                Self::record_transfer(
                    engine,
                    p,
                    t,
                    "download",
                    state,
                    0,
                    Some(e.to_string()),
                    None,
                );
                Err(e.to_string())
            }
        }
    }

    async fn upload_one(
        &self,
        engine: &mut Engine,
        p: PlaylistId,
        t: &TrackDescriptor,
        path: &std::path::Path,
    ) -> Result<(), String> {
        Self::record_transfer(engine, p, t, "upload", "active", 0, None, None);
        match transfer::upload(&engine.client, p, t, path, &|_, _| {}).await {
            Ok(_) => {
                Self::record_transfer(
                    engine,
                    p,
                    t,
                    "upload",
                    "completed",
                    t.size_bytes.unwrap_or(0),
                    None,
                    None,
                );
                Ok(())
            }
            Err(e) => {
                Self::record_transfer(
                    engine,
                    p,
                    t,
                    "upload",
                    "failed",
                    0,
                    Some(e.to_string()),
                    None,
                );
                Err(e.to_string())
            }
        }
    }

    // ------------------------------------------------------------ IPC

    pub async fn handle(self: &Arc<Self>, method: &str, params: Value) -> Result<Value, String> {
        let p = |k: &str| params.get(k).cloned().unwrap_or(Value::Null);
        let ps = |k: &str| params.get(k).and_then(|v| v.as_str()).map(str::to_string);
        let pid = || -> Result<PlaylistId, String> {
            ps("playlist_id")
                .ok_or("playlist_id required")?
                .parse()
                .map_err(err)
        };
        match method {
            "status" => {
                let mut st = self.status.read().unwrap().clone();
                // Live values that change in the middle of a cycle.
                let n = self.native.read().unwrap();
                st.notice = n.notice.lock().unwrap().clone();
                st.writing = n.writing.load(std::sync::atomic::Ordering::SeqCst);
                drop(n);
                Ok(serde_json::to_value(st).map_err(err)?)
            }
            "sync_now" => {
                self.run_cycle().await;
                Ok(serde_json::to_value(self.status.read().unwrap().clone()).map_err(err)?)
            }
            "discover_libraries" => {
                let home = djaysync_platform::paths::home_dir().ok_or("home folder unknown")?;
                Ok(json!({
                    "libraries": djaysync_djay_adapter::discovery::find_libraries(&home),
                    "apps": djaysync_djay_adapter::discovery::detect_apps(&home),
                }))
            }
            "compat_report" => {
                let n = self.native.read().unwrap();
                Ok(serde_json::to_value(&n.report).map_err(err)?)
            }
            "native_playlists" => {
                let lib = self
                    .last_lib
                    .read()
                    .unwrap()
                    .clone()
                    .ok_or("The djay library has not been read yet.")?;
                let g = self.engine.lock().await;
                let links = g
                    .as_ref()
                    .map(|e| e.state.links().unwrap_or_default())
                    .unwrap_or_default();
                let v: Vec<Value> = lib
                    .playlists
                    .iter()
                    .filter(|pl| pl.kind != PlaylistKind::Root)
                    .map(|pl| {
                        let shared = links.iter().find(|l| l.native_uuid.as_deref() == Some(pl.uuid.as_str())).map(|l| l.playlist_id.to_string());
                        let reason = match &pl.kind {
                            PlaylistKind::Folder => Some("Folders can't be shared".to_string()),
                            PlaylistKind::Unsupported(r) => Some(r.clone()),
                            _ if !pl.membership_consistent => Some("This playlist's entries could not be read consistently".into()),
                            _ => None,
                        };
                        json!({"uuid": pl.uuid, "name": pl.name, "count": pl.items.len(), "shareable": pl.is_shareable(), "reason": reason, "shared_playlist_id": shared})
                    })
                    .collect();
                Ok(Value::Array(v))
            }
            "preview_share" => {
                let lib = self
                    .last_lib
                    .read()
                    .unwrap()
                    .clone()
                    .ok_or("The djay library has not been read yet.")?;
                let u = ps("native_uuid").ok_or("native_uuid required")?;
                let pl = lib.playlist(&u).ok_or("Playlist not found")?;
                let tracks: Vec<Value> = pl
                    .items
                    .iter()
                    .map(|i| {
                        let t = lib.tracks.get(&i.media_item_uuid);
                        json!({
                            "title": t.map(|t| t.title.clone()).unwrap_or_default(),
                            "artist": t.map(|t| t.artist.clone()).unwrap_or_default(),
                            "duration_secs": t.and_then(|t| t.duration_secs),
                            "local_file": t.map(|t| t.local_path.is_some()).unwrap_or(false),
                            "streaming": t.and_then(|t| t.provider.as_ref().map(|p| p.0.clone())),
                        })
                    })
                    .collect();
                Ok(
                    json!({"name": pl.name, "count": pl.items.len(), "tracks": tracks,
                    "shared_fields": ["title", "artist", "album", "duration", "ISRC", "file fingerprint (SHA-256) and size", "streaming provider track ID"],
                    "never_shared": ["file locations", "other playlists", "history", "cues, grids and ratings", "your library"]}),
                )
            }
            "share" => {
                let lib = self
                    .last_lib
                    .read()
                    .unwrap()
                    .clone()
                    .ok_or("The djay library has not been read yet.")?;
                let u = ps("native_uuid").ok_or("native_uuid required")?;
                let media = p("media_sharing").as_bool().unwrap_or(false);
                let mut g = self.engine.lock().await;
                let e = g.as_mut().ok_or("Connect to a server first.")?;
                let sum = e.share(&lib, &u, media).await.map_err(err)?;
                drop(g);
                self.trigger.notify_one();
                Ok(serde_json::to_value(sum).map_err(err)?)
            }
            "invite" => {
                let req: CreateInviteRequest = serde_json::from_value(p("request")).map_err(err)?;
                let mut g = self.engine.lock().await;
                let e = g.as_mut().ok_or("Connect to a server first.")?;
                Ok(
                    serde_json::to_value(e.client.create_invite(pid()?, &req).await.map_err(err)?)
                        .map_err(err)?,
                )
            }
            "parse_invite" => {
                let text = ps("text").ok_or("text required")?;
                let t = text.trim();
                if let Some((server, code)) = parse_invite_deep_link(t) {
                    Ok(json!({"server_url": server, "code": code}))
                } else if t.starts_with("dsi_") && t.len() < 200 {
                    Ok(json!({"server_url": Value::Null, "code": t}))
                } else {
                    Err("That doesn't look like a djaySync invitation.".into())
                }
            }
            "preview_invite" => {
                // Unauthenticated; credentials are never sent to a server named in a link.
                let server = ps("server_url").ok_or("server_url required")?;
                let code = ps("code").ok_or("code required")?;
                let c = ApiClient::new(
                    &server,
                    Arc::new(djaysync_platform::credentials::MemoryStore::default()),
                )
                .map_err(err)?;
                Ok(
                    serde_json::to_value(c.preview_invite(&code).await.map_err(err)?)
                        .map_err(err)?,
                )
            }
            "accept_invite" => {
                let code = ps("code").ok_or("code required")?;
                let mut g = self.engine.lock().await;
                let e = g.as_mut().ok_or("Connect to a server first.")?;
                let sum = e.accept(&code).await.map_err(err)?;
                drop(g);
                self.trigger.notify_one();
                Ok(serde_json::to_value(sum).map_err(err)?)
            }
            "connect" => {
                let url = djaysync_sync_engine::client::validate_server_url(
                    &ps("server_url").ok_or("server_url required")?,
                )
                .map_err(err)?;
                let probe = ApiClient::new(
                    &url,
                    Arc::new(djaysync_platform::credentials::MemoryStore::default()),
                )
                .map_err(err)?;
                let info = probe.info().await.map_err(err)?;
                if info.protocol_version != PROTOCOL_VERSION {
                    return Err("This server needs a different version of djaySync.".into());
                }
                self.settings.write().unwrap().server_url = Some(url.clone());
                self.save_settings()?;
                self.connect_engine().await?;
                {
                    let mut st = self.status.write().unwrap();
                    st.server_url = Some(url);
                    st.signed_in = false;
                    st.username = None;
                }
                self.trigger.notify_one();
                Ok(serde_json::to_value(info).map_err(err)?)
            }
            "login" | "register" | "bootstrap" => {
                let mut g = self.engine.lock().await;
                let e = g.as_mut().ok_or("Connect to a server first.")?;
                let device = ps("device_name").unwrap_or_else(|| "Mac".into());
                let user = ps("username").ok_or("username required")?;
                let pw = ps("password").ok_or("password required")?;
                let s = match method {
                    "login" => e.client.login(&user, &pw, &device).await,
                    "register" => {
                        e.client
                            .register(&ps("code").ok_or("code required")?, &user, &pw, &device)
                            .await
                    }
                    _ => {
                        e.client
                            .bootstrap(&ps("token").ok_or("token required")?, &user, &pw, &device)
                            .await
                    }
                }
                .map_err(err)?;
                drop(g);
                {
                    let mut st = self.status.write().unwrap();
                    st.signed_in = true;
                    st.username = Some(s.username.clone());
                }
                self.trigger.notify_one();
                Ok(json!({"username": s.username, "is_admin": s.is_admin}))
            }
            "logout" => {
                let mut g = self.engine.lock().await;
                if let Some(e) = g.as_mut() {
                    let _ = e.client.logout().await;
                }
                drop(g);
                let mut st = self.status.write().unwrap();
                st.signed_in = false;
                st.username = None;
                Ok(Value::Null)
            }
            "shared_detail" => {
                let id = pid()?;
                let mut g = self.engine.lock().await;
                let e = g.as_mut().ok_or("Connect to a server first.")?;
                let link = e
                    .state
                    .link(id)
                    .map_err(err)?
                    .ok_or("Not shared on this Mac")?;
                let canon = link
                    .canonical
                    .clone()
                    .unwrap_or_else(|| PlaylistState::new(id, ""));
                let members = e.client.members(id).await.ok();
                let names: std::collections::HashMap<String, String> = members
                    .iter()
                    .flatten()
                    .map(|m| (m.account_id.to_string(), m.username.clone()))
                    .collect();
                let lib = self.last_lib.read().unwrap().clone();
                let entries: Vec<Value> = canon
                    .entries
                    .iter()
                    .map(|en| {
                        let t = &canon.tracks[&en.track_id];
                        let local = e
                            .state
                            .native_key_for_track(t.track_id)
                            .map(|k| lib.as_ref().map(|l| l.tracks.contains_key(&k)).unwrap_or(false))
                            .unwrap_or(false);
                        json!({"entry_id": en.entry_id, "title": t.title, "artist": t.artist, "duration_ms": t.duration_ms,
                               "available_locally": local, "audio_shared": t.asset_id.is_some(),
                               "added_by": names.get(&en.added_by.to_string())})
                    })
                    .collect();
                let activity = e.state.activity(Some(id), 100).map_err(err)?;
                let activity: Vec<Value> = activity
                    .into_iter()
                    .map(|a| {
                        json!({"summary": a.summary, "at": a.at, "revision": a.revision,
                                     "by": a.actor.and_then(|x| names.get(&x).cloned())})
                    })
                    .collect();
                Ok(
                    json!({"name": canon.name, "revision": canon.revision, "role": link.role, "entries": entries,
                          "members": members, "activity": activity, "media_policy": link.media_policy,
                          "upload_consent": link.upload_consent, "summary": e.summary(id)}),
                )
            }
            "set_media_policy" => {
                let id = pid()?;
                let mut g = self.engine.lock().await;
                let e = g.as_mut().ok_or("Connect to a server first.")?;
                let mut link = e
                    .state
                    .link(id)
                    .map_err(err)?
                    .ok_or("Not shared on this Mac")?;
                if let Some(pol) = ps("policy") {
                    let pol = MediaPolicy::parse(&pol);
                    if pol != MediaPolicy::MetadataOnly
                        && self.settings.read().unwrap().music_dest.is_none()
                    {
                        return Err(
                            "Choose where shared tracks are saved in Settings › Storage first."
                                .into(),
                        );
                    }
                    link.media_policy = pol;
                }
                if let Some(c) = p("upload_consent").as_bool() {
                    link.upload_consent = c;
                }
                e.state.upsert_link(&link).map_err(err)?;
                Ok(Value::Null)
            }
            "download_missing" => {
                let id = pid()?;
                let s = self.settings.read().unwrap().clone();
                if s.performance_lock {
                    return Err("Performance lock is on.".into());
                }
                let mut g = self.engine.lock().await;
                let e = g.as_mut().ok_or("Connect to a server first.")?;
                let link = e
                    .state
                    .link(id)
                    .map_err(err)?
                    .ok_or("Not shared on this Mac")?;
                let canon = link.canonical.ok_or("Not synchronised yet")?;
                let rep = self
                    .status
                    .read()
                    .unwrap()
                    .report
                    .playlists
                    .iter()
                    .find(|x| x.playlist_id == id)
                    .cloned();
                let mut done = 0;
                let mut errors = vec![];
                for m in rep
                    .map(|r| r.missing)
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|m| m.asset_available)
                {
                    if let Some(t) = canon.tracks.get(&m.track_id) {
                        match self.download_one(e, id, t, &s).await {
                            Ok(_) => done += 1,
                            Err(x) => errors.push(x),
                        }
                    }
                }
                drop(g);
                self.trigger.notify_one();
                Ok(json!({"downloaded": done, "errors": errors}))
            }
            "detach" => {
                let id = pid()?;
                let mut g = self.engine.lock().await;
                let e = g.as_mut().ok_or("Connect to a server first.")?;
                e.state.detach(id).map_err(err)?;
                Ok(Value::Null)
            }
            "leave" => {
                let id = pid()?;
                let mut g = self.engine.lock().await;
                let e = g.as_mut().ok_or("Connect to a server first.")?;
                let me = e.client.account().ok_or("Not signed in")?;
                e.client.remove_member(id, me).await.map_err(err)?;
                e.state.detach(id).map_err(err)?;
                Ok(Value::Null)
            }
            "delete_shared" => {
                // Owner-only; explicit. The native playlist in djay is kept.
                if p("confirm").as_bool() != Some(true) {
                    return Err("confirmation required".into());
                }
                let id = pid()?;
                let mut g = self.engine.lock().await;
                let e = g.as_mut().ok_or("Connect to a server first.")?;
                e.client.delete_playlist(id).await.map_err(err)?;
                e.state.detach(id).map_err(err)?;
                Ok(Value::Null)
            }
            "members" => {
                let mut g = self.engine.lock().await;
                let e = g.as_mut().ok_or("Connect to a server first.")?;
                Ok(
                    serde_json::to_value(e.client.members(pid()?).await.map_err(err)?)
                        .map_err(err)?,
                )
            }
            "remove_member" => {
                let a: AccountId = ps("account_id")
                    .ok_or("account_id required")?
                    .parse()
                    .map_err(err)?;
                let mut g = self.engine.lock().await;
                let e = g.as_mut().ok_or("Connect to a server first.")?;
                e.client.remove_member(pid()?, a).await.map_err(err)?;
                Ok(Value::Null)
            }
            "settings_get" => {
                Ok(serde_json::to_value(self.settings.read().unwrap().clone()).map_err(err)?)
            }
            "settings_set" => {
                let mut new: crate::settings::Settings =
                    serde_json::from_value(p("settings")).map_err(err)?;
                let old = self.settings.read().unwrap().clone();
                // The server is changed only through `connect`.
                new.server_url = old.server_url.clone();
                if new.music_dest != old.music_dest {
                    new.music_dest_volume = match &new.music_dest {
                        Some(d) => {
                            Some(volume::volume_of(d).ok_or("That folder is not available.")?)
                        }
                        None => None,
                    };
                } else {
                    new.music_dest_volume = old.music_dest_volume.clone();
                }
                if let Some(l) = &new.library_db {
                    djaysync_djay_adapter::db::validate_path(l).map_err(err)?;
                }
                new.validate()?;
                *self.settings.write().unwrap() = new;
                self.save_settings()?;
                self.trigger.notify_one();
                Ok(Value::Null)
            }
            "storage" => Ok(self.storage_report().await),
            "backups" => {
                let dir = self.native.read().unwrap().backup_dir.clone();
                Ok(
                    serde_json::to_value(djaysync_djay_adapter::backup::list_backups(&dir))
                        .map_err(err)?,
                )
            }
            "restore_backup" => {
                if p("confirm").as_bool() != Some(true) {
                    return Err("confirmation required".into());
                }
                let id = ps("id").ok_or("id required")?;
                let n = self.native.read().unwrap().clone();
                let live = n.library.ok_or("No library selected")?;
                let m = djaysync_djay_adapter::backup::list_backups(&n.backup_dir)
                    .into_iter()
                    .find(|m| m.id == id)
                    .ok_or("Backup not found")?;
                let probe = djaysync_djay_adapter::process::SystemProbe;
                let safety = tokio::task::spawn_blocking(move || {
                    djaysync_djay_adapter::backup::restore(
                        &n.backup_dir,
                        &m,
                        &live,
                        &probe,
                        n.min_free_reserve,
                    )
                })
                .await
                .map_err(err)?
                .map_err(err)?;
                Ok(json!({"safety_backup": safety.id}))
            }
            "set_paused" => {
                self.settings.write().unwrap().paused = p("paused").as_bool().unwrap_or(false);
                self.save_settings()?;
                Ok(Value::Null)
            }
            "set_performance_lock" => {
                self.settings.write().unwrap().performance_lock =
                    p("on").as_bool().unwrap_or(false);
                self.save_settings()?;
                Ok(Value::Null)
            }
            "check_update" => {
                let info = crate::updater::check(crate::VERSION).await?;
                self.status.write().unwrap().update_available =
                    info.available.then(|| info.latest.clone()).flatten();
                Ok(serde_json::to_value(info).map_err(err)?)
            }
            "install_update" => {
                let info = crate::updater::check(crate::VERSION).await?;
                if !info.available {
                    return Err("djaySync is up to date.".into());
                }
                let dir = self.paths.cache.join("updates");
                let file = crate::updater::download(&info, &dir).await?;
                let ui_pid = p("ui_pid").as_u64().map(|v| v as u32);
                crate::updater::install(&file, ui_pid)?;
                // Exit shortly so the new version can take over.
                let me = self.clone();
                tokio::spawn(async move {
                    tokio::time::sleep(std::time::Duration::from_millis(800)).await;
                    me.shutdown.notify_waiters();
                    tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                    std::process::exit(0);
                });
                Ok(json!({"installing": info.latest}))
            }
            "shutdown" => {
                self.shutdown.notify_waiters();
                Ok(Value::Null)
            }
            _ => Err(format!("unknown method {method}")),
        }
    }

    async fn storage_report(&self) -> Value {
        let s = self.settings.read().unwrap().clone();
        let n = self.native.read().unwrap().clone();
        let cache = s
            .cache_dir
            .clone()
            .unwrap_or_else(|| self.paths.cache.clone());
        let managed = {
            let g = self.engine.lock().await;
            g.as_ref().map(managed_bytes).unwrap_or(0)
        };
        let vol = |p: &std::path::Path| json!({"path": p, "free_bytes": volume::free_space(p), "used_bytes": dir_size(p)});
        let dest_state = match (&s.music_dest, &s.music_dest_volume) {
            (Some(d), Some(v)) => Some(format!("{:?}", volume::check(d, v)).to_lowercase()),
            _ => None,
        };
        json!({
            "cache": vol(&cache), "cache_quota_bytes": s.cache_quota_bytes,
            "music_dest": s.music_dest.as_ref().map(|d| vol(d)), "music_dest_state": dest_state,
            "managed_music_bytes": managed, "music_quota_bytes": s.music_quota_bytes,
            "backups": vol(&n.backup_dir), "backup_retention": s.backup_retention,
            "min_free_reserve_bytes": s.min_free_reserve_bytes,
        })
    }
}

/// Bytes of completed downloads that still exist on disk.
pub fn managed_bytes(e: &Engine) -> u64 {
    let Ok(mut st) = e.state.conn.prepare("SELECT final_path FROM transfers WHERE direction='download' AND state='completed' AND final_path IS NOT NULL") else {
        return 0;
    };
    st.query_map([], |r| r.get::<_, String>(0))
        .map(|it| {
            it.filter_map(|x| x.ok())
                .filter_map(|p| std::fs::metadata(p).ok())
                .map(|m| m.len())
                .sum()
        })
        .unwrap_or(0)
}

fn dir_size(p: &std::path::Path) -> u64 {
    let mut total = 0;
    let mut stack = vec![p.to_path_buf()];
    let mut visited = 0;
    while let Some(d) = stack.pop() {
        visited += 1;
        if visited > 100_000 {
            break;
        }
        if let Ok(rd) = std::fs::read_dir(&d) {
            for e in rd.flatten() {
                if let Ok(ft) = e.file_type() {
                    if ft.is_dir() {
                        stack.push(e.path());
                    } else if ft.is_file() {
                        total += e.metadata().map(|m| m.len()).unwrap_or(0);
                    }
                }
            }
        }
    }
    total
}

/// Whether a status needs the user's attention (for the menu bar icon).
pub fn needs_attention(s: &AgentStatus) -> bool {
    s.report
        .playlists
        .iter()
        .any(|p| matches!(p.status, PlaylistStatus::NeedsAttention { .. }))
        || s.library_error.is_some()
}
