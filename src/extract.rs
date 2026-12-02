//! The hand-off: a downloaded archive is extracted in place by
//! hatchzip-core through the same session calls the `hatchzip` command
//! makes, journal and resume included.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use anyhow::{Result, bail};
use hatchzip_core::archive::storage::Reads;
use hatchzip_core::engine::{self, Job, Outcome, Progress, Run};
use hatchzip_core::human;
use hatchzip_core::session::{self, Output, State, display_name};
use indicatif::{ProgressBar, ProgressStyle};

use crate::{Paused, confirm};

pub enum Ended {
    Extracted,
    NoSpace,
}

pub struct Options<'a> {
    pub dest: &'a Path,
    pub keep: bool,
    pub yes: bool,
    pub keep_free: u64,
    pub quiet: bool,
}

fn say(quiet: bool, s: String) {
    if !quiet {
        println!("{s}");
    }
}

/// Prints core's space plan and returns whether it fits.
fn report(job: &Job, out: &Path, resuming: bool, opts: &Options, keep: bool) -> Result<bool> {
    let plan = session::plan(job, out, resuming, opts.keep_free, keep)?;
    say(
        opts.quiet,
        format!(
            "{}  {}, {} uncompressed in {} entries",
            display_name(job),
            job.format_name,
            human(job.remaining_size()),
            job.item_count()
        ),
    );
    say(
        opts.quiet,
        format!(
            "  available {}, required {} (+{} reserved)",
            human(plan.free),
            human(plan.needed),
            human(plan.keep_free)
        ),
    );
    if !plan.fits {
        println!(
            "Insufficient disk space: {} more is required. Free up space or lower --keep-free. \
             The archive is downloaded and kept; run the same command again to extract it.",
            human((plan.needed + plan.keep_free).saturating_sub(plan.free))
        );
    }
    Ok(plan.fits)
}

fn bar(total: u64, quiet: bool) -> ProgressBar {
    if quiet || !std::io::IsTerminal::is_terminal(&std::io::stderr()) {
        return ProgressBar::hidden();
    }
    let bar = ProgressBar::new(total);
    bar.set_style(
        ProgressStyle::with_template(
            "Extracting [{bar:32}] {binary_bytes}/{binary_total_bytes}  {binary_bytes_per_sec}  eta {eta}",
        )
        .expect("valid template")
        .progress_chars("=> "),
    );
    bar.enable_steady_tick(Duration::from_millis(200));
    bar
}

/// `fresh` runs when core has no journal for the archive yet, before
/// anything is planned: the caller's last chance to check the file.
pub fn extract(
    archive: &Path,
    opts: &Options,
    fresh: &dyn Fn() -> Result<()>,
    stop: &AtomicBool,
) -> Result<Ended> {
    let (primary, paths) = session::locate(archive)?;
    let reads = Arc::new(Reads::default());
    // The same variable the hatchzip command reads, so an encrypted archive
    // can be extracted without the password on the command line.
    let password = std::env::var("HATCHZIP_PASSWORD").ok();
    let state = session::open(
        &primary,
        &paths,
        Output::Named(opts.dest.to_path_buf()),
        None,
        true,
        password.as_deref(),
        &reads,
    )?;
    let (job, journal) = match state {
        State::Orphan(mut journal) => {
            if let Some(warning) = engine::finish_orphaned(&mut journal, &paths)? {
                eprintln!("warning: {warning}");
            }
            say(
                opts.quiet,
                format!(
                    "Extraction complete. Files are in {}.",
                    journal.output.display()
                ),
            );
            return Ok(Ended::Extracted);
        }
        State::Resume(job, journal) => {
            let keep = session::keeps_archive(&journal, opts.keep)?;
            if !report(&job, &journal.output, true, opts, keep)? {
                return Ok(Ended::NoSpace);
            }
            session::clear_uncommitted(&job, &journal.output)?;
            (job, journal)
        }
        State::Fresh(job, out) => {
            fresh()?;
            if let Some(why) = job.in_place_refusal()
                && !opts.keep
            {
                bail!(
                    "{why}. The archive is downloaded at {}; run the command again with \
                     --keep-archive to extract it and keep the archive",
                    archive.display()
                );
            }
            let found = session::existing(&job, &out)?;
            if !found.is_empty() {
                bail!(
                    "{} files the archive would write already exist in {}, such as {}. The \
                     archive is downloaded at {}; extract it with hatchzip extract --replace or \
                     --skip-existing to decide what happens to them",
                    found.len(),
                    out.display(),
                    found[0].display(),
                    archive.display()
                );
            }
            if !report(&job, &out, false, opts, opts.keep)? {
                return Ok(Ended::NoSpace);
            }
            if !opts.keep {
                confirm(
                    &format!(
                        "Extract to {} and remove {} during extraction?",
                        out.display(),
                        display_name(&job)
                    ),
                    opts.yes,
                )?;
            }
            let journal = session::begin(&job, &paths, out, opts.keep, None)?;
            (job, journal)
        }
    };

    let keep = journal.keep;
    let output = journal.output.clone();
    let count = job.item_count();
    let bar = bar(journal.total_size, opts.quiet);
    bar.set_position(journal.total_size.saturating_sub(job.remaining_size()));
    let b = bar.clone();
    let run = Run {
        job,
        journal,
        paths,
        stop,
        progress: Progress {
            on_bytes: Box::new(move |n| b.inc(n)),
            on_commit: Box::new(|_| {}),
        },
        keep_free: opts.keep_free,
    };
    let outcome = run.execute();
    bar.finish_and_clear();
    match outcome? {
        Outcome::Finished(warning) => {
            if let Some(w) = warning {
                eprintln!("warning: {w}");
            }
            let archive = if keep {
                "The archive was kept."
            } else {
                "The archive was removed."
            };
            say(
                opts.quiet,
                format!(
                    "Extraction complete: {count} entries in {}. {archive}",
                    output.display()
                ),
            );
            Ok(Ended::Extracted)
        }
        Outcome::Paused => Err(Paused.into()),
    }
}
