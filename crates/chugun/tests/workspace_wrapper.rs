use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use tempfile::TempDir;

const DRIVER: &str = r#"#!/bin/sh
rustc=$1; shift
name=; extra=; out=; externs=; prev=
for arg in "$@"; do
  case "$prev" in
    --crate-name) name=$arg ;;
    --out-dir) out=$arg ;;
    --extern) externs="$externs ${arg#*=}" ;;
    -C) case "$arg" in extra-filename=*) extra=${arg#extra-filename=} ;; esac ;;
  esac
  prev=$arg
done
seen=
for e in $externs; do
  f="${e%.*}.fake-lint.json"
  [ -f "$f" ] && seen="$seen $(cat "$f")"
done
echo "warning: fake-lint ran on $name${seen:+ and saw$seen}" >&2
"$rustc" "$@" || exit $?
[ -n "$out" ] && echo "facts-of-$name" > "$out/lib$name$extra.fake-lint.json"
[ -n "$out" ] && echo "${FAKE_DRIVER:-$0}:" >> "$out/$name$extra.d"
exit 0
"#;

const SCRIPT: &str = "#!/bin/sh\nroot=\"$(cd \"$(dirname \"$0\")/..\" && pwd)\"\nexec \"$root/scripts/fake-driver\" \"$@\"\n";

const DECLARATION: &str = "[[workspace-wrapper]]\nscript = \"scripts/rustc-wrapper\"\nbinary = \"scripts/fake-driver\"\nsidecar = \"fake-lint.json\"\n";

fn write(root: &Path, rel: &str, text: &str, executable: bool) {
    let path = root.join(rel);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, text).unwrap();
    if executable {
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    }
}

fn workspace(root: &Path, declared: bool) {
    write(
        root,
        "Cargo.toml",
        "[workspace]\nmembers = [\"a\", \"b\"]\nresolver = \"3\"\n",
        false,
    );
    for (name, deps, source) in [
        ("a", "", "pub fn a() -> u32 { 1 }\n"),
        (
            "b",
            "[dependencies]\na = { path = \"../a\" }\n",
            "pub fn b() -> u32 { a::a() + 1 }\n",
        ),
    ] {
        write(
            root,
            &format!("{name}/Cargo.toml"),
            &format!(
                "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n{deps}"
            ),
            false,
        );
        write(root, &format!("{name}/src/lib.rs"), source, false);
    }
    write(
        root,
        ".cargo/config.toml",
        "[build]\nrustc-workspace-wrapper = \"scripts/rustc-wrapper\"\n",
        false,
    );
    write(root, "scripts/rustc-wrapper", SCRIPT, true);
    write(root, "scripts/fake-driver", DRIVER, true);
    if declared {
        write(root, "chugun.toml", DECLARATION, false);
    }
}

struct Run {
    code: Option<i32>,
    stderr: String,
}

fn check(root: &Path, store: Option<&Path>) -> Run {
    check_env(root, store, &[])
}

