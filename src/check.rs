//! `--check`: what the server says about the file, what the archive's index
//! says about its contents, and whether that fits on the destination disk.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use hatchzip_core::human;

use crate::http::{Client, Facts};
use crate::remote::Remote;
use crate::zipdir::{self, Listing};

/// The format from the first bytes, never from the URL or Content-Type,
/// which are often wrong.
pub fn sniff(head: &[u8]) -> &'static str {
    let starts = |m: &[u8]| head.starts_with(m);
    if starts(b"PK\x03\x04") || starts(b"PK\x05\x06") || starts(b"PK\x07\x08") {
        "ZIP"
    } else if starts(b"7z\xBC\xAF\x27\x1C") {
        "7z"
    } else if starts(b"Rar!\x1A\x07") {
        "RAR"
    } else if starts(b"\xFD7zXZ\x00") {
        "xz"
    } else if starts(b"\x28\xB5\x2F\xFD") {
        "zstd"
    } else if starts(b"\x1F\x8B") {
        "gzip"
    } else if starts(b"BZh") {
        "bzip2"
    } else if head.get(257..262) == Some(b"ustar") {
        "tar"
    } else {
        "unknown format"
    }
}

/// Free space where the output goes. The folder may not exist yet, so the
/// nearest folder above it that does is asked.
pub fn free_space(dest: &Path) -> Result<u64> {
    let mut p = dest;
    loop {
        if p.is_dir() {
            return fs4::available_space(p)
                .with_context(|| format!("reading free space of {}", p.display()));
        }
        match p.parent() {
            Some(up) => p = up,
            None => return fs4::available_space(dest).context("reading free space"),
        }
    }
}

pub struct Fit {
    pub free: u64,
    /// Peak space for download then in place, when the contents are known.
    pub in_place: Option<u64>,
    /// Peak space when the archive is kept.
    pub kept: Option<u64>,
    /// Space for the download alone, less what is already on disk.
    pub download: u64,
    pub keep_free: u64,
}

impl Fit {
    /// The verdict for the mode asked for. With the contents unknown, the
    /// download is all that can be judged; hatchzip-core checks again
    /// before it extracts anything.
    pub fn fits(&self, keep: bool) -> bool {
        let need = if keep { self.kept } else { self.in_place }.unwrap_or(self.download);
        need.saturating_add(self.keep_free) <= self.free
    }
}

/// An estimate of what hatchzip-core's planner will say.
///
/// TODO: switch to hatchzip-core's public planner over units once a core
/// release has it (the "fit API" PR). Until then this is a bound, not
/// core's number: in place, the disk holds the archive while it downloads,
/// then at worst every extracted file plus the largest entry still in the
/// archive; keeping the archive, it holds both whole.
pub fn fit(len: u64, listing: Option<&Listing>, free: u64, already: u64, keep_free: u64) -> Fit {
    // What is already downloaded is already counted out of `free`.
    let less = |n: u64| n.saturating_sub(already);
    Fit {
        free,
        // Saturating: the sizes come from the server and can be anything.
        in_place: listing.map(|l| less(len.max(l.size().saturating_add(l.largest_compressed())))),
        kept: listing.map(|l| less(len.saturating_add(l.size()))),
        download: less(len),
        keep_free,
    }
}

/// Reads the index where the format allows. `Err` is why it couldn't be.
pub fn index(client: &Client, facts: &Facts) -> Result<Option<Listing>> {
    if sniff(&facts.head) != "ZIP" {
        // TODO: 7z (signature header), .tar.xz (stream footer and index) and
        // .tar.zst (frame sizes or seek table) can be sized remotely too.
        return Ok(None);
    }
    if !facts.ranges {
        return Ok(None);
    }
    let mut remote = Remote::new(client, facts);
    zipdir::list(&mut remote).map(Some)
}

