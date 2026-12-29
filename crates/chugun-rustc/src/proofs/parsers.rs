use std::ffi::OsString;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use chugun_action::roots::{RootName, Roots};
use proptest::collection::vec;
use proptest::prelude::*;

use crate::args;
use crate::depinfo::{
    DepInfo, escape_env, expand_template, unescape_env, with_full_out_dir, without_files,
};
use crate::link::Linkers;
use crate::link_report::{INPUT, LinkReport, NOT_FOUND, OUTPUT, VERSION};

/// The escaping of `escape_dep_filename` in `rustc_interface/src/passes.rs`.
fn rustc_escape_path(path: &str) -> String {
    path.replace(' ', "\\ ")
}

/// The escaping of `escape_dep_env` in `rustc_interface/src/passes.rs`.
fn rustc_escape_env(value: &str) -> String {
    value
        .chars()
        .map(|c| match c {
            '\n' => "\\n".to_owned(),
            '\r' => "\\r".to_owned(),
            '\\' => "\\\\".to_owned(),
            c => c.to_string(),
        })
        .collect()
}

fn roots(target: &str) -> Roots {
    Roots::new(
        Path::new("/cwd"),
        vec![(RootName::new("TARGET"), PathBuf::from(target))],
    )
}

fn ld64_record(opcode: u8, text: &[u8]) -> Vec<u8> {
    let mut r = vec![opcode];
    r.extend_from_slice(text);
    r.push(0);
    r
}

fn spool_entry() -> impl Strategy<Value = crate::spool::Entry> {
    use crate::spool::{Entry, FileFact, Outcome, VERSION};
    (
        ".{0,12}",
        "[0-9a-f]{0,16}",
        prop_oneof![
            Just(Outcome::Hit),
            Just(Outcome::Miss),
            Just(Outcome::Failed)
        ],
        proptest::option::of(any::<i32>()),
        vec(".{0,12}", 0..4),
        vec((".{0,12}", "[0-9a-f]{0,8}"), 0..4),
        ".{0,40}",
    )
        .prop_map(|(label, k1, outcome, exit, argv, files, stderr)| Entry {
            v: VERSION,
            label,
            k1,
            outcome,
            exit,
            argv,
            files: files
                .into_iter()
                .map(|(path, digest)| FileFact { path, digest })
                .collect(),
            stderr,
        })
}