fn check_env(root: &Path, store: Option<&Path>, env: &[(&str, &str)]) -> Run {
    let mut cmd = Command::new("cargo");
    cmd.envs(env.iter().copied());
    cmd.args(["check", "--message-format", "short"])
        .current_dir(root)
        .env("CARGO_INCREMENTAL", "0")
        .env("CARGO_TERM_COLOR", "never")
        .env_remove("CARGO_TARGET_DIR")
        .env("RUSTC_WRAPPER", "")
        .env("CARGO_BUILD_RUSTC_WRAPPER", "")
        .env_remove("RUSTC_WORKSPACE_WRAPPER");
    if let Some(store) = store {
        cmd.env("RUSTC_WRAPPER", env!("CARGO_BIN_EXE_chugun"))
            .env("CHUGUN_STORE", store)
            .env("CHUGUN_STRICT", "1");
    }
    let out = cmd.output().unwrap();
    Run {
        code: out.status.code(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
    }
}

fn warnings(run: &Run) -> Vec<&str> {
    run.stderr
        .lines()
        .filter(|l| l.starts_with("warning: fake-lint"))
        .collect()
}

fn b_warnings(run: &Run) -> Vec<&str> {
    let mut all = warnings(run);
    all.retain(|w| w.contains("ran on b"));
    all
}

fn events(store: &Path) -> Vec<String> {
    let log = fs::read_to_string(store.join("chugun.log")).unwrap_or_default();
    log.lines()
        .filter_map(|l| {
            let mut w = l.split(' ').skip(2);
            let event = w.next()?;
            let krate = w.next()?.strip_prefix("label=")?;
            matches!(
                event,
                "hit" | "miss-published" | "miss-unpublished" | "passthrough"
            )
            .then(|| format!("{event} {krate}"))
        })
        .collect()
}

fn fixture() -> (TempDir, PathBuf, PathBuf) {
    let dir = TempDir::new().unwrap();
    let base = dir.path().canonicalize().unwrap();
    let store = base.join("store");
    (dir, base, store)
}

fn side_files(dir: &Path) -> Vec<String> {
    let mut found = Vec::new();
    for entry in fs::read_dir(dir).unwrap().flatten() {
        let path = entry.path();
        if path.is_dir() {
            found.extend(side_files(&path));
        } else if let Some(name) = path.file_name().and_then(|n| n.to_str())
            && name.ends_with(".fake-lint.json")
        {
            found.push(name.to_owned());
        }
    }
    found
}

/// Cargo hashes the path of a workspace wrapper into the metadata of each workspace member,
/// so a record serves only the worktree whose wrapper path it was made with.
fn clean(root: &Path) {
    fs::remove_dir_all(root.join("target")).unwrap();
}

#[test]
fn a_declared_wrapper_hit_replays_the_warning_and_restores_the_side_file() {
    let (_dir, base, store) = fixture();
    let (tree, plain) = (base.join("tree"), base.join("plain"));
    workspace(&tree, true);
    workspace(&plain, false);
    let first = check(&tree, Some(&store));
    assert_eq!(first.code, Some(0), "{}", first.stderr);
    clean(&tree);
    let replayed = check(&tree, Some(&store));
    let real = check(&plain, None);
    assert_eq!(replayed.code, real.code);
    assert_eq!(warnings(&replayed), warnings(&real));
    assert_eq!(
        warnings(&real),
        [
            "warning: fake-lint ran on a",
            "warning: fake-lint ran on b and saw facts-of-a"
        ]
    );
    let events = events(&store);
    assert!(events.contains(&"hit a".to_owned()), "{events:?}");
    assert!(events.contains(&"hit b".to_owned()), "{events:?}");
    assert_eq!(side_files(&tree.join("target")).len(), 2);
}

#[test]
fn a_changed_driver_binary_misses() {
    let (_dir, base, store) = fixture();
    let tree = base.join("tree");
    workspace(&tree, true);
    check(&tree, Some(&store));
    let changed = format!("{DRIVER}# another build\n");
    write(&tree, "scripts/fake-driver", &changed, true);
    clean(&tree);
    let run = check(&tree, Some(&store));
    assert_eq!(run.code, Some(0), "{}", run.stderr);
    assert_eq!(warnings(&run).len(), 2, "{}", run.stderr);
    let events = events(&store);
    assert!(!events.iter().any(|e| e.starts_with("hit ")), "{events:?}");
    assert_eq!(
        events.iter().filter(|e| *e == "miss-published a").count(),
        2,
        "{events:?}"
    );
}

#[test]
fn an_undeclared_wrapper_passes_through() {
    let (_dir, base, store) = fixture();
    let tree = base.join("tree");
    workspace(&tree, false);
    for _ in 0..2 {
        let run = check(&tree, Some(&store));
        assert_eq!(run.code, Some(0), "{}", run.stderr);
        assert_eq!(warnings(&run).len(), 2, "{}", run.stderr);
        clean(&tree);
    }
    let events = events(&store);
    assert!(
        events.iter().all(|e| e.starts_with("passthrough ")),
        "{events:?}"
    );
    assert!(events.contains(&"passthrough a".to_owned()), "{events:?}");
}

fn a_side_file(root: &Path) -> PathBuf {
    fn find(dir: &Path) -> Option<PathBuf> {
        fs::read_dir(dir).ok()?.flatten().find_map(|e| {
            let p = e.path();
            if p.is_dir() {
                find(&p)
            } else {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with("liba-") && n.ends_with(".fake-lint.json"))
                    .then_some(p)
            }
        })
    }
    find(&root.join("target")).unwrap()
}

fn clean_b(root: &Path) {
    let out = Command::new("cargo")
        .args(["clean", "-p", "b"])
        .current_dir(root)
        .env_remove("CARGO_TARGET_DIR")
        .output()
        .unwrap();
    assert!(out.status.success());
}

fn published_b(store: &Path) -> usize {
    events(store)
        .iter()
        .filter(|e| *e == "miss-published b")
        .count()
}

