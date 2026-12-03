//! Download mode: the archive goes to a temporary name on the destination
//! disk, with resume, and is checked before hatchzip-core sees it.

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use indicatif::{ProgressBar, ProgressStyle};
use sha2::{Digest, Sha256};
use ureq::http::{StatusCode, Uri};

use crate::http::{Client, Facts, Reply, shown, strong};
use crate::record::{Phase, Record};
use crate::{Paused, confirm, name, platform};

/// How often the file is flushed and the record moved forward. A crash
/// loses at most this much.
fn flush_every() -> u64 {
    // The tests make it small, so a dropped connection mid-file has a
    // flushed point before it.
    if cfg!(debug_assertions)
        && let Some(n) = std::env::var("HATCHZIP_LINK_FLUSH_EVERY")
            .ok()
            .and_then(|s| s.parse().ok())
    {
        return n;
    }
    256 << 20
}

/// Test knob: exits at a named durable step, as a crash or a kill would,
/// so the tests can check that the next run picks up from there.
pub fn crash_point(step: &str) {
    if cfg!(debug_assertions) && std::env::var("HATCHZIP_LINK_CRASH_AT").is_ok_and(|s| s == step) {
        std::process::exit(86);
    }
}

/// The way out of a download that can't continue. The URL is not repeated:
/// a signed link's query is a secret, and the person has it already.
fn forget_hint(dest: &Path) -> String {
    format!(
        "Run hatchzip-link --forget with the same URL and -o {} to start over",
        dest.display()
    )
}

/// Opens `path` only if it is the file this computer's record names: not a
/// link to somewhere else, not a second name of another file, and not
/// another file put in its place. `None` when nothing is there.
///
/// Anyone who can write to the destination could swap the download for a
/// link to a file of the person's; truncating and writing it would then
/// damage that file (the GHSA-4cc7 class, reached through the path).
fn open_ours(path: &Path, rec: &Record, write: bool) -> Result<Option<File>> {
    let not_ours = |why: &str| {
        anyhow::anyhow!(
            "{} {why}, so it is not the file this computer downloaded. Nothing was changed. {}",
            path.display(),
            forget_hint(&rec.dir)
        )
    };
    let file = match platform::open_no_follow(path, write) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) if fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink()) => {
            return Err(not_ours("is a link"));
        }
        Err(e) => return Err(e).with_context(|| format!("opening {}", path.display())),
    };
    let me = platform::identity(&file).with_context(|| format!("reading {}", path.display()))?;
    if !me.regular {
        return Err(not_ours("is not a regular file"));
    }
    if me.links != 1 {
        return Err(not_ours("has another name (a hard link)"));
    }
    match rec.file {
        Some(id) if id == me.id => Ok(Some(file)),
        Some(_) => Err(not_ours("was replaced by another file")),
        None => Err(not_ours(
            "was not created by a run this computer has a record of",
        )),
    }
}

pub struct Options<'a> {
    /// The URL as typed, which every request starts from: a signed URL it
    /// redirects to may have expired by the time a resume runs.
    pub typed: &'a str,
    pub url: &'a Uri,
    pub dest: &'a Path,
    pub name: Option<&'a str>,
    /// Lowercase hex.
    pub sha256: Option<&'a str>,
    pub yes: bool,
    pub retries: u32,
    pub quiet: bool,
}

/// The record for this download, or a new one after the checks that a
/// fresh download starts clean.
pub fn prepare(opts: &Options, facts: &Facts) -> Result<Record> {
    if let Some(rec) = Record::load(opts.typed, opts.dest)? {
        if let (Some(given), Some(had)) = (opts.sha256, rec.sha256.as_deref())
            && given != had
        {
            bail!(
                "this download was started with a different --sha256. {}",
                forget_hint(opts.dest)
            );
        }
        let mut rec = rec;
        // Nothing kept yet: what the server says now is what to download.
        if rec.phase == Phase::Downloading && rec.flushed == 0 {
            rec.len = facts.len;
            rec.etag = facts.etag.clone();
            rec.last_modified = facts.last_modified.clone();
            rec.final_url = shown(&facts.url);
        }
        return Ok(rec);
    }
    let name = match opts.name {
        Some(n) => name::sanitize(n)?,
        // The URL the person typed names the file; a redirect target is the
        // server's choice, and for signed download links it is often an ID,
        // so it is only the fallback. Either way it is reduced to one safe
        // name.
        None => name::from_url(opts.url).or_else(|_| name::from_url(&facts.url))?,
    };
    refuse_strays(opts.dest, &name)?;
    Ok(Record {
        url: opts.typed.to_string(),
        final_url: shown(&facts.url),
        dir: opts.dest.to_path_buf(),
        name,
        len: facts.len,
        etag: facts.etag.clone(),
        last_modified: facts.last_modified.clone(),
        flushed: 0,
        sha256: opts.sha256.map(str::to_string),
        digest: None,
        phase: Phase::Downloading,
        file: None,
    })
}

