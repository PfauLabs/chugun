mod flags;
mod program;

use std::collections::BTreeMap;
use std::env::consts::EXE_SUFFIX;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use chugun_store::os::{self, Stat};
use tempfile::TempDir;

const NIGHTLY: &str = "nightly-2026-09-02";

fn write(root: &Path, rel: &str, text: &str) {
    let path = root.join(rel);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

fn workspace(root: &Path, base_value: u32) {
    write(
        root,
        "Cargo.toml",
        "[workspace]\nmembers = [\"base\", \"mid\", \"app\"]\nresolver = \"3\"\n\
         [profile.dev]\ndebug = \"line-tables-only\"\n",
    );
    let manifest = |name: &str, deps: &str| {
        format!(
            "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[dependencies]\n{deps}"
        )
    };
    write(root, "base/Cargo.toml", &manifest("base", ""));
    write(
        root,
        "mid/Cargo.toml",
        &manifest("mid", "base = { path = \"../base\" }\n"),
    );
    write(
        root,
        "app/Cargo.toml",
        &manifest("app", "mid = { path = \"../mid\" }\n"),
    );
    write(
        root,
        "base/src/lib.rs",
        &format!("pub fn b() -> u32 {{ {base_value} }}\n"),
    );
    write(
        root,
        "mid/src/lib.rs",
        "pub fn m() -> u32 { base::b() + 1 }\n",
    );
    write(
        root,
        "app/src/main.rs",
        "fn main() { println!(\"{}\", mid::m()); }\n",
    );
    write(
        root,
        "app/examples/ex.rs",
        "fn main() { println!(\"{}\", mid::m()); }\n",
    );
    write(
        root,
        "app/tests/it.rs",
        "#[test]\nfn links_through_the_chain() { assert_eq!(mid::m(), 2); }\n",
    );
    write(
        root,
        "app/build.rs",
        "fn main() {\n\
         println!(\"cargo:rerun-if-env-changed=CHUGUN_TEST_LIBRARY\");\n\
         println!(\"cargo:rerun-if-env-changed=CHUGUN_TEST_NUMBER\");\n\
         let system = std::env::var(\"CARGO_CFG_TARGET_OS\").unwrap();\n\
         let (library, option) = match system.as_str() {\n\
             \"macos\" => (\"framework=CoreFoundation\", \"-Wl,-headerpad,\"),\n\
             \"windows\" => (\"dylib=user32\", \"/STACK:\"),\n\
             _ => (\"dylib=m\", \"-Wl,-z,stack-size=\"),\n\
         };\n\
         let library = std::env::var(\"CHUGUN_TEST_LIBRARY\").unwrap_or_else(|_| library.into());\n\
         println!(\"cargo:rustc-link-lib={library}\");\n\
         let number = std::env::var(\"CHUGUN_TEST_NUMBER\").unwrap_or_else(|_| \"0x400000\".into());\n\
         println!(\"cargo:rustc-link-arg-bins={option}{number}\");\n}\n",
    );
}

struct Cargo<'a> {
    wrapper: &'a Path,
    store: &'a Path,
    toolchain: Option<&'a str>,
}

impl Cargo<'_> {
    fn run(&self, root: &Path, args: &[&str], env: &[(&str, &str)]) -> std::process::Output {
        let mut cmd = Command::new("cargo");
        if let Some(t) = self.toolchain {
            cmd.arg(format!("+{t}"));
        }
        let out = cmd
            .args(args)
            .current_dir(root)
            .env("RUSTC_WRAPPER", self.wrapper)
            .env("CHUGUN_STORE", self.store)
            .env("CHUGUN_STRICT", "1")
            .env("CARGO_INCREMENTAL", "0")
            .env_remove("CARGO_TARGET_DIR")
            .env_remove("LIBRARY_PATH")
            .envs(env.iter().copied())
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        out
    }

    fn build_all(&self, root: &Path, env: &[(&str, &str)]) {
        self.run(root, &["build", "--all-targets"], env);
    }
}