#[test]
fn a_changed_dependency_side_file_makes_the_dependent_miss() {
    let (_dir, base, store) = fixture();
    let tree = base.join("tree");
    workspace(&tree, true);
    check(&tree, Some(&store));
    fs::write(a_side_file(&tree), "facts-v2\n").unwrap();
    clean_b(&tree);
    let run = check(&tree, Some(&store));
    assert_eq!(run.code, Some(0), "{}", run.stderr);
    assert_eq!(
        b_warnings(&run),
        ["warning: fake-lint ran on b and saw facts-v2"],
        "{}",
        run.stderr
    );
    assert!(!events(&store).contains(&"hit b".to_owned()));
    assert_eq!(published_b(&store), 2);
}

#[test]
fn a_vanished_dependency_side_file_makes_the_dependent_miss() {
    let (_dir, base, store) = fixture();
    let tree = base.join("tree");
    workspace(&tree, true);
    check(&tree, Some(&store));
    fs::remove_file(a_side_file(&tree)).unwrap();
    clean_b(&tree);
    let run = check(&tree, Some(&store));
    assert_eq!(run.code, Some(0), "{}", run.stderr);
    assert_eq!(
        b_warnings(&run),
        ["warning: fake-lint ran on b"],
        "{}",
        run.stderr
    );
    assert!(!events(&store).contains(&"hit b".to_owned()));
    assert_eq!(published_b(&store), 2);
}

const MODE_B: &str = "[[workspace-wrapper]]\nscript = \"scripts/rustc-wrapper\"\nbinary = \"scripts/fake-driver\"\nsidecar = \"fake-lint.json\"\nmode = \"chugun-runs-driver\"\n";

const NO_WRAPPER: (&str, &str) = ("CARGO_BUILD_RUSTC_WORKSPACE_WRAPPER", "");

fn mode_b_workspace(root: &Path) {
    workspace(root, false);
    write(root, "chugun.toml", MODE_B, false);
}

#[test]
fn chugun_running_the_driver_shares_workspace_units_between_worktrees() {
    let (_dir, base, store) = fixture();
    let (one, two, plain) = (base.join("one"), base.join("two"), base.join("plain"));
    mode_b_workspace(&one);
    mode_b_workspace(&two);
    workspace(&plain, false);
    let first = check_env(&one, Some(&store), &[NO_WRAPPER]);
    assert_eq!(first.code, Some(0), "{}", first.stderr);
    let replayed = check_env(&two, Some(&store), &[NO_WRAPPER]);
    let real = check(&plain, None);
    assert_eq!(warnings(&replayed), warnings(&real), "{}", replayed.stderr);
    assert_eq!(warnings(&real).len(), 2);
    let events = events(&store);
    assert!(events.contains(&"hit a".to_owned()), "{events:?}");
    assert!(events.contains(&"hit b".to_owned()), "{events:?}");
    assert_eq!(side_files(&two.join("target")).len(), 2);
}

#[test]
fn chugun_runs_the_driver_for_exactly_the_members_that_cargo_counts() {
    let (_dir, base, store) = fixture();
    let (tree, plain) = (base.join("tree"), base.join("plain"));
    for root in [&tree, &plain] {
        workspace(root, false);
        write(
            root,
            "Cargo.toml",
            "[workspace]\nmembers = [\"a\", \"b\"]\nexclude = [\"x\"]\nresolver = \"3\"\n",
            false,
        );
        write(
            root,
            "b/Cargo.toml",
            "[package]\nname = \"b\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[dependencies]\na = { path = \"../a\" }\nx = { path = \"../x\" }\ny = { path = \"../y\" }\n",
            false,
        );
        write(
            root,
            "b/src/lib.rs",
            "pub fn b() -> u32 { a::a() + x::x() + y::y() }\n",
            false,
        );
        for name in ["x", "y"] {
            write(
                root,
                &format!("{name}/Cargo.toml"),
                &format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n"),
                false,
            );
            write(
                root,
                &format!("{name}/src/lib.rs"),
                &format!("pub fn {name}() -> u32 {{ 1 }}\n"),
                false,
            );
        }
    }
    write(&tree, "chugun.toml", MODE_B, false);
    let run = check_env(&tree, Some(&store), &[NO_WRAPPER]);
    assert_eq!(run.code, Some(0), "{}", run.stderr);
    let real = check(&plain, None);
    let mut ours = warnings(&run);
    let mut theirs = warnings(&real);
    ours.sort_unstable();
    theirs.sort_unstable();
    assert_eq!(ours, theirs, "{}", run.stderr);
    assert!(ours.iter().any(|w| w.contains("ran on y")), "{ours:?}");
    assert!(!ours.iter().any(|w| w.contains("ran on x")), "{ours:?}");
}

