//! `hatchzip-link`: checks whether an archive at a URL fits before
//! downloading it, downloads it with resume, and hands it to hatchzip-core
//! to extract in place.

mod check;
mod download;
mod extract;
mod http;
mod name;
mod platform;
mod record;
mod remote;
mod zipdir;

use std::io::{BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Context, Result, bail};
use clap::Parser;
use hatchzip_core::archive::{Damaged, PasswordNeeded, WrongPassword};

use crate::record::{Phase, Record};

const EXIT_FAILURE: u8 = 1;
const EXIT_NO_SPACE: u8 = 3;
const EXIT_DAMAGED: u8 = 4;
const EXIT_PASSWORD: u8 = 5;
const EXIT_PAUSED: u8 = 130;

static STOP: AtomicBool = AtomicBool::new(false);

/// Stopped by Ctrl+C with progress saved.
#[derive(Debug)]
pub struct Paused;

impl std::fmt::Display for Paused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("stopped. Progress is saved; run the same command to resume")
    }
}

impl std::error::Error for Paused {}

/// Extract an archive from a URL without room for both the archive and its
/// contents: check that it fits, download it with resume, then extract it in
/// place with HatchZip's engine.
#[derive(Parser)]
#[command(version, after_help = AFTER_HELP)]
struct Cli {
    /// A direct https link to the archive's bytes
    url: String,

    /// The folder to extract into; the archive is downloaded there too
    #[arg(short, long, value_name = "DIR", required_unless_present = "forget")]
    output: Option<PathBuf>,

    /// Only report the size and whether it fits; downloads nothing large
    #[arg(long, conflicts_with = "forget")]
    check: bool,

    /// With --check, list the archive's entries when its index can be read
    #[arg(long, requires = "check")]
    list: bool,

    /// Keep the downloaded archive instead of removing it during extraction
    #[arg(long)]
    keep_archive: bool,

    /// The archive's expected SHA-256, checked before anything is extracted
    #[arg(long, value_name = "HEX", value_parser = parse_sha256)]
    sha256: Option<String>,

    /// Confirm removing the archive during extraction, and starting a
    /// download over when the file on the server changed
    #[arg(short, long)]
    yes: bool,

    /// The local file name, instead of the last part of the URL
    #[arg(long, value_name = "NAME")]
    name: Option<String>,

    /// The environment variable holding a bearer token for the server. The
    /// token is sent only to the URL's host, never after a redirect elsewhere
    #[arg(long, value_name = "VAR")]
    token_env: Option<String>,

    /// Allow plain http URLs, which anyone on the way can change
    #[arg(long)]
    allow_http: bool,

    /// Disk space reserved during extraction, so the disk never fills completely
    #[arg(long, value_name = "SIZE", default_value = "2GB", value_parser = parse_size)]
    keep_free: u64,

    /// Times to reconnect after a dropped connection before giving up
    #[arg(long, value_name = "N", default_value_t = 5)]
    retries: u32,

    /// Delete a partial download of URL and this computer's record of it
    #[arg(long)]
    forget: bool,

    /// Print only errors and the verdict
    #[arg(short, long)]
    quiet: bool,
}

const AFTER_HELP: &str = "\
Examples:
  hatchzip-link --check https://example.org/data.zip -o ~/data
  hatchzip-link https://example.org/data.zip -o ~/data --sha256 9f86d08...
  hatchzip-link --forget https://example.org/data.zip -o ~/data

Exit status: 0 done (or fits, with --check), 3 not enough space, 4 damaged \
archive, 5 password needed, 130 stopped with progress saved, 1 any other error.";

fn parse_sha256(s: &str) -> Result<String, String> {
    let s = s.trim().to_ascii_lowercase();
    if s.len() == 64 && s.chars().all(|c| c.is_ascii_hexdigit()) {
        Ok(s)
    } else {
        Err("expected 64 hexadecimal characters".into())
    }
}

