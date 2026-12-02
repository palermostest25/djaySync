//! Production native writer and library access: the gated adapter pipeline,
//! the compatibility verdict for the detected djay build, user consent, and
//! the "hold djay while syncing" behaviour.

use djaysync_djay_adapter::compat::{Capabilities, CompatReport, CompatStatus};
use djaysync_djay_adapter::discovery::{self, AppInstall};
use djaysync_djay_adapter::process::{self, DjayProbe, SystemProbe};
use djaysync_djay_adapter::reader::{NativeLibrary, PlaylistKind};
use djaysync_djay_adapter::writer::{self, WriteError, WritePlan, CREATE_SHAPE};
use djaysync_sync_engine::{NativeWriter, WriteAvailability};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

pub const HOLD_NOTICE: &str = "Syncing your playlists — djay will open in a moment.";

#[derive(Clone, Default)]
pub struct NativeContext {
    pub library: Option<PathBuf>,
    pub app: Option<AppInstall>,
    pub report: Option<CompatReport>,
    pub write_consent: bool,
    /// Write into djay builds that are not in the compatibility registry.
    pub experimental_writes: bool,
    /// Every existing static playlist has the shape djaySync creates
    /// (or there are none yet), so creating new playlists is consistent.
    pub create_shape_ok: bool,
    pub performance_lock: bool,
    pub backup_dir: PathBuf,
    pub journal_dir: PathBuf,
    pub snapshot_dir: PathBuf,
    pub min_free_reserve: u64,
    pub backup_retention: usize,
    pub error: Option<String>,
    /// Short message shown in the UI while djay is being held.
    pub notice: Arc<Mutex<Option<String>>>,
    /// True while a write to djay's library is in progress.
    pub writing: Arc<AtomicBool>,
}

pub struct AdapterWriter {
    pub ctx: Arc<RwLock<NativeContext>>,
}

impl AdapterWriter {
    pub fn mode(&self) -> &'static str {
        let c = self.ctx.read().unwrap();
        match &c.report {
            Some(r) if r.verdict.status == CompatStatus::Verified => "verified",
            Some(r) if r.verdict.status == CompatStatus::Unverified && c.experimental_writes => {
                "experimental"
            }
            _ => "read-only",
        }
    }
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
        if !c.write_consent {
            return WriteAvailability::Disabled(
                "Writing into djay is turned off in Settings › djay Library.".into(),
            );
        }
        let caps = match rep.verdict.status {
            CompatStatus::Verified => rep.verdict.capabilities,
            CompatStatus::Unverified if c.experimental_writes => Capabilities {
                create_playlist: c.create_shape_ok,
                ..Capabilities::EXPERIMENTAL
            },
            CompatStatus::Unverified => {
                return WriteAvailability::Disabled(
                    "This djay version hasn't been tested. Turn on experimental writing in Settings › djay Library to apply changes.".into(),
                )
            }
            CompatStatus::Unsupported => {
                return WriteAvailability::Disabled(
                    rep.verdict.reasons.first().cloned().unwrap_or_else(|| "Some library records could not be read safely.".into()),
                )
            }
        };
        if !caps.any_write() {
            return WriteAvailability::Disabled(
                "This djay version is read-only in djaySync.".into(),
            );
        }
        WriteAvailability::Enabled(caps)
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
        let shape = match c
            .report
            .as_ref()
            .and_then(|r| r.verdict.matched_entry.as_ref())
        {
            Some(e) => Some(e.playlist_shape.clone()),
            None => Some(CREATE_SHAPE.iter().map(|s| s.to_string()).collect()),
        };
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
        c.writing.store(true, Ordering::SeqCst);
        // If djay is opened while we write, ask it to quit, finish, reopen it.
        let holder = Holder::start(c.notice.clone());
        let mut res = writer::apply(&env, plan, &c.snapshot_dir);
        for _ in 0..3 {
            let launched = matches!(
                res,
                Err(WriteError::DjayLaunchedDuringWrite) | Err(WriteError::DjayRunning)
            );
            if !(launched && holder.held()) {
                break;
            }
            holder.wait_until_gone(Duration::from_secs(20));
            res = writer::apply(&env, plan, &c.snapshot_dir);
        }
        let reopen = holder.stop();
        c.writing.store(false, Ordering::SeqCst);
        if let Some(exe) = reopen {
            // Give the OS a moment after the quit before reopening.
            std::thread::sleep(Duration::from_millis(500));
            if !process::relaunch(&exe) {
                tracing::warn!("could not reopen djay");
            }
        }
        *c.notice.lock().unwrap() = None;
        let out = res?;
        djaysync_djay_adapter::backup::prune(&c.backup_dir, c.backup_retention, &[out.backup.id]);
        Ok(())
    }
}

