//! Administrator API used by the web UI (`/admin`). Every route requires an
//! admin session, and the whole surface obeys `DJAYSYNC_ADMIN_UI`.

use crate::auth::{self, Auth};
use crate::config::{AdminUi, MediaMode};
use crate::error::{ApiError, ApiResult};
use crate::settings::{self, RuntimeSettings};
use crate::store::{now, rfc3339};
use crate::AppState;
use axum::extract::{FromRequestParts, Path, State};
use axum::http::request::Parts;
use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::sync::Arc;

type St = State<Arc<AppState>>;

/// Whether the admin surface may answer this request.
pub fn admin_allowed(state: &AppState, headers: &HeaderMap) -> bool {
    match state.cfg().admin_ui {
        AdminUi::On => true,
        AdminUi::Off => false,
        AdminUi::LanOnly => !headers.contains_key("cf-connecting-ip"),
    }
}

/// An authenticated administrator.
pub struct AdminAuth(pub Auth);

impl FromRequestParts<Arc<AppState>> for AdminAuth {
    type Rejection = ApiError;
    async fn from_request_parts(
        parts: &mut Parts,
        state: &Arc<AppState>,
    ) -> Result<Self, Self::Rejection> {
        if !admin_allowed(state, &parts.headers) {
            return Err(ApiError::not_found());
        }
        let a = Auth::from_request_parts(parts, state).await?;
        if !a.is_admin {
            return Err(ApiError::forbidden("administrator access required"));
        }
        Ok(AdminAuth(a))
    }
}

fn dir_usage(p: &std::path::Path) -> u64 {
    let mut total = 0u64;
    let mut stack = vec![p.to_path_buf()];
    let mut n = 0;
    while let Some(d) = stack.pop() {
        n += 1;
        if n > 200_000 {
            break;
        }
        if let Ok(rd) = std::fs::read_dir(&d) {
            for e in rd.flatten() {
                match e.file_type() {
                    Ok(t) if t.is_dir() => stack.push(e.path()),
                    Ok(t) if t.is_file() => total += e.metadata().map(|m| m.len()).unwrap_or(0),
                    _ => {}
                }
            }
        }
    }
    total
}

#[cfg(unix)]
fn free_space(p: &std::path::Path) -> Option<u64> {
    let c = std::ffi::CString::new(p.as_os_str().as_encoded_bytes()).ok()?;
    let mut s: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: valid NUL-terminated path and correctly sized out-parameter.
    if unsafe { libc::statvfs(c.as_ptr(), &mut s) } != 0 {
        return None;
    }
    Some((s.f_bavail as u64).saturating_mul(s.f_frsize as u64))
}
#[cfg(not(unix))]
fn free_space(_p: &std::path::Path) -> Option<u64> {
    None
}

/// First-run state for the web UI (no authentication; reveals only whether
/// an administrator exists).
pub async fn setup_state(State(s): St, headers: HeaderMap) -> ApiResult<Json<Value>> {
    if !admin_allowed(&s, &headers) {
        return Err(ApiError::not_found());
    }
    let admins: i64 =
        s.db.call(|c| {
            Ok(c.query_row(
                "SELECT COUNT(*) FROM accounts WHERE is_admin = 1",
                [],
                |r| r.get(0),
            )?)
        })
        .await?;
    Ok(Json(
        json!({ "needs_setup": admins == 0, "server_version": env!("CARGO_PKG_VERSION") }),
    ))
}

