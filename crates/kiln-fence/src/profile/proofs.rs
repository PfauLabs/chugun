use std::path::{Path, PathBuf};

use proptest::collection::vec;
use proptest::prelude::*;

use super::{Grants, Options, ProfileError};

fn path() -> impl Strategy<Value = PathBuf> {
    vec(prop::sample::select(vec!["a", "b", "c", "d"]), 1..5)
        .prop_map(|parts| PathBuf::from(format!("/work/{}", parts.join("/"))))
}

fn grants() -> impl Strategy<Value = Grants> {
    (
        vec(path(), 0..5),
        vec(path(), 0..3),
        vec(path(), 0..3),
        vec(path(), 0..3),
        prop::option::of(path()),
        vec(path(), 0..3),
    )
        .prop_map(|(roots, images, trees, files, temp, lookups)| Grants {
            exec_dir: PathBuf::from("/state/exec/0123"),
            binary: "t-abc".into(),
            roots,
            temp: temp.map(|t| Path::new("/tmpdir").join(t.strip_prefix("/work").unwrap())),
            images,
            denied_trees: trees,
            denied_files: files,
            lookups,
        })
}

fn literals_of(line: &str) -> Vec<&str> {
    line.split("(literal \"")
        .skip(1)
        .filter_map(|s| s.split_once("\")").map(|(p, _)| p))
        .collect()
}

fn is_sealed(p: &str) -> bool {
    p == "/" || p.starts_with("/System") || p.starts_with("/usr/") || p == "/usr"
}

proptest! {
    #[test]
    fn each_outermost_root_is_granted_once(g in grants()) {
        let p = g.render(Options::default()).unwrap();
        for r in &g.roots {
            let nested = g.roots.iter().any(|o| o != r && r.starts_with(o));
            let needle = format!("(subpath \"{}\")", r.display());
            let n: usize = p.text.lines().filter(|l| l.starts_with("(allow")).map(|l| l.matches(&needle).count()).sum();
            prop_assert_eq!(n, usize::from(!nested), "{}", p.text);
        }
    }

    #[test]
    fn every_deny_kills_and_the_two_operations_are_denied(g in grants()) {
        let p = g.render(Options::default()).unwrap();
        for line in p.text.lines().filter(|l| l.starts_with("(deny")) {
            prop_assert!(line.contains("(with send-signal SIGKILL)"), "{line}");
        }
        prop_assert!(p.text.contains("(deny file-test-existence (with send-signal SIGKILL))\n"));
        prop_assert!(p.text.contains("(deny process-fork (with send-signal SIGKILL))\n"));
        prop_assert!(p.text.contains("(deny default (with send-signal SIGKILL))\n"));
    }

    #[test]
    fn each_allowed_literal_outside_the_sealed_volume_is_keyed(g in grants()) {
        let p = g.render(Options::default()).unwrap();
        let keyed: Vec<&Path> = p.keyed_literals().collect();
        for line in p.text.lines().filter(|l| l.starts_with("(allow")) {
            for lit in literals_of(line).into_iter().filter(|l| !is_sealed(l)) {
                prop_assert!(keyed.contains(&Path::new(lit)), "{lit} missing in {keyed:?}");
            }
        }
    }

    #[test]
    fn denied_paths_come_after_the_grants_that_they_cut(g in grants()) {
        let p = g.render(Options::default()).unwrap();
        let first_deny = p.text.find("(deny file-test-existence file-read-data file-read-metadata (with send-signal SIGKILL) (subpath \"/work");
        let last_root = p.text.rfind("(allow file-test-existence file-read-data file-read-metadata (literal");
        if let (Some(d), Some(r)) = (first_deny, last_root) {
            prop_assert!(r < d);
        }
    }
}

