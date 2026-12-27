//! O-index: the answers of `chugun q` equal the facts that rustc gives for the same position.
//! The oracle side is the probe of the driver, which walks the HIR once per point and keeps
//! no table. The tests need the driver: run them with `CHUGUN_RX=<path> cargo test -p chugun
//! --test oindex -- --ignored`.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::Command;

use chugun_action::coord::Coord;
use chugun_facts::codec::encode;
use chugun_facts::index::IndexView;
use chugun_facts::model::{AllocFacts, AllocatorKind, Facts, Header, UnitKind};
use chugun_facts::query::{Context, Query, Status};
use chugun_facts::session::{self, Workspace};
use chugun_store::os;
use tempfile::TempDir;

fn driver() -> PathBuf {
    PathBuf::from(std::env::var_os("CHUGUN_RX").expect("CHUGUN_RX names the chugun-rx driver"))
}

fn shared_target() -> PathBuf {
    let tag = std::env::var("CHUGUN_RX_TOOLCHAIN").unwrap_or_default();
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("oindex-target{tag}"));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn copy_tree(from: &Path, to: &Path, skip: &[&str]) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap().flatten() {
        let name = entry.file_name();
        if skip.iter().any(|s| name == *s) {
            continue;
        }
        let (src, dst) = (entry.path(), to.join(&name));
        if entry.file_type().unwrap().is_dir() {
            copy_tree(&src, &dst, skip);
        } else {
            fs::copy(&src, &dst).unwrap();
            // Cargo compares modification times; a copy that keeps them looks fresh.
            File::options()
                .write(true)
                .open(&dst)
                .unwrap()
                .set_modified(std::time::SystemTime::now())
                .unwrap();
        }
    }
}

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).unwrap().flatten() {
        let path = entry.path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// A point at the start of each word, one inside each long word, and one at the start of
/// every tenth line. Columns count characters from 1.
fn points(root: &Path, files: &[PathBuf]) -> Vec<String> {
    let mut out = Vec::new();
    for file in files {
        let rel = file.strip_prefix(root).unwrap().display().to_string();
        let text = fs::read_to_string(file).unwrap();
        for (n, line) in text.lines().enumerate() {
            let line_no = n + 1;
            if n % 10 == 0 {
                out.push(format!("{rel}:{line_no}:1"));
            }
            let chars: Vec<char> = line.chars().collect();
            let mut i = 0;
            while i < chars.len() {
                if is_word(chars[i]) && (i == 0 || !is_word(chars[i - 1])) {
                    let mut end = i;
                    while end < chars.len() && is_word(chars[end]) {
                        end += 1;
                    }
                    out.push(format!("{rel}:{line_no}:{}", i + 1));
                    if end - i > 3 {
                        out.push(format!("{rel}:{line_no}:{}", i + 3));
                    }
                    i = end;
                } else {
                    i += 1;
                }
            }
        }
    }
    out
}

struct Probed {
    def: Vec<String>,
    ty: Vec<String>,
    in_macro: bool,
}

fn read_probe(path: &Path) -> BTreeMap<String, Probed> {
    let mut out: BTreeMap<String, Probed> = BTreeMap::new();
    for line in fs::read_to_string(path).unwrap().lines() {
        let mut parts = line.split('\t');
        let (Some(label), Some(def), Some(ty), Some(flag)) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        let entry = out.entry(label.to_owned()).or_insert(Probed {
            def: Vec::new(),
            ty: Vec::new(),
            in_macro: false,
        });
        if def != "-" && !entry.def.iter().any(|d| d == def) {
            entry.def.push(def.to_owned());
        }
        if ty != "-" && !entry.ty.iter().any(|t| t == ty) {
            entry.ty.push(ty.to_owned());
        }
        entry.in_macro |= flag == "macro=1";
    }
    out
}

struct Sweep {
    checked: usize,
    resolved: usize,
    typed: usize,
    macros: usize,
    mismatches: Vec<String>,
}

/// Runs the driver with the probe over a copy of a workspace, then compares every probed
/// point with the answers of the index that the same run produced.
fn sweep(root: &Path, point_files: &[PathBuf]) -> Sweep {
    let state = TempDir::new().unwrap();
    let services = session::services_at(state.path()).unwrap();
    let ws = Workspace::at(root.to_path_buf(), &services);
    let list = state.path().join("points.txt");
    let output = state.path().join("probe.txt");
    let wanted = points(root, point_files);
    fs::write(&list, wanted.join("\n")).unwrap();
    let target = shared_target();
    let refreshed = session::refresh(
        &services,
        &ws,
        &driver(),
        &[
            ("CHUGUN_RX_PROBE", &list),
            ("CHUGUN_RX_PROBE_OUT", &output),
            ("CARGO_TARGET_DIR", &target),
            ("RUSTUP_TOOLCHAIN", Path::new(&toolchain())),
        ],
    )
    .unwrap();
    assert!(refreshed.cargo_ok, "{}", refreshed.stderr);
    assert_eq!(refreshed.ingest.raced + refreshed.ingest.unreadable, 0);

    let units = session::load(&services, &ws);
    let index = session::ensure_index(&services, &ws, &units).unwrap();
    let view = IndexView::open(File::open(index).unwrap()).unwrap();
    let context = Context::default();
    let query = Query {
        view: &view,
        context: &context,
    };
    let probed = read_probe(&output);
    let mut report = Sweep {
        checked: 0,
        resolved: 0,
        typed: 0,
        macros: 0,
        mismatches: Vec::new(),
    };
    for label in &wanted {
        let Some(want) = probed.get(label) else {
            continue;
        };
        report.checked += 1;
        let defs = query.def(root, label).unwrap();
        let types = query.type_at(root, label).unwrap();
        let keys: Vec<&String> = defs.answers.iter().map(|d| &d.key).collect();
        let found: Vec<&String> = types.answers.iter().map(|t| &t.ty).collect();
        let mut bad = Vec::new();
        if !want.def.iter().all(|d| keys.contains(&d)) || (want.def.is_empty() && !keys.is_empty())
        {
            bad.push(format!("def want {:?} got {keys:?}", want.def));
        }
        if want.ty.len() > 1 || found.len() > 1 || want.ty.first() != found.first().copied() {
            bad.push(format!("type want {:?} got {found:?}", want.ty));
        }
        if want.in_macro && want.def.is_empty() && want.ty.is_empty() {
            report.macros += 1;
            if defs.status == Status::Exact || types.status == Status::Exact {
                bad.push("macro point answered Exact with no row".to_owned());
            }
        }
        report.resolved += usize::from(!want.def.is_empty());
        report.typed += usize::from(!want.ty.is_empty());
        if !bad.is_empty() {
            report
                .mismatches
                .push(format!("{label}: {}", bad.join("; ")));
        }
    }
    report
}

/// The toolchain of the driver: `CHUGUN_RX_TOOLCHAIN`, else the one of the repository.
fn toolchain() -> String {
    std::env::var("CHUGUN_RX_TOOLCHAIN").unwrap_or_else(|_| {
        let file = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../rust-toolchain.toml");
        let text = fs::read_to_string(file).unwrap();
        let line = text.lines().find(|l| l.starts_with("channel")).unwrap();
        line.split('"').nth(1).unwrap().to_owned()
    })
}

fn pin_toolchain(root: &Path) {
    let channel = toolchain();
    fs::write(
        root.join("rust-toolchain.toml"),
        format!("[toolchain]\nchannel = \"{channel}\"\n"),
    )
    .unwrap();
}

fn fixture_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/rx-mini")
}

