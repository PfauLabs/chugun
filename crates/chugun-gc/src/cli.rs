use std::fmt::Write as _;
use std::path::Path;
use std::process::ExitCode;
use std::thread;
use std::time::Duration;

use chugun_action::error::{Context, Result};
use chugun_action::log::{Event, Log};
use chugun_action::run::in_background;
use chugun_action::services::store_root;
use chugun_compact::{Saved, Sizes};
use chugun_store::volume::Volume;

use crate::collect::{Options, collect};
use crate::config::Config;
use crate::report::Report;
use crate::size;

/// How often the compression looks at a directory that a build uses.
const TRIES: u32 = 30;
const PAUSE: Duration = Duration::from_secs(60);

const HELP: &str = "\
Usage: chugun gc [--delete --yes] [--json]

Deletes the records that nothing uses and the store blobs that no record names. A record is
in use while a target directory has a unit that came from it, or while a build runs with it.
chugun does this by itself after a build, at most once per hour.

  --delete  Delete; without it the command prints a report and deletes nothing
  --yes     Required with --delete
  --json    Print machine-readable output

Settings, in ~/.config/chugun/config.toml (or the file that CHUGUN_CONFIG names):

  auto = true      Work in the background after builds: collect, then compress
  compress = true  Compress the store and the target directories in that work
  keep_days = 3    Days that an unused or replaced record stays
  cap_gb = 100     Size limit of the store in GiB
  floor_gb = 20    Free space that the volume of the store keeps, in GiB

Above the cap, or below the floor, the least recently used records go before their time.
CHUGUN_STORE_CAP_GB and CHUGUN_STORE_FLOOR_GB replace the two limits of the file.
";

pub fn main(args: &[String]) -> ExitCode {
    let mut delete = false;
    let mut yes = false;
    let mut json = false;
    for arg in args {
        match arg.as_str() {
            "-h" | "--help" => {
                print!("{HELP}");
                return ExitCode::SUCCESS;
            }
            "--auto" => return auto(),
            "--delete" => delete = true,
            "--yes" | "-y" => yes = true,
            "--json" => json = true,
            other => {
                eprintln!("chugun gc: unknown argument `{other}`\n\n{HELP}");
                return ExitCode::from(2);
            }
        }
    }
    if delete && !yes {
        eprintln!("chugun gc: --delete needs --yes");
        return ExitCode::from(2);
    }
    let config = match Config::load() {
        Ok(config) => config,
        Err(e) => {
            eprintln!("chugun gc: {e}");
            return ExitCode::from(2);
        }
    };
    let options = Options {
        apply: delete,
        keep: config.keep(),
        cap: config.cap(),
    };
    let result = store_root().and_then(|root| {
        let mut report = clean(&root, options)?;
        if delete {
            let sizes = Sizes::of_store(&root).context(root.display())?;
            report.store_after = Some(size::tree(&root, &sizes).context(root.display())?);
        }
        Ok(report)
    });
    match result {
        Ok(report) if json => {
            println!("{:#}", report.to_json());
            ExitCode::SUCCESS
        }
        Ok(report) => {
            print!("{}", report.to_text());
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("chugun gc: {e}");
            ExitCode::FAILURE
        }
    }
}

/// The work that a build starts in the background: the collection, then the compression. The log of the store gets the results.
fn auto() -> ExitCode {
    let Ok(root) = store_root() else {
        return ExitCode::FAILURE;
    };
    let log = Log::new(Some(&root));
    let config = match Config::load() {
        Ok(config) => config,
        Err(e) => {
            log.event(Event::Collected, "gc", &format_args!("failed: {e}"));
            return ExitCode::FAILURE;
        }
    };
    if !config.auto {
        return ExitCode::SUCCESS;
    }
    let mut done = ExitCode::SUCCESS;
    let mut report = |event, label, result: std::result::Result<String, String>| {
        let detail = result.unwrap_or_else(|e| {
            done = ExitCode::FAILURE;
            format!("failed: {e}")
        });
        log.event(event, label, &detail);
    };
    report(Event::Collected, "gc", collected(&root, &config));
    if config.compress {
        report(Event::Compacted, "compact", compacted(&root));
    }
    done
}

/// Deletes the build directories of removed worktrees first, because they hold records.
fn clean(root: &Path, options: Options) -> Result<Report> {
    if options.apply
        && let Some(volume) = Volume::of_store(root)
    {
        volume.prune().context(volume.builds().display())?;
    }
    collect(root, options)
}

fn collected(root: &Path, config: &Config) -> std::result::Result<String, String> {
    let options = Options {
        apply: true,
        keep: config.keep(),
        cap: config.cap(),
    };
    let report = clean(root, options).map_err(|e| e.to_string())?;
    let blobs = report.reclaimed_total();
    let (count, bytes) = (blobs.count, blobs.size.physical);
    Ok(format!("blobs={count} bytes={bytes}"))
}

/// Works at low priority, and not before the collection, because a build can wait for a moment of it. The
/// build that started this process often still runs, so its directory gets more than one try.
fn compacted(root: &Path) -> std::result::Result<String, String> {
    in_background().map_err(|e| e.to_string())?;
    let mut report = chugun_compact::run(root).map_err(|e| e.to_string())?;
    let mut saved = report.store;
    saved.join(report.targets);
    let mut shared = report.shared;
    let mut problems = report.problems;
    for _ in 1..TRIES {
        if report.busy.is_empty() {
            break;
        }
        thread::sleep(PAUSE);
        report = chugun_compact::run_again(root, &report.busy).map_err(|e| e.to_string())?;
        saved.join(report.store);
        saved.join(report.targets);
        shared += report.shared;
        problems.append(&mut report.problems);
    }
    let Saved {
        files,
        before,
        after,
    } = saved;
    let mut line = format!("files={files} bytes={before} now={after} shared={shared}");
    if let Some(first) = problems.first() {
        let _ = write!(line, " problems={} first={first}", problems.len());
    }
    Ok(line)
}
