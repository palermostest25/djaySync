//! Server configuration: optional TOML file plus `DJAYSYNC_*` environment
//! overrides, validated at startup.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Registration {
    /// Accounts can only be created by redeeming a playlist invitation.
    InviteOnly,
    /// No self-service registration; only `admin create-user`.
    Disabled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum MediaMode {
    Disabled,
    Enabled,
}

/// Who may reach the web admin UI and `/v1/admin` API.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AdminUi {
    /// Reachable from anywhere the server is reachable (use Cloudflare Access).
    On,
    /// Refused for requests that arrive through Cloudflare (they carry
    /// `CF-Connecting-IP`); reachable on the LAN/published port only.
    LanOnly,
    Off,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub listen: String,
    /// Canonical public HTTPS URL (e.g. the Cloudflare Tunnel hostname).
    pub public_url: String,
    pub db_path: PathBuf,
    pub media_dir: PathBuf,
    pub transit_dir: PathBuf,
    pub backup_dir: PathBuf,
    pub registration: Registration,
    pub media_mode: MediaMode,
    /// Upload chunk size handed to clients. Keep below the proxy's request
    /// body limit (Cloudflare: 100 MB on Free/Pro plans).
    pub chunk_bytes: u64,
    pub max_asset_bytes: u64,
    /// Total bytes of completed assets.
    pub media_quota_bytes: u64,
    /// Total bytes of in-progress uploads.
    pub transit_quota_bytes: u64,
    /// Bytes one account may have uploaded in total.
    pub per_user_upload_quota_bytes: u64,
    pub max_open_uploads_per_user: u32,
    pub transit_expiry_hours: u64,
    pub gc_interval_secs: u64,
    /// Unreferenced blobs are kept at least this long.
    pub gc_grace_hours: u64,
    pub access_token_ttl_secs: u64,
    pub refresh_token_ttl_days: u64,
    pub invite_default_hours: u32,
    /// Trust `CF-Connecting-IP` for rate limiting (only behind cloudflared).
    pub trust_cf_connecting_ip: bool,
    pub log_level: String,
    pub log_json: bool,
    pub admin_ui: AdminUi,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            listen: "127.0.0.1:8080".into(),
            public_url: "http://localhost:8080".into(),
            db_path: "/data/db/server.sqlite3".into(),
            media_dir: "/data/media".into(),
            transit_dir: "/data/transit".into(),
            backup_dir: "/data/backups".into(),
            registration: Registration::InviteOnly,
            media_mode: MediaMode::Disabled,
            chunk_bytes: 8 * 1024 * 1024,
            max_asset_bytes: 2 * 1024 * 1024 * 1024,
            media_quota_bytes: 200 * 1024 * 1024 * 1024,
            transit_quota_bytes: 20 * 1024 * 1024 * 1024,
            per_user_upload_quota_bytes: 50 * 1024 * 1024 * 1024,
            max_open_uploads_per_user: 8,
            transit_expiry_hours: 7 * 24,
            gc_interval_secs: 3600,
            gc_grace_hours: 72,
            access_token_ttl_secs: 15 * 60,
            refresh_token_ttl_days: 60,
            invite_default_hours: 72,
            trust_cf_connecting_ip: false,
            log_level: "info".into(),
            log_json: false,
            admin_ui: AdminUi::LanOnly,
        }
    }
}

impl Config {
    pub fn load(file: Option<&std::path::Path>) -> anyhow::Result<Self> {
        let mut cfg: Config = match file {
            Some(p) => toml::from_str(&std::fs::read_to_string(p)?)?,
            None => Config::default(),
        };
        cfg.apply_env(|k| std::env::var(k).ok())?;
        cfg.validate()?;
        Ok(cfg)
    }