/// Sizes like `500MB`, `2GB` or `1.5TB`, in powers of 1000, as HatchZip
/// prints and parses them.
fn parse_size(s: &str) -> Result<u64, String> {
    let s = s.trim();
    let split = s
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(s.len());
    let (num, unit) = s.split_at(split);
    let num: f64 = num
        .parse()
        .map_err(|_| format!("'{s}' is not a valid size, such as 500MB or 2GB"))?;
    let mult = match unit.trim().to_ascii_uppercase().as_str() {
        "" | "B" => 1.0,
        "K" | "KB" => 1e3,
        "M" | "MB" => 1e6,
        "G" | "GB" => 1e9,
        "T" | "TB" => 1e12,
        _ => return Err(format!("unknown unit in '{s}'. Use B, KB, MB, GB or TB")),
    };
    Ok((num * mult) as u64)
}

/// Asks before something that can't be undone. Without a terminal, only
/// `--yes` answers.
pub fn confirm(question: &str, yes: bool) -> Result<()> {
    if yes {
        return Ok(());
    }
    if !std::io::stdin().is_terminal() {
        bail!("{question} Pass --yes to confirm");
    }
    print!("{question} [y/N] ");
    std::io::stdout().flush()?;
    let mut answer = String::new();
    std::io::stdin().lock().read_line(&mut answer)?;
    if !matches!(answer.trim(), "y" | "Y" | "yes") {
        bail!("cancelled");
    }
    Ok(())
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    ctrlc::set_handler(|| {
        if STOP.swap(true, Ordering::Relaxed) {
            // A second Ctrl+C means now.
            std::process::exit(EXIT_PAUSED as i32);
        }
        eprintln!("\nStopping after the current step. Press Ctrl+C again to quit at once.");
    })
    .ok();
    match run(&cli) {
        Ok(code) => ExitCode::from(code),
        Err(e) => {
            eprintln!("error: {e:#}");
            ExitCode::from(code_for(&e))
        }
    }
}

fn code_for(e: &anyhow::Error) -> u8 {
    if e.chain().any(|c| c.is::<Paused>()) {
        EXIT_PAUSED
    } else if e
        .chain()
        .any(|c| c.is::<PasswordNeeded>() || c.is::<WrongPassword>())
    {
        EXIT_PASSWORD
    } else if e.chain().any(|c| c.is::<Damaged>()) {
        EXIT_DAMAGED
    } else {
        EXIT_FAILURE
    }
}

fn absolute(p: &Path) -> Result<PathBuf> {
    std::path::absolute(p).with_context(|| format!("resolving {}", p.display()))
}

fn token(cli: &Cli) -> Result<Option<String>> {
    let Some(var) = &cli.token_env else {
        return Ok(None);
    };
    match std::env::var(var) {
        Ok(t) if !t.trim().is_empty() => Ok(Some(t.trim().to_string())),
        _ => bail!("--token-env names {var}, but that environment variable is empty or not set"),
    }
}

