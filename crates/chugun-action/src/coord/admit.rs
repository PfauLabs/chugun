use std::process;
use std::thread;
use std::time::{Duration, Instant};

use super::slots::{SlotGuard, SlotHandover, slot_count};
use super::stats::{Stat, Stats};
use super::{Coord, memory, trace};
use crate::error::Result;

const SLOT_POLL: Duration = Duration::from_millis(20);
const MEMORY_POLL: Duration = Duration::from_millis(500);

/// A compile slot. The slot ends on drop or on process death.
pub struct Admitted {
    slot: SlotGuard,
    reserve: Option<SlotGuard>,
}

/// The speculative slot of a pre-run call. The wrapper takes it before the flight lock, so a
/// pre-run that waits for it never holds a lock that a real call needs.
pub struct Reserve(SlotGuard);

/// A real call takes any compile slot. A speculative call needs a speculative slot first.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Priority {
    Real,
    Speculative,
}

impl Priority {
    /// `CHUGUN_SPECULATIVE=1` marks a call of a pre-run.
    #[must_use]
    pub fn from_env() -> Self {
        if std::env::var_os("CHUGUN_SPECULATIVE").is_some_and(|v| v == "1") {
            Self::Speculative
        } else {
            Self::Real
        }
    }
}

/// Takes the speculative slot of a speculative call. A real call needs none.
///
/// # Errors
/// Returns an error when a slot lock call fails.
pub fn reserve(coord: &Coord, priority: Priority) -> Result<Option<Reserve>> {
    match priority {
        Priority::Real => Ok(None),
        Priority::Speculative => {
            let slots = coord.speculative_slots(slot_count());
            wait_for_reserve(&slots, process::id() as usize).map(|g| Some(Reserve(g)))
        }
    }
}

impl Admitted {
    /// # Errors
    /// Returns an error when the descriptor cannot be prepared for a child.
    pub fn handover(&self) -> Result<SlotHandover> {
        let handover = self.slot.handover()?;
        match &self.reserve {
            Some(reserve) => Ok(handover.and(reserve.handover()?)),
            None => Ok(handover),
        }
    }
}

/// Waits until free memory is above the floor, then takes a slot.
///
/// The memory wait ends when no other compile holds a slot, because only a finishing
/// compile of chugun can return memory. Without this rule the wait could last forever.
///
/// # Errors
/// Returns an error when a slot lock call fails.
pub fn admit(coord: &Coord, stats: &Stats, reserve: Option<Reserve>) -> Result<Admitted> {
    admit_with(coord, stats, reserve, slot_count())
}

fn admit_with(
    coord: &Coord,
    stats: &Stats,
    reserve: Option<Reserve>,
    count: usize,
) -> Result<Admitted> {
    let slots = coord.slots(count);
    let start = process::id() as usize;
    let floor = memory::min_free_bytes();
    let memory_wait = Instant::now();
    let mut memory_waited = false;
    let shared = coord.memory_answer();
    while memory::available_bytes(&shared).is_some_and(|free| free < floor) && slots.busy()? > 0 {
        memory_waited = true;
        thread::sleep(MEMORY_POLL);
    }
    if memory_waited {
        stats.add(Stat::MemoryWait(memory_wait.elapsed()));
    }
    trace::event(format_args!("mem {}", slots.count()));
    let reserve = reserve.map(|r| r.0);
    let slot_wait = Instant::now();
    let mut slot_waited = false;
    loop {
        if let Some(slot) = slots.try_acquire(start)? {
            if slot_waited {
                stats.add(Stat::SlotWait(slot_wait.elapsed()));
            }
            trace::event(format_args!("slot"));
            return Ok(Admitted { slot, reserve });
        }
        slot_waited = true;
        thread::sleep(SLOT_POLL);
    }
}

/// With one compile slot there is no speculative slot, so the pre-run waits until it is cancelled.
fn wait_for_reserve(reserve: &super::Slots, start: usize) -> Result<SlotGuard> {
    loop {
        if reserve.count() > 0
            && let Some(guard) = reserve.try_acquire(start)?
        {
            return Ok(guard);
        }
        thread::sleep(SLOT_POLL);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_speculative_call_leaves_one_compile_slot_to_a_real_call() {
        let dir = tempfile::tempdir().unwrap();
        let coord = Coord::open(dir.path()).unwrap();
        let stats = Stats::new(dir.path());
        let spec = wait_for_reserve(&coord.speculative_slots(2), 0).unwrap();
        let first = admit_with(&coord, &stats, Some(Reserve(spec)), 2).unwrap();
        let reserve = coord.speculative_slots(2);
        assert!(
            reserve.try_acquire(0).unwrap().is_none(),
            "the one speculative slot is taken"
        );
        let real = admit_with(&coord, &stats, None, 2).unwrap();
        assert_eq!(coord.slots(2).busy().unwrap(), 2);
        drop(first);
        assert!(reserve.try_acquire(0).unwrap().is_some());
        drop(real);
    }
}
