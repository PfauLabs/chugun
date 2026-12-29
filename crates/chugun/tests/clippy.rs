use std::env::consts::EXE_SUFFIX;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use chugun_store::os;
use tempfile::TempDir;

fn write(root: &Path, rel: &str, text: &str) {
    let path = root.join(rel);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

struct Run {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

fn cargo_command(root: &Path, store: Option<&Path>, args: &[&str]) -> Command {
    let mut cmd = Command::new("cargo");
    cmd.args(args)
        .current_dir(root)
        .env("CARGO_INCREMENTAL", "0")
        .env("CLIPPY_TERMINAL_WIDTH", "100")
        .env("CARGO_TERM_COLOR", "never")
        .env_remove("CARGO_TARGET_DIR")
        .env_remove("RUSTC_WRAPPER")
        .env_remove("CARGO_BUILD_RUSTC_WRAPPER");
    if let Some(store) = store {
        cmd.env("RUSTC_WRAPPER", env!("CARGO_BIN_EXE_chugun"))
            .env("CHUGUN_STORE", store)
            .env("CHUGUN_STRICT", "1");
    }
    cmd
}

fn cargo(root: &Path, store: Option<&Path>, args: &[&str]) -> Run {
    let out: Output = cargo_command(root, store, args).output().unwrap();
    Run {
        code: out.status.code(),
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
    }
}

fn events(store: &Path) -> Vec<String> {
    let log = fs::read_to_string(store.join("chugun.log")).unwrap_or_default();
    log.lines()
        .filter_map(|l| {
            let mut w = l.split(' ').skip(2);
            let event = w.next()?;
            let krate = w.next()?.strip_prefix("label=")?;
            matches!(event, "hit" | "miss-published" | "miss-unpublished")
                .then(|| format!("{event} {krate}"))
        })
        .collect()
}

fn workspace(root: &Path, a_source: &str) {
    write(
        root,
        "Cargo.toml",
        "[workspace]\nmembers = [\"a\", \"b\"]\nresolver = \"3\"\n",
    );
    write(
        root,
        "a/Cargo.toml",
        "[package]\nname = \"a\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    write(root, "a/src/lib.rs", a_source);
    write(
        root,
        "b/Cargo.toml",
        "[package]\nname = \"b\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[dependencies]\na = { path = \"../a\" }\n",
    );
    write(root, "b/src/lib.rs", "pub fn b() -> u32 { a::a() + 1 }\n");
}

const NEEDLESS_RETURN: &str = "pub fn a() -> u32 {\n    return 1;\n}\n";

fn diagnostics(run: &Run, root: &Path) -> (Option<i32>, String, String) {
    // JSON doubles the separator of Windows, and a package id is a URL.
    let root = root.to_string_lossy();
    let spellings = [
        root.replace('\\', "\\\\"),
        root.replace('\\', "/"),
        root.into_owned(),
    ];
    let keep = |text: &str| {
        let without = |text: String, root: &String| text.replace(root, "<root>");
        let text = spellings.iter().fold(text.to_owned(), without);
        text.lines()
            .filter(|l| {
                let t = l.trim_start();
                !(t.starts_with("Finished")
                    || t.starts_with("Compiling")
                    || t.starts_with("Checking")
                    || t.starts_with("Blocking"))
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    (run.code, keep(&run.stdout), keep(&run.stderr))
}

fn fixture() -> (TempDir, PathBuf, PathBuf) {
    let dir = TempDir::new().unwrap();
    let base = os::canonical(dir.path()).unwrap();
    let store = base.join("store");
    (dir, base, store)
}

#[test]
fn replayed_clippy_answer_equals_a_real_run_in_another_worktree() {
    let (_dir, base, store) = fixture();
    for tree in ["one", "two", "plain"] {
        workspace(&base.join(tree), NEEDLESS_RETURN);
    }
    let one = base.join("one");
    let two = base.join("two");
    for format in [&["clippy"][..], &["clippy", "--message-format", "json"][..]] {
        let first = cargo(&one, Some(&store), format);
        assert_eq!(first.code, Some(0), "{}", first.stderr);
        assert!(
            first.stdout.contains("needless_return") || first.stderr.contains("needless_return")
        );
        let replayed = cargo(&two, Some(&store), format);
        let real = cargo(&base.join("plain"), None, format);
        assert_eq!(
            diagnostics(&replayed, &two),
            diagnostics(&real, &base.join("plain")),
            "{format:?}"
        );
        fs::remove_dir_all(two.join("target")).unwrap();
        fs::remove_dir_all(base.join("plain/target")).unwrap();
    }
    let events = events(&store);
    assert!(events.contains(&"hit a".to_owned()), "{events:?}");
}

/// clippy names its configuration file by the full path in the dep-info.
#[test]
fn a_configuration_file_in_the_workspace_is_read_in_each_worktree() {
    let (_dir, base, store) = fixture();
    let source =
        "#![warn(clippy::too_many_lines)]\npub fn a() -> u32 {\n    let x = 1;\n    x + 1\n}\n";
    for tree in ["one", "some/more/dirs/two", "literal"] {
        workspace(&base.join(tree), source);
        write(
            &base.join(tree),
            "clippy.toml",
            "too-many-lines-threshold = 1\n",
        );
    }
    let clippy = |tree: &str| {
        let root = base.join(tree);
        let before = events(&store).len();
        let run = cargo(&root, Some(&store), &["clippy"]);
        assert_eq!(run.code, Some(0), "{}", run.stderr);
        let dep_info: String = walk(&root.join("target"))
            .iter()
            .filter(|p| p.extension().is_some_and(|e| e == "d"))
            .map(|p| fs::read_to_string(p).unwrap())
            .collect();
        fs::remove_dir_all(root.join("target")).unwrap();
        let new = events(&store)[before..].to_vec();
        let event = new.into_iter().find(|e| e.ends_with(" a")).unwrap();
        (event, run.stderr.contains("too_many_lines"), dep_info)
    };
    let (event, warns, _) = clippy("one");
    assert_eq!((event.as_str(), warns), ("miss-published a", true));
    let (event, warns, dep_info) = clippy("some/more/dirs/two");
    assert_eq!((event.as_str(), warns), ("hit a", true));
    let own = ["some", "more", "dirs", "two", "clippy.toml"];
    let own: PathBuf = [base.as_path()]
        .into_iter()
        .chain(own.map(Path::new))
        .collect();
    assert!(dep_info.contains(own.to_str().unwrap()), "{dep_info}");
    assert!(
        !dep_info.contains(base.join("one").to_str().unwrap()),
        "{dep_info}"
    );

    write(
        &base,
        "some/more/dirs/two/clippy.toml",
        "too-many-lines-threshold = 9\n",
    );
    let (event, warns, _) = clippy("some/more/dirs/two");
    assert_eq!((event.as_str(), warns), ("miss-published a", false));

    let text = base.join("one/text.txt");
    write(&base, "one/text.txt", "text");
    for tree in ["one", "literal"] {
        let source = format!("pub fn a() -> &'static str {{ include_str!({text:?}) }}\n");
        write(&base.join(tree), "a/src/lib.rs", &source);
        write(&base.join(tree), "b/src/lib.rs", "pub fn b() {}\n");
    }
    assert_eq!(clippy("one").0, "miss-published a");
    assert_ne!(
        clippy("literal").0,
        "hit a",
        "a source names the other worktree"
    );
}

fn walk(dir: &Path) -> Vec<PathBuf> {
    let entries = fs::read_dir(dir).unwrap().map(|e| e.unwrap().path());
    entries
        .flat_map(|p| if p.is_dir() { walk(&p) } else { vec![p] })
        .collect()
}

#[test]
fn a_worktree_at_another_depth_replays_clippy() {
    let (_dir, base, store) = fixture();
    for tree in ["one", "some/more/dirs/two"] {
        let root = base.join(tree);
        workspace(&root, NEEDLESS_RETURN);
        let run = cargo(&root, Some(&store), &["clippy"]);
        assert!(run.stderr.contains("needless_return"), "{}", run.stderr);
    }
    let events = events(&store);
    assert!(events.contains(&"hit a".to_owned()), "{events:?}");
}

/// The fence of clippy starts the driver through system programs, which drop the variables of the
/// loader. Without the watch, a unit with such a macro has no record.
#[cfg(target_os = "macos")]
#[test]
fn what_a_macro_reads_under_clippy_is_a_read_of_the_record() {
    let (_dir, base, store) = fixture();
    for tree in ["one", "two"] {
        let root = base.join(tree);
        workspace(&root, "pub fn a() -> usize { pm::size!() }\n");
        write(
            &root,
            "Cargo.toml",
            "[workspace]\nmembers = [\"a\"]\nexclude = [\"pm\"]\nresolver = \"3\"\n",
        );
        write(
            &root,
            "a/Cargo.toml",
            "[package]\nname = \"a\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[dependencies]\npm = { path = \"../pm\" }\n",
        );
        write(
            &root,
            "pm/Cargo.toml",
            "[package]\nname = \"pm\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[lib]\nproc-macro = true\n",
        );
        write(
            &root,
            "pm/src/lib.rs",
            "#[proc_macro]\npub fn size(_: proc_macro::TokenStream) -> proc_macro::TokenStream {\n\
             let size = std::fs::read(\"data.txt\").unwrap().len();\n\
             if size > 3 { \"{ return 9; }\" } else { \"1\" }.parse().unwrap()\n}\n",
        );
        write(&root, "data.txt", "one");
    }
    let clippy = |tree: &str| {
        let root = base.join(tree);
        let before = events(&store).len();
        let run = cargo(&root, Some(&store), &["clippy", "-p", "a"]);
        assert_eq!(run.code, Some(0), "{}", run.stderr);
        fs::remove_dir_all(root.join("target")).unwrap();
        let new = events(&store)[before..].to_vec();
        new.into_iter().find(|e| e.ends_with(" a")).unwrap()
    };
    assert_eq!(clippy("one"), "miss-published a");
    assert_eq!(clippy("two"), "hit a");
    write(&base, "two/data.txt", "changed");
    assert_eq!(clippy("two"), "miss-published a", "the file changed");
}

#[test]
fn a_clippy_configuration_in_an_ancestor_directory_stops_the_replay() {
    let (_dir, base, store) = fixture();
    let root = base.join("outer/ws");
    let source =
        "#![warn(clippy::too_many_lines)]\npub fn a() -> u32 {\n    let x = 1;\n    x + 1\n}\n";
    workspace(&root, source);
    let quiet = cargo(&root, Some(&store), &["clippy"]);
    assert!(!quiet.stderr.contains("too_many_lines"), "{}", quiet.stderr);
    fs::remove_dir_all(root.join("target")).unwrap();
    assert!(events(&store).iter().any(|e| e == "miss-published a"));

    write(&base, "outer/clippy.toml", "too-many-lines-threshold = 1\n");
    let loud = cargo(&root, Some(&store), &["clippy"]);
    assert!(loud.stderr.contains("too_many_lines"), "{}", loud.stderr);
    fs::remove_dir_all(root.join("target")).unwrap();

    fs::remove_file(base.join("outer/clippy.toml")).unwrap();
    let before = events(&store).len();
    let back = cargo(&root, Some(&store), &["clippy"]);
    assert!(!back.stderr.contains("too_many_lines"), "{}", back.stderr);
    assert_eq!(
        events(&store)[before..].first().map(String::as_str),
        Some("hit a")
    );
}

fn driver_call(root: &Path, store: &Path, env: &[(&str, &str)]) -> (String, Vec<String>) {
    let rustc = Command::new("rustc")
        .args(["--print", "sysroot"])
        .output()
        .unwrap();
    let sysroot = PathBuf::from(String::from_utf8(rustc.stdout).unwrap().trim());
    fs::create_dir_all(root.join("out")).unwrap();
    let before = events(store).len();
    let out = Command::new(env!("CARGO_BIN_EXE_chugun"))
        .arg(sysroot.join(format!("bin/clippy-driver{EXE_SUFFIX}")))
        .arg(sysroot.join(format!("bin/rustc{EXE_SUFFIX}")))
        .args(["--crate-name", "a", "--edition=2021", "a/src/lib.rs"])
        .args([
            "--crate-type",
            "lib",
            "--emit=dep-info,metadata",
            "--out-dir",
        ])
        .arg(root.join("out"))
        .args(["-C", "metadata=a", "-C", "extra-filename=-a"])
        .current_dir(root)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", root)
        .env("CHUGUN_STORE", store)
        .env("CHUGUN_STRICT", "1")
        .env("CARGO_MANIFEST_DIR", root.join("a"))
        .env(
            "CLIPPY_ARGS",
            "__CLIPPY_HACKERY__--no-deps__CLIPPY_HACKERY__",
        )
        .envs(env.iter().copied())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    (
        String::from_utf8_lossy(&out.stderr).into_owned(),
        events(store)[before..].to_vec(),
    )
}

#[test]
fn a_crate_that_became_primary_is_never_answered_by_a_lint_free_record() {
    let (_dir, base, store) = fixture();
    let root = base.join("ws");
    workspace(&root, NEEDLESS_RETURN);
    let (quiet, events) = driver_call(&root, &store, &[]);
    assert!(!quiet.contains("needless_return"), "{quiet}");
    assert_eq!(events, ["miss-published a"]);
    let (loud, events) = driver_call(&root, &store, &[("CARGO_PRIMARY_PACKAGE", "1")]);
    assert!(loud.contains("needless_return"), "{loud}");
    assert_eq!(events, ["miss-published a"]);
    let (again, events) = driver_call(&root, &store, &[]);
    assert!(!again.contains("needless_return"), "{again}");
    assert_eq!(events, ["hit a"]);
    let real = Command::new("rustc")
        .args(["--print", "sysroot"])
        .output()
        .unwrap();
    let spelled = format!("{}/", String::from_utf8(real.stdout).unwrap().trim());
    let (_, events) = driver_call(&root, &store, &[("SYSROOT", &spelled)]);
    assert_eq!(events, ["miss-published a"], "SYSROOT is part of the key");
    let (fix, events) = driver_call(&root, &store, &[("__CARGO_FIX_PLZ", "1")]);
    assert!(!fix.contains("chugun:"), "{fix}");
    assert!(
        events.is_empty(),
        "a cargo fix call leaves no record: {events:?}"
    );
    let (_, events) = driver_call(&root, &store, &[("CLIPPY_DISABLE_DOCS_LINKS", "1")]);
    assert_eq!(
        events,
        ["miss-published a"],
        "every CLIPPY_ variable is keyed"
    );
    for args in [
        "__CLIPPY_HACKERY__--no-deps__CLIPPY_HACKERY__-W__CLIPPY_HACKERY__clippy::cargo__CLIPPY_HACKERY__",
        "-Aclippy::multiple_crate_versions",
    ] {
        let (_, events) = driver_call(&root, &store, &[("CLIPPY_ARGS", args)]);
        assert!(events.is_empty(), "{args}: {events:?}");
    }
    let (_, events) = driver_call(&root, &store, &[("CLIPPY_CONF_DIR", "")]);
    assert!(
        events.is_empty(),
        "an empty CLIPPY_CONF_DIR is not cached: {events:?}"
    );
    let (changed, events) = driver_call(
        &root,
        &store,
        &[("CARGO_PRIMARY_PACKAGE", "1"), ("CLIPPY_ARGS", "")],
    );
    assert!(changed.contains("needless_return"), "{changed}");
    assert_eq!(events, ["miss-published a"]);
}

#[test]
fn a_crate_that_enables_the_cargo_group_is_never_cached() {
    let (_dir, base, store) = fixture();
    let root = base.join("ws");
    workspace(&root, "#![warn(clippy::cargo)]\npub fn a() -> u32 { 1 }\n");
    for source in [
        "#![warn(clippy::cargo)]\npub fn a() -> u32 { 1 }\n",
        "#![cfg_attr(all(), warn(clippy::multiple_crate_versions))]\npub fn a() -> u32 { 1 }\n",
    ] {
        write(&root, "a/src/lib.rs", source);
        let before = events(&store).len();
        for _ in 0..2 {
            let run = cargo(&root, Some(&store), &["clippy"]);
            assert_eq!(run.code, Some(0), "{}", run.stderr);
            fs::remove_dir_all(root.join("target")).unwrap();
        }
        let a: Vec<_> = events(&store)[before..]
            .iter()
            .filter(|e| e.ends_with(" a"))
            .cloned()
            .collect();
        assert_eq!(a, ["miss-unpublished a", "miss-unpublished a"], "{source}");
    }
}

#[test]
fn a_cargo_lint_in_a_spelling_that_no_scan_reads_is_never_cached() {
    let (_dir, base, store) = fixture();
    let root = base.join("ws");
    workspace(
        &root,
        "#![cfg_attr(all(), warn(clippy :: /* odd */ cargo))]\npub fn a() -> u32 { 1 }\n",
    );
    for _ in 0..2 {
        let run = cargo(&root, Some(&store), &["clippy"]);
        assert_eq!(run.code, Some(0), "{}", run.stderr);
        fs::remove_dir_all(root.join("target")).unwrap();
    }
    let log = fs::read_to_string(store.join("chugun.log")).unwrap();
    let forked = log
        .lines()
        .filter(|l| l.contains("miss-unpublished") && l.contains("started a subprocess"))
        .count();
    assert_eq!(forked, 2, "{log}");
    assert!(!events(&store).iter().any(|e| e == "miss-published a"));
}

/// clippy-driver compiles a macro of the workspace, and the start of the linker keeps the macro out
/// of the store. A crate that loads it still needs the sources of the macro when no watch runs.
#[test]
fn a_macro_that_clippy_compiled_is_known_to_the_crates_that_load_it() {
    let (_dir, base, store) = fixture();
    let clippy = |tree: &str| {
        let root = base.join(tree);
        workspace(
            &root,
            "extern crate proc_macro;\n#[proc_macro]\npub fn a(_: proc_macro::TokenStream) -> proc_macro::TokenStream {\n    \"1\".parse().unwrap()\n}\n",
        );
        write(
            &root,
            "a/Cargo.toml",
            "[package]\nname = \"a\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[lib]\nproc-macro = true\n",
        );
        write(&root, "b/src/lib.rs", "pub fn b() -> u32 { a::a!() }\n");
        let mut command = cargo_command(&root, Some(&store), &["clippy"]);
        let out = command.env("CHUGUN_WATCH", "off").output().unwrap();
        assert!(out.status.success(), "{out:?}");
    };
    clippy("one");
    clippy("two");
    let mut of_b = events(&store);
    of_b.retain(|event| event.ends_with(" b"));
    assert_eq!(of_b, ["miss-published b", "hit b"]);
}

/// The macros of sqlx start `cargo metadata`, as this macro starts `echo`. The fork guard would
/// kill the driver for it, so the watch tells the programs of the macro from the ones of clippy.
#[test]
fn a_macro_that_may_start_a_program_does_not_stop_the_cache_of_clippy() {
    let (_dir, base, store) = fixture();
    let home = base.join("cargo-home");
    let pm = home.join("registry/src/index/pm-1.0.0");
    write(
        &pm,
        "Cargo.toml",
        "[package]\nname = \"pm\"\nversion = \"1.0.0\"\nedition = \"2021\"\n[lib]\nproc-macro = true\n",
    );
    let (program, args) = if cfg!(windows) {
        (std::env::var("ComSpec").unwrap(), r#"["/C", "echo 7"]"#)
    } else {
        ("echo".to_owned(), r#"["7"]"#)
    };
    let source = format!(
        "#[proc_macro]\npub fn query(_: proc_macro::TokenStream) -> proc_macro::TokenStream {{\n\
         let echo = std::process::Command::new({program:?}).args({args}).output().unwrap();\n\
         String::from_utf8(echo.stdout).unwrap().trim().parse().unwrap() }}\n"
    );
    write(&pm, "src/lib.rs", &source);
    let list = base.join("allow.toml");
    let effects = r#"["dlsym", "environ", "fork", "posix_spawnp", "waitid", "waitpid"]"#;
    let entry = format!(
        "[[macro]]\nname = \"pm\"\nversion = \"1.0.0\"\nclass = \"watched\"\neffects = {effects}\n"
    );
    fs::write(&list, entry).unwrap();
    let clippy = |tree: &str, attribute: &str| {
        let root = base.join(tree);
        let manifest = format!(
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\
             [dependencies]\npm = {{ path = {pm:?} }}\n"
        );
        write(&root, "Cargo.toml", &manifest);
        let source = format!("{attribute}pub fn a() -> u32 {{\n    return pm::query!();\n}}\n");
        write(&root, "src/lib.rs", &source);
        let mut command = Command::new("cargo");
        command
            .arg("clippy")
            .current_dir(&root)
            .env("CARGO_HOME", &home)
            .env("CARGO_INCREMENTAL", "0")
            .env("RUSTC_WRAPPER", env!("CARGO_BIN_EXE_chugun"))
            .env("CHUGUN_STORE", &store)
            .env("CHUGUN_STRICT", "1")
            .env("CHUGUN_ALLOWLIST", &list)
            .env_remove("CARGO_TARGET_DIR")
            .env_remove("CARGO_BUILD_RUSTC_WRAPPER");
        let out = command.output().unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
        assert!(out.status.success(), "{stderr}");
        assert!(stderr.contains("needless_return"), "{stderr}");
        events(&store).pop().unwrap()
    };
    assert_eq!(clippy("one", ""), "miss-published app");
    assert_eq!(clippy("two", ""), "hit app");
    let odd = "#![cfg_attr(all(), warn(clippy :: /* odd */ cargo))]\n";
    assert_eq!(clippy("three", odd), "miss-unpublished app");
    let log = fs::read_to_string(store.join("chugun.log")).unwrap();
    assert!(log.contains("started a subprocess"), "{log}");
}

#[test]
fn a_check_of_a_binary_and_of_its_tests_replays() {
    let (_dir, base, store) = fixture();
    for tree in ["one", "two"] {
        let root = base.join(tree);
        write(
            &root,
            "Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        );
        write(
            &root,
            "src/main.rs",
            "fn main() { let unused = 1; }\n#[test]\nfn t() {}\n",
        );
    }
    let first = cargo(&base.join("one"), Some(&store), &["check", "--all-targets"]);
    assert_eq!(first.code, Some(0), "{}", first.stderr);
    let second = cargo(&base.join("two"), Some(&store), &["check", "--all-targets"]);
    assert!(
        second.stderr.contains("unused variable"),
        "{}",
        second.stderr
    );
    let events = events(&store);
    let hits = events.iter().filter(|e| e.starts_with("hit ")).count();
    assert_eq!(hits, 2, "{events:?}");
}

#[test]
fn the_check_and_clippy_commands_run_cargo_through_the_wrapper() {
    let (_dir, base, store) = fixture();
    for tree in ["one", "two"] {
        workspace(&base.join(tree), NEEDLESS_RETURN);
    }
    for (sub, needle) in [("check", "Checking"), ("clippy", "needless_return")] {
        for tree in ["one", "two"] {
            let out = Command::new(env!("CARGO_BIN_EXE_chugun"))
                .arg(sub)
                .current_dir(base.join(tree))
                .env("CHUGUN_STORE", &store)
                .env("CHUGUN_STRICT", "1")
                .env("CHUGUN_SPECULATE", "off")
                .env("CARGO_TERM_COLOR", "never")
                .env_remove("RUSTC_WRAPPER")
                .output()
                .unwrap();
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert_eq!(out.status.code(), Some(0), "{stderr}");
            assert!(stderr.contains(needle), "{sub}: {stderr}");
        }
    }
    let events = events(&store);
    assert_eq!(
        events.iter().filter(|e| e.starts_with("hit ")).count(),
        4,
        "{events:?}"
    );
}
