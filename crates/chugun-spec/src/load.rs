#[cfg(windows)]
use std::{io, thread, time::Duration};

#[cfg(windows)]
use chugun_action::log::{Event, Log};
#[cfg(windows)]
use chugun_action::services::store_root;
#[cfg(windows)]
use chugun_store::os::{self, SystemTimes};

#[cfg(windows)]
const SAMPLE: Duration = Duration::from_millis(250);

/// The one-minute load average. macOS `sysctl -n vm.loadavg` prints `{ 1.20 1.30 1.40 }`, and
/// Linux `/proc/loadavg` holds `1.20 1.30 1.40 2/345 6789`.
#[cfg(any(unix, test))]
#[must_use]
pub fn parse_load(text: &str) -> Option<f64> {
    text.trim()
        .trim_start_matches('{')
        .split_whitespace()
        .next()?
        .parse()
        .ok()
}

#[cfg(target_os = "linux")]
#[must_use]
pub fn load_average() -> Option<f64> {
    parse_load(&std::fs::read_to_string("/proc/loadavg").ok()?)
}

#[cfg(all(unix, not(target_os = "linux")))]
#[must_use]
pub fn load_average() -> Option<f64> {
    let out = std::process::Command::new("sysctl")
        .args(["-n", "vm.loadavg"])
        .output()
        .ok()?;
    parse_load(&String::from_utf8_lossy(&out.stdout))
}

#[cfg(windows)]
#[must_use]
pub fn load_average() -> Option<f64> {
    match sample() {
        Ok((before, after)) => busy_cpus(before, after, cpus()),
        Err(e) => {
            let store = store_root().ok();
            let failed = format_args!("cannot measure the load: {e}");
            Log::new(store.as_deref()).event(Event::Degraded, "-", &failed);
            None
        }
    }
}

#[cfg(windows)]
fn sample() -> io::Result<(SystemTimes, SystemTimes)> {
    let before = os::system_times()?;
    thread::sleep(SAMPLE);
    Ok((before, os::system_times()?))
}

#[cfg(windows)]
fn busy_cpus(before: SystemTimes, after: SystemTimes, cpus: f64) -> Option<f64> {
    let span = |now: u64, then: u64| {
        now.checked_sub(then)
            .map(|ticks| Duration::from_nanos(ticks.saturating_mul(100)))
    };
    let idle = span(after.idle, before.idle)?;
    let total = span(after.kernel, before.kernel)?.checked_add(span(after.user, before.user)?)?;
    (!total.is_zero()).then(|| (1.0 - idle.div_duration_f64(total)).max(0.0) * cpus)
}

fn cpus() -> f64 {
    std::thread::available_parallelism().map_or(1.0, |n| {
        f64::from(u32::try_from(n.get()).unwrap_or(u32::MAX))
    })
}

/// A pre-run starts only below this load: `CHUGUN_SPEC_LOAD_LIMIT`, or the number of CPUs.
#[must_use]
pub fn limit() -> f64 {
    std::env::var("CHUGUN_SPEC_LOAD_LIMIT")
        .ok()
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or_else(cpus)
}

/// A running pre-run stops itself above twice the start limit.
#[must_use]
pub fn overloaded(limit: f64) -> bool {
    load_average().is_some_and(|load| load > limit * 2.0)
}

#[must_use]
pub fn may_start(limit: f64) -> bool {
    load_average().is_none_or(|load| load < limit)
}

#[cfg(all(test, windows))]
mod tests {
    use chugun_store::os::SystemTimes;

    use super::{busy_cpus, may_start};

    const BEFORE: SystemTimes = SystemTimes {
        idle: 1_000,
        kernel: 5_000,
        user: 2_000,
    };

    fn after(idle: u64, kernel: u64, user: u64) -> SystemTimes {
        SystemTimes {
            idle: BEFORE.idle + idle,
            kernel: BEFORE.kernel + kernel,
            user: BEFORE.user + user,
        }
    }

    #[test]
    fn busy_cpus_are_the_share_of_kernel_and_user_time_that_was_not_idle() {
        assert_eq!(busy_cpus(BEFORE, after(800, 800, 0), 8.0), Some(0.0));
        assert_eq!(busy_cpus(BEFORE, after(200, 500, 300), 8.0), Some(6.0));
        assert_eq!(busy_cpus(BEFORE, after(0, 100, 700), 8.0), Some(8.0));
    }

    #[test]
    fn samples_without_elapsed_time_or_out_of_order_give_no_load() {
        assert_eq!(busy_cpus(BEFORE, BEFORE, 8.0), None);
        assert_eq!(busy_cpus(after(1, 1, 1), BEFORE, 8.0), None);
    }

    #[test]
    fn a_zero_limit_always_defers() {
        assert!(!may_start(0.0));
    }
}
