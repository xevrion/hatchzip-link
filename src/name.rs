//! The local file name for a download, chosen by Link from the URL alone.
//! `Content-Disposition` and anything else the server says about names is
//! never used: a hostile server could name a path outside the folder.

use anyhow::{Result, bail};
use ureq::http::Uri;

/// Names hatchzip-core keeps for itself next to an archive, refused as
/// download names the way core refuses them as entry names. The suffix
/// Link writes a download under is among them.
const RESERVED_SUFFIXES: [&str; 5] = [
    ".hatchzip",
    ".hatchzip-tail",
    ".hatchzip-folders",
    ".hatchzip-part",
    ".hatchzip-download",
];

/// The suffix of a download in progress.
pub const PARTIAL: &str = ".hatchzip-download";

/// Longest name in bytes most filesystems accept, less room for [`PARTIAL`].
const MAX_LEN: usize = 255 - PARTIAL.len();

/// Names Windows reserves in every folder, with or without an extension.
/// Refused everywhere, so a download made on one system can be moved to
/// another.
fn windows_reserved(name: &str) -> bool {
    const RESERVED: [&str; 22] = [
        "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
        "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
    ];
    let stem = name.split('.').next().unwrap_or(name).trim_end();
    RESERVED.iter().any(|r| r.eq_ignore_ascii_case(stem))
}

fn percent_decode(s: &str) -> Vec<u8> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = |c: u8| (c as char).to_digit(16);
        if b[i] == b'%'
            && i + 2 < b.len()
            && let (Some(h), Some(l)) = (hex(b[i + 1]), hex(b[i + 2]))
        {
            out.push((h * 16 + l) as u8);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    out
}

/// One file name, never a path: separators, control characters and the
/// characters Windows refuses become `_`.
pub fn sanitize(raw: &str) -> Result<String> {
    let mut name: String = raw
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();
    // Windows drops trailing dots and spaces, which would make two names one.
    while name.ends_with(['.', ' ']) {
        name.pop();
    }
    let name = name.trim_start().to_string();
    if name.is_empty() || name == "." || name == ".." || name.chars().all(|c| c == '.') {
        bail!("the URL does not end in a usable file name. Pass --name NAME");
    }
    let lower = name.to_lowercase();
    if RESERVED_SUFFIXES.iter().any(|s| lower.ends_with(s)) {
        bail!("{name} ends in a name HatchZip keeps for itself. Pass --name NAME");
    }
    if windows_reserved(&name) {
        bail!("{name} is a name Windows reserves. Pass --name NAME");
    }
    if name.len() > MAX_LEN {
        bail!("{name} is longer than {MAX_LEN} bytes. Pass --name NAME");
    }
    Ok(name)
}

/// The last path segment of `url`, percent-decoded and sanitized.
pub fn from_url(url: &Uri) -> Result<String> {
    let segment = url.path().rsplit('/').next().unwrap_or_default();
    let decoded = String::from_utf8_lossy(&percent_decode(segment)).into_owned();
    sanitize(&decoded)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn name(u: &str) -> Result<String> {
        from_url(&u.parse().unwrap())
    }

    #[test]
    fn takes_the_last_segment() {
        assert_eq!(
            name("https://a.example/x/data.zip?sig=1").unwrap(),
            "data.zip"
        );
        assert_eq!(
            name("https://a.example/x/my%20data.zip").unwrap(),
            "my data.zip"
        );
    }

    #[test]
    fn never_a_path() {
        assert_eq!(
            name("https://a.example/x/..%2F..%2Fetc%2Fpasswd").unwrap(),
            ".._.._etc_passwd"
        );
        assert_eq!(name("https://a.example/a%5Cb.zip").unwrap(), "a_b.zip");
        assert!(name("https://a.example/x/").is_err());
        assert!(name("https://a.example/%2E%2E").is_err());
        assert!(name("https://a.example/").is_err());
    }

    #[test]
    fn refuses_reserved_names() {
        assert!(name("https://a.example/a.zip.hatchzip").is_err());
        assert!(name("https://a.example/a.zip.HatchZip-Part").is_err());
        assert!(name("https://a.example/a.zip.hatchzip-download").is_err());
        assert!(name("https://a.example/con.zip").is_err());
        assert!(name("https://a.example/LPT1").is_err());
        assert_eq!(
            name("https://a.example/console.zip").unwrap(),
            "console.zip"
        );
    }
}
