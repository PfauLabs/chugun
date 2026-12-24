use std::io::{self, BufRead, IsTerminal, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use chugun_action::services::store_root;

use crate::leases::leased_paths;
use crate::profile::{Options, sweep_target, total_reclaim};
use crate::report::{Mode, TargetReport, render_json, render_text};

const HELP: &str = "\
Usage: chugun sweep [--report | --delete] [--json] [--yes] [--min-age <dur>] <target-dir>...

Removes superseded unit versions from Cargo build dirs. Keeps the newest version per unit.

  --report         Print reclaimable size, remove nothing (default)
  --delete         Remove superseded versions; needs --yes or a confirmation
  --json           Print machine-readable output
  --yes            Skip the confirmation for --delete
  --min-age <dur>  Never remove versions newer than this (default 1h; units s, m, h, d)
";

struct Args {
    delete: bool,
    json: bool,
    yes: bool,
    min_age: Duration,
    targets: Vec<String>,
}

pub fn main(args: &[String]) -> ExitCode {
    let stdout = io::stdout();
    let store = store_root().map_err(|e| e.to_string());
    run_in(&store, args, &mut stdout.lock())
}

/// Like `main`, with the store whose leases the delete honours.
pub fn run_in(store: &Result<PathBuf, String>, args: &[String], out: &mut impl Write) -> ExitCode {
    let parsed = match parse(args) {
        Ok(Some(parsed)) => parsed,
        Ok(None) => {
            // Best effort: a closed pipe needs no help text.
            let _ = out.write_all(HELP.as_bytes());
            return ExitCode::SUCCESS;
        }
        Err(message) => {
            eprintln!("chugun sweep: {message}\n\n{HELP}");
            return ExitCode::from(2);
        }
    };
    match execute(store, &parsed, out) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("chugun sweep: {message}");
            ExitCode::FAILURE
        }
    }
}

fn execute(
    store: &Result<PathBuf, String>,
    args: &Args,
    out: &mut impl Write,
) -> Result<(), String> {
    let leased = if args.delete {
        let root = store.as_ref().map_err(Clone::clone)?;
        leased_paths(root).map_err(|e| format!("cannot read the chugun leases: {e}"))?
    } else {
        Vec::new()
    };
    let mut options = Options {
        delete: false,
        min_age: args.min_age,
        leased: &leased,
    };
    let mut reports = scan_all(args, options);
    if args.delete {
        if !args.yes {
            emit(out, &reports, Mode::Report, args.json)?;
            confirm(&reports)?;
        }
        options.delete = true;
        reports = scan_all(args, options);
    }
    let mode = if args.delete {
        Mode::Delete
    } else {
        Mode::Report
    };
    emit(out, &reports, mode, args.json)
}

fn scan_all(args: &Args, options: Options<'_>) -> Vec<TargetReport> {
    args.targets
        .iter()
        .map(|t| sweep_target(std::path::Path::new(t), options))
        .collect()
}

fn emit(
    out: &mut impl Write,
    reports: &[TargetReport],
    mode: Mode,
    json: bool,
) -> Result<(), String> {
    let text = if json {
        let mut s = render_json(reports, mode);
        s.push('\n');
        s
    } else {
        render_text(reports, mode)
    };
    out.write_all(text.as_bytes()).map_err(|e| e.to_string())
}

fn confirm(reports: &[TargetReport]) -> Result<(), String> {
    let total = total_reclaim(reports);
    if !io::stdin().is_terminal() {
        return Err("--delete needs --yes when stdin is not a terminal".to_owned());
    }
    eprint!("Delete {} superseded versions? Type yes: ", total.versions);
    let mut line = String::new();
    io::stdin()
        .lock()
        .read_line(&mut line)
        .map_err(|e| e.to_string())?;
    if line.trim() == "yes" {
        Ok(())
    } else {
        Err("not confirmed".to_owned())
    }
}

fn parse(args: &[String]) -> Result<Option<Args>, String> {
    let mut parsed = Args {
        delete: false,
        json: false,
        yes: false,
        min_age: Duration::from_secs(3600),
        targets: Vec::new(),
    };
    let mut report_flag = false;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "-h" | "--help" => return Ok(None),
            "--report" => report_flag = true,
            "--delete" => parsed.delete = true,
            "--json" => parsed.json = true,
            "--yes" | "-y" => parsed.yes = true,
            "--min-age" => {
                let value = iter.next().ok_or("--min-age needs a value")?;
                parsed.min_age = parse_duration(value)?;
            }
            other => match other.strip_prefix("--min-age=") {
                Some(value) => parsed.min_age = parse_duration(value)?,
                None if other.starts_with('-') => return Err(format!("unknown flag `{other}`")),
                None => parsed.targets.push(other.to_owned()),
            },
        }
    }
    if report_flag && parsed.delete {
        return Err("--report and --delete exclude each other".to_owned());
    }
    if parsed.yes && !parsed.delete {
        return Err("--yes only applies to --delete".to_owned());
    }
    if parsed.targets.is_empty() {
        return Err("no target dir given".to_owned());
    }
    Ok(Some(parsed))
}

/// A number with a unit, or a number of seconds.
fn parse_duration(text: &str) -> Result<Duration, String> {
    const UNITS: [(char, u64); 4] = [('s', 1), ('m', 60), ('h', 3600), ('d', 86400)];
    let (digits, factor) = UNITS
        .into_iter()
        .find_map(|(unit, factor)| Some((text.strip_suffix(unit)?, factor)))
        .unwrap_or((text, 1));
    let n: u64 = digits
        .parse()
        .map_err(|_| format!("bad duration `{text}`"))?;
    n.checked_mul(factor)
        .map(Duration::from_secs)
        .ok_or_else(|| format!("duration `{text}` is too large"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations_parse_with_units_and_default_to_seconds() {
        assert_eq!(parse_duration("90"), Ok(Duration::from_secs(90)));
        assert_eq!(parse_duration("2h"), Ok(Duration::from_secs(7200)));
        assert_eq!(parse_duration("0"), Ok(Duration::ZERO));
        assert!(parse_duration("1w").is_err());
        assert!(parse_duration("h").is_err());
    }
}
