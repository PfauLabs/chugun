mod lab;
mod program;

use chugun_store::os::{self, Stat};
use std::collections::{BTreeMap, BTreeSet};
use std::env::consts::{DLL_EXTENSION, DLL_PREFIX, DLL_SUFFIX};
use std::ffi::OsString;
use std::fs;
use std::path::{MAIN_SEPARATOR_STR, Path, PathBuf};
use std::process::Command;

use lab::{Lab, NIGHTLY, STABLE, Unit, rustc};

fn stable_lab() -> Lab {
    Lab::new(rustc(STABLE).expect("stable toolchain"))
}

fn module_fixture(lab: &Lab) {
    lab.write("lib/data.txt", "one");
    lab.write(
        "lib/src/lib.rs",
        "mod a;\npub const DATA: &str = include_str!(\"../data.txt\");\n\
         pub const E: Option<&str> = option_env!(\"CHUGUN_T_ENV\");\n\
         pub fn f() -> u32 { a::g() }\n",
    );
    lab.write("lib/src/a.rs", "pub fn g() -> u32 { 1 }\n");
}

fn assert_miss_then_hit_after_restore(
    label: &str,
    mutate: &dyn Fn(),
    restore: &dyn Fn(),
    run: &dyn Fn() -> lab::Ran,
) {
    mutate();
    let changed = run();
    assert_ne!(changed.event, "hit", "false hit after changing {label}");
    restore();
    let back = run();
    assert_eq!(
        back.event, "hit",
        "no hit after restoring {label}: {}",
        back.detail
    );
}

#[test]
fn key_fuzzing_single_inputs_never_hit() {
    let lab = stable_lab();
    module_fixture(&lab);
    let base = || lab.unit("lib");
    assert_eq!(base().run().event, "miss-published");
    let again = base().run();
    assert_eq!(again.event, "hit");

    let flag_cases: [&[&str]; 5] = [
        &["-C", "opt-level=1"],
        &["--cfg", "chugun_flag"],
        &["--edition=2018"],
        &["-C", "debuginfo=0"],
        &["--cap-lints", "allow"],
    ];
    for flags in flag_cases {
        let changed = base().args(flags).run();
        assert_ne!(changed.event, "hit", "false hit with {flags:?}");
    }

    let env_cases = [
        ("CHUGUN_T_ENV", "x"),
        ("CARGO_PKG_VERSION", "9.9.9"),
        ("MACOSX_DEPLOYMENT_TARGET", "11.0"),
        ("RUSTC_BOOTSTRAP", "1"),
    ];
    for (name, value) in env_cases {
        let changed = base().env(name, value).run();
        assert_ne!(changed.event, "hit", "false hit with env {name}");
    }

    let cases: [(&str, &str, &str, &str); 3] = [
        ("root source", "lib/src/lib.rs", "// x\n", ""),
        (
            "module file",
            "lib/src/a.rs",
            "pub fn g() -> u32 { 2 }\n",
            "",
        ),
        ("include_str file", "lib/data.txt", "two", ""),
    ];
    for (label, file, new, _) in cases {
        let path = lab.work().join(file);
        let original = fs::read_to_string(&path).unwrap();
        let edited = if label == "root source" {
            format!("{original}{new}")
        } else {
            new.to_owned()
        };
        assert_miss_then_hit_after_restore(
            label,
            &|| fs::write(&path, &edited).unwrap(),
            &|| fs::write(&path, &original).unwrap(),
            &|| base().run(),
        );
    }
}

#[test]
fn env_dep_changes_invalidate_the_record() {
    let lab = stable_lab();
    module_fixture(&lab);
    let with = |v: &str| lab.unit("lib").env("CHUGUN_T_ENV", v).run();
    assert_eq!(with("a").event, "miss-published");
    assert_eq!(with("a").event, "hit");
    assert_ne!(with("b").event, "hit");
    assert_eq!(with("a").event, "hit");
    assert_ne!(lab.unit("lib").run().event, "hit");
}

#[test]
fn a_cargo_variable_of_the_user_counts_only_where_a_crate_reads_it() {
    let lab = stable_lab();
    lab.write("quiet/src/lib.rs", "pub fn f() -> u32 { 1 }\n");
    lab.write(
        "reads/src/lib.rs",
        "pub fn f() -> Option<&'static str> { option_env!(\"CARGO_SLOT_HELD\") }\n",
    );
    let with = |unit: &str, pid: &str| lab.unit(unit).env("CARGO_SLOT_HELD", pid).run().event;
    assert_eq!(lab.unit("quiet").run().event, "miss-published");
    assert_eq!(with("quiet", "1"), "hit");
    assert_eq!(with("quiet", "2"), "hit");
    assert_eq!(lab.unit("reads").run().event, "miss-published");
    assert_eq!(with("reads", "1"), "miss-published");
    assert_eq!(with("reads", "2"), "miss-published");
    assert_eq!(with("reads", "1"), "hit");
}

#[test]
fn shadowing_module_file_is_a_miss_not_a_stale_hit() {
    let lab = stable_lab();
    module_fixture(&lab);
    assert_eq!(lab.unit("lib").run().event, "miss-published");
    lab.write("lib/src/a/mod.rs", "pub fn g() -> u32 { 3 }\n");
    let shadowed = lab.unit("lib").run();
    assert!(!shadowed.ok, "rustc must reject the ambiguous module");
    assert_eq!(shadowed.event, "miss-failed");
    lab.remove("lib/src/a/mod.rs");
    assert_eq!(lab.unit("lib").run().event, "hit");
}

#[test]
fn dependency_content_is_part_of_the_key() {
    let lab = stable_lab();
    lab.write("dep/src/lib.rs", "pub fn d() -> u32 { 1 }\n");
    lab.write("app/src/lib.rs", "pub fn f() -> u32 { dep::d() }\n");
    let dep = || lab.unit("dep");
    let app = || lab.unit("app").externs("dep", "dep", "rmeta");
    dep().run();
    assert_eq!(app().run().event, "miss-published");
    assert_eq!(app().run().event, "hit");
    lab.write("dep/src/lib.rs", "pub fn d() -> u32 { 2 }\n");
    dep().run();
    assert_ne!(app().run().event, "hit");
}

#[test]
fn transitive_search_dir_content_is_part_of_the_key() {
    let lab = stable_lab();
    lab.write("base/src/lib.rs", "pub fn b() -> u32 { 1 }\n");
    lab.write("mid/src/lib.rs", "pub fn m() -> u32 { base::b() }\n");
    lab.write("app/src/lib.rs", "pub fn f() -> u32 { mid::m() }\n");
    lab.unit("base").run();
    lab.unit("mid").externs("base", "base", "rmeta").run();
    let app = || {
        lab.unit("app")
            .externs("mid", "mid", "rmeta")
            .search("base")
    };
    assert_eq!(app().run().event, "miss-published");
    assert_eq!(app().run().event, "hit");
    lab.write("base/src/lib.rs", "pub fn b() -> u32 { 5 }\n");
    lab.unit("base").run();
    assert_ne!(app().run().event, "hit");
}

#[test]
fn another_toolchain_never_shares_a_key() {
    let (Some(stable), Some(nightly)) = (rustc(STABLE), rustc(NIGHTLY)) else {
        return;
    };
    let lab = Lab::new(stable);
    module_fixture(&lab);
    assert_eq!(lab.unit("lib").run().event, "miss-published");
    let other = lab.unit("lib").rustc(&nightly).run();
    assert_ne!(other.event, "hit");
}

#[test]
fn hit_replays_diagnostics_and_rewrites_the_output_directory() {
    let lab = stable_lab();
    lab.write("w/src/lib.rs", "pub fn f() { let unused = 1; }\n");
    let first_out = lab.work().join("o1");
    let second_out = lab.work().join("o2");
    let miss = lab.unit("w").out(&first_out).run();
    assert_eq!(miss.event, "miss-published");
    assert!(miss.stderr.contains("unused variable"));
    let record = fs::read_to_string(&walk(&lab.store().join("actions"))[0]).unwrap();
    assert!(record.contains("\"kind\":\"rustc-compile/"));
    assert!(record.contains("\"exposure\":\"interface\",\"form\":\"file\""));
    let hit = lab.unit("w").out(&second_out).run();
    assert_eq!(hit.event, "hit");
    // JSON doubles the separator of Windows.
    let part = |dir: &str| {
        let sep = MAIN_SEPARATOR_STR.escape_default();
        format!("{sep}{dir}{sep}")
    };
    assert_eq!(hit.stderr, miss.stderr.replace(&part("o1"), &part("o2")));
    for name in ["libw-w.rlib", "libw-w.rmeta", "w-w.d"] {
        assert!(second_out.join(name).is_file(), "{name} was not delivered");
    }
    let dep_info = fs::read_to_string(second_out.join("w-w.d")).unwrap();
    assert!(dep_info.contains("o2") && !dep_info.contains("o1"));
}

#[test]
fn records_never_hold_environment_values() {
    let lab = stable_lab();
    module_fixture(&lab);
    let secret = "s3cr3t-value-123";
    lab.unit("lib").env("CHUGUN_T_ENV", secret).run();
    let dep_info = fs::read_to_string(lab.out("lib").join("lib-lib.d")).unwrap();
    assert!(
        dep_info.contains(secret),
        "rustc writes the value; the fixture is meaningless"
    );
    let hit = lab
        .unit("lib")
        .env("CHUGUN_T_ENV", secret)
        .out(&lab.work().join("o2"))
        .run();
    assert_eq!(hit.event, "hit");
    let delivered = fs::read_to_string(lab.work().join("o2/lib-lib.d")).unwrap();
    assert!(delivered.contains(&format!("CHUGUN_T_ENV={secret}")));
    let records = walk(&lab.store().join("actions"));
    assert_ne!(records.len(), 0);
    for path in records {
        let text = fs::read_to_string(&path).unwrap();
        assert!(!text.contains(secret));
        for blob in blob_ids(&text) {
            let object = lab
                .store()
                .join("objects/sha256")
                .join(&blob[..2])
                .join(&blob[2..]);
            let bytes = fs::read(object).unwrap();
            let is_dep_info = text.contains(&format!(
                "\"blob\":\"sha256:{blob}\",\"name\":\"lib-lib.d\""
            )) || text
                .contains(&format!("sha256:{blob}\",\"role\":\"dep-info\""));
            if is_dep_info {
                assert!(!String::from_utf8_lossy(&bytes).contains(secret));
            }
        }
    }
}

fn walk(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut out = files_below(dir);
    out.retain(|path| path.extension().is_some_and(|e| e == "json"));
    out
}

fn blob_ids(record: &str) -> Vec<String> {
    record
        .split("sha256:")
        .skip(1)
        .map(|rest| rest[..64].to_owned())
        .collect()
}

#[test]
fn a_static_library_of_a_native_directory_is_part_of_the_key() {
    let lab = stable_lab();
    lab.write("p/src/lib.rs", "pub fn f() {}\n");
    let native = lab.work().join("native");
    let library = native.join(if cfg!(windows) { "c1.lib" } else { "libc1.a" });
    let archive = |text: &str| {
        lab.write("c.txt", text);
        fs::create_dir_all(&native).unwrap();
        let _ = fs::remove_file(&library);
        let made = Command::new("ar")
            .arg("rcS")
            .arg(&library)
            .arg(lab.work().join("c.txt"))
            .status()
            .unwrap();
        assert!(made.success());
    };
    let build = |name: &str| {
        let dir = format!("native={}", native.display());
        lab.unit("p").args(&["-L", &dir, "-l", name]).run()
    };
    archive("one");
    let first = build("static=c1");
    assert_eq!(first.event, "miss-published", "{}", first.detail);
    assert_eq!(build("static=c1").event, "hit");
    archive("two");
    assert_eq!(build("static=c1").event, "miss-published");
    let elsewhere = build("static=nowhere");
    assert!(
        elsewhere.detail.contains("static-native-library"),
        "{}",
        elsewhere.detail
    );
}

#[test]
fn unsupported_invocations_run_plain_rustc() {
    let lab = stable_lab();
    lab.write("bin/src/lib.rs", "fn main() {}\n");
    let cases: [(&[&str], &str); 3] = [
        (&["-C", "save-temps"], "-C save-temps"),
        (&["--print", "cfg"], "reason=policy:probe probe --print"),
        (&["-C", "lto=fat"], "-C lto"),
    ];
    for (flags, reason) in cases {
        let ran = lab.unit("bin").args(flags).run();
        assert!(ran.ok);
        assert_eq!(ran.event, "passthrough");
        assert!(ran.detail.contains(reason), "{}", ran.detail);
    }
    assert!(lab.out("bin").join("libbin-bin.rlib").is_file());
}

#[test]
fn internal_failure_falls_back_in_fail_open_mode_and_fails_in_strict_mode() {
    let lab = stable_lab();
    module_fixture(&lab);
    let blocked = lab.work().join("not-a-dir");
    fs::write(&blocked, "x").unwrap();

    let ran = lab
        .unit("lib")
        .store(&blocked)
        .env("CHUGUN_STRICT", "0")
        .run();
    assert!(ran.ok, "{}", ran.stderr);
    assert_eq!(ran.event, "fallback");
    assert!(
        ran.detail.contains("reason=internal:setup"),
        "{}",
        ran.detail
    );
    assert!(lab.out("lib").join("liblib-lib.rlib").is_file());
    let counters = fs::read_to_string(lab.work().join("not-a-dir/stats/fallbacks"));
    assert!(counters.is_err(), "no store, no counters");

    fs::create_dir_all(lab.store()).unwrap();
    fs::write(lab.store().join("hmac.key"), "short").unwrap();
    let ran = lab.unit("lib").env("CHUGUN_STRICT", "0").run();
    assert!(ran.ok);
    assert_eq!(ran.event, "fallback");
    let counters = fs::read_to_string(lab.store().join("stats/fallbacks")).unwrap();
    assert_eq!(counters, "internal:setup\n");

    let strict = lab.unit("lib").run();
    assert!(!strict.ok);
    assert_eq!(strict.code, Some(70));
    assert!(
        strict.stderr.contains("CHUGUN_STRICT=1"),
        "{}",
        strict.stderr
    );
}