#[test]
fn a_path_that_could_break_the_profile_is_refused() {
    for bad in ["/a\"b", "/a\\b", "/a\nb", "rel"] {
        let g = Grants {
            exec_dir: "/x".into(),
            binary: "b".into(),
            roots: vec![bad.into()],
            ..Grants::default()
        };
        assert!(matches!(
            g.render(Options::default()),
            Err(ProfileError::Unquotable(_) | ProfileError::NotAbsolute(_))
        ));
    }
}

#[test]
fn a_relaxed_option_changes_only_its_own_rule() {
    let g = Grants {
        exec_dir: "/x".into(),
        binary: "b".into(),
        ..Grants::default()
    };
    let strict = g.render(Options::default()).unwrap().text;
    let fork = g
        .render(Options {
            deny_fork: false,
            ..Options::default()
        })
        .unwrap()
        .text;
    assert_eq!(
        fork,
        strict.replace(
            "(deny process-fork (with send-signal SIGKILL))",
            "(allow process-fork)\n(allow process-exec*)\n(allow file-read-data)"
        )
    );
}

#[test]
fn only_reviewed_operations_have_no_path_filter() {
    const REVIEWED: &[&str] = &[
        "(allow process-codesigning* mach-priv-host-port)",
        "(allow system-info)",
    ];
    let g = Grants {
        exec_dir: "/x".into(),
        binary: "b".into(),
        ..Grants::default()
    };
    let listing = Options {
        listing: true,
        ..Options::default()
    };
    let text = g.render(listing).unwrap().text;
    for line in text.lines().filter(|l| l.starts_with("(allow")) {
        let filtered = ["(literal ", "(subpath ", "(sysctl-name"]
            .iter()
            .any(|f| line.contains(f));
        assert!(filtered || REVIEWED.contains(&line), "{line}");
    }
}

#[test]
fn the_second_spelling_of_the_binary_and_its_link_are_granted_and_keyed() {
    let g = Grants {
        exec_dir: "/private/var/folders/ab/T/state/exec/0123".into(),
        binary: "t".into(),
        ..Grants::default()
    };
    let p = g.render(Options::default()).unwrap();
    for lit in ["/var", "/var/folders/ab/T/state/exec/0123/t"] {
        assert!(p.text.contains(&format!("(literal \"{lit}\")")), "{lit}");
        assert!(p.keyed_literals().any(|k| k == Path::new(lit)), "{lit}");
    }
}

#[test]
fn the_default_profile_has_no_system_info_and_no_metadata_of_ancestors() {
    let g = Grants {
        exec_dir: "/a/b/exec/0123".into(),
        binary: "t".into(),
        roots: vec!["/a/c/pkg".into()],
        ..Grants::default()
    };
    let text = g.render(Options::default()).unwrap().text;
    assert!(!text.contains("system-info"));
    assert!(
        text.contains("(allow file-test-existence (literal \"/a\")"),
        "{text}"
    );
}

#[test]
fn the_fork_guard_kills_a_fork_and_allows_the_rest() {
    assert_eq!(
        super::fork_guard(),
        "(version 1)(allow default)(deny process-fork (with send-signal SIGKILL))"
    );
}

#[test]
fn sysctl_is_allowed_by_exact_names_that_the_key_holds() {
    let g = Grants {
        exec_dir: "/x".into(),
        binary: "b".into(),
        ..Grants::default()
    };
    let text = g.render(Options::default()).unwrap().text;
    assert!(!text.contains("sysctl-name-prefix"));
    let line = text
        .lines()
        .find(|l| l.starts_with("(allow sysctl-read"))
        .unwrap();
    let expected = super::SYSCTL_ALLOWED
        .iter()
        .map(|n| format!("(sysctl-name \"{n}\")"))
        .collect::<Vec<_>>()
        .join(" ");
    assert_eq!(line, format!("(allow sysctl-read {expected})"));
    assert_eq!(text.matches("sysctl-read").count(), 1);
    #[cfg(target_os = "macos")]
    for n in super::SYSCTL_ALLOWED {
        assert!(
            crate::host::values().is_none_or(|v| v.iter().any(|(k, _)| k == n)),
            "{n}"
        );
    }
}