fn run(cli: &Cli) -> Result<u8> {
    if cli.forget {
        return forget(cli);
    }
    let dest = absolute(cli.output.as_deref().expect("clap requires -o"))?;
    let (client, url) = http::Client::new(&cli.url, token(cli)?, cli.allow_http)?;
    let mut extract_opts = extract::Options {
        dest: &dest,
        keep: cli.keep_archive,
        yes: cli.yes,
        keep_free: cli.keep_free,
        quiet: cli.quiet,
    };

    // Downloaded already: the rest is hatchzip-core's, journal included.
    if !cli.check
        && let Some(rec) = Record::load(&cli.url, &dest)?
        && rec.phase != Phase::Downloading
    {
        let rec = match rec.phase {
            Phase::Renaming => download::rename(rec)?.1,
            _ => rec,
        };
        if !cli.quiet {
            println!("{} is downloaded; extracting.", rec.archive().display());
        }
        return finish(&rec, &extract_opts, cli.sha256.as_deref());
    }

    let facts = http::probe(&client, &url)?;
    let opts = download::Options {
        typed: &cli.url,
        url: &url,
        dest: &dest,
        name: cli.name.as_deref(),
        sha256: cli.sha256.as_deref(),
        yes: cli.yes,
        retries: cli.retries,
        quiet: cli.quiet,
    };
    let rec = download::prepare(&opts, &facts)?;
    let listing = check::index(&client, &facts);
    let free = check::free_space(&dest)?;
    let fit = check::fit(
        facts.len,
        listing.as_ref().ok().and_then(|l| l.as_ref()),
        free,
        rec.flushed,
        cli.keep_free,
    );
    let shown = if cli.check || !cli.quiet {
        check::show(
            &cli.url,
            &rec.name,
            &facts,
            &listing,
            &dest,
            &fit,
            cli.keep_archive,
            cli.list,
        )
    } else {
        check::Shown {
            fits: fit.fits(cli.keep_archive),
        }
    };
    if cli.check {
        return Ok(if shown.fits { 0 } else { EXIT_NO_SPACE });
    }
    if !shown.fits {
        println!("Not enough space; nothing was downloaded. Free up space or lower --keep-free.");
        return Ok(EXIT_NO_SPACE);
    }
    if let Ok(Some(l)) = &listing
        && l.encrypted()
        && std::env::var_os("HATCHZIP_PASSWORD").is_none()
    {
        bail!(
            "the archive is encrypted. Set HATCHZIP_PASSWORD to its password, then run the \
             command again. Nothing was downloaded"
        );
    }

    if let Ok(Some(l)) = &listing
        && !early_check_skipped()
    {
        let found = check::existing(l, &dest);
        if let Some(first) = found.first() {
            bail!(
                "{} files the archive would write already exist in {}, such as {}. Nothing was \
                 downloaded; move or delete them, or extract into another folder with -o",
                found.len(),
                dest.display(),
                first.display()
            );
        }
    }

    // Asked now rather than after a long download that a script without
    // --yes would then fail at.
    if !cli.keep_archive {
        confirm(
            &format!(
                "Download into {} and remove {} as it is extracted?",
                dest.display(),
                rec.name
            ),
            cli.yes,
        )?;
        extract_opts.yes = true;
    }

    let (_, rec) = download::run(&client, &opts, rec, &STOP)?;
    download::crash_point("handoff");
    finish(&rec, &extract_opts, cli.sha256.as_deref())
}

/// Test knob: lets a run past the early check, so the tests can still reach
/// core's own refusal after a download.
fn early_check_skipped() -> bool {
    cfg!(debug_assertions) && std::env::var_os("HATCHZIP_LINK_SKIP_EARLY_CHECK").is_some()
}

/// Hands the archive to core. Until core has its own journal, the archive
/// is hashed again and checked against the record first.
fn finish(rec: &Record, opts: &extract::Options, given: Option<&str>) -> Result<u8> {
    let check = || download::verify_archive(rec, given, opts.quiet);
    match extract::extract(&rec.archive(), opts, &check, &STOP)? {
        extract::Ended::Extracted => {
            rec.delete()?;
            Ok(0)
        }
        extract::Ended::NoSpace => Ok(EXIT_NO_SPACE),
    }
}

fn forget(cli: &Cli) -> Result<u8> {
    let dest = cli.output.as_deref().map(absolute).transpose()?;
    let mut found = 0;
    for (_, rec) in Record::all()? {
        if rec.url != cli.url || dest.as_ref().is_some_and(|d| *d != rec.dir) {
            continue;
        }
        found += 1;
        let partial = rec.partial();
        // Only a regular file: never follow a link someone put in its place.
        if fs_is_file(&partial) {
            std::fs::remove_file(&partial)
                .with_context(|| format!("deleting {}", partial.display()))?;
            println!("Deleted {}.", partial.display());
        }
        if rec.phase == Phase::Extracting {
            println!(
                "{} was already being extracted; it is left to HatchZip. Run hatchzip extract or \
                 hatchzip restore on it.",
                rec.archive().display()
            );
        }
        rec.delete()?;
    }
    // Without the query, which for a signed link is a secret.
    let url = cli
        .url
        .parse()
        .map_or_else(|_| "that URL".to_string(), |u| http::shown(&u));
    if found == 0 {
        println!("This computer has no record of downloading {url}.");
    } else {
        println!("Forgot {url}.");
    }
    Ok(0)
}

fn fs_is_file(p: &Path) -> bool {
    std::fs::symlink_metadata(p).is_ok_and(|m| m.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    #[test]
    fn command_line_is_well_formed() {
        Cli::command().debug_assert();
    }

    #[test]
    fn hashes_parse() {
        assert!(parse_sha256(&"A".repeat(64)).is_ok());
        assert!(parse_sha256("abc").is_err());
        assert!(parse_sha256(&"g".repeat(64)).is_err());
    }
}