    pub fn apply_env(&mut self, get: impl Fn(&str) -> Option<String>) -> anyhow::Result<()> {
        macro_rules! s {
            ($k:literal, $f:expr) => {
                if let Some(v) = get($k) {
                    $f = v.into();
                }
            };
        }
        macro_rules! n {
            ($k:literal, $f:expr) => {
                if let Some(v) = get($k) {
                    $f = v
                        .trim()
                        .parse()
                        .map_err(|_| anyhow::anyhow!("{} must be a number", $k))?;
                }
            };
        }
        s!("DJAYSYNC_LISTEN", self.listen);
        s!("DJAYSYNC_PUBLIC_URL", self.public_url);
        s!("DJAYSYNC_DB_PATH", self.db_path);
        s!("DJAYSYNC_MEDIA_DIR", self.media_dir);
        s!("DJAYSYNC_TRANSIT_DIR", self.transit_dir);
        s!("DJAYSYNC_BACKUP_DIR", self.backup_dir);
        s!("DJAYSYNC_LOG_LEVEL", self.log_level);
        if let Some(v) = get("DJAYSYNC_REGISTRATION") {
            self.registration = match v.as_str() {
                "invite-only" => Registration::InviteOnly,
                "disabled" => Registration::Disabled,
                _ => anyhow::bail!("DJAYSYNC_REGISTRATION must be invite-only or disabled"),
            };
        }
        if let Some(v) = get("DJAYSYNC_MEDIA_MODE") {
            self.media_mode = match v.as_str() {
                "enabled" => MediaMode::Enabled,
                "disabled" => MediaMode::Disabled,
                _ => anyhow::bail!("DJAYSYNC_MEDIA_MODE must be enabled or disabled"),
            };
        }
        n!("DJAYSYNC_CHUNK_BYTES", self.chunk_bytes);
        n!("DJAYSYNC_MAX_ASSET_BYTES", self.max_asset_bytes);
        n!("DJAYSYNC_MEDIA_QUOTA_BYTES", self.media_quota_bytes);
        n!("DJAYSYNC_TRANSIT_QUOTA_BYTES", self.transit_quota_bytes);
        n!(
            "DJAYSYNC_PER_USER_UPLOAD_QUOTA_BYTES",
            self.per_user_upload_quota_bytes
        );
        n!(
            "DJAYSYNC_MAX_OPEN_UPLOADS_PER_USER",
            self.max_open_uploads_per_user
        );
        n!("DJAYSYNC_TRANSIT_EXPIRY_HOURS", self.transit_expiry_hours);
        n!("DJAYSYNC_GC_INTERVAL_SECS", self.gc_interval_secs);
        n!("DJAYSYNC_GC_GRACE_HOURS", self.gc_grace_hours);
        n!("DJAYSYNC_ACCESS_TOKEN_TTL_SECS", self.access_token_ttl_secs);
        n!(
            "DJAYSYNC_REFRESH_TOKEN_TTL_DAYS",
            self.refresh_token_ttl_days
        );
        if let Some(v) = get("DJAYSYNC_TRUST_CF_CONNECTING_IP") {
            self.trust_cf_connecting_ip = matches!(v.as_str(), "1" | "true" | "yes");
        }
        if let Some(v) = get("DJAYSYNC_ADMIN_UI") {
            self.admin_ui = match v.as_str() {
                "on" => AdminUi::On,
                "lan-only" => AdminUi::LanOnly,
                "off" => AdminUi::Off,
                _ => anyhow::bail!("DJAYSYNC_ADMIN_UI must be on, lan-only or off"),
            };
        }
        if let Some(v) = get("DJAYSYNC_LOG_JSON") {
            self.log_json = matches!(v.as_str(), "1" | "true" | "yes");
        }
        Ok(())
    }

    pub fn validate(&self) -> anyhow::Result<()> {
        let url = self.public_url.trim_end_matches('/');
        if !url.starts_with("https://") && !djaysync_protocol::is_lan_http(url) {
            anyhow::bail!(
                "public_url must be https:// (plain http is only allowed for local-network addresses such as http://truenas:8080 or http://192.168.1.10:8080)"
            );
        }
        if self.chunk_bytes < 256 * 1024 || self.chunk_bytes > 64 * 1024 * 1024 {
            anyhow::bail!("chunk_bytes must be between 256 KiB and 64 MiB");
        }
        if self.max_asset_bytes == 0 || self.max_asset_bytes > 16 * 1024 * 1024 * 1024 {
            anyhow::bail!("max_asset_bytes must be between 1 byte and 16 GiB");
        }
        if self.access_token_ttl_secs < 60 || self.access_token_ttl_secs > 24 * 3600 {
            anyhow::bail!("access_token_ttl_secs must be between 60 and 86400");
        }
        if self.refresh_token_ttl_days == 0 || self.refresh_token_ttl_days > 365 {
            anyhow::bail!("refresh_token_ttl_days must be between 1 and 365");
        }
        if self.transit_expiry_hours == 0 {
            anyhow::bail!("transit_expiry_hours must be positive");
        }
        Ok(())
    }

    pub fn public_url(&self) -> &str {
        self.public_url.trim_end_matches('/')
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn env_overrides_and_validation() {
        let mut c = Config::default();
        c.apply_env(|k| match k {
            "DJAYSYNC_PUBLIC_URL" => Some("https://djaysync.example.com".into()),
            "DJAYSYNC_MEDIA_MODE" => Some("enabled".into()),
            "DJAYSYNC_CHUNK_BYTES" => Some("1048576".into()),
            _ => None,
        })
        .unwrap();
        c.validate().unwrap();
        assert_eq!(c.media_mode, MediaMode::Enabled);
        c.public_url = "http://djaysync.example.com".into();
        assert!(c.validate().is_err(), "remote plain http rejected");
        c.public_url = "http://truenas:8080".into();
        assert!(c.validate().is_ok(), "LAN http allowed");
        assert!(c
            .apply_env(|k| (k == "DJAYSYNC_REGISTRATION").then(|| "open".to_string()))
            .is_err());
    }
}
