//! Resumable media transfers.
//!
//! * Uploads read the original file chunk by chunk (bounded buffers, at most
//!   `PARALLEL` chunks in flight), verify the source did not change during
//!   the upload, and let the server verify the full-file hash.
//! * Downloads stream into `<destination>/.djaysync-partial/<sha>.part`
//!   (same volume as the final file), resume with HTTP ranges, verify size and
//!   SHA-256, and only then rename into place. A partial file never appears
//!   under a playable name.
//! * Space is reserved on the destination volume before writing; the
//!   destination's volume identity is checked so a disconnected external
//!   drive is never replaced by the internal disk.

use crate::client::{backoff, ApiClient, ClientError};
use djaysync_core::*;
use djaysync_media::{placement, quota};
use djaysync_platform::volume::{self, VolumeRef, VolumeState};
use djaysync_protocol::*;
use futures::StreamExt;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const PARALLEL: usize = 2;
const MAX_RETRIES: u32 = 6;

#[derive(Debug, thiserror::Error)]
pub enum TransferError {
    #[error("Destination disconnected")]
    DestinationDisconnected,
    #[error("not enough space: {0}")]
    Space(#[from] quota::QuotaError),
    #[error("the source file changed or was removed during upload")]
    SourceChanged,
    #[error("downloaded file did not match the shared track")]
    Verification,
    #[error("this track has no shared audio file")]
    NoAsset,
    #[error(transparent)]
    Client(#[from] ClientError),
    #[error("file error: {0}")]
    Io(#[from] std::io::Error),
    #[error("cancelled")]
    Cancelled,
}

/// Progress callback: (bytes done, bytes total).
pub type Progress<'a> = &'a (dyn Fn(u64, u64) + Send + Sync);

async fn with_retry<T, F, Fut>(mut f: F) -> Result<T, ClientError>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<T, ClientError>>,
{
    let mut attempt = 0;
    loop {
        match f().await {
            Ok(v) => return Ok(v),
            Err(e) if e.is_transient() && attempt < MAX_RETRIES => {
                let wait = match &e {
                    ClientError::RetryAfter(s) => Duration::from_secs(*s).max(backoff(
                        attempt,
                        Duration::from_millis(500),
                        Duration::from_secs(60),
                    )),
                    _ => backoff(attempt, Duration::from_millis(500), Duration::from_secs(60)),
                };
                tokio::time::sleep(wait).await;
                attempt += 1;
            }
            Err(e) => return Err(e),
        }
    }
}

fn read_chunk(path: &Path, offset: u64, len: usize) -> std::io::Result<Vec<u8>> {
    let mut f = std::fs::File::open(path)?;
    f.seek(SeekFrom::Start(offset))?;
    let mut buf = vec![0u8; len];
    f.read_exact(&mut buf)?;
    Ok(buf)
}

/// Upload the original file for `track` (which must carry sha256 + size).
pub async fn upload(
    client: &ApiClient,
    p: PlaylistId,
    track: &TrackDescriptor,
    path: &Path,
    progress: Progress<'_>,
) -> Result<AssetId, TransferError> {
    let (sha, size) = match (&track.sha256, track.size_bytes) {
        (Some(s), Some(n)) => (s.clone(), n),
        _ => return Err(TransferError::NoAsset),
    };
    let before = djaysync_media::hash::stamp(path)?;
    if before.size != size {
        return Err(TransferError::SourceChanged);
    }
    let req = CreateUploadRequest {
        track_id: track.track_id,
        sha256: sha.clone(),
        size_bytes: size,
    };
    let st = with_retry(|| client.create_upload(p, &req)).await?;
    if let Some(a) = st.asset_id {
        return Ok(a);
    }
    let cs = st.chunk_size;
    let done =
        std::sync::atomic::AtomicU64::new((st.total_chunks - st.missing_chunks.len() as u64) * cs);
    progress(
        done.load(std::sync::atomic::Ordering::Relaxed).min(size),
        size,
    );
    let results: Vec<Result<(), TransferError>> = futures::stream::iter(st.missing_chunks.clone())
        .map(|idx| {
            let path = path.to_path_buf();
            let done = &done;
            async move {
                let off = idx * cs;
                let len = (size - off).min(cs) as usize;
                let data = tokio::task::spawn_blocking(move || read_chunk(&path, off, len))
                    .await
                    .map_err(|e| std::io::Error::other(e.to_string()))??;
                with_retry(|| client.put_chunk(p, st.upload_id, idx, data.clone())).await?;
                let d =
                    done.fetch_add(len as u64, std::sync::atomic::Ordering::Relaxed) + len as u64;
                progress(d.min(size), size);
                Ok(())
            }
        })
        .buffer_unordered(PARALLEL)
        .collect()
        .await;
    for r in results {
        r?;
    }
    let after = djaysync_media::hash::stamp(path).map_err(|_| TransferError::SourceChanged)?;
    if after != before {
        return Err(TransferError::SourceChanged);
    }
    match with_retry(|| client.complete_upload(p, st.upload_id)).await {
        Ok(c) => Ok(c.asset_id),
        Err(ClientError::Api {
            code: ErrorCode::Conflict,
            ..
        }) => Err(TransferError::SourceChanged),
        Err(e) => Err(e.into()),
    }
}

pub struct DownloadTarget<'a> {
    /// User-confirmed destination directory for final managed audio.
    pub dest: &'a Path,
    /// Volume recorded when the destination was chosen.
    pub volume: &'a VolumeRef,
    pub min_free_reserve: u64,
    pub music_used: u64,
    pub music_limit: u64,
}

/// Download, verify and place the audio for `track`. Returns the final path.
pub async fn download(
    client: &ApiClient,
    state: &mut rusqlite::Connection,
    p: PlaylistId,
    track: &TrackDescriptor,
    target: &DownloadTarget<'_>,
    progress: Progress<'_>,
) -> Result<PathBuf, TransferError> {
    let asset = track.asset_id.ok_or(TransferError::NoAsset)?;
    let (sha, size) = match (&track.sha256, track.size_bytes) {
        (Some(s), Some(n)) => (s.clone(), n),
        _ => return Err(TransferError::NoAsset),
    };
    if volume::check(target.dest, target.volume) != VolumeState::Available {
        return Err(TransferError::DestinationDisconnected);
    }
    let pdir = placement::partial_dir(target.dest);
    std::fs::create_dir_all(&pdir)?;
    let part = placement::partial_path(target.dest, &sha);
    let have = std::fs::metadata(&part)
        .map(|m| m.len())
        .unwrap_or(0)
        .min(size);
    let job = format!("download:{p}:{}", track.track_id);
    quota::reserve(
        state,
        &quota::Request {
            job_id: &job,
            volume: &target.volume.mount_point.to_string_lossy(),
            class: "music",
            bytes: size - have,
            free_now: volume::free_space(target.dest),
            min_free_reserve: target.min_free_reserve,
            class_used: target.music_used,
            class_limit: target.music_limit,
        },
    )?;
    let result = async {
        let mut offset = have;
        let mut attempt = 0;
        while offset < size {
            let resp = match client.get_asset(p, asset, offset).await {
                Ok(r) => r,
                Err(e) if e.is_transient() && attempt < MAX_RETRIES => {
                    tokio::time::sleep(backoff(
                        attempt,
                        Duration::from_millis(500),
                        Duration::from_secs(60),
                    ))
                    .await;
                    attempt += 1;
                    continue;
                }
                Err(e) => return Err(TransferError::Client(e)),
            };
            // A 200 response to a ranged request restarts from zero.
            if offset > 0 && resp.status().as_u16() == 200 {
                offset = 0;
            }
            let mut f = std::fs::OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(false)
                .open(&part)?;
            f.set_len(offset)?;
            f.seek(SeekFrom::Start(offset))?;
            let mut stream = resp.bytes_stream();
            let mut broke = false;
            while let Some(chunk) = stream.next().await {
                match chunk {
                    Ok(b) => {
                        if offset + b.len() as u64 > size {
                            return Err(TransferError::Verification);
                        }
                        if volume::check(target.dest, target.volume) != VolumeState::Available {
                            return Err(TransferError::DestinationDisconnected);
                        }
                        f.write_all(&b)?;
                        offset += b.len() as u64;
                        progress(offset, size);
                    }
                    Err(_) => {
                        broke = true;
                        break;
                    }
                }
            }
            f.sync_all()?;
            if broke {
                if attempt >= MAX_RETRIES {
                    return Err(TransferError::Client(ClientError::Offline));
                }
                tokio::time::sleep(backoff(
                    attempt,
                    Duration::from_millis(500),
                    Duration::from_secs(60),
                ))
                .await;
                attempt += 1;
            }
        }
        placement::commit(target.dest, &part, track).map_err(|e| match e {
            placement::PlacementError::Verification => TransferError::Verification,
            placement::PlacementError::DestinationUnavailable => {
                TransferError::DestinationDisconnected
            }
            placement::PlacementError::Io(e) => TransferError::Io(e),
        })
    }
    .await;
    let _ = quota::release(state, &job);
    result
}
