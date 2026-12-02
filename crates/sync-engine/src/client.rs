//! HTTPS client for the djaySync server.
//!
//! * TLS via rustls with system-independent webpki roots; plain HTTP only for
//!   localhost development servers.
//! * Access token in memory; the session (including the rotating refresh
//!   token) persisted only through the platform credential store.
//! * One automatic refresh on 401; typed errors for 413/429/5xx with
//!   Retry-After so callers can back off with jitter.

use djaysync_core::*;
use djaysync_platform::CredentialStore;
use djaysync_protocol::*;
use serde::de::DeserializeOwned;
use serde::Serialize;
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    #[error("the server could not be reached")]
    Offline,
    #[error("please sign in again")]
    Unauthorized,
    #[error("{message}")]
    Api {
        status: u16,
        code: ErrorCode,
        message: String,
        retry_after: Option<u64>,
    },
    #[error("the server is busy; retrying in {0} seconds")]
    RetryAfter(u64),
    #[error("the request was too large for the server or proxy (HTTP 413)")]
    TooLarge,
    #[error("insecure server URL: use https://")]
    Insecure,
    #[error("unexpected response: {0}")]
    Protocol(String),
}

impl ClientError {
    pub fn is_transient(&self) -> bool {
        matches!(self, ClientError::Offline | ClientError::RetryAfter(_))
    }
    pub fn api_code(&self) -> Option<ErrorCode> {
        match self {
            ClientError::Api { code, .. } => Some(*code),
            _ => None,
        }
    }
}

pub fn validate_server_url(url: &str) -> Result<String, ClientError> {
    let u = url.trim().trim_end_matches('/');
    let local = u.starts_with("http://localhost")
        || u.starts_with("http://127.0.0.1")
        || u.starts_with("http://[::1]");
    if !(u.starts_with("https://") || local) {
        return Err(ClientError::Insecure);
    }
    if u.contains(['?', '#', ' ']) || u.len() > 256 {
        return Err(ClientError::Protocol("invalid server URL".into()));
    }
    Ok(u.to_string())
}

/// Exponential backoff with full jitter, capped.
pub fn backoff(attempt: u32, base: Duration, cap: Duration) -> Duration {
    use rand::Rng;
    let exp = base.saturating_mul(1u32 << attempt.min(16));
    let ceiling = exp.min(cap);
    Duration::from_millis(rand::thread_rng().gen_range(0..=ceiling.as_millis().max(1) as u64))
}

pub struct ApiClient {
    pub base: String,
    http: reqwest::Client,
    session: Mutex<Option<Session>>,
    store: Arc<dyn CredentialStore>,
}