pub async fn overview(State(s): St, _a: AdminAuth) -> ApiResult<Json<Value>> {
    let cfg = s.cfg();
    let counts = s
        .db
        .call(|c| {
            let q = |sql: &str| -> rusqlite::Result<i64> { c.query_row(sql, [], |r| r.get(0)) };
            Ok(json!({
                "accounts": q("SELECT COUNT(*) FROM accounts")?,
                "disabled_accounts": q("SELECT COUNT(*) FROM accounts WHERE disabled = 1")?,
                "devices": q("SELECT COUNT(*) FROM devices WHERE revoked = 0")?,
                "playlists": q("SELECT COUNT(*) FROM playlists WHERE deleted = 0")?,
                "events": q("SELECT COUNT(*) FROM events")?,
                "open_uploads": q("SELECT COUNT(*) FROM uploads WHERE state = 'open'")?,
                "transit_reserved_bytes": q("SELECT COALESCE(SUM(size),0) FROM uploads WHERE state = 'open'")?,
                "media_bytes": q("SELECT COALESCE(SUM(size),0) FROM blobs")?,
                "assets": q("SELECT COUNT(*) FROM assets")?,
                "unreferenced_blobs": q("SELECT COUNT(*) FROM blobs WHERE refcount <= 0")?,
                "integrity": c.query_row("PRAGMA quick_check", [], |r| r.get::<_, String>(0))?,
            }))
        })
        .await?;
    let (db_dir, media_dir, transit_dir, backup_dir) = (
        cfg.db_path
            .parent()
            .map(|p| p.to_path_buf())
            .unwrap_or_default(),
        cfg.media_dir.clone(),
        cfg.transit_dir.clone(),
        cfg.backup_dir.clone(),
    );
    let disks = tokio::task::spawn_blocking(move || {
        let v = |p: &std::path::Path| json!({"path": p, "used_bytes": dir_usage(p), "free_bytes": free_space(p)});
        json!({"db": v(&db_dir), "media": v(&media_dir), "transit": v(&transit_dir), "backups": v(&backup_dir)})
    })
    .await
    .map_err(|_| ApiError::internal())?;
    Ok(Json(json!({
        "server_version": env!("CARGO_PKG_VERSION"),
        "protocol_version": djaysync_protocol::PROTOCOL_VERSION,
        "uptime_secs": s.started_at.elapsed().as_secs(),
        "public_url": cfg.public_url(),
        "media_enabled": cfg.media_mode == MediaMode::Enabled,
        "media_quota_bytes": cfg.media_quota_bytes,
        "transit_quota_bytes": cfg.transit_quota_bytes,
        "counts": counts,
        "storage": disks,
    })))
}

pub async fn get_settings(State(s): St, _a: AdminAuth) -> ApiResult<Json<Value>> {
    let cfg = s.cfg();
    let overridden = s.db.call(|c| Ok(settings::has_overrides(c))).await?;
    Ok(Json(json!({
        "settings": RuntimeSettings::from_config(&cfg),
        "defaults": RuntimeSettings::from_config(&s.base_cfg),
        "overridden": overridden,
        "deployment": {
            "public_url": cfg.public_url(),
            "listen": cfg.listen,
            "db_path": cfg.db_path,
            "media_dir": cfg.media_dir,
            "transit_dir": cfg.transit_dir,
            "backup_dir": cfg.backup_dir,
            "admin_ui": cfg.admin_ui,
            "trust_cf_connecting_ip": cfg.trust_cf_connecting_ip,
            "log_level": cfg.log_level,
        }
    })))
}

pub async fn put_settings(
    State(s): St,
    _a: AdminAuth,
    Json(req): Json<RuntimeSettings>,
) -> ApiResult<Json<Value>> {
    let new_cfg = req
        .validated(&s.base_cfg)
        .map_err(|e| ApiError::bad_request(e.to_string()))?;
    let r = req.clone();
    s.db.call(move |c| Ok(settings::save(c, &r)?)).await?;
    s.set_cfg(new_cfg);
    tracing::info!("runtime settings updated by an administrator");
    Ok(Json(json!({ "settings": req })))
}

pub async fn reset_settings(State(s): St, _a: AdminAuth) -> ApiResult<StatusCode> {
    s.db.call(|c| Ok(settings::reset(c)?)).await?;
    s.set_cfg(s.base_cfg.clone());
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Serialize)]
struct UserRow {
    id: String,
    username: String,
    is_admin: bool,
    disabled: bool,
    created_at: String,
    devices: i64,
    playlists: i64,
    upload_bytes: i64,
    last_seen_at: Option<String>,
}

pub async fn list_users(State(s): St, _a: AdminAuth) -> ApiResult<Json<Vec<Value>>> {
    let rows = s
        .db
        .call(|c| {
            let mut st = c.prepare(
                "SELECT a.id, a.username, a.is_admin, a.disabled, a.created_at, a.upload_bytes,
                   (SELECT COUNT(*) FROM devices d WHERE d.account_id = a.id AND d.revoked = 0),
                   (SELECT COUNT(*) FROM members m JOIN playlists p ON p.id = m.playlist_id WHERE m.account_id = a.id AND p.deleted = 0),
                   (SELECT MAX(last_seen_at) FROM devices d WHERE d.account_id = a.id)
                 FROM accounts a ORDER BY a.created_at",
            )?;
            let v = st
                .query_map([], |r| {
                    Ok(UserRow {
                        id: r.get(0)?,
                        username: r.get(1)?,
                        is_admin: r.get(2)?,
                        disabled: r.get(3)?,
                        created_at: rfc3339(r.get(4)?),
                        upload_bytes: r.get(5)?,
                        devices: r.get(6)?,
                        playlists: r.get(7)?,
                        last_seen_at: r.get::<_, Option<i64>>(8)?.map(rfc3339),
                    })
                })?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(v)
        })
        .await?;
    Ok(Json(
        rows.into_iter()
            .map(|r| serde_json::to_value(r).unwrap_or_default())
            .collect(),
    ))
}

