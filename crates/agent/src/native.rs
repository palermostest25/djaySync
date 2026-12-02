//! Production native writer and library access: the gated adapter pipeline,
//! the compatibility verdict for the detected djay build, and user consent.

use djaysync_djay_adapter::compat::{CompatReport, CompatStatus};
use djaysync_djay_adapter::discovery::{self, AppInstall};
use djaysync_djay_adapter::process::{DjayProbe, SystemProbe};
use djaysync_djay_adapter::reader::NativeLibrary;
use djaysync_djay_adapter::writer::{self, WriteError, WritePlan};
use djaysync_sync_engine::{NativeWriter, WriteAvailability};
use std::path::PathBuf;
use std::sync::{Arc, RwLock};

#[derive(Debug, Clone, Default)]
pub struct NativeContext {
    pub library: Option<PathBuf>,
    pub app: Option<AppInstall>,
    pub report: Option<CompatReport>,
    pub write_consent: bool,
    pub performance_lock: bool,
    pub backup_dir: PathBuf,
    pub journal_dir: PathBuf,
    pub snapshot_dir: PathBuf,
    pub min_free_reserve: u64,
    pub backup_retention: usize,
    pub error: Option<String>,
}

pub struct AdapterWriter {
    pub ctx: Arc<RwLock<NativeContext>>,
}

impl NativeWriter for AdapterWriter {
    fn availability(&self) -> WriteAvailability {
        let c = self.ctx.read().unwrap();
        if c.performance_lock {
            return WriteAvailability::Disabled(
                "Performance lock is on; changes will be applied after your set.".into(),
            );
        }
        let Some(rep) = &c.report else {
            return WriteAvailability::Disabled(
                c.error
                    .clone()
                    .unwrap_or_else(|| "The djay library has not been located.".into()),
            );
        };
        if rep.verdict.status != CompatStatus::Verified || !rep.verdict.capabilities.any_write() {
            return WriteAvailability::Disabled(
                rep.verdict
                    .reasons
                    .first()
                    .cloned()
                    .unwrap_or_else(|| "This djay version is read-only in djaySync.".into()),
            );
        }
        if !c.write_consent {
            return WriteAvailability::Disabled(
                "Writing into djay is turned off in Settings › Library.".into(),
            );
        }
        WriteAvailability::Enabled(rep.verdict.capabilities)
    }

    fn apply(&self, plan: &WritePlan) -> Result<(), WriteError> {
        let c = self.ctx.read().unwrap().clone();
        let WriteAvailability::Enabled(caps) = self.availability() else {
            return Err(WriteError::Blocked("writes are disabled".into()));
        };
        let live = c
            .library
            .clone()
            .ok_or_else(|| WriteError::Blocked("no library".into()))?;
        let shape = c
            .report
            .as_ref()
            .and_then(|r| r.verdict.matched_entry.as_ref())
            .map(|e| e.playlist_shape.clone());
        let env = writer::WriteEnv {
            live: &live,
            capabilities: caps,
            validated_shape: shape,
            probe: &SystemProbe,
            backup_dir: &c.backup_dir,
            journal_dir: &c.journal_dir,
            min_free_reserve: c.min_free_reserve,
            app_version: c.app.as_ref().and_then(|a| a.version.clone()),
        };
        let out = writer::apply(&env, plan, &c.snapshot_dir)?;
        // Retention, never touching the backup just made.
        djaysync_djay_adapter::backup::prune(&c.backup_dir, c.backup_retention, &[out.backup.id]);
        Ok(())
    }
}

/// Resolve which library to use. Never guesses between several.
pub fn resolve_library(selected: Option<&PathBuf>) -> Result<PathBuf, String> {
    if let Some(p) = selected {
        return Ok(p.clone());
    }
    let home = djaysync_platform::paths::home_dir().ok_or("home folder unknown")?;
    let found: Vec<_> = discovery::find_libraries(&home)
        .into_iter()
        .filter(|l| l.exists)
        .collect();
    match found.len() {
        0 => Err("No djay library was found. Choose it in Settings › Library.".into()),
        1 => Ok(found[0].db_path.clone()),
        n => Err(format!(
            "{n} djay libraries were found. Choose one in Settings › Library."
        )),
    }
}

/// Read the library through a consistent snapshot and refresh the verdict.
pub fn refresh(
    ctx: &Arc<RwLock<NativeContext>>,
    selected: Option<&PathBuf>,
) -> Option<NativeLibrary> {
    let lib_path = match resolve_library(selected) {
        Ok(p) => p,
        Err(e) => {
            let mut c = ctx.write().unwrap();
            c.library = None;
            c.report = None;
            c.error = Some(e);
            return None;
        }
    };
    let home = djaysync_platform::paths::home_dir().unwrap_or_default();
    let app = discovery::detect_apps(&home).into_iter().next();
    let snap_dir = ctx.read().unwrap().snapshot_dir.clone();
    match djaysync_djay_adapter::inspect(&lib_path, &snap_dir, app.as_ref()) {
        Ok((lib, report)) => {
            let mut c = ctx.write().unwrap();
            c.library = Some(lib_path);
            c.app = app;
            c.report = Some(report);
            c.error = None;
            Some(lib)
        }
        Err(e) => {
            let mut c = ctx.write().unwrap();
            c.library = Some(lib_path);
            c.report = None;
            c.error = Some(format!("The djay library could not be read: {e}"));
            None
        }
    }
}

/// Probe djay; failure counts as running (fail closed).
pub fn djay_running() -> bool {
    SystemProbe.is_running().unwrap_or(true)
}
