//! Unix only: the write pipeline needs a free-space probe and `flock`, and
//! there is no Windows writer (see apps/windows/README.md).
#![cfg(unix)]
//! Write-pipeline safety tests against **synthetic** libraries. These prove
//! the pipeline's gates and rollback behaviour, not djay compatibility.

use djaysync_djay_adapter::backup;
use djaysync_djay_adapter::compat::Capabilities;
use djaysync_djay_adapter::db;
use djaysync_djay_adapter::process::FakeProbe;
use djaysync_djay_adapter::reader::{self, NativeItem};
use djaysync_djay_adapter::synthetic::SyntheticLibrary;
use djaysync_djay_adapter::writer::{self, *};
use std::path::{Path, PathBuf};

struct Env {
    _dir: tempfile::TempDir,
    lib: SyntheticLibrary,
    backups: PathBuf,
    journal: PathBuf,
    snaps: PathBuf,
    keys: Vec<String>,
    pl_a: String,
    pl_b: String,
}

fn setup(wal: bool) -> Env {
    let dir = tempfile::tempdir().unwrap();
    let libdir = dir.path().join("lib");
    std::fs::create_dir_all(&libdir).unwrap();
    let lib = SyntheticLibrary::create(&libdir, wal).unwrap();
    let mut keys = vec![];
    for n in 0..6 {
        let t = lib.track(n, "alice", format!("/Music/Synthetic/tone-{n}.wav"));
        lib.add_track(&t).unwrap();
        keys.push(t.key);
    }
    let stream = lib.track(99, "alice", "beatport:track:24508685");
    lib.add_track(&stream).unwrap();
    let (pl_a, _) = lib
        .add_playlist("Shared Set", &[&keys[0], &keys[1], &keys[2]])
        .unwrap();
    let (pl_b, _) = lib
        .add_playlist("Private — never touch", &[&keys[3], &keys[4]])
        .unwrap();
    Env {
        backups: dir.path().join("backups"),
        journal: dir.path().join("journal"),
        snaps: dir.path().join("snaps"),
        _dir: dir,
        lib,
        keys,
        pl_a,
        pl_b,
    }
}

fn all_caps() -> Capabilities {
    Capabilities {
        read_playlists: true,
        create_playlist: true,
        write_membership: true,
        rename_playlist: true,
        ..Default::default()
    }
}

fn wenv<'a>(e: &'a Env, probe: &'a FakeProbe, caps: Capabilities) -> WriteEnv<'a> {
    WriteEnv {
        live: &e.lib.db_path,
        capabilities: caps,
        validated_shape: Some(CREATE_SHAPE.iter().map(|s| s.to_string()).collect()),
        probe,
        backup_dir: &e.backups,
        journal_dir: &e.journal,
        min_free_reserve: 0,
        app_version: None,
    }
}

fn read(e: &Env) -> reader::NativeLibrary {
    let s = db::Snapshot::take(&e.lib.db_path, &e.snaps).unwrap();
    reader::read_library(s.conn()).unwrap()
}

fn file_digest(p: &Path) -> String {
    // Logical digest through a fresh snapshot (WAL-safe).
    let snapdir = p.parent().unwrap().join("digest-snaps");
    let s = db::Snapshot::take(p, &snapdir).unwrap();
    let mut stmt = s
        .conn()
        .prepare("SELECT collection, key, hex(data) FROM database2 ORDER BY collection, key")
        .unwrap();
    let rows: Vec<String> = stmt
        .query_map([], |r| {
            Ok(format!(
                "{}|{}|{}",
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?
            ))
        })
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    let rel: Vec<String> = s
        .conn()
        .prepare("SELECT name, src, hex(dst) FROM relationship_relationship ORDER BY rowid")
        .unwrap()
        .query_map([], |r| {
            Ok(format!(
                "{}{}{}",
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, String>(2)?
            ))
        })
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    format!("{}#{}", rows.join("\n"), rel.join(","))
}

