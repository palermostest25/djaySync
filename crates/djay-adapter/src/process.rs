//! Detect whether djay (or one of its helper processes) is running.
//! Detection failures are reported as errors and callers must treat them as
//! "possibly running" (fail closed).

use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessInfo {
    pub pid: u32,
    pub name: String,
    /// Executable path when known (used to reopen djay after a sync).
    pub exe: Option<PathBuf>,
}

#[derive(Debug, thiserror::Error)]
#[error("could not determine whether djay is running: {0}")]
pub struct ProbeError(pub String);

pub trait DjayProbe: Send + Sync {
    fn running(&self) -> Result<Vec<ProcessInfo>, ProbeError>;
    fn is_running(&self) -> Result<bool, ProbeError> {
        Ok(!self.running()?.is_empty())
    }
}

/// Matches executable paths/names of djay Pro and its helpers.
pub fn is_djay_process(comm: &str) -> bool {
    let lower = comm.to_ascii_lowercase();
    // Exclude ourselves (djaySync / djaysync-agent).
    if lower.contains("djaysync") {
        return false;
    }
    lower.contains("djay pro.app/")
        || lower.ends_with("/djay pro")
        || lower == "djay pro"
        || lower.contains("djay.app/")
        || lower.ends_with("djay pro.exe")
        || lower.ends_with("djay.exe")
        || lower == "djay"
}

/// Uses the platform process list (sysinfo: macOS, Windows, Linux).
pub struct SystemProbe;

impl DjayProbe for SystemProbe {
    fn running(&self) -> Result<Vec<ProcessInfo>, ProbeError> {
        use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};
        let mut sys = System::new();
        sys.refresh_processes_specifics(
            ProcessesToUpdate::All,
            true,
            ProcessRefreshKind::nothing().with_exe(UpdateKind::OnlyIfNotSet),
        );
        if sys.processes().is_empty() {
            return Err(ProbeError("the process list is empty".into()));
        }
        Ok(sys
            .processes()
            .iter()
            .filter_map(|(pid, p)| {
                let name = p.name().to_string_lossy().to_string();
                let exe = p.exe().map(Path::to_path_buf);
                let matches = is_djay_process(&name)
                    || exe
                        .as_ref()
                        .map(|e| is_djay_process(&e.to_string_lossy()))
                        .unwrap_or(false);
                matches.then(|| ProcessInfo {
                    pid: pid.as_u32(),
                    name,
                    exe,
                })
            })
            .collect())
    }
}

/// Ask a process to quit the way the OS's "Quit" does (SIGTERM on macOS,
/// WM_CLOSE via `taskkill` on Windows). Used only for a djay instance that
/// was launched while djaySync was writing to the library.
pub fn request_quit(pid: u32) -> bool {
    #[cfg(unix)]
    {
        Command::new("/bin/kill")
            .args(["-TERM", &pid.to_string()])
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    }
    #[cfg(windows)]
    {
        Command::new("taskkill")
            .args(["/PID", &pid.to_string()])
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    }
}

/// Force-stop a process (Windows fallback when the window ignores WM_CLOSE).
pub fn force_quit(pid: u32) -> bool {
    #[cfg(unix)]
    {
        Command::new("/bin/kill")
            .args(["-KILL", &pid.to_string()])
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    }
    #[cfg(windows)]
    {
        Command::new("taskkill")
            .args(["/F", "/PID", &pid.to_string()])
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    }
}

/// Reopen djay from the executable path recorded when it was running.
pub fn relaunch(exe: &Path) -> bool {
    #[cfg(target_os = "macos")]
    {
        // Launch the bundle through LaunchServices rather than the raw binary.
        let bundle = exe
            .ancestors()
            .find(|p| p.extension().map(|e| e == "app").unwrap_or(false))
            .unwrap_or(exe);
        Command::new("/usr/bin/open")
            .arg(bundle)
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    }
    #[cfg(not(target_os = "macos"))]
    {
        Command::new(exe).spawn().is_ok()
    }
}

/// Parse `ps -axo pid=,comm=` output (kept for diagnostics and tests).
pub fn parse_ps(text: &str) -> Vec<ProcessInfo> {
    text.lines()
        .filter_map(|l| {
            let l = l.trim_start();
            let (pid, comm) = l.split_once(char::is_whitespace)?;
            let comm = comm.trim();
            if !is_djay_process(comm) {
                return None;
            }
            Some(ProcessInfo {
                pid: pid.parse().ok()?,
                name: comm.to_string(),
                exe: Some(PathBuf::from(comm)),
            })
        })
        .collect()
}

/// Test probe with a settable state.
pub struct FakeProbe {
    pub state: std::sync::Mutex<Result<bool, String>>,
    /// Flip to running after this many calls (simulates a relaunch race).
    pub run_after_calls: std::sync::Mutex<Option<usize>>,
    calls: std::sync::atomic::AtomicUsize,
}

impl FakeProbe {
    pub fn new(running: bool) -> Self {
        Self {
            state: std::sync::Mutex::new(Ok(running)),
            run_after_calls: std::sync::Mutex::new(None),
            calls: Default::default(),
        }
    }
    pub fn set(&self, running: bool) {
        *self.state.lock().unwrap() = Ok(running);
    }
    pub fn fail(&self, msg: &str) {
        *self.state.lock().unwrap() = Err(msg.into());
    }
    pub fn launch_after(&self, calls: usize) {
        *self.run_after_calls.lock().unwrap() = Some(calls);
    }
    pub fn calls(&self) -> usize {
        self.calls.load(std::sync::atomic::Ordering::SeqCst)
    }
}

impl DjayProbe for FakeProbe {
    fn running(&self) -> Result<Vec<ProcessInfo>, ProbeError> {
        let n = self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
        if let Some(k) = *self.run_after_calls.lock().unwrap() {
            if n > k {
                return Ok(vec![ProcessInfo {
                    pid: 1,
                    name: "djay Pro".into(),
                    exe: None,
                }]);
            }
        }
        match &*self.state.lock().unwrap() {
            Ok(true) => Ok(vec![ProcessInfo {
                pid: 1,
                name: "djay Pro".into(),
                exe: None,
            }]),
            Ok(false) => Ok(vec![]),
            Err(e) => Err(ProbeError(e.clone())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn system_probe_reads_process_list() {
        assert!(SystemProbe.running().is_ok());
    }
    #[test]
    fn matches_djay_not_djaysync() {
        let ps = "  1 /sbin/launchd\n 501 /Applications/djay Pro.app/Contents/MacOS/djay Pro\n 77 /Applications/djaySync.app/Contents/MacOS/djaySync\n 78 /Applications/djaySync.app/Contents/Resources/djaysync-agent\n";
        let r = parse_ps(ps);
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].pid, 501);
    }
}
