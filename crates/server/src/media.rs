//! Authorised store-and-forward media.
//!
//! * Uploads are resumable: fixed-size chunks, each with its own SHA-256,
//!   written to `transit/<upload>/<index>.chunk` via temp file + rename.
//! * Completion stream-concatenates the chunks, verifies the full-file
//!   SHA-256 and size, and publishes a content-addressed blob in
//!   `media/<aa>/<sha256>` plus a per-playlist asset reference.
//! * Hash dedup happens only *after* the uploader has sent every byte, so the
//!   existence of a blob uploaded by someone else is never revealed.
//! * Downloads require current membership with download permission on the
//!   exact playlist that references the asset, checked on every request.

use crate::auth::Auth;
use crate::config::MediaMode;
use crate::error::{ApiError, ApiResult};
use crate::sequencer::{self, membership};
use crate::store::{now, rfc3339};
use crate::{AppState, Notice};
use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::Response;
use axum::Json;
use bytes::Bytes;
use djaysync_core::{AssetId, OpKind, Operation, OperationId, PlaylistId, Role, UploadId};
use djaysync_protocol::*;
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncSeekExt};

type St = State<Arc<AppState>>;

fn require_media(s: &AppState) -> ApiResult<()> {
    if s.cfg().media_mode != MediaMode::Enabled {
        return Err(ApiError::media_disabled());
    }
    Ok(())
}