/// Watches for djay starting during a write. A newly started djay is asked
/// to quit (forced only if it ignores the request for 8 seconds), the user
/// is told djay will open shortly, and its path is remembered for reopening.
struct Holder {
    stop: Arc<AtomicBool>,
    held: Arc<Mutex<Option<PathBuf>>>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl Holder {
    fn start(notice: Arc<Mutex<Option<String>>>) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let held: Arc<Mutex<Option<PathBuf>>> = Arc::new(Mutex::new(None));
        let (s, h) = (stop.clone(), held.clone());
        let handle = std::thread::spawn(move || {
            let mut first_seen: Option<Instant> = None;
            let mut notified = false;
            while !s.load(Ordering::SeqCst) {
                if let Ok(procs) = SystemProbe.running() {
                    if procs.is_empty() {
                        first_seen = None;
                    }
                    for p in procs {
                        let since = *first_seen.get_or_insert_with(Instant::now);
                        {
                            let mut g = h.lock().unwrap();
                            if g.is_none() {
                                *g = p.exe.clone().or_else(|| Some(PathBuf::from(&p.name)));
                            }
                        }
                        *notice.lock().unwrap() = Some(HOLD_NOTICE.into());
                        if !notified {
                            notified = true;
                            crate::desktop_notify::user("djaySync", HOLD_NOTICE);
                        }
                        if since.elapsed() > Duration::from_secs(8) {
                            process::force_quit(p.pid);
                        } else {
                            process::request_quit(p.pid);
                        }
                    }
                }
                std::thread::sleep(Duration::from_millis(150));
            }
        });
        Self {
            stop,
            held,
            handle: Some(handle),
        }
    }

    fn held(&self) -> bool {
        self.held.lock().unwrap().is_some()
    }

    fn wait_until_gone(&self, max: Duration) {
        let t = Instant::now();
        while t.elapsed() < max {
            if matches!(SystemProbe.is_running(), Ok(false)) {
                return;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    /// Stop watching; returns djay's path if it has to be reopened.
    fn stop(mut self) -> Option<PathBuf> {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
        let exe = self.held.lock().unwrap().take();
        // Only reopen a real executable path.
        exe.filter(|p| p.is_absolute())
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
        0 => Err("No djay library was found. Open djay once so it creates its library, or choose it in Settings › djay Library.".into()),
        1 => Ok(found[0].db_path.clone()),
        n => Err(format!("{n} djay libraries were found. Choose one in Settings › djay Library.")),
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
            let shape_ok = lib
                .playlists
                .iter()
                .filter(|p| matches!(p.kind, PlaylistKind::Static | PlaylistKind::Folder))
                .all(|p| {
                    p.shape
                        .iter()
                        .map(String::as_str)
                        .eq(CREATE_SHAPE.iter().copied())
                });
            let mut c = ctx.write().unwrap();
            c.library = Some(lib_path);
            c.app = app;
            c.report = Some(report);
            c.create_shape_ok = shape_ok;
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

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    /// A process named `djay` started while a write is in progress is asked
    /// to quit and remembered for reopening; the notice is shown.
    #[test]
    fn holder_quits_djay_launched_during_write_and_remembers_it() {
        let dir = tempfile::tempdir().unwrap();
        let fake = dir.path().join("djay");
        std::fs::copy("/bin/sleep", &fake).unwrap();
        let notice = Arc::new(Mutex::new(None));
        let holder = Holder::start(notice.clone());
        let mut child = std::process::Command::new(&fake).arg("30").spawn().unwrap();
        let t = Instant::now();
        let mut exited = false;
        while t.elapsed() < Duration::from_secs(10) {
            if child.try_wait().unwrap().is_some() {
                exited = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        if !exited {
            let _ = child.kill();
        }
        let _ = child.wait();
        assert!(exited, "djay launched during the write was asked to quit");
        assert!(holder.held());
        assert_eq!(notice.lock().unwrap().as_deref(), Some(HOLD_NOTICE));
        let reopen = holder.stop();
        assert_eq!(
            reopen.as_deref().map(|p| p.file_name().unwrap().to_owned()),
            Some("djay".into())
        );
    }
}
