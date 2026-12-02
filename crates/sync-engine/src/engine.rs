//! Reconciliation between native djay playlists and shared playlists.
//!
//! One cycle, per linked playlist:
//! 1. **Observe** — compare the native playlist with its shadow (the last
//!    native state djaySync observed or wrote). Differences are the user's own
//!    edits made in djay; they become operations in the durable outbox and the
//!    shadow advances. Self-written changes never echo because the shadow is
//!    set to exactly what was written.
//! 2. **Push** pending operations (idempotent by op ID), then **pull** events
//!    (or a snapshot when the cursor is too old) into the canonical state.
//! 3. **Project** canonical state plus still-pending local ops.
//! 4. **Materialise** the projection into djay — only through the gated
//!    adapter, only when djay is closed, with a precondition on the exact
//!    native state that was observed, so unsent native edits are never
//!    overwritten. Entries whose audio is not available locally are left out
//!    (reported as missing) rather than written as broken references.

use crate::client::{ApiClient, ClientError};
use crate::state::{Activity, Link, LocalState, MediaPolicy, NativeShadow};
use djaysync_core::*;
use djaysync_djay_adapter::compat::Capabilities;
use djaysync_djay_adapter::reader::{self, NativeItem, NativeLibrary, NativeTrack};
use djaysync_djay_adapter::writer::{NativeChange, Precondition, WriteError, WritePlan};
use djaysync_media::hash::HashCache;
use djaysync_media::matching::{match_track, LocalTrack, MatchResult};
use djaysync_protocol::*;
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

/// Whether native writes are possible on this device, and why not.
#[derive(Debug, Clone, PartialEq)]
pub enum WriteAvailability {
    Enabled(Capabilities),
    Disabled(String),
}