#[derive(Deserialize)]
pub struct CreateUser {
    username: String,
    password: String,
    #[serde(default)]
    is_admin: bool,
}

pub async fn create_user(
    State(s): St,
    _a: AdminAuth,
    Json(req): Json<CreateUser>,
) -> ApiResult<StatusCode> {
    auth::validate_username(&req.username)?;
    auth::validate_password(&req.password)?;
    let pw = req.password.clone();
    let hash = tokio::task::spawn_blocking(move || auth::hash_password(&pw))
        .await
        .map_err(|_| ApiError::internal())?
        .map_err(|_| ApiError::internal())?;
    s.db.call(move |c| {
        let taken = c.query_row("SELECT 1 FROM accounts WHERE username = ?1", [&req.username], |_| Ok(())).optional()?.is_some();
        if taken {
            return Err(ApiError::conflict("that username is already in use"));
        }
        c.execute(
            "INSERT INTO accounts (id, username, password_hash, is_admin, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![djaysync_core::AccountId::new().to_string(), req.username, hash, req.is_admin, now()],
        )?;
        Ok(())
    })
    .await?;
    Ok(StatusCode::CREATED)
}

#[derive(Deserialize)]
pub struct UpdateUser {
    #[serde(default)]
    disabled: Option<bool>,
    #[serde(default)]
    is_admin: Option<bool>,
    #[serde(default)]
    password: Option<String>,
}

pub async fn update_user(
    State(s): St,
    AdminAuth(me): AdminAuth,
    Path(id): Path<String>,
    Json(req): Json<UpdateUser>,
) -> ApiResult<StatusCode> {
    let hash = match &req.password {
        Some(p) => {
            auth::validate_password(p)?;
            let p = p.clone();
            Some(
                tokio::task::spawn_blocking(move || auth::hash_password(&p))
                    .await
                    .map_err(|_| ApiError::internal())?
                    .map_err(|_| ApiError::internal())?,
            )
        }
        None => None,
    };
    let self_edit = id == me.account();
    s.db.call(move |c| {
        let tx = c.transaction()?;
        let exists = tx
            .query_row("SELECT 1 FROM accounts WHERE id = ?1", [&id], |_| Ok(()))
            .optional()?
            .is_some();
        if !exists {
            return Err(ApiError::not_found());
        }
        if self_edit && (req.disabled == Some(true) || req.is_admin == Some(false)) {
            return Err(ApiError::bad_request(
                "you cannot disable or demote your own account",
            ));
        }
        if let Some(d) = req.disabled {
            tx.execute(
                "UPDATE accounts SET disabled = ?1 WHERE id = ?2",
                params![d, id],
            )?;
            if d {
                tx.execute("UPDATE tokens SET revoked = 1 WHERE account_id = ?1", [&id])?;
            }
        }
        if let Some(a) = req.is_admin {
            tx.execute(
                "UPDATE accounts SET is_admin = ?1 WHERE id = ?2",
                params![a, id],
            )?;
        }
        if let Some(h) = hash {
            tx.execute(
                "UPDATE accounts SET password_hash = ?1 WHERE id = ?2",
                params![h, id],
            )?;
            tx.execute("UPDATE tokens SET revoked = 1 WHERE account_id = ?1", [&id])?;
        }
        let admins: i64 = tx.query_row(
            "SELECT COUNT(*) FROM accounts WHERE is_admin = 1 AND disabled = 0",
            [],
            |r| r.get(0),
        )?;
        if admins == 0 {
            return Err(ApiError::bad_request(
                "at least one active administrator is required",
            ));
        }
        tx.commit()?;
        Ok(())
    })
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn revoke_user_sessions(
    State(s): St,
    AdminAuth(me): AdminAuth,
    Path(id): Path<String>,
) -> ApiResult<StatusCode> {
    if id == me.account() {
        return Err(ApiError::bad_request(
            "use Sign out to end your own session",
        ));
    }
    s.db.call(move |c| {
        c.execute("UPDATE tokens SET revoked = 1 WHERE account_id = ?1", [&id])?;
        Ok(())
    })
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn list_playlists(State(s): St, _a: AdminAuth) -> ApiResult<Json<Vec<Value>>> {
    let v = s
        .db
        .call(|c| {
            let mut st = c.prepare(
                "SELECT p.id, p.state_json, a.username, p.revision, p.media_sharing, p.created_at,
                   (SELECT COUNT(*) FROM members m WHERE m.playlist_id = p.id),
                   (SELECT COALESCE(SUM(size),0) FROM assets x WHERE x.playlist_id = p.id)
                 FROM playlists p JOIN accounts a ON a.id = p.owner_id WHERE p.deleted = 0 ORDER BY p.created_at DESC LIMIT 1000",
            )?;
            let rows = st
                .query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, i64>(3)?,
                        r.get::<_, bool>(4)?,
                        r.get::<_, i64>(5)?,
                        r.get::<_, i64>(6)?,
                        r.get::<_, i64>(7)?,
                    ))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows
                .into_iter()
                .map(|(id, state, owner, rev, media, created, members, bytes)| {
                    let st: Option<djaysync_core::PlaylistState> = serde_json::from_str(&state).ok();
                    json!({
                        "id": id, "name": st.as_ref().map(|s| s.name.clone()), "entries": st.as_ref().map(|s| s.entries.len()),
                        "owner": owner, "revision": rev, "media_sharing": media, "created_at": rfc3339(created),
                        "members": members, "audio_bytes": bytes,
                    })
                })
                .collect())
        })
        .await?;
    Ok(Json(v))
}

