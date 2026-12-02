//! Small OS integrations used by the tray and control panel.

use std::path::Path;
use std::process::Command;

pub fn open_url(url: &str) {
    #[cfg(windows)]
    {
        // `start` needs an empty title argument before the URL.
        let _ = Command::new("cmd").args(["/C", "start", "", url]).spawn();
    }
    #[cfg(target_os = "macos")]
    {
        let _ = Command::new("/usr/bin/open").arg(url).spawn();
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let _ = Command::new("xdg-open").arg(url).spawn();
    }
}

pub fn reveal(p: &Path) {
    if !p.exists() {
        return;
    }
    #[cfg(windows)]
    {
        let _ = Command::new("explorer").arg(p).spawn();
    }
    #[cfg(target_os = "macos")]
    {
        let _ = Command::new("/usr/bin/open").arg("-R").arg(p).spawn();
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let _ = Command::new("xdg-open").arg(p).spawn();
    }
}

#[cfg(windows)]
const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";

pub fn autostart_supported() -> bool {
    cfg!(windows)
}

/// Windows: per-user `Run` entry (visible in Task Manager › Startup apps).
pub fn autostart_enabled() -> bool {
    #[cfg(windows)]
    {
        use winreg::enums::HKEY_CURRENT_USER;
        winreg::RegKey::predef(HKEY_CURRENT_USER)
            .open_subkey(RUN_KEY)
            .and_then(|k| k.get_value::<String, _>("djaySync"))
            .is_ok()
    }
    #[cfg(not(windows))]
    {
        false
    }
}

pub fn set_autostart(on: bool) -> Result<(), String> {
    #[cfg(windows)]
    {
        use winreg::enums::HKEY_CURRENT_USER;
        let (key, _) = winreg::RegKey::predef(HKEY_CURRENT_USER)
            .create_subkey(RUN_KEY)
            .map_err(|e| e.to_string())?;
        if on {
            let exe = std::env::current_exe().map_err(|e| e.to_string())?;
            key.set_value("djaySync", &format!("\"{}\"", exe.display()))
                .map_err(|e| e.to_string())
        } else {
            match key.delete_value("djaySync") {
                Ok(()) => Ok(()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(e) => Err(e.to_string()),
            }
        }
    }
    #[cfg(not(windows))]
    {
        let _ = on;
        Err("Start at login is managed by the djaySync app on this platform.".into())
    }
}

/// Windows: make `djaysync://` links open this executable (per user).
#[cfg_attr(not(windows), allow(dead_code))]
pub fn register_url_scheme() {
    #[cfg(windows)]
    {
        use winreg::enums::HKEY_CURRENT_USER;
        let Ok(exe) = std::env::current_exe() else {
            return;
        };
        let root = winreg::RegKey::predef(HKEY_CURRENT_USER);
        if let Ok((k, _)) = root.create_subkey(r"Software\Classes\djaysync") {
            let _ = k.set_value("", &"URL:djaySync invitation");
            let _ = k.set_value("URL Protocol", &"");
            if let Ok((cmd, _)) = k.create_subkey(r"shell\open\command") {
                let _ = cmd.set_value("", &format!("\"{}\" \"%1\"", exe.display()));
            }
        }
    }
}
