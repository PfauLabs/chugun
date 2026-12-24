use std::fs;
use std::path::{Path, PathBuf};

const CGROUP_ROOT: &str = "/sys/fs/cgroup";

/// `MemAvailable` of the host, bounded by the headroom of each cgroup v2 level above this
/// process that sets `memory.max`. A build in a container or a systemd slice meets the cgroup
/// limit before the host runs out.
pub(super) fn available() -> Option<u64> {
    let host = parse_meminfo(&fs::read_to_string("/proc/meminfo").ok()?)?;
    let headroom = fs::read_to_string("/proc/self/cgroup")
        .ok()
        .and_then(|text| own_cgroup(&text))
        .and_then(|leaf| cgroup_headroom(Path::new(CGROUP_ROOT), &leaf));
    Some(headroom.map_or(host, |h| h.min(host)))
}

fn parse_meminfo(text: &str) -> Option<u64> {
    let line = text.lines().find(|l| l.starts_with("MemAvailable:"))?;
    let mut parts = line.split_whitespace().skip(1);
    let kib: u64 = parts.next()?.parse().ok()?;
    (parts.next() == Some("kB")).then_some(kib << 10)
}

/// The path of the cgroup v2 hierarchy, from the `0::` line.
fn own_cgroup(text: &str) -> Option<PathBuf> {
    let path = text.lines().find_map(|l| l.strip_prefix("0::"))?;
    Some(PathBuf::from(path.trim().trim_start_matches('/')))
}

fn cgroup_headroom(root: &Path, leaf: &Path) -> Option<u64> {
    leaf.ancestors()
        .filter_map(|level| {
            let dir = root.join(level);
            let max = fs::read_to_string(dir.join("memory.max")).ok()?;
            let current = fs::read_to_string(dir.join("memory.current")).ok()?;
            headroom(&max, &current)
        })
        .min()
}

/// `None` for a level without a limit (`max`) or with text that does not parse.
fn headroom(max: &str, current: &str) -> Option<u64> {
    let max: u64 = max.trim().parse().ok()?;
    let current: u64 = current.trim().parse().ok()?;
    Some(max.saturating_sub(current))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_mem_available_in_bytes() {
        let text = "MemTotal:       100 kB\nMemFree:          5 kB\nMemAvailable:    40 kB\n";
        assert_eq!(parse_meminfo(text), Some(40 << 10));
        assert_eq!(parse_meminfo("MemTotal: 100 kB\n"), None);
    }

    #[test]
    fn the_tightest_limited_level_bounds_the_answer() {
        let root = tempfile::tempdir().unwrap();
        let leaf = Path::new("bench.slice/run.scope");
        for (level, max, current) in [
            ("", "max", "0"),
            ("bench.slice", "1000", "400"),
            ("bench.slice/run.scope", "max", "300"),
        ] {
            let dir = root.path().join(level);
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("memory.max"), max).unwrap();
            fs::write(dir.join("memory.current"), current).unwrap();
        }
        assert_eq!(cgroup_headroom(root.path(), leaf), Some(600));
        assert_eq!(
            own_cgroup("0::/bench.slice/run.scope\n"),
            Some(leaf.to_path_buf())
        );
    }
}
