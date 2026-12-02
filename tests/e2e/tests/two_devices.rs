#![allow(clippy::field_reassign_with_default, clippy::needless_lifetimes)]
//! Two devices, one real server, two *synthetic* djay libraries with
//! different path layouts. Exercises the whole product loop except the real
//! djay application (see docs/TEST_REPORT.md for what this does and does not
//! prove).

use djaysync_core::*;
use djaysync_djay_adapter::compat::Capabilities;
use djaysync_djay_adapter::db;
use djaysync_djay_adapter::process::FakeProbe;
use djaysync_djay_adapter::reader::{self, NativeLibrary};
use djaysync_djay_adapter::synthetic::SyntheticLibrary;
use djaysync_djay_adapter::writer::{self, WriteError, WritePlan};
use djaysync_platform::credentials::MemoryStore;
use djaysync_platform::volume;
use djaysync_protocol::*;
use djaysync_server::{auth, config::MediaMode, store, AppState, Config};
use djaysync_sync_engine::engine::*;
use djaysync_sync_engine::transfer;
use djaysync_sync_engine::{ApiClient, LocalState};
use std::path::{Path, PathBuf};
use std::sync::Arc;

// ---------------------------------------------------------------- harness

async fn start_server(dir: &Path, port: Option<u16>) -> (String, tokio::task::JoinHandle<()>) {
    let mut cfg = Config::default();
    cfg.public_url = "http://localhost:8080".into();
    cfg.db_path = dir.join("db/server.sqlite3");
    cfg.media_dir = dir.join("media");
    cfg.transit_dir = dir.join("transit");
    cfg.chunk_bytes = 256 * 1024;
    cfg.media_mode = MediaMode::Enabled;
    std::fs::create_dir_all(&cfg.media_dir).unwrap();
    std::fs::create_dir_all(&cfg.transit_dir).unwrap();
    let db = store::Db::open(&cfg.db_path).unwrap();
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port.unwrap_or(0)))
        .await
        .unwrap();
    let base = format!("http://localhost:{}", listener.local_addr().unwrap().port());
    let state = AppState::new(cfg, db);
    let h = tokio::spawn(async move {
        let app = djaysync_server::router(state)
            .into_make_service_with_connect_info::<std::net::SocketAddr>();
        let _ = axum::serve(listener, app).await;
    });
    (base, h)
}

fn bootstrap_token(dir: &Path) -> String {
    let db = store::Db::open(&dir.join("db/server.sqlite3")).unwrap();
    let tok = auth::random_token("dsb_");
    db.with(|c| {
        c.execute(
            "INSERT INTO bootstrap_tokens (token_hash, expires_at) VALUES (?1, ?2)",
            rusqlite::params![auth::token_hash(&tok), store::now() + 600],
        )?;
        Ok(())
    })
    .unwrap();
    tok
}

/// Test writer: the real gated write pipeline with test capabilities and a
/// controllable djay process probe.
struct TestWriter {
    live: PathBuf,
    work: PathBuf,
    probe: Arc<FakeProbe>,
    enabled: bool,
}

impl NativeWriter for TestWriter {
    fn availability(&self) -> WriteAvailability {
        if self.enabled {
            WriteAvailability::Enabled(Capabilities {
                read_playlists: true,
                create_playlist: true,
                write_membership: true,
                rename_playlist: true,
                ..Default::default()
            })
        } else {
            WriteAvailability::Disabled("djay 6.0 (test) has not been validated".into())
        }
    }
    fn apply(&self, plan: &WritePlan) -> Result<(), WriteError> {
        let AvailabilityCaps(caps) = AvailabilityCaps::from(self.availability());
        let env = writer::WriteEnv {
            live: &self.live,
            capabilities: caps,
            validated_shape: Some(writer::CREATE_SHAPE.iter().map(|s| s.to_string()).collect()),
            probe: self.probe.as_ref(),
            backup_dir: &self.work.join("backups"),
            journal_dir: &self.work.join("journal"),
            min_free_reserve: 0,
            app_version: None,
        };
        writer::apply(&env, plan, &self.work.join("snaps")).map(|_| ())
    }
}

struct AvailabilityCaps(Capabilities);
impl From<WriteAvailability> for AvailabilityCaps {
    fn from(a: WriteAvailability) -> Self {
        match a {
            WriteAvailability::Enabled(c) => AvailabilityCaps(c),
            WriteAvailability::Disabled(_) => AvailabilityCaps(Capabilities::READ_ONLY),
        }
    }
}