/// A file Link has no record of, under the name it would write, was put
/// there by something else; continuing or replacing it is not Link's call.
fn refuse_strays(dest: &Path, name: &str) -> Result<()> {
    let prefix = format!("{}.hatchzip", name.to_lowercase());
    let lower = name.to_lowercase();
    let Ok(rd) = fs::read_dir(dest) else {
        return Ok(());
    };
    for e in rd.flatten() {
        let n = e.file_name().to_string_lossy().to_lowercase();
        if n == lower || n.starts_with(&prefix) {
            bail!(
                "{} already exists, and this computer has no record of downloading it. Delete \
                 or move it, or pass --name to download under another name. Nothing was \
                 downloaded",
                e.path().display()
            );
        }
    }
    Ok(())
}

/// The SHA-256 of the first `len` bytes of `f`: on resume the prefix is
/// hashed again rather than trusting saved hasher state. Read through the
/// handle already checked, never the path again.
fn hash_prefix(f: &mut File, path: &Path, len: u64) -> Result<Sha256> {
    let mut h = Sha256::new();
    f.seek(SeekFrom::Start(0))?;
    let mut left = len;
    let mut buf = vec![0u8; 1 << 20];
    while left > 0 {
        let want = left.min(buf.len() as u64) as usize;
        let n = f.read(&mut buf[..want])?;
        if n == 0 {
            bail!("{} is shorter than recorded", path.display());
        }
        h.update(&buf[..n]);
        left -= n as u64;
    }
    Ok(h)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn bar(len: u64, quiet: bool) -> ProgressBar {
    if quiet || !std::io::IsTerminal::is_terminal(&std::io::stderr()) {
        return ProgressBar::hidden();
    }
    let bar = ProgressBar::new(len);
    bar.set_style(
        ProgressStyle::with_template(
            "Downloading [{bar:32}] {binary_bytes}/{binary_total_bytes}  {binary_bytes_per_sec}  eta {eta}",
        )
        .expect("valid template")
        .progress_chars("=> "),
    );
    bar.enable_steady_tick(Duration::from_millis(200));
    bar
}

struct Download<'a> {
    opts: &'a Options<'a>,
    rec: Record,
    file: File,
    pos: u64,
    /// Always on: every download is hashed, so an edit made later in place
    /// or a file recreated under the same identity can be told apart.
    hasher: Sha256,
}