fn chugun() -> &'static Path {
    Path::new(env!("CARGO_BIN_EXE_chugun"))
}

fn events(store: &Path, from: usize) -> Vec<(String, String)> {
    let log = fs::read_to_string(store.join("chugun.log")).unwrap_or_default();
    log.lines()
        .filter_map(|l| {
            let mut w = l.split(' ').skip(2);
            let event = w.next()?;
            let label = w.next()?.strip_prefix("label=")?;
            matches!(event, "hit" | "miss-published").then(|| (event.to_owned(), label.to_owned()))
        })
        .skip(from)
        .collect()
}

fn has(events: &[(String, String)], event: &str, label: &str) -> bool {
    events.iter().any(|(e, l)| e == event && l == label)
}

const LINKED: [&str; 5] = ["app", "it", "ex", "base", "mid"];

/// Executables and the object files of their debug maps, by path below the profile directory.
fn link_outputs(root: &Path) -> BTreeMap<String, Vec<u8>> {
    let profile = root.join("target/debug");
    let mut found = BTreeMap::new();
    let mut stack = vec![profile.join("build")];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(dir).unwrap().flatten() {
            let path = entry.path();
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            let executable =
                path.is_file() && os::is_executable(&path, &fs::metadata(&path).unwrap());
            if path.is_dir() {
                stack.push(path);
            } else if (executable || name.ends_with(".rcgu.o")) && !name.starts_with("build_script")
            {
                let rel = path.strip_prefix(&profile).unwrap();
                found.insert(rel.display().to_string(), fs::read(&path).unwrap());
            }
        }
    }
    found
}

fn contains(haystack: &[u8], needle: &Path) -> bool {
    let needle = needle.as_os_str().as_encoded_bytes();
    haystack.windows(needle.len()).any(|w| w == needle)
}

fn plain_with_chugun_flags(base: &Path, root: &Path, store: &Path) {
    let profile = root.join("target").join("debug");
    let mut flags = vec![
        format!("--remap-path-prefix={}=/chugun/cwd", root.display()),
        format!("--remap-path-prefix={}=/chugun/target", profile.display()),
    ];
    if cfg!(target_os = "macos") {
        flags.push(format!("-Clink-arg=-Wl,-oso_prefix,{}/", profile.display()));
    } else if cfg!(windows) {
        flags.push("-Clink-arg=/Brepro".to_owned());
    }
    let shim = flags::wrapper(&base.join("plain-flags"), &flags);
    let plain = Cargo {
        wrapper: &shim,
        store,
        toolchain: None,
    };
    plain.run(root, &["clean"], &[]);
    plain.build_all(root, &[]);
}

#[test]
fn executables_hit_in_another_worktree_and_equal_a_plain_build() {
    let dir = TempDir::new().unwrap();
    let base = os::canonical(dir.path()).unwrap();
    let store = base.join("store");
    let one = base.join("one").join("ws");
    let two = base.join("a-longer-directory-name").join("ws");
    workspace(&one, 1);
    workspace(&two, 1);
    let cargo = Cargo {
        wrapper: chugun(),
        store: &store,
        toolchain: None,
    };

    cargo.build_all(&one, &[]);
    let cold = events(&store, 0);
    for label in LINKED {
        assert!(has(&cold, "miss-published", label), "{label}: {cold:?}");
    }

    cargo.build_all(&two, &[]);
    let warm = events(&store, cold.len());
    for label in LINKED {
        assert!(has(&warm, "hit", label), "{label}: {warm:?}");
        assert!(!has(&warm, "miss-published", label), "{label}: {warm:?}");
    }

    let delivered = link_outputs(&two);
    assert!(!delivered.is_empty());
    let has_objects = delivered.keys().any(|k| k.ends_with(".rcgu.o"));
    assert_eq!(has_objects, cfg!(target_os = "macos"));
    for (name, bytes) in &delivered {
        assert!(!contains(bytes, &one), "{name} holds the other worktree");
        assert!(!contains(bytes, &two), "{name} holds its own worktree");
    }

    let tested = cargo.run(&two, &["test", "--test", "it"], &[]);
    let report = String::from_utf8_lossy(&tested.stdout);
    assert!(report.contains("1 passed"), "{report}");

    plain_with_chugun_flags(&base, &two, &store);
    let plain = link_outputs(&two);
    for (name, bytes) in &delivered {
        assert!(
            plain.get(name) == Some(bytes),
            "{name} of a hit differs from a plain build with the same flags"
        );
    }
}

