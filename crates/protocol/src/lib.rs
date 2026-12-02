//! Versioned API contracts shared by the server, the agent and tests.
//! The human-readable contract lives in `docs/PROTOCOL.md` and
//! `docs/openapi.yaml`; a test asserts the two stay in sync with [`ROUTES`].

use djaysync_core::{
    AcceptedOp, AccountId, AssetId, DeviceId, EntryId, InviteId, OpKind, Operation, OperationId,
    PlaylistId, PlaylistState, Revision, Role, TrackId, UploadId,
};
use serde::{Deserialize, Serialize};

/// Protocol major version. Requests carrying a different major version are
/// rejected with `unsupported_protocol`.
pub const PROTOCOL_VERSION: u32 = 1;
/// Header carrying [`PROTOCOL_VERSION`].
pub const PROTOCOL_HEADER: &str = "x-djaysync-protocol";
/// Header carrying the hex SHA-256 of an uploaded chunk.
pub const CHUNK_SHA256_HEADER: &str = "x-chunk-sha256";
/// Header carrying an idempotency key for non-op POSTs.
pub const IDEMPOTENCY_HEADER: &str = "idempotency-key";

/// Every route exposed by the server (method, path template). Used by the
/// OpenAPI consistency test.
pub const ROUTES: &[(&str, &str)] = &[
    ("GET", "/healthz"),
    ("GET", "/readyz"),
    ("GET", "/v1/info"),
    ("POST", "/v1/auth/bootstrap"),
    ("POST", "/v1/auth/login"),
    ("POST", "/v1/auth/refresh"),
    ("POST", "/v1/auth/logout"),
    ("POST", "/v1/auth/register"),
    ("GET", "/v1/devices"),
    ("DELETE", "/v1/devices/{device_id}"),
    ("GET", "/v1/playlists"),
    ("POST", "/v1/playlists"),
    ("PATCH", "/v1/playlists/{playlist_id}"),
    ("DELETE", "/v1/playlists/{playlist_id}"),
    ("GET", "/v1/playlists/{playlist_id}/snapshot"),
    ("GET", "/v1/playlists/{playlist_id}/events"),
    ("POST", "/v1/playlists/{playlist_id}/ops"),
    ("POST", "/v1/playlists/{playlist_id}/invites"),
    ("GET", "/v1/playlists/{playlist_id}/invites"),
    ("DELETE", "/v1/playlists/{playlist_id}/invites/{invite_id}"),
    ("POST", "/v1/invites/preview"),
    ("POST", "/v1/invites/accept"),
    ("GET", "/v1/playlists/{playlist_id}/members"),
    ("PATCH", "/v1/playlists/{playlist_id}/members/{account_id}"),
    ("DELETE", "/v1/playlists/{playlist_id}/members/{account_id}"),
    ("POST", "/v1/playlists/{playlist_id}/assets/uploads"),
    (
        "GET",
        "/v1/playlists/{playlist_id}/assets/uploads/{upload_id}",
    ),
    (
        "PUT",
        "/v1/playlists/{playlist_id}/assets/uploads/{upload_id}/chunks/{index}",
    ),
    (
        "POST",
        "/v1/playlists/{playlist_id}/assets/uploads/{upload_id}/complete",
    ),
    (
        "DELETE",
        "/v1/playlists/{playlist_id}/assets/uploads/{upload_id}",
    ),
    ("GET", "/v1/playlists/{playlist_id}/assets/{asset_id}"),
    ("GET", "/v1/events/ws"),
    // Administrator API used by the embedded web UI (/admin).
    ("GET", "/v1/admin/setup-state"),
    ("GET", "/v1/admin/overview"),
    ("GET", "/v1/admin/settings"),
    ("PUT", "/v1/admin/settings"),
    ("DELETE", "/v1/admin/settings"),
    ("GET", "/v1/admin/users"),
    ("POST", "/v1/admin/users"),
    ("PATCH", "/v1/admin/users/{account_id}"),
    ("POST", "/v1/admin/users/{account_id}/revoke-sessions"),
    ("GET", "/v1/admin/playlists"),
    ("GET", "/v1/admin/uploads"),
    ("GET", "/v1/admin/backups"),
    ("POST", "/v1/admin/backups"),
    ("POST", "/v1/admin/maintenance/gc"),
];

// ---------------------------------------------------------------- errors

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    BadRequest,
    Unauthorized,
    Forbidden,
    NotFound,
    Conflict,
    PayloadTooLarge,
    RateLimited,
    UnsupportedProtocol,
    QuotaExceeded,
    MediaDisabled,
    Expired,
    Internal,
    Unavailable,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ErrorBody {
    pub code: ErrorCode,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_after_secs: Option<u64>,
}