#[test]
fn an_incremental_unit_is_published_once_and_edits_stay_in_the_worktree() {
    let lab = stable_lab();
    let source = |answer: u32| format!("pub fn f() -> u32 {{ {answer} }}\n");
    let records = || {
        fs::read_dir(lab.store().join("objects/sha256"))
            .unwrap()
            .count()
    };
    let build = |tree: &str| {
        let target = lab.work().join(tree).join("target/debug");
        let incremental = format!("incremental={}", target.join("incremental").display());
        lab.unit("p")
            .args(&["-C", &incremental])
            .out(&target.join("deps"))
            .run()
    };
    let rlib = |tree: &str| {
        let deps = lab.work().join(tree).join("target/debug/deps");
        fs::read(deps.join("libp-p.rlib")).unwrap()
    };
    lab.write("p/src/lib.rs", &source(1));
    assert_eq!(build("one").event, "miss-published");
    assert_eq!(build("two").event, "hit");
    assert_eq!(rlib("one"), rlib("two"));
    let kept = records();

    lab.write("p/src/lib.rs", &source(2));
    for tree in ["one", "two"] {
        let edited = build(tree);
        assert_eq!(edited.event, "miss-unpublished", "{}", edited.detail);
        let state = lab.work().join(tree).join("target/debug/incremental/p-p");
        assert!(state.is_dir(), "the unit keeps its incremental state");
    }
    assert_eq!(records(), kept, "an edit adds nothing to the store");

    lab.write("p/src/lib.rs", &source(1));
    assert_eq!(build("two").event, "hit", "back to the cached source");
    assert_ne!(rlib("one"), rlib("two"));
}

/// A crate with one module for each object file, in worktrees that have a target directory each.
struct Trees(Lab);

impl Trees {
    const MODULES: usize = 6;

    fn new() -> Self {
        Self(stable_lab())
    }

    fn dir(&self, tree: &str) -> PathBuf {
        self.0.work().join(tree)
    }

    fn state(&self, tree: &str) -> PathBuf {
        self.dir(tree).join("target/debug/incremental/p-p")
    }

    fn add(&self, tree: &str) {
        self.0.write(&format!("{tree}/target/CACHEDIR.TAG"), "");
        let mods: Vec<String> = (0..Self::MODULES)
            .map(|i| format!("pub mod m{i};\n"))
            .collect();
        self.0
            .write(&format!("{tree}/p/src/lib.rs"), &mods.concat());
        (0..Self::MODULES).for_each(|i| self.edit(tree, i, "one"));
    }

    fn edit(&self, tree: &str, module: usize, text: &str) {
        let body = format!(
            "pub fn f(x: &str) -> String {{ format!(\"{{x}} {text} {module} {{}}\", file!()) }}\n"
        );
        self.0.write(&format!("{tree}/p/src/m{module}.rs"), &body);
    }

    fn unit(&self, tree: &str) -> Unit<'_> {
        self.unit_in(tree, &self.dir(tree).join("target"))
    }

    /// The pinned toolchain takes a `-Z` flag when the caller sets `RUSTC_BOOTSTRAP`.
    fn unit_in(&self, tree: &str, target: &Path) -> Unit<'_> {
        let incremental = format!("incremental={}", target.join("debug/incremental").display());
        self.0
            .unit("p")
            .cwd(&self.dir(tree))
            .env("RUSTC_BOOTSTRAP", "1")
            .env("CHUGUN_T_DIR", self.dir(tree).to_str().unwrap())
            .args(&["-C", &incremental, "-C", "debuginfo=2"])
            .out(&target.join("debug/deps"))
    }

    fn event(&self, tree: &str) -> String {
        let ran = self.unit(tree).run();
        assert!(ran.ok, "{}", ran.stderr);
        ran.event
    }

    /// Worktree `one` has state, and the unit of worktree `two` came from the store.
    fn with_donor() -> Self {
        let trees = Self::new();
        trees.add("one");
        trees.add("two");
        assert_eq!(trees.event("one"), "miss-published");
        assert_eq!(trees.event("two"), "hit");
        trees
    }

    fn session(&self, tree: &str) -> PathBuf {
        let mut found: Vec<PathBuf> = files_below(&self.state(tree))
            .into_iter()
            .filter(|f| f.ends_with("dep-graph.bin"))
            .map(|f| f.parent().unwrap().to_path_buf())
            .collect();
        found.sort();
        found.pop().expect("a finished session")
    }

    fn break_graph(&self, tree: &str) {
        let graph = self.session(tree).join("dep-graph.bin");
        let mut bytes = fs::read(&graph).unwrap();
        let (start, end) = (64, bytes.len() - 64);
        bytes[start..end].fill(0xff);
        fs::write(&graph, bytes).unwrap();
    }

    /// Compiles worktree `two` with an error in its source.
    fn fails(&self, text: &str) {
        self.0.write("two/p/src/m3.rs", text);
        assert!(!self.unit("two").run().ok);
    }

    /// The object files and the metadata, which hold everything that rustc made from the source.
    fn result(&self, tree: &str) -> BTreeMap<OsString, Vec<u8>> {
        let mut files = files_below(&self.session(tree));
        files.retain(|f| f.extension().is_some_and(|e| e == "o"));
        assert!(files.len() >= Self::MODULES);
        files.push(self.dir(tree).join("target/debug/deps/libp-p.rmeta"));
        files
            .into_iter()
            .map(|f| (f.file_name().unwrap().to_owned(), stable_part(&f)))
            .collect()
    }

    /// The result of the same source in the same directory without any state or store.
    fn clean_result(&self, tree: &str) -> BTreeMap<OsString, Vec<u8>> {
        fs::remove_dir_all(self.state(tree)).unwrap();
        let store = self.0.home().join("clean-store");
        let ran = self.unit(tree).store(&store).run();
        assert_eq!(ran.event, "miss-published", "{}", ran.detail);
        let result = self.result(tree);
        fs::remove_dir_all(store).unwrap();
        result
    }

    fn records(&self) -> usize {
        let objects = self.0.store().join("objects/sha256");
        fs::read_dir(objects).unwrap().count()
    }

    /// How often a compile started from the state of another worktree.
    fn seeded(&self) -> usize {
        let log = fs::read_to_string(self.0.log_path()).unwrap();
        assert!(!log.contains(" degraded "), "{log}");
        log.matches(" seeded label=p from ").count()
    }

    /// When the first of these compiles started, in milliseconds.
    fn seeded_at(&self) -> i64 {
        let log = fs::read_to_string(self.0.log_path()).unwrap();
        let line = log
            .lines()
            .find(|l| l.contains(" seeded label=p "))
            .unwrap();
        line.split(' ').next().unwrap().parse().unwrap()
    }
}

fn files_below(dir: &Path) -> Vec<PathBuf> {
    fs::read_dir(dir)
        .unwrap()
        .flatten()
        .flat_map(|e| match e.path() {
            path if path.is_dir() => files_below(&path),
            path => vec![path],
        })
        .collect()
}

#[test]
fn an_edit_in_a_new_worktree_starts_from_the_state_of_another_one() {
    let trees = Trees::with_donor();
    let facts = |tree: &str| -> BTreeMap<PathBuf, (Stat, Vec<u8>)> {
        files_below(&trees.state(tree))
            .into_iter()
            .map(|f| {
                let stat = Stat::of(&f).unwrap();
                let bytes = fs::read(&f).unwrap();
                (f, (stat, bytes))
            })
            .collect()
    };
    let donor = facts("one");
    let stored = trees.records();

    trees.edit("two", 3, "two");
    assert_eq!(trees.event("two"), "miss-unpublished");
    assert_eq!(trees.seeded(), 1);
    assert_eq!(facts("one"), donor, "the donor stays as it was");
    let inodes: BTreeSet<_> = donor.values().map(|(stat, _)| stat.inode()).collect();
    assert!(
        facts("two")
            .values()
            .all(|(stat, _)| !inodes.contains(&stat.inode()))
    );

    // rustc links an object that it reuses, so the object keeps the time from before the compile.
    let mut objects = facts("two");
    objects.retain(|f, _| f.extension().is_some_and(|e| e == "o"));
    let started = trees.seeded_at();
    let is_reused =
        |(stat, _): &&(Stat, Vec<u8>)| stat.modified_ns / 1_000_000 <= i128::from(started);
    let reused = objects.values().filter(is_reused).count();
    assert_eq!(reused, objects.len() - 1, "one module changed");

    let edited = trees.result("two");
    assert_eq!(edited, trees.clean_result("two"));

    // The unit has state of its own now. An edit there, and the way back, publish nothing.
    trees.edit("two", 1, "three");
    assert_eq!(trees.event("two"), "miss-unpublished");
    assert_eq!(trees.seeded(), 1);
    assert_eq!(trees.records(), stored, "an edit adds nothing to the store");
}

/// Both worktrees have the same source, which gives another value in each one. The state of the
/// donor holds the values of the donor.
#[test]
fn a_seeded_compile_has_the_paths_and_the_files_of_its_own_worktree() {
    let trees = Trees::with_donor();
    let dir = |tree: &str| trees.dir(tree).to_str().unwrap().to_owned();
    for tree in ["one", "two"] {
        let body = "pub fn dir() -> &'static str { env!(\"CHUGUN_T_DIR\") }\n\
            pub fn note() -> &'static str { include_str!(concat!(env!(\"CHUGUN_T_DIR\"), \"/note\")) }\n\
            pub fn at() -> &'static str { concat!(file!(), \"!\") }\n";
        trees.0.write(&format!("{tree}/p/src/m1.rs"), body);
        trees
            .0
            .write(&format!("{tree}/note"), &format!("note-of-{tree}"));
        assert_eq!(trees.event(tree), "miss-unpublished");
    }
    assert_eq!(trees.seeded(), 1);
    let seeded = trees.result("two");
    let holds = |text: &str| {
        let text = text.as_bytes();
        seeded
            .values()
            .any(|b| b.windows(text.len()).any(|w| w == text))
    };
    assert_eq!((holds("note-of-two"), holds("note-of-one")), (true, false));
    assert_eq!((holds(&dir("two")), holds(&dir("one"))), (true, false));
    assert_eq!(seeded, trees.clean_result("two"));
}

/// With `-Z cache-proc-macros`, rustc would take the expansion of the donor for the same tokens.
#[test]
fn a_seeded_compile_runs_its_derive_macros_again() {
    let trees = Trees::new();
    let source = "extern crate proc_macro;\nuse proc_macro::TokenStream;\n\
        #[proc_macro_derive(Place)]\npub fn place(_: TokenStream) -> TokenStream {\n\
        let at = std::env::var(\"CHUGUN_T_DIR\").unwrap();\n\
        format!(\"impl P {{ pub fn at() -> &'static str {{ {at:?} }} }}\").parse().unwrap()\n}\n";
    trees.0.write("pm/src/lib.rs", source);
    assert!(trees.0.unit("pm").proc_macro().run().ok);
    let run = |tree: &str| {
        let unit = trees.unit(tree).arg("-Zcache-proc-macros");
        let ran = unit.externs("pm", "pm", DLL_EXTENSION).run();
        assert!(ran.ok, "{}", ran.stderr);
        ran.event
    };
    trees.add("one");
    trees.add("two");
    assert_eq!(run("one"), "miss-published");
    assert_eq!(run("two"), "hit");
    for tree in ["one", "two"] {
        let body = "#[derive(pm::Place)]\npub struct P;\n";
        trees.0.write(&format!("{tree}/p/src/m1.rs"), body);
        assert_eq!(run(tree), "miss-unpublished");
    }
    assert_eq!(trees.seeded(), 1);
    let seeded = trees.result("two");
    let holds = |tree: &str| {
        let dir = trees.dir(tree);
        let text = dir.to_str().unwrap().as_bytes();
        let mut files = seeded.values();
        files.any(|b| b.windows(text.len()).any(|w| w == text))
    };
    assert_eq!((holds("two"), holds("one")), (true, false));
}

