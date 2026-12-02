//! djaySync server: authoritative per-playlist sequencer, invitations,
//! notifications and authorised store-and-forward media.

pub mod admin;
pub mod api;
pub mod auth;
pub mod config;
pub mod error;
pub mod gc;
pub mod media;
pub mod ratelimit;
pub mod sequencer;
pub mod settings;
pub mod store;
pub mod web;
pub mod ws;

use axum::extract::DefaultBodyLimit;
use axum::http::{header, HeaderValue, Request, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, patch, post, put};
use axum::Router;
use djaysync_core::{PlaylistId, Revision};
use std::sync::Arc;
use tokio::sync::broadcast;

pub use config::Config;

/// Change notifications fanned out to WebSocket subscribers.
#[derive(Debug, Clone, PartialEq)]
pub enum Notice {
    Revision(PlaylistId, Revision),
    Membership(PlaylistId),
}

pub struct AppState {
    /// Effective configuration (file/env defaults + persisted runtime
    /// overrides). Swapped atomically when an admin saves settings.
    cfg: std::sync::RwLock<Arc<Config>>,
    /// File/env configuration before runtime overrides ("defaults").
    pub base_cfg: Config,
    pub db: store::Db,
    pub notices: broadcast::Sender<Notice>,
    pub limiter: ratelimit::Limiter,
    /// Serialises blob publication against blob garbage collection.
    pub blob_lock: tokio::sync::Mutex<()>,
    pub started_at: std::time::Instant,
}

impl AppState {
    pub fn new(cfg: Config, db: store::Db) -> Arc<Self> {
        let (tx, _) = broadcast::channel(1024);
        let base_cfg = cfg.clone();
        let cfg = settings::effective(&cfg, &db).unwrap_or(cfg);
        Arc::new(Self {
            base_cfg,
            cfg: std::sync::RwLock::new(Arc::new(cfg)),
            db,
            notices: tx,
            limiter: ratelimit::Limiter::default(),
            blob_lock: tokio::sync::Mutex::new(()),
            started_at: std::time::Instant::now(),
        })
    }
    pub fn cfg(&self) -> Arc<Config> {
        self.cfg.read().expect("cfg lock").clone()
    }

    pub fn set_cfg(&self, c: Config) {
        *self.cfg.write().expect("cfg lock") = Arc::new(c);
    }

    pub fn notify(&self, n: Notice) {
        let _ = self.notices.send(n);
    }
}

/// Reject requests from clients speaking another protocol major version and
/// mark every API response as private and uncacheable (Cloudflare bypass).
async fn api_headers(req: Request<axum::body::Body>, next: Next) -> Response {
    if let Some(v) = req.headers().get(djaysync_protocol::PROTOCOL_HEADER) {
        let ok = v.to_str().ok().and_then(|s| s.parse::<u32>().ok())
            == Some(djaysync_protocol::PROTOCOL_VERSION);
        if !ok {
            return error::ApiError::new(
                StatusCode::BAD_REQUEST,
                djaysync_protocol::ErrorCode::UnsupportedProtocol,
                format!(
                    "this server speaks protocol {}; please update djaySync",
                    djaysync_protocol::PROTOCOL_VERSION
                ),
            )
            .into_response();
        }
    }
    let mut res = next.run(req).await;
    let h = res.headers_mut();
    h.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    h.insert(
        "x-content-type-options",
        HeaderValue::from_static("nosniff"),
    );
    h.insert("referrer-policy", HeaderValue::from_static("no-referrer"));
    res
}