struct Device {
    name: &'static str,
    root: PathBuf,
    lib: SyntheticLibrary,
    engine: Engine,
    probe: Arc<FakeProbe>,
    client: Arc<ApiClient>,
}

impl Device {
    fn new(name: &'static str, root: &Path, base: &str, writes: bool) -> Self {
        let root = root.join(name);
        std::fs::create_dir_all(root.join("library")).unwrap();
        std::fs::create_dir_all(root.join("music")).unwrap();
        let lib = SyntheticLibrary::create(&root.join("library"), false).unwrap();
        let probe = Arc::new(FakeProbe::new(false));
        let client = Arc::new(ApiClient::new(base, Arc::new(MemoryStore::default())).unwrap());
        let writer = Arc::new(TestWriter {
            live: lib.db_path.clone(),
            work: root.join("work"),
            probe: probe.clone(),
            enabled: writes,
        });
        let state = LocalState::open(&root.join("state.sqlite3")).unwrap();
        let engine = Engine::new(state, client.clone(), writer);
        Self {
            name,
            root,
            lib,
            engine,
            probe,
            client,
        }
    }

    /// Write a synthetic audio file and register it in this device's library.
    fn add_file(&self, n: u64, subdir: &str, salt: &str) -> String {
        let dir = self.root.join("music").join(subdir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(format!("tone-{n}.wav"));
        std::fs::write(&path, synthetic_audio(n)).unwrap();
        let t = self.lib.track(n, salt, path.to_string_lossy().to_string());
        self.lib.add_track(&t).unwrap();
        t.key
    }

    fn read(&self) -> NativeLibrary {
        let s = db::Snapshot::take(&self.lib.db_path, &self.root.join("snaps")).unwrap();
        reader::read_library(s.conn()).unwrap()
    }

    async fn sync(&mut self) -> CycleReport {
        let lib = self.read();
        let running = self.probe.is_running_now();
        self.engine.cycle(Some(&lib), running).await
    }

    fn native_titles(&self, native_uuid: &str) -> Vec<String> {
        let lib = self.read();
        let p = lib
            .playlist(native_uuid)
            .unwrap_or_else(|| panic!("{}: playlist missing", self.name));
        p.items
            .iter()
            .map(|i| lib.tracks[&i.media_item_uuid].title.clone())
            .collect()
    }
}

trait ProbeExt {
    fn is_running_now(&self) -> bool;
}
impl ProbeExt for FakeProbe {
    fn is_running_now(&self) -> bool {
        use djaysync_djay_adapter::process::DjayProbe;
        self.is_running().unwrap_or(true)
    }
}

/// Deterministic synthetic "audio" (not music), distinct per track.
fn synthetic_audio(n: u64) -> Vec<u8> {
    let len = 300 * 1024 + (n as usize) * 1000;
    (0..len)
        .map(|i| ((i as u64 * (n + 3) + i as u64 / 11) % 253) as u8)
        .collect()
}

fn report_for<'a>(r: &'a CycleReport, p: PlaylistId) -> &'a PlaylistReport {
    r.playlists
        .iter()
        .find(|x| x.playlist_id == p)
        .expect("report")
}

