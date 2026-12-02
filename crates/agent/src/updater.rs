//! Self-update from GitHub Releases.
//!
//! * `check` reads `releases/latest` of the djaySync repository and compares
//!   its tag with this build's version.
//! * `install` downloads the asset for this platform, verifies its SHA-256
//!   against the release's `SHA256SUMS`, and swaps it in:
//!   - macOS: unpacks the new `djaySync.app` next to the old one and starts a
//!     small script that waits for djaySync to quit, replaces the bundle and
//!     reopens it.
//!   - Windows: the running `djaySync.exe` is renamed aside (Windows allows
//!     that), the new one is moved into place and started, and this process
//!     exits.
//!
//! Integrity: HTTPS from GitHub plus the published checksum. Builds are not
//! Developer-ID/Authenticode signed yet (see docs/MAC_SETUP.md).

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

pub const REPO: &str = "palermostest25/djaySync";

#[derive(Debug, Clone, Serialize, Default)]
pub struct UpdateInfo {
    pub current: String,
    pub latest: Option<String>,
    pub available: bool,
    pub notes: Option<String>,
    pub published_at: Option<String>,
    pub asset_name: Option<String>,
    #[serde(skip)]
    pub asset_url: Option<String>,
    #[serde(skip)]
    pub sums_url: Option<String>,
    pub size: Option<u64>,
    /// Why no update can be installed on this platform/build, if so.
    pub unsupported: Option<String>,
}

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    body: Option<String>,
    published_at: Option<String>,
    draft: bool,
    prerelease: bool,
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    name: String,
    browser_download_url: String,
    size: u64,
}

/// Asset name suffix for this platform.
pub fn platform_suffix() -> Option<&'static str> {
    if cfg!(target_os = "macos") {
        Some("-macos-universal.zip")
    } else if cfg!(all(windows, target_arch = "x86_64")) {
        Some("-windows-x64.zip")
    } else {
        None
    }
}

/// Compare dotted numeric versions ("0.10.2" > "0.9.9"). Non-numeric parts
/// (pre-release suffixes) compare as 0.
pub fn newer(latest: &str, current: &str) -> bool {
    let parse = |v: &str| -> Vec<u64> {
        v.trim_start_matches('v')
            .split(['.', '-', '+'])
            .take(3)
            .map(|p| p.parse().unwrap_or(0))
            .collect()
    };
    let (a, b) = (parse(latest), parse(current));
    for i in 0..3 {
        let (x, y) = (
            a.get(i).copied().unwrap_or(0),
            b.get(i).copied().unwrap_or(0),
        );
        if x != y {
            return x > y;
        }
    }
    false
}

