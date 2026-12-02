//! Periodic maintenance: expire stale uploads, delete unreferenced blobs
//! after the grace period, prune expired tokens.

use crate::media::blob_path;
use crate::store::now;
use crate::AppState;
use rusqlite::params;
use std::sync::Arc;

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct GcReport {
    pub expired_uploads: usize,
    pub deleted_blobs: usize,
    pub pruned_tokens: usize,
}

pub async fn run(s: Arc<AppState>) {
    let mut t = tokio::time::interval(std::time::Duration::from_secs(
        s.cfg().gc_interval_secs.max(60),
    ));
    loop {
        t.tick().await;
        match collect(&s).await {
            Ok(r) if r != GcReport::default() => tracing::info!(?r, "maintenance"),
            Ok(_) => {}
            Err(e) => tracing::warn!(error = %e.message, "maintenance failed"),
        }
    }
}

pub async fn collect(s: &AppState) -> Result<GcReport, crate::error::ApiError> {
    let grace = s.cfg().gc_grace_hours as i64 * 3600;
    let (expired, blobs, tokens) = s
        .db
        .call(move |c| {
            let t = now();
            let expired: Vec<String> = {
                let mut st = c.prepare("SELECT id FROM uploads WHERE state = 'open' AND expires_at <= ?1")?;
                let v = st.query_map([t], |r| r.get(0))?.collect::<Result<_, _>>()?;
                v
            };
            for id in &expired {
                c.execute("UPDATE uploads SET state = 'expired' WHERE id = ?1", [id])?;
                c.execute("DELETE FROM upload_chunks WHERE upload_id = ?1", [id])?;
            }
            let blobs: Vec<String> = {
                let mut st = c.prepare("SELECT sha256 FROM blobs WHERE refcount <= 0 AND unreferenced_since IS NOT NULL AND unreferenced_since <= ?1")?;
                let v = st.query_map([t - grace], |r| r.get(0))?.collect::<Result<_, _>>()?;
                v
            };
            let tokens = c.execute("DELETE FROM tokens WHERE expires_at < ?1", params![t - 86400])?;
            Ok((expired, blobs, tokens))
        })
        .await?;
    for id in &expired {
        let _ = tokio::fs::remove_dir_all(s.cfg().transit_dir.join(id)).await;
    }
    let mut deleted = 0;
    let _guard = s.blob_lock.lock().await;
    for sha in &blobs {
        let sha2 = sha.clone();
        // Delete the row only if still unreferenced, then the file.
        let n =
            s.db.call(move |c| {
                Ok(c.execute(
                    "DELETE FROM blobs WHERE sha256 = ?1 AND refcount <= 0",
                    [sha2],
                )?)
            })
            .await?;
        if n == 1 {
            let _ = tokio::fs::remove_file(blob_path(&s.cfg().media_dir, sha)).await;
            deleted += 1;
        }
    }
    Ok(GcReport {
        expired_uploads: expired.len(),
        deleted_blobs: deleted,
        pruned_tokens: tokens,
    })
}