pub fn router(state: Arc<AppState>) -> Router {
    // Upper bound for any chunk size an admin can configure at runtime.
    let chunk_limit = 64 * 1024 * 1024 + 64 * 1024;
    let media = Router::new()
        .route(
            "/v1/playlists/{playlist_id}/assets/uploads/{upload_id}/chunks/{index}",
            put(media::put_chunk).layer(DefaultBodyLimit::max(chunk_limit)),
        )
        .route(
            "/v1/playlists/{playlist_id}/assets/uploads",
            post(media::create_upload),
        )
        .route(
            "/v1/playlists/{playlist_id}/assets/uploads/{upload_id}",
            get(media::upload_status).delete(media::cancel_upload),
        )
        .route(
            "/v1/playlists/{playlist_id}/assets/uploads/{upload_id}/complete",
            post(media::complete_upload),
        )
        .route(
            "/v1/playlists/{playlist_id}/assets/{asset_id}",
            get(media::get_asset),
        );

    let api = Router::new()
        .route("/v1/info", get(api::info))
        .route("/v1/auth/bootstrap", post(api::bootstrap))
        .route("/v1/auth/login", post(api::login))
        .route("/v1/auth/refresh", post(api::refresh))
        .route("/v1/auth/logout", post(api::logout))
        .route("/v1/auth/register", post(api::register))
        .route("/v1/devices", get(api::list_devices))
        .route("/v1/devices/{device_id}", delete(api::revoke_device))
        .route(
            "/v1/playlists",
            get(api::list_playlists).post(api::create_playlist),
        )
        .route(
            "/v1/playlists/{playlist_id}",
            delete(api::delete_playlist).patch(api::update_playlist),
        )
        .route("/v1/playlists/{playlist_id}/snapshot", get(api::snapshot))
        .route("/v1/playlists/{playlist_id}/events", get(api::events))
        .route("/v1/playlists/{playlist_id}/ops", post(api::submit_ops))
        .route(
            "/v1/playlists/{playlist_id}/invites",
            post(api::create_invite).get(api::list_invites),
        )
        .route(
            "/v1/playlists/{playlist_id}/invites/{invite_id}",
            delete(api::revoke_invite),
        )
        .route("/v1/invites/preview", post(api::preview_invite))
        .route("/v1/invites/accept", post(api::accept_invite))
        .route(
            "/v1/playlists/{playlist_id}/members",
            get(api::list_members),
        )
        .route(
            "/v1/playlists/{playlist_id}/members/{account_id}",
            patch(api::update_member).delete(api::remove_member),
        )
        .route("/v1/events/ws", get(ws::handler))
        .layer(DefaultBodyLimit::max(1024 * 1024));

    let admin = Router::new()
        .route("/v1/admin/setup-state", get(admin::setup_state))
        .route("/v1/admin/overview", get(admin::overview))
        .route(
            "/v1/admin/settings",
            get(admin::get_settings)
                .put(admin::put_settings)
                .delete(admin::reset_settings),
        )
        .route(
            "/v1/admin/users",
            get(admin::list_users).post(admin::create_user),
        )
        .route("/v1/admin/users/{account_id}", patch(admin::update_user))
        .route(
            "/v1/admin/users/{account_id}/revoke-sessions",
            post(admin::revoke_user_sessions),
        )
        .route("/v1/admin/playlists", get(admin::list_playlists))
        .route("/v1/admin/uploads", get(admin::list_uploads))
        .route(
            "/v1/admin/backups",
            get(admin::list_backups).post(admin::create_backup),
        )
        .route("/v1/admin/maintenance/gc", post(admin::run_gc))
        .route("/", get(web::root))
        .route("/admin", get(web::root))
        .route("/admin/", get(web::index))
        .route("/admin/{file}", get(web::asset))
        .layer(DefaultBodyLimit::max(64 * 1024));

    Router::new()
        .route("/healthz", get(api::healthz))
        .merge(admin)
        .route("/readyz", get(api::readyz))
        .merge(api)
        .merge(media)
        .layer(middleware::from_fn(api_headers))
        .with_state(state)
}

/// Bind and serve until shutdown.
pub async fn serve(state: Arc<AppState>, listener: tokio::net::TcpListener) -> anyhow::Result<()> {
    let gc_state = state.clone();
    tokio::spawn(async move { gc::run(gc_state).await });
    let app = router(state).into_make_service_with_connect_info::<std::net::SocketAddr>();
    axum::serve(listener, app)
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await?;
    Ok(())
}
