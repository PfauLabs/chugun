use std::fs::File;
use std::path::PathBuf;
use std::process::Stdio;
use std::thread;
use std::time::{Duration, Instant};

use super::stats::{Stat, Stats};
use super::{Coord, exclusive, free, open_lock_file, trace};
use crate::digest::K1;
use crate::error::{Context, Result};

/// The flight lock of one key. The holder is the only process that compiles the key.
pub struct Flight {
    lock: File,
    live: PathBuf,
}

const ORPHAN_LOOK: Duration = Duration::from_millis(20);

/// Proof of the exclusive flight lock. The lock ends on drop or on process death.
pub struct Owner {
    _file: File,
    live: File,
}

/// A lock that marks a process as interested in a key. A session holds it shared from before the
/// first lookup of the key until after its manifest line. The collector holds it exclusive.
pub struct Interest {
    _file: File,
}

impl Owner {
    /// Standard input for the compile. The child holds the live lock through it, so the
    /// lock outlives a wrapper that dies while rustc runs.
    ///
    /// # Errors
    /// Returns an error when the descriptor cannot be duplicated.
    pub fn child_stdin(&self) -> Result<Stdio> {
        self.live.try_clone().map(Stdio::from).context("live lock")
    }
}

pub enum Resolved {
    Hit,
    Compile(Owner),
}

impl Coord {
    /// # Errors
    /// Returns an error when the lock file cannot be opened.
    pub fn flight(&self, k1: &K1) -> Result<Flight> {
        let lock = open_lock_file(&self.key_file("flight", k1, "lock"))?;
        let live = self.key_file("flight", k1, "live");
        Ok(Flight { lock, live })
    }

    /// # Errors
    /// Returns an error when the lock file cannot be opened or locked.
    pub fn interest(&self, k1: &K1) -> Result<Interest> {
        let file = open_lock_file(&self.key_file("flight", k1, "interest"))?;
        file.lock_shared().context("interest lock")?;
        trace::event(format_args!("interest"));
        Ok(Interest { _file: file })
    }

    /// For the collector: a key that no session is interested in. A session that comes now waits for
    /// the drop. `None` when a session has the key.
    ///
    /// # Errors
    /// Returns an error when the lock file cannot be opened or locked.
    pub fn sole_interest(&self, k1: &K1) -> Result<Option<Interest>> {
        let file = open_lock_file(&self.key_file("flight", k1, "interest"))?;
        let held = free(&file).context("interest lock")?;
        Ok(held.then_some(Interest { _file: file }))
    }
}

impl Flight {
    /// Takes the exclusive flight lock. A busy lock blocks the call until the lock is free.
    /// One blocking call, not a retry loop, so waiters cannot make the attempts of each
    /// other fail for ever.
    ///
    /// # Errors
    /// Returns an error when the lock call fails.
    fn claim(&self, stats: &Stats) -> Result<()> {
        if !free(&self.lock).context("flight lock")? {
            let start = Instant::now();
            self.lock.lock().context("flight lock")?;
            stats.add(Stat::FlightWait(start.elapsed()));
        }
        trace::event(format_args!("claim won"));
        Ok(())
    }

    /// Waits for the rustc of an owner that died. Only a call that holds the flight lock gets
    /// here, so nobody else takes the live lock between two looks.
    fn await_orphans(self, stats: &Stats) -> Result<Owner> {
        let start = Instant::now();
        let mut waited = false;
        let live = loop {
            if let Some(live) = exclusive(&self.live).context("live lock")? {
                break live;
            }
            waited = true;
            thread::sleep(ORPHAN_LOOK);
        };
        if waited {
            stats.add(Stat::OrphanWait(start.elapsed()));
        }
        trace::event(format_args!("live"));
        Ok(Owner {
            _file: self.lock,
            live,
        })
    }
}

/// Probe steps 2 to 4 of the coordinator protocol. `lookup` returns true on a hit.
/// A caller that gets `Compile` holds the flight lock and has seen a miss after it won.
///
/// # Errors
/// Returns an error when a lock call or the lookup fails.
pub fn resolve(
    flight: Flight,
    stats: &Stats,
    lookup: &mut dyn FnMut() -> Result<bool>,
) -> Result<Resolved> {
    if traced(lookup, "lookup")? {
        return Ok(Resolved::Hit);
    }
    flight.claim(stats)?;
    if traced(lookup, "recheck")? {
        drop(flight);
        trace::event(format_args!("release"));
        return Ok(Resolved::Hit);
    }
    flight.await_orphans(stats).map(Resolved::Compile)
}

fn traced(lookup: &mut dyn FnMut() -> Result<bool>, step: &str) -> Result<bool> {
    let hit = lookup()?;
    trace::event(format_args!("{step} {}", if hit { "hit" } else { "miss" }));
    Ok(hit)
}