fn client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .user_agent(concat!("djaySync-updater/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(std::time::Duration::from_secs(15))
        .build()
        .map_err(|e| e.to_string())
}

pub async fn check(current: &str) -> Result<UpdateInfo, String> {
    let http = client()?;
    let r = http
        .get(format!(
            "https://api.github.com/repos/{REPO}/releases/latest"
        ))
        .header("accept", "application/vnd.github+json")
        .send()
        .await
        .map_err(|_| "Couldn't reach GitHub to check for updates.".to_string())?;
    if r.status().as_u16() == 404 {
        return Ok(UpdateInfo {
            current: current.into(),
            ..Default::default()
        });
    }
    if !r.status().is_success() {
        return Err(format!(
            "GitHub answered {} while checking for updates.",
            r.status()
        ));
    }
    let rel: Release = r.json().await.map_err(|e| e.to_string())?;
    if rel.draft || rel.prerelease {
        return Ok(UpdateInfo {
            current: current.into(),
            ..Default::default()
        });
    }
    let latest = rel.tag_name.trim_start_matches('v').to_string();
    let mut info = UpdateInfo {
        current: current.into(),
        available: newer(&latest, current),
        latest: Some(latest),
        notes: rel.body.map(|b| b.chars().take(4000).collect()),
        published_at: rel.published_at,
        ..Default::default()
    };
    match platform_suffix() {
        None => {
            info.unsupported = Some("Automatic updates aren't available on this platform.".into())
        }
        Some(suffix) => match rel.assets.iter().find(|a| a.name.ends_with(suffix)) {
            Some(a) => {
                info.asset_name = Some(a.name.clone());
                info.asset_url = Some(a.browser_download_url.clone());
                info.size = Some(a.size);
            }
            None => {
                info.unsupported = Some("This release has no download for this platform.".into())
            }
        },
    }
    info.sums_url = rel
        .assets
        .iter()
        .find(|a| a.name == "SHA256SUMS")
        .map(|a| a.browser_download_url.clone());
    if info.available && info.sums_url.is_none() {
        info.unsupported =
            Some("This release has no checksum file, so it can't be installed safely.".into());
    }
    Ok(info)
}

/// Download the asset into `dir` and verify it. Returns the file path.
pub async fn download(info: &UpdateInfo, dir: &Path) -> Result<PathBuf, String> {
    use futures::StreamExt;
    use std::io::Write;
    let (Some(url), Some(name), Some(sums)) = (&info.asset_url, &info.asset_name, &info.sums_url)
    else {
        return Err(info
            .unsupported
            .clone()
            .unwrap_or_else(|| "No update to download.".into()));
    };
    if name.contains(['/', '\\']) || name.starts_with('.') {
        return Err("Unexpected file name in the release.".into());
    }
    let http = client()?;
    let sums_text = http
        .get(sums)
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .map_err(|e| e.to_string())?
        .text()
        .await
        .map_err(|e| e.to_string())?;
    let expected = sums_text
        .lines()
        .filter_map(|l| l.split_once(char::is_whitespace))
        .find(|(_, f)| f.trim().trim_start_matches('*') == name)
        .map(|(h, _)| h.trim().to_ascii_lowercase())
        .ok_or("The checksum for this download is missing.")?;
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let part = dir.join(format!("{name}.part"));
    let fin = dir.join(name);
    let resp = http
        .get(url)
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .map_err(|e| format!("Download failed: {e}"))?;
    let mut f = std::fs::File::create(&part).map_err(|e| e.to_string())?;
    let mut h = Sha256::new();
    let mut stream = resp.bytes_stream();
    let mut total: u64 = 0;
    while let Some(chunk) = stream.next().await {
        let b = chunk.map_err(|e| format!("Download interrupted: {e}"))?;
        total += b.len() as u64;
        if total > 512 * 1024 * 1024 {
            return Err("The download is unexpectedly large.".into());
        }
        h.update(&b);
        f.write_all(&b).map_err(|e| e.to_string())?;
    }
    f.sync_all().map_err(|e| e.to_string())?;
    if hex::encode(h.finalize()) != expected {
        let _ = std::fs::remove_file(&part);
        return Err("The download didn't match its checksum and was discarded.".into());
    }
    std::fs::rename(&part, &fin).map_err(|e| e.to_string())?;
    Ok(fin)
}

/// The installed app bundle (macOS) containing this executable.
#[cfg(target_os = "macos")]
fn current_bundle() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?.canonicalize().ok()?;
    exe.ancestors()
        .find(|p| p.extension().map(|e| e == "app").unwrap_or(false))
        .map(Path::to_path_buf)
}

