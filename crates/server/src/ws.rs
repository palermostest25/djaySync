//! `/v1/events/ws`: lightweight revision notifications. Never the only
//! delivery path: clients always catch up over HTTPS with their cursor.

use crate::auth::{lookup_access, Auth};
use crate::{AppState, Notice};
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::State;
use axum::http::HeaderMap;
use axum::response::Response;
use djaysync_core::PlaylistId;
use djaysync_protocol::{WsClientMessage, WsServerMessage, PROTOCOL_VERSION};
use futures::{SinkExt, StreamExt};
use std::collections::HashSet;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::broadcast::error::RecvError;

pub const HEARTBEAT: Duration = Duration::from_secs(25);
const PONG_TIMEOUT: Duration = Duration::from_secs(75);

pub async fn handler(
    State(s): State<Arc<AppState>>,
    auth: Auth,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Response {
    let token = headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .unwrap_or_default()
        .to_string();
    ws.max_message_size(64 * 1024)
        .on_upgrade(move |sock| run(s, auth, token, sock))
}

async fn member_playlists(s: &AppState, account: &str) -> Option<HashSet<PlaylistId>> {
    let acc = account.to_string();
    s.db.call(move |c| {
        let mut st = c.prepare("SELECT m.playlist_id FROM members m JOIN playlists p ON p.id = m.playlist_id WHERE m.account_id = ?1 AND p.deleted = 0")?;
        let v: Vec<String> = st.query_map([acc], |r| r.get(0))?.collect::<Result<_, _>>()?;
        Ok(v.into_iter().filter_map(|x| x.parse().ok()).collect())
    })
    .await
    .ok()
}

async fn current_revisions(s: &AppState, ids: &HashSet<PlaylistId>) -> Vec<(PlaylistId, u64)> {
    let ids: Vec<String> = ids.iter().map(|i| i.to_string()).collect();
    s.db.call(move |c| {
        let mut out = Vec::new();
        for id in ids {
            let r: i64 =
                c.query_row("SELECT revision FROM playlists WHERE id = ?1", [&id], |r| {
                    r.get(0)
                })?;
            if let Ok(p) = id.parse() {
                out.push((p, r as u64));
            }
        }
        Ok(out)
    })
    .await
    .unwrap_or_default()
}

async fn run(s: Arc<AppState>, auth: Auth, token: String, sock: WebSocket) {
    let (mut tx, mut rx) = sock.split();
    let mut notices = s.notices.subscribe();
    let account = auth.account();
    let Some(mut members) = member_playlists(&s, &account).await else {
        return;
    };
    let send =
        |m: &WsServerMessage| Message::Text(serde_json::to_string(m).unwrap_or_default().into());
    if tx
        .send(send(&WsServerMessage::Hello {
            protocol_version: PROTOCOL_VERSION,
            heartbeat_secs: HEARTBEAT.as_secs(),
        }))
        .await
        .is_err()
    {
        return;
    }
    let mut ticker = tokio::time::interval(HEARTBEAT);
    ticker.tick().await;
    let mut last_pong = Instant::now();
    let mut nonce = 0u64;
    loop {
        tokio::select! {
            n = notices.recv() => {
                let msgs: Vec<WsServerMessage> = match n {
                    Ok(Notice::Revision(p, r)) if members.contains(&p) => vec![WsServerMessage::Revision { playlist_id: p, revision: r }],
                    Ok(Notice::Revision(..)) => vec![],
                    Ok(Notice::Membership(p)) => {
                        let was = members.contains(&p);
                        if let Some(m) = member_playlists(&s, &account).await { members = m; }
                        if was || members.contains(&p) { vec![WsServerMessage::MembershipChanged { playlist_id: p }] } else { vec![] }
                    }
                    Err(RecvError::Lagged(_)) => current_revisions(&s, &members).await.into_iter()
                        .map(|(p, r)| WsServerMessage::Revision { playlist_id: p, revision: r }).collect(),
                    Err(RecvError::Closed) => break,
                };
                for m in msgs {
                    if tx.send(send(&m)).await.is_err() { return; }
                }
            }
            _ = ticker.tick() => {
                if last_pong.elapsed() > PONG_TIMEOUT { break; }
                // Re-validate the session on every heartbeat (revocation, expiry).
                let t = token.clone();
                let still = s.db.call(move |c| Ok(lookup_access(c, &t)?.is_some())).await.unwrap_or(false);
                if !still { let _ = tx.send(Message::Close(None)).await; break; }
                nonce += 1;
                if tx.send(send(&WsServerMessage::Ping { nonce })).await.is_err() { break; }
            }
            m = rx.next() => {
                match m {
                    Some(Ok(Message::Text(t))) => {
                        if let Ok(WsClientMessage::Pong { .. }) = serde_json::from_str(&t) { last_pong = Instant::now(); }
                    }
                    Some(Ok(Message::Pong(_))) | Some(Ok(Message::Ping(_))) => { last_pong = Instant::now(); }
                    Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                    _ => {}
                }
            }
        }
    }
}
