//! `djaysync-agent` — per-user background agent. Started by the macOS app
//! as a login item (SMAppService) or on demand. Serves JSON-lines IPC on a
//! Unix socket restricted to the current user.

mod agent;
mod desktop_notify;
mod native;
mod settings;

use agent::Agent;
use clap::Parser;
use djaysync_platform::AppPaths;
use futures::{SinkExt, StreamExt};
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

#[derive(Parser)]
#[command(name = "djaysync-agent", version, about = "djaySync background agent")]
struct Cli {
    /// Run one sync cycle, print the status as JSON and exit.
    #[arg(long)]
    once: bool,
}

/// Build version (release builds set DJAYSYNC_VERSION from the git tag).
pub const VERSION: &str = match option_env!("DJAYSYNC_VERSION") {
    Some(v) => v,
    None => env!("CARGO_PKG_VERSION"),
};

const MAX_REQUEST: usize = 256 * 1024;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    let paths = AppPaths::standard().ok_or_else(|| anyhow::anyhow!("home folder unknown"))?;
    paths.ensure()?;
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_env("DJAYSYNC_LOG")
                .unwrap_or_else(|_| "info".into()),
        )
        .with_target(false)
        .init();
    let store: Arc<dyn djaysync_platform::CredentialStore> =
        Arc::from(djaysync_platform::credentials::system_store());
    let agent = Agent::new(paths.clone(), store)?;
    if agent.settings.read().unwrap().server_url.is_some() {
        if let Err(e) = agent.connect_engine().await {
            tracing::warn!(error = %e, "could not open sync engine");
        }
    }
    if cli.once {
        agent.run_cycle().await;
        println!(
            "{}",
            serde_json::to_string_pretty(&*agent.status.read().unwrap())?
        );
        return Ok(());
    }

    #[cfg(unix)]
    tokio::spawn(serve_ipc(agent.clone(), paths.socket()));
    tokio::spawn(watch_library(agent.clone()));
    tokio::spawn(notifications(agent.clone()));
    tokio::spawn(watch_djay(agent.clone()));

    // Main loop: periodic cycles plus triggers (IPC, file events, WSS), debounced.
    agent.run_cycle().await;
    loop {
        let interval =
            Duration::from_secs(agent.settings.read().unwrap().sync_interval_secs.max(10));
        tokio::select! {
            _ = tokio::time::sleep(interval) => {}
            _ = agent.trigger.notified() => { tokio::time::sleep(Duration::from_secs(2)).await; }
            _ = agent.shutdown.notified() => break,
            _ = tokio::signal::ctrl_c() => break,
        }
        if !agent.settings.read().unwrap().paused {
            agent.run_cycle().await;
        }
    }
    #[cfg(unix)]
    let _ = std::fs::remove_file(paths.socket());
    Ok(())
}

#[cfg(unix)]
async fn serve_ipc(agent: Arc<Agent>, path: std::path::PathBuf) {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::remove_file(&path);
    let listener = match tokio::net::UnixListener::bind(&path) {
        Ok(l) => l,
        Err(e) => {
            tracing::error!(error = %e, "cannot bind IPC socket");
            return;
        }
    };
    let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    // SAFETY: getuid has no preconditions.
    let my_uid = unsafe { libc_getuid() };
    loop {
        let Ok((stream, _)) = listener.accept().await else {
            continue;
        };
        // Only the same user may talk to the agent.
        match stream.peer_cred() {
            Ok(c) if c.uid() == my_uid => {}
            _ => continue,
        }
        let agent = agent.clone();
        tokio::spawn(async move {
            let (r, mut w) = stream.into_split();
            let mut lines = BufReader::new(r).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                if line.len() > MAX_REQUEST {
                    break;
                }
                let req: Value = serde_json::from_str(&line).unwrap_or(Value::Null);
                let id = req.get("id").cloned().unwrap_or(Value::Null);
                let method = req.get("method").and_then(|m| m.as_str()).unwrap_or("");
                let params = req.get("params").cloned().unwrap_or(Value::Null);
                let resp = match agent.handle(method, params).await {
                    Ok(v) => json!({"id": id, "result": v}),
                    Err(e) => json!({"id": id, "error": {"message": e}}),
                };
                let mut out = serde_json::to_vec(&resp).unwrap_or_default();
                out.push(b'\n');
                if w.write_all(&out).await.is_err() {
                    break;
                }
            }
        });
    }
}

#[cfg(unix)]
unsafe fn libc_getuid() -> u32 {
    extern "C" {
        fn getuid() -> u32;
    }
    getuid()
}

