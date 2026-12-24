use std::process::Command;

/// Free, inactive, speculative and purgeable pages. `None` when `vm_stat` is missing or prints
/// text that does not parse.
pub(super) fn available() -> Option<u64> {
    let out = Command::new("vm_stat").output().ok()?;
    parse_vm_stat(&String::from_utf8_lossy(&out.stdout))
}

fn parse_vm_stat(text: &str) -> Option<u64> {
    let page_size: u64 = text
        .lines()
        .next()?
        .split("page size of ")
        .nth(1)?
        .split_whitespace()
        .next()?
        .parse()
        .ok()?;
    let pages = |name: &str| -> Option<u64> {
        let line = text.lines().find(|l| l.starts_with(name))?;
        line.split(':')
            .nth(1)?
            .trim()
            .trim_end_matches('.')
            .parse()
            .ok()
    };
    let total = pages("Pages free")?
        + pages("Pages inactive")?
        + pages("Pages speculative").unwrap_or(0)
        + pages("Pages purgeable").unwrap_or(0);
    Some(total * page_size)
}

#[cfg(test)]
mod tests {
    use super::parse_vm_stat;

    const SAMPLE: &str = "Mach Virtual Memory Statistics: (page size of 16384 bytes)\n\
        Pages free:                               100.\n\
        Pages active:                             999.\n\
        Pages inactive:                            50.\n\
        Pages speculative:                         10.\n\
        Pages purgeable:                            5.\n";

    #[test]
    fn sums_reclaimable_pages_by_page_size() {
        assert_eq!(parse_vm_stat(SAMPLE), Some(165 * 16384));
    }

    #[test]
    fn unknown_text_gives_none() {
        assert_eq!(parse_vm_stat("nope"), None);
    }
}
