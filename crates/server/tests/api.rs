#![allow(clippy::field_reassign_with_default, clippy::needless_lifetimes)]
//! End-to-end API tests against a real server bound to localhost.

use djaysync_core::*;
use djaysync_protocol::*;
use djaysync_server::{auth, config::MediaMode, store, AppState, Config};
use reqwest::StatusCode;
use rusqlite::params;
use serde::de::DeserializeOwned;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::path::PathBuf;

struct Server {
    base: String,
    handle: tokio::task::JoinHandle<()>,
    dir: PathBuf,
}

async fn start_in(dir: PathBuf, media: bool) -> Server {
    let mut cfg = Config::default();
    cfg.listen = "127.0.0.1:0".into();
    cfg.public_url = "http://localhost:8080".into();
    cfg.db_path = dir.join("db/server.sqlite3");
    cfg.media_dir = dir.join("media");
    cfg.transit_dir = dir.join("transit");
    cfg.backup_dir = dir.join("backups");
    cfg.chunk_bytes = 256 * 1024;
    cfg.media_mode = if media {
        MediaMode::Enabled
    } else {
        MediaMode::Disabled
    };
    for d in [&cfg.media_dir, &cfg.transit_dir] {
        std::fs::create_dir_all(d).unwrap();
    }
    let db = store::Db::open(&cfg.db_path).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let state = AppState::new(cfg, db);
    let handle = tokio::spawn(async move {
        let app = djaysync_server::router(state)
            .into_make_service_with_connect_info::<std::net::SocketAddr>();
        axum::serve(listener, app).await.unwrap();
    });
    Server { base, handle, dir }
}

async fn start(media: bool) -> (Server, tempfile::TempDir) {
    let t = tempfile::tempdir().unwrap();
    (start_in(t.path().to_path_buf(), media).await, t)
}

#[derive(Clone)]
struct Client {
    base: String,
    http: reqwest::Client,
    token: String,
    session: Option<Session>,
}

impl Client {
    fn anon(base: &str) -> Self {
        Self {
            base: base.into(),
            http: reqwest::Client::new(),
            token: String::new(),
            session: None,
        }
    }
    fn with(mut self, s: Session) -> Self {
        self.token = s.access_token.clone();
        self.session = Some(s);
        self
    }
    fn me(&self) -> AccountId {
        self.session.as_ref().unwrap().account_id
    }
    async fn send(
        &self,
        m: reqwest::Method,
        path: &str,
        body: Option<serde_json::Value>,
    ) -> reqwest::Response {
        let mut r = self
            .http
            .request(m, format!("{}{}", self.base, path))
            .header(PROTOCOL_HEADER, "1");
        if !self.token.is_empty() {
            r = r.bearer_auth(&self.token);
        }
        if let Some(b) = body {
            r = r.json(&b);
        }
        r.send().await.unwrap()
    }
    async fn ok<T: DeserializeOwned>(
        &self,
        m: reqwest::Method,
        path: &str,
        body: Option<serde_json::Value>,
    ) -> T {
        let r = self.send(m, path, body).await;
        let st = r.status();
        let text = r.text().await.unwrap();
        assert!(st.is_success(), "{path}: {st} {text}");
        serde_json::from_str(&text).unwrap()
    }
    async fn status(
        &self,
        m: reqwest::Method,
        path: &str,
        body: Option<serde_json::Value>,
    ) -> StatusCode {
        self.send(m, path, body).await.status()
    }
}

use reqwest::Method as M;

async fn bootstrap_admin(base: &str, dir: &std::path::Path) -> Client {
    let db = store::Db::open(&dir.join("db/server.sqlite3")).unwrap();
    let tok = auth::random_token("dsb_");
    db.with(|c| {
        c.execute(
            "INSERT INTO bootstrap_tokens (token_hash, expires_at) VALUES (?1, ?2)",
            params![auth::token_hash(&tok), store::now() + 600],
        )?;
        Ok(())
    })
    .unwrap();
    let anon = Client::anon(base);
    let s: Session = anon
        .ok(M::POST, "/v1/auth/bootstrap", Some(json!({"bootstrap_token": tok, "username": "alice", "password": "alice-password-1", "device_name": "Alice's Mac"})))
        .await;
    assert!(s.is_admin);
    // A second bootstrap is refused even with a fresh token.
    let tok2 = auth::random_token("dsb_");
    db.with(|c| {
        c.execute(
            "INSERT INTO bootstrap_tokens (token_hash, expires_at) VALUES (?1, ?2)",
            params![auth::token_hash(&tok2), store::now() + 600],
        )?;
        Ok(())
    })
    .unwrap();
    let st = anon
        .status(M::POST, "/v1/auth/bootstrap", Some(json!({"bootstrap_token": tok2, "username": "mallory", "password": "mallory-password", "device_name": "x"})))
        .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    anon.with(s)
}

