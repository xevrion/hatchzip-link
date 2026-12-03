//! This computer's record of a download, kept in the person's profile.
//!
//! A partial download next to the destination proves nothing: anyone who
//! could write to that folder could have put it there (the lesson of
//! HatchZip's GHSA-4cc7-h3c8-3xm8). Link continues a file only when a
//! record here names that exact file and URL, and a record here can only
//! have been written by Link, run by the person.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::platform;

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Phase {
    Downloading,
    /// Downloaded and verified; the rename to the archive's name may or may
    /// not have happened. Saved before the rename, so a crash at it leaves
    /// a record that accepts either name.
    Renaming,
    /// Downloaded, verified and renamed, then handed to hatchzip-core,
    /// whose journal and record take over. Kept until core finishes, so
    /// running the same command again resumes the extraction; before core
    /// has a journal, the archive is checked again against this record.
    Extracting,
}

/// The file itself rather than its name: the device and inode on Unix, the
/// volume serial number and file index on Windows. A rename keeps it; a file
/// put in its place has another one.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileId {
    pub volume: u64,
    pub index: u64,
}

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct Record {
    /// The URL as the person typed it, query included: records are matched
    /// on it. The record is in the person's own profile folder.
    pub url: String,
    pub final_url: String,
    pub dir: PathBuf,
    /// The archive's file name in `dir`; the download is under it plus
    /// [`crate::name::PARTIAL`] until it completes.
    pub name: String,
    pub len: u64,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    /// Bytes known to be on disk: flushed before this was written.
    pub flushed: u64,
    /// The hash the person gave, in lowercase hex.
    pub sha256: Option<String>,
    /// The SHA-256 of the whole download, hashed as it streamed in and
    /// saved when it completed. `None` until then. A record from before
    /// every download was hashed has none either, and is treated as
    /// unverifiable: Link is unreleased, so there is nothing to migrate.
    #[serde(default)]
    pub digest: Option<String>,
    pub phase: Phase,
    /// The download this run created, recorded right after `create_new`
    /// made it. `None` until then.
    #[serde(default)]
    pub file: Option<FileId>,
}

fn dir() -> Result<PathBuf> {
    platform::state_dir().ok_or_else(|| {
        anyhow!(
            "cannot find your profile folder to record the download in, which resuming needs. \
             Set HOME (or LOCALAPPDATA on Windows). Nothing was downloaded"
        )
    })
}

/// One file per URL and destination folder.
fn file(url: &str, dest: &Path) -> Result<PathBuf> {
    let mut h = Sha256::new();
    h.update(url.as_bytes());
    h.update([0]);
    h.update(dest.as_os_str().as_encoded_bytes());
    let hash = h.finalize();
    let hex: String = hash[..12].iter().map(|b| format!("{b:02x}")).collect();
    Ok(dir()?.join(format!("{hex}.json")))
}

impl Record {
    pub fn partial(&self) -> PathBuf {
        self.dir
            .join(format!("{}{}", self.name, crate::name::PARTIAL))
    }

    pub fn archive(&self) -> PathBuf {
        self.dir.join(&self.name)
    }

    /// The record for `url` into `dest`, if this computer has one.
    pub fn load(url: &str, dest: &Path) -> Result<Option<Self>> {
        let f = file(url, dest)?;
        let bytes = match fs::read(&f) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e).with_context(|| format!("reading {}", f.display())),
        };
        let r: Self = serde_json::from_slice(&bytes)
            .with_context(|| format!("{} is damaged; delete it to start over", f.display()))?;
        // Two pairs sharing a hash prefix cost one of them its record.
        Ok((r.url == url && r.dir == dest).then_some(r))
    }

    /// Every record, for `--forget`.
    pub fn all() -> Result<Vec<(PathBuf, Self)>> {
        let d = dir()?;
        let Ok(rd) = fs::read_dir(&d) else {
            return Ok(Vec::new());
        };
        Ok(rd
            .flatten()
            .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
            .filter_map(|e| {
                let r = serde_json::from_slice(&fs::read(e.path()).ok()?).ok()?;
                Some((e.path(), r))
            })
            .collect())
    }

    /// Written to a temporary name, flushed, then renamed, so a crash leaves
    /// the old record or the new one, never half of one.
    pub fn save(&self) -> Result<()> {
        let f = file(&self.url, &self.dir)?;
        let parent = f.parent().unwrap_or(Path::new("."));
        fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
        let tmp = f.with_extension("json.tmp");
        let bytes = serde_json::to_vec_pretty(self)?;
        {
            use std::io::Write;
            let mut w =
                fs::File::create(&tmp).with_context(|| format!("writing {}", tmp.display()))?;
            w.write_all(&bytes)?;
            w.sync_all()?;
        }
        fs::rename(&tmp, &f).with_context(|| format!("writing {}", f.display()))?;
        platform::sync_dir(parent).ok();
        Ok(())
    }

    pub fn delete(&self) -> Result<()> {
        let f = file(&self.url, &self.dir)?;
        match fs::remove_file(&f) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                Err(e).with_context(|| format!("deleting {}", f.display()))
            }
            _ => Ok(()),
        }
    }
}