#[test]
fn a_donor_that_cannot_serve_gives_a_full_compile() {
    type Damage<'a> = &'a (dyn Fn(&Path) + Sync);
    let truncate = |session: &Path| {
        let file = session.join("dep-graph.bin");
        let bytes = fs::read(&file).unwrap();
        fs::write(&file, &bytes[..bytes.len() / 2]).unwrap();
    };
    let sibling = |session: &Path, end: &str| {
        let name = session.file_name().unwrap().to_str().unwrap();
        session.with_file_name(format!("{}{end}", name.rsplit_once('-').unwrap().0))
    };
    let cases: [(&str, bool, Damage<'_>); 7] = [
        ("half a graph", true, &truncate),
        ("an empty graph", true, &|s| {
            fs::write(s.join("dep-graph.bin"), "").unwrap();
        }),
        ("no list of work products", false, &|s| {
            fs::remove_file(s.join("work-products.bin")).unwrap();
        }),
        ("a directory in the session", false, &|s| {
            fs::create_dir(s.join("more")).unwrap();
        }),
        ("no lock file", false, &|s| {
            fs::remove_file(sibling(s, ".lock")).unwrap();
        }),
        ("not finished", false, &|s| {
            fs::rename(s, sibling(s, "-working")).unwrap();
        }),
        ("gone", false, &|s| fs::remove_dir_all(s).unwrap()),
    ];
    std::thread::scope(|scope| {
        for (name, copied, damage) in cases {
            scope.spawn(move || {
                let trees = Trees::with_donor();
                damage(&trees.session("one"));
                trees.edit("two", 3, "two");
                assert_eq!(trees.event("two"), "miss-unpublished", "{name}");
                assert_eq!(trees.seeded(), usize::from(copied), "{name}");
                assert_eq!(trees.result("two"), trees.clean_result("two"), "{name}");
            });
        }
    });
}

#[test]
fn the_dep_info_names_the_full_output_directory_whatever_the_caller_asks_for() {
    let trees = Trees::new();
    for (tree, flag) in [
        ("one", "-Zbinary-dep-depinfo"),
        ("two", "-Zunstable-options"),
    ] {
        trees.add(tree);
        assert!(trees.unit(tree).args(&[flag]).run().ok);
        let deps = trees.dir(tree).join("target").join("debug/deps");
        let text = fs::read_to_string(deps.join("p-p.d")).unwrap();
        let first = deps.join("p-p.d").display().to_string();
        assert!(text.starts_with(&first), "{text}");
    }
}

#[test]
fn a_donor_that_rustc_deletes_now_is_left_alone() {
    let trees = Trees::with_donor();
    let lock = files_below(&trees.state("one"))
        .into_iter()
        .find(|f| f.extension().is_some_and(|e| e == "lock"))
        .unwrap();
    let held = fs::File::open(lock).unwrap();
    held.try_lock().unwrap();
    trees.edit("two", 3, "two");
    assert_eq!(trees.event("two"), "miss-unpublished");
    assert_eq!(trees.seeded(), 0);
}

/// rustc has no checksum for its state, so it reads a graph that is damaged in the middle.
#[test]
fn a_donor_that_breaks_rustc_gives_a_full_compile() {
    let trees = Trees::with_donor();
    trees.break_graph("one");
    trees.edit("two", 3, "two");
    assert_eq!(trees.event("two"), "miss-unpublished");
    let log = fs::read_to_string(trees.0.log_path()).unwrap();
    assert!(log.contains(" seeded label=p from "), "{log}");
    let broke = " degraded label=p cannot use the state of another worktree: rustc ended with ";
    assert!(log.contains(broke), "the damage has an effect: {log}");
    assert_eq!(trees.result("two"), trees.clean_result("two"));
}

/// The user can have a type error in the first compile with a state. The state can break rustc
/// only in a later one.
#[test]
fn a_borrowed_state_that_breaks_a_later_compile_goes_and_does_not_come_back() {
    let trees = Trees::with_donor();
    let unfinished = trees.state("two").join("seeding");
    fs::create_dir(&unfinished).unwrap();
    trees.fails("pub fn f() -> u8 { \"no number\" }\n");
    assert_eq!(trees.seeded(), 1);
    assert!(!unfinished.exists());

    trees.break_graph("two");
    trees.edit("two", 3, "two");
    assert_eq!(trees.event("two"), "miss-unpublished");
    let log = fs::read_to_string(trees.0.log_path()).unwrap();
    assert!(
        log.contains("rustc ended with "),
        "the damage has an effect: {log}"
    );
    let reports = fs::read_dir(trees.dir("two")).unwrap().flatten();
    let reports = reports.filter(|e| e.file_name().to_string_lossy().contains("rustc-ice"));
    assert_eq!(reports.count(), 0);
    assert_eq!(trees.result("two"), trees.clean_result("two"));

    // A break after the notice of the metadata leaves the unit without a session.
    let trees = Trees::with_donor();
    trees.fails("pub fn f() -> u8 { \"\" }\n");
    fs::remove_dir_all(trees.session("two")).unwrap();
    trees.edit("two", 3, "two");
    assert_eq!(trees.event("two"), "miss-unpublished");
    assert_eq!(trees.seeded(), 1, "a unit takes one state");
}

#[cfg(unix)]
#[test]
fn a_donor_that_cannot_be_read_does_not_hide_another_one() {
    let trees = Trees::with_donor();
    trees.add("three");
    fs::remove_dir_all(trees.0.store()).unwrap();
    for (tree, event) in [
        ("one", "miss-unpublished"),
        ("three", "miss-published"),
        ("two", "hit"),
    ] {
        assert_eq!(trees.event(tree), event, "{tree}");
    }
    let closed = trees.session("three").parent().unwrap().to_path_buf();
    fs::set_permissions(&closed, std::os::unix::fs::PermissionsExt::from_mode(0o000)).unwrap();
    trees.edit("two", 3, "two");
    let event = trees.event("two");
    os::allow_execute(&closed).unwrap();
    assert_eq!(event, "miss-unpublished");
    let log = fs::read_to_string(trees.0.log_path()).unwrap();
    assert!(
        log.contains(" seeded label=p from ") && log.contains(" degraded "),
        "{log}"
    );
}

#[test]
fn rustc_drops_the_state_of_a_unit_with_other_options() {
    let trees = Trees::with_donor();
    trees.add("three");
    let other = trees.unit("three").args(&["-C", "overflow-checks=off"]);
    assert_eq!(other.run().event, "miss-published");
    trees.edit("two", 3, "two");
    assert_eq!(trees.event("two"), "miss-unpublished");
    assert_eq!(trees.seeded(), 1, "the newest state is the one of three");
    assert_eq!(trees.result("two"), trees.clean_result("two"));
}

#[test]
fn a_toolchain_that_cannot_share_state_is_not_seeded() {
    let trees = Trees::with_donor();
    let stable = |tree: &str| trees.unit(tree).env("RUSTC_BOOTSTRAP", "0").run();
    let off = |tree: &str| trees.unit(tree).env("CHUGUN_SEED", "off").run();
    trees.edit("two", 3, "two");
    assert_eq!(off("two").event, "miss-unpublished");
    trees.add("three");
    trees.add("four");
    assert_eq!(stable("three").event, "miss-published");
    assert_eq!(stable("four").event, "hit");
    trees.edit("four", 3, "two");
    assert_eq!(stable("four").event, "miss-unpublished");
    assert_eq!(trees.seeded(), 0);
}

/// The outputs name the same paths wherever the target directory is, so one record serves both.
/// `chugun check` compiles ahead in a directory of the store.
#[test]
fn a_target_directory_outside_the_worktree_shares_the_records() {
    let trees = Trees::new();
    let outside = os::canonical(trees.0.home()).unwrap().join("elsewhere");
    let build = |tree: &str, target: &Path, store: &Path| {
        fs::create_dir_all(target).unwrap();
        fs::write(target.join("CACHEDIR.TAG"), "").unwrap();
        // As Cargo spells it.
        let out_dir = target.join("debug").join("build").join("p/out");
        fs::create_dir_all(&out_dir).unwrap();
        fs::write(
            out_dir.join("gen.rs"),
            "pub fn g() -> &'static str { file!() }\n",
        )
        .unwrap();
        let ran = trees
            .unit_in(tree, target)
            .env("OUT_DIR", out_dir.to_str().unwrap())
            .store(store)
            .run();
        assert!(ran.ok, "{}", ran.stderr);
        ran
    };
    for tree in ["one", "two"] {
        trees.add(tree);
        let root = "include!(concat!(env!(\"OUT_DIR\"), \"/gen.rs\"));\npub mod m0;\n";
        trees.0.write(&format!("{tree}/p/src/lib.rs"), root);
    }
    let inside = trees.dir("one").join("target");
    let store = trees.0.store();
    assert_eq!(build("one", &inside, &store).event, "miss-published");
    let below = trees.dir("one").join("target/ra");
    assert_eq!(
        build("one", &below, &store).event,
        "hit",
        "as rust-analyzer builds"
    );
    let hit = build("two", &outside, &store);
    assert_eq!(hit.event, "hit");
    let notice = outside.join("debug/deps").join("libp-p.rmeta");
    let notice = notice.to_str().unwrap().escape_default().to_string();
    assert!(hit.stderr.contains(&notice), "{}", hit.stderr);
    let dep_info = fs::read_to_string(outside.join("debug/deps/p-p.d")).unwrap();
    assert!(
        dep_info.starts_with(outside.to_str().unwrap()),
        "{dep_info}"
    );

    let rmeta = |target: &Path| fs::read(target.join("debug/deps/libp-p.rmeta")).unwrap();
    let delivered = rmeta(&outside);
    fs::remove_dir_all(&outside).unwrap();
    let other_store = trees.0.home().join("other-store");
    let compiled = build("two", &outside, &other_store);
    assert_eq!(compiled.event, "miss-published");
    assert_eq!(rmeta(&outside), delivered);
    let text = String::from_utf8_lossy(&delivered).into_owned();
    let text = text.replace('\\', "/");
    assert!(text.contains("/chugun/cwd/target/debug/build/p/out/gen.rs"));
}

/// Runs a command of chugun on the store of the lab and returns its output.
fn chugun(lab: &Lab, args: &[&str], env: &[(&str, &str)]) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_chugun"))
        .args(args)
        .env("CHUGUN_STORE", lab.store())
        .env("CHUGUN_LOG_FILE", lab.log_path())
        .envs(env.iter().copied())
        .output()
        .unwrap();
    let errors = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{errors}");
    String::from_utf8(out.stdout).unwrap()
}

#[test]
fn a_collection_keeps_the_units_that_a_target_directory_has() {
    let lab = stable_lab();
    let config = lab.work().join("config.toml");
    fs::write(&config, "keep_days = 0\n").unwrap();
    let build = |tree: &str, answer: u32| {
        lab.write(
            "p/src/lib.rs",
            &format!("pub fn f() -> u32 {{ {answer} }}\n"),
        );
        let target = lab.work().join(tree).join("target");
        fs::create_dir_all(&target).unwrap();
        fs::write(target.join("CACHEDIR.TAG"), "").unwrap();
        lab.unit("p").out(&target.join("debug/deps")).run().event
    };
    let collect = || {
        let env = [
            ("CHUGUN_CONFIG", config.to_str().unwrap()),
            ("CHUGUN_STORE_FLOOR_GB", "0"),
        ];
        chugun(&lab, &["gc", "--delete", "--yes"], &env);
    };
    assert_eq!(build("one", 1), "miss-published");
    assert_eq!(build("two", 1), "hit");
    assert_eq!(build("one", 2), "miss-published");
    collect();
    assert_eq!(
        build("three", 1),
        "hit",
        "the second worktree has version 1"
    );
    assert_eq!(build("two", 2), "hit");
    assert_eq!(build("three", 2), "hit");
    collect();
    assert_eq!(build("four", 2), "hit");
    assert_eq!(
        build("four", 1),
        "miss-published",
        "no worktree has version 1"
    );
    for tree in ["one", "two", "three", "four"] {
        fs::remove_dir_all(lab.work().join(tree)).unwrap();
    }
    collect();
    assert_eq!(build("five", 2), "miss-published", "each worktree is gone");
}

/// A record that is a pipe holds the collector in its scan.
#[cfg(unix)]
#[test]
fn a_build_does_not_wait_for_the_scan_of_a_collection() {
    let lab = stable_lab();
    lab.write("p/src/lib.rs", "pub fn f() -> u32 { 1 }\n");
    let pipe = lab.store().join("actions/00/00/pipe.json");
    fs::create_dir_all(pipe.parent().unwrap()).unwrap();
    assert!(
        Command::new("mkfifo")
            .arg(&pipe)
            .status()
            .unwrap()
            .success()
    );
    let mut collector = Command::new(env!("CARGO_BIN_EXE_chugun"))
        .args(["gc", "--delete", "--yes"])
        .env("CHUGUN_STORE", lab.store())
        .env("CHUGUN_STORE_FLOOR_GB", "0")
        .env("CHUGUN_CONFIG", lab.work().join("config.toml"))
        .spawn()
        .unwrap();
    // The open waits for the collector.
    let hold = fs::File::options().write(true).open(&pipe).unwrap();
    let (ended, end) = std::sync::mpsc::channel();
    let events = std::thread::scope(|threads| {
        threads.spawn(|| ended.send([(); 2].map(|()| lab.unit("p").run().event)));
        let events = end.recv_timeout(std::time::Duration::from_secs(60));
        assert!(collector.try_wait().unwrap().is_none());
        drop(hold);
        events
    });
    assert_eq!(events.unwrap(), ["miss-published", "hit"]);
    assert!(collector.wait().unwrap().success());
}

#[test]
fn explain_names_the_inputs_that_changed() {
    let lab = stable_lab();
    let build = |dep: u32, app: &str| {
        lab.write(
            "dep/src/lib.rs",
            &format!("pub fn n() -> u32 {{ {dep} }}\n"),
        );
        lab.write(
            "my_app/src/lib.rs",
            "mod a;\npub fn f() -> u32 { dep::n() }\n",
        );
        lab.write("my_app/src/a.rs", app);
        lab.unit("dep").run();
        let ran = lab.unit("my_app").externs("dep", "dep", "rmeta").run();
        assert!(ran.ok, "{}", ran.stderr);
        ran.event
    };
    let explain = |name: &str| chugun(&lab, &["explain", name], &[]);
    fs::create_dir_all(lab.store()).unwrap();
    assert_eq!(build(1, "//\n"), "miss-published");
    assert_eq!(build(1, "// more\n"), "miss-published");
    let text = explain("my-app");
    assert!(text.contains("my_app-my_app: 2 records"), "{text}");
    assert!(text.contains("a.rs changed."), "{text}");
    assert!(!text.contains("The dependency"), "{text}");
    assert_eq!(text.matches("ago: miss-published").count(), 2, "{text}");
    assert_eq!(build(2, "// more\n"), "miss-published");
    let text = explain("my_app");
    assert_eq!(
        text.matches("The dependency dep changed.").count(),
        1,
        "{text}"
    );
    assert_eq!(text.matches("a.rs changed.").count(), 1, "{text}");
    assert!(explain("nothing").contains("no compile of nothing"));
}

#[test]
fn policy_decisions_stay_non_fatal_in_strict_mode() {
    let lab = stable_lab();
    lab.write("p/src/lib.rs", "pub fn f() {}\n");
    let ran = lab.unit("p").args(&["-C", "save-temps"]).run();
    assert!(ran.ok);
    assert_eq!(ran.event, "passthrough");
    let counters = fs::read_to_string(lab.store().join("stats/fallbacks")).unwrap();
    assert_eq!(counters, "policy:unsupported-codegen-option\n");
}

fn macro_source(answer: u32) -> String {
    format!(
        "extern crate proc_macro;\nuse proc_macro::TokenStream;\n#[proc_macro]\n\
         pub fn forty_two(_: TokenStream) -> TokenStream {{ \"{answer}\".parse().unwrap() }}\n"
    )
}

/// A macro that reads a variable by a name that no literal gives, so only a list entry can attest it.
fn impure_macro_source(answer: u32) -> String {
    macro_source(answer).replace(
        "{ \"",
        "{ let name = \"PM\"; let _ = std::env::var_os(name); \"",
    )
}

fn macro_chain(lab: &Lab) {
    chain(lab, &macro_source(42));
}

fn chain(lab: &Lab, source: &str) {
    lab.write("pm/src/lib.rs", source);
    lab.write("re/src/lib.rs", "pub use pm::forty_two;\n");
    lab.write("app/src/lib.rs", "pub fn f() -> u32 { re::forty_two!() }\n");
    lab.unit("pm").proc_macro().run();
    lab.unit("re").externs("pm", "pm", DLL_EXTENSION).run();
}

fn app_unit(lab: &Lab) -> lab::Unit<'_> {
    lab.unit("app").externs("re", "re", "rmeta").search("pm")
}

#[test]
fn a_pure_macro_is_cached_on_stable_and_an_impure_one_is_not() {
    let lab = stable_lab().unwatched();
    macro_chain(&lab);
    let first = app_unit(&lab).run();
    assert_eq!(first.event, "miss-published", "{}", first.detail);
    assert_eq!(app_unit(&lab).run().event, "hit");

    chain(&lab, &macro_source(43));
    assert_eq!(app_unit(&lab).run().event, "miss-published");

    chain(&lab, &impure_macro_source(44));
    let denied = app_unit(&lab).run();
    assert_eq!(denied.event, "miss-unpublished");
    assert!(denied.detail.contains("names `env`"), "{}", denied.detail);
}

