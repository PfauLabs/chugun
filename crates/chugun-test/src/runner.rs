use std::ffi::OsString;
use std::fs;
use std::io::Write;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::sync::atomic::{AtomicU64, Ordering};

use chugun_action::coord::Coord;
use chugun_action::digest::hash_file;
use chugun_fence::exec::{ExecClone, clone_binary};
use chugun_fence::{Options, Outcome, Spawn, run};

use crate::cache::{Answer, Cache, Index, Kind, Mark, RETRY_EVERY, Verdict};
use crate::env::{self, Env};
use crate::normal::normalize;
use crate::plan::{self, Inputs, Plan};
use crate::policy::{Confirm, Facts, may_publish};
use crate::setup::Setup;

static TEMP: AtomicU64 = AtomicU64::new(0);

pub(crate) struct Config {
    pub store: PathBuf,
    pub publish: bool,
    pub audit: bool,
    pub rerun: bool,
}

impl Config {
    /// Publication is off unless `CHUGUN_TEST_PUBLISH=1`.
    #[must_use]
    pub fn from_env() -> Option<Self> {
        let on = |name: &str| std::env::var(name).is_ok_and(|v| v == "1");
        let store = fs::canonicalize(chugun_action::services::store_root().ok()?).ok()?;
        Some(Self {
            store,
            publish: on("CHUGUN_TEST_PUBLISH"),
            audit: on("CHUGUN_AUDIT") || on("CHUGUN_TEST_AUDIT"),
            rerun: on("CHUGUN_TEST_RERUN"),
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Mode {
    List,
    Test { name: String, ignored: bool },
    Plain,
}

#[must_use]
pub(crate) fn classify(args: &[OsString]) -> Mode {
    let text: Vec<&str> = args.iter().filter_map(|a| a.to_str()).collect();
    if text.len() != args.len() {
        return Mode::Plain;
    }
    if text.contains(&"--list") {
        return Mode::List;
    }
    let Some(at) = text.iter().position(|a| *a == "--exact") else {
        return Mode::Plain;
    };
    let Some(name) = text.get(at + 1) else {
        return Mode::Plain;
    };
    let ignored = text.contains(&"--ignored");
    let known = |a: &&str| ["--exact", "--nocapture", "--ignored"].contains(a) || a == name;
    if text.iter().all(known) && text.contains(&"--nocapture") {
        Mode::Test {
            name: (*name).to_owned(),
            ignored,
        }
    } else {
        Mode::Plain
    }
}

struct Invocation {
    binary: PathBuf,
    args: Vec<OsString>,
    mode: Mode,
    env: Env,
}

struct Temp(PathBuf);

impl Temp {
    fn new(store: &Path) -> Option<Self> {
        let dir = store.join("tmp").join(format!(
            "run-{}-{}",
            std::process::id(),
            TEMP.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).ok()?;
        Some(Self(fs::canonicalize(dir).ok()?))
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub fn main(args: &[OsString]) -> ExitCode {
    let Some((binary, rest)) = args.split_first() else {
        eprintln!("chugun test-runner: no binary");
        return ExitCode::from(2);
    };
    let inv = Invocation {
        binary: PathBuf::from(binary),
        args: rest.to_vec(),
        mode: classify(rest),
        env: std::env::vars_os().collect(),
    };
    let cfg = Config::from_env().filter(|c| c.publish && inv.mode != Mode::Plain);
    let code = cfg
        .and_then(|cfg| cached(&cfg, &inv))
        .unwrap_or_else(|| exec_plain(&inv));
    ExitCode::from(u8::try_from(code & 0xff).unwrap_or(1))
}

fn exec_plain(inv: &Invocation) -> i32 {
    let err = Command::new(&inv.binary).args(&inv.args).exec();
    eprintln!("chugun test-runner: {}: {err}", inv.binary.display());
    127
}

fn emit(stdout: &[u8], stderr: &[u8]) {
    let _ = std::io::stdout().write_all(stdout);
    let _ = std::io::stderr().write_all(stderr);
}

fn plain_run(inv: &Invocation, cwd: &Path, store: &Path) -> Option<(i32, Vec<u8>, Vec<u8>)> {
    let temp = Temp::new(store)?;
    let env = env::plain(&inv.env, &temp.0);
    let out = run(&Spawn {
        profile: None,
        rules: None,
        program: &inv.binary,
        args: &inv.args,
        env: &env,
        cwd,
    })
    .ok()?;
    match out {
        Outcome::Exited {
            code,
            stdout,
            stderr,
        } => Some((code, stdout, stderr)),
        _ => None,
    }
}

fn plain_emit(inv: &Invocation, cwd: &Path, store: &Path) -> i32 {
    match plain_run(inv, cwd, store) {
        Some((code, out, err)) => {
            emit(&out, &err);
            code
        }
        None => exec_plain(inv),
    }
}

struct Context<'a> {
    cfg: &'a Config,
    inv: &'a Invocation,
    cwd: &'a Path,
    cache: &'a Cache,
    setup: &'a Setup,
    clone: &'a ExecClone,
    plan: &'a Plan,
    kind: Kind,
    test: String,
}

fn cached(cfg: &Config, inv: &Invocation) -> Option<i32> {
    let cwd = std::env::current_dir().ok()?;
    let binary = fs::canonicalize(&inv.binary).ok()?;
    let inv = Invocation {
        binary,
        args: inv.args.clone(),
        mode: inv.mode.clone(),
        env: inv.env.clone(),
    };
    let cache = Cache::open(&cfg.store).ok()?;
    let coord = Coord::open(&cfg.store).ok()?;
    let setup = Setup::derive(&inv.binary, &inv.env)?;
    let digest = hash_file(&inv.binary).ok()?;
    let (kind, test, member) = match &inv.mode {
        Mode::List => (Kind::List, String::new(), String::new()),
        Mode::Test { name, ignored } => {
            if let Some(mut mark) = cache.mark(&setup.binary_id, name) {
                mark.skips += 1;
                let retry = mark.skips % RETRY_EVERY == 0;
                cache.save_mark(&mark).ok()?;
                if !retry {
                    return Some(plain_emit(&inv, &cwd, &cfg.store));
                }
            }
            let member = if *ignored {
                format!("{name} ignored")
            } else {
                name.clone()
            };
            (Kind::Result, name.clone(), member)
        }
        Mode::Plain => return None,
    };
    let guard = coord.gc_shared().ok()?;
    let clone = clone_binary(&cfg.store, &inv.binary).ok()?;
    if clone.digest != *digest.as_bytes() {
        return None;
    }
    let mut lease = coord.lease().ok()?;
    lease.hold_path(&clone.dir).ok()?;
    drop(guard);
    let temp = Temp::new(&cfg.store)?;
    let plan = plan::build(&Inputs {
        setup: &setup,
        env: &inv.env,
        binary_digest: clone.digest,
        exec_dir: &clone.dir,
        binary_name: &clone.name,
        cwd: &cwd,
        args: &inv.args,
        test: &test,
        store: &cfg.store,
        temp: &temp.0,
        lookups: &chugun_fence::ancestry::ancestor_scripts().ok()?,
    })?;
    let cx = Context {
        cfg,
        inv: &inv,
        cwd: &cwd,
        cache: &cache,
        setup: &setup,
        clone: &clone,
        plan: &plan,
        kind,
        test,
    };
    let index = Index {
        binary_id: setup.binary_id.clone(),
        manifest: setup.manifest.clone(),
        out_dir: setup.out_dir.clone(),
        lists: vec![args_text(&inv.args)],
    };
    let hit = if cfg.rerun {
        None
    } else {
        cache.get(kind, &plan.key)
    };
    let code = match hit {
        Some(hit) => replay(&cx, &hit),
        None => miss(&cx)?,
    };
    if matches!(kind, Kind::Result) {
        let answered = cache.get(kind, &plan.key).is_some();
        if answered {
            // Best effort: without the member the binary runs its tests again.
            let _ = cache.add_member(&plan.binary_key, &member, &plan.key);
        }
    }
    if cache.get(kind, &plan.key).is_some()
        && let Err(e) = cache.save_index(&digest, &index)
    {
        eprintln!("chugun test-runner: the list of this binary is not kept: {e}");
    }
    drop(lease);
    Some(code)
}

fn args_text(args: &[OsString]) -> Vec<String> {
    args.iter()
        .map(|a| String::from_utf8_lossy(a.as_bytes()).into_owned())
        .collect()
}

fn replay(cx: &Context<'_>, hit: &Answer) -> i32 {
    if cx.cfg.audit
        && matches!(cx.kind, Kind::Result)
        && let Some(code) = audit(cx, hit)
    {
        return code;
    }
    emit(&hit.stdout, &hit.stderr);
    if matches!(cx.kind, Kind::Result) && hit.verdict != Verdict::Success {
        let age = cx.cache.age_secs(cx.kind, &cx.plan.key).unwrap_or(0);
        eprintln!("chugun: cached failure from {age}s ago; set CHUGUN_TEST_RERUN=1 to run it");
    }
    hit.verdict.exit()
}

fn same(a: &Answer, code: i32, stdout: &[u8], stderr: &[u8]) -> bool {
    a.verdict.exit() == code
        && normalize(&a.stdout) == normalize(stdout)
        && normalize(&a.stderr) == normalize(stderr)
}

fn audit(cx: &Context<'_>, hit: &Answer) -> Option<i32> {
    let (code, stdout, stderr) = plain_run(cx.inv, cx.cwd, &cx.cfg.store)?;
    if same(hit, code, &stdout, &stderr) {
        return None;
    }
    drop_result(cx);
    cx.cache.log(
        "audit.log",
        &format!(
            "mismatch {} {} {}",
            cx.setup.binary_id, cx.test, cx.plan.key
        ),
    );
    cx.cache.log("events.log", "audit-mismatch");
    eprintln!(
        "chugun: audit mismatch for {}; the record is removed",
        cx.test
    );
    emit(&stdout, &stderr);
    Some(code)
}

fn fenced(cx: &Context<'_>, options: Options) -> Option<Outcome> {
    let temp = Temp::new(&cx.cfg.store)?;
    let mut grants = cx.plan.grants.clone();
    grants.temp = Some(temp.0.clone());
    let profile = grants.render(options).ok()?;
    let rules = grants.rules(options);
    let env = env::fenced(&cx.plan.fenced_env, &temp.0, &cx.plan.grants.images);

    run(&Spawn {
        profile: Some(&profile.text),
        rules: Some(&rules),
        program: &cx.clone.path(),
        args: &cx.inv.args,
        env: &env,
        cwd: cx.cwd,
    })
    .ok()
}

fn kill_class(cx: &Context<'_>) -> &'static str {
    let survives = |options| fenced(cx, options).is_some_and(|o| o != Outcome::Killed);
    let relaxed = |fork: bool, existence: bool| Options {
        deny_fork: !fork,
        deny_existence: !existence,
        listing: false,
    };
    if survives(relaxed(true, false)) {
        "fork"
    } else if survives(relaxed(false, true)) {
        "file-test-existence"
    } else if survives(relaxed(true, true)) {
        "fork"
    } else {
        "other"
    }
}

fn miss(cx: &Context<'_>) -> Option<i32> {
    let mut outcome = fenced(cx, Options::default())?;
    if outcome == Outcome::Killed {
        cx.cache.log("events.log", "fence-retry");
        outcome = fenced(cx, Options::default())?;
    }
    match outcome {
        Outcome::Unavailable(why) => {
            cx.cache.log("events.log", "fence-unavailable");
            eprintln!("chugun: fence unavailable: {}", why.trim());
            Some(plain_emit(cx.inv, cx.cwd, &cx.cfg.store))
        }
        Outcome::Killed => {
            let class = if matches!(cx.kind, Kind::List) {
                "list"
            } else {
                kill_class(cx)
            };
            cx.cache.log("events.log", &format!("fence-killed:{class}"));
            eprintln!(
                "chugun: fence killed {} ({class}); running it plain",
                cx.test
            );
            if matches!(cx.kind, Kind::Result) {
                mark(cx, class);
            }
            Some(plain_emit(cx.inv, cx.cwd, &cx.cfg.store))
        }
        Outcome::Exited {
            code,
            stdout,
            stderr,
        } => Some(finish(cx, code, stdout, stderr)),
    }
}

/// Drops a result that a later run contradicts. A result that stays would replay, so the log
/// names the fault.
fn drop_result(cx: &Context<'_>) {
    if let Err(e) = cx.cache.remove(cx.kind, &cx.plan.key) {
        cx.cache.log("events.log", &format!("remove-failed {e}"));
        eprintln!("chugun test-runner: cannot drop a stale result: {e}");
    }
}

fn mark(cx: &Context<'_>, class: &str) {
    let mut m = cx
        .cache
        .mark(&cx.setup.binary_id, &cx.test)
        .unwrap_or_else(|| Mark {
            binary_id: cx.setup.binary_id.clone(),
            test: cx.test.clone(),
            ..Mark::default()
        });
    if !m.classes.iter().any(|c| c == class) {
        m.classes.push(class.to_owned());
    }
    m.skips = 0;
    // Best effort: without the mark the next run tries the fence again.
    let _ = cx.cache.save_mark(&m);
}

fn finish(cx: &Context<'_>, code: i32, stdout: Vec<u8>, stderr: Vec<u8>) -> i32 {
    let mut facts = Facts::clean();
    facts.switch_on = cx.cfg.publish;
    facts.attempt = std::env::var("NEXTEST_ATTEMPT")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(1);
    let (shown, answer) = if code == 0 {
        (
            code,
            Answer {
                verdict: Verdict::Success,
                stdout,
                stderr,
            },
        )
    } else {
        match plain_run(cx.inv, cx.cwd, &cx.cfg.store) {
            Some((pcode, pout, perr)) => {
                let fenced_answer = Answer {
                    verdict: Verdict::from_exit(code),
                    stdout,
                    stderr,
                };
                if !same(&fenced_answer, pcode, &pout, &perr) {
                    facts.confirm = Confirm::Unconfirmed;
                    cx.cache.log("events.log", "contract-mismatch");
                    mark(cx, "contract");
                }
                (
                    pcode,
                    Answer {
                        verdict: Verdict::from_exit(pcode),
                        stdout: pout,
                        stderr: perr,
                    },
                )
            }
            None => {
                return exec_plain(cx.inv);
            }
        }
    };
    emit(&answer.stdout, &answer.stderr);
    let trees: Vec<PathBuf> = cx.plan.roots.iter().map(|(p, _)| p.clone()).collect();
    facts.inputs_moved = plan::root_digests(cx.setup, &trees, &[]).as_ref() != Some(&cx.plan.roots);
    if let Some(old) = cx.cache.get(cx.kind, &cx.plan.key)
        && old.verdict != answer.verdict
    {
        facts.confirm = Confirm::Flaky;
        drop_result(cx);
        cx.cache.log("events.log", "flaky");
    }
    if may_publish(facts).is_ok() {
        publish(cx, &answer);
    }
    shown
}

fn publish(cx: &Context<'_>, answer: &Answer) {
    let Ok(coord) = Coord::open(&cx.cfg.store) else {
        return;
    };
    let Ok(_guard) = coord.gc_shared() else {
        return;
    };
    if cx.cache.put(cx.kind, &cx.plan.key, answer).is_ok() {
        cx.cache.log("events.log", "publish");
        if matches!(cx.kind, Kind::Result) && answer.verdict == Verdict::Success {
            cx.cache.clear_mark(&cx.setup.binary_id, &cx.test);
        }
    }
}
