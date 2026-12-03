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
        self.run_with(args, &[])
    }

    fn run_with(&self, args: &[&str], envs: &[(&str, &str)]) -> Output {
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
        c.envs(envs.iter().copied());
        c.output().unwrap()
    }

    fn partial(&self) -> PathBuf {
        self.dest.join("archive.zip.hatchzip-download")
    }

    fn records(&self) -> usize {
        std::fs::read_dir(self.state.join("link")).map_or(0, |d| d.count())
    }
}

/// Lets a run past the early check, to reach core's own refusal after a
/// download.
const SKIP: &[(&str, &str)] = &[("HATCHZIP_LINK_SKIP_EARLY_CHECK", "1")];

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
    let out = text(&o);
    assert!(out.contains("does not fit: needs about "), "{out}");
    assert!(out.contains(" kept free, "), "{out}");
    assert!(out.contains(" more than this disk has"), "{out}");
    assert!(!out.contains("--keep-free)"), "{out}");
}

#[test]
fn check_says_when_it_fits() {
    let server = Server::start(make_zip(&files(2)));
    let env = Env::new();
    let o = env.run(&["--check", &server.url("/archive.zip")]);
    // The test runs with --keep-free 0.
    assert_eq!(o.status.code(), Some(0), "{}", text(&o));
    let out = text(&o);
    assert_eq!(out.matches("fits: needs about ").count(), 2, "{out}");
    assert!(!out.contains("kept free"), "{out}");
}

