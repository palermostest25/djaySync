//! Local control panel: a small web page served on 127.0.0.1 for platforms
//! without a native UI (Windows tray). Every call needs a random per-run
//! token; the Host and Origin headers must be this loopback address
//! (prevents DNS-rebinding and cross-site requests).

use crate::agent::Agent;
use axum::extract::State;
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{json, Value};
use std::sync::Arc;

const INDEX: &str = include_str!("../web/index.html");
const APP_JS: &str = include_str!("../web/app.js");
const APP_CSS: &str = include_str!("../web/app.css");
const ICON: &str = include_str!("../web/icon.svg");
const CSP: &str = "default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self'; connect-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'";

#[derive(Clone)]
struct PanelState {
    agent: Arc<Agent>,
    token: String,
    origin: String,
}

#[derive(Clone, Debug)]
pub struct Panel {
    pub port: u16,
    pub token: String,
}

impl Panel {
    /// URL that opens the panel (token in the fragment, never sent over HTTP).
    pub fn url(&self, page: &str) -> String {
        format!(
            "http://127.0.0.1:{}/#token={}&page={}",
            self.port, self.token, page
        )
    }
}

fn random_token() -> String {
    use rand::RngCore;
    let mut b = [0u8; 24];
    rand::thread_rng().fill_bytes(&mut b);
    hex::encode(b)
}

/// Start the panel on a random loopback port and record it in
/// `support/panel.json` (owner-only) for a second instance to find.
pub async fn start(agent: Arc<Agent>) -> anyhow::Result<Panel> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    let token = random_token();
    let state = PanelState {
        agent: agent.clone(),
        token: token.clone(),
        origin: format!("http://127.0.0.1:{port}"),
    };
    let app = Router::new()
        .route("/", get(index))
        .route(
            "/app.js",
            get(|| async { asset("text/javascript; charset=utf-8", APP_JS) }),
        )
        .route(
            "/app.css",
            get(|| async { asset("text/css; charset=utf-8", APP_CSS) }),
        )
        .route("/icon.svg", get(|| async { asset("image/svg+xml", ICON) }))
        .route("/rpc", post(rpc))
        .layer(axum::extract::DefaultBodyLimit::max(256 * 1024))
        .with_state(state);
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let panel = Panel { port, token };
    let file = agent.paths.support.join("panel.json");
    let _ = std::fs::write(
        &file,
        json!({"port": port, "token": panel.token, "pid": std::process::id()}).to_string(),
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600));
    }
    Ok(panel)
}

fn asset(ct: &'static str, body: &'static str) -> Response {
    let mut r = (StatusCode::OK, body).into_response();
    let h = r.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static(ct));
    h.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(CSP),
    );
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    r
}

fn host_ok(s: &PanelState, headers: &HeaderMap) -> bool {
    let host = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let port = s.origin.rsplit(':').next().unwrap_or("");
    let host_ok = host == format!("127.0.0.1:{port}") || host == format!("localhost:{port}");
    let origin_ok = match headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) {
        None => true,
        Some(o) => o == s.origin || o == format!("http://localhost:{port}"),
    };
    host_ok && origin_ok
}

async fn index(State(s): State<PanelState>, headers: HeaderMap) -> Response {
    if !host_ok(&s, &headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    asset("text/html; charset=utf-8", INDEX)
}

async fn rpc(State(s): State<PanelState>, headers: HeaderMap, Json(req): Json<Value>) -> Response {
    if !host_ok(&s, &headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let auth = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "));
    let ok = auth
        .map(|t| constant_eq(t.as_bytes(), s.token.as_bytes()))
        .unwrap_or(false);
    if !ok {
        return (StatusCode::UNAUTHORIZED, Json(json!({"error": {"message": "This page has expired. Reopen djaySync from the tray."}}))).into_response();
    }
    let method = req
        .get("method")
        .and_then(|m| m.as_str())
        .unwrap_or("")
        .to_string();
    let params = req.get("params").cloned().unwrap_or(Value::Null);
    let res = match method.as_str() {
        "platform" => Ok(
            json!({"os": std::env::consts::OS, "autostart": crate::platform_ui::autostart_enabled(), "can_autostart": crate::platform_ui::autostart_supported()}),
        ),
        "set_autostart" => crate::platform_ui::set_autostart(
            params.get("on").and_then(|v| v.as_bool()).unwrap_or(false),
        )
        .map(|_| Value::Null),
        "open_folder" => {
            let p = params.get("path").and_then(|v| v.as_str()).unwrap_or("");
            crate::platform_ui::reveal(std::path::Path::new(p));
            Ok(Value::Null)
        }
        _ => s.agent.handle(&method, params).await,
    };
    let body = match res {
        Ok(v) => json!({"result": v}),
        Err(e) => json!({"error": {"message": e}}),
    };
    let mut r = Json(body).into_response();
    r.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    r
}

fn constant_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// If another instance is running, hand it the request (open its panel,
/// optionally on a join link) and return true.
pub fn forward_to_running(support: &std::path::Path, page: &str) -> bool {
    let Ok(text) = std::fs::read_to_string(support.join("panel.json")) else {
        return false;
    };
    let Ok(v) = serde_json::from_str::<Value>(&text) else {
        return false;
    };
    let (Some(port), Some(token)) = (
        v.get("port").and_then(|p| p.as_u64()),
        v.get("token").and_then(|t| t.as_str()),
    ) else {
        return false;
    };
    if std::net::TcpStream::connect_timeout(
        &([127, 0, 0, 1], port as u16).into(),
        std::time::Duration::from_millis(500),
    )
    .is_err()
    {
        return false;
    }
    crate::platform_ui::open_url(
        &Panel {
            port: port as u16,
            token: token.into(),
        }
        .url(page),
    );
    true
}