fn set_items_plan(e: &Env, items: Vec<NativeItem>) -> WritePlan {
    let lib = read(e);
    let p = lib.playlist(&e.pl_a).unwrap();
    WritePlan {
        changes: vec![NativeChange::SetItems {
            uuid: e.pl_a.clone(),
            items,
        }],
        preconditions: vec![Precondition {
            playlist_uuid: e.pl_a.clone(),
            content_hash: Some(p.content_hash.clone()),
        }],
    }
}

fn reorder_add_remove(e: &Env) -> Vec<NativeItem> {
    let lib = read(e);
    let cur = &lib.playlist(&e.pl_a).unwrap().items;
    // reverse, drop the middle one, append a new occurrence of key[5]
    vec![
        cur[2].clone(),
        cur[0].clone(),
        NativeItem {
            item_uuid: "NEW-ITEM-0001".into(),
            media_item_uuid: e.keys[5].clone(),
        },
    ]
}

#[test]
fn reader_lists_playlists_and_tracks() {
    let e = setup(false);
    let lib = read(&e);
    let a = lib.playlist(&e.pl_a).unwrap();
    assert!(a.is_shareable() && a.canonical);
    assert_eq!(a.items.len(), 3);
    assert_eq!(a.name, "Shared Set");
    let root = lib.playlist("mediaItemPlaylist-root").unwrap();
    assert_eq!(root.kind, reader::PlaylistKind::Root);
    let t = &lib.tracks[&e.keys[0]];
    assert_eq!(
        t.local_path.as_deref(),
        Some(Path::new("/Music/Synthetic/tone-0.wav"))
    );
    assert!(lib
        .tracks
        .values()
        .any(|t| t.provider == Some(("beatport".into(), "24508685".into()))));
}

#[test]
fn default_capabilities_block_all_writes() {
    let e = setup(false);
    let probe = FakeProbe::new(false);
    let before = file_digest(&e.lib.db_path);
    let plan = set_items_plan(&e, reorder_add_remove(&e));
    let r = writer::apply(&wenv(&e, &probe, Capabilities::READ_ONLY), &plan, &e.snaps);
    assert!(matches!(r, Err(WriteError::Blocked(_))), "{r:?}");
    assert_eq!(before, file_digest(&e.lib.db_path));
    assert!(
        !e.backups.exists(),
        "no backup or write attempted when blocked"
    );
}