#[test]
fn a_nested_workspace_below_the_declaration_gets_no_driver() {
    let (_dir, base, store) = fixture();
    let tree = base.join("tree");
    mode_b_workspace(&tree);
    let inner = tree.join("inner");
    write(
        &inner,
        "Cargo.toml",
        "[workspace]\n[package]\nname = \"inner\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        false,
    );
    write(&inner, "src/lib.rs", "pub fn inner() -> u32 { 1 }\n", false);
    let run = check_env(&inner, Some(&store), &[NO_WRAPPER]);
    assert_eq!(run.code, Some(0), "{}", run.stderr);
    assert!(warnings(&run).is_empty(), "{}", run.stderr);
    let outer = check_env(&tree, Some(&store), &[NO_WRAPPER]);
    assert_eq!(warnings(&outer).len(), 2, "{}", outer.stderr);
}

const FAKE_LINTS_MAIN: &str = r####"fn main() {
    let status = std::process::Command::new("sh")
        .arg("-c")
        .arg(BODY)
        .arg("fake")
        .args(std::env::args().skip(1))
        .env("FAKE_DRIVER", std::env::current_exe().unwrap())
        .status()
        .unwrap();
    std::process::exit(status.code().unwrap_or(1));
}
const BODY: &str = r###"@@BODY@@"###;
"####;

fn fake_lints(root: &Path) {
    write(
        root,
        "lints/Cargo.toml",
        "[workspace]\n[package]\nname = \"mcrs_lint\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[[bin]]\nname = \"mcrs-lint-driver\"\npath = \"src/main.rs\"\n",
        false,
    );
    write(
        root,
        "lints/Cargo.lock",
        "version = 4\n\n[[package]]\nname = \"mcrs_lint\"\nversion = \"0.1.0\"\n",
        false,
    );
    write(
        root,
        "lints/rust-toolchain.toml",
        "[toolchain]\nchannel = \"stable\"\n",
        false,
    );
    let body = DRIVER.replace("#!/bin/sh\n", "");
    write(
        root,
        "lints/src/main.rs",
        &FAKE_LINTS_MAIN.replace("@@BODY@@", &body),
        false,
    );
}

#[test]
fn the_stable_path_wrapper_gives_a_hit_in_another_worktree_with_or_without_chugun() {
    let (_dir, base, store) = fixture();
    let bin = base.join("bin");
    let installed = Command::new(env!("CARGO_BIN_EXE_chugun"))
        .args(["mcrs-lint", "install", "--dir"])
        .arg(&bin)
        .output()
        .unwrap();
    assert!(installed.status.success());
    let script = bin.join("rustc-wrapper");
    let lint_cache = base.join("lint-cache");
    let env = [
        (
            "CARGO_BUILD_RUSTC_WORKSPACE_WRAPPER",
            script.to_str().unwrap(),
        ),
        ("MCRS_LINT_CACHE", lint_cache.to_str().unwrap()),
    ];
    let (one, two, plain) = (base.join("one"), base.join("two"), base.join("plain"));
    for root in [&one, &two, &plain] {
        workspace(root, false);
        fs::remove_file(root.join(".cargo/config.toml")).unwrap();
        fake_lints(root);
    }
    for root in [&one, &two] {
        let declaration = format!(
            "[[workspace-wrapper]]\nscript = \"{}\"\nbinary-from-script = true\nsidecar = \"fake-lint.json\"\n",
            script.display()
        );
        write(root, "chugun.toml", &declaration, false);
    }
    let first = check_env(&one, Some(&store), &env);
    assert_eq!(first.code, Some(0), "{}", first.stderr);
    let replayed = check_env(&two, Some(&store), &env);
    let real = check_env(&plain, None, &env);
    assert_eq!(warnings(&replayed), warnings(&real), "{}", replayed.stderr);
    assert_eq!(warnings(&real).len(), 2);
    let events = events(&store);
    assert!(events.contains(&"hit a".to_owned()), "{events:?}");
    assert!(events.contains(&"hit b".to_owned()), "{events:?}");
    let built = fs::read_dir(&lint_cache)
        .unwrap()
        .flatten()
        .filter(|e| e.path().join("mcrs-lint-driver").is_file())
        .count();
    assert_eq!(built, 1, "the driver is built once for all worktrees");
}