/// Applies a plan to the native library (the gated adapter in production).
pub trait NativeWriter: Send + Sync {
    fn availability(&self) -> WriteAvailability;
    fn apply(&self, plan: &WritePlan) -> Result<(), WriteError>;
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum PlaylistStatus {
    /// No pending ops, media policy satisfied, native state verified at the
    /// server revision.
    UpToDate,
    /// Shared state is current but some entries are not playable here.
    MissingFiles {
        count: usize,
    },
    /// Changes are ready but djay is running.
    WaitingForDjay,
    /// Writing into djay is not enabled; shared metadata is still synced.
    MetadataSynced {
        reason: String,
    },
    /// Server unreachable; local edits are queued.
    Offline,
    NeedsAttention {
        reason: String,
    },
}

#[derive(Debug, Clone, Serialize)]
pub struct MissingTrack {
    pub track_id: TrackId,
    pub title: String,
    pub artist: String,
    pub asset_available: bool,
    /// Native keys of possible (unconfirmed) matches.
    pub suggestions: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PlaylistReport {
    pub playlist_id: PlaylistId,
    pub name: String,
    pub role: Role,
    pub revision: Revision,
    pub native_uuid: Option<String>,
    pub pending_ops: usize,
    pub entry_count: usize,
    pub status: PlaylistStatus,
    pub missing: Vec<MissingTrack>,
    pub media_sharing: bool,
    pub can_download: bool,
    pub can_upload: bool,
    pub media_policy: MediaPolicy,
    /// The user agreed to upload their own files for this playlist.
    pub upload_consent: bool,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct CycleReport {
    pub online: bool,
    pub signed_in: bool,
    pub playlists: Vec<PlaylistReport>,
    pub errors: Vec<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum EngineError {
    #[error(transparent)]
    Client(#[from] ClientError),
    #[error("local state error: {0}")]
    State(#[from] rusqlite::Error),
    #[error("{0}")]
    Invalid(String),
}

pub struct Engine {
    pub state: LocalState,
    pub client: Arc<ApiClient>,
    pub writer: Arc<dyn NativeWriter>,
    summaries: HashMap<PlaylistId, PlaylistSummary>,
}

fn now_rfc3339() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    format!("@{secs}")
}

fn new_native_uuid() -> String {
    uuid::Uuid::new_v4().to_string().to_uppercase()
}

impl Engine {
    pub fn new(state: LocalState, client: Arc<ApiClient>, writer: Arc<dyn NativeWriter>) -> Self {
        Self {
            state,
            client,
            writer,
            summaries: HashMap::new(),
        }
    }

    // ------------------------------------------------------------ descriptors

    /// Build the minimal shareable descriptor for a native track. Local
    /// files are identified by full-file SHA-256; paths never leave the
    /// device.
    fn descriptor(
        &self,
        t: Option<&NativeTrack>,
        key: &str,
        reuse: Option<&TrackDescriptor>,
    ) -> TrackDescriptor {
        let mut d = TrackDescriptor {
            track_id: TrackId::new(),
            title: t.map(|t| t.title.clone()).unwrap_or_default(),
            artist: t.map(|t| t.artist.clone()).unwrap_or_default(),
            album: t.and_then(|t| t.album.clone()),
            duration_ms: t
                .and_then(|t| t.duration_secs)
                .filter(|d| d.is_finite() && *d >= 0.0)
                .map(|d| (d * 1000.0) as u64),
            sha256: None,
            size_bytes: None,
            isrc: t
                .and_then(|t| t.isrc.clone())
                .filter(|i| i.len() <= 32 && i.bytes().all(|b| b.is_ascii_alphanumeric())),
            provider: t
                .and_then(|t| t.provider.clone())
                .map(|(provider, id)| ProviderRef { provider, id }),
            file_ext: None,
            asset_id: None,
        };
        // Truncation is never silent: over-long text is replaced, and the
        // descriptor validation rejects anything else.
        for f in [&mut d.title, &mut d.artist] {
            if f.chars().count() > limits::MAX_TEXT_FIELD
                || f.chars().any(|c| c.is_control() && c != '\t')
            {
                *f = "(name not shareable)".into();
            }
        }
        if let Some(path) = t.and_then(|t| t.local_path.as_ref()) {
            if let Ok(cache) = HashCache::new(&self.state.conn) {
                if let Ok((sha, size)) = cache.hash(path) {
                    d.sha256 = Some(sha);
                    d.size_bytes = Some(size);
                    d.file_ext = path
                        .extension()
                        .and_then(|e| e.to_str())
                        .filter(|e| e.len() <= 8 && e.bytes().all(|b| b.is_ascii_alphanumeric()))
                        .map(|e| e.to_ascii_lowercase());
                }
            }
        }
        if let Some(r) = reuse {
            if r.sha256 == d.sha256 && r.size_bytes == d.size_bytes && r.provider == d.provider {
                d.track_id = r.track_id;
                d.asset_id = r.asset_id;
            }
        }
        let _ = self.state.map_track(d.track_id, key, "local");
        d
    }

    fn reusable<'a>(
        &self,
        canonical: Option<&'a PlaylistState>,
        key: &str,
    ) -> Option<&'a TrackDescriptor> {
        let c = canonical?;
        self.state
            .tracks_for_native_key(key)
            .into_iter()
            .find_map(|t| c.tracks.get(&t))
    }

    // ------------------------------------------------------------ sharing

    /// Share an existing native playlist. Only this playlist and the minimum
    /// descriptors of its tracks leave the device.
    pub async fn share(
        &mut self,
        lib: &NativeLibrary,
        native_uuid: &str,
        media_sharing: bool,
    ) -> Result<PlaylistSummary, EngineError> {
        let np = lib
            .playlist(native_uuid)
            .ok_or_else(|| EngineError::Invalid("playlist not found in djay".into()))?;
        if !np.is_shareable() {
            return Err(EngineError::Invalid(match &np.kind {
                reader::PlaylistKind::Folder => {
                    "folders cannot be shared; share the playlists inside it".into()
                }
                reader::PlaylistKind::Unsupported(r) => {
                    format!("this playlist cannot be shared: {r}")
                }
                _ => "this playlist cannot be shared".into(),
            }));
        }
        if self
            .state
            .links()?
            .iter()
            .any(|l| l.native_uuid.as_deref() == Some(native_uuid))
        {
            return Err(EngineError::Invalid(
                "this playlist is already shared".into(),
            ));
        }
        ops::validate_playlist_name(&np.name).map_err(|e| EngineError::Invalid(e.to_string()))?;
        let pid = PlaylistId::new();
        let mut initial = Vec::new();
        let mut prev: Option<EntryId> = None;
        let mut mapped = Vec::new();
        for it in &np.items {
            let e = EntryId::new();
            let d = self.descriptor(
                lib.tracks.get(&it.media_item_uuid),
                &it.media_item_uuid,
                None,
            );
            let position = match prev {
                Some(p) => Position::after(p),
                None => Position::END,
            };
            initial.push(Operation {
                op_id: OperationId::new(),
                kind: OpKind::EntryAdd {
                    entry_id: e,
                    track: d,
                    position,
                },
            });
            mapped.push((e, it.item_uuid.clone()));
            prev = Some(e);
        }
        if initial.len() > limits::MAX_OPS_PER_BATCH {
            return Err(EngineError::Invalid(format!(
                "playlists with more than {} tracks cannot be shared yet",
                limits::MAX_OPS_PER_BATCH
            )));
        }
        let sum = self
            .client
            .create_playlist(&CreatePlaylistRequest {
                playlist_id: pid,
                name: np.name.clone(),
                media_sharing,
                initial_ops: initial,
            })
            .await?;
        for (e, item) in mapped {
            self.state.map_entry(pid, e, &item)?;
        }
        let snap = self.client.snapshot(pid).await?;
        self.state.upsert_link(&Link {
            playlist_id: pid,
            native_uuid: Some(native_uuid.to_string()),
            role: Role::Owner,
            cursor: snap.state.revision,
            canonical: Some(snap.state),
            baseline: Some(NativeShadow {
                name: np.name.clone(),
                items: np.items.clone(),
            }),
            media_policy: MediaPolicy::MetadataOnly,
            upload_consent: media_sharing,
            attention: None,
        })?;
        self.summaries.insert(pid, sum.clone());
        Ok(sum)
    }

    /// Accept an invitation. The native playlist is created on the next safe
    /// cycle (if writes are enabled for this djay build).
    pub async fn accept(&mut self, code: &str) -> Result<PlaylistSummary, EngineError> {
        let sum = self.client.accept_invite(code).await?;
        self.link_joined(&sum).await?;
        Ok(sum)
    }

    pub async fn link_joined(&mut self, sum: &PlaylistSummary) -> Result<(), EngineError> {
        if self.state.link(sum.playlist_id)?.is_some() {
            return Ok(());
        }
        self.state.upsert_link(&Link {
            playlist_id: sum.playlist_id,
            native_uuid: None,
            role: sum.role,
            cursor: 0,
            canonical: None,
            baseline: None,
            media_policy: MediaPolicy::MetadataOnly,
            upload_consent: false,
            attention: None,
        })?;
        self.summaries.insert(sum.playlist_id, sum.clone());
        Ok(())
    }

    // ------------------------------------------------------------ observe

    /// Turn native edits into queued operations. Returns how many were queued.
    fn observe(&self, link: &mut Link, lib: &NativeLibrary) -> Result<usize, EngineError> {
        let (Some(nu), Some(base)) = (link.native_uuid.clone(), link.baseline.clone()) else {
            return Ok(0);
        };
        let Some(np) = lib.playlist(&nu) else {
            link.attention = Some(
                "This shared playlist is no longer in djay. Choose “Restore in djay” or “Stop sharing on this Mac”; nothing was deleted on the server.".into(),
            );
            return Ok(0);
        };
        if !np.is_shareable() {
            link.attention =
                Some("The playlist in djay has a structure djaySync cannot read safely.".into());
            return Ok(0);
        }
        let current = NativeShadow {
            name: np.name.clone(),
            items: np.items.clone(),
        };
        if current == base {
            return Ok(0);
        }
        if !link.role.can_edit() {
            link.attention = Some(
                "You can view but not edit this shared playlist. Your local changes in djay were kept and are not shared.".into(),
            );
            return Ok(0);
        }
        let pid = link.playlist_id;
        let base_entries: Vec<EntryId> = base
            .items
            .iter()
            .filter_map(|i| self.state.entry_for_item(pid, &i.item_uuid))
            .collect();
        let base_set: HashSet<EntryId> = base_entries.iter().copied().collect();
        let mut cur_entries = Vec::new();
        let mut new_tracks = HashMap::new();
        for it in &current.items {
            let e = match self.state.entry_for_item(pid, &it.item_uuid) {
                Some(e) => e,
                None => {
                    let e = EntryId::new();
                    self.state.map_entry(pid, e, &it.item_uuid)?;
                    e
                }
            };
            if !base_set.contains(&e) {
                let reuse = self.reusable(link.canonical.as_ref(), &it.media_item_uuid);
                new_tracks.insert(
                    e,
                    self.descriptor(
                        lib.tracks.get(&it.media_item_uuid),
                        &it.media_item_uuid,
                        reuse,
                    ),
                );
            }
            cur_entries.push(e);
        }
        let mut ops = diff_order(&base_entries, &cur_entries, &new_tracks)
            .map_err(|e| EngineError::Invalid(e.to_string()))?;
        if current.name != base.name {
            ops.push(OpKind::PlaylistRename {
                name: current.name.clone(),
            });
        }
        let tx = self.state.conn.unchecked_transaction()?;
        for op in &ops {
            self.state.enqueue(pid, op.clone())?;
        }
        link.baseline = Some(current);
        self.state.upsert_link(link)?;
        tx.commit()?;
        Ok(ops.len())
    }

    // ------------------------------------------------------------ server

    async fn push(&mut self, link: &Link) -> Result<(), EngineError> {
        let pending = self.state.pending(link.playlist_id)?;
        for batch in pending.chunks(limits::MAX_OPS_PER_BATCH) {
            let resp = self
                .client
                .submit(link.playlist_id, link.cursor, batch.to_vec())
                .await?;
            for r in resp.results {
                if r.status == OpStatus::Rejected {
                    self.state.log(&Activity {
                        playlist_id: link.playlist_id,
                        revision: None,
                        actor: None,
                        summary: format!(
                            "A change from this Mac was not applied: {}",
                            r.error.unwrap_or_default()
                        ),
                        at: now_rfc3339(),
                    })?;
                }
                self.state.ack(r.op_id)?;
            }
        }
        Ok(())
    }

    async fn pull(&mut self, link: &mut Link) -> Result<(), EngineError> {
        let me = self.client.account();
        if link.canonical.is_none() || link.cursor == 0 {
            let s = self.client.snapshot(link.playlist_id).await?;
            link.cursor = s.state.revision;
            link.canonical = Some(s.state);
            return Ok(());
        }
        loop {
            let page = self
                .client
                .events(link.playlist_id, link.cursor, 500)
                .await?;
            if page.snapshot_required {
                let s = self.client.snapshot(link.playlist_id).await?;
                link.cursor = s.state.revision;
                link.canonical = Some(s.state);
                return Ok(());
            }
            let canon = link.canonical.as_mut().expect("canonical");
            for ev in &page.events {
                if ev.revision != canon.revision + 1 {
                    // Gap: resynchronise from a snapshot rather than guess.
                    let s = self.client.snapshot(link.playlist_id).await?;
                    link.cursor = s.state.revision;
                    link.canonical = Some(s.state);
                    return Ok(());
                }
                // A rejected op is never stored server-side, so apply cannot fail
                // unless state diverged; fall back to a snapshot in that case.
                if canon.apply(&ev.kind, ev.actor, ev.revision).is_err() {
                    let s = self.client.snapshot(link.playlist_id).await?;
                    link.cursor = s.state.revision;
                    link.canonical = Some(s.state);
                    return Ok(());
                }
                if Some(ev.actor) != me && ev.note.is_none() {
                    self.state.log(&Activity {
                        playlist_id: link.playlist_id,
                        revision: Some(ev.revision),
                        actor: Some(ev.actor.to_string()),
                        summary: describe(&ev.kind, canon),
                        at: ev.accepted_at.clone(),
                    })?;
                }
                link.cursor = ev.revision;
            }
            if !page.has_more {
                return Ok(());
            }
        }
    }

    // ------------------------------------------------------------ materialise

    fn local_tracks(lib: &NativeLibrary) -> Vec<LocalTrack> {
        lib.tracks
            .values()
            .map(|t| LocalTrack {
                key: t.key.clone(),
                title: t.title.clone(),
                artist: t.artist.clone(),
                duration_secs: t.duration_secs,
                path: t.local_path.clone(),
                provider: t.provider.clone(),
            })
            .collect()
    }

    /// Resolve a shared track to a native media key on this device.
    fn resolve(
        &self,
        t: &TrackDescriptor,
        lib: &NativeLibrary,
        locals: &[LocalTrack],
    ) -> Result<Option<String>, Vec<String>> {
        if let Some(k) = self.state.native_key_for_track(t.track_id) {
            if let Some(nt) = lib.tracks.get(&k) {
                // Re-verify that a mapped local file still has the shared content.
                let still_ok = match (&t.sha256, &nt.local_path) {
                    (Some(sha), Some(p)) => HashCache::new(&self.state.conn)
                        .ok()
                        .and_then(|c| c.hash(p).ok())
                        .map(|(h, _)| &h == sha)
                        .unwrap_or(false),
                    (Some(_), None) => false,
                    (None, _) => true,
                };
                if still_ok {
                    return Ok(Some(k));
                }
            }
            let _ = self.state.unmap_track(t.track_id);
        }
        let cache = HashCache::new(&self.state.conn).ok();
        let r = match_track(t, locals, |p| cache.as_ref().and_then(|c| c.hash(p).ok()));
        match r {
            MatchResult::ExactFile { key } | MatchResult::Provider { key } => {
                let _ = self.state.map_track(t.track_id, &key, "matched");
                Ok(Some(key))
            }
            MatchResult::Suggestions { keys } => Err(keys),
            MatchResult::None => Err(vec![]),
        }
    }

    fn materialise(
        &self,
        link: &mut Link,
        proj: &PlaylistState,
        lib: &NativeLibrary,
        djay_running: bool,
    ) -> Result<(PlaylistStatus, Vec<MissingTrack>), EngineError> {
        let pid = link.playlist_id;
        let locals = Self::local_tracks(lib);
        let mut items = Vec::new();
        let mut new_items: Vec<(EntryId, String)> = Vec::new();
        let mut missing = Vec::new();
        let mut used_items = HashSet::new();
        for e in &proj.entries {
            let t = &proj.tracks[&e.track_id];
            match self.resolve(t, lib, &locals) {
                Ok(Some(key)) => {
                    let item = match self.state.item_for_entry(pid, e.entry_id) {
                        Some(i) if used_items.insert(i.clone()) => i,
                        _ => {
                            let i = new_native_uuid();
                            used_items.insert(i.clone());
                            new_items.push((e.entry_id, i.clone()));
                            i
                        }
                    };
                    items.push(NativeItem {
                        item_uuid: item,
                        media_item_uuid: key,
                    });
                }
                Ok(None) => missing.push(MissingTrack {
                    track_id: t.track_id,
                    title: t.title.clone(),
                    artist: t.artist.clone(),
                    asset_available: t.asset_id.is_some(),
                    suggestions: vec![],
                }),
                Err(sugg) => missing.push(MissingTrack {
                    track_id: t.track_id,
                    title: t.title.clone(),
                    artist: t.artist.clone(),
                    asset_available: t.asset_id.is_some(),
                    suggestions: sugg,
                }),
            }
        }
        let target = NativeShadow {
            name: proj.name.clone(),
            items: items.clone(),
        };
        let (changes, precondition, native_uuid) = match (&link.native_uuid, &link.baseline) {
            (None, _) => {
                let u = new_native_uuid();
                (
                    vec![NativeChange::CreatePlaylist {
                        uuid: u.clone(),
                        name: target.name.clone(),
                        items: items.clone(),
                    }],
                    Precondition {
                        playlist_uuid: u.clone(),
                        content_hash: None,
                    },
                    u,
                )
            }
            (Some(u), Some(base)) => {
                if *base == target {
                    let status = if !missing.is_empty() {
                        PlaylistStatus::MissingFiles {
                            count: missing.len(),
                        }
                    } else {
                        PlaylistStatus::UpToDate
                    };
                    return Ok((status, missing));
                }
                let mut ch = Vec::new();
                if base.items != target.items {
                    ch.push(NativeChange::SetItems {
                        uuid: u.clone(),
                        items: items.clone(),
                    });
                }
                if base.name != target.name {
                    ch.push(NativeChange::Rename {
                        uuid: u.clone(),
                        name: target.name.clone(),
                    });
                }
                (
                    ch,
                    Precondition {
                        playlist_uuid: u.clone(),
                        content_hash: Some(reader::content_hash(&base.name, &base.items)),
                    },
                    u.clone(),
                )
            }
            (Some(_), None) => {
                return Ok((
                    PlaylistStatus::NeedsAttention {
                        reason: "missing local shadow".into(),
                    },
                    missing,
                ))
            }
        };
        match self.writer.availability() {
            WriteAvailability::Disabled(reason) => {
                return Ok((PlaylistStatus::MetadataSynced { reason }, missing))
            }
            WriteAvailability::Enabled(_) if djay_running => {
                return Ok((PlaylistStatus::WaitingForDjay, missing))
            }
            WriteAvailability::Enabled(_) => {}
        }
        let plan = WritePlan {
            changes,
            preconditions: vec![precondition],
        };
        let res = if tokio::runtime::Handle::try_current().is_ok() {
            tokio::task::block_in_place(|| self.writer.apply(&plan))
        } else {
            self.writer.apply(&plan)
        };
        match res {
            Ok(()) => {
                let tx = self.state.conn.unchecked_transaction()?;
                for (e, i) in new_items {
                    self.state.map_entry(pid, e, &i)?;
                }
                link.native_uuid = Some(native_uuid);
                link.baseline = Some(target);
                self.state.upsert_link(link)?;
                tx.commit()?;
                let status = if !missing.is_empty() {
                    PlaylistStatus::MissingFiles {
                        count: missing.len(),
                    }
                } else {
                    PlaylistStatus::UpToDate
                };
                Ok((status, missing))
            }
            Err(WriteError::DjayRunning) | Err(WriteError::DjayLaunchedDuringWrite) => {
                Ok((PlaylistStatus::WaitingForDjay, missing))
            }
            Err(WriteError::Precondition(_)) => Ok((PlaylistStatus::WaitingForDjay, missing)), // re-observed next cycle
            Err(WriteError::Blocked(r)) => {
                Ok((PlaylistStatus::MetadataSynced { reason: r }, missing))
            }
            Err(e) => Ok((
                PlaylistStatus::NeedsAttention {
                    reason: e.to_string(),
                },
                missing,
            )),
        }
    }

    // ------------------------------------------------------------ cycle

    /// Run one full cycle. `native` is a fresh snapshot read of djay's
    /// library (None if unavailable); `djay_running` comes from the probe
    /// (treat probe failures as running).
    pub async fn cycle(
        &mut self,
        native: Option<&NativeLibrary>,
        djay_running: bool,
    ) -> CycleReport {
        let mut report = CycleReport {
            signed_in: self.client.session().is_some(),
            ..Default::default()
        };
        // Membership/role refresh; also discovers playlists joined elsewhere.
        match self.client.playlists().await {
            Ok(list) => {
                report.online = true;
                let ids: HashSet<PlaylistId> = list.iter().map(|s| s.playlist_id).collect();
                for s in &list {
                    self.summaries.insert(s.playlist_id, s.clone());
                    if self.state.link(s.playlist_id).ok().flatten().is_none()
                        && s.role != Role::Owner
                    {
                        let _ = self.link_joined(s).await;
                    }
                }
                if let Ok(links) = self.state.links() {
                    for mut l in links {
                        if !ids.contains(&l.playlist_id) {
                            l.attention = Some(
                                "You no longer have access to this shared playlist. Your copy in djay was kept; choose “Stop sharing on this Mac” to detach it.".into(),
                            );
                            let _ = self.state.upsert_link(&l);
                        } else if let Some(s) = list.iter().find(|s| s.playlist_id == l.playlist_id)
                        {
                            if l.role != s.role {
                                l.role = s.role;
                                let _ = self.state.upsert_link(&l);
                            }
                        }
                    }
                }
            }
            Err(e) => report.errors.push(e.to_string()),
        }

        let links = match self.state.links() {
            Ok(l) => l,
            Err(e) => {
                report.errors.push(e.to_string());
                return report;
            }
        };
        for mut link in links {
            let revoked = link
                .attention
                .as_deref()
                .map(|a| a.starts_with("You no longer have access"))
                .unwrap_or(false);
            if !revoked {
                link.attention = None;
            }
            if let Some(lib) = native {
                if let Err(e) = self.observe(&mut link, lib) {
                    report.errors.push(e.to_string());
                }
            }
            let mut online = report.online && !revoked;
            if online {
                let r = async {
                    self.push(&link).await?;
                    self.pull(&mut link).await
                }
                .await;
                if let Err(e) = r {
                    if matches!(&e, EngineError::Client(c) if c.is_transient()) {
                        online = false;
                    } else {
                        report.errors.push(e.to_string());
                    }
                }
                let _ = self.state.upsert_link(&link);
            }
            let pending = self.state.pending(link.playlist_id).unwrap_or_default();
            let mut proj = link
                .canonical
                .clone()
                .unwrap_or_else(|| PlaylistState::new(link.playlist_id, ""));
            let mut rev = proj.revision;
            let me = self.client.account().unwrap_or_default();
            for op in &pending {
                rev += 1;
                let _ = proj.apply(&op.kind, me, rev);
            }
            let sum = self.summaries.get(&link.playlist_id);
            let (mut status, missing) = if let Some(a) = &link.attention {
                (PlaylistStatus::NeedsAttention { reason: a.clone() }, vec![])
            } else if link.canonical.is_none() {
                (
                    if online {
                        PlaylistStatus::NeedsAttention {
                            reason: "not yet synchronised".into(),
                        }
                    } else {
                        PlaylistStatus::Offline
                    },
                    vec![],
                )
            } else if let Some(lib) = native {
                match self.materialise(&mut link, &proj, lib, djay_running) {
                    Ok(x) => x,
                    Err(e) => (
                        PlaylistStatus::NeedsAttention {
                            reason: e.to_string(),
                        },
                        vec![],
                    ),
                }
            } else {
                (
                    PlaylistStatus::NeedsAttention {
                        reason: "the djay library could not be read".into(),
                    },
                    vec![],
                )
            };
            if !online
                && matches!(
                    status,
                    PlaylistStatus::UpToDate | PlaylistStatus::MissingFiles { .. }
                )
            {
                status = PlaylistStatus::Offline;
            }
            if !pending.is_empty() && status == PlaylistStatus::UpToDate {
                status = PlaylistStatus::Offline;
            }
            report.playlists.push(PlaylistReport {
                playlist_id: link.playlist_id,
                name: proj.name.clone(),
                role: link.role,
                revision: link.cursor,
                native_uuid: link.native_uuid.clone(),
                pending_ops: pending.len(),
                entry_count: proj.entries.len(),
                status,
                missing,
                media_sharing: sum.map(|s| s.media_sharing).unwrap_or(false),
                can_download: sum.map(|s| s.can_download).unwrap_or(false),
                can_upload: sum.map(|s| s.can_upload).unwrap_or(false),
                media_policy: link.media_policy,
                upload_consent: link.upload_consent,
            });
        }
        report
    }

    pub fn summary(&self, p: PlaylistId) -> Option<&PlaylistSummary> {
        self.summaries.get(&p)
    }
}

/// Human-readable activity line.
pub fn describe(k: &OpKind, after: &PlaylistState) -> String {
    let title = |t: &TrackDescriptor| {
        if t.artist.is_empty() {
            t.title.clone()
        } else {
            format!("{} – {}", t.artist, t.title)
        }
    };
    match k {
        OpKind::PlaylistRename { name } => format!("Renamed the playlist to “{name}”"),
        OpKind::EntryAdd { track, .. } => format!("Added {}", title(track)),
        OpKind::EntryRemove { entry_id } => {
            let _ = entry_id;
            "Removed a track".into()
        }
        OpKind::EntryMove { entry_id, .. } => match after.track_of(*entry_id) {
            Some(t) => format!("Moved {}", title(t)),
            None => "Reordered a track".into(),
        },
        OpKind::TrackAssetPublished { track_id, .. } => match after.tracks.get(track_id) {
            Some(t) => format!("Shared the audio file for {}", title(t)),
            None => "Shared an audio file".into(),
        },
    }
}