#[test]
fn a_variable_that_a_macro_names_is_a_read_of_the_record_without_a_watch() {
    let lab = stable_lab().unwatched();
    let source = macro_source(45).replace("{ \"45\"", "{ std::env::var(\"PM\").unwrap()");
    chain(&lab, &source);
    let app = |value: &str| app_unit(&lab).env("PM", value).run();
    let first = app("1");
    assert_eq!(first.event, "miss-published", "{}", first.detail);
    assert_eq!(app("1").event, "hit");
    assert_eq!(app("2").event, "miss-published");
    assert_eq!(app("1").event, "hit");
}

#[test]
fn a_macro_that_plain_rustc_built_is_not_attested_by_the_source_check() {
    let lab = stable_lab().unwatched();
    lab.write("pm/src/lib.rs", &macro_source(42));
    lab.write("app/src/lib.rs", "pub fn f() -> u32 { pm::forty_two!() }\n");
    lab.unit("pm").proc_macro().build_plain();
    let unit = lab.unit("app").externs("pm", "pm", DLL_EXTENSION);
    let unseen = unit.run();
    assert_eq!(unseen.event, "miss-unpublished");
    assert!(unseen.detail.contains("did not see"), "{}", unseen.detail);

    lab.unit("pm").proc_macro().run();
    assert_eq!(unit.run().event, "miss-published");
}

/// Cargo does not compile a macro again when the store is gone, so the dylib stays.
#[test]
fn a_macro_from_before_the_loss_of_the_store_is_still_known() {
    let lab = stable_lab().unwatched();
    lab.write("pm/src/lib.rs", &macro_source(42));
    lab.write("app/src/lib.rs", "pub fn f() -> u32 { pm::forty_two!() }\n");
    let lose = || fs::remove_dir_all(lab.store()).unwrap();
    let macro_unit = || lab.unit("pm").proc_macro().run().event;
    let app = || lab.unit("app").externs("pm", "pm", DLL_EXTENSION).run();
    let attached = lab.out("pm").join(format!("{DLL_PREFIX}pm-pm.lineage"));

    assert_eq!(macro_unit(), "miss-published");
    lose();
    assert_eq!(app().event, "miss-published");

    fs::remove_file(&attached).unwrap();
    assert_eq!(macro_unit(), "miss-published");
    fs::remove_file(&attached).unwrap();
    assert_eq!(macro_unit(), "hit");
    lose();
    assert_eq!(app().event, "miss-published", "a hit leaves the file too");

    // The file is the one of another dylib, or a source is not the one of the compile.
    let old = fs::read(&attached).unwrap();
    lab.write("pm/src/lib.rs", &macro_source(43));
    lab.unit("pm").proc_macro().build_plain();
    lose();
    let other = app();
    assert!(other.detail.contains("did not see"), "{}", other.detail);
    assert_eq!(fs::read(&attached).unwrap(), old);
    assert_eq!(macro_unit(), "miss-published");
    lose();
    lab.write("pm/src/lib.rs", &impure_macro_source(43));
    let edited = app();
    assert!(edited.detail.contains("changed after"), "{}", edited.detail);
}

/// A macro that evaluates `body`, an expression of a type that prints as a literal.
fn reading_macro(body: &str) -> String {
    format!(
        "extern crate proc_macro;\nuse proc_macro::TokenStream;\n\
         #[proc_macro]\npub fn read(_: TokenStream) -> TokenStream {{\n\
         let value: usize = {{ {body} }};\n\
         value.to_string().parse().unwrap()\n}}\n\
         #[proc_macro]\npub fn idle(_: TokenStream) -> TokenStream {{ \"0\".parse().unwrap() }}\n"
    )
}

fn watched_labs() -> Vec<Lab> {
    let nightly = rustc(NIGHTLY).map(Lab::new);
    [Some(stable_lab()), nightly]
        .into_iter()
        .flatten()
        .collect()
}

/// Builds a unit that calls `pm::read!()` and one that only loads the macro. Returns the events.
fn run_reader(lab: &Lab, env: &[(&str, &str)]) -> (String, String) {
    lab.write("app/src/lib.rs", "pub fn f() -> usize { pm::read!() }\n");
    lab.write("idle/src/lib.rs", "pub fn f() -> usize { pm::idle!() }\n");
    let run = |name: &str| {
        let mut unit = lab.unit(name).externs("pm", "pm", DLL_EXTENSION);
        for (k, v) in env {
            unit = unit.env(k, v);
        }
        let ran = unit.run();
        assert!(ran.ok, "{}", ran.stderr);
        ran.event
    };
    (run("app"), run("idle"))
}

#[test]
fn what_a_macro_reads_is_a_read_of_the_record() {
    let env_body = "std::env::var(\"ANSWER\").map_or(0, |v| v.len())";
    for lab in watched_labs() {
        let file = lab.work().join("world/data.txt");
        let dir = file.parent().unwrap().to_owned();
        let read = format!("std::fs::read({file:?}).map_or(0, |b| b.len())");
        let list = format!("std::fs::read_dir({dir:?}).unwrap().count()");
        let probe = format!("usize::from(std::path::Path::new({file:?}).exists())");
        let published = ("miss-published".to_owned(), "miss-published".to_owned());
        let hit = ("hit".to_owned(), "hit".to_owned());
        let moved = ("miss-published".to_owned(), "hit".to_owned());

        lab.write("pm/src/lib.rs", &reading_macro(env_body));
        lab.unit("pm").proc_macro().run();
        assert_eq!(run_reader(&lab, &[("ANSWER", "a")]), published);
        assert_eq!(run_reader(&lab, &[("ANSWER", "a")]), hit);
        assert_eq!(run_reader(&lab, &[("ANSWER", "bb")]), moved, "a variable");
        assert_eq!(run_reader(&lab, &[]), moved, "an unset variable");

        let entries = format!("std::fs::read_dir({dir:?}).unwrap().map(|e| e.unwrap().metadata()");
        let sizes = format!("{entries}.unwrap().len() as usize).sum()");
        let times = format!("{entries}.unwrap().modified().map_or(0, |_| 1)).sum()");
        let mut cases = vec![(&read, "a file"), (&list, "a listing"), (&probe, "a probe")];
        // Elsewhere, such a call starts at a descriptor, and no read describes it.
        if cfg!(windows) {
            cases.push((&sizes, "a size in a listing"));
            cases.push((&times, "a time in a listing"));
        }
        for (body, what) in cases {
            lab.write("world/data.txt", "one");
            lab.write("pm/src/lib.rs", &reading_macro(body));
            lab.unit("pm").proc_macro().run();
            assert_eq!(run_reader(&lab, &[]), published, "{what}");
            assert_eq!(run_reader(&lab, &[]), hit, "{what}");
            match what {
                "a file" | "a size in a listing" => lab.write("world/data.txt", "three"),
                "a time in a listing" => lab.write("world/data.txt", "one"),
                "a listing" => lab.write("world/more.txt", ""),
                _ => lab.remove("world/data.txt"),
            }
            assert_eq!(run_reader(&lab, &[]), moved, "{what} changed");
        }
    }
}