impl ApiClient {
    pub fn new(base: &str, store: Arc<dyn CredentialStore>) -> Result<Self, ClientError> {
        let base = validate_server_url(base)?;
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(120))
            .user_agent(concat!("djaySync/", env!("CARGO_PKG_VERSION")))
            .https_only(!base.starts_with("http://"))
            .build()
            .map_err(|e| ClientError::Protocol(e.to_string()))?;
        Ok(Self {
            base,
            http,
            session: Mutex::new(None),
            store,
        })
    }

    fn cred_key(&self) -> String {
        format!("session:{}", self.base)
    }

    /// Load a persisted session from the credential store.
    pub fn restore(&self) -> bool {
        match self.store.get(&self.cred_key()) {
            Ok(s) => match serde_json::from_str::<Session>(&s) {
                Ok(sess) => {
                    *self.session.lock().unwrap() = Some(sess);
                    true
                }
                Err(_) => false,
            },
            Err(_) => false,
        }
    }

    fn save(&self, s: Session) {
        if let Ok(j) = serde_json::to_string(&s) {
            if let Err(e) = self.store.set(&self.cred_key(), &j) {
                tracing::warn!(error = %e, "could not persist session securely; it will last until restart");
            }
        }
        *self.session.lock().unwrap() = Some(s);
    }

    pub fn session(&self) -> Option<Session> {
        self.session.lock().unwrap().clone()
    }

    pub fn account(&self) -> Option<AccountId> {
        self.session().map(|s| s.account_id)
    }

    pub fn forget(&self) {
        *self.session.lock().unwrap() = None;
        let _ = self.store.delete(&self.cred_key());
    }

    async fn raw(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<&(impl Serialize + ?Sized)>,
        auth: bool,
    ) -> Result<reqwest::Response, ClientError> {
        let mut r = self
            .http
            .request(method, format!("{}{}", self.base, path))
            .header(PROTOCOL_HEADER, PROTOCOL_VERSION.to_string());
        if auth {
            let tok = self
                .session
                .lock()
                .unwrap()
                .as_ref()
                .map(|s| s.access_token.clone())
                .ok_or(ClientError::Unauthorized)?;
            r = r.bearer_auth(tok);
        }
        if let Some(b) = body {
            r = r.json(b);
        }
        r.send().await.map_err(|_| ClientError::Offline)
    }

    async fn decode<T: DeserializeOwned>(resp: reqwest::Response) -> Result<T, ClientError> {
        let status = resp.status();
        if status.is_success() {
            return resp
                .json::<T>()
                .await
                .map_err(|e| ClientError::Protocol(e.to_string()));
        }
        let retry_after = resp
            .headers()
            .get("retry-after")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse().ok());
        match status.as_u16() {
            401 => return Err(ClientError::Unauthorized),
            413 => return Err(ClientError::TooLarge),
            429 | 502 | 503 | 504 => {
                return Err(ClientError::RetryAfter(retry_after.unwrap_or(5).min(600)))
            }
            _ => {}
        }
        let body: Option<ErrorBody> = resp.json().await.ok();
        match body {
            Some(b) => Err(ClientError::Api {
                status: status.as_u16(),
                code: b.code,
                message: b.message,
                retry_after: b.retry_after_secs,
            }),
            None if status.is_server_error() => {
                Err(ClientError::RetryAfter(retry_after.unwrap_or(10)))
            }
            None => Err(ClientError::Protocol(format!("HTTP {status}"))),
        }
    }

    /// Authenticated JSON request with one transparent refresh.
    pub async fn call<T: DeserializeOwned>(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<&(impl Serialize + ?Sized)>,
    ) -> Result<T, ClientError> {
        let resp = self.raw(method.clone(), path, body, true).await?;
        if resp.status().as_u16() == 401 && self.refresh().await.is_ok() {
            return Self::decode(self.raw(method, path, body, true).await?).await;
        }
        Self::decode(resp).await
    }

    async fn call_unit(&self, method: reqwest::Method, path: &str) -> Result<(), ClientError> {
        let mut resp = self.raw(method.clone(), path, None::<&()>, true).await?;
        if resp.status().as_u16() == 401 && self.refresh().await.is_ok() {
            resp = self.raw(method, path, None::<&()>, true).await?;
        }
        if resp.status().is_success() {
            Ok(())
        } else {
            Self::decode::<serde_json::Value>(resp).await.map(|_| ())
        }
    }

    pub async fn refresh(&self) -> Result<(), ClientError> {
        let rt = self
            .session
            .lock()
            .unwrap()
            .as_ref()
            .map(|s| s.refresh_token.clone())
            .ok_or(ClientError::Unauthorized)?;
        let resp = self
            .raw(
                reqwest::Method::POST,
                "/v1/auth/refresh",
                Some(&RefreshRequest { refresh_token: rt }),
                false,
            )
            .await?;
        match Self::decode::<Session>(resp).await {
            Ok(s) => {
                self.save(s);
                Ok(())
            }
            Err(ClientError::Unauthorized) => {
                self.forget();
                Err(ClientError::Unauthorized)
            }
            Err(e) => Err(e),
        }
    }

    // ------------------------------------------------------------ endpoints

    pub async fn info(&self) -> Result<ServerInfo, ClientError> {
        Self::decode(
            self.raw(reqwest::Method::GET, "/v1/info", None::<&()>, false)
                .await?,
        )
        .await
    }

    pub async fn login(
        &self,
        username: &str,
        password: &str,
        device: &str,
    ) -> Result<Session, ClientError> {
        let req = LoginRequest {
            username: username.into(),
            password: password.into(),
            device_name: device.into(),
        };
        let s: Session = Self::decode(
            self.raw(reqwest::Method::POST, "/v1/auth/login", Some(&req), false)
                .await?,
        )
        .await?;
        self.save(s.clone());
        Ok(s)
    }

    pub async fn bootstrap(
        &self,
        token: &str,
        username: &str,
        password: &str,
        device: &str,
    ) -> Result<Session, ClientError> {
        let req = BootstrapRequest {
            bootstrap_token: token.into(),
            username: username.into(),
            password: password.into(),
            device_name: device.into(),
        };
        let s: Session = Self::decode(
            self.raw(
                reqwest::Method::POST,
                "/v1/auth/bootstrap",
                Some(&req),
                false,
            )
            .await?,
        )
        .await?;
        self.save(s.clone());
        Ok(s)
    }

    pub async fn register(
        &self,
        code: &str,
        username: &str,
        password: &str,
        device: &str,
    ) -> Result<Session, ClientError> {
        let req = RegisterRequest {
            invite_code: code.into(),
            username: username.into(),
            password: password.into(),
            device_name: device.into(),
        };
        let s: Session = Self::decode(
            self.raw(
                reqwest::Method::POST,
                "/v1/auth/register",
                Some(&req),
                false,
            )
            .await?,
        )
        .await?;
        self.save(s.clone());
        Ok(s)
    }

    pub async fn logout(&self) -> Result<(), ClientError> {
        let r = self
            .call_unit(reqwest::Method::POST, "/v1/auth/logout")
            .await;
        self.forget();
        r
    }

    pub async fn playlists(&self) -> Result<Vec<PlaylistSummary>, ClientError> {
        self.call(reqwest::Method::GET, "/v1/playlists", None::<&()>)
            .await
    }

    pub async fn create_playlist(
        &self,
        req: &CreatePlaylistRequest,
    ) -> Result<PlaylistSummary, ClientError> {
        self.call(reqwest::Method::POST, "/v1/playlists", Some(req))
            .await
    }

    pub async fn snapshot(&self, p: PlaylistId) -> Result<Snapshot, ClientError> {
        self.call(
            reqwest::Method::GET,
            &format!("/v1/playlists/{p}/snapshot"),
            None::<&()>,
        )
        .await
    }

    pub async fn events(
        &self,
        p: PlaylistId,
        after: Revision,
        limit: usize,
    ) -> Result<EventsPage, ClientError> {
        self.call(
            reqwest::Method::GET,
            &format!("/v1/playlists/{p}/events?after={after}&limit={limit}"),
            None::<&()>,
        )
        .await
    }

    pub async fn submit(
        &self,
        p: PlaylistId,
        base: Revision,
        ops: Vec<Operation>,
    ) -> Result<SubmitOpsResponse, ClientError> {
        self.call(
            reqwest::Method::POST,
            &format!("/v1/playlists/{p}/ops"),
            Some(&SubmitOpsRequest {
                base_revision: base,
                ops,
            }),
        )
        .await
    }

    pub async fn create_invite(
        &self,
        p: PlaylistId,
        req: &CreateInviteRequest,
    ) -> Result<InviteCreated, ClientError> {
        self.call(
            reqwest::Method::POST,
            &format!("/v1/playlists/{p}/invites"),
            Some(req),
        )
        .await
    }

    pub async fn preview_invite(&self, code: &str) -> Result<InvitePreview, ClientError> {
        Self::decode(
            self.raw(
                reqwest::Method::POST,
                "/v1/invites/preview",
                Some(&InviteCodeRequest { code: code.into() }),
                false,
            )
            .await?,
        )
        .await
    }

    pub async fn accept_invite(&self, code: &str) -> Result<PlaylistSummary, ClientError> {
        self.call(
            reqwest::Method::POST,
            "/v1/invites/accept",
            Some(&InviteCodeRequest { code: code.into() }),
        )
        .await
    }

    pub async fn members(&self, p: PlaylistId) -> Result<Vec<MemberInfo>, ClientError> {
        self.call(
            reqwest::Method::GET,
            &format!("/v1/playlists/{p}/members"),
            None::<&()>,
        )
        .await
    }

    pub async fn remove_member(&self, p: PlaylistId, a: AccountId) -> Result<(), ClientError> {
        self.call_unit(
            reqwest::Method::DELETE,
            &format!("/v1/playlists/{p}/members/{a}"),
        )
        .await
    }

    pub async fn delete_playlist(&self, p: PlaylistId) -> Result<(), ClientError> {
        self.call_unit(reqwest::Method::DELETE, &format!("/v1/playlists/{p}"))
            .await
    }

    pub async fn create_upload(
        &self,
        p: PlaylistId,
        req: &CreateUploadRequest,
    ) -> Result<UploadStatus, ClientError> {
        self.call(
            reqwest::Method::POST,
            &format!("/v1/playlists/{p}/assets/uploads"),
            Some(req),
        )
        .await
    }

    pub async fn complete_upload(
        &self,
        p: PlaylistId,
        u: UploadId,
    ) -> Result<UploadComplete, ClientError> {
        self.call(
            reqwest::Method::POST,
            &format!("/v1/playlists/{p}/assets/uploads/{u}/complete"),
            None::<&()>,
        )
        .await
    }

    /// Upload one chunk (bounded buffer supplied by the caller).
    pub async fn put_chunk(
        &self,
        p: PlaylistId,
        u: UploadId,
        index: u64,
        data: Vec<u8>,
    ) -> Result<(), ClientError> {
        use sha2::Digest;
        let sum = hex::encode(sha2::Sha256::digest(&data));
        let path = format!("/v1/playlists/{p}/assets/uploads/{u}/chunks/{index}");
        for attempt in 0..2 {
            let tok = self
                .session
                .lock()
                .unwrap()
                .as_ref()
                .map(|s| s.access_token.clone())
                .ok_or(ClientError::Unauthorized)?;
            let resp = self
                .http
                .put(format!("{}{}", self.base, path))
                .header(PROTOCOL_HEADER, PROTOCOL_VERSION.to_string())
                .header(CHUNK_SHA256_HEADER, &sum)
                .bearer_auth(tok)
                .body(data.clone())
                .send()
                .await
                .map_err(|_| ClientError::Offline)?;
            if resp.status().as_u16() == 401 && attempt == 0 && self.refresh().await.is_ok() {
                continue;
            }
            if resp.status().is_success() {
                return Ok(());
            }
            return Self::decode::<serde_json::Value>(resp).await.map(|_| ());
        }
        Err(ClientError::Unauthorized)
    }

    /// Start a (possibly ranged) asset download.
    pub async fn get_asset(
        &self,
        p: PlaylistId,
        a: AssetId,
        from: u64,
    ) -> Result<reqwest::Response, ClientError> {
        let path = format!("/v1/playlists/{p}/assets/{a}");
        for attempt in 0..2 {
            let tok = self
                .session
                .lock()
                .unwrap()
                .as_ref()
                .map(|s| s.access_token.clone())
                .ok_or(ClientError::Unauthorized)?;
            let mut req = self
                .http
                .get(format!("{}{}", self.base, path))
                .header(PROTOCOL_HEADER, PROTOCOL_VERSION.to_string())
                .bearer_auth(tok);
            if from > 0 {
                req = req.header("range", format!("bytes={from}-"));
            }
            let resp = req.send().await.map_err(|_| ClientError::Offline)?;
            if resp.status().as_u16() == 401 && attempt == 0 && self.refresh().await.is_ok() {
                continue;
            }
            if resp.status().is_success() {
                return Ok(resp);
            }
            return Err(Self::decode::<serde_json::Value>(resp)
                .await
                .err()
                .unwrap_or(ClientError::Protocol("download failed".into())));
        }
        Err(ClientError::Unauthorized)
    }

    /// WebSocket URL for notifications.
    pub fn ws_url(&self) -> String {
        format!("{}/v1/events/ws", self.base.replacen("http", "ws", 1))
    }

    pub fn access_token(&self) -> Option<String> {
        self.session().map(|s| s.access_token)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn urls_and_backoff() {
        assert!(validate_server_url("http://example.com").is_err());
        assert!(validate_server_url("https://djaysync.example.com/").is_ok());
        assert!(validate_server_url("http://localhost:8080").is_ok());
        for a in 0..20 {
            assert!(
                backoff(a, Duration::from_millis(500), Duration::from_secs(60))
                    <= Duration::from_secs(60)
            );
        }
    }
}
