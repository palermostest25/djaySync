//! Volume identity, so that a disconnected external drive is detected instead
//! of silently writing to whatever now lives at the same path.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VolumeRef {
    /// Mount point of the volume holding the directory when it was chosen.
    pub mount_point: PathBuf,
    /// Whether that mount point was the filesystem root.
    pub is_root: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub enum VolumeState {
    Available,
    /// The directory or its volume is gone (unmounted/renamed).
    Disconnected,
}

#[cfg(unix)]
fn dev(p: &Path) -> Option<u64> {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(p).ok().map(|m| m.dev())
}

/// Find the mount point containing `dir` (walks up until the device changes).
#[cfg(unix)]
pub fn volume_of(dir: &Path) -> Option<VolumeRef> {
    let dir = dir.canonicalize().ok()?;
    let d = dev(&dir)?;
    let mut cur = dir.as_path();
    while let Some(parent) = cur.parent() {
        if dev(parent)? != d {
            break;
        }
        cur = parent;
    }
    Some(VolumeRef {
        is_root: cur.parent().is_none(),
        mount_point: cur.to_path_buf(),
    })
}

#[cfg(not(unix))]
pub fn volume_of(dir: &Path) -> Option<VolumeRef> {
    let dir = dir.canonicalize().ok()?;
    let root = dir.ancestors().last()?.to_path_buf();
    Some(VolumeRef {
        is_root: true,
        mount_point: root,
    })
}

/// Check that `dir` still lives on the volume recorded in `v`.
pub fn check(dir: &Path, v: &VolumeRef) -> VolumeState {
    if !dir.is_dir() || !v.mount_point.is_dir() {
        return VolumeState::Disconnected;
    }
    match volume_of(dir) {
        Some(now) if now == *v => VolumeState::Available,
        _ => VolumeState::Disconnected,
    }
}

/// Bytes available to the user on the volume holding `p`.
#[cfg(unix)]
pub fn free_space(p: &Path) -> Option<u64> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let c = CString::new(p.as_os_str().as_bytes()).ok()?;
    let mut s: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: valid NUL-terminated path and correctly sized out-parameter.
    if unsafe { libc::statvfs(c.as_ptr(), &mut s) } != 0 {
        return None;
    }
    Some((s.f_bavail as u64).saturating_mul(s.f_frsize as u64))
}
#[cfg(windows)]
pub fn free_space(p: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    let wide: Vec<u16> = p
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let mut avail: u64 = 0;
    // SAFETY: NUL-terminated UTF-16 path; out-pointer to a u64; others null.
    let ok = unsafe {
        windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW(
            wide.as_ptr(),
            &mut avail,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    (ok != 0).then_some(avail)
}
#[cfg(not(any(unix, windows)))]
pub fn free_space(_p: &Path) -> Option<u64> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn detects_missing_directory() {
        let d = tempfile::tempdir().unwrap();
        let sub = d.path().join("Shared Tracks");
        std::fs::create_dir(&sub).unwrap();
        let v = volume_of(&sub).unwrap();
        assert_eq!(check(&sub, &v), VolumeState::Available);
        std::fs::remove_dir(&sub).unwrap();
        assert_eq!(check(&sub, &v), VolumeState::Disconnected);
        let fake = VolumeRef {
            mount_point: "/definitely/not/mounted".into(),
            is_root: false,
        };
        std::fs::create_dir(&sub).unwrap();
        assert_eq!(check(&sub, &fake), VolumeState::Disconnected);
        assert!(free_space(d.path()).unwrap() > 0);
    }
}
