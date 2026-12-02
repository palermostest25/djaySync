//! HTTP handlers for auth, playlists, events, invitations and members.
//! Every playlist-scoped handler checks membership for the exact object IDs
//! it touches.

use crate::auth::{self, Auth};
use crate::config::{MediaMode, Registration};
use crate::error::{ApiError, ApiResult};
use crate::sequencer::{self, membership};
use crate::store::{now, rfc3339};
use crate::{AppState, Notice};
use axum::extract::{ConnectInfo, Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use djaysync_core::{
    limits, ops::validate_playlist_name, AccountId, DeviceId, InviteId, PlaylistId, PlaylistState,
    Role,
};
use djaysync_protocol::*;
use rusqlite::{params, Connection, OptionalExtension};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

type St = State<Arc<AppState>>;

const MIN15: Duration = Duration::from_secs(15 * 60);

fn client_ip(state: &AppState, headers: &HeaderMap, addr: Option<SocketAddr>) -> String {
    if state.cfg().trust_cf_connecting_ip {
        if let Some(v) = headers
            .get("cf-connecting-ip")
            .and_then(|v| v.to_str().ok())
        {
            if v.len() < 64 {
                return v.to_string();
            }
        }
    }
    addr.map(|a| a.ip().to_string())
        .unwrap_or_else(|| "unknown".into())
}

fn limit(state: &AppState, key: String, n: u32, w: Duration) -> ApiResult<()> {
    state
        .limiter
        .check(&key, n, w)
        .map_err(ApiError::rate_limited)
}

// ---------------------------------------------------------------- health

pub async fn healthz() -> Json<Health> {
    Json(Health {
        status: "ok".into(),
    })
}

pub async fn readyz(State(s): St) -> Result<Json<Health>, ApiError> {
    s.db.call(|c| {
        c.query_row("SELECT 1", [], |_| Ok(()))?;
        Ok(())
    })
    .await?;
    if s.cfg().media_mode == MediaMode::Enabled {
        for d in [&s.cfg().media_dir, &s.cfg().transit_dir] {
            let probe = d.join(".ready-probe");
            std::fs::write(&probe, b"")
                .map_err(|_| ApiError::unavailable("storage not writable"))?;
            let _ = std::fs::remove_file(&probe);
        }
    }
    Ok(Json(Health {
        status: "ready".into(),
    }))
}

pub async fn info(State(s): St) -> Json<ServerInfo> {
    Json(ServerInfo {
        protocol_version: PROTOCOL_VERSION,
        server_version: env!("CARGO_PKG_VERSION").into(),
        public_url: s.cfg().public_url().into(),
        media_enabled: s.cfg().media_mode == MediaMode::Enabled,
        max_chunk_bytes: s.cfg().chunk_bytes,
        max_asset_bytes: s.cfg().max_asset_bytes,
        registration: match s.cfg().registration {
            Registration::InviteOnly => "invite-only".into(),
            Registration::Disabled => "disabled".into(),
        },
    })
}

// ---------------------------------------------------------------- auth

pub async fn bootstrap(
    State(s): St,
    headers: HeaderMap,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    Json(req): Json<BootstrapRequest>,
) -> ApiResult<Json<Session>> {
    limit(
        &s,
        format!("bootstrap:{}", client_ip(&s, &headers, Some(addr))),
        5,
        MIN15,
    )?;
    auth::validate_username(&req.username)?;
    auth::validate_password(&req.password)?;
    auth::validate_device_name(&req.device_name)?;
    let hash = tokio::task::spawn_blocking({
        let p = req.password.clone();
        move || auth::hash_password(&p)
    })
    .await
    .map_err(|_| ApiError::internal())?
    .map_err(|_| ApiError::internal())?;
    let (at, rd) = (
        s.cfg().access_token_ttl_secs,
        s.cfg().refresh_token_ttl_days,
    );
    let session = s
        .db
        .call(move |c| {
            let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let admins: i64 = tx.query_row("SELECT COUNT(*) FROM accounts WHERE is_admin = 1", [], |r| r.get(0))?;
            let th = auth::token_hash(&req.bootstrap_token);
            let ok = tx
                .query_row(
                    "SELECT 1 FROM bootstrap_tokens WHERE token_hash = ?1 AND used = 0 AND expires_at > ?2",
                    params![th, now()],
                    |_| Ok(()),
                )
                .optional()?
                .is_some();
            if admins > 0 || !ok {
                return Err(ApiError::forbidden("bootstrap is not available"));
            }
            tx.execute("UPDATE bootstrap_tokens SET used = 1 WHERE token_hash = ?1", [th])?;
            let id = AccountId::new().to_string();
            tx.execute(
                "INSERT INTO accounts (id, username, password_hash, is_admin, created_at) VALUES (?1, ?2, ?3, 1, ?4)",
                params![id, req.username, hash, now()],
            )?;
            let sess = auth::issue_session(&tx, &id, &req.username, true, &req.device_name, None, at, rd)?;
            tx.commit()?;
            Ok(sess)
        })
        .await?;
    Ok(Json(session))
}

pub async fn login(
    State(s): St,
    headers: HeaderMap,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    Json(req): Json<LoginRequest>,
) -> ApiResult<Json<Session>> {
    let ip = client_ip(&s, &headers, Some(addr));
    limit(&s, format!("login-ip:{ip}"), 60, MIN15)?;
    limit(
        &s,
        format!("login-user:{}", req.username.to_ascii_lowercase()),
        10,
        MIN15,
    )?;
    auth::validate_device_name(&req.device_name)?;
    if req.password.len() > auth::MAX_PASSWORD_BYTES || req.username.len() > 64 {
        return Err(ApiError::unauthorized());
    }
    let uname = req.username.clone();
    let row = s
        .db
        .call(move |c| {
            Ok(c.query_row(
                "SELECT id, username, password_hash, is_admin FROM accounts WHERE username = ?1 AND disabled = 0",
                [uname],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, bool>(3)?)),
            )
            .optional()?)
        })
        .await?;
    let pw = req.password.clone();
    let phc = row
        .as_ref()
        .map(|r| r.2.clone())
        .unwrap_or_else(|| auth::dummy_hash().to_string());
    let ok = tokio::task::spawn_blocking(move || auth::verify_password(&pw, &phc))
        .await
        .map_err(|_| ApiError::internal())?;
    let Some((id, username, _, admin)) = row.filter(|_| ok) else {
        return Err(ApiError::new(
            StatusCode::UNAUTHORIZED,
            ErrorCode::Unauthorized,
            "incorrect username or password",
        ));
    };
    s.limiter
        .reset(&format!("login-user:{}", req.username.to_ascii_lowercase()));
    let (at, rd) = (
        s.cfg().access_token_ttl_secs,
        s.cfg().refresh_token_ttl_days,
    );
    let dn = req.device_name.clone();
    let sess =
        s.db.call(move |c| {
            let tx = c.transaction()?;
            let sess = auth::issue_session(&tx, &id, &username, admin, &dn, None, at, rd)?;
            tx.commit()?;
            Ok(sess)
        })
        .await?;
    Ok(Json(sess))
}