impl Download<'_> {
    fn checkpoint(&mut self) -> Result<()> {
        self.file
            .sync_data()
            .with_context(|| format!("flushing {}", self.rec.partial().display()))?;
        self.rec.flushed = self.pos;
        self.rec.save()?;
        if self.pos > 0 {
            crash_point("checkpoint");
        }
        Ok(())
    }

    /// Back to byte 0, after the person agreed: the bytes on disk are of
    /// another version of the file, or of one that can't be checked.
    fn restart(&mut self, why: &str) -> Result<()> {
        confirm(
            &format!(
                "{why} The {} downloaded so far cannot be used. Download it again from the start?",
                hatchzip_core::human(self.pos)
            ),
            self.opts.yes,
        )?;
        self.file.set_len(0)?;
        self.file.seek(SeekFrom::Start(0))?;
        self.pos = 0;
        self.hasher = Sha256::new();
        self.checkpoint()
    }

    fn validator(&self) -> Option<String> {
        self.rec
            .etag
            .clone()
            .filter(|e| strong(e))
            .or_else(|| self.rec.last_modified.clone())
    }

    fn request(&self, client: &Client) -> Result<Reply> {
        let mut headers = vec![("accept-encoding", "identity".to_string())];
        if self.pos > 0 {
            headers.push(("range", format!("bytes={}-", self.pos)));
            if let Some(v) = self.validator() {
                headers.push(("if-range", v));
            }
        }
        client.send(false, self.opts.url, &headers)
    }

    /// Checks a reply before any of its bytes are written, and returns how
    /// many bytes it promises.
    fn accept(&mut self, reply: &Reply) -> Result<u64> {
        reply.refuse_encoding()?;
        match reply.status {
            StatusCode::PARTIAL_CONTENT if self.pos > 0 => {
                let Some((start, end, total)) = reply.content_range() else {
                    bail!(
                        "{} sent a range without a Content-Range header",
                        shown(&reply.url)
                    );
                };
                if start != self.pos || end < start || total.is_some_and(|t| t != self.rec.len) {
                    bail!(
                        "{} sent bytes {start}-{end} of {} when asked for {}- of {}. Nothing \
                         from this reply was written",
                        shown(&reply.url),
                        total.map_or("an unknown total".into(), |t| t.to_string()),
                        self.pos,
                        self.rec.len
                    );
                }
                if let (Some(had), Some(now)) = (self.rec.etag.as_deref(), reply.etag())
                    && strong(had)
                    && had != now
                {
                    bail!(
                        "{} sent a range of a different version of the file (ETag {now}, was \
                         {had})",
                        shown(&reply.url)
                    );
                }
                Ok(end - start + 1)
            }
            StatusCode::OK => {
                // Checked before anything on disk changes, so a bad reply
                // costs no progress.
                let Some(len) = reply.content_length() else {
                    bail!(
                        "{} sent the file without a Content-Length, so its length cannot be \
                         checked. Nothing from this reply was written",
                        shown(&reply.url)
                    );
                };
                if len != self.rec.len {
                    if self.pos == 0 {
                        bail!(
                            "{} now says the file is {len} bytes, but it was {} bytes when \
                             checked. Nothing was written; run the command again to check it \
                             anew",
                            shown(&reply.url),
                            self.rec.len
                        );
                    }
                    // Another size needs the fit check again, which only a
                    // fresh run makes.
                    bail!(
                        "{} now says the file is {len} bytes, but it was {} bytes when the \
                         download started, so the file on the server changed. Nothing from \
                         this reply was written. {}, which checks the new file's size first",
                        shown(&reply.url),
                        self.rec.len,
                        forget_hint(&self.rec.dir)
                    );
                }
                if self.pos > 0 {
                    // If-Range sends the whole file when it changed, and a
                    // server without ranges always does.
                    let why = if self.validator().is_some() {
                        "The file on the server changed since the download started."
                    } else {
                        "The server does not support resuming."
                    };
                    self.restart(why)?;
                    self.rec.etag = reply.etag();
                    self.rec.last_modified = reply.last_modified();
                    self.rec.final_url = shown(&reply.url);
                    self.rec.save()?;
                }
                Ok(len)
            }
            s => bail!("{} answered {s}", shown(&reply.url)),
        }
    }

    /// Copies one reply's body. Returns the error that ended it early, if
    /// the connection dropped.
    fn copy(
        &mut self,
        reply: Reply,
        promised: u64,
        bar: &ProgressBar,
        stop: &AtomicBool,
    ) -> Result<Option<std::io::Error>> {
        let every = flush_every();
        let mut since = 0u64;
        let mut got = 0u64;
        let mut body = reply.body.into_reader();
        let mut buf = vec![0u8; 1 << 20];
        loop {
            if stop.load(Ordering::Relaxed) {
                self.checkpoint()?;
                return Err(Paused.into());
            }
            let n = match body.read(&mut buf) {
                Ok(0) => return Ok(None),
                Ok(n) => n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Ok(Some(e)),
            };
            got += n as u64;
            if got > promised || self.pos + n as u64 > self.rec.len {
                self.checkpoint()?;
                bail!(
                    "the server sent more bytes than it promised ({promised}); the extra bytes \
                     were not written"
                );
            }
            self.file
                .write_all(&buf[..n])
                .with_context(|| format!("writing {}", self.rec.partial().display()))?;
            self.hasher.update(&buf[..n]);
            self.pos += n as u64;
            since += n as u64;
            bar.set_position(self.pos);
            if since >= every {
                self.checkpoint()?;
                since = 0;
            }
        }
    }
}