/// File-system events on the library folder are hints only; periodic cycles
/// remain the source of truth.
async fn watch_library(agent: Arc<Agent>) {
    use notify::{RecursiveMode, Watcher};
    let (tx, mut rx) = tokio::sync::mpsc::channel::<()>(16);
    let mut current: Option<(std::path::PathBuf, notify::RecommendedWatcher)> = None;
    loop {
        let lib = agent.native.read().unwrap().library.clone();
        let dir = lib
            .as_ref()
            .and_then(|p| p.parent().map(|d| d.to_path_buf()));
        if dir.as_ref() != current.as_ref().map(|c| &c.0) {
            current = None;
            if let Some(d) = dir {
                let tx = tx.clone();
                if let Ok(mut w) =
                    notify::recommended_watcher(move |_res: notify::Result<notify::Event>| {
                        let _ = tx.try_send(());
                    })
                {
                    if w.watch(&d, RecursiveMode::NonRecursive).is_ok() {
                        current = Some((d, w));
                    }
                }
            }
        }
        tokio::select! {
            Some(()) = rx.recv() => {
                // Debounce bursts of WAL writes.
                tokio::time::sleep(Duration::from_secs(3)).await;
                while rx.try_recv().is_ok() {}
                agent.trigger.notify_one();
            }
            _ = tokio::time::sleep(Duration::from_secs(30)) => {}
        }
    }
}

/// WebSocket revision notifications with reconnect + jitter. Hints only.
async fn notifications(agent: Arc<Agent>) {
    use tokio_tungstenite::tungstenite::{client::IntoClientRequest, Message};
    let mut attempt = 0u32;
    loop {
        let target = {
            let g = agent.engine.lock().await;
            g.as_ref()
                .and_then(|e| e.client.access_token().map(|t| (e.client.ws_url(), t)))
        };
        let Some((url, token)) = target else {
            tokio::time::sleep(Duration::from_secs(10)).await;
            continue;
        };
        let Ok(mut req) = url.as_str().into_client_request() else {
            tokio::time::sleep(Duration::from_secs(60)).await;
            continue;
        };
        if let Ok(v) = format!("Bearer {token}").parse() {
            req.headers_mut().insert("authorization", v);
        }
        if let Ok(v) = djaysync_protocol::PROTOCOL_VERSION.to_string().parse() {
            req.headers_mut()
                .insert(djaysync_protocol::PROTOCOL_HEADER, v);
        }
        match tokio_tungstenite::connect_async(req).await {
            Ok((mut ws, _)) => {
                attempt = 0;
                agent.trigger.notify_one(); // catch up after (re)connect
                while let Some(Ok(msg)) = ws.next().await {
                    let Message::Text(t) = msg else { continue };
                    match serde_json::from_str::<djaysync_protocol::WsServerMessage>(&t) {
                        Ok(djaysync_protocol::WsServerMessage::Ping { nonce }) => {
                            let pong =
                                serde_json::to_string(&djaysync_protocol::WsClientMessage::Pong {
                                    nonce,
                                })
                                .unwrap_or_default();
                            if ws.send(Message::Text(pong.into())).await.is_err() {
                                break;
                            }
                        }
                        Ok(djaysync_protocol::WsServerMessage::Revision { .. })
                        | Ok(djaysync_protocol::WsServerMessage::MembershipChanged { .. }) => {
                            agent.trigger.notify_one();
                        }
                        _ => {}
                    }
                }
            }
            Err(_) => {
                // A 401 here usually means the access token expired; the next
                // sync cycle refreshes it.
                agent.trigger.notify_one();
            }
        }
        let wait = djaysync_sync_engine::client::backoff(
            attempt,
            Duration::from_secs(1),
            Duration::from_secs(120),
        );
        attempt = attempt.saturating_add(1);
        tokio::time::sleep(wait.max(Duration::from_secs(1))).await;
    }
}

/// When djay quits and changes are waiting for it, apply them promptly
/// instead of waiting for the next periodic cycle.
async fn watch_djay(agent: Arc<Agent>) {
    let mut was_running = false;
    loop {
        tokio::time::sleep(Duration::from_secs(4)).await;
        let running = tokio::task::spawn_blocking(native::djay_running)
            .await
            .unwrap_or(true);
        if was_running && !running {
            let waiting = {
                let st = agent.status.read().unwrap();
                st.report.playlists.iter().any(|p| {
                    matches!(
                        p.status,
                        djaysync_sync_engine::PlaylistStatus::WaitingForDjay
                    ) || p.native_uuid.is_none()
                })
            };
            if waiting {
                // Let djay finish writing its own changes first.
                tokio::time::sleep(Duration::from_secs(3)).await;
                agent.trigger.notify_one();
            }
        }
        was_running = running;
    }
}