fn copy_fixture() -> (TempDir, PathBuf) {
    let dir = TempDir::new().unwrap();
    let root = os::canonical(dir.path()).unwrap().join("rx-mini");
    copy_tree(&fixture_root(), &root, &["target"]);
    pin_toolchain(&root);
    (dir, root)
}

#[test]
#[ignore = "needs the chugun-rx driver"]
fn answers_equal_rustc_facts_on_the_tgrs_sample() {
    let (_dir, root) = copy_fixture();
    let mut files = Vec::new();
    rust_files(&root, &mut files);
    files.sort();
    let report = sweep(&root, &files);
    assert!(report.mismatches.is_empty(), "{:#?}", report.mismatches);
    assert!(report.checked > 1500, "{}", report.checked);
    assert!(report.resolved > 300 && report.typed > 300);
}

#[test]
#[ignore = "needs the chugun-rx driver"]
fn answers_equal_rustc_facts_on_chugun() {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let dir = TempDir::new().unwrap();
    let root = os::canonical(dir.path()).unwrap().join("chugun");
    fs::create_dir_all(&root).unwrap();
    copy_tree(
        &repo.join("crates"),
        &root.join("crates"),
        &["target", "target-nightly", "fixtures"],
    );
    for file in ["Cargo.toml", "Cargo.lock"] {
        fs::copy(repo.join(file), root.join(file)).unwrap();
    }
    pin_toolchain(&root);
    let mut files = Vec::new();
    for krate in ["chugun-store", "chugun-gc", "chugun-facts"] {
        rust_files(&root.join("crates").join(krate).join("src"), &mut files);
    }
    files.sort();
    let report = sweep(&root, &files);
    assert!(
        report.mismatches.is_empty(),
        "{:#?}",
        &report.mismatches[..report.mismatches.len().min(20)]
    );
    assert!(report.checked > 3000, "{}", report.checked);
    assert!(report.resolved > 1000 && report.typed > 1000);
}

