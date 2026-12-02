//! Everything that differs between operating systems. As in HatchZip, no
//! `cfg(target_os)` or `cfg(windows)` appears outside this file.

use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};

use crate::record::FileId;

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

/// What an open file is, read from its handle, not its path.
pub struct Identity {
    pub id: FileId,
    /// Names the file has. More than one means a hard link: writing to it
    /// writes to a file somewhere else.
    pub links: u64,
    /// A plain file: not a folder, device or link.
    pub regular: bool,
}

/// Opens an existing file without following a link in its place: a
/// symbolic link (or a reparse point on Windows) fails to open, or opens as
/// itself and is refused by [`identity`].
#[cfg(unix)]
pub fn open_no_follow(path: &Path, write: bool) -> std::io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    OpenOptions::new()
        .read(true)
        .write(write)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
}

#[cfg(windows)]
pub fn open_no_follow(path: &Path, write: bool) -> std::io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
    OpenOptions::new()
        .read(true)
        .write(write)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
}

#[cfg(unix)]
pub fn identity(file: &File) -> std::io::Result<Identity> {
    use std::os::unix::fs::MetadataExt;
    // fstat: the file this handle has, whatever the path now names.
    let m = file.metadata()?;
    Ok(Identity {
        id: FileId {
            volume: m.dev(),
            index: m.ino(),
        },
        links: m.nlink(),
        regular: m.file_type().is_file(),
    })
}

#[cfg(windows)]
pub fn identity(file: &File) -> std::io::Result<Identity> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT,
        GetFileInformationByHandle,
    };
    // SAFETY: an all-zero BY_HANDLE_FILE_INFORMATION is a valid value of
    // a plain C struct, and the handle is open for as long as `file` is.
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(Identity {
        id: FileId {
            volume: u64::from(info.dwVolumeSerialNumber),
            index: (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow),
        },
        links: u64::from(info.nNumberOfLinks),
        regular: info.dwFileAttributes & (FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT)
            == 0,
    })
}