fn track(n: u32, sha: Option<(&str, u64)>) -> TrackDescriptor {
    TrackDescriptor {
        track_id: TrackId::from_uuid(uuid::Uuid::from_u128(0x7000 + n as u128)),
        title: format!("Synthetic {n}"),
        artist: "Generator".into(),
        album: None,
        duration_ms: Some(60_000),
        sha256: sha.map(|s| s.0.to_string()),
        size_bytes: sha.map(|s| s.1),
        isrc: None,
        provider: None,
        file_ext: Some("wav".into()),
        asset_id: None,
    }
}

fn add_op(entry: EntryId, t: TrackDescriptor, pos: Position) -> Operation {
    Operation {
        op_id: OperationId::new(),
        kind: OpKind::EntryAdd {
            entry_id: entry,
            track: t,
            position: pos,
        },
    }
}

async fn invite_and_register(
    owner: &Client,
    pid: PlaylistId,
    username: &str,
    role: &str,
    media: bool,
) -> Client {
    let inv: InviteCreated = owner
        .ok(
            M::POST,
            &format!("/v1/playlists/{pid}/invites"),
            Some(json!({"role": role, "can_download": media, "can_upload": media})),
        )
        .await;
    assert!(inv.deep_link.starts_with("djaysync://join#"));
    let (_, code) = parse_invite_deep_link(&inv.deep_link).unwrap();
    let anon = Client::anon(&owner.base);
    let prev: InvitePreview = anon
        .ok(M::POST, "/v1/invites/preview", Some(json!({"code": code})))
        .await;
    assert_eq!(prev.invited_by, "alice");
    let s: Session = anon
        .ok(M::POST, "/v1/auth/register", Some(json!({"invite_code": code, "username": username, "password": format!("{username}-password-1"), "device_name": "Mac"})))
        .await;
    // The code is single use.
    let st = anon
        .status(M::POST, "/v1/invites/preview", Some(json!({"code": code})))
        .await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    anon.with(s)
}