// ---------------------------------------------------------------- the test

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn alice_and_bob_share_edit_converge_and_recover() {
    let t = tempfile::tempdir().unwrap();
    let srv_dir = t.path().join("nas");
    let (base, server) = start_server(&srv_dir, None).await;
    let port: u16 = base.rsplit(':').next().unwrap().parse().unwrap();

    // ---- devices with different path layouts and native keys
    let mut alice = Device::new("alice", t.path(), &base, true);
    let mut bob = Device::new("bob", t.path(), &base, true);
    let a0 = alice.add_file(0, "Crates/House", "alice");
    let a1 = alice.add_file(1, "Crates/House", "alice");
    let a2 = alice.add_file(2, "Crates/Techno", "alice");
    let a3 = alice.add_file(3, "Private", "alice");
    let a4 = alice.add_file(4, "Crates/Techno", "alice");
    let (shared_native, _) = alice
        .lib
        .add_playlist("Friday Set", &[&a0, &a1, &a2])
        .unwrap();
    let (alice_private, _) = alice.lib.add_playlist("Alice private", &[&a3]).unwrap();
    // Bob owns identical copies of tracks 0 and 1 elsewhere, plus his own private stuff.
    let b0 = bob.add_file(0, "Elsewhere/Downloads", "bob");
    let _b1 = bob.add_file(1, "Elsewhere/Promo", "bob");
    let b9 = bob.add_file(9, "Mine", "bob");
    let (bob_private, _) = bob.lib.add_playlist("Bob private", &[&b9, &b0]).unwrap();

    // ---- Alice signs in (first admin) and shares exactly one playlist
    alice
        .client
        .bootstrap(
            &bootstrap_token(&srv_dir),
            "alice",
            "alice-password-1",
            "Alice's Mac",
        )
        .await
        .unwrap();
    let lib = alice.read();
    let sum = alice
        .engine
        .share(&lib, &shared_native, true)
        .await
        .unwrap();
    let pid = sum.playlist_id;
    assert_eq!(sum.entry_count, 3);
    // Only that playlist reached the server.
    let snap = alice.client.snapshot(pid).await.unwrap();
    assert_eq!(snap.state.entries.len(), 3);
    assert!(snap.state.tracks.values().all(|t| t.sha256.is_some()));
    assert_eq!(alice.client.playlists().await.unwrap().len(), 1);
    let json = serde_json_string(&snap);
    assert!(
        !json.contains("Crates")
            && !json.contains("Alice private")
            && !json.contains(alice.root.to_str().unwrap()),
        "no paths or private data uploaded"
    );

    // ---- Invite Bob (invite-only registration) — he accepts once
    let inv = alice
        .client
        .create_invite(
            pid,
            &CreateInviteRequest {
                role: Role::Editor,
                can_download: true,
                can_upload: true,
                expires_in_hours: None,
                bind_username: None,
            },
        )
        .await
        .unwrap();
    let (server_url, code) = parse_invite_deep_link(&inv.deep_link).unwrap();
    assert_eq!(server_url, "http://localhost:8080");
    let preview = bob.client.preview_invite(&code).await.unwrap();
    assert_eq!(preview.playlist_name, "Friday Set");
    bob.client
        .register(&code, "bob", "bob-password-12", "Bob's Mac")
        .await
        .unwrap();

    // ---- Bob's first safe sync creates a real native playlist, reusing his own files
    let r = bob.sync().await;
    let br = report_for(&r, pid);
    assert_eq!(
        br.status,
        PlaylistStatus::MissingFiles { count: 1 },
        "{br:?}"
    );
    let bob_native = br.native_uuid.clone().unwrap();
    assert_eq!(
        bob.native_titles(&bob_native),
        vec!["Synthetic Tone 0", "Synthetic Tone 1"]
    );
    let blib = bob.read();
    let bp = blib.playlist(&bob_native).unwrap();
    assert_eq!(
        bp.items[0].media_item_uuid, b0,
        "existing local track reused, not copied"
    );
    assert_eq!(
        blib.playlist(&bob_private).unwrap().items.len(),
        2,
        "unrelated playlist untouched"
    );

    // ---- Alice uploads the missing audio; Bob downloads it to his chosen folder
    let snap = alice.client.snapshot(pid).await.unwrap();
    let t2 = snap
        .state
        .tracks
        .values()
        .find(|t| t.title == "Synthetic Tone 2")
        .unwrap()
        .clone();
    let alib = alice.read();
    let a2_path = alib.tracks[&a2].local_path.clone().unwrap();
    let asset = transfer::upload(&alice.client, pid, &t2, &a2_path, &|_, _| {})
        .await
        .unwrap();
    // Alice goes offline entirely: Bob still gets the file from the NAS.
    let r = bob.sync().await;
    let missing = &report_for(&r, pid).missing;
    assert_eq!(missing.len(), 1);
    assert!(missing[0].asset_available);
    let snap_b = bob.client.snapshot(pid).await.unwrap();
    let t2b = snap_b.state.tracks[&t2.track_id].clone();
    assert_eq!(t2b.asset_id, Some(asset));
    let dest = bob.root.join("Shared Tracks");
    std::fs::create_dir_all(&dest).unwrap();
    let vol = volume::volume_of(&dest).unwrap();
    let final_path = transfer::download(
        &bob.client,
        &mut bob.engine.state.conn,
        pid,
        &t2b,
        &transfer::DownloadTarget {
            dest: &dest,
            volume: &vol,
            min_free_reserve: 0,
            music_used: 0,
            music_limit: u64::MAX,
        },
        &|_, _| {},
    )
    .await
    .unwrap();
    assert_eq!(std::fs::read(&final_path).unwrap(), synthetic_audio(2));
    assert!(!djaysync_media_partial_exists(&dest));
    // Native registration of brand-new files is not a verified capability:
    // the entry stays missing until the file is in djay's library. Simulate the
    // user adding the downloaded file to djay; matching then resolves it by hash.
    let tb2 = bob
        .lib
        .track(2, "bob-import", final_path.to_string_lossy().to_string());
    bob.lib.add_track(&tb2).unwrap();
    let r = bob.sync().await;
    assert_eq!(report_for(&r, pid).status, PlaylistStatus::UpToDate);
    assert_eq!(
        bob.native_titles(&bob_native),
        vec!["Synthetic Tone 0", "Synthetic Tone 1", "Synthetic Tone 2"]
    );

    // ---- Concurrent native edits on both sides (inside "djay")
    let alib = alice.read();
    let aitems = alib.playlist(&shared_native).unwrap().items.clone();
    // Alice: move track 2 to the top and add track 4 at the end.
    alice
        .lib
        .native_set_items(
            &shared_native,
            &[
                (&aitems[2].media_item_uuid, Some(&aitems[2].item_uuid)),
                (&aitems[0].media_item_uuid, Some(&aitems[0].item_uuid)),
                (&aitems[1].media_item_uuid, Some(&aitems[1].item_uuid)),
                (&a4, None),
            ],
        )
        .unwrap();
    // Bob: remove track 0, add one of his own (track 9) after track 1, rename.
    let blib = bob.read();
    let bitems = blib.playlist(&bob_native).unwrap().items.clone();
    bob.lib
        .native_set_items(
            &bob_native,
            &[
                (&bitems[1].media_item_uuid, Some(&bitems[1].item_uuid)),
                (&b9, None),
                (&bitems[2].media_item_uuid, Some(&bitems[2].item_uuid)),
            ],
        )
        .unwrap();
    bob.lib
        .native_rename(&bob_native, "Friday Set (Bob)")
        .unwrap();

    // Bob has djay open: his edits are read and shared, but nothing is written.
    bob.probe.set(true);
    let rb = bob.sync().await;
    // Bob's own edits are already in his djay: shared, nothing to write.
    assert_eq!(report_for(&rb, pid).status, PlaylistStatus::UpToDate);
    assert_eq!(report_for(&rb, pid).pending_ops, 0);
    let ra = alice.sync().await;
    let _ = ra;
    let rb = bob.sync().await;
    assert_eq!(
        report_for(&rb, pid).status,
        PlaylistStatus::WaitingForDjay,
        "no write while djay runs"
    );
    bob.probe.set(false);
    let ra = alice.sync().await;
    let rb = bob.sync().await;
    // Track 9 is Bob's own file: Alice does not have it, so it is missing there
    // until audio is shared; Track 4 is Alice's and missing at Bob's.
    let canonical = alice.client.snapshot(pid).await.unwrap().state;
    let titles: Vec<String> = canonical
        .entries
        .iter()
        .map(|e| canonical.tracks[&e.track_id].title.clone())
        .collect();
    assert_eq!(
        titles,
        vec![
            "Synthetic Tone 2",
            "Synthetic Tone 1",
            "Synthetic Tone 4",
            "Synthetic Tone 9"
        ],
        "both sides' edits survive; remove applied; head move kept"
    );
    assert_eq!(canonical.name, "Friday Set (Bob)");
    assert_eq!(
        report_for(&ra, pid).status,
        PlaylistStatus::MissingFiles { count: 1 }
    );
    assert_eq!(
        report_for(&rb, pid).status,
        PlaylistStatus::MissingFiles { count: 1 }
    );
    assert_eq!(
        alice.native_titles(&shared_native),
        vec!["Synthetic Tone 2", "Synthetic Tone 1", "Synthetic Tone 4"]
    );
    assert_eq!(
        bob.native_titles(&bob_native),
        vec!["Synthetic Tone 2", "Synthetic Tone 1", "Synthetic Tone 9"]
    );
    let alib = alice.read();
    assert_eq!(
        alib.playlist(&shared_native).unwrap().name,
        "Friday Set (Bob)"
    );
    assert_eq!(
        alib.playlist(&alice_private).unwrap().items.len(),
        1,
        "Alice's private playlist untouched"
    );

    // ---- Idle cycles do not echo self-written changes
    let rev_before = alice.client.snapshot(pid).await.unwrap().state.revision;
    for _ in 0..2 {
        let ra = alice.sync().await;
        let rb = bob.sync().await;
        assert_eq!(report_for(&ra, pid).pending_ops, 0);
        assert_eq!(report_for(&rb, pid).pending_ops, 0);
    }
    assert_eq!(
        alice.client.snapshot(pid).await.unwrap().state.revision,
        rev_before,
        "no echo revisions"
    );

    // ---- Server outage: local edits are kept and delivered later
    server.abort();
    let _ = server.await;
    let alib = alice.read();
    let aitems = alib.playlist(&shared_native).unwrap().items.clone();
    alice
        .lib
        .native_set_items(
            &shared_native,
            &[
                (&aitems[1].media_item_uuid, Some(&aitems[1].item_uuid)),
                (&aitems[0].media_item_uuid, Some(&aitems[0].item_uuid)),
                (&aitems[2].media_item_uuid, Some(&aitems[2].item_uuid)),
            ],
        )
        .unwrap();
    let ra = alice.sync().await;
    assert!(!ra.online);
    assert_eq!(report_for(&ra, pid).status, PlaylistStatus::Offline);
    assert!(report_for(&ra, pid).pending_ops > 0, "edit queued durably");
    // Alice's djay still has her own order (nothing lost locally).
    assert_eq!(alice.native_titles(&shared_native)[0], "Synthetic Tone 1");
    let (_base2, server2) = start_server(&srv_dir, Some(port)).await;
    let ra = alice.sync().await;
    assert!(ra.online);
    assert_eq!(report_for(&ra, pid).pending_ops, 0);
    bob.sync().await;
    assert_eq!(
        bob.native_titles(&bob_native),
        vec!["Synthetic Tone 1", "Synthetic Tone 2", "Synthetic Tone 9"]
    );
    server2.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unverified_djay_build_stays_read_only() {
    let t = tempfile::tempdir().unwrap();
    let srv_dir = t.path().join("nas");
    let (base, server) = start_server(&srv_dir, None).await;
    let mut alice = Device::new("alice", t.path(), &base, true);
    let mut carol = Device::new("carol", t.path(), &base, false);
    let a0 = alice.add_file(0, "x", "alice");
    let (native, _) = alice.lib.add_playlist("Set", &[&a0]).unwrap();
    alice
        .client
        .bootstrap(
            &bootstrap_token(&srv_dir),
            "alice",
            "alice-password-1",
            "Mac",
        )
        .await
        .unwrap();
    let lib = alice.read();
    let pid = alice
        .engine
        .share(&lib, &native, false)
        .await
        .unwrap()
        .playlist_id;
    let inv = alice
        .client
        .create_invite(
            pid,
            &CreateInviteRequest {
                role: Role::Viewer,
                can_download: false,
                can_upload: false,
                expires_in_hours: Some(1),
                bind_username: Some("carol".into()),
            },
        )
        .await
        .unwrap();
    // Bound invitation cannot be used by someone else.
    let err = carol
        .client
        .register(&inv.code, "mallory", "mallory-password", "Mac")
        .await;
    assert!(err.is_err());
    carol
        .client
        .register(&inv.code, "carol", "carol-password-1", "Mac")
        .await
        .unwrap();
    let before = carol.read().playlists.len();
    let r = carol.sync().await;
    match &report_for(&r, pid).status {
        PlaylistStatus::MetadataSynced { reason } => assert!(reason.contains("not been validated")),
        s => panic!("expected read-only metadata sync, got {s:?}"),
    }
    assert_eq!(
        carol.read().playlists.len(),
        before,
        "nothing written into an unverified djay library"
    );
    assert!(!carol.root.join("work/backups").exists());
    // Viewer edits in djay are never pushed.
    assert_eq!(report_for(&r, pid).role, Role::Viewer);
    server.abort();
}

fn serde_json_string<T: serde::Serialize>(v: &T) -> String {
    serde_json::to_string(v).unwrap()
}

fn djaysync_media_partial_exists(dest: &Path) -> bool {
    std::fs::read_dir(dest.join(".djaysync-partial"))
        .map(|mut d| d.next().is_some())
        .unwrap_or(false)
}
