mod flags;
mod program;

use std::fs;
use std::path::Path;
use std::process::Command;
use std::time::SystemTime;

use chugun_store::os;
use tempfile::TempDir;

fn write(root: &Path, rel: &str, text: &str) {
    let path = root.join(rel);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

fn cargo(root: &Path, store: &Path, args: &[&str]) -> String {
    cargo_with(Path::new(env!("CARGO_BIN_EXE_chugun")), root, store, args)
}

fn cargo_with(wrapper: &Path, root: &Path, store: &Path, args: &[&str]) -> String {
    let out = Command::new("cargo")
        .args(args)
        .current_dir(root)
        .env("RUSTC_WRAPPER", wrapper)
        .env("CHUGUN_STORE", store)
        .env("CHUGUN_STRICT", "1")
        .env("CARGO_INCREMENTAL", "0")
        .env_remove("CARGO_TARGET_DIR")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stderr).into_owned()
}

fn events(store: &Path) -> Vec<String> {
    let log = fs::read_to_string(store.join("chugun.log")).unwrap_or_default();
    log.lines()
        .filter_map(|l| {
            let mut w = l.split(' ').skip(2);
            let event = w.next()?;
            let krate = w.next()?.strip_prefix("label=")?;
            matches!(event, "hit" | "miss-published").then(|| format!("{event} {krate}"))
        })
        .collect()
}

#[test]
fn cargo_accepts_delivered_outputs_as_fresh() {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("ws");
    let store = dir.path().join("store");
    write(
        &root,
        "Cargo.toml",
        "[workspace]\nmembers = [\"a\", \"b\"]\nresolver = \"3\"\n",
    );
    write(
        &root,
        "a/Cargo.toml",
        "[package]\nname = \"a\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    write(&root, "a/src/lib.rs", "pub fn a() -> u32 { 1 }\n");
    write(
        &root,
        "b/Cargo.toml",
        "[package]\nname = \"b\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[dependencies]\na = { path = \"../a\" }\n",
    );
    write(&root, "b/src/lib.rs", "pub fn b() -> u32 { a::a() + 1 }\n");

    cargo(&root, &store, &["build"]);
    // Cargo starts `b` when the metadata of `a` is there, so `b` can end first.
    let mut cold = events(&store);
    cold.sort();
    assert_eq!(cold, ["miss-published a", "miss-published b"]);

    cargo(&root, &store, &["clean"]);
    let started = SystemTime::now();
    let rebuilt = cargo(&root, &store, &["build"]);
    assert!(rebuilt.contains("Compiling a") && rebuilt.contains("Compiling b"));
    let mut warm = events(&store).split_off(2);
    warm.sort();
    assert_eq!(warm, ["hit a", "hit b"]);
    let rlib = fs::read_dir(root.join("target/debug/build/b"))
        .unwrap()
        .flatten()
        .flat_map(|e| fs::read_dir(e.path().join("out")).unwrap().flatten())
        .map(|e| e.path())
        .find(|p| p.extension().is_some_and(|e| e == "rlib"))
        .unwrap();
    assert!(fs::metadata(rlib).unwrap().modified().unwrap() >= started);

    let again = cargo(&root, &store, &["build"]);
    assert!(!again.contains("Compiling"), "{again}");
    assert_eq!(events(&store).len(), 4);
}

fn workspace(root: &Path) {
    write(
        root,
        "Cargo.toml",
        "[workspace]\nmembers = [\"a\", \"b\", \"c\"]\nresolver = \"3\"\n",
    );
    let manifest = |name: &str, deps: &str| {
        format!(
            "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[dependencies]\n{deps}"
        )
    };
    let a_dep = "a = { path = \"../a\" }\n";
    write(root, "a/Cargo.toml", &manifest("a", ""));
    write(root, "b/Cargo.toml", &manifest("b", a_dep));
    write(root, "c/Cargo.toml", &manifest("c", a_dep));
    write(
        root,
        "a/src/lib.rs",
        "pub fn a() -> u32 { let v: Vec<u32> = Vec::new(); v[std::hint::black_box(0)] }\n\
         pub const WHERE: &str = file!();\n",
    );
    write(root, "b/src/lib.rs", "pub fn b() -> u32 { a::a() + 1 }\n");
    write(
        root,
        "c/src/lib.rs",
        "pub const DIR: &str = env!(\"CARGO_MANIFEST_DIR\");\npub fn c() -> u32 { a::a() }\n",
    );
}

fn sorted_events(store: &Path, from: usize) -> Vec<String> {
    let mut events = events(store)[from..].to_vec();
    events.sort();
    events
}

fn library_bytes(root: &Path, krate: &str) -> Vec<(String, Vec<u8>)> {
    let mut found = Vec::new();
    let mut stack = vec![root.join("target/debug/build").join(krate)];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(dir).unwrap().flatten() {
            let path = entry.path();
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            if path.is_dir() {
                stack.push(path);
            } else if name.starts_with(&format!("lib{krate}-"))
                && matches!(
                    path.extension().and_then(|e| e.to_str()),
                    Some("rlib" | "rmeta")
                )
            {
                found.push((name, fs::read(path).unwrap()));
            }
        }
    }
    found.sort();
    found
}