/// Install a verified download. `ui_pid` is the macOS app's process, which
/// must quit before the bundle is replaced. On success the caller should
/// exit this process shortly afterwards.
#[cfg(target_os = "macos")]
pub fn install(zip: &Path, ui_pid: Option<u32>) -> Result<(), String> {
    use std::process::Command;
    let target = current_bundle()
        .ok_or("djaySync isn't running from an app bundle, so it can't update itself.")?;
    let parent = target.parent().ok_or("bad install location")?;
    let staging = parent.join(".djaySync-update");
    let _ = std::fs::remove_dir_all(&staging);
    std::fs::create_dir_all(&staging).map_err(|e| {
        format!("Can't write next to the app ({e}). Move djaySync to Applications and try again.")
    })?;
    let ok = Command::new("/usr/bin/ditto")
        .args(["-x", "-k"])
        .arg(zip)
        .arg(&staging)
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    let new_app = staging.join("djaySync.app");
    if !ok || !new_app.join("Contents/MacOS/djaySync").exists() {
        let _ = std::fs::remove_dir_all(&staging);
        return Err("The update couldn't be unpacked.".into());
    }
    let ok = Command::new("/usr/bin/codesign")
        .args(["--verify", "--deep", "--strict"])
        .arg(&new_app)
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if !ok {
        let _ = std::fs::remove_dir_all(&staging);
        return Err("The update's code signature is invalid.".into());
    }
    let q = |p: &Path| format!("'{}'", p.to_string_lossy().replace('\'', "'\\''"));
    let script = format!(
        "#!/bin/sh\n\
         for p in {ui} {agent}; do while kill -0 $p 2>/dev/null; do sleep 0.3; done; done\n\
         rm -rf {old}\n\
         mv {target} {old} && mv {new} {target} && rm -rf {old} {staging}\n\
         /usr/bin/xattr -dr com.apple.quarantine {target} 2>/dev/null\n\
         /usr/bin/open {target}\n",
        ui = ui_pid.map(|p| p.to_string()).unwrap_or_else(|| "0".into()),
        agent = std::process::id(),
        old = q(&parent.join(".djaySync-old.app")),
        target = q(&target),
        new = q(&new_app),
        staging = q(&staging),
    );
    let script_path = staging.join("install.sh");
    std::fs::write(&script_path, script).map_err(|e| e.to_string())?;
    Command::new("/bin/sh")
        .arg(&script_path)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|e| e.to_string())?;
    Ok(())
}

#[cfg(windows)]
pub fn install(zip: &Path, _ui_pid: Option<u32>) -> Result<(), String> {
    use std::io::Read;
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let dir = exe.parent().ok_or("bad install location")?;
    let file = std::fs::File::open(zip).map_err(|e| e.to_string())?;
    let mut archive =
        zip::ZipArchive::new(file).map_err(|_| "The update couldn't be unpacked.".to_string())?;
    let mut entry = archive
        .by_name("djaySync.exe")
        .map_err(|_| "The update doesn't contain djaySync.exe.".to_string())?;
    let mut bytes = Vec::new();
    entry.read_to_end(&mut bytes).map_err(|e| e.to_string())?;
    let new = dir.join("djaySync.exe.new");
    std::fs::write(&new, &bytes).map_err(|e| format!("Can't write next to djaySync.exe ({e})."))?;
    let old = dir.join("djaySync.exe.old");
    let _ = std::fs::remove_file(&old);
    std::fs::rename(&exe, &old).map_err(|e| e.to_string())?;
    if let Err(e) = std::fs::rename(&new, &exe) {
        let _ = std::fs::rename(&old, &exe);
        return Err(e.to_string());
    }
    std::process::Command::new(&exe)
        .arg("--after-update")
        .spawn()
        .map_err(|e| e.to_string())?;
    Ok(())
}

#[cfg(not(any(target_os = "macos", windows)))]
pub fn install(_zip: &Path, _ui_pid: Option<u32>) -> Result<(), String> {
    Err("Automatic updates aren't available on this platform.".into())
}

/// Remove leftovers of a previous update (Windows keeps the old exe).
pub fn cleanup_after_update() {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let _ = std::fs::remove_file(dir.join("djaySync.exe.old"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::newer;
    #[test]
    fn version_compare() {
        assert!(newer("0.2.0", "0.1.9"));
        assert!(newer("v1.0.0", "0.9.9"));
        assert!(newer("0.10.0", "0.9.0"));
        assert!(!newer("0.2.0", "0.2.0"));
        assert!(!newer("0.1.0", "0.2.0"));
        assert!(!newer("garbage", "0.1.0"));
    }
}