pub async fn list_uploads(State(s): St, _a: AdminAuth) -> ApiResult<Json<Vec<Value>>> {
    let v = s
        .db
        .call(|c| {
            let mut st = c.prepare(
                "SELECT u.id, a.username, u.size, u.total_chunks, u.created_at, u.expires_at,
                   (SELECT COUNT(*) FROM upload_chunks k WHERE k.upload_id = u.id)
                 FROM uploads u JOIN accounts a ON a.id = u.account_id WHERE u.state = 'open' ORDER BY u.created_at DESC LIMIT 500",
            )?;
            let v = st
                .query_map([], |r| {
                    Ok(json!({
                        "id": r.get::<_, String>(0)?, "user": r.get::<_, String>(1)?, "size": r.get::<_, i64>(2)?,
                        "chunks": r.get::<_, i64>(3)?, "received_chunks": r.get::<_, i64>(6)?,
                        "created_at": rfc3339(r.get(4)?), "expires_at": rfc3339(r.get(5)?),
                    }))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(v)
        })
        .await?;
    Ok(Json(v))
}

pub async fn list_backups(State(s): St, _a: AdminAuth) -> ApiResult<Json<Vec<Value>>> {
    let dir = s.cfg().backup_dir.clone();
    let mut v: Vec<(i64, Value)> = std::fs::read_dir(&dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().ends_with(".sqlite3"))
        .filter_map(|e| {
            let m = e.metadata().ok()?;
            let t = m.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs() as i64;
            Some((t, json!({"file": e.file_name().to_string_lossy(), "size": m.len(), "created_at": rfc3339(t)})))
        })
        .collect();
    v.sort_by_key(|x| std::cmp::Reverse(x.0));
    Ok(Json(v.into_iter().map(|x| x.1).collect()))
}

pub async fn create_backup(State(s): St, _a: AdminAuth) -> ApiResult<Json<Value>> {
    let dir = s.cfg().backup_dir.clone();
    let db = s.db.clone();
    let file = format!("server-{}.sqlite3", now());
    let out = dir.join(&file);
    tokio::task::spawn_blocking(move || {
        std::fs::create_dir_all(&dir)?;
        db.backup_to(&out)
    })
    .await
    .map_err(|_| ApiError::internal())?
    .map_err(|e| {
        tracing::error!(error = %e, "backup failed");
        ApiError::unavailable(
            "the backup could not be written; check free space on the backup volume",
        )
    })?;
    Ok(Json(json!({"file": file})))
}

pub async fn run_gc(State(s): St, _a: AdminAuth) -> ApiResult<Json<Value>> {
    let r = crate::gc::collect(&s).await?;
    Ok(Json(
        json!({"expired_uploads": r.expired_uploads, "deleted_blobs": r.deleted_blobs, "pruned_tokens": r.pruned_tokens}),
    ))
}
