#![cfg(target_os = "macos")]

//! Runs rustc and clippy-driver under a Seatbelt profile that grants exactly the reads that
//! the record rules derive. A lookup of a path outside the grant set, present or absent, kills
//! the process. The negative controls prove that the profile is applied and that each derived
//! absent read is needed.

use std::fmt::Write as _;
use std::fs;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use chugun_store::os;
use tempfile::TempDir;

const KILLED: i32 = 137;

struct Fence {
    _dir: TempDir,
    root: PathBuf,
    scratch: PathBuf,
}

impl Fence {
    fn new() -> Self {
        let dir = TempDir::new().unwrap();
        let root = os::canonical(dir.path()).unwrap().join("root");
        let scratch = os::canonical(dir.path()).unwrap().join("scratch");
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(&scratch).unwrap();
        Self {
            _dir: dir,
            root,
            scratch,
        }
    }

    fn write(&self, rel: &str, text: &str) {
        let path = self.root.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
}

fn literal(path: &Path) -> String {
    format!("(literal {:?})", path.display().to_string())
}

fn profile(fence: &Fence, grants: &[PathBuf], out: &Path, conf_names: bool) -> String {
    let mut text = format!(
        "(version 1)\n(allow default)\n(deny file-read* file-test-existence (with send-signal SIGKILL) (subpath {:?}))\n",
        fence.root.display().to_string()
    );
    if conf_names {
        text.push_str(
            "(deny file-read* file-test-existence (with send-signal SIGKILL) (regex #\"/[.]?clippy[.]toml$\"))\n",
        );
    }
    text.push_str("(allow file-read* file-test-existence\n");
    writeln!(text, "  (subpath {:?})", out.display().to_string()).unwrap();
    let mut seen = std::collections::BTreeSet::new();
    for grant in grants {
        seen.insert(grant.clone());
        for ancestor in grant.ancestors() {
            if ancestor.starts_with(&fence.root) || ancestor == fence.root.parent().unwrap() {
                seen.insert(ancestor.to_path_buf());
            }
        }
    }
    for path in seen {
        writeln!(text, "  {}", literal(&path)).unwrap();
    }
    text.push_str(")\n");
    text
}

fn sandboxed(
    profile: &str,
    program: &Path,
    args: &[String],
    cwd: &Path,
    env: &[(&str, &str)],
) -> i32 {
    let status = Command::new("sandbox-exec")
        .args(["-p", profile])
        .arg(program)
        .args(args)
        .current_dir(cwd)
        .env(
            "CARGO_MANIFEST_DIR",
            env.iter()
                .find(|(k, _)| *k == "CARGO_MANIFEST_DIR")
                .map_or("", |(_, v)| v),
        )
        .envs(env.iter().copied())
        .output()
        .unwrap()
        .status;
    status
        .code()
        .unwrap_or_else(|| 128 + status.signal().unwrap())
}

fn sysroot() -> PathBuf {
    let out = Command::new("rustc")
        .args(["--print", "sysroot"])
        .output()
        .unwrap();
    PathBuf::from(String::from_utf8(out.stdout).unwrap().trim())
}

fn rustc_args(source: &Path, out: &Path, extra: &[String]) -> Vec<String> {
    let mut args: Vec<String> = ["--crate-name", "x", "--edition=2021", "--crate-type", "lib"]
        .iter()
        .map(ToString::to_string)
        .collect();
    args.extend([
        "--emit=dep-info,metadata".into(),
        "--out-dir".into(),
        out.display().to_string(),
    ]);
    args.extend(extra.iter().cloned());
    args.push(source.display().to_string());
    args
}

/// The files that dep-info lists: the sources and everything they include.
fn dep_info_files(dep_info: &Path) -> Vec<PathBuf> {
    let text = fs::read_to_string(dep_info).unwrap();
    let first = text.lines().next().unwrap();
    first
        .split_once(": ")
        .map(|(_, deps)| deps.split(' ').map(|d| lexical(Path::new(d))).collect())
        .unwrap()
}

fn lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            std::path::Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

/// The rule for `mod n;`: rustc also looks for the other file that could hold the module.
fn module_complements(files: &[PathBuf], root: &Path) -> Vec<PathBuf> {
    files
        .iter()
        .filter(|f| *f != root && f.extension().is_some_and(|e| e == "rs"))
        .map(|f| {
            if f.file_name().is_some_and(|n| n == "mod.rs") {
                f.parent().unwrap().with_extension("rs")
            } else {
                f.with_extension("").join("mod.rs")
            }
        })
        .collect()
}

struct Plain {
    source: PathBuf,
    grants: Vec<PathBuf>,
}

fn derive_grants(fence: &Fence, source: &Path, extra: &[String]) -> Plain {
    let out = fence.scratch.join("plain-out");
    fs::create_dir_all(&out).unwrap();
    let status = Command::new("rustc")
        .args(rustc_args(source, &out, extra))
        .current_dir(&fence.scratch)
        .status()
        .unwrap();
    assert!(status.success());
    let files = dep_info_files(&out.join("x.d"));
    let mut grants = files.clone();
    grants.extend(module_complements(&files, source));
    Plain {
        source: source.to_path_buf(),
        grants,
    }
}

fn run_fenced(fence: &Fence, plain: &Plain, grants: &[PathBuf], extra: &[String]) -> i32 {
    let out = fence.root.join("fenced-out");
    let _ = fs::remove_dir_all(&out);
    fs::create_dir_all(&out).unwrap();
    let profile = profile(fence, grants, &out, false);
    sandboxed(
        &profile,
        &sysroot().join("bin/rustc"),
        &rustc_args(&plain.source, &out, extra),
        &fence.scratch,
        &[],
    )
}

fn module_fixture(fence: &Fence) -> PathBuf {
    fence.write("src/lib.rs", "mod a;\nmod b;\npub const D: &str = include_str!(\"../data.txt\");\npub fn f() -> u32 { a::g() + b::h() }\n");
    fence.write("src/a.rs", "pub fn g() -> u32 { 1 }\n");
    fence.write("src/b/mod.rs", "pub fn h() -> u32 { 2 }\n");
    fence.write("data.txt", "one");
    fence.root.join("src/lib.rs")
}

#[test]
fn rustc_reads_only_what_dep_info_and_the_module_rule_derive() {
    let fence = Fence::new();
    let source = module_fixture(&fence);
    let plain = derive_grants(&fence, &source, &[]);
    assert_eq!(run_fenced(&fence, &plain, &plain.grants, &[]), 0);

    let without = |name: &str| -> Vec<PathBuf> {
        plain
            .grants
            .iter()
            .filter(|g| !g.ends_with(name))
            .cloned()
            .collect()
    };
    for missing in ["src/a/mod.rs", "src/b.rs", "data.txt", "src/a.rs"] {
        assert_eq!(
            run_fenced(&fence, &plain, &without(missing), &[]),
            KILLED,
            "no kill without the grant for {missing}"
        );
    }
}

#[test]
fn the_profile_is_applied_to_the_files_it_names() {
    let fence = Fence::new();
    fence.write("secret.txt", "x");
    let profile = profile(&fence, &[], &fence.scratch, false);
    let code = sandboxed(
        &profile,
        Path::new("/bin/cat"),
        &[fence.root.join("secret.txt").display().to_string()],
        &fence.scratch,
        &[],
    );
    assert_eq!(code, KILLED);
    let absent = sandboxed(
        &profile,
        Path::new("/bin/test"),
        &[
            "-e".into(),
            fence.root.join("nothing").display().to_string(),
        ],
        &fence.scratch,
        &[],
    );
    assert_eq!(absent, KILLED);
}

#[test]
fn a_dependency_library_is_read_through_its_extern_file() {
    let fence = Fence::new();
    fence.write("dep/lib.rs", "pub fn d() -> u32 { 3 }\n");
    fence.write("src/lib.rs", "pub fn f() -> u32 { d::d() }\n");
    let deps = fence.root.join("deps");
    fs::create_dir_all(&deps).unwrap();
    let built = Command::new("rustc")
        .args([
            "--crate-name",
            "d",
            "--edition=2021",
            "--crate-type",
            "lib",
            "--emit=metadata,link",
            "-C",
            "metadata=d",
            "-C",
            "extra-filename=-d",
            "--out-dir",
        ])
        .arg(&deps)
        .arg(fence.root.join("dep/lib.rs"))
        .current_dir(&fence.scratch)
        .status()
        .unwrap();
    assert!(built.success());
    let extern_file = deps.join("libd-d.rmeta");
    let extra = vec![
        "--extern".to_owned(),
        format!("d={}", extern_file.display()),
        "-L".into(),
        format!("dependency={}", deps.display()),
    ];
    let source = fence.root.join("src/lib.rs");
    let mut plain = derive_grants(&fence, &source, &extra);
    plain.grants.push(extern_file.clone());
    plain
        .grants
        .extend(fs::read_dir(&deps).unwrap().flatten().map(|e| e.path()));
    assert_eq!(run_fenced(&fence, &plain, &plain.grants, &extra), 0);
    let without_extern: Vec<PathBuf> = plain
        .grants
        .iter()
        .filter(|g| **g != extern_file)
        .cloned()
        .collect();
    assert_eq!(run_fenced(&fence, &plain, &without_extern, &extra), KILLED);
}

fn clippy_fixture(fence: &Fence) -> (PathBuf, PathBuf) {
    fence.write(
        "pkg/Cargo.toml",
        "[package]\nname = \"x\"\nversion = \"0.1.0\"\n",
    );
    fence.write("pkg/src/lib.rs", "pub fn f() -> u32 { 1 }\n");
    (fence.root.join("pkg"), fence.root.join("pkg/src/lib.rs"))
}

/// The lookup of `.clippy.toml` and `clippy.toml` in the start directory and each ancestor.
fn conf_candidates(start: &Path) -> Vec<PathBuf> {
    start
        .ancestors()
        .flat_map(|d| [d.join(".clippy.toml"), d.join("clippy.toml")])
        .collect()
}

fn run_clippy(fence: &Fence, grants: &[PathBuf]) -> i32 {
    let (pkg, source) = clippy_fixture(fence);
    let out = fence.root.join("clippy-out");
    let _ = fs::remove_dir_all(&out);
    fs::create_dir_all(&out).unwrap();
    let profile = profile(fence, grants, &out, true);
    let sysroot = sysroot();
    let mut args = vec![sysroot.join("bin/rustc").display().to_string()];
    args.extend(rustc_args(&source, &out, &[]));
    sandboxed(
        &profile,
        &sysroot.join("bin/clippy-driver"),
        &args,
        &fence.scratch,
        &[
            ("CARGO_MANIFEST_DIR", &pkg.display().to_string()),
            ("CARGO_PRIMARY_PACKAGE", "1"),
            (
                "CLIPPY_ARGS",
                "__CLIPPY_HACKERY__--no-deps__CLIPPY_HACKERY__",
            ),
        ],
    )
}

#[test]
fn clippy_driver_reads_only_the_sources_the_manifest_and_the_configuration_candidates() {
    let fence = Fence::new();
    let (pkg, source) = clippy_fixture(&fence);
    let mut grants = vec![source.clone(), pkg.join("Cargo.toml")];
    grants.extend(conf_candidates(&pkg));
    assert_eq!(run_clippy(&fence, &grants), 0);

    for missing in [
        pkg.join("clippy.toml"),
        pkg.join(".clippy.toml"),
        fence.root.join("clippy.toml"),
    ] {
        let reduced: Vec<PathBuf> = grants.iter().filter(|g| **g != missing).cloned().collect();
        assert_eq!(
            run_clippy(&fence, &reduced),
            KILLED,
            "no kill without the grant for {}",
            missing.display()
        );
    }
}