pub async fn refresh(State(s): St, Json(req): Json<RefreshRequest>) -> ApiResult<Json<Session>> {
    if !req.refresh_token.starts_with("dsr_") || req.refresh_token.len() > 200 {
        return Err(ApiError::unauthorized());
    }
    let (at, rd) = (
        s.cfg().access_token_ttl_secs,
        s.cfg().refresh_token_ttl_days,
    );
    let res = s
        .db
        .call(move |c| {
            let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let th = auth::token_hash(&req.refresh_token);
            let row = tx
                .query_row(
                    "SELECT t.account_id, t.device_id, t.revoked, t.expires_at, a.username, a.is_admin, a.disabled, d.revoked \
                     FROM tokens t JOIN accounts a ON a.id = t.account_id JOIN devices d ON d.id = t.device_id \
                     WHERE t.token_hash = ?1 AND t.kind = 'refresh'",
                    [&th],
                    |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, bool>(2)?,
                            r.get::<_, i64>(3)?,
                            r.get::<_, String>(4)?,
                            r.get::<_, bool>(5)?,
                            r.get::<_, bool>(6)?,
                            r.get::<_, bool>(7)?,
                        ))
                    },
                )
                .optional()?;
            let Some((acc, dev, revoked, exp, uname, admin, disabled, dev_revoked)) = row else {
                return Err(ApiError::unauthorized());
            };
            if revoked {
                // Reuse of a rotated refresh token: treat as theft, end the device session.
                auth::revoke_device(&tx, &dev)?;
                tx.commit()?;
                return Err(ApiError::unauthorized());
            }
            if exp <= now() || disabled || dev_revoked {
                return Err(ApiError::unauthorized());
            }
            tx.execute("UPDATE tokens SET revoked = 1 WHERE token_hash = ?1", [&th])?;
            tx.execute("UPDATE tokens SET revoked = 1 WHERE device_id = ?1 AND kind = 'access'", [&dev])?;
            let sess = auth::issue_session(&tx, &acc, &uname, admin, "", Some(&dev), at, rd)?;
            tx.commit()?;
            Ok(sess)
        })
        .await?;
    Ok(Json(res))
}