#[test]
fn set_items_reorders_adds_removes_and_leaves_everything_else_alone() {
    for wal in [false, true] {
        let e = setup(wal);
        let probe = FakeProbe::new(false);
        let lib0 = read(&e);
        let b_before = lib0.playlist(&e.pl_b).unwrap().clone();
        let items = reorder_add_remove(&e);
        let plan = set_items_plan(&e, items.clone());
        let out = writer::apply(&wenv(&e, &probe, all_caps()), &plan, &e.snaps).unwrap();
        let lib = read(&e);
        assert_eq!(lib.playlist(&e.pl_a).unwrap().items, items);
        assert_eq!(
            lib.playlist(&e.pl_b).unwrap(),
            &b_before,
            "unrelated playlist unchanged"
        );
        // Removed item row is gone, unrelated history row intact.
        let s = db::Snapshot::take(&e.lib.db_path, &e.snaps).unwrap();
        let n: i64 = s
            .conn()
            .query_row(
                "SELECT COUNT(*) FROM database2 WHERE collection='mediaItemPlaylistItems'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(n, 5);
        let note: String = s
            .conn()
            .query_row("SELECT note FROM historyUnrelated", [], |r| r.get(0))
            .unwrap();
        assert!(note.starts_with("private history"));
        let snap: i64 = s
            .conn()
            .query_row(
                "SELECT data FROM yap2 WHERE extension='' AND key='snapshot'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(snap, 2);
        // Membership view page follows the new order.
        let page: Vec<u8> = s
            .conn()
            .query_row(
                "SELECT data FROM view_mediaItemPlaylistView_page WHERE \"group\"=?1",
                [&e.pl_a],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(page.len(), 24);
        // Backup exists, verifies, and the journal is verified.
        let bks = backup::list_backups(&e.backups);
        assert_eq!(bks.len(), 1);
        backup::verify(&e.backups, &bks[0]).unwrap();
        let j = writer::load_journals(&e.journal);
        assert_eq!(j.len(), 1);
        assert_eq!(j[0].state, JournalState::Verified);
        assert_eq!(out.post_hashes.len(), 1);
        assert_eq!(db::integrity_check(s.conn()).unwrap(), "ok");
    }
}

#[test]
fn create_and_rename_playlist() {
    let e = setup(true);
    let probe = FakeProbe::new(false);
    let new_uuid = "0F0E0D0C-0000-4000-8000-000000000001".to_string();
    let items = vec![
        NativeItem {
            item_uuid: "NEW-A".into(),
            media_item_uuid: e.keys[1].clone(),
        },
        NativeItem {
            item_uuid: "NEW-B".into(),
            media_item_uuid: e.keys[1].clone(),
        },
    ];
    let plan = WritePlan {
        changes: vec![NativeChange::CreatePlaylist {
            uuid: new_uuid.clone(),
            name: "Bob's copy — 共有".into(),
            items: items.clone(),
        }],
        preconditions: vec![Precondition {
            playlist_uuid: new_uuid.clone(),
            content_hash: None,
        }],
    };
    writer::apply(&wenv(&e, &probe, all_caps()), &plan, &e.snaps).unwrap();
    let lib = read(&e);
    let p = lib.playlist(&new_uuid).unwrap();
    assert_eq!(
        p.items, items,
        "repeated track kept as two distinct entries"
    );
    assert_eq!(p.name, "Bob's copy — 共有");
    assert!(p.is_shareable());

    let plan = WritePlan {
        changes: vec![NativeChange::Rename {
            uuid: new_uuid.clone(),
            name: "Renamed".into(),
        }],
        preconditions: vec![Precondition {
            playlist_uuid: new_uuid.clone(),
            content_hash: Some(p.content_hash.clone()),
        }],
    };
    writer::apply(&wenv(&e, &probe, all_caps()), &plan, &e.snaps).unwrap();
    assert_eq!(read(&e).playlist(&new_uuid).unwrap().name, "Renamed");
    // Creating it twice fails the precondition.
    let plan = WritePlan {
        changes: vec![NativeChange::CreatePlaylist {
            uuid: new_uuid.clone(),
            name: "x".into(),
            items: vec![],
        }],
        preconditions: vec![Precondition {
            playlist_uuid: new_uuid.clone(),
            content_hash: None,
        }],
    };
    assert!(matches!(
        writer::apply(&wenv(&e, &probe, all_caps()), &plan, &e.snaps),
        Err(WriteError::Precondition(_))
    ));
}

#[test]
fn running_djay_or_probe_failure_blocks_writes() {
    let e = setup(false);
    let before = file_digest(&e.lib.db_path);
    let plan = set_items_plan(&e, reorder_add_remove(&e));
    let probe = FakeProbe::new(true);
    assert!(matches!(
        writer::apply(&wenv(&e, &probe, all_caps()), &plan, &e.snaps),
        Err(WriteError::DjayRunning)
    ));
    let probe = FakeProbe::new(false);
    probe.fail("ps unavailable");
    assert!(matches!(
        writer::apply(&wenv(&e, &probe, all_caps()), &plan, &e.snaps),
        Err(WriteError::Probe(_))
    ));
    assert_eq!(before, file_digest(&e.lib.db_path));
}

#[test]
fn relaunch_during_write_rolls_back() {
    let e = setup(true);
    let before = file_digest(&e.lib.db_path);
    let plan = set_items_plan(&e, reorder_add_remove(&e));
    // apply() probes twice before taking the write lock, then once after
    // BEGIN IMMEDIATE and once right before COMMIT. A launch observed at any
    // of these points must abort without changes.
    for k in 0..4 {
        let probe = FakeProbe::new(false);
        probe.launch_after(k);
        let r = writer::apply(&wenv(&e, &probe, all_caps()), &plan, &e.snaps);
        assert!(r.is_err(), "launch after {k} probes must abort");
        assert_eq!(
            before,
            file_digest(&e.lib.db_path),
            "no change after abort at probe {k}"
        );
    }
    // Journal records are aborted, never uncertain.
    assert!(writer::uncertain_journals(&e.journal).is_empty());
}

#[test]
fn unsent_native_edit_fails_precondition_without_change() {
    let e = setup(false);
    let probe = FakeProbe::new(false);
    let plan = set_items_plan(&e, reorder_add_remove(&e));
    // User edits the playlist in "djay" after planning.
    e.lib.native_rename(&e.pl_a, "Edited in djay").unwrap();
    let before = file_digest(&e.lib.db_path);
    let r = writer::apply(&wenv(&e, &probe, all_caps()), &plan, &e.snaps);
    assert!(matches!(r, Err(WriteError::Precondition(_))), "{r:?}");
    assert_eq!(before, file_digest(&e.lib.db_path));
}

#[test]
fn insufficient_backup_space_refuses_write() {
    let e = setup(false);
    let probe = FakeProbe::new(false);
    let before = file_digest(&e.lib.db_path);
    let plan = set_items_plan(&e, reorder_add_remove(&e));
    let mut env = wenv(&e, &probe, all_caps());
    env.min_free_reserve = u64::MAX / 4;
    let r = writer::apply(&env, &plan, &e.snaps);
    assert!(
        matches!(
            r,
            Err(WriteError::Backup(
                backup::BackupError::InsufficientSpace { .. }
            ))
        ),
        "{r:?}"
    );
    assert_eq!(before, file_digest(&e.lib.db_path));
}

#[test]
fn unknown_track_reference_is_refused() {
    let e = setup(false);
    let probe = FakeProbe::new(false);
    let plan = set_items_plan(
        &e,
        vec![NativeItem {
            item_uuid: "X1".into(),
            media_item_uuid: "f".repeat(32),
        }],
    );
    assert!(matches!(
        writer::apply(&wenv(&e, &probe, all_caps()), &plan, &e.snaps),
        Err(WriteError::Unsupported(_))
    ));
}

#[test]
fn crash_recovery_classifies_without_replaying() {
    let e = setup(false);
    let probe = FakeProbe::new(false);
    let items = reorder_add_remove(&e);
    let plan = set_items_plan(&e, items.clone());
    let pre_hash = plan.preconditions[0].content_hash.clone();
    let post_hash = reader::content_hash("Shared Set", &items);
    std::fs::create_dir_all(&e.journal).unwrap();

    // 1. Crash after journal intent, before commit: state == pre -> aborted.
    let rec = JournalRecord {
        id: "1-a".into(),
        state: JournalState::Intent,
        plan: plan.clone(),
        post_hashes: [(e.pl_a.clone(), post_hash.clone())].into(),
        backup_id: None,
        note: None,
    };
    backup::write_json_atomic(&e.journal.join("write-1-a.json"), &rec).unwrap();
    let r = writer::recover(&e.lib.db_path, &e.journal, &e.snaps).unwrap();
    assert_eq!(r[0].resolved_as, JournalState::Aborted);

    // 2. Crash after commit, before journal update: state == post -> verified.
    writer::apply(&wenv(&e, &probe, all_caps()), &plan, &e.snaps).unwrap();
    let mut rec2 = rec.clone();
    rec2.id = "2-b".into();
    backup::write_json_atomic(&e.journal.join("write-2-b.json"), &rec2).unwrap();
    let r = writer::recover(&e.lib.db_path, &e.journal, &e.snaps).unwrap();
    assert_eq!(r[0].resolved_as, JournalState::Verified);

    // 3. Neither -> uncertain, and further writes are refused.
    let mut rec3 = rec.clone();
    rec3.id = "3-c".into();
    rec3.plan.preconditions[0].content_hash = pre_hash.map(|h| format!("{h}x"));
    rec3.post_hashes = [(e.pl_a.clone(), "nope".into())].into();
    backup::write_json_atomic(&e.journal.join("write-3-c.json"), &rec3).unwrap();
    let r = writer::recover(&e.lib.db_path, &e.journal, &e.snaps).unwrap();
    assert_eq!(r[0].resolved_as, JournalState::Uncertain);
    let plan2 = set_items_plan(&e, read(&e).playlist(&e.pl_a).unwrap().items.clone());
    assert!(matches!(
        writer::apply(&wenv(&e, &probe, all_caps()), &plan2, &e.snaps),
        Err(WriteError::RecoveryRequired(_))
    ));
}

#[test]
fn snapshot_sees_committed_wal_frames_without_checkpointing() {
    let e = setup(true);
    // Keep the creating connection open with un-checkpointed WAL content.
    e.lib.native_rename(&e.pl_a, "Changed in WAL").unwrap();
    let mut wal = e.lib.db_path.as_os_str().to_owned();
    wal.push("-wal");
    let wal_len = std::fs::metadata(Path::new(&wal)).unwrap().len();
    assert!(wal_len > 0);
    assert_eq!(read(&e).playlist(&e.pl_a).unwrap().name, "Changed in WAL");
    assert!(
        std::fs::metadata(Path::new(&wal)).unwrap().len() >= wal_len,
        "snapshot must not truncate the WAL"
    );
}

#[test]
fn corrupt_or_foreign_databases_fail_safely() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("MediaLibrary.db");
    std::fs::write(&p, b"not a database at all, definitely not").unwrap();
    assert!(matches!(
        db::Snapshot::take(&p, &d.path().join("s")),
        Err(db::DbError::NotSqlite)
    ));
    assert!(matches!(
        db::Snapshot::take(&d.path().join("missing.db"), &d.path().join("s")),
        Err(db::DbError::Missing)
    ));
    // Valid SQLite but not a YapDatabase layout.
    let p2 = d.path().join("other.db");
    rusqlite::Connection::open(&p2)
        .unwrap()
        .execute_batch("CREATE TABLE t(x)")
        .unwrap();
    let s = db::Snapshot::take(&p2, &d.path().join("s")).unwrap();
    assert!(matches!(
        reader::read_library(s.conn()),
        Err(db::DbError::Schema(_))
    ));
    #[cfg(unix)]
    {
        let link = d.path().join("link.db");
        std::os::unix::fs::symlink(&p2, &link).unwrap();
        assert!(matches!(
            db::validate_path(&link),
            Err(db::DbError::NotRegularFile)
        ));
    }
}

#[test]
fn restore_requires_closed_djay_and_takes_safety_backup() {
    let e = setup(false);
    let probe = FakeProbe::new(false);
    let original = file_digest(&e.lib.db_path);
    let plan = set_items_plan(&e, reorder_add_remove(&e));
    writer::apply(&wenv(&e, &probe, all_caps()), &plan, &e.snaps).unwrap();
    let m = backup::list_backups(&e.backups).pop().unwrap();
    let running = FakeProbe::new(true);
    assert!(backup::restore(&e.backups, &m, &e.lib.db_path, &running, 0).is_err());
    backup::restore(&e.backups, &m, &e.lib.db_path, &probe, 0).unwrap();
    assert_eq!(file_digest(&e.lib.db_path), original);
    assert_eq!(backup::list_backups(&e.backups).len(), 2);
}
