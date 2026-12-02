//! The embedded admin web UI (static files compiled into the binary).
//! Served only when `DJAYSYNC_ADMIN_UI` allows it, with a strict CSP.

use crate::admin::admin_allowed;
use crate::AppState;
use axum::extract::{Path, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use std::sync::Arc;

const INDEX: &str = include_str!("../web/index.html");
const FILES: &[(&str, &str, &str)] = &[
    (
        "app.js",
        "text/javascript; charset=utf-8",
        include_str!("../web/app.js"),
    ),
    (
        "app.css",
        "text/css; charset=utf-8",
        include_str!("../web/app.css"),
    ),
    ("icon.svg", "image/svg+xml", include_str!("../web/icon.svg")),
];

const CSP: &str =
    "default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self'; connect-src 'self'; \
                   form-action 'none'; base-uri 'none'; frame-ancestors 'none'";

fn page(ct: &str, body: &'static str) -> Response {
    let mut r = (StatusCode::OK, body).into_response();
    let h = r.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_str(ct).unwrap_or(HeaderValue::from_static("text/plain")),
    );
    h.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(CSP),
    );
    h.insert("x-frame-options", HeaderValue::from_static("DENY"));
    h.insert(
        "cross-origin-opener-policy",
        HeaderValue::from_static("same-origin"),
    );
    r
}

pub async fn root(State(s): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if !admin_allowed(&s, &headers) {
        return StatusCode::NOT_FOUND.into_response();
    }
    Redirect::to("/admin/").into_response()
}

pub async fn index(State(s): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if !admin_allowed(&s, &headers) {
        return StatusCode::NOT_FOUND.into_response();
    }
    page("text/html; charset=utf-8", INDEX)
}

pub async fn asset(
    State(s): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(file): Path<String>,
) -> Response {
    if !admin_allowed(&s, &headers) {
        return StatusCode::NOT_FOUND.into_response();
    }
    match FILES.iter().find(|(n, _, _)| *n == file) {
        Some((_, ct, body)) => page(ct, body),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}