#[tokio::test]
async fn share_invite_collaborate_and_converge() {
    let (srv, _t) = start(false).await;
    let alice = bootstrap_admin(&srv.base, &srv.dir).await;
    let pid = PlaylistId::new();
    let e1 = EntryId::new();
    let e2 = EntryId::new();
    let create = json!({
        "playlist_id": pid, "name": "Friday Set",
        "initial_ops": [add_op(e1, track(1, None), Position::END), add_op(e2, track(2, None), Position::END)]
    });
    let sum: PlaylistSummary = alice
        .ok(M::POST, "/v1/playlists", Some(create.clone()))
        .await;
    assert_eq!(sum.revision, 2);
    assert_eq!(sum.role, Role::Owner);
    // Idempotent create retry.
    let again: PlaylistSummary = alice.ok(M::POST, "/v1/playlists", Some(create)).await;
    assert_eq!(again.revision, 2);

    let bob = invite_and_register(&alice, pid, "bob", "editor", false).await;
    let list: Vec<PlaylistSummary> = bob.ok(M::GET, "/v1/playlists", None).await;
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].role, Role::Editor);

    // Concurrent offline edits: both insert after e1, Bob also moves e2 first, Alice removes e2.
    let ea = EntryId::new();
    let eb = EntryId::new();
    let alice_ops = vec![
        add_op(ea, track(10, None), Position::after(e1)),
        Operation {
            op_id: OperationId::new(),
            kind: OpKind::EntryRemove { entry_id: e2 },
        },
    ];
    let bob_ops = vec![
        add_op(eb, track(11, None), Position::after(e1)),
        Operation {
            op_id: OperationId::new(),
            kind: OpKind::EntryMove {
                entry_id: e2,
                position: Position::before(e1),
            },
        },
    ];
    let r1: SubmitOpsResponse = alice
        .ok(
            M::POST,
            &format!("/v1/playlists/{pid}/ops"),
            Some(json!({"base_revision": 2, "ops": alice_ops})),
        )
        .await;
    let r2: SubmitOpsResponse = bob
        .ok(
            M::POST,
            &format!("/v1/playlists/{pid}/ops"),
            Some(json!({"base_revision": 2, "ops": bob_ops.clone()})),
        )
        .await;
    assert!(r1.results.iter().all(|r| r.status == OpStatus::Accepted));
    assert!(r2.results.iter().all(|r| r.status == OpStatus::Accepted));
    // Retry of Bob's batch is fully deduplicated.
    let r3: SubmitOpsResponse = bob
        .ok(
            M::POST,
            &format!("/v1/playlists/{pid}/ops"),
            Some(json!({"base_revision": 2, "ops": bob_ops})),
        )
        .await;
    assert!(r3.results.iter().all(|r| r.status == OpStatus::Duplicate));
    assert_eq!(r3.latest_revision, r2.latest_revision);

    let sa: Snapshot = alice
        .ok(M::GET, &format!("/v1/playlists/{pid}/snapshot"), None)
        .await;
    let sb: Snapshot = bob
        .ok(M::GET, &format!("/v1/playlists/{pid}/snapshot"), None)
        .await;
    assert_eq!(sa.state, sb.state);
    assert_eq!(
        sa.state.entry_ids(),
        vec![e1, eb, ea],
        "both adds survive; remove wins over move"
    );

    // Event catch-up from an old cursor reproduces the snapshot.
    let page: EventsPage = bob
        .ok(
            M::GET,
            &format!("/v1/playlists/{pid}/events?after=0&limit=3"),
            None,
        )
        .await;
    assert!(page.has_more);
    let mut all = page.events;
    let page2: EventsPage = bob
        .ok(
            M::GET,
            &format!(
                "/v1/playlists/{pid}/events?after={}",
                all.last().unwrap().revision
            ),
            None,
        )
        .await;
    all.extend(page2.events);
    let mut replay = PlaylistState::new(pid, "Friday Set");
    for ev in &all {
        replay.apply(&ev.kind, ev.actor, ev.revision).unwrap();
    }
    assert_eq!(replay.entry_ids(), sa.state.entry_ids());

    // Rename by Bob, then by Alice: last accepted wins.
    let ren = |n: &str| json!({"base_revision": 0, "ops": [{"op_id": OperationId::new(), "kind": {"type": "playlist_rename", "name": n}}]});
    let _: SubmitOpsResponse = bob
        .ok(
            M::POST,
            &format!("/v1/playlists/{pid}/ops"),
            Some(ren("Bob's name")),
        )
        .await;
    let _: SubmitOpsResponse = alice
        .ok(
            M::POST,
            &format!("/v1/playlists/{pid}/ops"),
            Some(ren("Alice's name")),
        )
        .await;
    let s: Snapshot = bob
        .ok(M::GET, &format!("/v1/playlists/{pid}/snapshot"), None)
        .await;
    assert_eq!(s.state.name, "Alice's name");

    // Server-only op types are rejected from clients.
    let bad = json!({"base_revision": 0, "ops": [{"op_id": OperationId::new(), "kind": {"type": "track_asset_published", "track_id": track(1, None).track_id, "asset_id": AssetId::new()}}]});
    let r: SubmitOpsResponse = bob
        .ok(M::POST, &format!("/v1/playlists/{pid}/ops"), Some(bad))
        .await;
    assert_eq!(r.results[0].status, OpStatus::Rejected);
    srv.handle.abort();
}

