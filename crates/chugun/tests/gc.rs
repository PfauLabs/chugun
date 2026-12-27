use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use chugun_action::coord::Coord;
use chugun_action::digest::{ActionKind, Digest, K1, K2};
use chugun_action::record::{
    ActionCache, BlobKey, Exposure, FORMAT_VERSION, Form, Output, Record, Role,
};
use chugun_action::worktree::Manifests;
use chugun_store::{ContentKey, Store, Verify};

struct Fixture {
    dir: tempfile::TempDir,
    store: Store,
    actions: ActionCache,
}

fn k1(name: &str) -> K1 {
    K1(Digest::of(name.as_bytes()))
}

fn k2(name: &str) -> K2 {
    K2(Digest::of(format!("k2{name}").as_bytes()))
}

fn now_ns() -> u64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    u64::try_from(now.as_nanos()).unwrap()
}

const DAY_NS: u64 = 24 * 3600 * 1_000_000_000;

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("store");
        Self {
            store: Store::open(&root, Verify::Off).unwrap(),
            actions: ActionCache::new(root.join("actions")),
            dir,
        }
    }

    fn root(&self) -> PathBuf {
        self.dir.path().join("store")
    }

    fn blob(&self, text: &str) -> ContentKey {
        let file = self.dir.path().join("src");
        fs::write(&file, text).unwrap();
        self.store.publish(&file).unwrap()
    }

    fn record(&self, name: &str, group: Option<&str>, created_ns: u64, blobs: &[ContentKey]) -> K1 {
        let outputs = blobs
            .iter()
            .enumerate()
            .map(|(i, blob)| Output {
                role: Role::new("exe"),
                exposure: Exposure::Implementation,
                form: Form::File,
                name: format!("{name}{i}"),
                blob: BlobKey(*blob),
                size: 1,
                executable: true,
                keep: true,
            })
            .collect();
        let record = Record {
            v: FORMAT_VERSION,
            k1: k1(name),
            k2: k2(name),
            tool: String::new(),
            kind: ActionKind("test".into()),
            label: name.into(),
            reads: Vec::new(),
            outputs,
            stdout_blob: None,
            stderr_blob: None,
            created_ns,
            group: group.map(str::to_owned),
        };
        self.actions.publish(&record).unwrap();
        record.k1
    }

    /// Makes a target directory whose units came from the records, in order. Two names for one
    /// unit are two versions of it.
    fn target(&self, name: &str, uses: &[(&str, Option<&str>)]) -> PathBuf {
        let target = self.dir.path().join(name);
        fs::create_dir_all(&target).unwrap();
        fs::write(target.join("CACHEDIR.TAG"), "").unwrap();
        for (unit, record) in uses {
            let dep_info = target.join("debug/deps").join(format!("{unit}.d"));
            fs::create_dir_all(dep_info.parent().unwrap()).unwrap();
            fs::write(&dep_info, "").unwrap();
            let k2 = record.map(k2);
            Manifests::new(&self.root())
                .record(&dep_info, k2.as_ref())
                .unwrap();
        }
        target
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_chugun"));
        cmd.arg("gc")
            .args(args)
            .env("CHUGUN_STORE", self.root())
            .env("CHUGUN_STORE_FLOOR_GB", "0")
            .env("CHUGUN_CONFIG", self.config());
        cmd
    }

    fn config(&self) -> PathBuf {
        self.dir.path().join("config.toml")
    }

    fn gc(&self, args: &[&str], log: Option<&Path>) -> String {
        self.gc_with(args, &[], log)
    }

    fn gc_with(&self, args: &[&str], env: &[(&str, &str)], log: Option<&Path>) -> String {
        let mut cmd = self.command(args);
        cmd.envs(env.iter().copied());
        if let Some(log) = log {
            cmd.env("CHUGUN_TRACE", log);
        }
        let out = cmd.output().unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    }

    fn gc_refuses(&self, args: &[&str]) {
        assert!(!self.command(args).output().unwrap().status.success());
    }

    fn has_record(&self, name: &str) -> bool {
        self.actions.scan().records.iter().any(|r| r.label == name)
    }
}

