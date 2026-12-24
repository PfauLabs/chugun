use std::ffi::OsString;
use std::fs;
use std::os::unix::ffi::OsStringExt;
use std::path::PathBuf;
use std::process::{Command, ExitCode};

use chugun_action::digest::hash_file;
use serde::Deserialize;

use crate::cache::Cache;
use crate::plan::{self, Inputs};
use crate::runner::Config;
use crate::setup::Setup;

#[derive(Deserialize)]
struct List {
    #[serde(rename = "rust-suites")]
    suites: std::collections::BTreeMap<String, Suite>,
}

#[derive(Deserialize)]
struct Suite {
    #[serde(rename = "binary-path")]
    binary_path: PathBuf,
    testcases: std::collections::BTreeMap<String, Case>,
}

#[derive(Deserialize)]
struct Case {
    ignored: bool,
}

fn host_triple() -> Option<String> {
    let out = Command::new("rustc").arg("-vV").output().ok()?;
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .find_map(|l| l.strip_prefix("host: ").map(str::to_owned))
}

const SELECTING_VALUE: &[&str] = &[
    "-p",
    "--package",
    "--exclude",
    "--features",
    "-F",
    "--manifest-path",
    "--cargo-profile",
    "--profile",
    "--target",
    "--test",
    "--bin",
    "--example",
];
const SELECTING_FLAG: &[&str] = &[
    "--workspace",
    "--all",
    "--all-features",
    "--no-default-features",
    "--release",
    "--lib",
    "--bins",
    "--tests",
    "--examples",
    "--all-targets",
    "--locked",
    "--offline",
    "--frozen",
];

/// The arguments of the run that choose which binaries Cargo builds.
fn selection(args: &[OsString]) -> Vec<OsString> {
    let mut out = Vec::new();
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        let text = arg.to_string_lossy();
        let name = text.split('=').next().unwrap_or("");
        if SELECTING_FLAG.contains(&name) {
            out.push(arg.clone());
        } else if SELECTING_VALUE.contains(&name) {
            out.push(arg.clone());
            if !text.contains('=') {
                out.extend(it.next().cloned());
            }
        }
    }
    out
}

fn digest_text(env: &[(OsString, OsString)]) -> OsString {
    OsString::from_vec(plan::agent_env_digest(&env.to_vec()))
}

/// Binaries that Cargo built and whose every test has a kept success under the current key.
fn answered(cfg: &Config, args: &[OsString]) -> Option<Vec<String>> {
    let out = Command::new("cargo")
        .args(["nextest", "list", "--message-format", "json"])
        .args(selection(args))
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let list: List = serde_json::from_slice(&out.stdout).ok()?;
    let cache = Cache::open(&cfg.store).ok()?;
    let env: Vec<_> = std::env::vars_os().collect();
    let lookups = chugun_fence::ancestry::ancestor_scripts().ok()?;
    let answers = |id: &String, suite: &Suite| -> bool {
        let Some(binary) = fs::canonicalize(&suite.binary_path).ok() else {
            return false;
        };
        let Some(digest) = hash_file(&binary).ok() else {
            return false;
        };
        let Some(index) = cache.index(&digest) else {
            return false;
        };
        let mut child_env: Vec<_> = env
            .iter()
            .filter(|(k, _)| {
                !["CARGO_MANIFEST_DIR", "OUT_DIR", "NEXTEST_BINARY_ID"]
                    .iter()
                    .any(|n| k == n)
            })
            .cloned()
            .collect();
        child_env.push((plan::ENV_DIGEST.into(), digest_text(&env)));
        child_env.push((
            "CARGO_MANIFEST_DIR".into(),
            index.manifest.clone().into_os_string(),
        ));
        child_env.extend(
            index
                .out_dir
                .map(|o| ("OUT_DIR".into(), o.into_os_string())),
        );
        child_env.push(("NEXTEST_BINARY_ID".into(), id.into()));
        let Some(setup) = Setup::derive(&binary, &child_env) else {
            return false;
        };
        let exec_dir = cfg.store.join("exec").join(digest.to_hex());
        let Some(name) = binary.file_name().map(|n| n.to_string_lossy().into_owned()) else {
            return false;
        };
        let temp = cfg.store.join("tmp").join("probe");
        let plan = plan::build(&Inputs {
            setup: &setup,
            env: &child_env,
            binary_digest: *digest.as_bytes(),
            exec_dir: &exec_dir,
            binary_name: &name,
            cwd: &index.manifest,
            args: &[],
            test: "",
            store: &cfg.store,
            temp: &temp,
            lookups: &lookups,
        });
        let Some(plan) = plan else { return false };
        let names: Vec<String> = suite
            .testcases
            .iter()
            .map(|(n, c)| {
                if c.ignored {
                    format!("{n} ignored")
                } else {
                    n.clone()
                }
            })
            .collect();
        cache.set_answers(&plan.binary_key, &names)
    };
    let width = std::thread::available_parallelism().map_or(1, std::num::NonZero::get);
    let mut suites = list.suites.iter();
    let mut skipped = Vec::new();
    loop {
        let batch: Vec<_> = suites.by_ref().take(width).collect();
        if batch.is_empty() {
            return Some(skipped);
        }
        std::thread::scope(|scope| {
            let runs: Vec<_> = batch
                .into_iter()
                .map(|(id, suite)| (id, scope.spawn(|| answers(id, suite))))
                .collect();
            for (id, run) in runs {
                match run.join() {
                    Ok(true) => skipped.push(id.clone()),
                    Ok(false) => {}
                    Err(_) => eprintln!("chugun test: the check of {id} panicked, so it runs"),
                }
            }
        });
    }
}

/// Runs `cargo nextest run` through the test runner, and leaves out each binary that the
/// cache answers as a whole.
pub fn main(args: &[OsString]) -> ExitCode {
    let Some(cfg) = Config::from_env() else {
        eprintln!("chugun test: no store");
        return ExitCode::from(2);
    };
    let Ok(exe) = std::env::current_exe() else {
        return ExitCode::from(2);
    };
    let has_filter = args.iter().any(|a| a == "-E" || a == "--filterset");
    let skipped = if cfg.publish && !has_filter {
        answered(&cfg, args).unwrap_or_default()
    } else {
        Vec::new()
    };
    for id in &skipped {
        eprintln!("chugun: {id}: every test answered from the cache");
    }
    let process_env: Vec<_> = std::env::vars_os().collect();
    let mut cmd = Command::new("cargo");
    cmd.args(["nextest", "run"]).args(args);
    cmd.env(plan::ENV_DIGEST, digest_text(&process_env));
    if !skipped.is_empty() {
        let ids: Vec<String> = skipped.iter().map(|i| format!("binary_id(={i})")).collect();
        cmd.arg("-E").arg(format!("not ({})", ids.join(" | ")));
        cmd.arg("--no-tests=pass");
    }
    if let Some(triple) = host_triple() {
        let name = format!(
            "CARGO_TARGET_{}_RUNNER",
            triple.to_uppercase().replace('-', "_")
        );
        cmd.env(name, format!("{} test-runner", exe.display()));
    }
    match cmd.status() {
        Ok(status) => ExitCode::from(u8::try_from(status.code().unwrap_or(1) & 0xff).unwrap_or(1)),
        Err(e) => {
            eprintln!("chugun test: cargo nextest: {e}");
            ExitCode::from(2)
        }
    }
}
