//! Everything that differs between operating systems. As in HatchZip, no
//! `cfg(target_os)` or `cfg(windows)` appears outside this file.

use std::path::{Path, PathBuf};

fn absolute_var(name: &str) -> Option<PathBuf> {
    std::env::var_os(name)
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
}

/// Link's own folder in the person's profile, next to the records
/// hatchzip-core keeps: `%LOCALAPPDATA%\HatchZip\link`,
/// `~/Library/Application Support/HatchZip/link`, or
/// `$XDG_STATE_HOME/hatchzip/link` (`~/.local/state/hatchzip/link`).
pub fn state_dir() -> Option<PathBuf> {
    // The tests keep their records away from the person running them, the
    // way hatchzip-core's HATCHZIP_STATE_DIR does.
    if cfg!(debug_assertions)
        && let Some(d) = std::env::var_os("HATCHZIP_LINK_STATE_DIR")
    {
        return Some(PathBuf::from(d));
    }
    Some(base_dir()?.join("link"))
}

#[cfg(windows)]
fn base_dir() -> Option<PathBuf> {
    Some(absolute_var("LOCALAPPDATA")?.join("HatchZip"))
}

#[cfg(target_os = "macos")]
fn base_dir() -> Option<PathBuf> {
    Some(absolute_var("HOME")?.join("Library/Application Support/HatchZip"))
}

#[cfg(not(any(windows, target_os = "macos")))]
fn base_dir() -> Option<PathBuf> {
    Some(
        absolute_var("XDG_STATE_HOME")
            .or_else(|| Some(absolute_var("HOME")?.join(".local/state")))?
            .join("hatchzip"),
    )
}

/// Makes a rename inside `dir` durable. Windows has no way to flush a
/// folder; NTFS journals the rename itself.
#[cfg(unix)]
pub fn sync_dir(dir: &Path) -> std::io::Result<()> {
    std::fs::File::open(dir)?.sync_all()
}

#[cfg(not(unix))]
pub fn sync_dir(_dir: &Path) -> std::io::Result<()> {
    Ok(())
}
