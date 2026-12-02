//! Detect whether djay (or one of its helper processes) is running.
//! Detection failures are reported as errors and callers must treat them as
//! "possibly running" (fail closed).

use std::process::Command;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessInfo {
    pub pid: u32,
    pub name: String,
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

/// Uses the platform process list.
pub struct SystemProbe;

impl DjayProbe for SystemProbe {
    #[cfg(unix)]
    fn running(&self) -> Result<Vec<ProcessInfo>, ProbeError> {
        let out = Command::new("/bin/ps")
            .args(["-axo", "pid=,comm="])
            .output()
            .map_err(|e| ProbeError(e.to_string()))?;
        if !out.status.success() {
            return Err(ProbeError(format!("ps exited with {}", out.status)));
        }
        let text = String::from_utf8_lossy(&out.stdout);
        Ok(parse_ps(&text))
    }

    #[cfg(windows)]
    fn running(&self) -> Result<Vec<ProcessInfo>, ProbeError> {
        let out = Command::new("tasklist")
            .args(["/fo", "csv", "/nh"])
            .output()
            .map_err(|e| ProbeError(e.to_string()))?;
        if !out.status.success() {
            return Err(ProbeError(format!("tasklist exited with {}", out.status)));
        }
        let text = String::from_utf8_lossy(&out.stdout);
        Ok(text
            .lines()
            .filter_map(|l| {
                let cols: Vec<&str> = l.split("\",\"").map(|c| c.trim_matches('"')).collect();
                let name = cols.first()?.to_string();
                let pid = cols.get(1)?.parse().ok()?;
                is_djay_process(&name).then_some(ProcessInfo { pid, name })
            })
            .collect())
    }
}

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
                }]);
            }
        }
        match &*self.state.lock().unwrap() {
            Ok(true) => Ok(vec![ProcessInfo {
                pid: 1,
                name: "djay Pro".into(),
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
    fn matches_djay_not_djaysync() {
        let ps = "  1 /sbin/launchd\n 501 /Applications/djay Pro.app/Contents/MacOS/djay Pro\n 77 /Applications/djaySync.app/Contents/MacOS/djaySync\n 78 /Applications/djaySync.app/Contents/Resources/djaysync-agent\n";
        let r = parse_ps(ps);
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].pid, 501);
    }
}