// ---------------------------------------------------------------- info / health

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ServerInfo {
    pub protocol_version: u32,
    pub server_version: String,
    /// Canonical public HTTPS origin configured by the operator.
    pub public_url: String,
    pub media_enabled: bool,
    pub max_chunk_bytes: u64,
    pub max_asset_bytes: u64,
    pub registration: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Health {
    pub status: String,
}

// ---------------------------------------------------------------- auth

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BootstrapRequest {
    /// One-time secret printed by `djaysync-server admin bootstrap-token`.
    pub bootstrap_token: String,
    pub username: String,
    pub password: String,
    pub device_name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LoginRequest {
    pub username: String,
    pub password: String,
    pub device_name: String,
}

/// Create an account using a playlist invitation code (invite-only
/// registration). The invitation is redeemed in the same transaction.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RegisterRequest {
    pub invite_code: String,
    pub username: String,
    pub password: String,
    pub device_name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RefreshRequest {
    pub refresh_token: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Session {
    pub account_id: AccountId,
    pub device_id: DeviceId,
    pub username: String,
    pub is_admin: bool,
    pub access_token: String,
    pub access_expires_in_secs: u64,
    /// Rotated on every refresh; the previous value is invalidated.
    pub refresh_token: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceInfo {
    pub device_id: DeviceId,
    pub name: String,
    pub created_at: String,
    pub last_seen_at: Option<String>,
    pub current: bool,
}

// ---------------------------------------------------------------- playlists

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreatePlaylistRequest {
    /// Client-generated ID so that a retried create is idempotent.
    pub playlist_id: PlaylistId,
    pub name: String,
    /// Allow original-audio transfer for this playlist (default off).
    #[serde(default)]
    pub media_sharing: bool,
    /// Initial entries, applied atomically as revisions 1..n.
    #[serde(default)]
    pub initial_ops: Vec<Operation>,
}

/// Owner-only playlist settings.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdatePlaylistRequest {
    #[serde(default)]
    pub media_sharing: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlaylistSummary {
    pub playlist_id: PlaylistId,
    pub name: String,
    pub revision: Revision,
    pub role: Role,
    pub owner: String,
    pub member_count: u32,
    pub entry_count: u32,
    pub media_sharing: bool,
    pub can_upload: bool,
    pub can_download: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Snapshot {
    pub summary: PlaylistSummary,
    pub state: PlaylistState,
    /// Revision of the oldest event still available. Clients whose cursor is
    /// older than this must resynchronise from this snapshot.
    pub min_event_revision: Revision,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EventsPage {
    pub events: Vec<AcceptedOp>,
    pub latest_revision: Revision,
    pub has_more: bool,
    /// True when `after` predates compaction; fetch a snapshot instead.
    pub snapshot_required: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubmitOpsRequest {
    /// Revision the client's pending ops were derived against (informational;
    /// ops are anchor-based and do not require it to be current).
    pub base_revision: Revision,
    pub ops: Vec<Operation>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OpStatus {
    Accepted,
    /// Same op_id already accepted earlier; `revision` is the original one.
    Duplicate,
    Rejected,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OpResult {
    pub op_id: OperationId,
    pub status: OpStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<Revision>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubmitOpsResponse {
    pub results: Vec<OpResult>,
    pub latest_revision: Revision,
}

// ---------------------------------------------------------------- invites & members

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateInviteRequest {
    pub role: Role,
    #[serde(default)]
    pub can_download: bool,
    #[serde(default)]
    pub can_upload: bool,
    /// 1..=720 hours; default 72.
    #[serde(default)]
    pub expires_in_hours: Option<u32>,
    /// Optionally bind the invitation to an existing username.
    #[serde(default)]
    pub bind_username: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InviteCreated {
    pub invite_id: InviteId,
    /// Secret code, returned once. Share via `djaysync://join#...` or copy/paste.
    pub code: String,
    pub expires_at: String,
    pub server_url: String,
    pub deep_link: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InviteInfo {
    pub invite_id: InviteId,
    pub role: Role,
    pub created_by: String,
    pub expires_at: String,
    pub redeemed: bool,
    pub revoked: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InviteCodeRequest {
    pub code: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InvitePreview {
    pub playlist_name: String,
    pub invited_by: String,
    pub role: Role,
    pub can_download: bool,
    pub server_url: String,
    pub expires_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemberInfo {
    pub account_id: AccountId,
    pub username: String,
    pub role: Role,
    pub can_upload: bool,
    pub can_download: bool,
    pub joined_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateMemberRequest {
    #[serde(default)]
    pub role: Option<Role>,
    #[serde(default)]
    pub can_upload: Option<bool>,
    #[serde(default)]
    pub can_download: Option<bool>,
}

// ---------------------------------------------------------------- media

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateUploadRequest {
    pub track_id: TrackId,
    pub sha256: String,
    pub size_bytes: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UploadState {
    Open,
    Complete,
    Expired,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UploadStatus {
    pub upload_id: UploadId,
    pub track_id: TrackId,
    pub state: UploadState,
    pub chunk_size: u64,
    pub total_chunks: u64,
    /// Indices of chunks the server still needs.
    pub missing_chunks: Vec<u64>,
    pub expires_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asset_id: Option<AssetId>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UploadComplete {
    pub asset_id: AssetId,
    pub revision: Revision,
}

// ---------------------------------------------------------------- websocket

/// Messages sent by the server over `/v1/events/ws`. Notifications are hints;
/// clients always fetch events over HTTPS using their cursor.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum WsServerMessage {
    Hello {
        protocol_version: u32,
        heartbeat_secs: u64,
    },
    Revision {
        playlist_id: PlaylistId,
        revision: Revision,
    },
    MembershipChanged {
        playlist_id: PlaylistId,
    },
    Ping {
        nonce: u64,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum WsClientMessage {
    Pong { nonce: u64 },
}

/// Deep link format for invitations. The secret code travels in the fragment
/// so it is never sent to a web server or written to proxy query logs.
pub fn invite_deep_link(server_url: &str, code: &str) -> String {
    let enc = |s: &str| -> String {
        s.bytes()
            .map(|b| match b {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                    (b as char).to_string()
                }
                _ => format!("%{b:02X}"),
            })
            .collect()
    };
    format!(
        "djaysync://join#server={}&code={}",
        enc(server_url),
        enc(code)
    )
}

/// Parse a deep link produced by [`invite_deep_link`]. Returns (server, code).
pub fn parse_invite_deep_link(link: &str) -> Option<(String, String)> {
    let frag = link.strip_prefix("djaysync://join#")?;
    let mut server = None;
    let mut code = None;
    for part in frag.split('&') {
        let (k, v) = part.split_once('=')?;
        let v = percent_decode(v)?;
        match k {
            "server" => server = Some(v),
            "code" => code = Some(v),
            _ => {}
        }
    }
    Some((server?, code?))
}

fn percent_decode(s: &str) -> Option<String> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            let h = std::str::from_utf8(b.get(i + 1..i + 3)?).ok()?;
            out.push(u8::from_str_radix(h, 16).ok()?);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// Convenience re-exports for clients.
pub use djaysync_core::Position;
pub type EntryRef = EntryId;
pub type OpKindRef = OpKind;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deep_link_round_trip_keeps_secret_in_fragment() {
        let l = invite_deep_link("https://djaysync.example.com", "AbC-12_x");
        assert!(l.starts_with("djaysync://join#"));
        assert!(!l.contains('?'));
        let (s, c) = parse_invite_deep_link(&l).unwrap();
        assert_eq!(s, "https://djaysync.example.com");
        assert_eq!(c, "AbC-12_x");
    }

    #[test]
    fn ws_messages_are_tagged() {
        let m = WsServerMessage::Ping { nonce: 3 };
        assert_eq!(
            serde_json::to_string(&m).unwrap(),
            r#"{"type":"ping","nonce":3}"#
        );
    }
}

/// Plain `http://` is only acceptable for addresses on the local network:
/// loopback, private IPv4 ranges, IPv6 loopback/ULA/link-local, `.local`,
/// `.lan`, `.home.arpa` and single-label host names (e.g. `http://truenas:8080`).
/// Anything reachable over the internet must use HTTPS.
pub fn is_lan_http(url: &str) -> bool {
    let Some(rest) = url.trim().strip_prefix("http://") else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = if let Some(v6) = authority.strip_prefix('[') {
        let h = v6.split(']').next().unwrap_or("");
        let h = h.to_ascii_lowercase();
        return h == "::1" || h.starts_with("fc") || h.starts_with("fd") || h.starts_with("fe80");
    } else {
        authority
            .rsplit_once(':')
            .map(|(h, p)| {
                if p.chars().all(|c| c.is_ascii_digit()) {
                    h
                } else {
                    authority
                }
            })
            .unwrap_or(authority)
    };
    let host = host.to_ascii_lowercase();
    if host.is_empty() {
        return false;
    }
    if let Ok(ip) = host.parse::<std::net::Ipv4Addr>() {
        return ip.is_loopback() || ip.is_private() || ip.is_link_local();
    }
    if !host
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.')
    {
        return false;
    }
    host == "localhost"
        || !host.contains('.')
        || host.ends_with(".local")
        || host.ends_with(".lan")
        || host.ends_with(".home.arpa")
        || host.ends_with(".internal")
}

#[cfg(test)]
mod lan_tests {
    use super::is_lan_http;
    #[test]
    fn lan_http_rules() {
        for ok in [
            "http://localhost:8080",
            "http://127.0.0.1:8080",
            "http://192.168.1.20:8080",
            "http://10.0.0.5",
            "http://172.20.1.1:8080/",
            "http://truenas:8080",
            "http://nas.local:8080",
            "http://[fd00::1]:8080",
            "http://nas.home.arpa",
        ] {
            assert!(is_lan_http(ok), "{ok}");
        }
        for bad in [
            "http://example.com",
            "http://8.8.8.8",
            "https://nas.local",
            "http://172.32.0.1",
            "http://djaysync.example.com:8080",
            "ftp://nas",
        ] {
            assert!(!is_lan_http(bad), "{bad}");
        }
    }
}