pub async fn logout(State(s): St, a: Auth) -> ApiResult<StatusCode> {
    let dev = a.device_id.to_string();
    s.db.call(move |c| Ok(auth::revoke_device(c, &dev)?))
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn register(
    State(s): St,
    headers: HeaderMap,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    Json(req): Json<RegisterRequest>,
) -> ApiResult<Json<Session>> {
    if s.cfg().registration != Registration::InviteOnly {
        return Err(ApiError::forbidden(
            "registration is disabled on this server",
        ));
    }
    limit(
        &s,
        format!("register:{}", client_ip(&s, &headers, Some(addr))),
        10,
        Duration::from_secs(3600),
    )?;
    auth::validate_username(&req.username)?;
    auth::validate_password(&req.password)?;
    auth::validate_device_name(&req.device_name)?;
    let p = req.password.clone();
    let hash = tokio::task::spawn_blocking(move || auth::hash_password(&p))
        .await
        .map_err(|_| ApiError::internal())?
        .map_err(|_| ApiError::internal())?;
    let (at, rd) = (
        s.cfg().access_token_ttl_secs,
        s.cfg().refresh_token_ttl_days,
    );
    let (sess, pid) = s
        .db
        .call(move |c| {
            let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let inv = find_invite(&tx, &req.invite_code)?;
            if let Some(b) = &inv.bind_username {
                if !b.eq_ignore_ascii_case(&req.username) {
                    return Err(ApiError::forbidden("this invitation is for a different user"));
                }
            }
            let taken = tx
                .query_row("SELECT 1 FROM accounts WHERE username = ?1", [&req.username], |_| Ok(()))
                .optional()?
                .is_some();
            if taken {
                return Err(ApiError::conflict("that username is not available"));
            }
            let id = AccountId::new().to_string();
            tx.execute(
                "INSERT INTO accounts (id, username, password_hash, is_admin, created_at) VALUES (?1, ?2, ?3, 0, ?4)",
                params![id, req.username, hash, now()],
            )?;
            redeem(&tx, &inv, &id)?;
            let sess = auth::issue_session(&tx, &id, &req.username, false, &req.device_name, None, at, rd)?;
            tx.commit()?;
            Ok((sess, inv.playlist_id))
        })
        .await?;
    if let Ok(p) = pid.parse() {
        s.notify(Notice::Membership(p));
    }
    Ok(Json(sess))
}

pub async fn list_devices(State(s): St, a: Auth) -> ApiResult<Json<Vec<DeviceInfo>>> {
    let acc = a.account();
    let cur = a.device_id;
    let v = s
        .db
        .call(move |c| {
            let mut st = c.prepare("SELECT id, name, created_at, last_seen_at FROM devices WHERE account_id = ?1 AND revoked = 0 ORDER BY created_at")?;
            let rows = st.query_map([acc], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?, r.get::<_, Option<i64>>(3)?)))?;
            let mut out = Vec::new();
            for r in rows {
                let (id, name, ca, ls) = r?;
                let device_id: DeviceId = id.parse().map_err(|_| ApiError::internal())?;
                out.push(DeviceInfo { current: device_id == cur, device_id, name, created_at: rfc3339(ca), last_seen_at: ls.map(rfc3339) });
            }
            Ok(out)
        })
        .await?;
    Ok(Json(v))
}