fn chugun(root: &Path, store: &Path, args: &[&str]) -> (bool, serde_json::Value, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_chugun"))
        .arg("q")
        .args(args)
        .current_dir(root)
        .env("CHUGUN_STORE", store)
        .env("CHUGUN_RX", driver())
        .env("CARGO_TARGET_DIR", shared_target())
        .env("RUSTUP_TOOLCHAIN", toolchain())
        .env_remove("RUSTC_WRAPPER")
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    let json = serde_json::from_str(text.trim()).unwrap_or(serde_json::Value::Null);
    (
        out.status.success(),
        json,
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

fn position(text: &str, needle: &str, nth: usize) -> (usize, usize) {
    let at = text.match_indices(needle).nth(nth).unwrap().0;
    let line = text[..at].matches('\n').count() + 1;
    let col = text[..at].rsplit('\n').next().unwrap().chars().count() + 1;
    (line, col)
}

#[test]
#[ignore = "needs the chugun-rx driver"]
fn known_answers_and_the_edit_then_query_case() {
    let (dir, root) = copy_fixture();
    let store = dir.path().join("store");
    let main = root.join("app/src/main.rs");
    let text = fs::read_to_string(&main).unwrap();

    let (line, col) = position(&text, "decode(input", 0);
    let at = format!("app/src/main.rs:{line}:{col}");
    let (ok, def, err) = chugun(&root, &store, &["--json", "def", &at]);
    assert!(ok, "{err}");
    assert_eq!(def["status"], "Exact");
    assert_eq!(def["answers"][0]["key"], "loom_format::decode::decode");
    let site = &def["answers"][0]["site"];
    assert!(
        site["path"]
            .as_str()
            .unwrap()
            .ends_with("loom-format/src/decode/mod.rs")
    );
    assert_eq!(site["line"], 24);

    let (line, col) = position(&text, "Tally", 0);
    let at = format!("app/src/main.rs:{line}:{col}");
    let (_, refs, _) = chugun(&root, &store, &["--no-refresh", "--json", "refs", &at]);
    let mut lines: Vec<u64> = refs["answers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["site"]["line"].as_u64().unwrap())
        .collect();
    lines.sort_unstable();
    let expected: Vec<u64> = text
        .match_indices("Tally")
        .map(|(i, _)| text[..i].matches('\n').count() as u64 + 1)
        .collect();
    assert_eq!(lines, expected);

    let (_, symbols, _) = chugun(
        &root,
        &store,
        &["--no-refresh", "--json", "symbols", "tally"],
    );
    assert_eq!(symbols["answers"][0]["key"], "app::Tally");

    let (line, col) = position(&text, "tally.record", 0);
    let at = format!("app/src/main.rs:{line}:{col}");
    let (_, ty, _) = chugun(&root, &store, &["--no-refresh", "--json", "type", &at]);
    assert!(ty["answers"][0]["type"].as_str().unwrap().contains("Tally"));

    let edited = format!("// shifted\n{text}");
    fs::write(&main, &edited).unwrap();
    let (_, stale, _) = chugun(&root, &store, &["--no-refresh", "--json", "def", &at]);
    assert_eq!(stale["status"], "Stale");
    let shifted = format!("app/src/main.rs:{}:{col}", line + 1);
    let (_, fresh, _) = chugun(&root, &store, &["--json", "def", &shifted]);
    assert_eq!(fresh["status"], "Exact");
    assert!(
        fresh["answers"][0]["key"]
            .as_str()
            .unwrap()
            .starts_with("app::main::tally#")
    );

    fs::write(&main, format!("{edited}\nfn broken( {{\n")).unwrap();
    let (_, broken, _) = chugun(&root, &store, &["--json", "def", &shifted]);
    assert_ne!(broken["status"], "Exact");
}

/// The collector takes the store lock for a moment to see that no publish runs. Without the lock, it
/// can delete a blob that the publish found in the store.
#[test]
fn a_publish_of_facts_waits_for_a_moment_of_the_collector() {
    let dir = TempDir::new().unwrap();
    let services = session::services_at(&dir.path().join("store")).unwrap();
    let ws = Workspace::at(dir.path().to_path_buf(), &services);
    fs::create_dir_all(ws.out_dir()).unwrap();
    let facts = Facts {
        header: Header {
            toolchain: "t".into(),
            producer: "p".into(),
            crate_name: "c".into(),
            unit: UnitKind::Lib,
            sections: 1,
            cwd: "/".into(),
            argv: Vec::new(),
        },
        files: Vec::new(),
        inputs: Vec::new(),
        names: Vec::new(),
        defs: Vec::new(),
        uses: Vec::new(),
        types: Vec::new(),
        impls: Vec::new(),
        macros: Vec::new(),
        iface: Vec::new(),
        instances: Vec::new(),
        layouts: Vec::new(),
        exported: Vec::new(),
        alloc: AllocFacts {
            has_global_allocator: false,
            has_alloc_error_handler: false,
            kind: AllocatorKind::None,
            items: Vec::new(),
        },
    };
    fs::write(ws.out_dir().join("c.krx"), encode(&facts).unwrap()).unwrap();
    let coord = Coord::open(&services.root).unwrap();
    let moment = coord.quiet_moment().unwrap().unwrap();
    let (ended, end) = std::sync::mpsc::channel();
    std::thread::scope(|threads| {
        threads.spawn(|| ended.send(session::ingest(&services, &ws).unwrap().published));
        let early = end.recv_timeout(std::time::Duration::from_millis(300));
        assert!(early.is_err() && services.actions.scan().records.is_empty());
        drop(moment);
        assert_eq!(end.recv().unwrap(), 1);
    });
    let records = services.actions.scan().records;
    assert!(records.len() == 1 && records.iter().all(|r| services.holds_blobs(r)));
}