/// One line of verdict. `need` is the space the download and extraction use;
/// the reserve is added on top, so both are named and the shortfall is
/// measured against the disk's free space.
pub fn verdict(need: u64, keep_free: u64, free: u64) -> String {
    let reserve = if keep_free > 0 {
        format!(" plus {} kept free", human(keep_free))
    } else {
        String::new()
    };
    let total = need.saturating_add(keep_free);
    if total <= free {
        format!("fits: needs about {}{reserve}", human(need))
    } else {
        format!(
            "does not fit: needs about {}{reserve}, {} more than this disk has",
            human(need),
            human(total - free)
        )
    }
}

/// Files the archive would write that already exist in `dest`, relative to
/// it, found from the listing before anything is downloaded. Core's own
/// check, which runs after the download, stays the authority: it asks the
/// file system the same question with its own path rules, so a name this
/// skips (unsafe or odd) is still caught there.
pub fn existing(listing: &Listing, dest: &Path) -> Vec<PathBuf> {
    if !dest.exists() {
        return Vec::new();
    }
    listing
        .entries
        .iter()
        .filter(|e| !e.dir)
        .filter_map(|e| {
            let rel: PathBuf = e.name.split('/').filter(|c| !c.is_empty()).collect();
            let plain = rel
                .components()
                .all(|c| matches!(c, std::path::Component::Normal(_)));
            (plain && !rel.as_os_str().is_empty()).then_some(rel)
        })
        // The file system folds case and normalizes names its own way, so
        // asking it is the same rule core applies.
        .filter(|rel| std::fs::symlink_metadata(dest.join(rel)).is_ok_and(|m| !m.is_dir()))
        .collect()
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

pub struct Shown {
    pub fits: bool,
}

/// Prints what `--check` found. `name` is the file name the download would
/// get.
#[allow(clippy::too_many_arguments)]
pub fn show(
    typed: &str,
    name: &str,
    facts: &Facts,
    listing: &Result<Option<Listing>>,
    dest: &Path,
    fit: &Fit,
    keep: bool,
    list: bool,
) -> Shown {
    let format = sniff(&facts.head);
    match listing {
        Ok(Some(l)) => {
            println!(
                "{name}  {}, {} ({}), {} to download, {} extracted",
                if l.zip64 { "ZIP64" } else { format },
                plural(l.entries.len(), "entry", "entries"),
                plural(l.files(), "file", "files"),
                human(facts.len),
                human(l.size())
            );
            if l.encrypted() {
                println!("  Some entries are encrypted; set HATCHZIP_PASSWORD to extract them.");
            }
        }
        Ok(None) => println!(
            "{name}  {format}, {} to download. Extracted size unknown until it is downloaded.",
            human(facts.len)
        ),
        Err(e) => println!(
            "{name}  {format}, {} to download. The archive's index could not be read ({e:#}), \
             so the extracted size is unknown.",
            human(facts.len)
        ),
    }
    if list && let Ok(Some(l)) = listing {
        for e in &l.entries {
            if e.dir {
                println!("{:>12}  {}", "", e.name);
            } else {
                println!("{:>12}  {}", human(e.size), e.name);
            }
        }
    }
    println!(
        "Destination {} has {} free.",
        dest.display(),
        human(fit.free)
    );
    let verdict = |need: u64| verdict(need, fit.keep_free, fit.free);
    match (fit.in_place, fit.kept) {
        (Some(a), Some(b)) => {
            println!("  Download, then extract in place:     {}", verdict(a));
            println!("  Download, then keep the archive:     {}", verdict(b));
        }
        _ => {
            println!(
                "  The download:                        {}",
                verdict(fit.download)
            );
            println!("  HatchZip checks the space again before it extracts anything.");
        }
    }
    if facts.ranges && facts.strong_etag().is_some() {
        println!("Server supports resuming (Range, strong ETag).");
    } else if facts.ranges && facts.last_modified.is_some() {
        println!("Server supports resuming (Range, Last-Modified).");
    } else if facts.ranges {
        println!(
            "Server supports Range but gives no strong ETag or Last-Modified; a resume needs --sha256."
        );
    } else {
        println!("Server does not support resuming: a dropped download starts over.");
    }
    if facts.url != typed {
        // Redirects are worth seeing: the bytes come from there.
        println!("Final URL: {}", crate::http::shown(&facts.url));
    }
    Shown {
        fits: fit.fits(keep),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verdict_names_the_reserve_and_the_shortfall() {
        const MB: u64 = 1_000_000;
        assert_eq!(
            verdict(55_800_000, 50 * MB, 1000 * MB),
            "fits: needs about 55.8 MB plus 50.0 MB kept free"
        );
        assert_eq!(
            verdict(55_800_000, 0, 1000 * MB),
            "fits: needs about 55.8 MB"
        );
        // 1.6 GB + 2.0 GB reserve against 0.8 GB free: 2.8 GB short.
        assert_eq!(
            verdict(1600 * MB, 2000 * MB, 800 * MB),
            "does not fit: needs about 1.6 GB plus 2.0 GB kept free, 2.8 GB more than this disk has"
        );
        assert_eq!(
            verdict(900 * MB, 0, 800 * MB),
            "does not fit: needs about 900.0 MB, 100.0 MB more than this disk has"
        );
        // Exactly enough fits.
        assert!(verdict(750 * MB, 50 * MB, 800 * MB).starts_with("fits"));
    }

    #[test]
    fn existing_finds_files_but_not_folders() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("a/b")).unwrap();
        std::fs::write(dir.path().join("a/x.txt"), b"1").unwrap();
        let entry = |name: &str, dir: bool| zipdir::Entry {
            name: name.into(),
            size: 1,
            compressed: 1,
            dir,
            encrypted: false,
        };
        let l = Listing {
            entries: vec![
                entry("a/", true),
                entry("a/b", false),
                entry("a/x.txt", false),
                entry("a/y.txt", false),
                entry("../a/x.txt", false),
            ],
            zip64: false,
        };
        assert_eq!(existing(&l, dir.path()), vec![PathBuf::from("a/x.txt")]);
        assert!(existing(&l, &dir.path().join("none")).is_empty());
    }

    #[test]
    fn sniffs() {
        assert_eq!(sniff(b"PK\x03\x04rest"), "ZIP");
        assert_eq!(sniff(b"\xFD7zXZ\x00..."), "xz");
        let mut tar = vec![0u8; 512];
        tar[257..262].copy_from_slice(b"ustar");
        assert_eq!(sniff(&tar), "tar");
        assert_eq!(sniff(b"<html>"), "unknown format");
    }

    #[test]
    fn fit_counts_what_is_downloaded() {
        let l = Listing {
            entries: vec![zipdir::Entry {
                name: "a".into(),
                size: 900,
                compressed: 400,
                dir: false,
                encrypted: false,
            }],
            zip64: false,
        };
        let f = fit(400, Some(&l), 1300, 0, 0);
        assert_eq!(f.in_place, Some(1300));
        assert_eq!(f.kept, Some(1300));
        assert!(f.fits(false));
        let f = fit(400, Some(&l), 1000, 300, 0);
        assert_eq!(f.in_place, Some(1000));
        assert!(f.fits(false));
        assert!(!fit(400, None, 399, 0, 0).fits(false));
    }

    #[test]
    fn huge_sizes_from_the_server_do_not_wrap() {
        let entry = |name: &str| zipdir::Entry {
            name: name.into(),
            size: u64::MAX / 2 + 1,
            compressed: u64::MAX / 2 + 1,
            dir: false,
            encrypted: false,
        };
        let l = Listing {
            entries: vec![entry("a"), entry("b")],
            zip64: true,
        };
        assert_eq!(l.size(), u64::MAX);
        let f = fit(1000, Some(&l), u64::MAX - 1, 0, 0);
        assert_eq!(f.in_place, Some(u64::MAX));
        assert_eq!(f.kept, Some(u64::MAX));
        assert!(!f.fits(false));
        assert!(!f.fits(true));
        assert!(!fit(1000, Some(&l), u64::MAX - 1, 0, 1).fits(false));
    }
}