pub async fn revoke_device(
    State(s): St,
    a: Auth,
    Path(device_id): Path<DeviceId>,
) -> ApiResult<StatusCode> {
    let acc = a.account();
    let dev = device_id.to_string();
    s.db.call(move |c| {
        let owner: Option<String> = c
            .query_row(
                "SELECT account_id FROM devices WHERE id = ?1",
                [&dev],
                |r| r.get(0),
            )
            .optional()?;
        if owner.as_deref() != Some(acc.as_str()) {
            return Err(ApiError::not_found());
        }
        auth::revoke_device(c, &dev)?;
        Ok(())
    })
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

// ---------------------------------------------------------------- playlists

pub(crate) fn summary(c: &Connection, playlist: &str, account: &str) -> ApiResult<PlaylistSummary> {
    let m = membership(c, playlist, account)?;
    let state = sequencer::load_state(c, playlist)?;
    let (owner, media): (String, bool) = c.query_row(
        "SELECT a.username, p.media_sharing FROM playlists p JOIN accounts a ON a.id = p.owner_id WHERE p.id = ?1",
        [playlist],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let members: i64 = c.query_row(
        "SELECT COUNT(*) FROM members WHERE playlist_id = ?1",
        [playlist],
        |r| r.get(0),
    )?;
    Ok(PlaylistSummary {
        playlist_id: state.playlist_id,
        name: state.name.clone(),
        revision: state.revision,
        role: m.role,
        owner,
        member_count: members as u32,
        entry_count: state.entries.len() as u32,
        media_sharing: media,
        can_upload: media && m.can_upload,
        can_download: media && m.can_download,
    })
}

pub async fn list_playlists(State(s): St, a: Auth) -> ApiResult<Json<Vec<PlaylistSummary>>> {
    let acc = a.account();
    let v = s
        .db
        .call(move |c| {
            let ids: Vec<String> = {
                let mut st = c.prepare(
                    "SELECT m.playlist_id FROM members m JOIN playlists p ON p.id = m.playlist_id WHERE m.account_id = ?1 AND p.deleted = 0 ORDER BY p.created_at",
                )?;
                let r = st.query_map([&acc], |r| r.get(0))?.collect::<Result<_, _>>()?;
                r
            };
            ids.iter().map(|id| summary(c, id, &acc)).collect::<ApiResult<Vec<_>>>()
        })
        .await?;
    Ok(Json(v))
}

pub async fn create_playlist(
    State(s): St,
    a: Auth,
    Json(req): Json<CreatePlaylistRequest>,
) -> ApiResult<Json<PlaylistSummary>> {
    validate_playlist_name(&req.name)?;
    if req.initial_ops.len() > limits::MAX_OPS_PER_BATCH {
        return Err(ApiError::too_large(
            "too many initial entries; add the rest in further batches",
        ));
    }
    for op in &req.initial_ops {
        if !matches!(op.kind, djaysync_core::OpKind::EntryAdd { .. }) {
            return Err(ApiError::bad_request(
                "initial operations must be entry additions",
            ));
        }
        op.kind.validate()?;
    }
    let acc = a.account();
    let actor = a.account_id;
    let media = req.media_sharing && s.cfg().media_mode == MediaMode::Enabled;
    let sum = s
        .db
        .call(move |c| {
            let pid = req.playlist_id.to_string();
            let existing: Option<String> = c.query_row("SELECT owner_id FROM playlists WHERE id = ?1", [&pid], |r| r.get(0)).optional()?;
            match existing {
                Some(o) if o == acc => return summary(c, &pid, &acc), // idempotent retry
                Some(_) => return Err(ApiError::conflict("playlist id already in use")),
                None => {}
            }
            {
                let tx = c.transaction()?;
                let state = PlaylistState::new(req.playlist_id, req.name.clone());
                tx.execute(
                    "INSERT INTO playlists (id, owner_id, revision, state_json, media_sharing, created_at) VALUES (?1, ?2, 0, ?3, ?4, ?5)",
                    params![pid, acc, serde_json::to_string(&state).map_err(|_| ApiError::internal())?, media, now()],
                )?;
                tx.execute(
                    "INSERT INTO members (playlist_id, account_id, role, can_upload, can_download, joined_at) VALUES (?1, ?2, 'owner', 1, 1, ?3)",
                    params![pid, acc, now()],
                )?;
                tx.commit()?;
            }
            if !req.initial_ops.is_empty() {
                let (results, _) = sequencer::submit(c, &pid, &actor, Role::Owner, &req.initial_ops, false)?;
                if let Some(bad) = results.iter().find(|r| r.status == OpStatus::Rejected) {
                    tracing::warn!(op = %bad.op_id, "initial op rejected");
                }
            }
            summary(c, &pid, &acc)
        })
        .await?;
    s.notify(Notice::Revision(sum.playlist_id, sum.revision));
    Ok(Json(sum))
}

pub async fn update_playlist(
    State(s): St,
    a: Auth,
    Path(pid): Path<PlaylistId>,
    Json(req): Json<UpdatePlaylistRequest>,
) -> ApiResult<Json<PlaylistSummary>> {
    let acc = a.account();
    let media_mode = s.cfg().media_mode;
    let sum =
        s.db.call(move |c| {
            let p = pid.to_string();
            let m = membership(c, &p, &acc)?;
            if !m.role.can_manage() {
                return Err(ApiError::forbidden(
                    "only the owner can change sharing settings",
                ));
            }
            if let Some(ms) = req.media_sharing {
                if ms && media_mode != MediaMode::Enabled {
                    return Err(ApiError::media_disabled());
                }
                c.execute(
                    "UPDATE playlists SET media_sharing = ?1 WHERE id = ?2",
                    params![ms, p],
                )?;
            }
            summary(c, &p, &acc)
        })
        .await?;
    s.notify(Notice::Membership(pid));
    Ok(Json(sum))
}

pub async fn delete_playlist(
    State(s): St,
    a: Auth,
    Path(pid): Path<PlaylistId>,
) -> ApiResult<StatusCode> {
    let acc = a.account();
    s.db.call(move |c| {
        let p = pid.to_string();
        let m = membership(c, &p, &acc)?;
        if !m.role.can_manage() {
            return Err(ApiError::forbidden(
                "only the owner can delete a shared playlist",
            ));
        }
        let tx = c.transaction()?;
        tx.execute("UPDATE playlists SET deleted = 1 WHERE id = ?1", [&p])?;
        tx.execute(
            "UPDATE invites SET revoked = 1 WHERE playlist_id = ?1",
            [&p],
        )?;
        crate::media::release_playlist_assets(&tx, &p)?;
        tx.commit()?;
        Ok(())
    })
    .await?;
    s.notify(Notice::Membership(pid));
    Ok(StatusCode::NO_CONTENT)
}

pub async fn snapshot(
    State(s): St,
    a: Auth,
    Path(pid): Path<PlaylistId>,
) -> ApiResult<Json<Snapshot>> {
    let acc = a.account();
    let snap =
        s.db.call(move |c| {
            let p = pid.to_string();
            let summary = summary(c, &p, &acc)?;
            let state = sequencer::load_state(c, &p)?;
            let min: i64 = c.query_row(
                "SELECT min_event_revision FROM playlists WHERE id = ?1",
                [&p],
                |r| r.get(0),
            )?;
            Ok(Snapshot {
                summary,
                state,
                min_event_revision: min as u64,
            })
        })
        .await?;
    Ok(Json(snap))
}

#[derive(serde::Deserialize)]
pub struct EventsQuery {
    #[serde(default)]
    after: u64,
    #[serde(default)]
    limit: Option<usize>,
}

pub async fn events(
    State(s): St,
    a: Auth,
    Path(pid): Path<PlaylistId>,
    Query(q): Query<EventsQuery>,
) -> ApiResult<Json<EventsPage>> {
    let acc = a.account();
    let lim = q.limit.unwrap_or(500).clamp(1, limits::MAX_EVENTS_PAGE);
    let page =
        s.db.call(move |c| {
            let p = pid.to_string();
            membership(c, &p, &acc)?;
            let (latest, min): (i64, i64) = c.query_row(
                "SELECT revision, min_event_revision FROM playlists WHERE id = ?1",
                [&p],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            if (q.after as i64) < min {
                return Ok(EventsPage {
                    events: vec![],
                    latest_revision: latest as u64,
                    has_more: false,
                    snapshot_required: true,
                });
            }
            let mut ev = sequencer::events_after(c, &p, q.after, lim + 1)?;
            let has_more = ev.len() > lim;
            ev.truncate(lim);
            Ok(EventsPage {
                events: ev,
                latest_revision: latest as u64,
                has_more,
                snapshot_required: false,
            })
        })
        .await?;
    Ok(Json(page))
}

pub async fn submit_ops(
    State(s): St,
    a: Auth,
    Path(pid): Path<PlaylistId>,
    Json(req): Json<SubmitOpsRequest>,
) -> ApiResult<Json<SubmitOpsResponse>> {
    let acc = a.account();
    let actor = a.account_id;
    let (results, rev) =
        s.db.call(move |c| {
            let p = pid.to_string();
            let m = membership(c, &p, &acc)?;
            if !m.role.can_edit() {
                return Err(ApiError::forbidden("viewers cannot change this playlist"));
            }
            sequencer::submit(c, &p, &actor, m.role, &req.ops, false)
        })
        .await?;
    s.notify(Notice::Revision(pid, rev));
    Ok(Json(SubmitOpsResponse {
        results,
        latest_revision: rev,
    }))
}

// ---------------------------------------------------------------- invites

struct InviteRow {
    id: String,
    playlist_id: String,
    role: Role,
    can_upload: bool,
    can_download: bool,
    bind_username: Option<String>,
    created_by: String,
    expires_at: i64,
}

fn find_invite(c: &Connection, code: &str) -> ApiResult<InviteRow> {
    if !code.starts_with("dsi_") || code.len() > 200 {
        return Err(ApiError::not_found());
    }
    let row = c
        .query_row(
            "SELECT i.id, i.playlist_id, i.role, i.can_upload, i.can_download, i.bind_account_id, a.username, i.expires_at \
             FROM invites i JOIN accounts a ON a.id = i.created_by JOIN playlists p ON p.id = i.playlist_id \
             WHERE i.code_hash = ?1 AND i.revoked = 0 AND i.redeemed_by IS NULL AND i.expires_at > ?2 AND p.deleted = 0",
            params![auth::token_hash(code), now()],
            |r| {
                Ok(InviteRow {
                    id: r.get(0)?,
                    playlist_id: r.get(1)?,
                    role: Role::parse(&r.get::<_, String>(2)?).unwrap_or(Role::Viewer),
                    can_upload: r.get(3)?,
                    can_download: r.get(4)?,
                    bind_username: r.get(5)?,
                    created_by: r.get(6)?,
                    expires_at: r.get(7)?,
                })
            },
        )
        .optional()?;
    row.ok_or_else(|| {
        ApiError::new(
            StatusCode::NOT_FOUND,
            ErrorCode::Expired,
            "this invitation is invalid, expired or already used",
        )
    })
}

fn redeem(c: &Connection, inv: &InviteRow, account: &str) -> ApiResult<()> {
    let changed = c.execute(
        "UPDATE invites SET redeemed_by = ?1 WHERE id = ?2 AND redeemed_by IS NULL",
        params![account, inv.id],
    )?;
    if changed != 1 {
        return Err(ApiError::conflict("invitation already used"));
    }
    let existing: Option<String> = c
        .query_row(
            "SELECT role FROM members WHERE playlist_id = ?1 AND account_id = ?2",
            params![inv.playlist_id, account],
            |r| r.get(0),
        )
        .optional()?;
    match existing.and_then(|r| Role::parse(&r)) {
        Some(cur) if cur >= inv.role => {}
        Some(_) => {
            c.execute(
                "UPDATE members SET role = ?1, can_upload = MAX(can_upload, ?2), can_download = MAX(can_download, ?3) WHERE playlist_id = ?4 AND account_id = ?5",
                params![inv.role.as_str(), inv.can_upload, inv.can_download, inv.playlist_id, account],
            )?;
        }
        None => {
            c.execute(
                "INSERT INTO members (playlist_id, account_id, role, can_upload, can_download, joined_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![inv.playlist_id, account, inv.role.as_str(), inv.can_upload, inv.can_download, now()],
            )?;
        }
    }
    Ok(())
}

pub async fn create_invite(
    State(s): St,
    a: Auth,
    Path(pid): Path<PlaylistId>,
    Json(req): Json<CreateInviteRequest>,
) -> ApiResult<Json<InviteCreated>> {
    limit(
        &s,
        format!("invite-create:{}", a.account()),
        60,
        Duration::from_secs(3600),
    )?;
    if req.role == Role::Owner {
        return Err(ApiError::bad_request(
            "invitations can grant editor or viewer access",
        ));
    }
    let hours = req.expires_in_hours.unwrap_or(s.cfg().invite_default_hours);
    if !(1..=720).contains(&hours) {
        return Err(ApiError::bad_request(
            "expiry must be between 1 and 720 hours",
        ));
    }
    if let Some(b) = &req.bind_username {
        auth::validate_username(b)?;
    }
    let acc = a.account();
    let code = auth::random_token("dsi_");
    let code2 = code.clone();
    let id = InviteId::new();
    let exp = now() + hours as i64 * 3600;
    s.db
        .call(move |c| {
            let p = pid.to_string();
            let m = membership(c, &p, &acc)?;
            if !m.role.can_manage() {
                return Err(ApiError::forbidden("only the owner can invite people"));
            }
            c.execute(
                "INSERT INTO invites (id, playlist_id, code_hash, role, can_upload, can_download, created_by, bind_account_id, expires_at, created_at) \
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
                params![
                    id.to_string(),
                    p,
                    auth::token_hash(&code2),
                    req.role.as_str(),
                    req.can_upload,
                    req.can_download,
                    acc,
                    req.bind_username.map(|u| u.to_ascii_lowercase()),
                    exp,
                    now()
                ],
            )?;
            Ok(())
        })
        .await?;
    let server = s.cfg().public_url().to_string();
    Ok(Json(InviteCreated {
        invite_id: id,
        deep_link: invite_deep_link(&server, &code),
        code,
        expires_at: rfc3339(exp),
        server_url: server,
    }))
}

pub async fn list_invites(
    State(s): St,
    a: Auth,
    Path(pid): Path<PlaylistId>,
) -> ApiResult<Json<Vec<InviteInfo>>> {
    let acc = a.account();
    let v = s
        .db
        .call(move |c| {
            let p = pid.to_string();
            if !membership(c, &p, &acc)?.role.can_manage() {
                return Err(ApiError::forbidden("only the owner can see invitations"));
            }
            let mut st = c.prepare(
                "SELECT i.id, i.role, a.username, i.expires_at, i.redeemed_by IS NOT NULL, i.revoked FROM invites i JOIN accounts a ON a.id = i.created_by WHERE i.playlist_id = ?1 ORDER BY i.created_at DESC LIMIT 200",
            )?;
            let rows = st.query_map([p], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, i64>(3)?, r.get::<_, bool>(4)?, r.get::<_, bool>(5)?)))?;
            let mut out = Vec::new();
            for r in rows {
                let (id, role, by, exp, red, rev) = r?;
                out.push(InviteInfo {
                    invite_id: id.parse().map_err(|_| ApiError::internal())?,
                    role: Role::parse(&role).unwrap_or(Role::Viewer),
                    created_by: by,
                    expires_at: rfc3339(exp),
                    redeemed: red,
                    revoked: rev,
                });
            }
            Ok(out)
        })
        .await?;
    Ok(Json(v))
}

pub async fn revoke_invite(
    State(s): St,
    a: Auth,
    Path((pid, iid)): Path<(PlaylistId, InviteId)>,
) -> ApiResult<StatusCode> {
    let acc = a.account();
    s.db.call(move |c| {
        let p = pid.to_string();
        if !membership(c, &p, &acc)?.role.can_manage() {
            return Err(ApiError::forbidden("only the owner can revoke invitations"));
        }
        let n = c.execute(
            "UPDATE invites SET revoked = 1 WHERE id = ?1 AND playlist_id = ?2",
            params![iid.to_string(), p],
        )?;
        if n == 0 {
            return Err(ApiError::not_found());
        }
        Ok(())
    })
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn preview_invite(
    State(s): St,
    headers: HeaderMap,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    Json(req): Json<InviteCodeRequest>,
) -> ApiResult<Json<InvitePreview>> {
    limit(
        &s,
        format!("invite:{}", client_ip(&s, &headers, Some(addr))),
        30,
        MIN15,
    )?;
    let server = s.cfg().public_url().to_string();
    let p =
        s.db.call(move |c| {
            let inv = find_invite(c, &req.code)?;
            let state = sequencer::load_state(c, &inv.playlist_id)?;
            let media: bool = c.query_row(
                "SELECT media_sharing FROM playlists WHERE id = ?1",
                [&inv.playlist_id],
                |r| r.get(0),
            )?;
            Ok(InvitePreview {
                playlist_name: state.name,
                invited_by: inv.created_by,
                role: inv.role,
                can_download: media && inv.can_download,
                server_url: server,
                expires_at: rfc3339(inv.expires_at),
            })
        })
        .await?;
    Ok(Json(p))
}

pub async fn accept_invite(
    State(s): St,
    a: Auth,
    headers: HeaderMap,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    Json(req): Json<InviteCodeRequest>,
) -> ApiResult<Json<PlaylistSummary>> {
    limit(
        &s,
        format!("invite:{}", client_ip(&s, &headers, Some(addr))),
        30,
        MIN15,
    )?;
    let acc = a.account();
    let uname = a.username.clone();
    let sum =
        s.db.call(move |c| {
            let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let inv = find_invite(&tx, &req.code)?;
            if let Some(b) = &inv.bind_username {
                if !b.eq_ignore_ascii_case(&uname) {
                    return Err(ApiError::forbidden(
                        "this invitation is for a different user",
                    ));
                }
            }
            redeem(&tx, &inv, &acc)?;
            tx.commit()?;
            summary(c, &inv.playlist_id, &acc)
        })
        .await?;
    s.notify(Notice::Membership(sum.playlist_id));
    Ok(Json(sum))
}

// ---------------------------------------------------------------- members

pub async fn list_members(
    State(s): St,
    a: Auth,
    Path(pid): Path<PlaylistId>,
) -> ApiResult<Json<Vec<MemberInfo>>> {
    let acc = a.account();
    let v = s
        .db
        .call(move |c| {
            let p = pid.to_string();
            membership(c, &p, &acc)?;
            let mut st = c.prepare(
                "SELECT m.account_id, a.username, m.role, m.can_upload, m.can_download, m.joined_at FROM members m JOIN accounts a ON a.id = m.account_id WHERE m.playlist_id = ?1 ORDER BY m.joined_at",
            )?;
            let rows = st.query_map([p], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, bool>(3)?, r.get::<_, bool>(4)?, r.get::<_, i64>(5)?)))?;
            let mut out = Vec::new();
            for r in rows {
                let (id, u, role, up, down, j) = r?;
                out.push(MemberInfo {
                    account_id: id.parse().map_err(|_| ApiError::internal())?,
                    username: u,
                    role: Role::parse(&role).unwrap_or(Role::Viewer),
                    can_upload: up,
                    can_download: down,
                    joined_at: rfc3339(j),
                });
            }
            Ok(out)
        })
        .await?;
    Ok(Json(v))
}