/// Downloads into `<name>.hatchzip-download`, checks it, and renames it to
/// `<name>`. Returns the archive's path and its record, now in
/// [`Phase::Extracting`].
pub fn run(
    client: &Client,
    opts: &Options,
    mut rec: Record,
    stop: &AtomicBool,
) -> Result<(PathBuf, Record)> {
    let partial = rec.partial();
    fs::create_dir_all(opts.dest).with_context(|| format!("creating {}", opts.dest.display()))?;
    if rec.phase == Phase::Renaming {
        return rename(rec);
    }
    if rec.sha256.is_none() {
        rec.sha256 = opts.sha256.map(str::to_string);
    }
    // The record first: a crash before the file exists leaves a record of
    // nothing, which the next run fills in, not a file nobody vouches for.
    rec.save()?;
    let mut file = match open_ours(&partial, &rec, true)? {
        Some(f) => f,
        None if rec.flushed == 0 => {
            // Never through a link: create_new fails on anything in the way.
            let f = OpenOptions::new()
                .read(true)
                .write(true)
                .create_new(true)
                .open(&partial)
                .with_context(|| format!("creating {}", partial.display()))?;
            let me =
                platform::identity(&f).with_context(|| format!("reading {}", partial.display()))?;
            rec.file = Some(me.id);
            rec.save()?;
            f
        }
        None => bail!(
            "{} is gone, so the download cannot continue. {}",
            partial.display(),
            forget_hint(opts.dest)
        ),
    };
    if file.metadata()?.len() < rec.flushed {
        bail!(
            "{} is shorter than this computer's record of it, so something else changed it. {}",
            partial.display(),
            forget_hint(opts.dest)
        );
    }
    // Anything past the record was written but never flushed and recorded.
    file.set_len(rec.flushed)?;

    let pos = rec.flushed;
    // Hasher state can't be saved portably, so a resume hashes the kept
    // prefix again, through the handle already checked.
    let hasher = if pos > 0 {
        if !opts.quiet {
            eprintln!("Checking the {} kept so far.", hatchzip_core::human(pos));
        }
        hash_prefix(&mut file, &partial, pos)?
    } else {
        Sha256::new()
    };
    let mut d = Download {
        opts,
        rec,
        file,
        pos,
        hasher,
    };
    d.file.seek(SeekFrom::Start(pos))?;

    if d.pos > 0 {
        if d.validator().is_none() && d.rec.sha256.is_none() {
            d.restart(
                "The server gives no strong ETag or Last-Modified date, so resuming could join \
                 bytes from two versions of the file, and no --sha256 was given to catch that.",
            )?;
        } else if !opts.quiet {
            eprintln!(
                "Resuming at {} of {}.",
                hatchzip_core::human(d.pos),
                hatchzip_core::human(d.rec.len)
            );
        }
    }

    let bar = bar(d.rec.len, opts.quiet);
    bar.set_position(d.pos);
    let mut drops = 0;
    while d.pos < d.rec.len {
        let before = d.pos;
        let dropped = match d.request(client) {
            Ok(reply) => {
                let promised = d.accept(&reply)?;
                d.copy(reply, promised, &bar, stop)?
            }
            Err(e) => Some(std::io::Error::other(format!("{e:#}"))),
        };
        if d.pos >= d.rec.len {
            break;
        }
        d.checkpoint()?;
        if d.pos > before {
            drops = 0;
        }
        drops += 1;
        if drops > opts.retries {
            bar.abandon();
            let why = dropped.map_or("the server closed the connection".into(), |e| e.to_string());
            bail!(
                "the download stopped at {} of {}: {why}. Progress is saved; run the same \
                 command to resume",
                hatchzip_core::human(d.pos),
                hatchzip_core::human(d.rec.len)
            );
        }
        bar.suspend(|| {
            if !opts.quiet {
                eprintln!(
                    "The connection dropped at {}; resuming.",
                    hatchzip_core::human(d.pos)
                );
            }
        });
        std::thread::sleep(Duration::from_millis(250 * drops as u64));
    }
    bar.finish_and_clear();
    d.file
        .sync_all()
        .with_context(|| format!("flushing {}", partial.display()))?;
    d.rec.flushed = d.pos;
    d.rec.save()?;

    let on_disk = d.file.metadata()?.len();
    if on_disk != d.rec.len {
        bail!(
            "{} is {on_disk} bytes but the server said {}. {}",
            partial.display(),
            d.rec.len,
            forget_hint(opts.dest)
        );
    }
    let got = hex(&d.hasher.clone().finalize());
    if let Some(want) = d.rec.sha256.clone()
        && got != want
    {
        bail!(
            "the download's SHA-256 is {got}, not the {want} given with --sha256. It was not \
             extracted and is left at {} for inspection. Run hatchzip-link --forget with the \
             same URL and -o {} to delete it",
            partial.display(),
            opts.dest.display()
        );
    }
    drop(d.file);
    let mut rec = d.rec;
    rec.digest = Some(got);
    // Before the rename, so a crash at it leaves a record that knows the
    // file may be under either name.
    rec.phase = Phase::Renaming;
    rec.save()?;
    crash_point("record");
    rename(rec)
}