/// The macros of salsa start `rustfmt` only when a variable asks for it.
#[test]
fn a_macro_that_can_start_a_program_is_cached_until_it_does() {
    let (program, args) = if cfg!(windows) {
        (std::env::var("ComSpec").unwrap(), r#"["/C", "echo 7"]"#)
    } else {
        ("echo".to_owned(), r#"["7"]"#)
    };
    let unless_asked = |otherwise: &str| {
        format!("if std::env::var_os(\"ASK\").is_none() {{ 1 }} else {{ {otherwise} }}")
    };
    let start = format!(
        "use std::process::{{Command, Stdio}};\n\
         let child = Command::new({program:?}).args({args}).env(\"A\", \"b\")\n\
         .stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();\n\
         child.wait_with_output().unwrap().stdout.len()"
    );
    let both = |app: &str| (app.to_owned(), "hit".to_owned());
    for lab in watched_labs() {
        lab.write("pm/src/lib.rs", &reading_macro(&unless_asked(&start)));
        lab.unit("pm").proc_macro().run();
        let (app, idle) = run_reader(&lab, &[]);
        let log = fs::read_to_string(lab.log_path()).unwrap();
        assert_eq!(
            (&*app, &*idle),
            ("miss-published", "miss-published"),
            "{log}"
        );
        assert_eq!(run_reader(&lab, &[]), both("hit"));
        assert_eq!(run_reader(&lab, &[("ASK", "1")]), both("miss-unpublished"));
        assert_eq!(run_reader(&lab, &[]), both("hit"));

        let list = unless_asked("std::env::vars().count()");
        lab.write("pm/src/lib.rs", &reading_macro(&list));
        lab.unit("pm").proc_macro().run();
        // On Linux, no call shows that a macro reads the list.
        let expected = if cfg!(target_os = "linux") {
            "miss-unpublished"
        } else {
            "miss-published"
        };
        assert_eq!(run_reader(&lab, &[]).0, expected);
        let (listed, _) = run_reader(&lab, &[("ASK", "1")]);
        assert_eq!(listed, "miss-unpublished");
    }
}

/// The bytes of a file that two equal compiles share. An object file for MSVC holds the name that it
/// had during the compile, in which rustc puts random characters. The checksum of that section
/// differs too.
fn stable_part(file: &Path) -> Vec<u8> {
    let mut bytes = fs::read(file).unwrap();
    if !cfg!(windows) || file.extension().is_none_or(|e| e != "o") {
        return bytes;
    }
    let ends: Vec<usize> = bytes
        .windows(7)
        .enumerate()
        .filter(|(_, text)| text == b".rcgu.o")
        .map(|(at, _)| at)
        .collect();
    for end in ends {
        bytes[end - 7..end].fill(b'x');
    }
    let number = |at: usize| u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap()) as usize;
    let (table, count) = (number(8), number(12));
    let mut entries = bytes[table..table + count * 18]
        .as_chunks_mut::<18>()
        .0
        .iter_mut();
    while let Some(symbol) = entries.next() {
        let (is_static, more) = (symbol[16] == 3, symbol[17]);
        for _ in 0..more {
            let definition = entries.next().unwrap();
            if is_static {
                definition[8..12].fill(0);
            }
        }
    }
    bytes
}

/// The proxy of rustup and a wrapper script start rustc in their place. On Windows, Cargo starts the
/// rustc of the toolchain itself, and chugun does not follow the child of a proxy.
#[cfg(unix)]
#[test]
fn a_macro_is_watched_when_another_program_starts_rustc() {
    for lab in watched_labs() {
        let real = lab.unit("proxy").command(false).get_program().to_owned();
        fs::create_dir_all(lab.work().join("bin")).unwrap();
        let source = format!(
            "fn main() {{\n\
             let args = std::env::args_os().skip(1);\n\
             let status = std::process::Command::new({real:?}).args(args).status().unwrap();\n\
             std::process::exit(status.code().unwrap_or(1));\n}}\n"
        );
        let proxy = program::compile(Path::new(&real), &lab.work().join("bin/rustc"), &source);
        lab.write(
            "pm/src/lib.rs",
            &reading_macro("std::env::var(\"ANSWER\").map_or(0, |v| v.len())"),
        );
        lab.write("app/src/lib.rs", "pub fn f() -> usize { pm::read!() }\n");
        lab.unit("pm").proc_macro().run();
        let app = |answer: &str| {
            let unit = lab.unit("app").externs("pm", "pm", DLL_EXTENSION);
            unit.rustc(&proxy).env("ANSWER", answer).run().event
        };
        assert_eq!(app("a"), "miss-published");
        assert_eq!(app("a"), "hit");
        assert_eq!(app("bb"), "miss-published");
    }
}

#[test]
fn a_macro_that_looks_at_the_clock_or_writes_is_cached_only_where_it_stays_idle() {
    for lab in watched_labs() {
        let out = lab.work().join("written");
        for body in [
            "std::time::SystemTime::now().elapsed().map_or(1, |_| 1)".to_owned(),
            format!("std::fs::write({out:?}, \"x\").map_or(0, |()| 1)"),
        ] {
            lab.write("pm/src/lib.rs", &reading_macro(&body));
            lab.unit("pm").proc_macro().run();
            let (reader, idle) = run_reader(&lab, &[]);
            assert_eq!(
                (reader.as_str(), idle.as_str()),
                ("miss-unpublished", "miss-published")
            );
            let (reader, idle) = run_reader(&lab, &[]);
            assert_eq!(
                (reader.as_str(), idle.as_str()),
                ("miss-unpublished", "hit")
            );
        }
    }
}

#[test]
fn a_macro_that_asks_for_the_working_directory_is_cached_where_the_key_holds_it() {
    let body = "std::env::current_dir().unwrap().to_str().unwrap().len()";
    for lab in watched_labs() {
        lab.write("pm/src/lib.rs", &reading_macro(body));
        lab.unit("pm").proc_macro().run();
        let (reader, _) = run_reader(&lab, &[]);
        assert_eq!(reader, "miss-unpublished", "the key has no directory");

        let build = |version: &str, tree: &str| {
            let package = lab.registry_package("app", version);
            fs::create_dir_all(package.join("src")).unwrap();
            let source = package.join("src/lib.rs");
            fs::write(&source, "pub fn f() -> usize { pm::read!() }\n").unwrap();
            let ran = lab
                .unit("app")
                .externs("pm", "pm", DLL_EXTENSION)
                .source(&source)
                .cwd(&package)
                .out(&lab.work().join(tree).join("target/debug/deps"))
                .run();
            assert!(ran.ok, "{}", ran.stderr);
            ran.event
        };
        assert_eq!(build("1.0.0", "one"), "miss-published");
        assert_eq!(build("1.0.0", "two"), "hit");
        assert_eq!(
            build("1.0.0-beta", "two"),
            "miss-published",
            "another directory"
        );
    }
}

/// `sol!` of alloy works like this macro: it finds a file from `CARGO_MANIFEST_DIR` and names it
/// to rustc by its full path. Two worktrees share the unit only when their own files are equal.
#[test]
fn a_file_below_the_manifest_directory_is_read_in_each_worktree() {
    for lab in watched_labs() {
        let pm = lab.registry_package("pm", "1.0.0");
        fs::create_dir_all(pm.join("src")).unwrap();
        fs::write(
            pm.join("src/lib.rs"),
            "extern crate proc_macro;\nuse proc_macro::TokenStream;\n#[proc_macro]\n\
             pub fn size(_: TokenStream) -> TokenStream {\n\
             let dir = std::path::PathBuf::from(std::env::var_os(\"CARGO_MANIFEST_DIR\").unwrap());\n\
             let file = dir.join(\"abi.json\").canonicalize().unwrap();\n\
             let size = std::fs::read(&file).unwrap().len();\n\
             format!(\"{{ const _: &[u8] = include_bytes!({file:?}); {size} }}\").parse().unwrap() }\n",
        )
        .unwrap();
        lab.unit("pm")
            .proc_macro()
            .source(&pm.join("src/lib.rs"))
            .run();
        let list = lab.home().join("allow.toml");
        fs::write(
            &list,
            "[[macro]]\nname = \"pm\"\nversion = \"1.0.0\"\nclass = \"located\"\n",
        )
        .unwrap();
        let build = |tree: &str| {
            let root = lab.work().join(tree);
            let out = root.join("target/debug/deps");
            let ran = lab
                .unit("app")
                .externs("pm", "pm", DLL_EXTENSION)
                .source(Path::new("src/lib.rs"))
                .cwd(&root)
                .out(&out)
                .env("CARGO_MANIFEST_DIR", root.to_str().unwrap())
                .env("CHUGUN_ALLOWLIST", list.to_str().unwrap())
                .run();
            assert!(ran.ok, "{}", ran.stderr);
            (
                ran.event,
                fs::read_to_string(out.join("app-app.d")).unwrap(),
            )
        };
        for tree in ["one", "two", "three"] {
            lab.write(
                &format!("{tree}/src/lib.rs"),
                "pub fn f() -> usize { pm::size!() }\n",
            );
            lab.write(
                &format!("{tree}/abi.json"),
                if tree == "three" { "{ }" } else { "{}" },
            );
        }
        assert_eq!(build("one").0, "miss-published");
        let (event, dep_info) = build("two");
        assert_eq!(event, "hit", "an equal file");
        let own = lab.path("two/abi.json");
        assert!(dep_info.contains(own.to_str().unwrap()), "{dep_info}");
        let other = ["", "one", ""].join(std::path::MAIN_SEPARATOR_STR);
        assert!(!dep_info.contains(&other), "{dep_info}");
        assert_eq!(build("three").0, "miss-published", "another file");
        lab.write("two/abi.json", "{  }");
        assert_ne!(build("two").0, "hit", "an edited file");

        let text = format!(
            "// {}\npub fn f() -> usize {{ pm::size!() }}\n",
            lab.work().join("one").display()
        );
        for tree in ["one", "two"] {
            lab.write(&format!("{tree}/src/lib.rs"), &text);
        }
        assert_eq!(build("one").0, "miss-published");
        assert_ne!(
            build("two").0,
            "hit",
            "the unit keeps the paths of `one`, and `two` has another file"
        );
        for tree in ["one", "two"] {
            lab.write(
                &format!("{tree}/src/lib.rs"),
                "pub fn f() -> usize { pm::size!() }\n",
            );
        }

        lab.write("one/abi.json", "{}");
        fs::write(&list, "").unwrap();
        assert_eq!(build("one").0, "miss-published");
        lab.write("two/abi.json", "{}");
        assert_ne!(
            build("two").0,
            "hit",
            "without a review the unit stays in its worktree"
        );
    }
}

/// `#[wasm_bindgen]` works like this macro: it reads `CARGO_MANIFEST_DIR` in each call, and its
/// output holds the path of `package.json` when there is one.
#[test]
fn a_path_that_a_located_macro_puts_out_stays_in_its_worktree() {
    for lab in watched_labs() {
        let pm = lab.registry_package("pm", "1.0.0");
        fs::create_dir_all(pm.join("src")).unwrap();
        fs::write(
            pm.join("src/lib.rs"),
            "extern crate proc_macro;\nuse proc_macro::TokenStream;\n#[proc_macro]\n\
             pub fn package(_: TokenStream) -> TokenStream {\n\
             let dir = std::path::PathBuf::from(std::env::var_os(\"CARGO_MANIFEST_DIR\").unwrap());\n\
             let file = dir.join(\"package.json\");\n\
             let path = if file.exists() { file.to_str().unwrap() } else { \"\" };\n\
             format!(\"{path:?}\").parse().unwrap() }\n",
        )
        .unwrap();
        lab.unit("pm")
            .proc_macro()
            .source(&pm.join("src/lib.rs"))
            .run();
        let list = lab.home().join("allow.toml");
        fs::write(
            &list,
            "[[macro]]\nname = \"pm\"\nversion = \"1.0.0\"\nclass = \"located\"\n",
        )
        .unwrap();
        let build = |tree: &str| {
            let root = lab.work().join(tree);
            let out = root.join("target/debug/deps");
            let ran = lab
                .unit("app")
                .externs("pm", "pm", DLL_EXTENSION)
                .source(Path::new("src/lib.rs"))
                .cwd(&root)
                .out(&out)
                .env("CARGO_MANIFEST_DIR", root.to_str().unwrap())
                .env("CHUGUN_ALLOWLIST", list.to_str().unwrap())
                .run();
            assert!(ran.ok, "{}", ran.stderr);
            let library = fs::read(out.join("libapp-app.rlib")).unwrap();
            let file = root.join("package.json");
            let path = file.to_str().unwrap().as_bytes();
            (ran.event, library.windows(path.len()).any(|w| w == path))
        };
        for tree in ["one", "two"] {
            lab.write(
                &format!("{tree}/src/lib.rs"),
                "pub static PACKAGE: &str = pm::package!();\n",
            );
        }
        assert_eq!(build("one"), ("miss-published".to_owned(), false));
        assert_eq!(build("two"), ("hit".to_owned(), false), "no package.json");
        for tree in ["one", "two"] {
            lab.write(&format!("{tree}/package.json"), "{}");
            let (event, holds_own_path) = build(tree);
            assert_ne!(event, "hit", "{tree} has a package.json");
            assert!(holds_own_path, "{tree}");
        }
    }
}

/// `embed_migrations!` of refinery works like this macro: it walks a directory below
/// `CARGO_MANIFEST_DIR` and names each file to rustc by its full path.
#[test]
fn a_directory_below_the_manifest_directory_is_listed_in_each_worktree() {
    for lab in watched_labs() {
        let pm = lab.registry_package("pm", "1.0.0");
        fs::create_dir_all(pm.join("src")).unwrap();
        fs::write(
            pm.join("src/lib.rs"),
            "extern crate proc_macro;\nuse proc_macro::TokenStream;\n#[proc_macro]\n\
             pub fn embed(_: TokenStream) -> TokenStream {\n\
             let dir = std::path::PathBuf::from(std::env::var_os(\"CARGO_MANIFEST_DIR\").unwrap());\n\
             let dir = dir.join(\"migrations\").canonicalize().unwrap();\n\
             let mut files: Vec<_> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().path()).collect();\n\
             files.sort();\n\
             let texts: String = files.iter().filter(|f| !f.is_dir())\n\
             .map(|f| format!(\"({:?}, include_str!({f:?})),\", f.file_name().unwrap())).collect();\n\
             format!(\"&[{texts}]\").parse().unwrap() }\n",
        )
        .unwrap();
        lab.unit("pm")
            .proc_macro()
            .source(&pm.join("src/lib.rs"))
            .run();
        let list = lab.home().join("allow.toml");
        fs::write(
            &list,
            "[[macro]]\nname = \"pm\"\nversion = \"1.0.0\"\nclass = \"located\"\n",
        )
        .unwrap();
        let build = |tree: &str| {
            let root = lab.work().join(tree);
            let out = root.join("target/debug/deps");
            let ran = lab
                .unit("app")
                .externs("pm", "pm", DLL_EXTENSION)
                .source(Path::new("src/lib.rs"))
                .cwd(&root)
                .out(&out)
                .env("CARGO_MANIFEST_DIR", root.to_str().unwrap())
                .env("CHUGUN_ALLOWLIST", list.to_str().unwrap())
                .run();
            assert!(ran.ok, "{}", ran.stderr);
            let outputs = ["libapp-app.rlib", "libapp-app.rmeta"].map(|f| fs::read(out.join(f)));
            (ran.event, outputs.map(Result::ok))
        };
        for tree in ["one", "two", "linked"] {
            lab.write(
                &format!("{tree}/src/lib.rs"),
                "pub static ALL: &[(&str, &str)] = pm::embed!();\n",
            );
        }
        for tree in ["one", "two"] {
            lab.write(&format!("{tree}/migrations/V1__a.sql"), "create a;");
            lab.write(&format!("{tree}/migrations/V2__b.sql"), "create b;");
        }
        let link = lab.work().join("linked/migrations");
        #[cfg(unix)]
        std::os::unix::fs::symlink(lab.work().join("one/migrations"), link).unwrap();
        #[cfg(windows)]
        std::os::windows::fs::symlink_dir(lab.work().join("one/migrations"), link).unwrap();

        let (event, first) = build("one");
        assert_eq!(event, "miss-published");
        assert_eq!(build("two"), ("hit".to_owned(), first), "equal files");
        assert_ne!(build("linked").0, "hit", "the files of another worktree");
        lab.write("two/migrations/V3__c.sql", "create c;");
        assert_ne!(build("two").0, "hit", "a new file");
        lab.remove("two/migrations/V3__c.sql");
        assert_eq!(build("two").0, "hit", "the new file is gone");
        lab.write("two/migrations/V2__b.sql", "create bb;");
        assert_ne!(build("two").0, "hit", "an edited file");
    }
}

#[test]
fn a_file_that_rustc_cannot_load_stays_out_of_the_key_on_stable() {
    let lab = stable_lab();
    for (name, text) in [
        ("base", "pub fn one() -> u32 { 1 }\n"),
        ("mid", "pub fn two() -> u32 { base::one() + 1 }\n"),
        ("app", "pub fn f() -> u32 { mid::two() }\n"),
        ("other", "pub fn g() {}\n"),
    ] {
        lab.write(&format!("{name}/src/lib.rs"), text);
    }
    let deps = lab.work().join("target/debug/deps");
    let unit = |name: &str, externs: &[&str]| {
        let mut unit = lab.unit(name).out(&deps);
        for dep in externs {
            let file = deps.join(format!("lib{dep}-{dep}.rmeta"));
            unit = unit.args(&["--extern", &format!("{dep}={}", file.display())]);
        }
        unit.args(&["-L", &format!("dependency={}", deps.display())])
    };
    unit("base", &[]).run();
    unit("mid", &["base"]).run();
    assert_eq!(unit("app", &["mid"]).run().event, "miss-published");
    unit("other", &[]).run();
    assert_eq!(
        unit("app", &["mid"]).run().event,
        "hit",
        "an unrelated file"
    );

    let lineage = fs::read_dir(lab.store().join("lineage")).unwrap();
    let mut entries = lineage.map(|entry| entry.unwrap().path());
    let stems = entries.find(|p| p.extension().is_some_and(|e| e == "stems"));
    let stems = fs::File::options()
        .write(true)
        .open(stems.unwrap())
        .unwrap();
    stems.set_len(stems.metadata().unwrap().len() - 9).unwrap();
    assert_eq!(
        unit("app", &["mid"]).run().event,
        "hit",
        "a crash cut the last line of the kept names"
    );

    lab.write("base/src/lib.rs", "pub fn one() -> u32 { 2 }\n");
    unit("base", &[]).run();
    let after = unit("app", &["mid"]).run();
    assert_ne!(after.event, "hit", "a file of the closure changed");
}

#[test]
fn proc_macro_closure_needs_an_allowlist_entry_on_nightly() {
    let Some(nightly) = rustc(NIGHTLY) else {
        return;
    };
    let lab = Lab::new(nightly).unwatched();
    chain(&lab, &impure_macro_source(42));
    let denied = app_unit(&lab).run();
    assert_eq!(denied.event, "miss-unpublished");
    assert!(
        denied
            .detail
            .contains("reason=policy:proc-macro-not-allowlisted")
            && denied.detail.contains("not on the allowlist"),
        "{}",
        denied.detail
    );
    let counters = fs::read_to_string(lab.store().join("stats/fallbacks")).unwrap();
    assert!(
        counters
            .lines()
            .all(|l| l == "policy:proc-macro-not-allowlisted")
    );

    lab.write("chugun.toml", "[[workspace-macro]]\nname = \"pm\"\n");
    assert_eq!(app_unit(&lab).run().event, "miss-published");
    assert_eq!(app_unit(&lab).run().event, "hit");

    lab.write("pm/src/lib.rs", &impure_macro_source(43));
    lab.unit("pm").proc_macro().run();
    assert_ne!(app_unit(&lab).run().event, "hit", "macro change must miss");
}

#[test]
fn a_macro_that_names_no_world_api_needs_no_entry() {
    let Some(nightly) = rustc(NIGHTLY) else {
        return;
    };
    let lab = Lab::new(nightly).unwatched();
    macro_chain(&lab);
    let first = app_unit(&lab).run();
    assert_eq!(first.event, "miss-published", "{}", first.detail);
    assert_eq!(app_unit(&lab).run().event, "hit");

    chain(&lab, &impure_macro_source(43));
    let denied = app_unit(&lab).run();
    assert_eq!(denied.event, "miss-unpublished");
    assert!(denied.detail.contains("names `env`"), "{}", denied.detail);
}

#[test]
fn a_char_literal_does_not_hide_the_read_of_a_macro() {
    let Some(nightly) = rustc(NIGHTLY) else {
        return;
    };
    let lab = Lab::new(nightly).unwatched();
    lab.write("world.txt", "1");
    lab.write(
        "pm/src/lib.rs",
        &format!(
            r#"extern crate proc_macro;
use proc_macro::TokenStream;
#[proc_macro]
pub fn forty_two(_: TokenStream) -> TokenStream {{
    match 'x' {{ '\''|'"' => TokenStream::new(), _ => std::fs::read_to_string({:?}).unwrap().parse().unwrap() }}
}}
"#,
            lab.work().join("world.txt")
        ),
    );
    lab.write("app/src/lib.rs", "pub fn f() -> u32 { pm::forty_two!() }\n");
    lab.unit("pm").proc_macro().run();
    let unit = lab.unit("app").externs("pm", "pm", DLL_EXTENSION);
    let first = unit.run();
    assert_eq!(first.event, "miss-unpublished", "{}", first.detail);
    assert!(first.detail.contains("names `fs`"), "{}", first.detail);
    lab.write("world.txt", "2");
    assert_eq!(unit.run().event, "miss-unpublished");
}

#[test]
fn the_source_check_finds_the_crate_root_after_the_inputs_of_a_driver() {
    let Some(nightly) = rustc(NIGHTLY) else {
        return;
    };
    let lab = Lab::new(nightly).unwatched();
    lab.write("clippy.toml", "");
    lab.write("pm/src/lib.rs", &macro_source(42));
    lab.write("re/src/lib.rs", "pub use pm::forty_two;\n");
    lab.write("app/src/lib.rs", "pub fn f() -> u32 { re::forty_two!() }\n");
    lab.unit("pm").proc_macro().run();
    let dep_info = lab.out("pm").join("pm-pm.d");
    let text = fs::read_to_string(&dep_info).unwrap();
    let config = lab.work().join("clippy.toml");
    let driven = text
        .replacen(": ", &format!(": {} ", config.display()), 2)
        .replacen(
            "\npm/src/lib.rs:",
            &format!("\n{}:\n\npm/src/lib.rs:", config.display()),
            1,
        );
    fs::write(&dep_info, driven).unwrap();
    let re = lab.unit("re").externs("pm", "pm", DLL_EXTENSION).run();
    assert_eq!(re.event, "miss-published", "{}", re.detail);
    let first = app_unit(&lab).run();
    assert_eq!(first.event, "miss-published", "{}", first.detail);
}

#[test]
fn a_loader_path_that_no_macro_dependency_reaches_stays_out_of_the_key() {
    let Some(nightly) = rustc(NIGHTLY) else {
        return;
    };
    let lab = Lab::new(nightly);
    macro_chain(&lab);
    let first = app_unit(&lab).run();
    assert_eq!(first.event, "miss-published", "{}", first.detail);
    let elsewhere = lab.home().join("worktree-b/target/debug");
    let search_path = if cfg!(target_os = "macos") {
        "DYLD_FALLBACK_LIBRARY_PATH"
    } else {
        "LD_LIBRARY_PATH"
    };
    let moved = app_unit(&lab)
        .env(search_path, elsewhere.to_str().unwrap())
        .run();
    assert_eq!(moved.event, "hit", "{}", moved.detail);
}

#[test]
fn empty_lists_of_the_loader_do_not_stop_the_cache() {
    let lab = stable_lab();
    module_fixture(&lab);
    let first = lab.unit("lib").run();
    assert_eq!(first.event, "miss-published", "{}", first.detail);
    let empty = lab
        .unit("lib")
        .env("LD_PRELOAD", "")
        .env("DYLD_INSERT_LIBRARIES", "")
        .env("DYLD_LIBRARY_PATH", "")
        .run();
    assert_eq!(empty.event, "hit", "{}", empty.detail);
    if cfg!(target_os = "macos") {
        let printing = lab.unit("lib").env("DYLD_PRINT_LIBRARIES", "").run();
        assert_eq!(printing.event, "passthrough", "{}", printing.detail);
    }
}

fn registry_chain(lab: &Lab) {
    let pm = lab.registry_package("pm", "1.0.0");
    fs::create_dir_all(pm.join("src")).unwrap();
    fs::write(pm.join("src/lib.rs"), impure_macro_source(42)).unwrap();
    lab.write("re/src/lib.rs", "pub use pm::forty_two;\n");
    lab.write("app/src/lib.rs", "pub fn f() -> u32 { re::forty_two!() }\n");
    lab.unit("pm")
        .proc_macro()
        .source(&pm.join("src/lib.rs"))
        .run();
    lab.unit("re").externs("pm", "pm", DLL_EXTENSION).run();
}

fn write_registry_allowlist(lab: &Lab, class: &str) -> String {
    let path = lab.home().join("allow.toml");
    let reader = if class == "manifest" {
        "reader = \"document-features@0.2.12/1\"\n"
    } else {
        ""
    };
    fs::write(
        &path,
        format!("[[macro]]\nname = \"pm\"\nversion = \"1.0.0\"\nclass = \"{class}\"\n{reader}"),
    )
    .unwrap();
    path.to_str().unwrap().to_owned()
}

#[test]
fn registry_macros_come_only_from_the_global_allowlist() {
    let Some(nightly) = rustc(NIGHTLY) else {
        return;
    };
    let lab = Lab::new(nightly).unwatched();
    registry_chain(&lab);
    lab.write("chugun.toml", "[[workspace-macro]]\nname = \"pm\"\n");
    let denied = app_unit(&lab).run();
    assert_eq!(denied.event, "miss-unpublished");
    assert!(
        denied.detail.contains("not on the allowlist"),
        "{}",
        denied.detail
    );

    let listed = write_registry_allowlist(&lab, "safe");
    let app = || app_unit(&lab).env("CHUGUN_ALLOWLIST", &listed);
    let first = app().run();
    assert_eq!(first.event, "miss-published", "{}", first.detail);
    assert_eq!(app().run().event, "hit");
}

#[test]
fn manifest_reading_macro_keys_on_the_manifest() {
    let Some(nightly) = rustc(NIGHTLY) else {
        return;
    };
    let lab = Lab::new(nightly).unwatched();
    registry_chain(&lab);
    let listed = write_registry_allowlist(&lab, "manifest");
    let manifest_dir = lab.work().join("app");
    lab.write("app/Cargo.toml", "[package]\nname = \"app\"\n");
    let app = || {
        app_unit(&lab)
            .env("CHUGUN_ALLOWLIST", &listed)
            .env("CARGO_MANIFEST_DIR", manifest_dir.to_str().unwrap())
    };
    assert_eq!(app().run().event, "miss-published");
    assert_eq!(app().run().event, "hit");

    lab.write(
        "app/Cargo.toml",
        "[package]\nname = \"app\"\n[features]\nx = []\n",
    );
    assert_eq!(app().run().event, "miss-published");
    lab.write("app/Cargo.toml", "[package]\nname = \"app\"\n");
    assert_eq!(app().run().event, "hit");
}

/// The macros of sqlx work like this macro: they start `cargo metadata`, look for `.env` in each
/// directory above, and read a file of the workspace or ask a database.
#[test]
fn a_reviewed_client_of_a_database_is_cached_while_it_reads_files() {
    let echo = if cfg!(windows) {
        format!(
            "Command::new({:?}).args([\"/C\", \"echo.\"])",
            std::env::var("ComSpec").unwrap()
        )
    } else {
        "Command::new(\"echo\")".to_owned()
    };
    let source = "extern crate proc_macro;\nuse proc_macro::TokenStream;\n#[proc_macro]\n\
         pub fn query(_: TokenStream) -> TokenStream {\n\
         let echo = std::process::ECHO.output().unwrap();\n\
         assert_eq!(echo.stdout.trim_ascii(), b\"\");\n\
         let dir = std::env::current_dir().unwrap();\n\
         let found = dir.ancestors().map(|d| d.join(\".env\")).find(|f| f.exists());\n\
         let text = found.map_or(String::new(), |f| std::fs::read_to_string(f).unwrap());\n\
         if text == \"online\" { let _ = std::net::TcpStream::connect(\"127.0.0.1:1\"); }\n\
         text.len().to_string().parse().unwrap() }\n\
         #[proc_macro]\npub fn idle(_: TokenStream) -> TokenStream { \"1\".parse().unwrap() }\n"
        .replace("ECHO", &echo);
    for lab in watched_labs() {
        let pm = lab.registry_package("pm", "1.0.0");
        fs::create_dir_all(pm.join("src")).unwrap();
        fs::write(pm.join("src/lib.rs"), &source).unwrap();
        let macros = lab.unit("pm").proc_macro();
        macros.source(&pm.join("src/lib.rs")).run();
        let list = lab.home().join("allow.toml");
        let entry = "[[macro]]\nname = \"pm\"\nversion = \"1.0.0\"\nclass = \"watched\"\neffects = \
             [\"dlsym\", \"environ\", \"fork\", \"getcwd\", \"posix_spawnp\", \"waitid\", \"waitpid\"]\n";
        fs::write(&list, entry).unwrap();
        let build = |tree: &str, call: &str| {
            lab.write(
                &format!("{tree}/src/lib.rs"),
                &format!("pub fn f() -> usize {{ pm::{call}!() }}\n"),
            );
            let root = lab.work().join(tree);
            let ran = lab
                .unit("app")
                .externs("pm", "pm", DLL_EXTENSION)
                .source(Path::new("src/lib.rs"))
                .cwd(&root)
                .out(&root.join("target/debug/deps"))
                .env("CHUGUN_ALLOWLIST", list.to_str().unwrap())
                .run();
            assert!(ran.ok, "{}", ran.stderr);
            ran.event
        };
        assert_eq!(build("a/one", "query"), "miss-published");
        assert_eq!(build("b/two", "query"), "hit", "no `.env` anywhere");
        lab.write("b/.env", "SQLX_OFFLINE=true");
        assert_eq!(
            build("b/two", "query"),
            "miss-unpublished",
            "a file that only this worktree finds"
        );
        for tree in ["a/one", "b/two"] {
            lab.write(&format!("{tree}/.env"), "offline");
        }
        assert_eq!(build("a/one", "query"), "miss-published", "a new file");
        assert_eq!(build("b/two", "query"), "hit", "an equal file");
        lab.write("b/two/.env", "online");
        assert_eq!(build("b/two", "query"), "miss-unpublished", "a connection");
        assert_eq!(build("a/one", "idle"), "miss-published");
        assert_eq!(build("b/two", "idle"), "hit", "no call of the macro");

        fs::write(&list, "").unwrap();
        assert_eq!(
            build("a/one", "query"),
            "miss-unpublished",
            "without a review"
        );
    }
}

/// `proc-macro-crate`, which the macros of borsh use, works like this macro: it asks Cargo for the
/// manifest of the workspace, and reads this manifest and the one of the package.
const ASKS_CARGO: &str = r#"
extern crate proc_macro;
use proc_macro::TokenStream;
use std::path::{Path, PathBuf};
#[proc_macro]
pub fn size(_: TokenStream) -> TokenStream {
    let own = Path::new(&std::env::var("CARGO_MANIFEST_DIR").unwrap()).join("Cargo.toml");
    let answer = std::process::Command::new(std::env::var("CARGO").unwrap())
        .args(["locate-project", "--workspace", "--message-format=plain"])
        .arg(format!("--manifest-path={}", own.display()))
        .output()
        .unwrap();
    let root = String::from_utf8(answer.stdout).unwrap();
    let root = if root.is_empty() { own.clone() } else { PathBuf::from(root.trim()) };
    let size = |path: &Path| std::fs::read(path).unwrap().len();
    (size(&own) * 1000 + size(&root)).to_string().parse().unwrap()
}
"#;

/// Compiles the macro above and gives the list with its review.
fn asks_cargo(lab: &Lab) -> PathBuf {
    let pm = lab.registry_package("pm", "1.0.0");
    fs::create_dir_all(pm.join("src")).unwrap();
    fs::write(pm.join("src/lib.rs"), ASKS_CARGO).unwrap();
    let macros = lab.unit("pm").proc_macro();
    macros.source(&pm.join("src/lib.rs")).run();
    let list = lab.home().join("allow.toml");
    let entry = "[[macro]]\nname = \"pm\"\nversion = \"1.0.0\"\nclass = \"watched\"\n\
         finds_workspace = [\"other-1.0.0\", \"pm-1.0.0\"]\neffects = \
         [\"dlsym\", \"environ\", \"fork\", \"posix_spawnp\", \"waitid\", \"waitpid\"]\n";
    fs::write(&list, entry).unwrap();
    list
}

#[test]
fn the_workspace_that_cargo_finds_for_a_macro_is_a_read_of_the_record() {
    const ROOT: &str = "[workspace]\nmembers = [\"crates/app\"]\n";
    const PACKAGE: &str = "[package]\nname = \"app\"\n";
    for lab in watched_labs() {
        let list = asks_cargo(&lab);
        let build = |tree: &str| {
            let root = lab.path(tree);
            let ran = lab
                .unit("app")
                .externs("pm", "pm", DLL_EXTENSION)
                .source(Path::new("crates/app/src/lib.rs"))
                .cwd(&root)
                .out(&root.join("target/debug/deps"))
                .env("CARGO", env!("CARGO"))
                .env(
                    "CARGO_MANIFEST_DIR",
                    lab.path(&format!("{tree}/crates/app")).to_str().unwrap(),
                )
                .env("CHUGUN_ALLOWLIST", list.to_str().unwrap())
                .run();
            assert!(ran.ok, "{}", ran.stderr);
            ran.event
        };
        for tree in ["a/one", "b/two"] {
            lab.write(&format!("{tree}/Cargo.toml"), ROOT);
            lab.write(&format!("{tree}/crates/app/Cargo.toml"), PACKAGE);
            lab.write(
                &format!("{tree}/crates/app/src/lib.rs"),
                "pub fn f() -> usize { pm::size!() }\n",
            );
        }
        assert_eq!(build("a/one"), "miss-published");
        assert_eq!(build("b/two"), "hit", "equal manifests");

        lab.write("b/two/Cargo.toml", &format!("{ROOT}# other\n"));
        assert_eq!(build("b/two"), "miss-published", "another workspace");
        lab.write("b/two/Cargo.toml", ROOT);
        assert_eq!(build("b/two"), "hit");

        lab.write(
            "b/two/crates/Cargo.toml",
            "[workspace]\nmembers = [\"app\"]\n",
        );
        assert_eq!(build("b/two"), "miss-unpublished", "a nearer workspace");
        lab.write(
            "b/two/crates/Cargo.toml",
            "[package]\nname = \"between\"\n[lib]\npath = \"app/src/lib.rs\"\n",
        );
        assert_eq!(build("b/two"), "miss-published", "a manifest in between");
        assert_eq!(build("b/two"), "hit");
        assert_eq!(build("a/one"), "hit", "the first record still holds");

        let unlinked = fs::read_to_string(&list)
            .unwrap()
            .replace("pm-1.0.0", "no-1.0.0");
        fs::write(&list, unlinked).unwrap();
        assert_ne!(build("a/one"), "hit", "a library without a review");
    }
}

#[test]
fn a_package_of_the_registry_is_cached_while_no_manifest_is_above_it() {
    for lab in watched_labs() {
        let list = asks_cargo(&lab);
        let package = lab.registry_package("dep", "1.0.0");
        fs::create_dir_all(package.join("src")).unwrap();
        fs::write(
            package.join("src/lib.rs"),
            "pub fn f() -> usize { pm::size!() }\n",
        )
        .unwrap();
        let manifest = |more: &str| {
            let text = format!("[package]\nname = \"dep\"\nversion = \"1.0.0\"\n{more}");
            fs::write(package.join("Cargo.toml"), text).unwrap();
        };
        let build = |out: &str| {
            let ran = lab
                .unit("dep")
                .externs("pm", "pm", DLL_EXTENSION)
                .source(Path::new("src/lib.rs"))
                .cwd(&package)
                .out(&lab.work().join(out))
                .env("CARGO", env!("CARGO"))
                .env("CARGO_MANIFEST_DIR", package.to_str().unwrap())
                .env("CHUGUN_ALLOWLIST", list.to_str().unwrap())
                .run();
            assert!(ran.ok, "{}", ran.stderr);
            ran.event
        };
        manifest("");
        assert_eq!(build("tree-a/out"), "miss-published");
        assert_eq!(build("tree-b/out"), "hit");

        let above = package.parent().unwrap().join("Cargo.toml");
        fs::write(&above, "[workspace]\nmembers = [\"dep-1.0.0\"]\n").unwrap();
        assert_eq!(build("tree-b/out"), "miss-unpublished", "a workspace above");
        manifest("[workspace]\n");
        assert_eq!(build("tree-b/out"), "miss-published", "its own workspace");
        assert_eq!(build("tree-a/out"), "hit");
        fs::remove_file(&above).unwrap();
        manifest("");
        assert_eq!(build("tree-a/out"), "hit", "as at the start");
        manifest("workspace = \"../other\"\n");
        assert_eq!(build("tree-a/out"), "miss-unpublished", "a named workspace");
    }
}

/// The derive macros of bevy work like this macro: they look up a name in the manifest. The path
/// of the manifest does not reach the output, so two worktrees share the unit.
#[test]
fn a_reviewed_reader_of_the_manifest_does_not_tie_the_unit_to_its_worktree() {
    for lab in watched_labs() {
        let pm = lab.registry_package("pm", "1.0.0");
        fs::create_dir_all(pm.join("src")).unwrap();
        fs::write(
            pm.join("src/lib.rs"),
            "extern crate proc_macro;\nuse proc_macro::TokenStream;\n#[proc_macro]\n\
             pub fn size(_: TokenStream) -> TokenStream {\n\
             let dir = std::path::PathBuf::from(std::env::var_os(\"CARGO_MANIFEST_DIR\").unwrap());\n\
             if let Ok(extra) = std::env::var(\"EXTRA\") { std::fs::read(extra).unwrap(); }\n\
             let size = std::fs::read(dir.join(\"Cargo.toml\")).unwrap().len();\n\
             size.to_string().parse().unwrap() }\n",
        )
        .unwrap();
        lab.unit("pm")
            .proc_macro()
            .source(&pm.join("src/lib.rs"))
            .run();
        let listed = write_registry_allowlist(&lab, "manifest");
        let build = |tree: &str, env: &[(&str, &str)]| {
            let root = lab.work().join(tree);
            let mut unit = lab
                .unit("app")
                .externs("pm", "pm", DLL_EXTENSION)
                .source(Path::new("src/lib.rs"))
                .cwd(&root)
                .out(&root.join("target/debug/deps"))
                .env("CARGO_MANIFEST_DIR", root.to_str().unwrap())
                .env("CHUGUN_ALLOWLIST", &listed);
            for (k, v) in env {
                unit = unit.env(k, v);
            }
            let ran = unit.run();
            assert!(ran.ok, "{}", ran.stderr);
            ran.event
        };
        for tree in ["one", "two", "three"] {
            lab.write(
                &format!("{tree}/src/lib.rs"),
                "pub fn f() -> usize { pm::size!() }\n",
            );
            lab.write(&format!("{tree}/Cargo.toml"), "[package]\nname = \"app\"\n");
        }
        lab.write("three/Cargo.toml", "[package]\nname = \"another\"\n");
        assert_eq!(build("one", &[]), "miss-published");
        assert_eq!(build("two", &[]), "hit", "an equal manifest");
        assert_eq!(build("three", &[]), "miss-published", "another manifest");

        let extra = lab.work().join("one/extra.txt");
        lab.write("one/extra.txt", "a");
        let env = [("EXTRA", extra.to_str().unwrap())];
        assert_eq!(build("one", &env), "miss-published");
        assert_eq!(build("one", &env), "hit");
        lab.write("one/extra.txt", "b");
        assert_eq!(
            build("one", &env),
            "miss-published",
            "a read outside the review"
        );

        fs::write(&listed, "").unwrap();
        assert_eq!(build("one", &[]), "miss-published");
        assert_ne!(build("two", &[]), "hit", "without a review");
    }
}

#[test]
fn registry_unit_shares_across_target_directories() {
    let lab = stable_lab();
    let pkg = lab.registry_package("dep", "1.0.0");
    fs::create_dir_all(pkg.join("src")).unwrap();
    fs::write(pkg.join("src/lib.rs"), "pub fn f() -> u32 { 1 }\n").unwrap();
    let unit = |out: &str| {
        lab.unit("dep")
            .cwd(&pkg)
            .source(Path::new("src/lib.rs"))
            .out(&lab.work().join(out))
    };
    assert_eq!(unit("tree-a/out").run().event, "miss-published");
    assert_eq!(unit("tree-b/out").run().event, "hit");
    assert!(lab.work().join("tree-b/out/libdep-dep.rlib").is_file());
}

#[test]
fn nightly_keys_on_loaded_files_not_on_the_search_directory() {
    let Some(nightly) = rustc(NIGHTLY) else {
        return;
    };
    let lab = Lab::new(nightly);
    lab.write("base/src/lib.rs", "pub fn b() -> u32 { 1 }\n");
    lab.write("mid/src/lib.rs", "pub fn m() -> u32 { base::b() }\n");
    lab.write("app/src/lib.rs", "pub fn f() -> u32 { mid::m() }\n");
    lab.unit("base").run();
    lab.unit("mid").externs("base", "base", "rmeta").run();
    let app = || {
        lab.unit("app")
            .externs("mid", "mid", "rmeta")
            .search("base")
    };
    assert_eq!(app().run().event, "miss-published");
    assert_eq!(app().run().event, "hit");

    let deps = lab.out("base");
    fs::write(deps.join("libunrelated-1.rlib"), "junk").unwrap();
    fs::write(deps.join("libunrelated-1.dylib"), "junk").unwrap();
    assert_eq!(
        app().run().event,
        "hit",
        "an unrelated file changed the key"
    );

    fs::copy(
        deps.join("libbase-base.rmeta"),
        deps.join("libbase-base.rlib"),
    )
    .unwrap();
    assert_eq!(
        app().run().event,
        "hit",
        "a copy that rustc did not load must not matter"
    );

    lab.write("base/src/lib.rs", "pub fn b() -> u32 { 5 }\n");
    lab.unit("base").run();
    assert_ne!(
        app().run().event,
        "hit",
        "a changed file that rustc loaded must miss"
    );
}

#[test]
fn nightly_dep_info_lists_no_library_that_chugun_added_and_the_record_still_keys_on_it() {
    let Some(nightly) = rustc(NIGHTLY) else {
        return;
    };
    let lab = Lab::new(nightly);
    lab.write("base/src/lib.rs", "pub fn b() -> u32 { 1 }\n");
    lab.write("app/src/lib.rs", "pub fn f() -> u32 { base::b() }\n");
    lab.unit("base").run();
    let app = || lab.unit("app").externs("base", "base", "rmeta");
    let dep_info = || fs::read_to_string(lab.out("app").join("app-app.d")).unwrap();
    let plain = {
        app().build_plain();
        dep_info()
    };
    assert!(!plain.contains("libbase"), "{plain}");
    for event in ["miss-published", "hit"] {
        assert_eq!(app().run().event, event);
        assert_eq!(dep_info(), plain, "after {event}");
    }
    lab.write("base/src/lib.rs", "pub fn b() -> u32 { 2 }\n");
    lab.unit("base").run();
    assert_eq!(app().run().event, "miss-published");
}

#[test]
fn absolute_source_paths_stay_literal_when_the_working_directory_is_remapped() {
    let lab = stable_lab();
    let data = lab.work().join("w1/data.bin");
    for dir in ["w1", "w2"] {
        lab.write(
            &format!("{dir}/lib/src/lib.rs"),
            &format!(
                "pub const D: &[u8] = include_bytes!({:?});\n",
                data.display().to_string()
            ),
        );
    }
    lab.write("w1/data.bin", "one");
    let in_dir = |dir: &str| lab.unit("lib").cwd(&lab.work().join(dir));
    assert_eq!(in_dir("w1").run().event, "miss-published");
    assert_eq!(in_dir("w1").run().event, "hit");
    assert_ne!(
        in_dir("w2").run().event,
        "hit",
        "a record that names the old directory in its text needs that directory"
    );
    lab.write("w1/data.bin", "two");
    assert_ne!(in_dir("w1").run().event, "hit");
}

/// Runs rustc and then one step of `CHUGUN_TEST_AFTER`: its words are the name of the step, a file,
/// and what the step needs.
const SHIM: &str = r#"
use std::{env, fs, io::Write, process};
fn main() {
    let args: Vec<_> = env::args_os().skip(1).collect();
    let real = env::var_os("CHUGUN_TEST_REAL_RUSTC").unwrap();
    let status = process::Command::new(real).args(&args).status().unwrap();
    let step = env::var("CHUGUN_TEST_AFTER").unwrap_or_default();
    let words: Vec<&str> = step.split('|').collect();
    if args.iter().any(|arg| arg == "--crate-name") {
        match words[..] {
            ["append", file] => {
                let mut to = fs::File::options().append(true).open(file).unwrap();
                to.write_all(b"// moved\n").unwrap();
            }
            // Changes one byte and puts the time back.
            ["poke", file, place] => {
                let mut bytes = fs::read(file).unwrap();
                let time = fs::metadata(file).unwrap().modified().unwrap();
                bytes[place.parse::<usize>().unwrap()] ^= 0xff;
                fs::write(file, bytes).unwrap();
                fs::File::options().write(true).open(file).unwrap().set_modified(time).unwrap();
            }
            ["link", file, name] => fs::hard_link(file, name).unwrap(),
            #[cfg(unix)]
            ["close", file] => {
                let mode = std::os::unix::fs::PermissionsExt::from_mode(0);
                fs::set_permissions(file, mode).unwrap();
            }
            _ => {}
        }
    }
    process::exit(status.code().unwrap_or(1));
}
"#;

fn shim(lab: &Lab) -> std::path::PathBuf {
    program::compile(
        &rustc(STABLE).unwrap(),
        &lab.home().join("rustc-shim"),
        SHIM,
    )
}

fn after_run<'a>(lab: &'a Lab, shim: &Path, command: &str) -> lab::Unit<'a> {
    let real = rustc(STABLE).unwrap();
    lab.unit("w")
        .rustc(shim)
        .env("CHUGUN_TEST_REAL_RUSTC", real.to_str().unwrap())
        .env("CHUGUN_TEST_AFTER", command)
}

