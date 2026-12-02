//! Settings an administrator can change at runtime from the web UI. They are
//! stored in the database and override the file/environment defaults.
//! Deployment settings (paths, listen address, public URL, admin UI exposure)
//! stay in the environment because changing them needs a restart or would
//! weaken security from inside the UI.

use crate::config::{Config, MediaMode, Registration};
use crate::store::{now, Db};
use rusqlite::params;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimeSettings {
    pub registration: Registration,
    pub media_mode: MediaMode,
    pub chunk_bytes: u64,
    pub max_asset_bytes: u64,
    pub media_quota_bytes: u64,
    pub transit_quota_bytes: u64,
    pub per_user_upload_quota_bytes: u64,
    pub max_open_uploads_per_user: u32,
    pub transit_expiry_hours: u64,
    pub gc_interval_secs: u64,
    pub gc_grace_hours: u64,
    pub access_token_ttl_secs: u64,
    pub refresh_token_ttl_days: u64,
    pub invite_default_hours: u32,
}

impl RuntimeSettings {
    pub fn from_config(c: &Config) -> Self {
        Self {
            registration: c.registration,
            media_mode: c.media_mode,
            chunk_bytes: c.chunk_bytes,
            max_asset_bytes: c.max_asset_bytes,
            media_quota_bytes: c.media_quota_bytes,
            transit_quota_bytes: c.transit_quota_bytes,
            per_user_upload_quota_bytes: c.per_user_upload_quota_bytes,
            max_open_uploads_per_user: c.max_open_uploads_per_user,
            transit_expiry_hours: c.transit_expiry_hours,
            gc_interval_secs: c.gc_interval_secs,
            gc_grace_hours: c.gc_grace_hours,
            access_token_ttl_secs: c.access_token_ttl_secs,
            refresh_token_ttl_days: c.refresh_token_ttl_days,
            invite_default_hours: c.invite_default_hours,
        }
    }

    pub fn apply(&self, c: &mut Config) {
        c.registration = self.registration;
        c.media_mode = self.media_mode;
        c.chunk_bytes = self.chunk_bytes;
        c.max_asset_bytes = self.max_asset_bytes;
        c.media_quota_bytes = self.media_quota_bytes;
        c.transit_quota_bytes = self.transit_quota_bytes;
        c.per_user_upload_quota_bytes = self.per_user_upload_quota_bytes;
        c.max_open_uploads_per_user = self.max_open_uploads_per_user;
        c.transit_expiry_hours = self.transit_expiry_hours;
        c.gc_interval_secs = self.gc_interval_secs;
        c.gc_grace_hours = self.gc_grace_hours;
        c.access_token_ttl_secs = self.access_token_ttl_secs;
        c.refresh_token_ttl_days = self.refresh_token_ttl_days;
        c.invite_default_hours = self.invite_default_hours;
    }

    /// Validate by applying to a copy of the base config.
    pub fn validated(&self, base: &Config) -> anyhow::Result<Config> {
        let mut c = base.clone();
        self.apply(&mut c);
        c.validate()?;
        if !(1..=720).contains(&self.invite_default_hours) {
            anyhow::bail!("default invitation expiry must be between 1 and 720 hours");
        }
        if self.max_open_uploads_per_user == 0 || self.max_open_uploads_per_user > 100 {
            anyhow::bail!("open uploads per user must be between 1 and 100");
        }
        if self.gc_interval_secs < 60 {
            anyhow::bail!("maintenance interval must be at least 60 seconds");
        }
        Ok(c)
    }
}

const KEY: &str = "runtime";

/// Base config with persisted overrides applied (invalid overrides are
/// ignored with a warning rather than preventing startup).
pub fn effective(base: &Config, db: &Db) -> anyhow::Result<Config> {
    let stored: Option<String> = db.with(|c| {
        Ok(c.query_row(
            "SELECT value FROM server_settings WHERE key = ?1",
            [KEY],
            |r| r.get(0),
        )
        .ok())
    })?;
    let Some(json) = stored else {
        return Ok(base.clone());
    };
    match serde_json::from_str::<RuntimeSettings>(&json)
        .map_err(anyhow::Error::from)
        .and_then(|s| s.validated(base))
    {
        Ok(c) => Ok(c),
        Err(e) => {
            tracing::warn!(error = %e, "ignoring invalid saved settings");
            Ok(base.clone())
        }
    }
}

pub fn has_overrides(c: &rusqlite::Connection) -> bool {
    c.query_row(
        "SELECT 1 FROM server_settings WHERE key = ?1",
        [KEY],
        |_| Ok(()),
    )
    .is_ok()
}

pub fn save(c: &rusqlite::Connection, s: &RuntimeSettings) -> rusqlite::Result<()> {
    c.execute(
        "INSERT OR REPLACE INTO server_settings (key, value, updated_at) VALUES (?1, ?2, ?3)",
        params![KEY, serde_json::to_string(s).unwrap_or_default(), now()],
    )
    .map(|_| ())
}

pub fn reset(c: &rusqlite::Connection) -> rusqlite::Result<()> {
    c.execute("DELETE FROM server_settings WHERE key = ?1", [KEY])
        .map(|_| ())
}
