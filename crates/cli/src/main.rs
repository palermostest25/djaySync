//! `djaysync` — diagnostics for support and compatibility validation. Not
//! needed for daily use (the app and agent do everything).

use clap::{Parser, Subcommand};
use djaysync_djay_adapter::{backup, discovery, reader, synthetic::SyntheticLibrary, tsaf};
use std::path::PathBuf;

#[derive(Parser)]
#[command(
    name = "djaysync",
    version,
    about = "djaySync diagnostics (read-only unless stated)"
)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// List djay app bundles and library candidates (creates nothing).
    Discover,
    /// Redacted compatibility report for a library: versions, schema
    /// fingerprint, counts, shapes, capability verdict. No names or paths.
    Report {
        #[arg(long)]
        library: Option<PathBuf>,
    },
    /// List playlists of a library (names are printed locally only).
    Playlists {
        #[arg(long)]
        library: PathBuf,
    },
    /// Decode one database2 row with the strict TSAF codec (local debugging).
    Decode {
        #[arg(long)]
        library: PathBuf,
        #[arg(long)]
        collection: String,
        #[arg(long)]
        key: String,
    },
    /// Verify the checksums of djay library backups made by djaySync.
    VerifyBackups { dir: PathBuf },
    /// Create a SYNTHETIC djay-like library for testing (never a real one).
    MakeFixture { dir: PathBuf },
}

fn snapshot_dir() -> PathBuf {
    djaysync_platform::AppPaths::standard()
        .map(|p| p.snapshot_dir())
        .unwrap_or_else(std::env::temp_dir)
}

fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    let home = djaysync_platform::paths::home_dir().unwrap_or_default();
    match cli.cmd {
        Cmd::Discover => {
            let v = serde_json::json!({
                "apps": discovery::detect_apps(&home),
                "libraries": discovery::find_libraries(&home),
            });
            println!("{}", serde_json::to_string_pretty(&v)?);
        }
        Cmd::Report { library } => {
            let lib = match library {
                Some(l) => l,
                None => {
                    let found: Vec<_> = discovery::find_libraries(&home)
                        .into_iter()
                        .filter(|l| l.exists)
                        .collect();
                    anyhow::ensure!(
                        found.len() == 1,
                        "{} libraries found; pass --library",
                        found.len()
                    );
                    found[0].db_path.clone()
                }
            };
            let app = discovery::detect_apps(&home).into_iter().next();
            let (_, report) = djaysync_djay_adapter::inspect(&lib, &snapshot_dir(), app.as_ref())?;
            println!("{}", serde_json::to_string_pretty(&report)?);
        }
        Cmd::Playlists { library } => {
            let snap = djaysync_djay_adapter::db::Snapshot::take(&library, &snapshot_dir())?;
            let lib = reader::read_library(snap.conn())?;
            for p in &lib.playlists {
                println!(
                    "{}\t{}\t{} entries\t{:?}{}",
                    p.uuid,
                    p.name,
                    p.items.len(),
                    p.kind,
                    if p.canonical { "" } else { "\tnon-canonical" }
                );
            }
            eprintln!("decode failures: {:?}", lib.stats.decode_failures);
        }
        Cmd::Decode {
            library,
            collection,
            key,
        } => {
            let snap = djaysync_djay_adapter::db::Snapshot::take(&library, &snapshot_dir())?;
            let data: Vec<u8> = snap.conn().query_row(
                "SELECT data FROM database2 WHERE collection = ?1 AND key = ?2",
                [&collection, &key],
                |r| r.get(0),
            )?;
            match tsaf::decode_canonical(&data) {
                Ok(d) => println!("{:#?}\n(canonical: re-encodes byte-identically)", d.root),
                Err(e) => println!("{e}"),
            }
        }
        Cmd::VerifyBackups { dir } => {
            for m in backup::list_backups(&dir) {
                println!(
                    "{}\t{}\t{}",
                    m.id,
                    m.size_bytes,
                    match backup::verify(&dir, &m) {
                        Ok(()) => "ok".to_string(),
                        Err(e) => e.to_string(),
                    }
                );
            }
        }
        Cmd::MakeFixture { dir } => {
            std::fs::create_dir_all(&dir)?;
            anyhow::ensure!(
                !dir.join("MediaLibrary.db").exists(),
                "refusing to overwrite an existing MediaLibrary.db"
            );
            let lib = SyntheticLibrary::create(&dir, true)?;
            let mut keys = vec![];
            for n in 0..5 {
                let t = lib.track(n, "fixture", format!("/tmp/djaysync-fixture/tone-{n}.wav"));
                lib.add_track(&t)?;
                keys.push(t.key);
            }
            let refs: Vec<&str> = keys.iter().map(String::as_str).collect();
            lib.add_playlist("Synthetic Set", &refs[..3])?;
            lib.add_playlist("Synthetic Private", &refs[3..])?;
            println!("{}", lib.db_path.display());
        }
    }
    Ok(())
}