#[test]
fn existing_files_are_refused_before_anything_is_downloaded() {
    let server = Server::start(make_zip(&files(5)));
    let env = Env::new();
    std::fs::create_dir_all(&env.dest).unwrap();
    std::fs::write(env.dest.join("readme.md"), b"mine").unwrap();
    let o = env.run(&["--yes", &server.url("/archive.zip")]);
    assert_eq!(o.status.code(), Some(1), "{}", text(&o));
    let out = text(&o);
    assert!(
        out.contains("1 files the archive would write already exist"),
        "{out}"
    );
    assert!(out.contains("such as readme.md"), "{out}");
    assert!(out.contains("Nothing was downloaded"), "{out}");
    assert!(
        server.downloads().is_empty(),
        "only the probe and index ranges: {:?}",
        server.seen()
    );
    assert!(!env.dest.join("archive.zip").exists());
    assert!(!env.partial().exists());
    assert_eq!(env.records(), 0);
    assert_eq!(std::fs::read(env.dest.join("readme.md")).unwrap(), b"mine");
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
    let o = env.run_with(&["--yes", &url], SKIP);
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

#[test]
fn asks_before_downloading_when_the_archive_would_be_removed() {
    let zip = make_zip(&files(16));
    let server = Server::start(zip);
    let env = Env::new();
    // No --yes, no --keep-archive, no terminal: it stops before the
    // download, not after it.
    let o = env.run(&[&server.url("/archive.zip")]);
    assert_eq!(o.status.code(), Some(1), "{}", text(&o));
    assert!(text(&o).contains("Pass --yes"), "{}", text(&o));
    assert!(server.downloads().is_empty(), "{:?}", server.seen());
    assert!(!env.partial().exists());
}

#[test]
fn refuses_a_range_with_more_bytes_than_it_promised() {
    let zip = make_zip(&files(17));
    let server = Server::start(zip.clone());
    server.with(|s| {
        s.drops = vec![100_000];
        s.range_short = 10;
    });
    let env = Env::new();
    let o = env.run(&["--yes", &server.url("/archive.zip")]);
    assert_eq!(o.status.code(), Some(1), "{}", text(&o));
    assert!(
        text(&o).contains("more bytes than it promised"),
        "{}",
        text(&o)
    );
    assert!(!env.dest.join("archive.zip").exists());
    let len = std::fs::metadata(env.partial()).unwrap().len();
    assert!(len < zip.len() as u64, "{len}");
    assert_eq!(std::fs::read(env.partial()).unwrap(), zip[..len as usize]);
}

#[test]
fn a_weak_etag_alone_resumes_only_with_sha256() {
    let files = files(18);
    let zip = make_zip(&files);
    let url_path = "/archive.zip";

    // Without --sha256: starting over needs a yes, and starts from byte 0.
    let server = Server::start(zip.clone());
    server.with(|s| {
        s.etag = Some("W/\"v1\"".into());
        s.last_modified = None;
        s.drops = vec![100_000];
    });
    let env = Env::new();
    let url = server.url(url_path);
    let o = env.run(&["--retries", "0", "--keep-archive", &url]);
    assert_eq!(o.status.code(), Some(1), "{}", text(&o));
    let o = env.run(&["--keep-archive", &url]);
    assert_eq!(o.status.code(), Some(1), "{}", text(&o));
    assert!(text(&o).contains("no strong ETag"), "{}", text(&o));
    assert_eq!(std::fs::metadata(env.partial()).unwrap().len(), 100_000);
    let o = env.run(&["--keep-archive", "--yes", &url]);
    assert_eq!(o.status.code(), Some(0), "{}", text(&o));
    assert_extracted(&env.dest, &files);
    let last = server.downloads().pop().unwrap();
    assert!(!last.headers.contains_key("range"), "{last:?}");

    // With --sha256: a plain Range resume, the hash catches a mix.
    let server = Server::start(zip.clone());
    server.with(|s| {
        s.etag = Some("W/\"v1\"".into());
        s.last_modified = None;
        s.drops = vec![100_000];
    });
    let env = Env::new();
    let url = server.url(url_path);
    let hash = sha(&zip);
    let o = env.run(&["--retries", "0", "--yes", "--sha256", &hash, &url]);
    assert_eq!(o.status.code(), Some(1), "{}", text(&o));
    let o = env.run(&["--yes", "--sha256", &hash, &url]);
    assert_eq!(o.status.code(), Some(0), "{}", text(&o));
    assert_extracted(&env.dest, &files);
    let last = server.downloads().pop().unwrap();
    assert_eq!(
        last.headers.get("range").map(String::as_str),
        Some("bytes=100000-")
    );
    assert!(!last.headers.contains_key("if-range"), "{last:?}");
}

#[test]
fn follows_ten_redirects_and_refuses_a_loop_or_an_eleventh() {
    let zip = make_zip(&files(19));
    let server = Server::start(zip);
    let target = server.url("/archive.zip");
    server.with(|s| {
        s.redirects.insert("/loop".into(), "/loop".into());
        for i in 1..11 {
            s.redirects.insert(format!("/r{i}"), format!("/r{}", i + 1));
        }
        s.redirects.insert("/r11".into(), target.clone());
    });
    let env = Env::new();
    // /r2 to /r11, then the file: ten redirects.
    let o = env.run(&["--check", &server.url("/r2")]);
    assert_eq!(o.status.code(), Some(0), "{}", text(&o));
    for path in ["/r1", "/loop"] {
        let o = env.run(&["--check", &server.url(path)]);
        assert_eq!(o.status.code(), Some(1), "{}", text(&o));
        assert!(
            text(&o).contains("redirected more than 10 times"),
            "{}",
            text(&o)
        );
    }
}

#[test]
fn a_refused_or_dropped_head_falls_back_to_the_ranged_get() {
    let files = files(20);
    let zip = make_zip(&files);
    for (status, hangup) in [(Some(405), false), (Some(403), false), (None, true)] {
        let server = Server::start(zip.clone());
        server.with(|s| {
            s.head_status = status;
            s.head_hangup = hangup;
        });
        let env = Env::new();
        let o = env.run(&["--check", &server.url("/archive.zip")]);
        assert_eq!(
            o.status.code(),
            Some(0),
            "{status:?} {hangup}: {}",
            text(&o)
        );
        assert!(text(&o).contains("4 entries"), "{}", text(&o));
        let o = env.run(&["--yes", &server.url("/archive.zip")]);
        assert_eq!(
            o.status.code(),
            Some(0),
            "{status:?} {hangup}: {}",
            text(&o)
        );
        assert_extracted(&env.dest, &files);
    }
}

#[test]
fn check_against_a_server_without_ranges() {
    let zip = make_zip(&files(21));
    let server = Server::start(zip);
    server.with(|s| s.ranges = false);
    let env = Env::new();
    let o = env.run(&["--check", &server.url("/archive.zip")]);
    assert_eq!(o.status.code(), Some(0), "{}", text(&o));
    assert!(text(&o).contains("Extracted size unknown"), "{}", text(&o));
    assert!(
        text(&o).contains("does not support resuming"),
        "{}",
        text(&o)
    );
}

/// Plants `plant` at the partial's path after a first run left 120,000
/// bytes there, and checks that the next run refuses it and leaves the
/// victim alone.
fn refuses_planted_partial(seed: u32, plant: impl FnOnce(&Path, &Path), why: &str) {
    let zip = make_zip(&files(seed));
    let server = Server::start(zip);
    server.with(|s| s.drops = vec![120_000]);
    let env = Env::new();
    let url = server.url("/archive.zip");
    let o = env.run(&["--yes", "--retries", "0", &url]);
    assert_eq!(o.status.code(), Some(1), "{}", text(&o));
    assert_eq!(std::fs::metadata(env.partial()).unwrap().len(), 120_000);

    let victim = env.state.parent().unwrap().join("victim.bin");
    let precious = noise(200_000, seed + 100);
    std::fs::write(&victim, &precious).unwrap();
    // Made while the partial still exists and renamed over it: after a
    // delete, Linux file systems hand the freed inode number to the next
    // new file, which would leave the two with the same identity.
    let planted = env.dest.join("planted.tmp");
    plant(&victim, &planted);
    std::fs::rename(&planted, env.partial()).unwrap();

    let o = env.run(&["--yes", &url]);
    assert_eq!(o.status.code(), Some(1), "{}", text(&o));
    assert!(text(&o).contains(why), "{}", text(&o));
    assert!(
        std::fs::read(&victim).unwrap() == precious,
        "victim changed"
    );
    assert!(!env.dest.join("archive.zip").exists());
}

#[test]
fn refuses_a_hard_link_planted_at_the_partial() {
    refuses_planted_partial(
        22,
        |victim, partial| std::fs::hard_link(victim, partial).unwrap(),
        "hard link",
    );
}

#[test]
fn refuses_another_file_planted_at_the_partial() {
    refuses_planted_partial(
        23,
        |victim, partial| {
            std::fs::copy(victim, partial).unwrap();
        },
        "replaced by another file",
    );
}

// Symbolic links need no privilege on Unix; on Windows they do, and the
// reparse-point refusal there is the same code path as the hard link test's.
#[cfg(unix)]
#[test]
fn refuses_a_symlink_planted_at_the_partial() {
    refuses_planted_partial(
        24,
        |victim, partial| std::os::unix::fs::symlink(victim, partial).unwrap(),
        "is a link",
    );
}

#[test]
fn a_changed_length_on_resume_keeps_the_progress() {
    let zip = make_zip(&files(25));
    let server = Server::start(zip);
    server.with(|s| s.drops = vec![100_000]);
    let env = Env::new();
    let url = server.url("/archive.zip");
    let o = env.run(&["--yes", "--retries", "0", &url]);
    assert_eq!(o.status.code(), Some(1), "{}", text(&o));

    let mut bigger = files(26);
    bigger.push(("extra.bin".into(), noise(50_000, 99)));
    server.with(|s| {
        s.body = make_zip(&bigger);
        s.etag = Some("\"v2\"".into());
    });
    let o = env.run(&["--yes", &url]);
    assert_eq!(o.status.code(), Some(1), "{}", text(&o));
    assert!(text(&o).contains("now says the file is"), "{}", text(&o));
    assert!(text(&o).contains("--forget"), "{}", text(&o));
    assert_eq!(std::fs::metadata(env.partial()).unwrap().len(), 100_000);
}

#[test]
fn messages_leave_out_the_query() {
    let zip = make_zip(&files(27));
    let server = Server::start(zip);
    let env = Env::new();
    let url = server.url("/archive.zip?sig=s3cret");
    let o = env.run(&["--yes", "--sha256", &"0".repeat(64), &url]);
    assert_eq!(o.status.code(), Some(1), "{}", text(&o));
    assert!(!text(&o).contains("s3cret"), "{}", text(&o));
    let o = env.run(&["--forget", &url]);
    assert_eq!(o.status.code(), Some(0), "{}", text(&o));
    assert!(!text(&o).contains("s3cret"), "{}", text(&o));
}

/// Kills the run at `step`, then checks that the same command finishes the
/// job, downloading no more than `more` times again.
fn survives_a_kill_at(seed: u32, step: &str, more: usize) {
    let files = files(seed);
    let zip = make_zip(&files);
    let server = Server::start(zip.clone());
    let env = Env::new();
    let url = server.url("/archive.zip");
    let hash = sha(&zip);
    let args = ["--yes", "--sha256", hash.as_str(), url.as_str()];
    let o = env.run_with(&args, &[("HATCHZIP_LINK_CRASH_AT", step)]);
    assert_eq!(o.status.code(), Some(86), "{step}: {}", text(&o));
    assert_eq!(env.records(), 1, "{step}");
    let before = server.downloads().len();

    let o = env.run(&args);
    assert_eq!(o.status.code(), Some(0), "{step}: {}", text(&o));
    assert_extracted(&env.dest, &files);
    assert_eq!(env.records(), 0, "{step}");
    assert!(!env.partial().exists(), "{step}");
    assert!(!env.dest.join("archive.zip").exists(), "{step}");
    assert!(
        server.downloads().len() - before <= more,
        "{step}: {:?}",
        server.downloads()
    );
}

#[test]
fn a_kill_after_a_checkpoint_resumes() {
    survives_a_kill_at(28, "checkpoint", 1);
}

#[test]
fn a_kill_after_the_record_before_the_rename_finishes() {
    survives_a_kill_at(29, "record", 0);
}

#[test]
fn a_kill_between_the_rename_and_the_record_finishes() {
    survives_a_kill_at(30, "renamed", 0);
}

#[test]
fn a_kill_at_the_hand_off_finishes() {
    survives_a_kill_at(31, "handoff", 0);
}

#[test]
fn a_kill_after_a_checkpoint_resumes_with_a_range() {
    let zip = make_zip(&files(32));
    let server = Server::start(zip);
    let env = Env::new();
    let url = server.url("/archive.zip");
    let o = env.run_with(
        &["--yes", &url],
        &[("HATCHZIP_LINK_CRASH_AT", "checkpoint")],
    );
    assert_eq!(o.status.code(), Some(86), "{}", text(&o));
    let o = env.run(&["--yes", &url]);
    assert_eq!(o.status.code(), Some(0), "{}", text(&o));
    let last = server.downloads().pop().unwrap();
    assert!(
        last.headers
            .get("range")
            .is_some_and(|r| r.starts_with("bytes=") && r != "bytes=0-"),
        "{last:?}"
    );
}

#[test]
fn an_archive_changed_after_the_download_is_not_extracted() {
    // In place, same file: only the hash can tell.
    let zip = make_zip(&files(33));
    let server = Server::start(zip.clone());
    let env = Env::new();
    let url = server.url("/archive.zip");
    let hash = sha(&zip);
    std::fs::create_dir_all(&env.dest).unwrap();
    std::fs::write(env.dest.join("readme.md"), b"mine").unwrap();
    let o = env.run_with(&["--yes", "--sha256", &hash, &url], SKIP);
    assert_eq!(o.status.code(), Some(1), "{}", text(&o));
    assert!(text(&o).contains("already exist"), "{}", text(&o));
    std::fs::remove_file(env.dest.join("readme.md")).unwrap();
    let archive = env.dest.join("archive.zip");
    let mut changed = zip.clone();
    changed[100] ^= 0xFF;
    {
        use std::io::{Seek, SeekFrom};
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .open(&archive)
            .unwrap();
        f.seek(SeekFrom::Start(0)).unwrap();
        f.write_all(&changed).unwrap();
    }
    let o = env.run(&["--yes", "--sha256", &hash, &url]);
    assert_eq!(o.status.code(), Some(1), "{}", text(&o));
    assert!(
        text(&o).contains("changed after the download"),
        "{}",
        text(&o)
    );
    assert!(!env.dest.join("data").exists());

    // Another file under the name: refused without reading it. It is made
    // while the first still exists and renamed over it: after a delete,
    // Linux file systems hand the freed inode number to the next new file,
    // which would leave the two with the same identity.
    let other = env.dest.join("other.tmp");
    std::fs::write(&other, &zip).unwrap();
    std::fs::rename(&other, &archive).unwrap();
    let o = env.run(&["--yes", "--sha256", &hash, &url]);
    assert_eq!(o.status.code(), Some(1), "{}", text(&o));
    assert!(
        text(&o).contains("replaced by another file"),
        "{}",
        text(&o)
    );
    assert!(!env.dest.join("data").exists());
}

/// Downloads `zip` with a file in the way, so core stops after the download
/// and leaves the archive and its record for the next run.
fn download_and_stop(env: &Env, url: &str) {
    std::fs::create_dir_all(&env.dest).unwrap();
    std::fs::write(env.dest.join("readme.md"), b"mine").unwrap();
    let o = env.run_with(&["--yes", url], SKIP);
    assert_eq!(o.status.code(), Some(1), "{}", text(&o));
    assert!(text(&o).contains("already exist"), "{}", text(&o));
    std::fs::remove_file(env.dest.join("readme.md")).unwrap();
}

fn overwrite_in_place(path: &Path, bytes: &[u8]) {
    let mut f = std::fs::OpenOptions::new().write(true).open(path).unwrap();
    f.write_all(bytes).unwrap();
    f.sync_all().unwrap();
}

#[test]
fn a_same_length_edit_in_place_is_refused_without_sha256() {
    let zip = make_zip(&files(40));
    let server = Server::start(zip.clone());
    let env = Env::new();
    let url = server.url("/archive.zip");
    download_and_stop(&env, &url);
    let mut changed = zip.clone();
    changed[100] ^= 0xFF;
    overwrite_in_place(&env.dest.join("archive.zip"), &changed);
    let o = env.run(&["--yes", &url]);
    assert_eq!(o.status.code(), Some(1), "{}", text(&o));
    assert!(
        text(&o).contains("changed after the download"),
        "{}",
        text(&o)
    );
    assert!(!env.dest.join("data").exists());
}

#[test]
fn an_unchanged_rewrite_passes_and_a_recreated_file_with_other_bytes_does_not() {
    let files = files(41);
    let zip = make_zip(&files);
    let server = Server::start(zip.clone());
    let env = Env::new();
    let url = server.url("/archive.zip");
    download_and_stop(&env, &url);
    let archive = env.dest.join("archive.zip");

    // Same bytes written again: nothing to object to.
    overwrite_in_place(&archive, &zip);

    // Deleted and recreated with the same length but other bytes. Whether
    // the file system reuses the inode number or not, it is refused.
    let mut other = zip.clone();
    other[200] ^= 0x55;
    std::fs::remove_file(&archive).unwrap();
    std::fs::write(&archive, &other).unwrap();
    let o = env.run(&["--yes", &url]);
    assert_eq!(o.status.code(), Some(1), "{}", text(&o));
    assert!(!env.dest.join("data").exists());
    let t = text(&o);
    assert!(
        t.contains("changed after the download") || t.contains("replaced by another file"),
        "{t}"
    );
}

#[test]
fn a_rewrite_with_the_same_bytes_extracts() {
    let files = files(42);
    let zip = make_zip(&files);
    let server = Server::start(zip.clone());
    let env = Env::new();
    let url = server.url("/archive.zip");
    download_and_stop(&env, &url);
    overwrite_in_place(&env.dest.join("archive.zip"), &zip);
    let o = env.run(&["--yes", &url]);
    assert_eq!(o.status.code(), Some(0), "{}", text(&o));
    assert_extracted(&env.dest, &files);
}

#[test]
fn a_resumed_download_records_the_digest_of_the_whole_file() {
    let files = files(43);
    let zip = make_zip(&files);
    let server = Server::start(zip.clone());
    let env = Env::new();
    let url = server.url("/archive.zip");
    let o = env.run_with(
        &["--yes", &url],
        &[("HATCHZIP_LINK_CRASH_AT", "checkpoint")],
    );
    assert_eq!(o.status.code(), Some(86), "{}", text(&o));
    // The resume hashes the kept prefix again, then the new bytes.
    std::fs::write(env.dest.join("readme.md"), b"mine").unwrap();
    let o = env.run_with(&["--yes", &url], SKIP);
    assert_eq!(o.status.code(), Some(1), "{}", text(&o));
    let rec = std::fs::read_dir(env.state.join("link"))
        .unwrap()
        .flatten()
        .map(|e| std::fs::read(e.path()).unwrap())
        .next()
        .unwrap();
    let rec: serde_json::Value = serde_json::from_slice(&rec).unwrap();
    assert_eq!(rec["digest"], sha(&zip));
    let on_disk = std::fs::read(env.dest.join("archive.zip")).unwrap();
    assert_eq!(sha(&on_disk), sha(&zip));
    std::fs::remove_file(env.dest.join("readme.md")).unwrap();
    let o = env.run(&["--yes", &url]);
    assert_eq!(o.status.code(), Some(0), "{}", text(&o));
    assert_extracted(&env.dest, &files);
}

#[test]
fn a_record_without_a_digest_is_refused() {
    let zip = make_zip(&files(44));
    let server = Server::start(zip);
    let env = Env::new();
    let url = server.url("/archive.zip");
    download_and_stop(&env, &url);
    let path = std::fs::read_dir(env.state.join("link"))
        .unwrap()
        .flatten()
        .next()
        .unwrap()
        .path();
    let mut rec: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    rec.as_object_mut().unwrap().remove("digest");
    std::fs::write(&path, serde_json::to_vec(&rec).unwrap()).unwrap();
    let o = env.run(&["--yes", &url]);
    assert_eq!(o.status.code(), Some(1), "{}", text(&o));
    assert!(text(&o).contains("no checksum"), "{}", text(&o));
}

#[test]
fn a_hostile_archive_over_http_writes_nothing_outside() {
    let mut w = zip::ZipWriter::new(Cursor::new(Vec::new()));
    w.start_file("../escaped.txt", SimpleFileOptions::default())
        .unwrap();
    w.write_all(b"outside").unwrap();
    let zip = w.finish().unwrap().into_inner();
    let server = Server::start(zip);
    let env = Env::new();
    let o = env.run(&["--yes", &server.url("/archive.zip")]);
    assert_ne!(o.status.code(), Some(0), "{}", text(&o));
    assert!(!env.dest.parent().unwrap().join("escaped.txt").exists());
}