fn contains(haystack: &[u8], needle: &Path) -> bool {
    let needle = needle.as_os_str().as_encoded_bytes();
    haystack.windows(needle.len()).any(|w| w == needle)
}

#[test]
fn workspace_members_share_across_worktrees_and_stay_correct() {
    let dir = TempDir::new().unwrap();
    let base = os::canonical(dir.path()).unwrap();
    let store = base.join("store");
    let one = base.join("one").join("ws");
    let two = base.join("another-longer-name").join("ws");
    workspace(&one);
    workspace(&two);

    cargo(&one, &store, &["build"]);
    assert_eq!(
        sorted_events(&store, 0),
        ["miss-published a", "miss-published b", "miss-published c"]
    );

    let seen = events(&store).len();
    cargo(&two, &store, &["build"]);
    assert_eq!(
        sorted_events(&store, seen),
        ["hit a", "hit b", "miss-published c"],
        "members share, and the member that embeds CARGO_MANIFEST_DIR does not"
    );
    let again = cargo(&two, &store, &["build"]);
    assert!(!again.contains("Compiling"), "{again}");

    let hit_bytes: Vec<_> = ["a", "b", "c"].map(|k| library_bytes(&two, k)).into();
    for (krate, files) in ["a", "b", "c"].iter().zip(&hit_bytes) {
        assert!(!files.is_empty(), "no output for {krate}");
        for (name, bytes) in files {
            assert!(!contains(bytes, &one), "{name} holds the other worktree");
        }
    }
    assert!(
        hit_bytes[2]
            .iter()
            .any(|(_, b)| contains(b, &two.join("c")))
    );

    let profile = two.join("target").join("debug");
    let remaps = [
        format!("--remap-path-prefix={}=/chugun/cwd", two.display()),
        format!("--remap-path-prefix={}=/chugun/target", profile.display()),
    ];
    let shim = flags::wrapper(&base.join("remap-only"), &remaps);
    cargo(&two, &store, &["clean"]);
    cargo_with(&shim, &two, &store, &["build"]);
    for (krate, hit) in ["a", "b", "c"].iter().zip(&hit_bytes) {
        assert!(
            library_bytes(&two, krate) == *hit,
            "hit output of {krate} differs from a plain build with the same remap flags"
        );
    }

    let seen = events(&store).len();
    cargo(&one, &store, &["clean"]);
    cargo(&one, &store, &["build"]);
    assert_eq!(
        sorted_events(&store, seen),
        ["hit a", "hit b", "hit c"],
        "the same path still hits for the env-embedding member"
    );
}

const NIGHTLY: &str = "nightly-2026-09-02";

fn nightly_installed() -> bool {
    Command::new("rustup")
        .args(["which", "--toolchain", NIGHTLY, "rustc"])
        .output()
        .is_ok_and(|o| o.status.success())
}

fn read_gap_workspace(root: &Path, base_alias: &str) {
    write(
        root,
        "Cargo.toml",
        "[workspace]\nmembers = [\"base\", \"mid\", \"top\"]\nresolver = \"3\"\n",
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
        "top/Cargo.toml",
        &manifest("top", "mid = { path = \"../mid\" }\n"),
    );
    write(
        root,
        "base/src/lib.rs",
        &format!("pub type Id = {base_alias};\n"),
    );
    write(root, "mid/src/lib.rs", "pub fn make() -> base::Id { 7 }\n");
    write(
        root,
        "top/src/lib.rs",
        "pub fn size() -> usize { std::mem::size_of_val(&mid::make()) }\n",
    );
}

