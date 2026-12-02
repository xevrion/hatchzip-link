//! Reading a ZIP's central directory from the end of the file, so `--check`
//! can list a remote archive with two or three ranged requests.
//!
//! TODO: hatchzip-core is getting a read-only source trait and its ZIP
//! parser behind it. Once Link can pin a core release with it, list through
//! core instead of this file, so both tools read archives the same way.

use anyhow::{Result, bail};

/// Random access to the archive's bytes, local or remote.
pub trait ReadAt {
    fn len(&self) -> u64;
    /// Exactly `len` bytes at `off`.
    fn read_at(&mut self, off: u64, len: usize) -> Result<Vec<u8>>;
}

impl ReadAt for &[u8] {
    fn len(&self) -> u64 {
        <[u8]>::len(self) as u64
    }

    fn read_at(&mut self, off: u64, len: usize) -> Result<Vec<u8>> {
        let start = usize::try_from(off)?;
        match self.get(start..start + len) {
            Some(b) => Ok(b.to_vec()),
            None => bail!("read past the end"),
        }
    }
}

/// The most central directory `--check` reads: enough for about a million
/// entries. Past it the listing is skipped rather than reading on.
pub const MAX_DIRECTORY: u64 = 256 << 20;

const EOCD: u32 = 0x0605_4b50;
const EOCD_LEN: usize = 22;
const ZIP64_LOCATOR: u32 = 0x0706_4b50;
const ZIP64_LOCATOR_LEN: usize = 20;
const ZIP64_EOCD: u32 = 0x0606_4b50;
const ZIP64_EOCD_LEN: usize = 56;
const CENTRAL: u32 = 0x0201_4b50;
const CENTRAL_LEN: usize = 46;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub size: u64,
    pub compressed: u64,
    pub dir: bool,
    pub encrypted: bool,
}

#[derive(Debug, Default)]
pub struct Listing {
    pub entries: Vec<Entry>,
    pub zip64: bool,
}

impl Listing {
    pub fn size(&self) -> u64 {
        // Saturating: a hostile directory can claim sizes that add past
        // u64, and a wrapped sum would say a zip bomb fits.
        self.entries
            .iter()
            .fold(0u64, |sum, e| sum.saturating_add(e.size))
    }

    pub fn files(&self) -> usize {
        self.entries.iter().filter(|e| !e.dir).count()
    }

    /// The largest entry as it sits in the archive, which in-place
    /// extraction holds twice at its busiest.
    pub fn largest_compressed(&self) -> u64 {
        self.entries.iter().map(|e| e.compressed).max().unwrap_or(0)
    }

    pub fn encrypted(&self) -> bool {
        self.entries.iter().any(|e| e.encrypted)
    }
}

fn u16_at(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([b[at], b[at + 1]])
}

fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(b[at..at + 4].try_into().unwrap())
}

fn u64_at(b: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(b[at..at + 8].try_into().unwrap())
}

struct End {
    entries: u64,
    dir_size: u64,
    dir_offset: u64,
    zip64: bool,
}