#[test]
fn a_hit_leaves_an_equal_executable_in_place() {
    let dir = TempDir::new().unwrap();
    let base = os::canonical(dir.path()).unwrap();
    let root = base.join("ws");
    let store = base.join("store");
    workspace(&root, 1);
    let cargo = Cargo {
        wrapper: chugun(),
        store: &store,
        toolchain: None,
    };
    cargo.build_all(&root, &[]);
    let exe = executable_path(&root, "it-");
    let before = Stat::of(&exe).unwrap();

    let source = root.join("app/tests/it.rs");
    let text = fs::read_to_string(&source).unwrap();
    fs::write(&source, text).unwrap();
    let seen = events(&store, 0).len();
    cargo.build_all(&root, &[]);

    assert!(has(&events(&store, seen), "hit", "it"));
    let after = Stat::of(&exe).unwrap();
    assert_eq!(
        (before.inode(), before.modified_ns),
        (after.inode(), after.modified_ns)
    );
    assert!(os::is_executable(&exe, &fs::metadata(&exe).unwrap()));
}

fn executable_path(root: &Path, prefix: &str) -> PathBuf {
    let profile = root.join("target/debug");
    link_outputs(root)
        .into_keys()
        .map(|rel| profile.join(rel))
        .find(|p| {
            let name = p.file_name().unwrap().to_string_lossy();
            let name = name.strip_suffix(EXE_SUFFIX);
            name.is_some_and(|name| name.starts_with(prefix) && !name.contains('.'))
        })
        .unwrap()
}

#[test]
fn a_changed_link_argument_or_dependency_misses() {
    let dir = TempDir::new().unwrap();
    let base = os::canonical(dir.path()).unwrap();
    let root = base.join("ws");
    let store = base.join("store");
    workspace(&root, 1);
    let cargo = Cargo {
        wrapper: chugun(),
        store: &store,
        toolchain: None,
    };
    cargo.build_all(&root, &[]);
    let first = link_outputs(&root);

    let seen = events(&store, 0).len();
    cargo.build_all(&root, &[("CHUGUN_TEST_NUMBER", "0x500000")]);
    let padded = events(&store, seen);
    assert!(has(&padded, "miss-published", "app"), "{padded:?}");
    assert_ne!(link_outputs(&root), first);

    let seen = events(&store, 0).len();
    workspace(&root, 2);
    cargo.build_all(&root, &[("CHUGUN_TEST_NUMBER", "0x500000")]);
    let edited = events(&store, seen);
    for label in ["app", "it", "ex"] {
        assert!(has(&edited, "miss-published", label), "{edited:?}");
    }
}

fn nightly_installed() -> bool {
    Command::new("rustup")
        .args(["which", "--toolchain", NIGHTLY, "rustc"])
        .output()
        .is_ok_and(|o| o.status.success())
}

fn record_texts(store: &Path) -> Vec<String> {
    let mut found = Vec::new();
    let mut stack = vec![store.join("actions")];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if let Ok(text) = fs::read_to_string(&path) {
                found.push(text);
            }
        }
    }
    found
}

