//! djay library adapter.
//!
//! * [`tsaf`] — strict, bounded codec for djay's value serialisation.
//! * [`db`] — read-only access and consistent online-backup snapshots.
//! * [`reader`] — native playlists/tracks from a snapshot.
//! * [`compat`] — compatibility registry; unknown builds are read-only.
//! * [`writer`] — fail-closed write pipeline (backup, journal, transaction,
//!   differential verification). Disabled unless the registry enables it.
//! * [`discovery`], [`process`], [`backup`] — supporting pieces.

pub mod backup;
pub mod compat;
pub mod db;
pub mod discovery;
pub mod model;
pub mod process;
pub mod reader;
#[cfg(feature = "synthetic")]
pub mod synthetic;
pub mod tsaf;
pub mod writer;

use std::path::Path;

/// Gather everything needed for a compatibility verdict and a redacted report.
pub fn inspect(
    live_db: &Path,
    snapshot_dir: &Path,
    app: Option<&discovery::AppInstall>,
) -> Result<(reader::NativeLibrary, compat::CompatReport), db::DbError> {
    let snap = db::Snapshot::take(live_db, snapshot_dir)?;
    let conn = snap.conn();
    db::check_yap_layout(conn)?;
    let fp = db::schema_fingerprint(conn)?;
    let counts = db::collection_counts(conn)?;
    let lib = reader::read_library(conn)?;
    let structures_decoded = lib
        .stats
        .decode_failures
        .get(model::COLL_PLAYLISTS)
        .copied()
        .unwrap_or(0)
        == 0
        && lib
            .stats
            .decode_failures
            .get(model::COLL_PLAYLIST_ITEMS)
            .copied()
            .unwrap_or(0)
            == 0;
    let env = compat::DetectedEnv {
        app_version: app.and_then(|a| a.version.clone()),
        app_build: app.and_then(|a| a.build.clone()),
        os: std::env::consts::OS.replace("macos", "macos"),
        os_version: None,
        schema_fingerprint: Some(fp),
        structures_decoded,
    };
    let verdict = compat::evaluate(&compat::Registry::builtin(), &env);
    let mut shapes: std::collections::BTreeMap<Vec<String>, usize> = Default::default();
    for p in &lib.playlists {
        *shapes.entry(p.shape.clone()).or_default() += 1;
    }
    let report = compat::CompatReport {
        djaysync_version: env!("CARGO_PKG_VERSION").into(),
        env,
        verdict,
        collection_counts: counts,
        playlist_shapes: shapes.into_iter().collect(),
        decode_failures: lib.stats.decode_failures.clone(),
        non_canonical: lib.stats.non_canonical.clone(),
    };
    Ok((lib, report))
}