#[test]
fn input_that_moves_during_the_run_is_raced_and_never_published() {
    let lab = stable_lab();
    lab.write("w/src/lib.rs", "pub fn f() -> u32 { 1 }\n");
    let shim = shim(&lab);
    let source = lab.work().join("w/src/lib.rs");
    let append = format!("append|{}", source.display());
    let ran = after_run(&lab, &shim, &append).run();
    assert!(ran.ok, "{}", ran.stderr);
    assert_eq!(ran.event, "miss-unpublished");
    assert!(ran.detail.contains("reason=raced"), "{}", ran.detail);
    assert!(lab.out("w").join("libw-w.rlib").is_file());
    assert!(!lab.store().join("actions").exists() || walk(&lab.store().join("actions")).is_empty());
    let counters = fs::read_to_string(lab.store().join("stats/fallbacks")).unwrap();
    assert_eq!(counters, "raced\n");
}

/// `rustup update`, `rustup default` and a `rust-toolchain.toml` change the compiler behind a proxy,
/// and the file of the proxy stays the same.
#[test]
fn another_compiler_behind_the_same_proxy_misses() {
    let (Some(stable), Some(nightly)) = (rustc(STABLE), rustc(NIGHTLY)) else {
        return;
    };
    let lab = Lab::new(stable.clone());
    lab.write("w/src/lib.rs", "pub fn f() -> u32 { 1 }\n");
    let chosen = lab.home().join("chosen");
    let source = format!(
        "fn main() {{ let rustc = std::fs::read_to_string({chosen:?}).unwrap();\n\
         let args = std::env::args_os().skip(1);\n\
         let status = std::process::Command::new(rustc).args(args).status().unwrap();\n\
         std::process::exit(status.code().unwrap_or(1)); }}\n"
    );
    let proxy = program::compile(&stable, &lab.home().join("rustc-proxy"), &source);
    let build = |compiler: &Path| {
        fs::write(&chosen, compiler.to_str().unwrap()).unwrap();
        let ran = lab.unit("w").rustc(&proxy).run();
        assert!(ran.ok, "{}", ran.stderr);
        ran.event
    };
    assert_eq!(build(&stable), "miss-published");
    assert_eq!(build(&nightly), "miss-published");
    assert_eq!(build(&stable), "hit");
    assert_eq!(build(&nightly), "hit");
}