/// The rename from the download's name to the archive's, from
/// [`Phase::Renaming`]: done now, or found done by a run that stopped right
/// after it. Either way the file must be the one this computer downloaded,
/// whole.
pub fn rename(mut rec: Record) -> Result<(PathBuf, Record)> {
    let partial = rec.partial();
    let archive = rec.archive();
    let whole = |f: &File, path: &Path| -> Result<()> {
        let len = f.metadata()?.len();
        if len != rec.len {
            bail!(
                "{} is {len} bytes, but {} were downloaded, so something else changed it. \
                 Nothing was extracted. {}",
                path.display(),
                rec.len,
                forget_hint(&rec.dir)
            );
        }
        Ok(())
    };
    if let Some(f) = open_ours(&partial, &rec, false)? {
        whole(&f, &partial)?;
        drop(f);
        if fs::symlink_metadata(&archive).is_ok() {
            bail!(
                "{} appeared while downloading. Move it away, then run the same command again",
                archive.display()
            );
        }
        fs::rename(&partial, &archive)
            .with_context(|| format!("renaming {} to {}", partial.display(), archive.display()))?;
        platform::sync_dir(&rec.dir).ok();
        crash_point("renamed");
    } else if let Some(f) = open_ours(&archive, &rec, false)? {
        whole(&f, &archive)?;
    } else {
        bail!(
            "neither {} nor {} is there any more, so the download is lost. {}",
            partial.display(),
            archive.display(),
            forget_hint(&rec.dir)
        );
    }
    rec.phase = Phase::Extracting;
    rec.save()?;
    Ok((archive, rec))
}

/// Checks, before hatchzip-core starts on it, that the archive is still the
/// file that was downloaded: same file, whole, and hashing to the digest
/// taken while it streamed in. `given` is a `--sha256` from this run; the
/// digest must match it too, so the person's hash still means "the file I
/// expected". Once core has its journal the archive shrinks as it
/// extracts, and core's own record takes over.
pub fn verify_archive(rec: &Record, given: Option<&str>, quiet: bool) -> Result<()> {
    let archive = rec.archive();
    let Some(mut f) = open_ours(&archive, rec, false)? else {
        bail!(
            "{} is gone, so there is nothing to extract. {}",
            archive.display(),
            forget_hint(&rec.dir)
        );
    };
    let len = f.metadata()?.len();
    if len != rec.len {
        bail!(
            "{} is {len} bytes, but {} were downloaded, so something else changed it. Nothing \
             was extracted. {}",
            archive.display(),
            rec.len,
            forget_hint(&rec.dir)
        );
    }
    let Some(want) = &rec.digest else {
        bail!(
            "this computer has no checksum of {}, so it cannot be checked. Nothing was \
             extracted. {}",
            archive.display(),
            forget_hint(&rec.dir)
        );
    };
    if let Some(given) = given.or(rec.sha256.as_deref())
        && given != want
    {
        bail!(
            "the download's SHA-256 is {want}, not the {given} given with --sha256. Nothing was \
             extracted. {}",
            forget_hint(&rec.dir)
        );
    }
    if !quiet {
        eprintln!("Checking the download.");
    }
    let got = hex(&hash_prefix(&mut f, &archive, rec.len)?.finalize());
    if got != *want {
        bail!(
            "the archive changed after the download ({} no longer matches the SHA-256 taken \
             while it downloaded). Nothing was extracted. {}",
            archive.display(),
            forget_hint(&rec.dir)
        );
    }
    Ok(())
}
