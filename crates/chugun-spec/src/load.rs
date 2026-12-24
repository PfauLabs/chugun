/// The one-minute load average. macOS `sysctl -n vm.loadavg` prints `{ 1.20 1.30 1.40 }`, and
/// Linux `/proc/loadavg` holds `1.20 1.30 1.40 2/345 6789`.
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

#[cfg(not(target_os = "linux"))]
#[must_use]
pub fn load_average() -> Option<f64> {
    let out = std::process::Command::new("sysctl")
        .args(["-n", "vm.loadavg"])
        .output()
        .ok()?;
    parse_load(&String::from_utf8_lossy(&out.stdout))
}

/// A pre-run starts only below this load: `CHUGUN_SPEC_LOAD_LIMIT`, or the number of CPUs.
#[must_use]
pub fn limit() -> f64 {
    std::env::var("CHUGUN_SPEC_LOAD_LIMIT")
        .ok()
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or_else(|| {
            std::thread::available_parallelism().map_or(1.0, |n| {
                f64::from(u32::try_from(n.get()).unwrap_or(u32::MAX))
            })
        })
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