/// rustc links the metadata of an incremental compile into the state directory when the compile
/// ends, and by then Cargo has started the dependents.
#[test]
fn a_library_that_gets_another_name_during_the_run_did_not_move() {
    let Some(real) = rustc(NIGHTLY) else {
        return;
    };
    for moved in ["mid", "base"] {
        let lab = Lab::new(real.clone());
        lab.write("base/src/lib.rs", "pub fn one() -> u32 { 1 }\n");
        lab.write(
            "mid/src/lib.rs",
            "pub fn two() -> u32 { base::one() + 1 }\n",
        );
        lab.write("w/src/lib.rs", "pub fn f() -> u32 { mid::two() }\n");
        lab.unit("base").run();
        lab.unit("mid").externs("base", "base", "rmeta").run();
        let shim = shim(&lab);
        let library = lab.out(moved).join(format!("lib{moved}-{moved}.rmeta"));
        let build = |command: &str| {
            let ran = lab
                .unit("w")
                .externs("mid", "mid", "rmeta")
                .search("base")
                .rustc(&shim)
                .env("CHUGUN_TEST_REAL_RUSTC", real.to_str().unwrap())
                .env("CHUGUN_TEST_AFTER", command)
                .run();
            assert!(ran.ok, "{}", ran.stderr);
            (ran.event, ran.detail)
        };
        let before = fs::read(&library).unwrap();
        let (event, detail) = build(&format!("poke|{}|40", library.display()));
        assert_eq!(event, "miss-unpublished", "a write to {moved}");
        assert!(detail.contains("reason=raced"), "{detail}");
        fs::write(&library, before).unwrap();

        let name = library.with_extension("link");
        let (event, detail) = build(&format!("link|{}|{}", library.display(), name.display()));
        assert_eq!(event, "miss-published", "a link to {moved}: {detail}");
        assert_eq!(build("").0, "hit", "{moved}");
    }
}