#[tokio::test]
async fn acl_isolation_viewers_and_revocation() {
    let (srv, _t) = start(false).await;
    let alice = bootstrap_admin(&srv.base, &srv.dir).await;
    let p1 = PlaylistId::new();
    let p2 = PlaylistId::new();
    let _: PlaylistSummary = alice
        .ok(
            M::POST,
            "/v1/playlists",
            Some(json!({"playlist_id": p1, "name": "Shared"})),
        )
        .await;
    let _: PlaylistSummary = alice
        .ok(
            M::POST,
            "/v1/playlists",
            Some(json!({"playlist_id": p2, "name": "Private"})),
        )
        .await;
    let viewer = invite_and_register(&alice, p1, "vera", "viewer", false).await;

    // Viewer can read but not edit.
    let _: Snapshot = viewer
        .ok(M::GET, &format!("/v1/playlists/{p1}/snapshot"), None)
        .await;
    let st = viewer.status(M::POST, &format!("/v1/playlists/{p1}/ops"), Some(json!({"base_revision": 0, "ops": [add_op(EntryId::new(), track(1, None), Position::END)]}))).await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    // Viewer cannot invite or manage.
    assert_eq!(
        viewer
            .status(
                M::POST,
                &format!("/v1/playlists/{p1}/invites"),
                Some(json!({"role": "editor"}))
            )
            .await,
        StatusCode::FORBIDDEN
    );
    // IDOR: private playlist is indistinguishable from a non-existent one.
    for path in [
        format!("/v1/playlists/{p2}/snapshot"),
        format!("/v1/playlists/{p2}/events"),
        format!("/v1/playlists/{p2}/members"),
        format!("/v1/playlists/{}/snapshot", PlaylistId::new()),
    ] {
        assert_eq!(
            viewer.status(M::GET, &path, None).await,
            StatusCode::NOT_FOUND,
            "{path}"
        );
    }
    let lists: Vec<PlaylistSummary> = viewer.ok(M::GET, "/v1/playlists", None).await;
    assert_eq!(lists.len(), 1);

    // Revocation.
    let vid = viewer.me();
    assert_eq!(
        alice
            .status(
                M::DELETE,
                &format!("/v1/playlists/{p1}/members/{vid}"),
                None
            )
            .await,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        viewer
            .status(M::GET, &format!("/v1/playlists/{p1}/snapshot"), None)
            .await,
        StatusCode::NOT_FOUND
    );
    // Owner cannot be removed.
    let aid = alice.me();
    assert_eq!(
        alice
            .status(
                M::DELETE,
                &format!("/v1/playlists/{p1}/members/{aid}"),
                None
            )
            .await,
        StatusCode::BAD_REQUEST
    );
    // Unauthenticated and malformed tokens.
    let anon = Client::anon(&srv.base);
    assert_eq!(
        anon.status(M::GET, "/v1/playlists", None).await,
        StatusCode::UNAUTHORIZED
    );
    let mut forged = anon.clone();
    forged.token = "dsa_forged".into();
    assert_eq!(
        forged.status(M::GET, "/v1/playlists", None).await,
        StatusCode::UNAUTHORIZED
    );
    srv.handle.abort();
}

#[tokio::test]
async fn sessions_refresh_rotation_and_reuse_detection() {
    let (srv, _t) = start(false).await;
    let alice = bootstrap_admin(&srv.base, &srv.dir).await;
    let anon = Client::anon(&srv.base);
    // Wrong password and unknown user give the same answer.
    let a = anon
        .status(
            M::POST,
            "/v1/auth/login",
            Some(json!({"username": "alice", "password": "nope-nope-nope", "device_name": "x"})),
        )
        .await;
    let b = anon
        .status(
            M::POST,
            "/v1/auth/login",
            Some(json!({"username": "nobody", "password": "nope-nope-nope", "device_name": "x"})),
        )
        .await;
    assert_eq!(a, StatusCode::UNAUTHORIZED);
    assert_eq!(a, b);
    let s: Session = anon
        .ok(
            M::POST,
            "/v1/auth/login",
            Some(
                json!({"username": "alice", "password": "alice-password-1", "device_name": "iMac"}),
            ),
        )
        .await;
    let r1: Session = anon
        .ok(
            M::POST,
            "/v1/auth/refresh",
            Some(json!({"refresh_token": s.refresh_token})),
        )
        .await;
    assert_ne!(r1.refresh_token, s.refresh_token);
    assert_eq!(r1.device_id, s.device_id);
    // Old access token no longer works after rotation.
    let old = Client::anon(&srv.base).with(s.clone());
    assert_eq!(
        old.status(M::GET, "/v1/playlists", None).await,
        StatusCode::UNAUTHORIZED
    );
    // Reusing the rotated refresh token revokes the device entirely.
    assert_eq!(
        anon.status(
            M::POST,
            "/v1/auth/refresh",
            Some(json!({"refresh_token": s.refresh_token}))
        )
        .await,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        anon.status(
            M::POST,
            "/v1/auth/refresh",
            Some(json!({"refresh_token": r1.refresh_token}))
        )
        .await,
        StatusCode::UNAUTHORIZED
    );
    // Device list and logout.
    let devs: Vec<DeviceInfo> = alice.ok(M::GET, "/v1/devices", None).await;
    assert!(devs.iter().any(|d| d.current));
    assert_eq!(
        alice.status(M::POST, "/v1/auth/logout", None).await,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        alice.status(M::GET, "/v1/playlists", None).await,
        StatusCode::UNAUTHORIZED
    );
    // Brute force is rate limited per username.
    let mut last = StatusCode::OK;
    for _ in 0..12 {
        last = anon.status(M::POST, "/v1/auth/login", Some(json!({"username": "alice", "password": "wrong-wrong-wrong", "device_name": "x"}))).await;
    }
    assert_eq!(last, StatusCode::TOO_MANY_REQUESTS);
    srv.handle.abort();
}

