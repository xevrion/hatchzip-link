//! End to end: the real binary against a local server.

mod server;

use std::io::{Cursor, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use server::Server;
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use zip::write::SimpleFileOptions;

/// Bytes that don't compress, so the archive is large enough to drop a
/// connection in the middle of.
fn noise(n: usize, seed: u32) -> Vec<u8> {
    let mut x = seed.wrapping_mul(2_654_435_761).max(1);
    (0..n)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            x as u8
        })
        .collect()
}

fn files(seed: u32) -> Vec<(String, Vec<u8>)> {
    vec![
        ("data/big.bin".into(), noise(300_000, seed)),
        (
            "data/text.txt".into(),
            b"hello from the archive\n".repeat(500),
        ),
        ("readme.md".into(), noise(40_000, seed + 1)),
    ]
}

fn make_zip(files: &[(String, Vec<u8>)]) -> Vec<u8> {
    let mut w = zip::ZipWriter::new(Cursor::new(Vec::new()));
    w.add_directory("data/", SimpleFileOptions::default())
        .unwrap();
    for (name, data) in files {
        let opts = SimpleFileOptions::default().compression_method(if name.ends_with(".txt") {
            zip::CompressionMethod::Deflated
        } else {
            zip::CompressionMethod::Stored
        });
        w.start_file(name.as_str(), opts).unwrap();
        w.write_all(data).unwrap();
    }
    w.finish().unwrap().into_inner()
}