#[test]
fn read_gap_edit_through_types_never_hits_and_returning_hits() {
    if !nightly_installed() {
        return;
    }
    let dir = TempDir::new().unwrap();
    let root = os::canonical(dir.path()).unwrap().join("ws");
    let store = dir.path().join("store");
    let build = || {
        let chugun = Path::new(env!("CARGO_BIN_EXE_chugun"));
        cargo_with(chugun, &root, &store, &[&format!("+{NIGHTLY}"), "build"]);
    };

    read_gap_workspace(&root, "u32");
    build();
    assert_eq!(
        sorted_events(&store, 0),
        [
            "miss-published base",
            "miss-published mid",
            "miss-published top"
        ]
    );

    let seen = events(&store).len();
    read_gap_workspace(&root, "u64");
    build();
    assert_eq!(
        sorted_events(&store, seen),
        [
            "miss-published base",
            "miss-published mid",
            "miss-published top"
        ],
        "top has the same source and reaches base only through types"
    );

    let seen = events(&store).len();
    read_gap_workspace(&root, "u32");
    build();
    assert_eq!(
        sorted_events(&store, seen),
        ["hit base", "hit mid", "hit top"]
    );
}

/// Cargo passes the directory of the host units too, and the macro comes from there.
#[test]
fn a_build_for_a_target_shares_across_worktrees() {
    let dir = TempDir::new().unwrap();
    let store = dir.path().join("store");
    let version = Command::new("rustc").arg("-vV").output().unwrap();
    let version = String::from_utf8(version.stdout).unwrap();
    let host = version.lines().find_map(|l| l.strip_prefix("host: "));
    let args = ["check", "--target", host.unwrap()];
    for tree in ["one", "two"] {
        let root = dir.path().join(tree);
        let package = |name: &str, rest: &str| {
            format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n{rest}")
        };
        let members = "[workspace]\nmembers = [\"m\", \"a\", \"b\"]\nresolver = \"3\"\n";
        write(&root, "Cargo.toml", members);
        write(
            &root,
            "m/Cargo.toml",
            &package("m", "[lib]\nproc-macro = true\n"),
        );
        let one = "#[proc_macro]\npub fn one(_: proc_macro::TokenStream) -> proc_macro::TokenStream {\n    \
                   \"1\".parse().unwrap()\n}\n";
        write(&root, "m/src/lib.rs", one);
        let on_macro = "[dependencies]\nm = { path = \"../m\" }\n";
        write(&root, "a/Cargo.toml", &package("a", on_macro));
        write(&root, "a/src/lib.rs", "pub fn a() -> u32 { m::one!() }\n");
        let on_a = "[dependencies]\na = { path = \"../a\" }\n";
        write(&root, "b/Cargo.toml", &package("b", on_a));
        write(&root, "b/src/lib.rs", "pub fn b() -> u32 { a::a() }\n");
        cargo(&root, &store, &args);
    }
    let expected = ["hit a", "hit b", "miss-published a", "miss-published b"];
    let events = sorted_events(&store, 0);
    let of_target: Vec<_> = events.iter().filter(|e| !e.ends_with(" m")).collect();
    assert_eq!(of_target, expected);
}

/// The outer crate of a chain hits only when chugun knows what each crate below it was made from.
#[test]
fn a_check_of_a_dynamic_library_and_its_users_shares_across_worktrees() {
    let dir = TempDir::new().unwrap();
    let store = dir.path().join("store");
    for tree in ["one", "two"] {
        let root = dir.path().join(tree);
        let members = "[workspace]\nmembers = [\"low\", \"mid\", \"top\"]\nresolver = \"3\"\n";
        write(&root, "Cargo.toml", members);
        for (name, rest, source) in [
            (
                "low",
                "[lib]\ncrate-type = [\"cdylib\", \"rlib\"]\n",
                "pub fn low() {}\n",
            ),
            (
                "mid",
                "[dependencies]\nlow = { path = \"../low\" }\n",
                "pub fn mid() {\n    low::low()\n}\n",
            ),
            (
                "top",
                "[dependencies]\nmid = { path = \"../mid\" }\n",
                "pub fn top() {\n    mid::mid()\n}\n",
            ),
        ] {
            let package = format!(
                "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n{rest}"
            );
            write(&root, &format!("{name}/Cargo.toml"), &package);
            write(&root, &format!("{name}/src/lib.rs"), source);
        }
        let seen = events(&store).len();
        cargo(&root, &store, &["check"]);
        let event = if tree == "one" {
            "miss-published"
        } else {
            "hit"
        };
        assert_eq!(
            sorted_events(&store, seen),
            ["low", "mid", "top"].map(|name| format!("{event} {name}"))
        );
    }
}