#[cfg(unix)]
#[test]
fn unreadable_input_after_the_run_is_refused_not_absent() {
    let lab = stable_lab();
    lab.write("w/src/lib.rs", "pub fn f() -> u32 { 1 }\n");
    let shim = shim(&lab);
    let source = lab.work().join("w/src/lib.rs");
    let ran = after_run(&lab, &shim, &format!("close|{}", source.display())).run();
    os::make_writable(&source).unwrap();
    assert!(ran.ok, "{}", ran.stderr);
    assert_eq!(ran.event, "miss-unpublished");
    assert!(
        ran.detail.contains("reason=refused:io-permission-denied"),
        "{}",
        ran.detail
    );
    assert!(!lab.store().join("actions").exists() || walk(&lab.store().join("actions")).is_empty());
}

#[cfg(unix)]
#[test]
fn unreadable_path_in_a_record_is_a_miss_at_lookup() {
    let lab = stable_lab();
    module_fixture(&lab);
    let hidden = lab.work().join("lib/src/a");
    fs::create_dir_all(&hidden).unwrap();
    assert_eq!(lab.unit("lib").run().event, "miss-published");
    assert_eq!(lab.unit("lib").run().event, "hit");
    let set = |mode| {
        fs::set_permissions(&hidden, std::os::unix::fs::PermissionsExt::from_mode(mode)).unwrap();
    };
    set(0o000);
    let blocked = lab.unit("lib").run();
    set(0o755);
    assert_ne!(blocked.event, "hit");
}

#[test]
fn audit_runs_rustc_on_a_hit_and_names_the_first_differing_byte() {
    let lab = stable_lab();
    lab.write("w/src/lib.rs", "pub fn f() -> u32 { 1 }\n");
    assert_eq!(lab.unit("w").run().event, "miss-published");

    let clean = lab.unit("w").env("CHUGUN_AUDIT", "1").run();
    assert!(clean.ok, "{}", clean.stderr);
    assert_eq!(clean.event, "audit-ok");

    let shim = shim(&lab);
    let rlib = lab.out("w").join("libw-w.rlib");
    let tamper = format!("poke|{}|100", rlib.display());
    let audited = || after_run(&lab, &shim, &tamper).env("CHUGUN_AUDIT", "1");
    let loose = audited().env("CHUGUN_STRICT", "0").run();
    assert!(loose.ok, "{}", loose.stderr);
    assert_eq!(loose.event, "audit-failure");
    assert!(
        loose
            .detail
            .contains("libw-w.rlib differs from the cache at byte 100"),
        "{}",
        loose.detail
    );

    let strict = audited().run();
    assert_eq!(strict.code, Some(70));
    assert!(strict.stderr.contains("audit failure"), "{}", strict.stderr);
    let counters = fs::read_to_string(lab.store().join("stats/fallbacks")).unwrap();
    assert_eq!(counters, "audit-failure\naudit-failure\n");
}

#[test]
fn lint_level_flags_and_named_backends_are_cached_and_backend_paths_are_not() {
    let Some(nightly) = rustc(NIGHTLY) else {
        return;
    };
    let lab = Lab::new(nightly);
    lab.write("w/src/lib.rs", "pub fn f() -> u32 { 1 }\n");
    let flags: &[&str] = &["--deny", "warnings", "-Z", "codegen-backend=llvm"];
    assert_eq!(lab.unit("w").args(flags).run().event, "miss-published");
    assert_eq!(lab.unit("w").args(flags).run().event, "hit");
    let other = lab.unit("w").args(&["--deny", "unused"]).run();
    assert_ne!(other.event, "hit", "lint levels are key inputs");

    let path = lab
        .unit("w")
        .args(&["-Z", "codegen-backend=/tmp/backend.dylib"]);
    let ran = path.run();
    assert_eq!(ran.event, "passthrough");
    assert!(ran.detail.contains("-Z codegen-backend"), "{}", ran.detail);
}

#[test]
fn copy_of_a_loaded_library_in_another_search_directory_stops_the_hit() {
    let Some(nightly) = rustc(NIGHTLY) else {
        return;
    };
    let lab = Lab::new(nightly);
    lab.write("base/src/lib.rs", "pub fn b() -> u32 { 1 }\n");
    lab.write("mid/src/lib.rs", "pub fn m() -> u32 { base::b() }\n");
    lab.unit("base").run();
    let extra = lab.work().join("extra");
    fs::create_dir_all(&extra).unwrap();
    let mid = || {
        lab.unit("mid")
            .externs("base", "base", "rmeta")
            .arg("-L")
            .arg(&format!("dependency={}", extra.display()))
    };
    assert_eq!(mid().run().event, "miss-published");
    assert_eq!(mid().run().event, "hit");

    fs::copy(
        lab.out("base").join("libbase-base.rmeta"),
        extra.join("libbase-base.rmeta"),
    )
    .unwrap();
    assert_ne!(mid().run().event, "hit", "rustc rejects two candidates");
}

#[test]
fn generated_source_under_the_target_directory_leaves_no_target_path_in_the_rlib() {
    let lab = stable_lab();
    let target = lab.work().join("tree-a/debug");
    let generated = target.join("build/g/out/gen.rs");
    lab.write(
        "tree-a/debug/build/g/out/gen.rs",
        "pub const F: &str = file!();\n",
    );
    lab.write(
        "w/src/lib.rs",
        &format!("include!({:?});\n", generated.display().to_string()),
    );
    let unit = lab.unit("w").out(&target.join("deps"));
    fs::create_dir_all(target.join("deps")).unwrap();
    assert_eq!(unit.run().event, "miss-published");
    let rlib = fs::read(target.join("deps/libw-w.rlib")).unwrap();
    let holds = |needle: &str| rlib.windows(needle.len()).any(|w| w == needle.as_bytes());
    assert!(holds("/chugun/target") && holds("gen.rs"));
    assert!(!holds(&target.display().to_string()));
    let dep_info = fs::read_to_string(target.join("deps/w-w.d")).unwrap();
    assert!(dep_info.contains(&generated.display().to_string()));
}

fn host_triple() -> String {
    let version = Command::new(rustc(STABLE).unwrap()).arg("-vV").output();
    let version = String::from_utf8(version.unwrap().stdout).unwrap();
    let triple = version.lines().find_map(|l| l.strip_prefix("host: "));
    triple.unwrap().to_owned()
}

fn host_out_dir(lab: &Lab, tree: &str) -> PathBuf {
    lab.work().join(tree).join(host_triple()).join("debug/deps")
}

/// Compiles `w` as Cargo does with `--target`, and returns the event.
fn run_for_host(lab: &Lab, tree: &str) -> String {
    let out = host_out_dir(lab, tree);
    fs::create_dir_all(&out).unwrap();
    let host_deps = lab.work().join(tree).join("debug/deps");
    let search = format!("dependency={}", host_deps.display());
    let flags = ["--target", &host_triple(), "-L", &search];
    let ran = lab.unit("w").out(&out).args(&flags).run();
    assert!(ran.ok, "{}", ran.stderr);
    ran.event
}

#[test]
fn an_output_with_the_directory_of_the_host_units_hits_only_there() {
    let lab = stable_lab();
    let source = |text: &str| format!("pub const P: &str = {text:?};\n");
    lab.write("w/src/lib.rs", &source("plain"));
    assert_eq!(run_for_host(&lab, "tree-a"), "miss-published");
    assert_eq!(run_for_host(&lab, "tree-b"), "hit");
    let path = lab
        .work()
        .join("tree-a")
        .join("debug")
        .join("x")
        .display()
        .to_string();
    lab.write("w/src/lib.rs", &source(&path));
    assert_eq!(run_for_host(&lab, "tree-a"), "miss-published");
    assert_eq!(run_for_host(&lab, "tree-a"), "hit");
    assert_eq!(run_for_host(&lab, "tree-b"), "miss-published");
}

fn run_without_target(lab: &Lab, tree: &str) -> String {
    let out = lab.work().join(tree).join("debug/deps");
    fs::create_dir_all(&out).unwrap();
    let search = format!("dependency={}", out.display());
    let ran = lab.unit("w").out(&out).args(&["-L", &search]).run();
    assert!(ran.ok, "{}", ran.stderr);
    ran.event
}

/// Another worktree reads the file that the literal names, and not its own copy.
fn assert_literal_stays(lab: &Lab, file: &str, run: fn(&Lab, &str) -> String) {
    lab.write(&format!("tree-a/{file}"), "one");
    lab.write(&format!("tree-b/{file}"), "one");
    let literal = lab.work().join("tree-a").join(file);
    // On Windows, a source can name the file with either separator.
    let literal = literal.to_str().unwrap().replace('\\', "/");
    let source = format!("pub const T: &str = include_str!({literal:?});\n");
    lab.write("w/src/lib.rs", &source);
    assert_eq!(run(lab, "tree-a"), "miss-published", "{file}");
    assert_eq!(run(lab, "tree-a"), "hit", "{file}");
    run(lab, "tree-b");
    lab.write(&format!("tree-a/{file}"), "two");
    assert_eq!(run(lab, "tree-b"), "miss-published", "{file}");
}

#[test]
fn a_literal_path_in_the_directory_of_the_host_units_stays_the_same_file() {
    for toolchain in [rustc(STABLE), rustc(NIGHTLY)].into_iter().flatten() {
        for file in [
            "debug/input.txt",
            "debug/deps/input.rlib",
            "debug-other/input.txt",
        ] {
            let lab = Lab::new(toolchain.clone());
            assert_literal_stays(&lab, file, run_for_host);
            let dep_info = fs::read_to_string(host_out_dir(&lab, "tree-b").join("w-w.d")).unwrap();
            let literal = format!("tree-a/{file}");
            assert!(dep_info.replace('\\', "/").contains(&literal), "{dep_info}");
        }
    }
}

#[test]
fn a_literal_path_in_the_target_directory_stays_the_same_file() {
    let files = [
        "debug/input.txt",
        "debug/deps/input.txt",
        "debug-other/input.txt",
    ];
    for toolchain in [rustc(STABLE), rustc(NIGHTLY)].into_iter().flatten() {
        for file in files {
            assert_literal_stays(&Lab::new(toolchain.clone()), file, run_without_target);
        }
    }
    assert_literal_stays(&stable_lab(), "debug/deps/input.rlib", run_without_target);
}

#[test]
fn proc_macro_dylib_is_the_same_in_two_target_directories() {
    if !cfg!(target_os = "macos") {
        return;
    }
    let Some(nightly) = rustc(NIGHTLY) else {
        return;
    };
    let lab = Lab::new(nightly);
    lab.write("pm/src/lib.rs", &macro_source(42));
    let dylib = |out: &Path| fs::read(out.join(format!("{DLL_PREFIX}pm-pm{DLL_SUFFIX}"))).unwrap();
    let out_a = lab.work().join("tree-a/debug/deps");
    let out_b = lab.work().join("deeper/tree-b/debug/deps");
    lab.unit("pm")
        .proc_macro()
        .args(&["-C", "debuginfo=1"])
        .out(&out_a)
        .build_plain();
    lab.unit("pm")
        .proc_macro()
        .args(&["-C", "debuginfo=1"])
        .out(&out_b)
        .build_plain();
    assert_ne!(
        dylib(&out_a),
        dylib(&out_b),
        "plain rustc embeds the output path"
    );
    assert_eq!(
        lab.unit("pm")
            .proc_macro()
            .args(&["-C", "debuginfo=1"])
            .out(&out_a)
            .run()
            .event,
        "miss-published"
    );
    assert_eq!(
        lab.unit("pm")
            .proc_macro()
            .args(&["-C", "debuginfo=1"])
            .out(&out_b)
            .run()
            .event,
        "hit"
    );
    assert_eq!(dylib(&out_a), dylib(&out_b));
}

#[test]
fn macro_dylib_with_a_forbidden_literal_is_not_attested() {
    let Some(nightly) = rustc(NIGHTLY) else {
        return;
    };
    let lab = Lab::new(nightly).unwatched();
    registry_chain(&lab);
    let list = lab.home().join("forbid.toml");
    let run_with = |literal: &str| {
        fs::write(
            &list,
            format!(
                "[[macro]]\nname = \"pm\"\nversion = \"1.0.0\"\nclass = \"safe\"\n\
                 forbid_literals = [\"{literal}\"]\n"
            ),
        )
        .unwrap();
        app_unit(&lab)
            .env("CHUGUN_ALLOWLIST", list.to_str().unwrap())
            .run()
    };
    let denied = run_with("forty_two");
    assert_eq!(denied.event, "miss-unpublished");
    assert!(denied.detail.contains("forty_two"), "{}", denied.detail);
    assert_eq!(run_with("not_in_the_dylib").event, "miss-published");
}

#[test]
fn the_front_end_thread_count_stays_out_of_the_key() {
    let Some(nightly) = rustc(NIGHTLY) else {
        return;
    };
    let lab = Lab::new(nightly);
    lab.write("t/src/lib.rs", "pub fn f() -> u32 { 1 }\n");
    assert_eq!(
        lab.unit("t").arg("-Zthreads=4").run().event,
        "miss-published"
    );
    assert_eq!(lab.unit("t").run().event, "hit");
    assert_eq!(lab.unit("t").args(&["-Z", "threads=8"]).run().event, "hit");
}

#[test]
fn rendering_options_split_only_a_record_with_diagnostics() {
    let lab = stable_lab();
    lab.write("c/src/lib.rs", "pub fn f() -> u32 { 1 }\n");
    let clean = lab.unit("c").arg("--diagnostic-width=80").run();
    assert_eq!(clean.event, "miss-published", "{}", clean.detail);
    assert_eq!(
        lab.unit("c").arg("--diagnostic-width=120").run().event,
        "hit"
    );

    lab.write("w/src/lib.rs", "pub fn f() { let unused = 1; }\n");
    let narrow = || lab.unit("w").arg("--diagnostic-width=80").run();
    assert_eq!(narrow().event, "miss-published");
    let wide = lab.unit("w").arg("--diagnostic-width=120").run();
    assert_ne!(wide.event, "hit");
    let again = narrow();
    assert_eq!(again.event, "hit");
    assert!(again.stderr.contains("unused variable"));
}