/// Finds the end of central directory record (and the ZIP64 one when there
/// is one) and returns where the central directory is.
fn end(src: &mut dyn ReadAt) -> Result<End> {
    let len = src.len();
    if len < EOCD_LEN as u64 {
        bail!("the file is too small to be a ZIP archive");
    }
    // The record is the last thing in the file, followed only by a comment
    // of at most 65,535 bytes. Room for a ZIP64 locator in front of it too,
    // so one read covers both.
    let span = len.min((EOCD_LEN + 0xFFFF + ZIP64_LOCATOR_LEN) as u64);
    let tail_start = len - span;
    let tail = src.read_at(tail_start, span as usize)?;
    // The last signature whose comment length reaches the end of the file
    // exactly; a comment may itself contain the signature bytes.
    let pos = (0..=tail.len() - EOCD_LEN)
        .rev()
        .find(|&i| {
            u32_at(&tail, i) == EOCD && i + EOCD_LEN + u16_at(&tail, i + 20) as usize == tail.len()
        })
        .or_else(|| {
            // Some writers count the comment wrong; take any record that fits.
            (0..=tail.len() - EOCD_LEN).rev().find(|&i| {
                u32_at(&tail, i) == EOCD
                    && i + EOCD_LEN + u16_at(&tail, i + 20) as usize <= tail.len()
            })
        });
    let Some(pos) = pos else {
        bail!(
            "no ZIP end of central directory record found; the file is not a ZIP or is cut short"
        );
    };
    let r = &tail[pos..];
    let disk = u16_at(r, 4);
    let dir_disk = u16_at(r, 6);
    let mut end = End {
        entries: u16_at(r, 10) as u64,
        dir_size: u32_at(r, 12) as u64,
        dir_offset: u32_at(r, 16) as u64,
        zip64: false,
    };
    let eocd_at = tail_start + pos as u64;

    let locator = (pos >= ZIP64_LOCATOR_LEN)
        .then(|| &tail[pos - ZIP64_LOCATOR_LEN..pos])
        .filter(|l| u32_at(l, 0) == ZIP64_LOCATOR);
    if let Some(l) = locator {
        let stated = u64_at(l, 8);
        let locator_at = eocd_at - ZIP64_LOCATOR_LEN as u64;
        let read = |src: &mut dyn ReadAt, at: u64| -> Result<Option<Vec<u8>>> {
            if at
                .checked_add(ZIP64_EOCD_LEN as u64)
                .is_none_or(|e| e > locator_at)
            {
                return Ok(None);
            }
            let rec = src.read_at(at, ZIP64_EOCD_LEN)?;
            Ok((u32_at(&rec, 0) == ZIP64_EOCD).then_some(rec))
        };
        // Data in front of the archive (a self-extractor) shifts every
        // stated offset; the record usually sits right before the locator.
        let (rec, at) = match read(src, stated)? {
            Some(rec) => (rec, stated),
            None => {
                let guess = locator_at.saturating_sub(ZIP64_EOCD_LEN as u64);
                match read(src, guess)? {
                    Some(rec) => (rec, guess),
                    None => bail!("the ZIP64 end of central directory record is missing"),
                }
            }
        };
        if u32_at(&rec, 16) != 0 || u32_at(&rec, 20) != 0 || u32_at(l, 16) > 1 {
            bail!("split ZIP sets are not supported yet");
        }
        let shift = at - stated;
        end = End {
            entries: u64_at(&rec, 32),
            dir_size: u64_at(&rec, 40),
            dir_offset: u64_at(&rec, 48).saturating_add(shift),
            zip64: true,
        };
        if end.dir_offset.saturating_add(end.dir_size) > at {
            bail!("the ZIP64 central directory overlaps its end record; the archive is damaged");
        }
        return Ok(end);
    }

    if disk != 0 || dir_disk != 0 {
        bail!("split ZIP sets are not supported yet");
    }
    let Some(stated_end) = end.dir_offset.checked_add(end.dir_size) else {
        bail!("the central directory is out of range; the archive is damaged");
    };
    if stated_end > eocd_at {
        bail!("the central directory overlaps its end record; the archive is damaged");
    }
    // The directory ends where the end record starts; anything between is
    // data prepended to the archive.
    end.dir_offset += eocd_at - stated_end;
    Ok(end)
}