#[test]
fn a_nightly_record_reads_every_rlib_that_the_link_loaded() {
    if !nightly_installed() {
        return;
    }
    let dir = TempDir::new().unwrap();
    let base = os::canonical(dir.path()).unwrap();
    let one = base.join("one").join("ws");
    let two = base.join("a-longer-directory-name").join("ws");
    let store = base.join("store");
    workspace(&one, 1);
    workspace(&two, 1);
    let cargo = Cargo {
        wrapper: chugun(),
        store: &store,
        toolchain: Some(NIGHTLY),
    };
    cargo.build_all(&one, &[]);
    let cold = events(&store, 0).len();
    cargo.build_all(&two, &[]);
    let warm = events(&store, cold);
    for label in ["app", "it", "ex"] {
        assert!(has(&warm, "hit", label), "{label}: {warm:?}");
    }

    let executable = record_texts(&store)
        .into_iter()
        .find(|t| t.contains("\"label\":\"it\"") && t.contains("\"role\":\"exe\""))
        .unwrap();
    for linked in ["libmid-", "libbase-"] {
        let read = executable
            .split("\"path\":\"")
            .skip(1)
            .map(|rest| rest.split('"').next().unwrap())
            .any(|p| {
                (p.starts_with("$TARGET/build/") || p.starts_with(r"$TARGET/build\\"))
                    && p.contains(linked)
                    && Path::new(p).extension().is_some_and(|e| e == "rlib")
            });
        assert!(read, "no file read for {linked}");
    }

    let seen = events(&store, 0).len();
    workspace(&two, 2);
    cargo.build_all(&two, &[]);
    let edited = events(&store, seen);
    for label in ["app", "it", "ex"] {
        assert!(has(&edited, "miss-published", label), "{label}: {edited:?}");
    }
}

#[cfg(target_os = "macos")]
fn sdk_path() -> PathBuf {
    let out = Command::new("xcrun")
        .args(["--show-sdk-path", "--sdk", "macosx"])
        .output()
        .unwrap();
    PathBuf::from(String::from_utf8(out.stdout).unwrap().trim())
}

#[cfg(target_os = "macos")]
const FRAMEWORK_TBD: &str = "System/Library/Frameworks/CoreFoundation.framework/CoreFoundation.tbd";

#[cfg(target_os = "macos")]
#[test]
fn a_changed_framework_file_of_the_sdk_misses() {
    let dir = TempDir::new().unwrap();
    let base = os::canonical(dir.path()).unwrap();
    let root = base.join("ws");
    let store = base.join("store");
    let sdk = base.join("sdk");
    // One clone of the directory: a clone of each of its 50000 files takes half a minute.
    chugun_store::clone_file(&os::canonical(sdk_path()).unwrap(), &sdk).unwrap();
    workspace(&root, 1);
    let cargo = Cargo {
        wrapper: chugun(),
        store: &store,
        toolchain: None,
    };
    let env = [("SDKROOT", sdk.to_str().unwrap())];
    cargo.build_all(&root, &env);
    let read = record_texts(&store).iter().any(|t| {
        t.contains("\"role\":\"exe\"")
            && t.contains("CoreFoundation.framework/CoreFoundation.tbd\"")
    });
    assert!(read, "no record reads the framework file");
    let absent = record_texts(&store)
        .iter()
        .any(|t| t.contains("\"role\":\"exe\"") && t.contains("\"t\":\"absent\""));
    assert!(absent, "no record holds a probe that found nothing");

    let touch = || {
        let source = root.join("app/src/main.rs");
        let text = fs::read_to_string(&source).unwrap();
        fs::write(&source, text).unwrap();
    };
    touch();
    let seen = events(&store, 0).len();
    cargo.build_all(&root, &env);
    assert!(has(&events(&store, seen), "hit", "app"));

    let tbd = sdk.join(FRAMEWORK_TBD);
    let mut text = fs::read_to_string(&tbd).unwrap();
    text.push('\n');
    fs::write(&tbd, text).unwrap();
    touch();
    let seen = events(&store, 0).len();
    cargo.build_all(&root, &env);
    let changed = events(&store, seen);
    assert!(has(&changed, "miss-published", "app"), "{changed:?}");
    assert!(!has(&changed, "hit", "app"), "{changed:?}");
}

