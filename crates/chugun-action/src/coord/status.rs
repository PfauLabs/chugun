use std::fmt::Write;
use std::process::ExitCode;

use super::stats::Stats;
use super::{Coord, slot_count};
use crate::error::{Context, Result};
use crate::files::read_if_present;
use crate::services::store_root;

/// `chugun status`: counters from the store and the occupancy of this moment.
pub fn main() -> ExitCode {
    match report() {
        Ok(text) => {
            print!("{text}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("chugun status: {e}");
            ExitCode::FAILURE
        }
    }
}

/// # Errors
/// Returns an error when the store location or the coordination directory fails.
pub(crate) fn report() -> Result<String> {
    let root = store_root()?;
    let totals = Stats::new(&root).totals()?;
    let count = |name: &str| totals.counts.get(name).copied().unwrap_or(0);
    let millis = |name: &str| totals.millis.get(name).copied().unwrap_or(0);
    let coord = Coord::open(&root)?;
    let slots = coord.slots(slot_count());
    let leases = coord.scan_leases()?;
    let mut out = String::new();
    let _ = writeln!(out, "hits {}", count("hit"));
    let _ = writeln!(out, "misses {}", count("miss"));
    let _ = writeln!(out, "slots busy {} of {}", slots.busy()?, slots.count());
    let _ = writeln!(out, "live sessions {}", leases.live);
    for name in ["flight-wait", "slot-wait", "memory-wait", "orphan-wait"] {
        let _ = writeln!(out, "{name} {} waits, {} ms", count(name), millis(name));
    }
    if totals.torn > 0 {
        let _ = writeln!(out, "counter lines cut short {}", totals.torn);
    }
    let _ = writeln!(out, "fallbacks:");
    let fallbacks = root.join("stats").join("fallbacks");
    let text = read_if_present(&fallbacks)
        .context(fallbacks.display())?
        .unwrap_or_default();
    let mut reasons = std::collections::BTreeMap::<&str, u64>::new();
    for line in text.lines() {
        *reasons.entry(line).or_default() += 1;
    }
    for (reason, n) in reasons {
        let _ = writeln!(out, "  {reason} {n}");
    }
    Ok(out)
}