/// Waits for the end of the process. False when it still runs after `limit`.
fn ends(process: &mut Child, limit: Duration) -> bool {
    let start = Instant::now();
    while process.try_wait().unwrap().is_none() {
        if start.elapsed() > limit {
            return false;
        }
        thread::sleep(Duration::from_millis(10));
    }
    true
}

fn trace_log(name: &str) -> Option<PathBuf> {
    let dir = PathBuf::from(std::env::var_os("CHUGUN_GC_TRACE_DIR")?);
    fs::create_dir_all(&dir).unwrap();
    let log = dir.join(format!("{name}.log"));
    let _ = fs::remove_file(&log);
    Some(log)
}

#[test]
fn gc_deletes_only_what_nothing_holds() {
    let f = Fixture::new();
    let shared = f.blob("shared");
    let blobs: Vec<ContentKey> = [
        "old",
        "new",
        "leased-old",
        "leased-new",
        "rooted-old",
        "rooted-new",
    ]
    .iter()
    .map(|t| f.blob(t))
    .collect();
    let orphan = f.blob("orphan");
    f.record("old", Some("a"), 1, &[blobs[0], shared]);
    f.record("new", Some("a"), 2, &[blobs[1], shared]);
    let leased = f.record("leased-old", Some("b"), 1, &[blobs[2]]);
    f.record("leased-new", Some("b"), 2, &[blobs[3]]);
    f.record("rooted-old", Some("c"), 1, &[blobs[4]]);
    f.record("rooted-new", Some("c"), 2, &[blobs[5]]);
    f.target("tree", &[("app", Some("rooted-old"))]);

    let exec = |name: &str| {
        let dir = f.root().join("exec").join(name);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("test-binary"), "clone").unwrap();
        dir
    };
    let stale_exec = exec("stale");
    let leased_exec = exec("leased");
    let held_exec = exec(&blobs[4].to_hex());

    let coord = Coord::open(&f.root()).unwrap();
    let mut lease = coord.lease().unwrap();
    lease.hold(&leased).unwrap();
    lease.hold_path(&leased_exec.join("test-binary")).unwrap();

    // The collector treats a packed object as a plain one.
    for key in [&blobs[0], &blobs[1], &orphan, &shared] {
        f.store.pack(key).unwrap().unwrap();
    }

    let report = f.gc(&["--json"], None);
    assert!(report.contains("\"mode\": \"report\""));
    assert!(f.has_record("old") && f.store.contains(&orphan));

    f.gc(
        &["--delete", "--yes"],
        trace_log("gc_deletes_only_what_nothing_holds").as_deref(),
    );

    assert!(!f.has_record("old"));
    assert!(
        [
            "new",
            "leased-old",
            "leased-new",
            "rooted-old",
            "rooted-new"
        ]
        .iter()
        .all(|n| f.has_record(n))
    );
    assert!(!f.store.contains(&blobs[0]) && !f.store.contains(&orphan));
    assert!(!stale_exec.exists() && leased_exec.exists() && held_exec.exists());
    assert!(f.store.contains(&shared));
    assert!(blobs[1..].iter().all(|b| f.store.contains(b)));
    drop(lease);
}

/// The stamp of a record file is the time of its last use.
fn age(f: &Fixture, name: &str, days: u64) {
    let (shard, rest) = k1(name).0.shard();
    let dir = f.root().join("actions").join(shard).join(rest);
    for file in fs::read_dir(dir).unwrap() {
        set_age(&file.unwrap().path(), Duration::from_hours(24 * days));
    }
}

fn set_age(file: &Path, age: Duration) {
    let file = File::options().write(true).open(file).unwrap();
    file.set_modified(SystemTime::now() - age).unwrap();
}

#[test]
fn an_unused_record_stays_for_the_days_of_the_config() {
    let f = Fixture::new();
    let created = now_ns() - 10 * DAY_NS;
    for (name, used) in [("cold", 5), ("warm", 1), ("held", 5)] {
        f.record(name, None, created, &[f.blob(name)]);
        age(&f, name, used);
    }
    let target = f.target("tree", &[("app", Some("held"))]);
    let config = f.config();
    let collect = || f.gc(&["--delete", "--yes"], None);

    fs::write(&config, "keep_days = 6\n").unwrap();
    collect();
    assert!(f.has_record("cold"));
    fs::write(&config, "keep_days = \"six\"\n").unwrap();
    f.gc_refuses(&["--delete", "--yes"]);
    assert!(f.has_record("cold"));
    fs::remove_file(&config).unwrap();
    collect();
    assert!(!f.has_record("cold") && f.has_record("warm") && f.has_record("held"));

    fs::remove_dir_all(target).unwrap();
    collect();
    assert!(!f.has_record("held"), "the worktree is gone");
    assert_eq!(fs::read_dir(f.root().join("targets")).unwrap().count(), 0);
}