#[cfg(target_os = "linux")]
fn system_library(base: &Path, place: &str, kind: &str, value: u32) {
    write(
        base,
        "ping.c",
        &format!("int ping(void) {{ return {value}; }}\n"),
    );
    fs::create_dir_all(base.join(place)).unwrap();
    let file = base.join(place).join(format!("libping.{kind}"));
    let object = base.join("ping.o");
    let run = |program: &str, args: &[&str], to: &Path, from: &Path| {
        let mut command = Command::new(program);
        let done = command.args(args).arg(to).arg(from).status().unwrap();
        assert!(done.success());
    };
    if kind == "so" {
        run(
            "cc",
            &["-shared", "-fPIC", "-o"],
            &file,
            &base.join("ping.c"),
        );
    } else {
        run("cc", &["-c", "-o"], &object, &base.join("ping.c"));
        run("ar", &["rcs"], &file, &object);
    }
}

#[cfg(target_os = "linux")]
#[test]
fn another_file_for_a_system_library_misses() {
    let dir = TempDir::new().unwrap();
    let base = os::canonical(dir.path()).unwrap();
    let root = base.join("ws");
    let store = base.join("store");
    let library = |place: &str, kind: &str, value: u32| system_library(&base, place, kind, value);
    library("second", "so", 1);
    workspace(&root, 1);
    let cargo = Cargo {
        wrapper: chugun(),
        store: &store,
        toolchain: None,
    };
    let places = std::env::join_paths(["first", "second"].map(|p| base.join(p))).unwrap();
    let env = [
        ("LIBRARY_PATH", places.to_str().unwrap()),
        ("CHUGUN_TEST_LIBRARY", "dylib=ping"),
    ];
    let built = |event: &str, why: &str| {
        let seen = events(&store, 0).len();
        cargo.run(&root, &["clean"], &[]);
        cargo.build_all(&root, &env);
        let new = events(&store, seen);
        assert!(has(&new, event, "app"), "{why}: {new:?}");
    };
    built("miss-published", "the first build");
    built("hit", "nothing changed");
    library("second", "so", 2);
    built("miss-published", "the library changed");
    library("second", "a", 3);
    built("miss-published", "another kind of the library appeared");
    library("first", "so", 4);
    built("miss-published", "the search finds another file first");
    built("hit", "nothing changed");
}

/// `LIBRARY_PATH` names the build directory of the first worktree for both.
#[cfg(target_os = "linux")]
#[test]
fn a_library_in_the_build_directory_of_another_worktree_is_an_input() {
    let version = Command::new("rustc").arg("-vV").output().unwrap();
    let version = String::from_utf8(version.stdout).unwrap();
    let host = version.lines().find_map(|l| l.strip_prefix("host: "));
    assert_library_of_another_worktree_is_an_input(&["build", "--target", host.unwrap()]);
    assert_library_of_another_worktree_is_an_input(&["build"]);
}

#[cfg(target_os = "linux")]
fn assert_library_of_another_worktree_is_an_input(args: &[&str]) {
    let dir = TempDir::new().unwrap();
    let base = os::canonical(dir.path()).unwrap();
    let store = base.join("store");
    for tree in ["one", "two"] {
        workspace(&base.join(tree), 1);
    }
    let cargo = Cargo {
        wrapper: chugun(),
        store: &store,
        toolchain: None,
    };
    let place = base.join("one/target/debug");
    let env = [
        ("LIBRARY_PATH", place.to_str().unwrap()),
        ("CHUGUN_TEST_LIBRARY", "dylib=ping"),
    ];
    let built = |tree: &str, value: u32, event: &str, why: &str| {
        let seen = events(&store, 0).len();
        let root = base.join(tree);
        cargo.run(&root, &["clean"], &[]);
        system_library(&base, "one/target/debug", "so", value);
        system_library(&base, "two/target/debug", "so", 1);
        cargo.run(&root, args, &env);
        let new = events(&store, seen);
        assert!(has(&new, event, "app"), "{why}: {new:?}");
    };
    built("one", 1, "miss-published", "the first build");
    built("one", 1, "hit", "nothing changed");
    built("two", 2, "miss-published", "the library changed");
}