pub async fn update_member(
    State(s): St,
    a: Auth,
    Path((pid, member)): Path<(PlaylistId, AccountId)>,
    Json(req): Json<UpdateMemberRequest>,
) -> ApiResult<StatusCode> {
    let acc = a.account();
    s.db
        .call(move |c| {
            let p = pid.to_string();
            if !membership(c, &p, &acc)?.role.can_manage() {
                return Err(ApiError::forbidden("only the owner can change access"));
            }
            let target = membership(c, &p, &member.to_string())?;
            if target.role == Role::Owner {
                return Err(ApiError::bad_request("the owner's access cannot be changed"));
            }
            if req.role == Some(Role::Owner) {
                return Err(ApiError::bad_request("ownership transfer is not supported"));
            }
            let role = req.role.unwrap_or(target.role);
            c.execute(
                "UPDATE members SET role = ?1, can_upload = ?2, can_download = ?3 WHERE playlist_id = ?4 AND account_id = ?5",
                params![role.as_str(), req.can_upload.unwrap_or(target.can_upload), req.can_download.unwrap_or(target.can_download), p, member.to_string()],
            )?;
            Ok(())
        })
        .await?;
    s.notify(Notice::Membership(pid));
    Ok(StatusCode::NO_CONTENT)
}

pub async fn remove_member(
    State(s): St,
    a: Auth,
    Path((pid, member)): Path<(PlaylistId, AccountId)>,
) -> ApiResult<StatusCode> {
    let acc = a.account();
    s.db.call(move |c| {
        let p = pid.to_string();
        let me = membership(c, &p, &acc)?;
        let leaving = member == a.account_id;
        if !leaving && !me.role.can_manage() {
            return Err(ApiError::forbidden("only the owner can remove people"));
        }
        let target = membership(c, &p, &member.to_string())?;
        if target.role == Role::Owner {
            return Err(ApiError::bad_request(
                "the owner cannot leave; delete or keep the playlist instead",
            ));
        }
        c.execute(
            "DELETE FROM members WHERE playlist_id = ?1 AND account_id = ?2",
            params![p, member.to_string()],
        )?;
        Ok(())
    })
    .await?;
    s.notify(Notice::Membership(pid));
    Ok(StatusCode::NO_CONTENT)
}