/// Lists every entry in the central directory.
pub fn list(src: &mut dyn ReadAt) -> Result<Listing> {
    let end = end(src)?;
    if end.dir_size > MAX_DIRECTORY {
        bail!(
            "the central directory is {} bytes, more than the {} --check reads",
            end.dir_size,
            MAX_DIRECTORY
        );
    }
    // Every entry takes at least 46 bytes, which caps what a lying count
    // can make us reserve.
    if end.entries > end.dir_size / CENTRAL_LEN as u64 {
        bail!(
            "the archive claims {} entries in a {} byte central directory; it is damaged",
            end.entries,
            end.dir_size
        );
    }
    let dir = src.read_at(end.dir_offset, end.dir_size as usize)?;
    let mut entries = Vec::with_capacity(end.entries as usize);
    let mut at = 0usize;
    for i in 0..end.entries {
        let Some(h) = dir.get(at..at + CENTRAL_LEN) else {
            bail!("the central directory ends early at entry {i}; the archive is damaged");
        };
        if u32_at(h, 0) != CENTRAL {
            bail!("central directory entry {i} has a bad signature; the archive is damaged");
        }
        let flags = u16_at(h, 8);
        let mut compressed = u32_at(h, 20) as u64;
        let mut size = u32_at(h, 24) as u64;
        let name_len = u16_at(h, 28) as usize;
        let extra_len = u16_at(h, 30) as usize;
        let comment_len = u16_at(h, 32) as usize;
        let disk = u16_at(h, 34);
        let offset = u32_at(h, 42);
        let next = at + CENTRAL_LEN + name_len + extra_len + comment_len;
        let Some(name) = dir.get(at + CENTRAL_LEN..at + CENTRAL_LEN + name_len) else {
            bail!("central directory entry {i} runs past the directory; the archive is damaged");
        };
        let Some(extra) =
            dir.get(at + CENTRAL_LEN + name_len..at + CENTRAL_LEN + name_len + extra_len)
        else {
            bail!("central directory entry {i} runs past the directory; the archive is damaged");
        };
        if next > dir.len() {
            bail!("central directory entry {i} runs past the directory; the archive is damaged");
        }
        // The ZIP64 extra field holds, in this order, only the values whose
        // normal field is saturated.
        if size == 0xFFFF_FFFF
            || compressed == 0xFFFF_FFFF
            || offset == 0xFFFF_FFFF
            || disk == 0xFFFF
        {
            let mut x = 0;
            let mut found = false;
            while x + 4 <= extra.len() {
                let id = u16_at(extra, x);
                let n = u16_at(extra, x + 2) as usize;
                let body = extra.get(x + 4..x + 4 + n).unwrap_or_default();
                if id == 0x0001 {
                    found = true;
                    let mut f = 0;
                    let mut take = |v: &mut u64| {
                        if *v == 0xFFFF_FFFF {
                            if let Some(b) = body.get(f..f + 8) {
                                *v = u64_at(b, 0);
                            }
                            f += 8;
                        }
                    };
                    take(&mut size);
                    take(&mut compressed);
                    break;
                }
                x += 4 + n;
            }
            if !found && (size == 0xFFFF_FFFF || compressed == 0xFFFF_FFFF) {
                bail!("central directory entry {i} has no ZIP64 sizes; the archive is damaged");
            }
        }
        let name = String::from_utf8_lossy(name).into_owned();
        entries.push(Entry {
            dir: name.ends_with('/') || name.ends_with('\\'),
            name,
            size,
            compressed,
            encrypted: flags & 1 != 0,
        });
        at = next;
    }
    Ok(Listing {
        entries,
        zip64: end.zip64,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Cursor, Write};
    use zip::write::SimpleFileOptions;

    fn build(prefix: &[u8], large: bool) -> Vec<u8> {
        let mut w = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let opts = SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated)
            .large_file(large);
        w.add_directory("docs/", opts).unwrap();
        w.start_file("docs/a.txt", opts).unwrap();
        w.write_all(&[b'a'; 1000]).unwrap();
        w.start_file("b.bin", opts).unwrap();
        w.write_all(&(0..5000u32).map(|i| i as u8).collect::<Vec<_>>())
            .unwrap();
        w.set_comment("a comment with PK\x05\x06 inside").unwrap();
        let mut out = prefix.to_vec();
        out.extend(w.finish().unwrap().into_inner());
        out
    }

    /// The real end record, not the copy of its signature in the comment.
    fn eocd_pos(z: &[u8]) -> usize {
        (0..z.len() - 21)
            .rev()
            .find(|&i| u32_at(z, i) == EOCD && i + EOCD_LEN + u16_at(z, i + 20) as usize == z.len())
            .unwrap()
    }

    fn check(bytes: &[u8], zip64: bool) {
        let l = list(&mut &bytes[..]).unwrap();
        assert_eq!(l.entries.len(), 3);
        assert_eq!(l.files(), 2);
        assert_eq!(l.size(), 6000);
        assert_eq!(l.zip64, zip64);
        assert!(l.entries[0].dir);
        assert_eq!(l.entries[1].name, "docs/a.txt");
        assert_eq!(l.entries[2].size, 5000);
        assert!(!l.encrypted());
    }

    #[test]
    fn lists_a_zip() {
        check(&build(b"", false), false);
    }

    #[test]
    fn lists_a_zip64() {
        check(&build(b"", true), false);
    }

    #[test]
    fn lists_with_data_in_front() {
        check(&build(&[0x4d; 3000], false), false);
    }

    /// A ZIP64 end record and locator, which writers emit only past 65,535
    /// entries or 4 GiB, spliced in by hand.
    #[test]
    fn reads_the_zip64_end_record() {
        let plain = build(b"", false);
        let eocd = eocd_pos(&plain);
        let r = &plain[eocd..];
        let (entries, size, offset) = (
            u16_at(r, 10) as u64,
            u32_at(r, 12) as u64,
            u32_at(r, 16) as u64,
        );
        let mut out = plain[..eocd].to_vec();
        let z64_at = out.len() as u64;
        out.extend(ZIP64_EOCD.to_le_bytes());
        out.extend(44u64.to_le_bytes());
        out.extend([45, 0, 45, 0]);
        out.extend(0u32.to_le_bytes());
        out.extend(0u32.to_le_bytes());
        out.extend(entries.to_le_bytes());
        out.extend(entries.to_le_bytes());
        out.extend(size.to_le_bytes());
        out.extend(offset.to_le_bytes());
        out.extend(ZIP64_LOCATOR.to_le_bytes());
        out.extend(0u32.to_le_bytes());
        out.extend(z64_at.to_le_bytes());
        out.extend(1u32.to_le_bytes());
        let mut end = r.to_vec();
        end[10..12].copy_from_slice(&0xFFFFu16.to_le_bytes());
        end[8..10].copy_from_slice(&0xFFFFu16.to_le_bytes());
        end[12..16].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
        end[16..20].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
        out.extend(end);
        check(&out, true);
    }

    #[test]
    fn refuses_what_is_not_a_zip() {
        let junk = vec![7u8; 100_000];
        assert!(list(&mut &junk[..]).is_err());
        let cut = build(b"", false);
        assert!(list(&mut &cut[..cut.len() - 30]).is_err());
    }

    #[test]
    fn refuses_a_count_the_directory_cannot_hold() {
        let mut z = build(b"", false);
        let eocd = eocd_pos(&z);
        z[eocd + 10..eocd + 12].copy_from_slice(&60_000u16.to_le_bytes());
        assert!(list(&mut &z[..]).is_err());
    }
}