fn sha(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

struct Env {
    _tmp: TempDir,
    state: PathBuf,
    dest: PathBuf,
}

impl Env {
    fn new() -> Self {
        let tmp = TempDir::new().unwrap();
        let state = tmp.path().join("state");
        let dest = tmp.path().join("out");
        Self {
            state,
            dest,
            _tmp: tmp,
        }
    }

    fn run(&self, args: &[&str]) -> Output {
        let mut c = Command::new(env!("CARGO_BIN_EXE_hatchzip-link"));
        c.args(args)
            .arg("-o")
            .arg(&self.dest)
            .args(["--allow-http", "--keep-free", "0", "--quiet"])
            .env("HATCHZIP_LINK_STATE_DIR", self.state.join("link"))
            .env("HATCHZIP_STATE_DIR", self.state.join("outputs"))
            .env("HATCHZIP_LINK_FLUSH_EVERY", "16384");
        for v in [
            "HTTP_PROXY",
            "HTTPS_PROXY",
            "ALL_PROXY",
            "http_proxy",
            "https_proxy",
            "all_proxy",
        ] {
            c.env_remove(v);
        }
        c.output().unwrap()
    }

    fn partial(&self) -> PathBuf {
        self.dest.join("archive.zip.hatchzip-download")
    }

    fn records(&self) -> usize {
        std::fs::read_dir(self.state.join("link")).map_or(0, |d| d.count())
    }
}

fn text(o: &Output) -> String {
    format!(
        "status {:?}\nstdout:\n{}\nstderr:\n{}",
        o.status.code(),
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

fn assert_extracted(dest: &Path, files: &[(String, Vec<u8>)]) {
    for (name, data) in files {
        let got = std::fs::read(dest.join(name)).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert!(got == *data, "{name} differs");
    }
}

#[test]
fn check_reads_the_zip_central_directory() {
    let files = files(1);
    let zip = make_zip(&files);
    let server = Server::start(zip.clone());
    let env = Env::new();
    let url = server.url("/archive.zip");
    let o = env.run(&["--check", "--list", &url]);
    let out = text(&o);
    assert_eq!(o.status.code(), Some(0), "{out}");
    assert!(out.contains("4 entries (3 files)"), "{out}");
    assert!(out.contains("data/big.bin"), "{out}");
    assert!(out.contains("readme.md"), "{out}");
    assert!(
        out.contains("Server supports resuming (Range, strong ETag)"),
        "{out}"
    );
    // HEAD, the first bytes, the end records, the directory: no download.
    let seen = server.seen();
    assert!(seen.len() <= 5, "{seen:?}");
    assert!(server.downloads().is_empty(), "{seen:?}");
    assert!(!env.dest.exists());
}

#[test]
fn check_says_when_it_does_not_fit() {
    // A ZIP whose central directory claims a huge entry.
    let mut zip = make_zip(&files(2));
    let eocd = zip.len() - 22;
    let dir = u32::from_le_bytes(zip[eocd + 16..eocd + 20].try_into().unwrap()) as usize;
    zip[dir + 24..dir + 28].copy_from_slice(&0xFFFF_FFF0u32.to_le_bytes());
    let server = Server::start(zip);
    let env = Env::new();
    // 4 GiB of output does not fit in what the test runner has free plus
    // the keep-free reserve asked for here.
    let o = Command::new(env!("CARGO_BIN_EXE_hatchzip-link"))
        .args(["--check", "--allow-http", "--keep-free", "100TB"])
        .arg(server.url("/archive.zip"))
        .arg("-o")
        .arg(&env.dest)
        .env("HATCHZIP_LINK_STATE_DIR", env.state.join("link"))
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(3), "{}", text(&o));
    assert!(text(&o).contains("does not fit"), "{}", text(&o));
}

#[test]
fn downloads_checks_and_extracts_in_place() {
    let files = files(3);
    let zip = make_zip(&files);
    let server = Server::start(zip.clone());
    let env = Env::new();
    let o = env.run(&["--yes", "--sha256", &sha(&zip), &server.url("/archive.zip")]);
    assert_eq!(o.status.code(), Some(0), "{}", text(&o));
    assert_extracted(&env.dest, &files);
    assert!(
        !env.dest.join("archive.zip").exists(),
        "the archive is removed"
    );
    assert!(!env.partial().exists());
    assert_eq!(env.records(), 0, "the record goes once core is done");
}

#[test]
fn keep_archive_keeps_it() {
    let files = files(4);
    let zip = make_zip(&files);
    let server = Server::start(zip.clone());
    let env = Env::new();
    let o = env.run(&["--keep-archive", &server.url("/archive.zip")]);
    assert_eq!(o.status.code(), Some(0), "{}", text(&o));
    assert_extracted(&env.dest, &files);
    assert_eq!(std::fs::read(env.dest.join("archive.zip")).unwrap(), zip);
}

#[test]
fn resumes_a_dropped_connection_with_range_and_if_range() {
    let files = files(5);
    let zip = make_zip(&files);
    let server = Server::start(zip.clone());
    server.with(|s| s.drops = vec![100_000, 50_000]);
    let env = Env::new();
    let o = env.run(&["--yes", "--sha256", &sha(&zip), &server.url("/archive.zip")]);
    assert_eq!(o.status.code(), Some(0), "{}", text(&o));
    assert_extracted(&env.dest, &files);
    let gets = server.downloads();
    assert_eq!(gets.len(), 3, "{gets:?}");
    assert!(!gets[0].headers.contains_key("range"));
    let r1 = &gets[1].headers;
    assert_eq!(r1.get("range").map(String::as_str), Some("bytes=100000-"));
    assert_eq!(r1.get("if-range").map(String::as_str), Some("\"v1\""));
    assert_eq!(
        gets[2].headers.get("range").map(String::as_str),
        Some("bytes=150000-")
    );
}

#[test]
fn resumes_in_a_later_run_from_the_record() {
    let files = files(6);
    let zip = make_zip(&files);
    let server = Server::start(zip.clone());
    server.with(|s| s.drops = vec![120_000]);
    let env = Env::new();
    let url = server.url("/archive.zip");
    let o = env.run(&["--yes", "--retries", "0", &url]);
    assert_eq!(o.status.code(), Some(1), "{}", text(&o));
    assert!(text(&o).contains("Progress is saved"), "{}", text(&o));
    assert_eq!(std::fs::metadata(env.partial()).unwrap().len(), 120_000);
    assert_eq!(env.records(), 1);

    let o = env.run(&["--yes", &url]);
    assert_eq!(o.status.code(), Some(0), "{}", text(&o));
    assert_extracted(&env.dest, &files);
    let gets = server.downloads();
    assert_eq!(
        gets.last()
            .unwrap()
            .headers
            .get("range")
            .map(String::as_str),
        Some("bytes=120000-")
    );
}

#[test]
fn a_changed_etag_starts_over_only_when_confirmed() {
    let old = make_zip(&files(7));
    let new_files = files(8);
    let new = make_zip(&new_files);
    assert_eq!(old.len(), new.len());
    let server = Server::start(old);
    server.with(|s| s.drops = vec![90_000]);
    let env = Env::new();
    let url = server.url("/archive.zip");
    let o = env.run(&["--retries", "0", "--keep-archive", &url]);
    assert_eq!(o.status.code(), Some(1), "{}", text(&o));

    server.with(|s| {
        s.body = new.clone();
        s.etag = Some("\"v2\"".into());
        s.last_modified = Some("Thu, 03 Dec 2026 10:00:00 GMT".into());
    });
    // Without --yes and without a terminal, it stops and says why.
    let o = env.run(&["--keep-archive", &url]);
    assert_eq!(o.status.code(), Some(1), "{}", text(&o));
    assert!(text(&o).contains("changed"), "{}", text(&o));
    let last = server.downloads().pop().unwrap();
    assert_eq!(
        last.headers.get("if-range").map(String::as_str),
        Some("\"v1\"")
    );
    assert!(!env.dest.join("archive.zip").exists());

    let o = env.run(&["--keep-archive", "--yes", &url]);
    assert_eq!(o.status.code(), Some(0), "{}", text(&o));
    assert_extracted(&env.dest, &new_files);
    assert_eq!(std::fs::read(env.dest.join("archive.zip")).unwrap(), new);
}

#[test]
fn refuses_a_get_whose_length_differs_from_head() {
    let zip = make_zip(&files(9));
    let server = Server::start(zip.clone());
    server.with(|s| s.head_len = Some(zip.len() as u64 + 10));
    let env = Env::new();
    let o = env.run(&["--yes", &server.url("/archive.zip")]);
    assert_eq!(o.status.code(), Some(1), "{}", text(&o));
    assert!(text(&o).contains("two sizes"), "{}", text(&o));
    assert!(!env.partial().exists());
}

#[test]
fn refuses_a_download_shorter_than_promised() {
    let zip = make_zip(&files(10));
    let server = Server::start(zip.clone());
    // HEAD and the probe agree; the download itself says less.
    server.with(|s| s.get_len = Some(zip.len() as u64 - 1000));
    let env = Env::new();
    let o = env.run(&["--yes", &server.url("/archive.zip")]);
    assert_eq!(o.status.code(), Some(1), "{}", text(&o));
    assert!(text(&o).contains("bytes when checked"), "{}", text(&o));
    assert_eq!(std::fs::metadata(env.partial()).unwrap().len(), 0);
    assert!(!env.dest.join("archive.zip").exists());
}

#[test]
fn a_sha256_mismatch_extracts_nothing_and_keeps_the_download() {
    let files = files(11);
    let zip = make_zip(&files);
    let server = Server::start(zip.clone());
    let env = Env::new();
    let wrong = "0".repeat(64);
    let o = env.run(&["--yes", "--sha256", &wrong, &server.url("/archive.zip")]);
    assert_eq!(o.status.code(), Some(1), "{}", text(&o));
    assert!(text(&o).contains("SHA-256"), "{}", text(&o));
    assert_eq!(
        std::fs::read(env.partial()).unwrap(),
        zip,
        "left for inspection"
    );
    assert!(!env.dest.join("data").exists());
    assert!(!env.dest.join("archive.zip").exists());

    let o = env.run(&["--forget", &server.url("/archive.zip")]);
    assert_eq!(o.status.code(), Some(0), "{}", text(&o));
    assert!(!env.partial().exists());
    assert_eq!(env.records(), 0);
}

#[test]
fn refuses_content_encoding() {
    let zip = make_zip(&files(12));
    let server = Server::start(zip);
    server.with(|s| s.content_encoding = Some("gzip".into()));
    let env = Env::new();
    for args in [&["--check"][..], &["--yes"][..]] {
        let mut a = args.to_vec();
        let url = server.url("/archive.zip");
        a.push(&url);
        let o = env.run(&a);
        assert_eq!(o.status.code(), Some(1), "{}", text(&o));
        assert!(text(&o).contains("Content-Encoding: gzip"), "{}", text(&o));
    }
    assert!(!env.partial().exists());
    let seen = server.seen();
    assert!(
        seen.iter()
            .all(|r| r.headers.get("accept-encoding").map(String::as_str) == Some("identity")),
        "{seen:?}"
    );
}

#[test]
fn refuses_a_partial_download_it_has_no_record_of() {
    let zip = make_zip(&files(13));
    let server = Server::start(zip);
    let env = Env::new();
    std::fs::create_dir_all(&env.dest).unwrap();
    std::fs::write(env.partial(), b"planted").unwrap();
    let o = env.run(&["--yes", &server.url("/archive.zip")]);
    assert_eq!(o.status.code(), Some(1), "{}", text(&o));
    assert!(text(&o).contains("no record"), "{}", text(&o));
    assert_eq!(std::fs::read(env.partial()).unwrap(), b"planted");
}

#[test]
fn the_token_goes_only_to_the_host_given() {
    let files = files(14);
    let zip = make_zip(&files);
    let cdn = Server::start(zip);
    let origin = Server::start(Vec::new());
    let target = cdn.url("/archive.zip");
    origin.with(|s| {
        s.redirects
            .insert("/get/archive.zip".into(), target.clone());
    });
    let env = Env::new();
    let mut c = Command::new(env!("CARGO_BIN_EXE_hatchzip-link"));
    let o = c
        .args(["--check", "--allow-http", "--token-env", "LINK_TEST_TOKEN"])
        .arg(origin.url("/get/archive.zip"))
        .arg("-o")
        .arg(&env.dest)
        .env("LINK_TEST_TOKEN", "s3cret")
        .env("HATCHZIP_LINK_STATE_DIR", env.state.join("link"))
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(0), "{}", text(&o));
    assert!(!text(&o).contains("s3cret"));
    let at_origin = origin.seen();
    assert!(!at_origin.is_empty());
    assert!(
        at_origin
            .iter()
            .all(|r| r.headers.get("authorization").map(String::as_str) == Some("Bearer s3cret"))
    );
    let at_cdn = cdn.seen();
    assert!(!at_cdn.is_empty());
    assert!(
        at_cdn
            .iter()
            .all(|r| !r.headers.contains_key("authorization"))
    );
}

#[test]
fn refuses_plain_http_unless_allowed() {
    let env = Env::new();
    let o = Command::new(env!("CARGO_BIN_EXE_hatchzip-link"))
        .args(["--check", "http://127.0.0.1:9/a.zip", "-o"])
        .arg(&env.dest)
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(1));
    assert!(text(&o).contains("--allow-http"), "{}", text(&o));
}

#[test]
fn a_finished_download_is_extracted_on_the_next_run_without_downloading_again() {
    let files = files(15);
    let zip = make_zip(&files);
    let server = Server::start(zip);
    let env = Env::new();
    let url = server.url("/archive.zip");
    // A file the archive would replace stops core after the download.
    std::fs::create_dir_all(&env.dest).unwrap();
    std::fs::write(env.dest.join("readme.md"), b"mine").unwrap();
    let o = env.run(&["--yes", &url]);
    assert_eq!(o.status.code(), Some(1), "{}", text(&o));
    assert!(text(&o).contains("already exist"), "{}", text(&o));
    assert!(env.dest.join("archive.zip").exists());
    assert_eq!(env.records(), 1);
    let downloads = server.downloads().len();

    std::fs::remove_file(env.dest.join("readme.md")).unwrap();
    let o = env.run(&["--yes", &url]);
    assert_eq!(o.status.code(), Some(0), "{}", text(&o));
    assert_extracted(&env.dest, &files);
    assert_eq!(
        server.downloads().len(),
        downloads,
        "nothing downloaded again"
    );
    assert_eq!(env.records(), 0);
}