fn valid_sha(h: &str) -> bool {
    h.len() == 64
        && h.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub fn blob_path(media_dir: &std::path::Path, sha: &str) -> PathBuf {
    media_dir.join(&sha[..2]).join(sha)
}

fn transit_dir(s: &AppState, upload: &str) -> PathBuf {
    s.cfg().transit_dir.join(upload)
}

struct UploadRow {
    playlist_id: String,
    track_id: String,
    account_id: String,
    sha256: String,
    size: u64,
    chunk_size: u64,
    total_chunks: u64,
    state: String,
    asset_id: Option<String>,
    expires_at: i64,
}

fn load_upload(
    c: &Connection,
    upload: &str,
    playlist: &str,
    account: &str,
) -> ApiResult<UploadRow> {
    let r = c
        .query_row(
            "SELECT playlist_id, track_id, account_id, sha256, size, chunk_size, total_chunks, state, asset_id, expires_at FROM uploads WHERE id = ?1",
            [upload],
            |r| {
                Ok(UploadRow {
                    playlist_id: r.get(0)?,
                    track_id: r.get(1)?,
                    account_id: r.get(2)?,
                    sha256: r.get(3)?,
                    size: r.get::<_, i64>(4)? as u64,
                    chunk_size: r.get::<_, i64>(5)? as u64,
                    total_chunks: r.get::<_, i64>(6)? as u64,
                    state: r.get(7)?,
                    asset_id: r.get(8)?,
                    expires_at: r.get(9)?,
                })
            },
        )
        .optional()?
        .ok_or_else(ApiError::not_found)?;
    // Upload IDs are scoped to the uploader and the playlist in the path.
    if r.playlist_id != playlist || r.account_id != account {
        return Err(ApiError::not_found());
    }
    let m = membership(c, playlist, account)?;
    let media: bool = c.query_row(
        "SELECT media_sharing FROM playlists WHERE id = ?1",
        [playlist],
        |x| x.get(0),
    )?;
    if !m.can_upload || !media {
        return Err(ApiError::forbidden(
            "you are not allowed to upload audio to this playlist",
        ));
    }
    Ok(r)
}

fn status_of(c: &Connection, id: &str, r: &UploadRow) -> ApiResult<UploadStatus> {
    let mut st = c.prepare("SELECT idx FROM upload_chunks WHERE upload_id = ?1")?;
    let have: std::collections::HashSet<u64> = st
        .query_map([id], |x| x.get::<_, i64>(0))?
        .filter_map(|x| x.ok())
        .map(|x| x as u64)
        .collect();
    let missing = (0..r.total_chunks).filter(|i| !have.contains(i)).collect();
    Ok(UploadStatus {
        upload_id: id.parse().map_err(|_| ApiError::internal())?,
        track_id: r.track_id.parse().map_err(|_| ApiError::internal())?,
        state: match r.state.as_str() {
            "complete" => UploadState::Complete,
            "expired" => UploadState::Expired,
            _ => UploadState::Open,
        },
        chunk_size: r.chunk_size,
        total_chunks: r.total_chunks,
        missing_chunks: missing,
        expires_at: rfc3339(r.expires_at),
        asset_id: r.asset_id.as_ref().and_then(|a| a.parse().ok()),
    })
}

/// Bytes currently held by open uploads (reserved transit capacity).
fn transit_reserved(c: &Connection) -> rusqlite::Result<u64> {
    c.query_row(
        "SELECT COALESCE(SUM(size),0) FROM uploads WHERE state = 'open'",
        [],
        |r| r.get::<_, i64>(0),
    )
    .map(|v| v as u64)
}

fn media_used(c: &Connection) -> rusqlite::Result<u64> {
    c.query_row("SELECT COALESCE(SUM(size),0) FROM blobs", [], |r| {
        r.get::<_, i64>(0)
    })
    .map(|v| v as u64)
}

pub async fn create_upload(
    State(s): St,
    a: Auth,
    Path(pid): Path<PlaylistId>,
    Json(req): Json<CreateUploadRequest>,
) -> ApiResult<Json<UploadStatus>> {
    require_media(&s)?;
    if !valid_sha(&req.sha256) {
        return Err(ApiError::bad_request(
            "sha256 must be 64 lower-case hex characters",
        ));
    }
    if req.size_bytes == 0 || req.size_bytes > s.cfg().max_asset_bytes {
        return Err(ApiError::too_large(format!(
            "files larger than {} bytes cannot be shared",
            s.cfg().max_asset_bytes
        )));
    }
    let acc = a.account();
    let cfg = s.cfg().clone();
    let status = s
        .db
        .call(move |c| {
            let p = pid.to_string();
            let m = membership(c, &p, &acc)?;
            let media: bool = c.query_row("SELECT media_sharing FROM playlists WHERE id = ?1", [&p], |r| r.get(0))?;
            if !media {
                return Err(ApiError::media_disabled());
            }
            if !m.can_upload {
                return Err(ApiError::forbidden("you are not allowed to upload audio to this playlist"));
            }
            // The track must be in this playlist with exactly this identity.
            let state = sequencer::load_state(c, &p)?;
            let t = state.tracks.get(&req.track_id).ok_or_else(ApiError::not_found)?;
            if t.sha256.as_deref() != Some(req.sha256.as_str()) || t.size_bytes != Some(req.size_bytes) {
                return Err(ApiError::bad_request("file does not match the shared track"));
            }
            if !state.entries.iter().any(|e| e.track_id == req.track_id) {
                return Err(ApiError::bad_request("track is no longer in this playlist"));
            }
            if c.query_row("SELECT 1 FROM assets WHERE playlist_id = ?1 AND track_id = ?2", params![p, req.track_id.to_string()], |_| Ok(()))
                .optional()?
                .is_some()
            {
                return Err(ApiError::conflict("this track's audio has already been shared"));
            }
            // Resume an existing open upload by the same person.
            let existing: Option<String> = c
                .query_row(
                    "SELECT id FROM uploads WHERE playlist_id = ?1 AND track_id = ?2 AND account_id = ?3 AND state = 'open' AND expires_at > ?4",
                    params![p, req.track_id.to_string(), acc, now()],
                    |r| r.get(0),
                )
                .optional()?;
            if let Some(id) = existing {
                let r = load_upload(c, &id, &p, &acc)?;
                return status_of(c, &id, &r);
            }
            let open: i64 = c.query_row("SELECT COUNT(*) FROM uploads WHERE account_id = ?1 AND state = 'open'", [&acc], |r| r.get(0))?;
            if open as u32 >= cfg.max_open_uploads_per_user {
                return Err(ApiError::rate_limited(60));
            }
            if transit_reserved(c)? + req.size_bytes > cfg.transit_quota_bytes {
                return Err(ApiError::quota("the server's transfer space is full; try again later"));
            }
            // Conservative: always count as new so dedup cannot be observed.
            if media_used(c)? + req.size_bytes > cfg.media_quota_bytes {
                return Err(ApiError::quota("the server's shared audio storage is full"));
            }
            let used: i64 = c.query_row("SELECT upload_bytes FROM accounts WHERE id = ?1", [&acc], |r| r.get(0))?;
            if used as u64 + req.size_bytes > cfg.per_user_upload_quota_bytes {
                return Err(ApiError::quota("you have reached your upload allowance on this server"));
            }
            let id = UploadId::new().to_string();
            let chunks = req.size_bytes.div_ceil(cfg.chunk_bytes);
            let exp = now() + cfg.transit_expiry_hours as i64 * 3600;
            c.execute(
                "INSERT INTO uploads (id, playlist_id, track_id, account_id, sha256, size, chunk_size, total_chunks, state, created_at, expires_at) \
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,'open',?9,?10)",
                params![id, p, req.track_id.to_string(), acc, req.sha256, req.size_bytes as i64, cfg.chunk_bytes as i64, chunks as i64, now(), exp],
            )?;
            let r = load_upload(c, &id, &p, &acc)?;
            status_of(c, &id, &r)
        })
        .await?;
    Ok(Json(status))
}

pub async fn upload_status(
    State(s): St,
    a: Auth,
    Path((pid, uid)): Path<(PlaylistId, UploadId)>,
) -> ApiResult<Json<UploadStatus>> {
    require_media(&s)?;
    let acc = a.account();
    let st =
        s.db.call(move |c| {
            let id = uid.to_string();
            let r = load_upload(c, &id, &pid.to_string(), &acc)?;
            status_of(c, &id, &r)
        })
        .await?;
    Ok(Json(st))
}

pub async fn put_chunk(
    State(s): St,
    a: Auth,
    Path((pid, uid, index)): Path<(PlaylistId, UploadId, u64)>,
    headers: HeaderMap,
    body: Bytes,
) -> ApiResult<StatusCode> {
    require_media(&s)?;
    let claimed = headers
        .get(CHUNK_SHA256_HEADER)
        .and_then(|v| v.to_str().ok())
        .map(|v| v.to_ascii_lowercase())
        .filter(|v| valid_sha(v))
        .ok_or_else(|| ApiError::bad_request("missing or invalid chunk checksum header"))?;
    let actual = hex::encode(Sha256::digest(&body));
    if actual != claimed {
        return Err(ApiError::bad_request(
            "chunk checksum mismatch; please resend",
        ));
    }
    let acc = a.account();
    let id = uid.to_string();
    let p = pid.to_string();
    let (row, already) = {
        let (id, p, acc, claimed) = (id.clone(), p.clone(), acc.clone(), claimed.clone());
        s.db.call(move |c| {
            let r = load_upload(c, &id, &p, &acc)?;
            if r.state != "open" || r.expires_at <= now() {
                return Err(ApiError::new(
                    StatusCode::GONE,
                    ErrorCode::Expired,
                    "upload expired; start again",
                ));
            }
            let have: Option<String> = c
                .query_row(
                    "SELECT sha256 FROM upload_chunks WHERE upload_id = ?1 AND idx = ?2",
                    params![id, index as i64],
                    |x| x.get(0),
                )
                .optional()?;
            Ok((r, have.as_deref() == Some(claimed.as_str())))
        })
        .await?
    };
    if index >= row.total_chunks {
        return Err(ApiError::bad_request("chunk index out of range"));
    }
    let expected = if index + 1 == row.total_chunks {
        row.size - index * row.chunk_size
    } else {
        row.chunk_size
    };
    if body.len() as u64 != expected {
        return Err(ApiError::bad_request(format!(
            "chunk {index} must be exactly {expected} bytes"
        )));
    }
    if already {
        return Ok(StatusCode::NO_CONTENT); // idempotent retry
    }
    let dir = transit_dir(&s, &id);
    tokio::fs::create_dir_all(&dir).await?;
    let tmp = dir.join(format!("{index}.tmp-{}", uuid::Uuid::new_v4().simple()));
    let fin = dir.join(format!("{index}.chunk"));
    {
        use tokio::io::AsyncWriteExt;
        let mut f = tokio::fs::File::create(&tmp).await?;
        f.write_all(&body).await?;
        f.sync_all().await?;
    }
    tokio::fs::rename(&tmp, &fin).await?;
    s.db
        .call(move |c| {
            c.execute(
                "INSERT OR REPLACE INTO upload_chunks (upload_id, idx, sha256, size) VALUES (?1, ?2, ?3, ?4)",
                params![id, index as i64, claimed, body.len() as i64],
            )?;
            Ok(())
        })
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn cancel_upload(
    State(s): St,
    a: Auth,
    Path((pid, uid)): Path<(PlaylistId, UploadId)>,
) -> ApiResult<StatusCode> {
    require_media(&s)?;
    let acc = a.account();
    let id = uid.to_string();
    let id2 = id.clone();
    s.db.call(move |c| {
        let r = load_upload(c, &id2, &pid.to_string(), &acc)?;
        if r.state == "open" {
            c.execute("UPDATE uploads SET state = 'expired' WHERE id = ?1", [&id2])?;
            c.execute("DELETE FROM upload_chunks WHERE upload_id = ?1", [&id2])?;
        }
        Ok(())
    })
    .await?;
    let _ = tokio::fs::remove_dir_all(transit_dir(&s, &id)).await;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn complete_upload(
    State(s): St,
    a: Auth,
    Path((pid, uid)): Path<(PlaylistId, UploadId)>,
) -> ApiResult<Json<UploadComplete>> {
    require_media(&s)?;
    let acc = a.account();
    let actor = a.account_id;
    let id = uid.to_string();
    let p = pid.to_string();
    let row = {
        let (id, p, acc) = (id.clone(), p.clone(), acc.clone());
        s.db.call(move |c| {
            let r = load_upload(c, &id, &p, &acc)?;
            let st = status_of(c, &id, &r)?;
            if r.state == "complete" {
                return Ok((r, None));
            }
            if r.state != "open" || r.expires_at <= now() {
                return Err(ApiError::new(
                    StatusCode::GONE,
                    ErrorCode::Expired,
                    "upload expired; start again",
                ));
            }
            if !st.missing_chunks.is_empty() {
                return Err(ApiError::conflict(format!(
                    "{} chunks are still missing",
                    st.missing_chunks.len()
                )));
            }
            Ok((r, Some(())))
        })
        .await?
    };
    let (r, todo) = row;
    if todo.is_none() {
        let asset_id: AssetId = r
            .asset_id
            .as_deref()
            .and_then(|a| a.parse().ok())
            .ok_or_else(ApiError::internal)?;
        let rev =
            s.db.call(move |c| Ok(sequencer::load_state(c, &p)?.revision))
                .await?;
        return Ok(Json(UploadComplete {
            asset_id,
            revision: rev,
        }));
    }
    // Assemble and verify outside the DB lock.
    let dir = transit_dir(&s, &id);
    let staging = s.cfg().media_dir.join(".staging");
    tokio::fs::create_dir_all(&staging).await?;
    let tmp = staging.join(format!("{id}.assemble"));
    let (sha, size) = {
        use tokio::io::AsyncWriteExt;
        let mut out = tokio::fs::File::create(&tmp).await?;
        let mut h = Sha256::new();
        let mut size = 0u64;
        let mut buf = vec![0u8; 256 * 1024];
        for i in 0..r.total_chunks {
            let mut f = tokio::fs::File::open(dir.join(format!("{i}.chunk")))
                .await
                .map_err(|_| ApiError::conflict("a chunk is missing; please resend it"))?;
            loop {
                let n = f.read(&mut buf).await?;
                if n == 0 {
                    break;
                }
                h.update(&buf[..n]);
                out.write_all(&buf[..n]).await?;
                size += n as u64;
            }
        }
        out.sync_all().await?;
        (hex::encode(h.finalize()), size)
    };
    if sha != r.sha256 || size != r.size {
        let _ = tokio::fs::remove_file(&tmp).await;
        // Drop all chunks so the client re-sends from scratch.
        let id2 = id.clone();
        s.db.call(move |c| {
            Ok(
                c.execute("DELETE FROM upload_chunks WHERE upload_id = ?1", [id2])
                    .map(|_| ())?,
            )
        })
        .await?;
        let _ = tokio::fs::remove_dir_all(&dir).await;
        return Err(ApiError::conflict(
            "the uploaded file did not match its checksum; the upload was reset",
        ));
    }
    let dest = blob_path(&s.cfg().media_dir, &sha);
    if let Some(parent) = dest.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    // Held until the blob row is referenced, so GC cannot remove the file
    // between publication and reference counting.
    let _blob_guard = s.blob_lock.lock().await;
    // Atomic replace with verified identical content.
    tokio::fs::rename(&tmp, &dest).await?;
    let asset = AssetId::new();
    let track: djaysync_core::TrackId = r.track_id.parse().map_err(|_| ApiError::internal())?;
    let (id2, p2, sha2, acc2) = (id.clone(), p.clone(), sha.clone(), acc.clone());
    let rev = s
        .db
        .call(move |c| {
            {
                let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
                tx.execute(
                    "INSERT INTO blobs (sha256, size, refcount, created_at) VALUES (?1, ?2, 0, ?3) ON CONFLICT(sha256) DO NOTHING",
                    params![sha2, size as i64, now()],
                )?;
                tx.execute("UPDATE blobs SET refcount = refcount + 1, unreferenced_since = NULL WHERE sha256 = ?1", [&sha2])?;
                tx.execute(
                    "INSERT INTO assets (id, playlist_id, track_id, sha256, size, created_by, created_at) VALUES (?1,?2,?3,?4,?5,?6,?7)",
                    params![asset.to_string(), p2, track.to_string(), sha2, size as i64, acc2, now()],
                )?;
                tx.execute("UPDATE uploads SET state = 'complete', asset_id = ?1 WHERE id = ?2", params![asset.to_string(), id2])?;
                tx.execute("UPDATE accounts SET upload_bytes = upload_bytes + ?1 WHERE id = ?2", params![size as i64, acc2])?;
                tx.execute("DELETE FROM upload_chunks WHERE upload_id = ?1", [&id2])?;
                tx.commit()?;
            }
            let op = Operation { op_id: OperationId::new(), kind: OpKind::TrackAssetPublished { track_id: track, asset_id: asset } };
            let (_, rev) = sequencer::submit(c, &p2, &actor, Role::Owner, &[op], true)?;
            Ok(rev)
        })
        .await?;
    let _ = tokio::fs::remove_dir_all(&dir).await;
    s.notify(Notice::Revision(pid, rev));
    Ok(Json(UploadComplete {
        asset_id: asset,
        revision: rev,
    }))
}

/// Parse a single `bytes=a-b` range. Multi-range requests are refused.
fn parse_range(h: &str, size: u64) -> Option<(u64, u64)> {
    let spec = h.strip_prefix("bytes=")?;
    if spec.contains(',') {
        return None;
    }
    let (a, b) = spec.split_once('-')?;
    let (start, end) = if a.is_empty() {
        let n: u64 = b.parse().ok()?;
        (size.checked_sub(n.min(size))?, size.checked_sub(1)?)
    } else {
        let s: u64 = a.parse().ok()?;
        let e: u64 = if b.is_empty() {
            size.checked_sub(1)?
        } else {
            b.parse::<u64>().ok()?.min(size.checked_sub(1)?)
        };
        (s, e)
    };
    (start <= end && end < size).then_some((start, end))
}

pub async fn get_asset(
    State(s): St,
    a: Auth,
    Path((pid, aid)): Path<(PlaylistId, AssetId)>,
    headers: HeaderMap,
) -> ApiResult<Response> {
    require_media(&s)?;
    let acc = a.account();
    let (sha, size) =
        s.db.call(move |c| {
            let p = pid.to_string();
            let m = membership(c, &p, &acc)?;
            let media: bool = c.query_row(
                "SELECT media_sharing FROM playlists WHERE id = ?1",
                [&p],
                |r| r.get(0),
            )?;
            let row: Option<(String, i64)> = c
                .query_row(
                    "SELECT sha256, size FROM assets WHERE id = ?1 AND playlist_id = ?2",
                    params![aid.to_string(), p],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let (sha, size) = row.ok_or_else(ApiError::not_found)?;
            if !m.can_download || !media {
                return Err(ApiError::forbidden(
                    "you are not allowed to download audio from this playlist",
                ));
            }
            Ok((sha, size as u64))
        })
        .await?;
    let path = blob_path(&s.cfg().media_dir, &sha);
    let mut f = tokio::fs::File::open(&path)
        .await
        .map_err(|_| ApiError::unavailable("audio file is not available on the server"))?;
    let range = headers.get(header::RANGE).and_then(|v| v.to_str().ok());
    let (status, start, end) = match range {
        None => (StatusCode::OK, 0, size.saturating_sub(1)),
        Some(r) => match parse_range(r, size) {
            Some((a, b)) => (StatusCode::PARTIAL_CONTENT, a, b),
            None => {
                let mut resp = Response::new(Body::empty());
                *resp.status_mut() = StatusCode::RANGE_NOT_SATISFIABLE;
                resp.headers_mut().insert(
                    header::CONTENT_RANGE,
                    HeaderValue::from_str(&format!("bytes */{size}"))
                        .map_err(|_| ApiError::internal())?,
                );
                return Ok(resp);
            }
        },
    };
    let len = if size == 0 { 0 } else { end - start + 1 };
    f.seek(std::io::SeekFrom::Start(start)).await?;
    let stream = tokio_util::io::ReaderStream::with_capacity(f.take(len), 256 * 1024);
    let mut resp = Response::new(Body::from_stream(stream));
    *resp.status_mut() = status;
    let h = resp.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    h.insert(header::CONTENT_LENGTH, HeaderValue::from(len));
    h.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    h.insert(
        header::ETAG,
        HeaderValue::from_str(&format!("\"{sha}\"")).map_err(|_| ApiError::internal())?,
    );
    h.insert(
        "x-content-sha256",
        HeaderValue::from_str(&sha).map_err(|_| ApiError::internal())?,
    );
    if status == StatusCode::PARTIAL_CONTENT {
        h.insert(
            header::CONTENT_RANGE,
            HeaderValue::from_str(&format!("bytes {start}-{end}/{size}"))
                .map_err(|_| ApiError::internal())?,
        );
    }
    Ok(resp)
}

/// Drop asset references of a deleted playlist (blobs are collected later).
pub fn release_playlist_assets(tx: &Transaction, playlist: &str) -> rusqlite::Result<()> {
    let t = now();
    tx.execute(
        "UPDATE blobs SET refcount = refcount - (SELECT COUNT(*) FROM assets a WHERE a.sha256 = blobs.sha256 AND a.playlist_id = ?1) \
         WHERE sha256 IN (SELECT sha256 FROM assets WHERE playlist_id = ?1)",
        [playlist],
    )?;
    tx.execute("UPDATE blobs SET unreferenced_since = ?1 WHERE refcount <= 0 AND unreferenced_since IS NULL", [t])?;
    tx.execute("DELETE FROM assets WHERE playlist_id = ?1", [playlist])?;
    tx.execute(
        "UPDATE uploads SET state = 'expired' WHERE playlist_id = ?1 AND state = 'open'",
        [playlist],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::parse_range;
    #[test]
    fn ranges() {
        assert_eq!(parse_range("bytes=0-9", 100), Some((0, 9)));
        assert_eq!(parse_range("bytes=90-", 100), Some((90, 99)));
        assert_eq!(parse_range("bytes=-10", 100), Some((90, 99)));
        assert_eq!(parse_range("bytes=95-200", 100), Some((95, 99)));
        assert_eq!(parse_range("bytes=100-", 100), None);
        assert_eq!(parse_range("bytes=0-1,4-5", 100), None);
        assert_eq!(parse_range("items=0-1", 100), None);
    }
}