#[tokio::test]
async fn protocol_version_and_cache_headers() {
    let (srv, _t) = start(false).await;
    let http = reqwest::Client::new();
    let r = http
        .get(format!("{}/v1/info", srv.base))
        .header(PROTOCOL_HEADER, "2")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::BAD_REQUEST);
    let body: ErrorBody = r.json().await.unwrap();
    assert_eq!(body.code, ErrorCode::UnsupportedProtocol);
    let r = http
        .get(format!("{}/v1/info", srv.base))
        .send()
        .await
        .unwrap();
    assert_eq!(r.headers()["cache-control"], "private, no-store");
    let h = http
        .get(format!("{}/healthz", srv.base))
        .send()
        .await
        .unwrap();
    assert!(h.status().is_success());
    let r = http
        .get(format!("{}/readyz", srv.base))
        .send()
        .await
        .unwrap();
    assert!(r.status().is_success());
    // Oversized JSON is refused.
    let big = "x".repeat(2 * 1024 * 1024);
    let r = http
        .post(format!("{}/v1/auth/login", srv.base))
        .header("content-type", "application/json")
        .body(big)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::PAYLOAD_TOO_LARGE);
    srv.handle.abort();
}

fn synthetic_audio(len: usize) -> Vec<u8> {
    // Deterministic synthetic bytes (not music).
    (0..len).map(|i| ((i * 31 + i / 7) % 251) as u8).collect()
}

async fn put_chunk(c: &Client, pid: PlaylistId, up: UploadId, idx: u64, data: &[u8]) -> StatusCode {
    c.http
        .put(format!(
            "{}/v1/playlists/{pid}/assets/uploads/{up}/chunks/{idx}",
            c.base
        ))
        .bearer_auth(&c.token)
        .header(CHUNK_SHA256_HEADER, hex::encode(Sha256::digest(data)))
        .body(data.to_vec())
        .send()
        .await
        .unwrap()
        .status()
}

