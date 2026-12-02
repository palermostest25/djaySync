//! Benchmark (ignored by default): snapshot + read of a large *synthetic*
//! library. Run: cargo test --release -p djaysync-djay-adapter --test bench_large -- --ignored --nocapture

use djaysync_djay_adapter::{db, reader, synthetic::SyntheticLibrary};
use std::time::Instant;

#[test]
#[ignore]
fn large_library_read() {
    let d = tempfile::tempdir().unwrap();
    let lib = SyntheticLibrary::create(d.path(), true).unwrap();
    let t0 = Instant::now();
    lib.conn.execute_batch("BEGIN").unwrap();
    let mut keys = Vec::new();
    for n in 0..10_000u64 {
        let t = lib.track(n, "bench", format!("/Music/bench/{n}.mp3"));
        lib.add_track(&t).unwrap();
        keys.push(t.key);
    }
    for p in 0..100 {
        let slice: Vec<&str> = keys[p * 100..p * 100 + 100]
            .iter()
            .map(String::as_str)
            .collect();
        lib.add_playlist(&format!("Bench {p}"), &slice).unwrap();
    }
    lib.conn.execute_batch("COMMIT").unwrap();
    let build = t0.elapsed();
    let rows: i64 = lib
        .conn
        .query_row("SELECT COUNT(*) FROM database2", [], |r| r.get(0))
        .unwrap();
    let size = std::fs::metadata(&lib.db_path).unwrap().len();
    let t1 = Instant::now();
    let snap = db::Snapshot::take(&lib.db_path, &d.path().join("snaps")).unwrap();
    let t_snap = t1.elapsed();
    let t2 = Instant::now();
    let l = reader::read_library(snap.conn()).unwrap();
    let t_read = t2.elapsed();
    assert_eq!(l.playlists.len(), 101);
    assert_eq!(l.tracks.len(), 10_000);
    println!(
        "BENCH rows={rows} db_bytes={size} build_ms={} snapshot_ms={} read_ms={}",
        build.as_millis(),
        t_snap.as_millis(),
        t_read.as_millis()
    );
}