#[test]
fn an_edit_in_every_worktree_releases_the_version_before_it() {
    let f = Fixture::new();
    let first = f.blob("first");
    f.record("first", None, now_ns() - 10 * DAY_NS, &[first]);
    age(&f, "first", 10);
    f.target("one", &[("app", Some("first")), ("app", None)]);
    f.target("two", &[("app", Some("first"))]);
    let config = f.config();
    fs::write(&config, "keep_days = 0\n").unwrap();
    f.gc(&["--delete", "--yes"], None);
    assert!(f.has_record("first"), "the second worktree still has it");
    f.target("two", &[("app", None)]);
    fs::remove_file(&config).unwrap();
    f.gc(&["--delete", "--yes"], None);
    assert!(f.has_record("first"), "the edit is young");
    fs::write(&config, "keep_days = 0\n").unwrap();
    f.gc(&["--delete", "--yes"], None);
    assert!(!f.has_record("first") && !f.store.contains(&first));
}

#[test]
fn a_build_collects_in_the_background_and_the_log_tells_so() {
    let f = Fixture::new();
    let orphan = f.blob("orphan");
    let config = f.config();
    let log = || fs::read_to_string(f.root().join("chugun.log")).unwrap_or_default();
    fs::write(&config, "auto = false\n").unwrap();
    f.gc(&["--auto"], None);
    assert!(f.store.contains(&orphan) && log().is_empty());
    fs::write(&config, "auto = 1\n").unwrap();
    f.gc_refuses(&["--auto"]);
    assert!(f.store.contains(&orphan) && log().contains("collected label=gc failed: "));
    fs::remove_file(&config).unwrap();
    f.gc(&["--auto"], None);
    assert!(!f.store.contains(&orphan) && log().contains("collected label=gc blobs=1 "));

    let coord = Coord::open(&f.root()).unwrap();
    assert!(!coord.claim_collection(), "a new store waits");
    set_age(&f.root().join("coord/gc.stamp"), Duration::from_hours(2));
    assert!(coord.claim_collection() && !coord.claim_collection());
}

#[test]
fn the_floor_takes_only_what_no_target_directory_uses_and_the_cap_takes_more() {
    let f = Fixture::new();
    let now = now_ns();
    let blobs = ["cold", "used", "leased"].map(|name| {
        let blob = f.blob(name);
        f.record(name, None, now, &[blob]);
        blob
    });
    f.target(
        "tree",
        &[("used", Some("used")), ("leased", Some("leased"))],
    );
    let coord = Coord::open(&f.root()).unwrap();
    let mut lease = coord.lease().unwrap();
    lease.hold(&k1("leased")).unwrap();

    f.gc(&["--delete", "--yes"], None);
    assert!(f.has_record("cold"));
    let no_room = [("CHUGUN_STORE_FLOOR_GB", "1000000000")];
    f.gc_with(&["--delete", "--yes"], &no_room, None);
    assert!(!f.has_record("cold") && f.has_record("used"));
    f.gc_with(
        &["--delete", "--yes"],
        &[("CHUGUN_STORE_CAP_GB", "0")],
        trace_log("the_cap_evicts_a_rooted_record_but_never_a_leased_one").as_deref(),
    );
    assert!(!f.has_record("used") && f.has_record("leased"));
    assert_eq!(blobs.map(|b| f.store.contains(&b)), [false, false, true]);
    drop(lease);
}