proptest! {
    #[test]
    fn spool_parse_never_panics(bytes in vec(any::<u8>(), 0..128)) {
        let _ = crate::spool::Entry::parse(&bytes);
    }

    #[test]
    fn spool_entry_reads_back_what_the_wrapper_writes(entry in spool_entry()) {
        prop_assert_eq!(crate::spool::Entry::parse(&entry.encode().unwrap()), Some(entry));
    }

    #[test]
    fn spool_parse_refuses_a_foreign_version(entry in spool_entry(), v in 2u32..) {
        let foreign = crate::spool::Entry { v, ..entry };
        prop_assert_eq!(crate::spool::Entry::parse(&serde_json::to_vec(&foreign).unwrap()), None);
    }

    /// Only an executable that emits metadata and no link output becomes a library unit.
    #[test]
    fn a_check_only_executable_is_a_library_unit_and_a_linked_one_is_not(
        kind in proptest::sample::select(vec!["--test", "--crate-type=bin", "--crate-type=proc-macro"]),
        metadata in any::<bool>(),
        link in any::<bool>(),
    ) {
        let mut emit = vec!["dep-info"];
        if metadata { emit.push("metadata"); }
        if link { emit.push("link"); }
        let mut argv: Vec<OsString> = ["--crate-name=a", "--out-dir=o", "m.rs"]
            .iter().map(OsString::from).collect();
        argv.push(format!("--emit={}", emit.join(",")).into());
        argv.push(kind.into());
        let is_macro = kind == "--crate-type=proc-macro";
        let unit = args::classify(&argv);
        match (metadata, link) {
            (true, false) => prop_assert_eq!(unit.unwrap().kind, args::UnitKind::Library),
            (_, true) if metadata => prop_assert!(unit.is_err()),
            (false, true) => {
                let unit = unit.unwrap();
                prop_assert!(unit.is_linked());
                prop_assert_eq!(unit.is_executable(), !is_macro);
                let names = unit.output_names();
                let dylib = unit.link_name();
                prop_assert_eq!(names.iter().any(|(_, name)| *name == dylib), is_macro);
            }
            _ => prop_assert!(unit.is_err()),
        }
    }

    /// rustc makes a dynamic or static library only when it emits link output.
    #[test]
    fn a_dynamic_or_static_library_is_cached_only_as_a_check(
        kinds in proptest::sample::subsequence(vec!["lib", "rlib", "cdylib", "dylib", "staticlib"], 1..=5),
        link in any::<bool>(),
    ) {
        let emit = if link { "--emit=dep-info,metadata,link" } else { "--emit=dep-info,metadata" };
        let mut argv: Vec<OsString> = ["--crate-name=a", "--out-dir=o", emit, "a.rs"]
            .iter().map(OsString::from).collect();
        argv.extend(kinds.iter().map(|kind| format!("--crate-type={kind}").into()));
        let plain = kinds.iter().all(|kind| matches!(*kind, "lib" | "rlib"));
        match args::classify(&argv) {
            Ok(unit) => {
                prop_assert!(plain || !link);
                prop_assert_eq!(unit.kind, args::UnitKind::Library);
            }
            Err(_) => prop_assert!(!plain && link),
        }
    }

    #[test]
    fn only_the_rendering_options_leave_the_key(
        width in proptest::option::of(1u32..400),
        ansi in any::<bool>(),
        short in any::<bool>(),
        urls in any::<bool>(),
        share in any::<bool>(),
    ) {
        let unit = |rendered: bool| {
            let mut json = vec!["artifacts", "future-incompat"];
            let mut argv: Vec<OsString> = ["--crate-name=a", "--crate-type=lib", "--out-dir=o", "--emit=dep-info,metadata", "a.rs"]
                .iter().map(OsString::from).collect();
            if rendered {
                if ansi { json.insert(0, "diagnostic-rendered-ansi"); }
                if short { json.push("diagnostic-short"); }
                if let Some(width) = width { argv.push(format!("--diagnostic-width={width}").into()); }
                if urls { argv.push("-Zterminal-urls=yes".into()); }
            }
            if share { argv.push("-Zshare-generics=y".into()); }
            argv.push(format!("--json={}", json.join(",")).into());
            args::split_rendering(&args::classify(&argv).unwrap().opts).keyed
        };
        let plain = unit(false);
        let keyed = unit(true);
        prop_assert_eq!(format!("{keyed:?}"), format!("{plain:?}"));
        prop_assert_eq!(plain.iter().any(|o| o.flag == "-Z"), share);
    }

    #[test]
    fn classify_never_panics(argv in vec("(-{0,2}[a-zé=:,.\\- ]{0,6})", 0..8)) {
        let argv: Vec<OsString> = argv.into_iter().map(OsString::from).collect();
        let _ = args::classify(&argv);
        let _ = args::proc_macro_call(&argv);
    }

    #[test]
    fn dep_info_parse_never_panics(text in vec(any::<u8>(), 0..64)) {
        let _ = DepInfo::parse(&text);
    }

    /// Paths without a backslash or a line break come back as rustc wrote them. Rustc does
    /// not escape a backslash, so such a path parses to another path. Publish then fails to
    /// hash it, unless that other path exists.
    #[test]
    fn dep_info_files_round_trip(
        files in vec("[a-z/. ]{1,8}", 0..5),
        env in vec(("[A-Z_]{1,4}", "[a-z\\\\\n\r=]{0,4}"), 0..3),
    ) {
        let escaped: Vec<String> = files.iter().map(|f| rustc_escape_path(f)).collect();
        let mut text = format!("/o/x.d: {}\n\n", escaped.join(" "));
        for f in &escaped {
            let _ = writeln!(text, "{f}:");
        }
        for (name, value) in &env {
            let _ = writeln!(text, "# env-dep:{name}={}", rustc_escape_env(value));
        }
        let info = DepInfo::parse(text.as_bytes()).expect("rustc dep-info parses");
        let expected: Vec<PathBuf> = files.iter().map(PathBuf::from).collect();
        prop_assert_eq!(info.files(), expected.as_slice());
        let names: Vec<&str> = info.env_names().collect();
        let want: Vec<&str> = env.iter().map(|(n, _)| n.as_str()).collect();
        prop_assert_eq!(names, want);
    }

    /// Without the dropped files, the text is the text that rustc writes for the other files.
    /// A predicate that drops nothing keeps every byte.
    #[test]
    fn dep_info_without_files_is_the_text_of_the_kept_files(
        files in vec(("[a-z/. ]{1,6}", any::<bool>()), 0..6),
        outputs in 1..3usize,
        env in vec(("[A-Z_]{1,4}", "[a-z\\\\\n\r=:]{0,4}"), 0..3),
        checksums in any::<bool>(),
    ) {
        let mut seen = std::collections::BTreeSet::new();
        let files: Vec<_> = files.into_iter().filter(|(f, _)| seen.insert(f.clone())).collect();
        let rustc_text = |listed: &[&str]| {
            let escaped: Vec<String> = listed.iter().map(|f| rustc_escape_path(f)).collect();
            let mut t = String::new();
            for o in 0..outputs {
                let _ = writeln!(t, "/o/x{o}.d: {}\n", escaped.join(" "));
            }
            for f in &escaped {
                let _ = writeln!(t, "{f}:");
            }
            if !env.is_empty() {
                t.push('\n');
            }
            for (name, value) in &env {
                let _ = writeln!(t, "# env-dep:{name}={}", rustc_escape_env(value));
            }
            if checksums {
                for f in &escaped {
                    let _ = writeln!(t, "# checksum:sha256=ab file_len:1 {f}");
                }
            }
            t
        };
        let all: Vec<&str> = files.iter().map(|(f, _)| f.as_str()).collect();
        let kept: Vec<&str> = files.iter().filter(|(_, d)| !d).map(|(f, _)| f.as_str()).collect();
        let dropped: Vec<PathBuf> = files.iter().filter(|(_, d)| *d).map(|(f, _)| PathBuf::from(f)).collect();
        let text = rustc_text(&all);
        let shown = without_files(text.as_bytes(), |p| dropped.iter().any(|d| d.as_os_str() == p.as_os_str()));
        prop_assert_eq!(String::from_utf8_lossy(&shown), rustc_text(&kept));
        prop_assert_eq!(without_files(text.as_bytes(), |_| false), text.as_bytes());
    }

    /// The texts of a run with a relative output directory become the texts of a run with the
    /// full path. A line of a source or of a diagnostic keeps its bytes.
    #[test]
    fn the_full_out_dir_gives_the_text_that_rustc_writes_for_it(
        lines in vec((0..4usize, "[a-z.]{1,4}"), 0..8),
    ) {
        let text = |dir: &Path| {
            let line = |(kind, name): &(usize, String)| match kind {
                0 => format!("{}: src/lib.rs t/o/{name}", dir.join(name).display()),
                1 => {
                    let path = serde_json::to_string(&dir.join(name)).unwrap();
                    format!(r#"{{"$message_type":"artifact","artifact":{path},"emit":"link"}}"#)
                }
                2 => format!("src/{name}:"),
                _ => format!(r#"{{"$message_type":"diagnostic","message":"t/o/{name}"}}"#),
            };
            lines.iter().map(line).collect::<Vec<_>>().join("\n")
        };
        let (dir, full) = (Path::new("t").join("o"), Path::new("/w").join("t").join("o"));
        let done = with_full_out_dir(text(&dir).as_bytes(), &dir, &full);
        prop_assert_eq!(String::from_utf8_lossy(&done), text(&full));
    }

    /// Only the output directory changes, in both spellings of the option.
    #[test]
    fn another_out_dir_changes_no_other_argument(
        before in vec("--cfg=[a-z]{1,3}", 0..3),
        after in vec("-C[a-z]{1,3}", 0..3),
        joined in any::<bool>(),
    ) {
        let argv = |dir: &str, joined: bool| -> Vec<OsString> {
            let own = if joined { vec![format!("--out-dir={dir}")] } else { vec!["--out-dir".into(), dir.into()] };
            before.iter().cloned().chain(own).chain(after.iter().cloned()).map(OsString::from).collect()
        };
        prop_assert_eq!(args::with_out_dir(&argv("/w/o", joined), Path::new("o")), argv("o", false));
    }

    /// Only the options that change how rustc works go, in each spelling and at each place.
    #[test]
    fn a_plain_front_end_loses_no_other_argument(
        parts in vec((any::<bool>(), 0..8usize), 0..8),
    ) {
        const KEPT: [&[&str]; 8] = [
            &["-Z", "share-generics=y"],
            &["-Zunstable-options"],
            &["-Zcache-proc-macros-other"],
            &["--cfg", "threads=1"],
            &["-Ccodegen-units=1"],
            &["--remap-path-prefix", "-Zcache-proc-macros=/mapped"],
            &["--cfg", "-Zthreads=4"],
            &["--unknown", "--jobs-frontend=4"],
        ];
        const DROPPED: [&[&str]; 5] = [
            &["-Z", "threads=4"],
            &["-Zcache-proc-macros"],
            &["-Z", "cache-proc-macros=yes"],
            &["--jobs-frontend", "4"],
            &["--jobs-frontend=4"],
        ];
        let argv = |with_dropped: bool| -> Vec<OsString> {
            parts
                .iter()
                .filter(|(kept, _)| *kept || with_dropped)
                .flat_map(|(kept, i)| if *kept { KEPT[*i] } else { DROPPED[*i % DROPPED.len()] })
                .map(OsString::from)
                .collect()
        };
        prop_assert_eq!(args::plain_frontend(&argv(true)), argv(false));
    }

    #[test]
    fn dep_info_without_files_never_panics(text in vec(any::<u8>(), 0..64)) {
        let _ = without_files(&text, |p| p.as_os_str().len() % 2 == 0);
    }

    #[test]
    fn env_values_round_trip(value in vec(any::<u8>(), 0..16)) {
        prop_assert_eq!(unescape_env(&escape_env(&value)), value.clone());
        if let Ok(text) = String::from_utf8(value.clone()) {
            prop_assert_eq!(unescape_env(rustc_escape_env(&text).as_bytes()), value);
        }
    }

    #[test]
    fn link_report_parse_never_panics(bytes in vec(any::<u8>(), 0..64)) {
        let _ = LinkReport::parse(&bytes, Linkers::Ld64);
        let _ = LinkReport::parse(&bytes, Linkers::Gnu);
    }

    /// ld64 writes one record per opcode: the byte, the text, and a NUL.
    #[test]
    fn link_report_round_trip(
        records in vec((prop_oneof![Just(VERSION), Just(INPUT), Just(NOT_FOUND), Just(OUTPUT)],
                        "[a-z/.]{0,6}"), 0..8),
    ) {
        let bytes: Vec<u8> =
            records.iter().flat_map(|(op, text)| ld64_record(*op, text.as_bytes())).collect();
        let count = |op: u8| records.iter().filter(|(o, _)| *o == op).count();
        let paths = |op: u8| -> Vec<PathBuf> {
            records.iter().filter(|(o, t)| *o == op && !t.is_empty()).map(|(_, t)| PathBuf::from(t)).collect()
        };
        let empty_path = records.iter().any(|(o, t)| (*o == INPUT || *o == NOT_FOUND) && t.is_empty());
        let complete = count(VERSION) == 1 && count(OUTPUT) == 1 && !empty_path;
        match LinkReport::parse(&bytes, Linkers::Ld64) {
            Some(report) => {
                prop_assert!(complete);
                prop_assert_eq!(report.inputs, paths(INPUT));
                prop_assert_eq!(report.not_found, paths(NOT_FOUND));
            }
            None => prop_assert!(!complete),
        }
    }

    /// The template of a dep-info file expands to the same text under the same roots and
    /// environment, and to the text of the other worktree under its roots.
    #[test]
    fn dep_info_template_expands_back(
        files in vec(("[ab]{0,1}", "[a-z/. ]{1,6}"), 1..4),
        env in vec(("[A-Z]{1,3}", "[a-z\\\\\n=]{0,4}"), 0..3),
    ) {
        let mut seen = std::collections::BTreeSet::new();
        let env: Vec<_> = env.into_iter().filter(|(name, _)| seen.insert(name.clone())).collect();
        let path = |(under, rest): &(String, String), target: &str| {
            if under.is_empty() { format!("src/{rest}") } else { format!("{target}/{rest}") }
        };
        let text = |target: &str| {
            let deps: Vec<String> = files.iter().map(|f| rustc_escape_path(&path(f, target))).collect();
            let mut t = format!("{target}/x.d: {}\n\n", deps.join(" "));
            for (name, value) in &env {
                let _ = writeln!(t, "# env-dep:{name}={}", rustc_escape_env(value));
            }
            t
        };
        let lookup = |name: &str| {
            env.iter().rev().find(|(n, _)| n == name).map(|(_, v)| OsString::from(v))
        };
        let first = text("/w1/target");
        let info = DepInfo::parse(first.as_bytes()).expect("rustc dep-info parses");
        let template = info.template(&roots("/w1/target")).expect("no separator byte");
        let same = expand_template(&template, &roots("/w1/target"), &lookup);
        prop_assert_eq!(same.as_deref(), Some(first.as_bytes()));
        let moved = expand_template(&template, &roots("/w2/target"), &lookup);
        let second = text("/w2/target");
        prop_assert_eq!(moved.as_deref(), Some(second.as_bytes()));
    }
}

#[test]
fn a_probe_of_cargo_is_a_probe_and_never_a_unit() {
    for flag in ["-vV", "-V", "--version", "--print"] {
        let argv: Vec<OsString> = [flag, "--crate-name=a", "--out-dir=o", "m.rs"]
            .iter()
            .map(OsString::from)
            .collect();
        assert!(
            matches!(args::classify(&argv), Err(crate::policy::Unsupported::Probe(f)) if f == flag),
            "{flag}"
        );
    }
}
