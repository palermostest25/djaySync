//! Transactional disk-space reservations per volume.
//!
//! Every download reserves its full size (plus filesystem slack) on the
//! destination volume before writing, and staging bytes on the cache volume
//! if staged separately. A reservation is refused if it would exceed the
//! managed-music quota or leave less than the free-space reserve, counting
//! all other active reservations on the same volume.

use rusqlite::{params, Connection};

pub const DDL: &str = "CREATE TABLE IF NOT EXISTS reservations (
    job_id TEXT NOT NULL, volume TEXT NOT NULL, class TEXT NOT NULL, bytes INTEGER NOT NULL,
    PRIMARY KEY (job_id, volume, class))";

/// Allocation overhead allowance: round up to 64 KiB blocks plus 1%.
pub fn with_slack(bytes: u64) -> u64 {
    let blocks = bytes.div_ceil(65536) * 65536;
    blocks + blocks / 100
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum QuotaError {
    #[error("not enough free space on {volume}: {needed} bytes needed, {available} available after the reserve")]
    Space {
        volume: String,
        needed: u64,
        available: u64,
    },
    #[error("the {class} limit of {limit} bytes would be exceeded")]
    Limit { class: String, limit: u64 },
    #[error("free space could not be determined")]
    Unknown,
}

pub struct Request<'a> {
    pub job_id: &'a str,
    pub volume: &'a str,
    /// `music` (final managed audio) or `cache` (staging).
    pub class: &'a str,
    pub bytes: u64,
    /// Free bytes reported by the filesystem right now.
    pub free_now: Option<u64>,
    /// Minimum bytes that must remain free on the volume.
    pub min_free_reserve: u64,
    /// Bytes already used by this class (e.g. managed music on disk).
    pub class_used: u64,
    /// Limit for this class (`u64::MAX` = unlimited).
    pub class_limit: u64,
}

pub fn reserve(c: &mut Connection, r: &Request) -> Result<u64, QuotaError> {
    let tx = c
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(|_| QuotaError::Unknown)?;
    let need = with_slack(r.bytes);
    let others_vol: i64 = tx
        .query_row(
            "SELECT COALESCE(SUM(bytes),0) FROM reservations WHERE volume = ?1 AND job_id != ?2",
            params![r.volume, r.job_id],
            |x| x.get(0),
        )
        .map_err(|_| QuotaError::Unknown)?;
    let others_class: i64 = tx
        .query_row(
            "SELECT COALESCE(SUM(bytes),0) FROM reservations WHERE class = ?1 AND job_id != ?2",
            params![r.class, r.job_id],
            |x| x.get(0),
        )
        .map_err(|_| QuotaError::Unknown)?;
    if r.class_used
        .saturating_add(others_class as u64)
        .saturating_add(need)
        > r.class_limit
    {
        return Err(QuotaError::Limit {
            class: r.class.into(),
            limit: r.class_limit,
        });
    }
    let free = r.free_now.ok_or(QuotaError::Unknown)?;
    let available = free
        .saturating_sub(others_vol as u64)
        .saturating_sub(r.min_free_reserve);
    if need > available {
        return Err(QuotaError::Space {
            volume: r.volume.into(),
            needed: need,
            available,
        });
    }
    tx.execute(
        "INSERT OR REPLACE INTO reservations (job_id, volume, class, bytes) VALUES (?1, ?2, ?3, ?4)",
        params![r.job_id, r.volume, r.class, need as i64],
    )
    .map_err(|_| QuotaError::Unknown)?;
    tx.commit().map_err(|_| QuotaError::Unknown)?;
    Ok(need)
}

pub fn release(c: &Connection, job_id: &str) -> rusqlite::Result<()> {
    c.execute("DELETE FROM reservations WHERE job_id = ?1", [job_id])
        .map(|_| ())
}

pub fn reserved_on(c: &Connection, volume: &str) -> u64 {
    c.query_row(
        "SELECT COALESCE(SUM(bytes),0) FROM reservations WHERE volume = ?1",
        [volume],
        |r| r.get::<_, i64>(0),
    )
    .map(|v| v as u64)
    .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn req<'a>(job: &'a str, bytes: u64, free: u64) -> Request<'a> {
        Request {
            job_id: job,
            volume: "/Volumes/Ext",
            class: "music",
            bytes,
            free_now: Some(free),
            min_free_reserve: 1_000_000,
            class_used: 0,
            class_limit: 10_000_000,
        }
    }
    #[test]
    fn concurrent_reservations_respect_reserve_and_limit() {
        let mut c = Connection::open_in_memory().unwrap();
        c.execute_batch(DDL).unwrap();
        reserve(&mut c, &req("a", 3_000_000, 8_000_000)).unwrap();
        // Second job would eat into the free-space reserve once A counts.
        assert!(matches!(
            reserve(&mut c, &req("b", 4_500_000, 8_000_000)),
            Err(QuotaError::Space { .. })
        ));
        // Class limit.
        let mut r = req("c", 2_000_000, u64::MAX / 2);
        r.class_used = 6_000_000;
        assert!(matches!(reserve(&mut c, &r), Err(QuotaError::Limit { .. })));
        release(&c, "a").unwrap();
        reserve(&mut c, &req("b", 4_500_000, 8_000_000)).unwrap();
        assert!(reserved_on(&c, "/Volumes/Ext") >= 4_500_000);
        // Unknown free space refuses rather than guessing.
        let mut u = req("d", 1, 0);
        u.free_now = None;
        assert_eq!(reserve(&mut c, &u), Err(QuotaError::Unknown));
    }
}