#[test]
fn a_file_that_is_not_a_record_holds_the_blobs_it_names() {
    let f = Fixture::new();
    let named = f.blob("named");
    let orphan = f.blob("orphan");
    let key = k1("foreign").0.to_hex();
    let dir = f.root().join("actions").join(&key[..2]).join(&key[2..]);
    fs::create_dir_all(&dir).unwrap();
    let file = dir.join("old-shape.json");
    fs::write(
        &file,
        format!("{{\"v\":1,\"kind\":\"older\",\"outputs\":[{{\"blob\":\"{named}\"}}]}}"),
    )
    .unwrap();

    let report = f.gc(&["--delete", "--yes"], None);
    assert!(report.contains("1 files are not records"), "{report}");
    assert!(file.exists() && f.store.contains(&named) && !f.store.contains(&orphan));

    set_age(&file, Duration::from_hours(15 * 24));
    f.gc(&["--delete", "--yes"], None);
    assert!(!file.exists() && !f.store.contains(&named));
}

/// The collector reads the leases before the manifests, and a manifest that is a pipe holds it
/// there. So all that happens until the pipe closes comes after its scan.
#[cfg(unix)]
#[test]
fn what_a_build_uses_after_the_scan_stays() {
    let f = Fixture::new();
    let created = now_ns() - 10 * DAY_NS;
    let blobs = ["cold", "hit", "busy"].map(|name| {
        let blob = f.blob(name);
        f.record(name, None, created, &[blob]);
        age(&f, name, 10);
        blob
    });
    let (found, orphan) = (f.blob("found"), f.blob("orphan"));
    let pipe = f.root().join("targets/pipe");
    fs::create_dir_all(pipe.parent().unwrap()).unwrap();
    assert!(
        Command::new("mkfifo")
            .arg(&pipe)
            .status()
            .unwrap()
            .success()
    );

    let mut collector = f.command(&["--delete", "--yes"]);
    if let Some(log) = trace_log("what_a_build_uses_after_the_scan_stays") {
        collector.env("CHUGUN_TRACE", log);
    }
    let mut collector = collector.spawn().unwrap();
    // The open waits for the collector.
    let hold = File::options().write(true).open(&pipe).unwrap();

    assert_eq!(f.blob("found"), found);
    f.record("new", None, now_ns(), &[found]);
    age(&f, "hit", 0);
    let coord = Coord::open(&f.root()).unwrap();
    let busy = coord.interest(&k1("busy")).unwrap();
    drop(hold);
    assert!(ends(&mut collector, Duration::from_secs(60)));

    assert!(f.has_record("hit") && f.has_record("busy") && f.has_record("new"));
    assert!(!f.has_record("cold"));
    assert_eq!(blobs.map(|b| f.store.contains(&b)), [false, true, true]);
    assert!(f.store.contains(&found) && !f.store.contains(&orphan));
    assert_eq!(f.store.keys_aside().unwrap(), []);
    drop(busy);
}

#[test]
fn a_collection_ends_while_builds_hold_the_store_lock_all_the_time() {
    let f = Fixture::new();
    let orphan = f.blob("orphan");
    let coord = Coord::open(&f.root()).unwrap();
    let build = |name: &str| {
        let mut lease = coord.lease().unwrap();
        lease.hold(&k1(name)).unwrap();
        lease
    };
    let mut earlier = build("earlier");
    let _publishes = coord.gc_shared().unwrap();
    let mut collector = f.command(&["--delete", "--yes"]).spawn().unwrap();
    while f.store.keys_aside().unwrap().is_empty() {
        assert!(!ends(&mut collector, Duration::from_millis(1)));
    }
    assert!(!ends(&mut collector, Duration::from_millis(200)));
    assert!(
        f.store.contains(&orphan),
        "the earlier build can have found the blob"
    );
    // Some build lives at each instant, and none of them lives until the end.
    let ended = (0..6_000).any(|_| {
        earlier = build("later");
        ends(&mut collector, Duration::from_millis(10))
    });
    drop(earlier);
    collector.kill().unwrap();
    assert!(ended);
    assert!(!f.store.contains(&orphan));
}

#[test]
fn a_collection_undoes_what_a_killed_one_left() {
    let f = Fixture::new();
    let (named, orphan) = (f.blob("named"), f.blob("orphan"));
    f.record("app", None, now_ns(), &[named]);
    f.store.set_aside(&named).unwrap();
    f.store.set_aside(&orphan).unwrap();
    f.gc(&["--delete", "--yes"], None);
    assert_eq!(f.store.keys().unwrap(), [named]);
    assert_eq!(f.store.keys_aside().unwrap(), []);
}