#[tokio::test]
async fn media_upload_resume_restart_download_and_isolation() {
    let t = tempfile::tempdir().unwrap();
    let srv = start_in(t.path().to_path_buf(), true).await;
    let alice = bootstrap_admin(&srv.base, &srv.dir).await;
    let audio = synthetic_audio(700 * 1024); // 3 chunks of 256 KiB
    let sha = hex::encode(Sha256::digest(&audio));
    let tr = track(5, Some((&sha, audio.len() as u64)));
    let pid = PlaylistId::new();
    let _: PlaylistSummary = alice
        .ok(M::POST, "/v1/playlists", Some(json!({"playlist_id": pid, "name": "With audio", "media_sharing": true, "initial_ops": [add_op(EntryId::new(), tr.clone(), Position::END)]})))
        .await;
    let bob = invite_and_register(&alice, pid, "bob", "editor", true).await;
    let other = PlaylistId::new();
    let _: PlaylistSummary = alice
        .ok(
            M::POST,
            "/v1/playlists",
            Some(json!({"playlist_id": other, "name": "Other", "media_sharing": true})),
        )
        .await;
    let carol = invite_and_register(&alice, other, "carol", "editor", true).await;

    // Upload must match the shared track's identity.
    let st = alice.status(M::POST, &format!("/v1/playlists/{pid}/assets/uploads"), Some(json!({"track_id": tr.track_id, "sha256": "0".repeat(64), "size_bytes": audio.len()}))).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let us: UploadStatus = alice
        .ok(
            M::POST,
            &format!("/v1/playlists/{pid}/assets/uploads"),
            Some(json!({"track_id": tr.track_id, "sha256": sha, "size_bytes": audio.len()})),
        )
        .await;
    assert_eq!(us.total_chunks, 3);
    let cs = us.chunk_size as usize;
    // Corrupted chunk is rejected; wrong size rejected.
    let bad = alice
        .http
        .put(format!(
            "{}/v1/playlists/{pid}/assets/uploads/{}/chunks/0",
            srv.base, us.upload_id
        ))
        .bearer_auth(&alice.token)
        .header(CHUNK_SHA256_HEADER, "a".repeat(64))
        .body(audio[..cs].to_vec())
        .send()
        .await
        .unwrap();
    assert_eq!(bad.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        put_chunk(&alice, pid, us.upload_id, 0, &audio[..cs - 1]).await,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        put_chunk(&alice, pid, us.upload_id, 0, &audio[..cs]).await,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        put_chunk(&alice, pid, us.upload_id, 0, &audio[..cs]).await,
        StatusCode::NO_CONTENT,
        "idempotent retry"
    );
    // Another member cannot write into Alice's upload.
    assert_eq!(
        put_chunk(&bob, pid, us.upload_id, 1, &audio[cs..2 * cs]).await,
        StatusCode::NOT_FOUND
    );

    // Server restart mid-upload.
    srv.handle.abort();
    let _ = srv.handle.await;
    let srv = start_in(t.path().to_path_buf(), true).await;
    let alice = Client {
        base: srv.base.clone(),
        ..alice
    };
    let bob = Client {
        base: srv.base.clone(),
        ..bob
    };
    let carol = Client {
        base: srv.base.clone(),
        ..carol
    };
    let resumed: UploadStatus = alice
        .ok(
            M::POST,
            &format!("/v1/playlists/{pid}/assets/uploads"),
            Some(json!({"track_id": tr.track_id, "sha256": sha, "size_bytes": audio.len()})),
        )
        .await;
    assert_eq!(resumed.upload_id, us.upload_id);
    assert_eq!(
        resumed.missing_chunks,
        vec![1, 2],
        "verified chunk survives restart"
    );
    assert_eq!(
        alice
            .status(
                M::POST,
                &format!(
                    "/v1/playlists/{pid}/assets/uploads/{}/complete",
                    us.upload_id
                ),
                None
            )
            .await,
        StatusCode::CONFLICT
    );
    for i in resumed.missing_chunks {
        let s = i as usize * cs;
        let e = (s + cs).min(audio.len());
        assert_eq!(
            put_chunk(&alice, pid, us.upload_id, i, &audio[s..e]).await,
            StatusCode::NO_CONTENT
        );
    }
    let done: UploadComplete = alice
        .ok(
            M::POST,
            &format!(
                "/v1/playlists/{pid}/assets/uploads/{}/complete",
                us.upload_id
            ),
            None,
        )
        .await;
    let snap: Snapshot = bob
        .ok(M::GET, &format!("/v1/playlists/{pid}/snapshot"), None)
        .await;
    assert_eq!(
        snap.state.tracks[&tr.track_id].asset_id,
        Some(done.asset_id)
    );

    // Sender offline: Bob downloads from the NAS, full and ranged.
    let url = format!("{}/v1/playlists/{pid}/assets/{}", srv.base, done.asset_id);
    let full = bob
        .http
        .get(&url)
        .bearer_auth(&bob.token)
        .send()
        .await
        .unwrap();
    assert_eq!(full.status(), StatusCode::OK);
    assert_eq!(full.headers()["cache-control"], "private, no-store");
    assert_eq!(full.bytes().await.unwrap().as_ref(), audio.as_slice());
    let part = bob
        .http
        .get(&url)
        .bearer_auth(&bob.token)
        .header("range", "bytes=1000-1999")
        .send()
        .await
        .unwrap();
    assert_eq!(part.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(part.bytes().await.unwrap().as_ref(), &audio[1000..2000]);

    // Carol (member of another playlist) cannot fetch it via either path.
    assert_eq!(
        carol
            .http
            .get(&url)
            .bearer_auth(&carol.token)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    let via_other = format!("{}/v1/playlists/{other}/assets/{}", srv.base, done.asset_id);
    assert_eq!(
        carol
            .http
            .get(&via_other)
            .bearer_auth(&carol.token)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    // Bob is revoked: old asset id and old upload id no longer work.
    let bid = bob.me();
    assert_eq!(
        alice
            .status(
                M::DELETE,
                &format!("/v1/playlists/{pid}/members/{bid}"),
                None
            )
            .await,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        bob.http
            .get(&url)
            .bearer_auth(&bob.token)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        bob.status(
            M::GET,
            &format!("/v1/playlists/{pid}/assets/uploads/{}", us.upload_id),
            None
        )
        .await,
        StatusCode::NOT_FOUND
    );

    // Corrupt upload (chunks individually valid, file differs from track sha) is reset.
    let audio2 = synthetic_audio(300 * 1024);
    let sha2 = hex::encode(Sha256::digest(&audio2));
    let tr2 = track(6, Some((&sha2, audio2.len() as u64)));
    let _: SubmitOpsResponse = alice.ok(M::POST, &format!("/v1/playlists/{pid}/ops"), Some(json!({"base_revision": 0, "ops": [add_op(EntryId::new(), tr2.clone(), Position::END)]}))).await;
    let u2: UploadStatus = alice
        .ok(
            M::POST,
            &format!("/v1/playlists/{pid}/assets/uploads"),
            Some(json!({"track_id": tr2.track_id, "sha256": sha2, "size_bytes": audio2.len()})),
        )
        .await;
    let mut wrong = audio2.clone();
    wrong[10] ^= 0xff;
    assert_eq!(
        put_chunk(&alice, pid, u2.upload_id, 0, &wrong[..cs]).await,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        put_chunk(&alice, pid, u2.upload_id, 1, &wrong[cs..]).await,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        alice
            .status(
                M::POST,
                &format!(
                    "/v1/playlists/{pid}/assets/uploads/{}/complete",
                    u2.upload_id
                ),
                None
            )
            .await,
        StatusCode::CONFLICT
    );
    let st: UploadStatus = alice
        .ok(
            M::GET,
            &format!("/v1/playlists/{pid}/assets/uploads/{}", u2.upload_id),
            None,
        )
        .await;
    assert_eq!(st.missing_chunks, vec![0, 1]);
    // No partial file was published.
    let n = std::fs::read_dir(t.path().join("media"))
        .unwrap()
        .filter(|e| e.as_ref().unwrap().file_type().unwrap().is_dir())
        .count();
    assert_eq!(n, 2, "one blob prefix dir plus .staging");
    srv.handle.abort();
}

#[tokio::test]
async fn media_disabled_by_default() {
    let (srv, _t) = start(false).await;
    let alice = bootstrap_admin(&srv.base, &srv.dir).await;
    let pid = PlaylistId::new();
    let s: PlaylistSummary = alice
        .ok(
            M::POST,
            "/v1/playlists",
            Some(json!({"playlist_id": pid, "name": "x", "media_sharing": true})),
        )
        .await;
    assert!(
        !s.media_sharing,
        "media sharing cannot be enabled while the server has media disabled"
    );
    let st = alice
        .status(
            M::POST,
            &format!("/v1/playlists/{pid}/assets/uploads"),
            Some(json!({"track_id": TrackId::new(), "sha256": "a".repeat(64), "size_bytes": 10})),
        )
        .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    srv.handle.abort();
}

#[tokio::test]
async fn websocket_notifies_members_only() {
    use futures::StreamExt;
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;
    let (srv, _t) = start(false).await;
    let alice = bootstrap_admin(&srv.base, &srv.dir).await;
    let pid = PlaylistId::new();
    let _: PlaylistSummary = alice
        .ok(
            M::POST,
            "/v1/playlists",
            Some(json!({"playlist_id": pid, "name": "x"})),
        )
        .await;
    let mut req = format!("{}/v1/events/ws", srv.base.replace("http", "ws"))
        .into_client_request()
        .unwrap();
    req.headers_mut().insert(
        "authorization",
        format!("Bearer {}", alice.token).parse().unwrap(),
    );
    let (mut ws, _) = tokio_tungstenite::connect_async(req).await.unwrap();
    let hello: WsServerMessage =
        serde_json::from_str(ws.next().await.unwrap().unwrap().to_text().unwrap()).unwrap();
    assert!(matches!(
        hello,
        WsServerMessage::Hello {
            protocol_version: 1,
            ..
        }
    ));
    let _: SubmitOpsResponse = alice.ok(M::POST, &format!("/v1/playlists/{pid}/ops"), Some(json!({"base_revision": 0, "ops": [add_op(EntryId::new(), track(1, None), Position::END)]}))).await;
    let msg = tokio::time::timeout(std::time::Duration::from_secs(5), ws.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let m: WsServerMessage = serde_json::from_str(msg.to_text().unwrap()).unwrap();
    assert_eq!(
        m,
        WsServerMessage::Revision {
            playlist_id: pid,
            revision: 1
        }
    );
    // Unauthenticated upgrade is refused.
    let req = format!("{}/v1/events/ws", srv.base.replace("http", "ws"))
        .into_client_request()
        .unwrap();
    assert!(tokio_tungstenite::connect_async(req).await.is_err());
    srv.handle.abort();
}

#[tokio::test]
async fn admin_settings_users_and_exposure() {
    let (srv, _t) = start(false).await;
    let alice = bootstrap_admin(&srv.base, &srv.dir).await;
    let http = reqwest::Client::new();
    // Web UI is served, with a strict CSP, and hidden from Cloudflare-routed requests (lan-only default).
    let r = http
        .get(format!("{}/admin/", srv.base))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    assert!(r.headers()["content-security-policy"]
        .to_str()
        .unwrap()
        .contains("script-src 'self'"));
    let r = http
        .get(format!("{}/admin/", srv.base))
        .header("cf-connecting-ip", "203.0.113.9")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::NOT_FOUND);
    let r = http
        .get(format!("{}/v1/admin/overview", srv.base))
        .bearer_auth(&alice.token)
        .header("cf-connecting-ip", "203.0.113.9")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::NOT_FOUND);
    let st: serde_json::Value = Client::anon(&srv.base)
        .ok(M::GET, "/v1/admin/setup-state", None)
        .await;
    assert_eq!(st["needs_setup"], false);

    // Overview and settings.
    let o: serde_json::Value = alice.ok(M::GET, "/v1/admin/overview", None).await;
    assert_eq!(o["counts"]["accounts"], 1);
    let s: serde_json::Value = alice.ok(M::GET, "/v1/admin/settings", None).await;
    assert_eq!(s["overridden"], false);
    let mut new = s["settings"].clone();
    new["media_mode"] = json!("enabled");
    new["invite_default_hours"] = json!(24);
    let _: serde_json::Value = alice
        .ok(M::PUT, "/v1/admin/settings", Some(new.clone()))
        .await;
    let info: ServerInfo = alice.ok(M::GET, "/v1/info", None).await;
    assert!(
        info.media_enabled,
        "runtime change takes effect immediately"
    );
    let mut bad = new.clone();
    bad["chunk_bytes"] = json!(10);
    assert_eq!(
        alice.status(M::PUT, "/v1/admin/settings", Some(bad)).await,
        StatusCode::BAD_REQUEST
    );
    let mut unknown = new.clone();
    unknown["public_url"] = json!("https://evil.example");
    assert_eq!(
        alice
            .status(M::PUT, "/v1/admin/settings", Some(unknown))
            .await,
        StatusCode::UNPROCESSABLE_ENTITY,
        "deployment settings are not editable"
    );
    // Persisted across restart.
    srv.handle.abort();
    let srv2 = start_in(srv.dir.clone(), false).await;
    let alice = Client {
        base: srv2.base.clone(),
        ..alice
    };
    let info: ServerInfo = alice.ok(M::GET, "/v1/info", None).await;
    assert!(
        info.media_enabled,
        "saved settings override the environment default after restart"
    );
    assert_eq!(
        alice.status(M::DELETE, "/v1/admin/settings", None).await,
        StatusCode::NO_CONTENT
    );
    let info: ServerInfo = alice.ok(M::GET, "/v1/info", None).await;
    assert!(!info.media_enabled);

    // Users.
    assert_eq!(
        alice
            .status(
                M::POST,
                "/v1/admin/users",
                Some(json!({"username": "dave", "password": "dave-password-1"}))
            )
            .await,
        StatusCode::CREATED
    );
    assert_eq!(
        alice
            .status(
                M::POST,
                "/v1/admin/users",
                Some(json!({"username": "dave", "password": "dave-password-1"}))
            )
            .await,
        StatusCode::CONFLICT
    );
    let users: Vec<serde_json::Value> = alice.ok(M::GET, "/v1/admin/users", None).await;
    let me = users.iter().find(|u| u["username"] == "alice").unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    let dave = users.iter().find(|u| u["username"] == "dave").unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(
        alice
            .status(
                M::PATCH,
                &format!("/v1/admin/users/{me}"),
                Some(json!({"is_admin": false}))
            )
            .await,
        StatusCode::BAD_REQUEST
    );
    let d: Session = Client::anon(&srv2.base)
        .ok(
            M::POST,
            "/v1/auth/login",
            Some(json!({"username": "dave", "password": "dave-password-1", "device_name": "x"})),
        )
        .await;
    let dave_c = Client::anon(&srv2.base).with(d);
    assert_eq!(
        dave_c.status(M::GET, "/v1/admin/overview", None).await,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        alice
            .status(
                M::PATCH,
                &format!("/v1/admin/users/{dave}"),
                Some(json!({"disabled": true}))
            )
            .await,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        dave_c.status(M::GET, "/v1/playlists", None).await,
        StatusCode::UNAUTHORIZED,
        "disabling signs the user out"
    );

    // Backups and maintenance.
    let b: serde_json::Value = alice.ok(M::POST, "/v1/admin/backups", None).await;
    assert!(b["file"].as_str().unwrap().ends_with(".sqlite3"));
    let list: Vec<serde_json::Value> = alice.ok(M::GET, "/v1/admin/backups", None).await;
    assert_eq!(list.len(), 1);
    let _: serde_json::Value = alice.ok(M::POST, "/v1/admin/maintenance/gc", None).await;
    srv2.handle.abort();
}
