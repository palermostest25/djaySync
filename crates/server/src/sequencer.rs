//! Transactional per-playlist operation sequencer.

use crate::error::{ApiError, ApiResult};
use crate::store::{now, rfc3339};
use djaysync_core::{
    AcceptedOp, AccountId, ApplyOutcome, OpKind, Operation, PlaylistState, Revision, Role,
};
use djaysync_protocol::{OpResult, OpStatus};
use rusqlite::{params, Connection, OptionalExtension, Transaction};

#[derive(Debug, Clone, Copy)]
pub struct Membership {
    pub role: Role,
    pub can_upload: bool,
    pub can_download: bool,
}

/// Membership of `account` in a live playlist. Non-members and deleted
/// playlists both map to `not_found` (no existence oracle).
pub fn membership(c: &Connection, playlist: &str, account: &str) -> ApiResult<Membership> {
    let row = c
        .query_row(
            "SELECT m.role, m.can_upload, m.can_download FROM members m JOIN playlists p ON p.id = m.playlist_id \
             WHERE m.playlist_id = ?1 AND m.account_id = ?2 AND p.deleted = 0",
            params![playlist, account],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, bool>(1)?, r.get::<_, bool>(2)?)),
        )
        .optional()?;
    let (role, up, down) = row.ok_or_else(ApiError::not_found)?;
    Ok(Membership {
        role: Role::parse(&role).ok_or_else(ApiError::internal)?,
        can_upload: up,
        can_download: down,
    })
}

pub fn load_state(c: &Connection, playlist: &str) -> ApiResult<PlaylistState> {
    let json: String = c
        .query_row(
            "SELECT state_json FROM playlists WHERE id = ?1 AND deleted = 0",
            [playlist],
            |r| r.get(0),
        )
        .optional()?
        .ok_or_else(ApiError::not_found)?;
    serde_json::from_str(&json).map_err(|_| ApiError::internal())
}

fn save_state(tx: &Transaction, state: &PlaylistState) -> ApiResult<()> {
    let json = serde_json::to_string(state).map_err(|_| ApiError::internal())?;
    tx.execute(
        "UPDATE playlists SET state_json = ?1, revision = ?2 WHERE id = ?3",
        params![json, state.revision as i64, state.playlist_id.to_string()],
    )?;
    Ok(())
}

/// Apply a batch of operations atomically, in order. Each op is accepted,
/// recognised as a duplicate (same op_id), or rejected with a reason;
/// rejection of one op does not affect the others.
pub fn submit(
    c: &mut Connection,
    playlist: &str,
    actor: &AccountId,
    role: Role,
    ops: &[Operation],
    allow_internal: bool,
) -> ApiResult<(Vec<OpResult>, Revision)> {
    if ops.len() > djaysync_core::limits::MAX_OPS_PER_BATCH {
        return Err(ApiError::too_large("too many operations in one request"));
    }
    let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let mut state = load_state(&tx, playlist)?;
    let mut results = Vec::with_capacity(ops.len());
    let t = now();
    for op in ops {
        let op_id = op.op_id.to_string();
        let dup: Option<i64> = tx
            .query_row(
                "SELECT revision FROM events WHERE playlist_id = ?1 AND op_id = ?2",
                params![playlist, op_id],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(rev) = dup {
            results.push(OpResult {
                op_id: op.op_id,
                status: OpStatus::Duplicate,
                revision: Some(rev as u64),
                error: None,
            });
            continue;
        }
        let reject = |m: &str| OpResult {
            op_id: op.op_id,
            status: OpStatus::Rejected,
            revision: None,
            error: Some(m.to_string()),
        };
        if !op.kind.is_client_submittable() && !allow_internal {
            results.push(reject("operation type is server-only"));
            continue;
        }
        if !role.can_edit() {
            results.push(reject("viewers cannot change this playlist"));
            continue;
        }
        let rev = state.revision + 1;
        let mut next = state.clone();
        match next.apply(&op.kind, *actor, rev) {
            Ok(outcome) => {
                let note = match outcome {
                    ApplyOutcome::Changed => None,
                    ApplyOutcome::NoOp(n) => Some(n),
                };
                tx.execute(
                    "INSERT INTO events (playlist_id, revision, op_id, actor_id, kind_json, accepted_at, note) VALUES (?1,?2,?3,?4,?5,?6,?7)",
                    params![
                        playlist,
                        rev as i64,
                        op_id,
                        actor.to_string(),
                        serde_json::to_string(&op.kind).map_err(|_| ApiError::internal())?,
                        t,
                        note
                    ],
                )?;
                state = next;
                results.push(OpResult {
                    op_id: op.op_id,
                    status: OpStatus::Accepted,
                    revision: Some(rev),
                    error: None,
                });
            }
            Err(e) => results.push(reject(&e.to_string())),
        }
    }
    state.check_invariants().map_err(|e| {
        tracing::error!(error = %e, "invariant violated; rolling back batch");
        ApiError::internal()
    })?;
    save_state(&tx, &state)?;
    tx.commit()?;
    Ok((results, state.revision))
}

pub fn events_after(
    c: &Connection,
    playlist: &str,
    after: Revision,
    limit: usize,
) -> ApiResult<Vec<AcceptedOp>> {
    let mut stmt = c.prepare(
        "SELECT revision, op_id, actor_id, kind_json, accepted_at, note FROM events \
         WHERE playlist_id = ?1 AND revision > ?2 ORDER BY revision LIMIT ?3",
    )?;
    let rows = stmt.query_map(params![playlist, after as i64, limit as i64], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, i64>(4)?,
            r.get::<_, Option<String>>(5)?,
        ))
    })?;
    let mut out = Vec::new();
    for r in rows {
        let (rev, op, actor, kind, at, note) = r?;
        let kind: OpKind = serde_json::from_str(&kind).map_err(|_| ApiError::internal())?;
        out.push(AcceptedOp {
            revision: rev as u64,
            op_id: op.parse().map_err(|_| ApiError::internal())?,
            actor: actor.parse().map_err(|_| ApiError::internal())?,
            kind,
            accepted_at: rfc3339(at),
            note,
        });
    }
    Ok(out)
}
