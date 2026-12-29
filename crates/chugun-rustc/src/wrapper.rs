use std::collections::BTreeSet;
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::{self, Read as _};
use std::panic::{self, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};

use chugun_action::coord::stats::{Stat, Stats};
use chugun_action::coord::{self, Coord, Lease, Owner, Resolved};
use chugun_action::digest::{Digest, K1, K2};
use chugun_action::error::{AtStage, Context, Error, Result, Stage};
use chugun_action::failopen::{Outcome, Status, drive};
use chugun_action::fallback::Fallback;
use chugun_action::hit::{self, Lookup, Probe};
use chugun_action::log::{Event, Log};
use chugun_action::record::{Record, SpecId};
use chugun_action::roots::{RootName, Roots, absolute};
use chugun_action::run::{self, Attend};
use chugun_action::services::{Services, store_root};
use chugun_action::snapshot::{Answer, Batch, Nanos, Snapshot};
use chugun_action::worktree::Manifests;
use chugun_store::os::{self, Offspring};
use chugun_watch::{Access, Watch};

use crate::allowlist::Allowlist;
use crate::args::{self, Emit, UnitKind};
use crate::clippy;
use crate::depinfo::{self, expand_template};
use crate::gather::{self, Gather, Gathered};
use crate::incremental::State;
use crate::key::{self, DriverKey, DriverKind};
use crate::lineage::{Dependency, Lineage};
use crate::link::{self, LinkInput, Linkers, msvc};
use crate::link_report::Scratch;
use crate::macros::observe;
use crate::manifest;
use crate::members;
use crate::path_mode::{CwdRemap, PathMode};
use crate::policy::RustcPolicy;
use crate::publish::{self, Miss, Published, Unpublished};
use crate::sandbox;
use crate::session::{self, Session, target_root};
use crate::spool::{self, Outcome as SpoolOutcome};
use crate::toolchain::{Channel, Toolchain};
use crate::workspace;

/// True when Cargo invoked us as `RUSTC_WRAPPER`: the first argument is a rustc path,
/// or a workspace wrapper followed by a rustc path.
#[must_use]
pub fn is_wrapper_invocation(args: &[OsString]) -> bool {
    let rustc_like = |a: Option<&OsString>| {
        a.and_then(|a| Path::new(a).file_name())
            .and_then(OsStr::to_str)
            .is_some_and(|n| n.starts_with("rustc"))
    };
    rustc_like(args.first()) || (args.len() > 1 && rustc_like(args.get(1)))
}

/// Entry point as `RUSTC_WRAPPER`. `args[0]` is the rustc path.
pub fn main(args: &[OsString]) -> ExitCode {
    let args = args::plain_frontend(args);
    let Some(mut call) = Call::split(&args) else {
        eprintln!("chugun: no rustc in the arguments of the wrapper");
        return ExitCode::from(2);
    };
    let engaged = engage_driver(&call);
    if let Some((script, unsure)) = &engaged {
        call.driver = Some(script);
        call.unsure = *unsure;
    }
    let plain = proc_macro_args(call.rustc, call.rest).unwrap_or_else(|| call.rest.to_vec());
    let mut exec_args: Vec<OsString> = call
        .driver
        .map(|_| call.rustc.clone())
        .into_iter()
        .collect();
    exec_args.extend(plain);
    drive(
        &crate_label(call.rest),
        call.driver.unwrap_or(call.rustc),
        &exec_args,
        || attempt(&call),
    )
}

/// One wrapper call. A workspace wrapper such as clippy-driver sits between chugun and rustc
/// and takes the rustc path as its first argument.
struct Call<'a> {
    driver: Option<&'a OsString>,
    rustc: &'a OsString,
    rest: &'a [OsString],
    /// The project asked chugun to run the driver, and Cargo did not say if the unit needs it.
    unsure: bool,
}

impl<'a> Call<'a> {
    fn split(args: &'a [OsString]) -> Option<Self> {
        let is_rustc = |a: &OsString| {
            file_name_starts_with(a, "rustc") && Path::new(a).extension().is_none_or(|e| e != "rs")
        };
        let (driver, rustc, rest) = match args {
            [driver, rustc, rest @ ..] if is_rustc(rustc) => (Some(driver), rustc, rest),
            [rustc, rest @ ..] if file_name_starts_with(rustc, "rustc") => (None, rustc, rest),
            [driver, rustc, rest @ ..] => (Some(driver), rustc, rest),
            _ => return None,
        };
        Some(Self {
            driver,
            rustc,
            rest,
            unsure: false,
        })
    }
}

/// With `mode = "chugun-runs-driver"`, Cargo passes no workspace wrapper and chugun runs the
/// script in its place for each workspace member. A unit whose membership Cargo cannot
/// state runs with the driver and never caches.
fn engage_driver(call: &Call<'_>) -> Option<(OsString, bool)> {
    if call.driver.is_some() || !call.rest.iter().any(|a| a == "--crate-name") {
        return None;
    }
    let cwd = std::env::current_dir().ok()?;
    let script = workspace::chugun_runs(&cwd).ok().flatten()?;
    let manifest_dir = std::env::var_os("CARGO_MANIFEST_DIR").map(PathBuf::from);
    let answers = store_root().ok().map(|store| store.join("answers"));
    let membership = manifest_dir.map_or(members::Membership::Unknown, |dir| {
        members::of(&dir, &cwd, cargo_home().as_deref(), answers.as_deref())
    });
    match membership {
        members::Membership::NotMember => None,
        members::Membership::Member => Some((script.into_os_string(), false)),
        members::Membership::Unknown => Some((script.into_os_string(), true)),
    }
}

fn file_name_starts_with(path: &OsString, prefix: &str) -> bool {
    Path::new(path)
        .file_name()
        .and_then(OsStr::to_str)
        .is_some_and(|n| n.starts_with(prefix))
}

/// The arguments of a proc-macro compile that chugun does not cache. Libraries that load the
/// dylib key on its digest, so it gets the same flags as a cached one.
fn proc_macro_args(rustc: &OsString, rest: &[OsString]) -> Option<Vec<OsString>> {
    let call = args::proc_macro_call(rest)?;
    let services = Services::open().ok()?;
    let toolchain = Toolchain::probe(rustc, &crate_label(rest), &services.probe_dir()).ok()?;
    let cwd = std::env::current_dir().ok()?;
    let cargo_home = cargo_home();
    let mode = PathMode::choose(&call.opts, &call.input, &cwd, cargo_home.as_deref());
    let out_dir = absolute(&cwd, &call.out_dir);
    let mut spellings = vec![cwd.clone()];
    spellings.extend(pwd_alias(&cwd));
    let target = target_root(&out_dir);
    let mut flags = mode.flags(&spellings, target.as_deref());
    if Linkers::of(&toolchain.host) == Some(Linkers::Ld64) {
        let file = call.file_name()?;
        flags.extend(macro_link_flags(
            target.as_deref().unwrap_or(&out_dir),
            &file,
        ));
    }
    flags.extend(rest.iter().cloned());
    Some(flags)
}

fn crate_label(rest: &[OsString]) -> String {
    rest.array_windows()
        .find(|[flag, _]| flag == "--crate-name")
        .map_or_else(
            || "-".into(),
            |[_, name]| name.to_string_lossy().into_owned(),
        )
}

fn internal(stage: Stage) -> impl Fn(Error) -> Fallback {
    move |e| Fallback::Internal(e.at(stage))
}

fn attempt(call: &Call<'_>) -> std::result::Result<Outcome, Fallback> {
    let (rustc, rest) = (call.rustc, call.rest);
    refuse_call(call)?;
    let unit = args::classify(rest)?;
    let services = Services::open().map_err(internal(Stage::Setup))?;
    let toolchain = Toolchain::probe(rustc, &unit.crate_name.to_string(), &services.probe_dir())
        .map_err(internal(Stage::Setup))?;
    let cwd = working_directory()?;
    let cargo_home = cargo_home();
    let out_dir = absolute(&cwd, &unit.out_dir);
    let path_mode = PathMode::choose(&unit.opts, &unit.input, &cwd, cargo_home.as_deref());
    let setup = driver_setup(call, &toolchain, &unit, &services, &cwd)?;
    let driver_binary = setup.declared.as_ref().map(|d| d.binary.as_path());
    let roots = build_roots(
        &cwd,
        (&out_dir, unit.target.as_deref()),
        &toolchain.sysroot,
        path_mode,
        (cargo_home.as_deref(), driver_binary),
    );
    link::check_static_libraries(&unit, &cwd)?;
    let link = link_input(&unit, &toolchain, &cwd, &out_dir, &services)?;
    let allowlist = Allowlist::load(&cwd, cargo_home.clone()).map_err(internal(Stage::Setup))?;
    let cwd_remap = cwd_remap(&unit, &toolchain, path_mode, (&cwd, &out_dir));
    let (gathered, mut batch) = gather::gather(&Gather {
        unit: &unit,
        toolchain: &toolchain,
        roots: &roots,
        services: &services,
        allowlist: &allowlist,
        cwd: &cwd,
        path_mode,
        cwd_remap: cwd_remap.as_ref(),
        link: link.as_ref(),
        driver: setup.key,
    })
    .map_err(internal(Stage::Key))?;
    key::check_policy(&gathered.input)?;
    let k1 = key::derive(&gathered.input);
    let mut session = Session {
        services: &services,
        unit: &unit,
        roots: &roots,
        toolchain: &toolchain,
        cwd: &cwd,
        cargo_home: cargo_home.as_deref(),
        out_dir,
        path_mode,
        cwd_remap: cwd_remap.as_ref(),
        incremental: State::of(&unit, &cwd),
        sidecar: setup.declared.as_ref().and_then(|d| d.sidecar.as_deref()),
    };
    let coord = Coord::open(&services.root).map_err(internal(Stage::Setup))?;
    let stats = Stats::new(&services.root);
    let priority = coord::Priority::from_env();
    forget_state(&mut session, priority);
    let reserve = coord::reserve(&coord, priority).map_err(internal(Stage::Setup))?;
    let _lease = take_lease(&coord, &k1).map_err(internal(Stage::Setup))?;
    let _interest = coord.interest(&k1).map_err(internal(Stage::Setup))?;
    let mut audited = None;
    let flight = if audit_enabled() {
        audited = with_lookup(&session, |l| hit::find(l, &k1, &mut batch));
        batch.save();
        None
    } else {
        let flight = coord.flight(&k1).map_err(internal(Stage::Setup))?;
        let mut used = None;
        let mut lookup = || look_up(&session, &k1, &mut batch, &mut used);
        let resolved = coord::resolve(flight, &stats, &mut lookup).map_err(Fallback::Internal)?;
        batch.save();
        match resolved {
            Resolved::Hit => {
                stats.add(Stat::Hit);
                report_hit(&session, rest, &k1, &gathered.known_files);
                root_unit(&session, &coord, used.as_ref());
                return Ok(Outcome::Done(Status(0)));
            }
            Resolved::Compile(owner) => Some(owner),
        }
    };
    let slot = coord::admit(&coord, &stats, reserve).map_err(internal(Stage::Setup))?;
    let prepared = Prepared {
        coord: &coord,
        owner: flight.as_ref(),
        slot: &slot,
        audited,
        k1,
        allowlist: &allowlist,
        gathered,
        link: link.as_ref(),
        driver: call.driver,
        clippy_conf: setup.clippy_conf,
        workspace_driver: setup.declared.is_some(),
    };
    stats.add(Stat::Miss);
    let outcome = run_and_publish(&session, rustc, rest, &prepared).map_err(internal(Stage::Setup));
    release(slot, flight);
    outcome
}

/// True for a hit. `used` then names the record.
fn look_up(s: &Session<'_>, k1: &K1, batch: &mut Batch<'_>, used: &mut Option<K2>) -> Result<bool> {
    let probe = with_lookup(s, |l| hit::try_hit(l, k1, batch).at(Stage::Lookup))?;
    if let Probe::Hit(record) = probe {
        *used = Some(record);
    }
    Ok(probe != Probe::Miss)
}

fn working_directory() -> std::result::Result<PathBuf, Fallback> {
    std::env::current_dir()
        .context("current directory")
        .map_err(internal(Stage::Setup))
}

fn report_hit(s: &Session<'_>, rest: &[OsString], k1: &K1, known: &[(PathBuf, Digest)]) {
    if let Some(state) = &s.incremental {
        s.note("mark the unit as delivered", state.mark_delivered());
    }
    if s.unit.kind == UnitKind::ProcMacro {
        let dylib = s.out_dir.join(s.unit.link_name());
        if let Answer::Have(digest) = s.services.digests.answer(&dylib) {
            publish::attach_lineage(s, &dylib, &digest);
        }
    }
    record_call(s, rest, k1, known, SpoolOutcome::Hit, Some(0), b"");
    let label = s.unit.crate_name.to_string();
    s.services.log().event(Event::Hit, &label, k1);
}

fn take_lease(coord: &Coord, k1: &K1) -> Result<Lease> {
    let _store = coord.gc_shared()?;
    let mut lease = coord.lease()?;
    lease.hold(k1)?;
    Ok(lease)
}

/// The target directory holds `record` from now on, and no longer the record that the unit came
/// from before. The lease of this call holds the key until the line is written.
fn root_unit(s: &Session<'_>, coord: &Coord, record: Option<&K2>) {
    let dep_info = s.out_dir.join(publish::dep_info_name(s));
    let written = coord
        .gc_shared()
        .and_then(|_store| Manifests::new(&s.services.root).record(&dep_info, record));
    s.note("hold the record for this target directory", written);
}

/// Starts the collection and the compression in the background when the last ones are old. A
/// compile makes the store or the target directory larger, so each compile asks.
fn start_collection(coord: &Coord, log: &Log) {
    if !coord.claim_collection() {
        return;
    }
    let started = std::env::current_exe().and_then(|chugun| {
        let mut command = Command::new(chugun);
        command.args(["gc", "--auto"]).stdin(Stdio::null());
        command.stdout(Stdio::null()).stderr(Stdio::null());
        os::detach(&mut command).spawn()
    });
    if let Err(e) = started {
        log.event(Event::Collected, "gc", &format_args!("not started: {e}"));
    }
}

/// The slot goes first, then the flight lock with the live lock.
fn release(slot: coord::Admitted, flight: Option<Owner>) {
    drop(slot);
    drop(flight);
    coord::trace::event(format_args!("release"));
}

struct Prepared<'a> {
    coord: &'a Coord,
    owner: Option<&'a Owner>,
    slot: &'a coord::Admitted,
    audited: Option<Record>,
    k1: chugun_action::digest::K1,
    allowlist: &'a Allowlist,
    gathered: Gathered,
    link: Option<&'a LinkInput>,
    driver: Option<&'a OsString>,
    clippy_conf: Option<Digest>,
    workspace_driver: bool,
}

/// Flags that the wrapper adds to a compile. They sit before the caller flags.
fn injected_args(s: &Session<'_>) -> Vec<OsString> {
    let target = s.roots.root(&RootName::new(session::TARGET));
    let mut flags = if let Some(remap) = s.cwd_remap {
        remap.flags().to_vec()
    } else {
        let mut spellings = vec![s.cwd.to_path_buf()];
        spellings.extend(pwd_alias(s.cwd));
        s.path_mode.flags(&spellings, target)
    };
    // Only the linker of macOS writes these paths.
    let target = target.filter(|_| Linkers::of(&s.toolchain.host) == Some(Linkers::Ld64));
    match (s.unit.kind, target) {
        (UnitKind::Executable { .. }, Some(target)) => flags.push(oso_prefix(target)),
        (UnitKind::ProcMacro, Some(target)) => {
            flags.extend(macro_link_flags(target, &s.unit.link_name()));
        }
        _ => {}
    }
    flags
}

fn cwd_remap(
    unit: &args::Unit,
    toolchain: &Toolchain,
    path_mode: PathMode,
    (cwd, out_dir): (&Path, &Path),
) -> Option<CwdRemap> {
    if path_mode != PathMode::Remapped || !toolchain.shares_incremental_state() {
        return None;
    }
    let (alias, target) = (pwd_alias(cwd), target_root(out_dir)?);
    CwdRemap::choose(unit, (cwd, alias.as_deref()), &target)
}

/// The arguments of the compile after the path of rustc.
fn compile_args(s: &Session<'_>, rest: &[OsString], report: Option<OsString>) -> Vec<OsString> {
    let mut args = injected_args(s);
    args.extend(report);
    args.extend(
        s.portable_out_dir()
            .map_or_else(|| rest.to_vec(), |dir| args::with_out_dir(rest, dir)),
    );
    args.extend(added_binary_dep_flag(s));
    args.extend(s.incremental.as_ref().map(State::flag));
    args
}

/// The directory of a pre-run is private, and chugun publishes no result that comes from state. So
/// a pre-run with state would help nobody.
fn forget_state(s: &mut Session<'_>, priority: coord::Priority) {
    if priority == coord::Priority::Speculative
        && let Some(forgotten) = s.incremental.as_mut().map(State::forget)
    {
        s.note("remove the state of a pre-run", forgotten);
    }
}

/// Starts an edited unit from the state of another worktree. Without one, the compile starts from
/// nothing, as it would without this step.
fn seed_state(s: &Session<'_>, state: &State) {
    let portable = s.portable_out_dir().is_some();
    if !portable {
        s.note("mark the incremental state", state.mark_portable(false));
    }
    let off = std::env::var_os("CHUGUN_SEED").is_some_and(|v| v == "off");
    let Some(dir) = state.unseeded().filter(|_| portable && !off) else {
        return;
    };
    let step = "start from the state of another worktree";
    let others = match Manifests::new(&s.services.root).counterparts(dir) {
        Ok(others) => others,
        Err(e) => return s.note(step, Err(e)),
    };
    if let Some(from) = state.seed(others, &|e| s.note(step, Err(e))) {
        let label = s.unit.crate_name.to_string();
        let detail = format_args!("from {}", from.display());
        s.services.log().event(Event::Seeded, &label, &detail);
    }
}

/// Runs a compile with the state of the unit. rustc ends with 0 or 1 unless it broke. After a
/// break, the state of another worktree goes and rustc starts again from nothing, but not when
/// Cargo already read the notice of the metadata: its dependents then use the first file.
fn run_with_state(
    s: &Session<'_>,
    may_seed: bool,
    compile: &mut dyn FnMut(&run::Env) -> Result<run::Run>,
) -> Result<run::Run> {
    let Some(state) = s.incremental.as_ref() else {
        return compile(&[]);
    };
    s.note("remove an unfinished copy of a state", state.clean());
    if may_seed {
        seed_state(s, state);
    }
    let borrowed = state.is_borrowed();
    // A break here is no bug of rustc, so it writes no report into the worktree.
    let no_report = [("RUSTC_ICE".into(), "0".into())];
    let mut run = compile(if borrowed { &no_report } else { &[] })?;
    if borrowed && !matches!(run.code, Some(0 | 1)) {
        let code = run.code.map_or("a signal".to_owned(), |c| c.to_string());
        let broke = format!("rustc ended with {code}");
        s.note("use the state of another worktree", Err(broke));
        s.note("drop the incremental state", state.drop_sessions());
        let text = run.stderr.as_deref().unwrap_or_default();
        if !text.split(|b| *b == b'\n').any(is_metadata_notice) {
            run = compile(&[])?;
        }
    }
    if run.code == Some(0) {
        s.note("mark the incremental state", state.mark_own());
    }
    if let Some(dir) = s.portable_out_dir() {
        let full = |text: Vec<u8>| depinfo::with_full_out_dir(&text, dir, &s.out_dir);
        run.stderr = run.stderr.map(full);
        if run.code == Some(0) {
            s.note("mark the incremental state", state.mark_portable(true));
        }
    }
    Ok(run)
}

/// The linker writes the output path into a dylib as its install name and the path of each
/// object into the debug map. Without these flags, the same macro differs between worktrees.
/// rustc loads a macro by path, so the install name has no other use.
fn macro_link_flags(target: &Path, file: &str) -> [OsString; 2] {
    [
        oso_prefix(target),
        format!("-Clink-arg=-Wl,-install_name,@rpath/{file}").into(),
    ]
}

/// The debug map of an executable names each object by path. Without the prefix, the map
/// holds the target directory, and the same executable differs between worktrees.
fn oso_prefix(target: &Path) -> OsString {
    let mut flag = OsString::from("-Clink-arg=-Wl,-oso_prefix,");
    flag.push(target.join(""));
    flag
}

#[derive(Default)]
struct DriverSetup {
    key: Option<DriverKey>,
    clippy_conf: Option<Digest>,
    declared: Option<workspace::Declared>,
}

fn driver_setup(
    call: &Call<'_>,
    toolchain: &Toolchain,
    unit: &args::Unit,
    services: &Services,
    cwd: &Path,
) -> std::result::Result<DriverSetup, Fallback> {
    let Some(driver) = call.driver else {
        return Ok(DriverSetup::default());
    };
    if !file_name_starts_with(driver, "clippy-driver") {
        return declared_setup(Path::new(driver), cwd, services);
    }
    let identity = clippy_identity(driver, toolchain, unit, services)?;
    let conf =
        clippy::conf_digest(&clippy::start_dir(cwd), &services.digests).ok_or_else(|| {
            Fallback::Internal(
                Error::new("a clippy configuration candidate cannot be read").at(Stage::Key),
            )
        })?;
    Ok(DriverSetup {
        key: Some(DriverKey {
            kind: DriverKind::Clippy,
            identity,
        }),
        clippy_conf: Some(conf),
        declared: None,
    })
}

/// A workspace wrapper runs only when the project declared it. Any other wrapper may read
/// files that no key covers.
fn declared_setup(
    driver: &Path,
    cwd: &Path,
    services: &Services,
) -> std::result::Result<DriverSetup, Fallback> {
    match workspace::find(driver, cwd, &services.digests).map_err(internal(Stage::Key))? {
        workspace::Found::Undeclared => Err(RustcPolicy::NestedWrapper.into()),
        workspace::Found::BinaryMissing(path) => {
            Err(RustcPolicy::WorkspaceDriverMissing(path).into())
        }
        workspace::Found::Declared(declared) => Ok(DriverSetup {
            key: Some(DriverKey {
                kind: DriverKind::Workspace,
                identity: declared.identity,
            }),
            clippy_conf: None,
            declared: Some(declared),
        }),
    }
}

fn refuse_call(call: &Call<'_>) -> std::result::Result<(), Fallback> {
    if call.unsure {
        return Err(RustcPolicy::MembershipUnknown.into());
    }
    if std::env::var_os("__CARGO_FIX_PLZ").is_some() {
        return Err(RustcPolicy::CargoFix.into());
    }
    Ok(())
}

fn link_input(
    unit: &args::Unit,
    toolchain: &Toolchain,
    cwd: &Path,
    out_dir: &Path,
    services: &Services,
) -> std::result::Result<Option<LinkInput>, Fallback> {
    if !unit.is_linked() {
        return Ok(None);
    }
    link::identify(
        unit,
        toolchain,
        cwd,
        target_root(out_dir).is_some(),
        services,
    )
    .map(Some)
    .map_err(Fallback::from)
}

fn clippy_identity(
    driver: &OsString,
    toolchain: &Toolchain,
    unit: &args::Unit,
    services: &Services,
) -> std::result::Result<Digest, Fallback> {
    let path = Path::new(driver);
    if !clippy::is_sysroot_driver(path, toolchain) {
        return Err(RustcPolicy::ClippyDriverOutsideSysroot(path.to_path_buf()).into());
    }
    if std::env::var_os("CLIPPY_CONF_DIR").is_some_and(|v| v.is_empty()) {
        return Err(RustcPolicy::ClippyEmptyConfDir.into());
    }
    if let Some(sysroot) = std::env::var_os("SYSROOT")
        && os::canonical(&sysroot).ok() != os::canonical(&toolchain.sysroot).ok()
    {
        return Err(RustcPolicy::ClippySysrootOverride.into());
    }
    let clippy_args = std::env::var_os("CLIPPY_ARGS");
    if clippy::enables_cargo_group(&unit.opts, clippy_args.as_deref()) {
        return Err(RustcPolicy::ClippyCargoGroup.into());
    }
    clippy::identity(path, &services.digests).map_err(internal(Stage::Key))
}

fn with_lookup<T>(s: &Session<'_>, f: impl FnOnce(&Lookup<'_>) -> T) -> T {
    let expected: BTreeSet<String> = s.unit.output_names().into_iter().map(|(_, n)| n).collect();
    let sidecar = s.sidecar_name();
    let optional = |name: &str| sidecar.as_deref() == Some(name) || s.unit.is_companion(name);
    let derived = |spec: &SpecId| {
        if spec.0 == clippy::CONF_SPEC {
            return clippy::conf_digest(&clippy::start_dir(s.cwd), &s.services.digests);
        }
        if spec.0 == publish::RENDERING_SPEC {
            return Some(publish::rendering_digest(&s.unit.opts));
        }
        if spec.0.starts_with("macro-") {
            return observe::digest_of(&spec.0, s.roots);
        }
        let dir = std::env::var_os("CARGO_MANIFEST_DIR")?;
        manifest::input_digest(&spec.0, Path::new(&dir), s.cargo_home)
    };
    let env = |name: &str| std::env::var_os(name);
    let finish = |template: &[u8]| expand_template(template, s.roots, &env);
    f(&Lookup {
        services: s.services,
        roots: s.roots,
        out_dir: &s.out_dir,
        expected: &expected,
        optional: &optional,
        derived: &derived,
        finish_template: &finish,
    })
}

/// Writes the spool entry of one call when `CHUGUN_SPOOL` is set. A spool fault never changes the call.
fn record_call(
    s: &Session<'_>,
    rest: &[OsString],
    k1: &K1,
    known: &[(PathBuf, Digest)],
    outcome: SpoolOutcome,
    exit: Option<i32>,
    stderr: &[u8],
) {
    let Some(dir) = spool::dir_from_env() else {
        return;
    };
    let text = |bytes: &[u8]| {
        let tokenized = s.roots.tokenize_bytes(bytes);
        String::from_utf8_lossy(tokenized.as_deref().unwrap_or(bytes)).into_owned()
    };
    let entry = spool::Entry {
        v: spool::VERSION,
        label: s.unit.crate_name.to_string(),
        k1: k1.to_string(),
        outcome,
        exit,
        argv: rest.iter().map(|a| text(a.as_encoded_bytes())).collect(),
        files: known
            .iter()
            .map(|(path, digest)| spool::FileFact {
                path: s.roots.tokenize_path(path).to_string(),
                digest: digest.to_hex(),
            })
            .collect(),
        stderr: text(stderr),
    };
    s.note("write the spool entry", spool::write(&dir, &entry));
}

fn audit_enabled() -> bool {
    std::env::var_os("CHUGUN_AUDIT").is_some_and(|v| v == "1")
}

fn build_roots(
    cwd: &Path,
    (out_dir, triple): (&Path, Option<&str>),
    sysroot: &Path,
    path_mode: PathMode,
    (cargo_home, driver_binary): (Option<&Path>, Option<&Path>),
) -> Roots {
    let name = RootName::new;
    let mut entries = vec![(name(session::CWD), cwd.to_path_buf())];
    if let Some(alias) = pwd_alias(cwd) {
        entries.push((name(session::CWD), alias));
    }
    if let Some(target) = target_root(out_dir) {
        let host = triple.and_then(|triple| host_target_root(&target, triple));
        entries.extend(host.map(|h| (name(session::HOST_TARGET), h)));
        entries.push((name(session::TARGET), target));
    }
    entries.push((name(session::OUT), out_dir.to_path_buf()));
    entries.extend(
        std::env::var_os("CARGO_TARGET_TMPDIR")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .map(|p| (name(session::TEST_TMP), p)),
    );
    entries.extend(cargo_home.map(|c| (name(session::CARGO_HOME), c.to_path_buf())));
    entries.push((name(session::SYSROOT), sysroot.to_path_buf()));
    entries.extend(driver_binary.map(|b| (name(session::DRIVER), b.to_path_buf())));
    let roots = Roots::new(cwd, entries).env_paths(name(session::TARGET));
    match path_mode {
        PathMode::Remapped => roots.relative_only(name(session::CWD)),
        PathMode::Pinned => roots,
    }
}

/// With `--target`, Cargo puts the units of the target below `<triple>/<profile>`, and proc macros
/// and build scripts below `<profile>` next to it. It passes directories of both to rustc.
fn host_target_root(target: &Path, triple: &str) -> Option<PathBuf> {
    let triple_dir = target.parent()?;
    let triple = Path::new(triple);
    let is_file = triple.extension().is_some_and(|e| e == "json");
    let name = if is_file {
        triple.file_stem()
    } else {
        triple.file_name()
    };
    let host = triple_dir.parent()?.join(target.file_name()?);
    (triple_dir.file_name() == name).then_some(host)
}

fn cargo_home() -> Option<PathBuf> {
    std::env::var_os("CARGO_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::home_dir().map(|home| home.join(".cargo")))
}

fn pwd_alias(cwd: &Path) -> Option<PathBuf> {
    let pwd = PathBuf::from(std::env::var_os("PWD")?);
    (pwd != cwd && os::canonical(&pwd).ok().as_deref() == Some(cwd)).then_some(pwd)
}

fn stdin_of(p: &Prepared<'_>) -> Result<Stdio> {
    match p.owner {
        Some(owner) => owner.child_stdin(),
        None => Ok(Stdio::inherit()),
    }
}

fn forward_captured(run: &run::Run) {
    use std::io::Write as _;
    let _ = std::io::stdout().write_all(run.stdout.as_deref().unwrap_or_default());
    let _ = std::io::stderr().write_all(run.stderr.as_deref().unwrap_or_default());
}

/// Why the run of a driver without a fence is not published. `None` when the driver started no
/// other program.
fn why_unfenced(offspring: io::Result<Offspring>) -> Option<Unpublished> {
    match offspring.and_then(|started| started.count()) {
        Ok(1) => None,
        Ok(_) => Some(Unpublished::ClippyForked),
        // The system has no such count, or it gave no answer.
        Err(_) => Some(Unpublished::ClippyUnfenced),
    }
}

/// What shows that the driver of a clippy call started another program.
struct Guard<'a> {
    /// The driver that runs under a fence, which kills it when it forks.
    fenced: Option<&'a OsString>,
    /// The watch tells the programs of the driver from the ones of a macro.
    by_watch: bool,
    offspring: Option<io::Result<Offspring>>,
}

impl<'a> Guard<'a> {
    /// A macro that starts a program would die in the fence, so such a unit gets only the watch.
    fn of(s: &Session<'_>, p: &Prepared<'a>, watch: Option<&Watch>) -> Self {
        let clippy = p.driver.filter(|_| !p.workspace_driver);
        let has_fence = !s.unit.is_linked() && sandbox::is_available();
        let starts_programs = |dylib: &PathBuf| {
            publish::covered_effects(s, p.allowlist, dylib).is_some_and(|names| !names.is_empty())
        };
        // Windows has no fence, and the watch sees more than a count of the programs.
        let by_watch = clippy.is_some()
            && watch.is_some()
            && (cfg!(windows) || has_fence && p.gathered.dylibs.iter().any(starts_programs));
        Self {
            fenced: clippy.filter(|_| has_fence && !by_watch),
            by_watch,
            offspring: (clippy.is_some() && !has_fence && !by_watch).then(Offspring::watch),
        }
    }

    /// Why the run is not published. `None` when the driver started no other program.
    fn verdict(self, watch: Option<&Watch>) -> Option<Unpublished> {
        if !self.by_watch {
            return self.offspring.and_then(why_unfenced);
        }
        let events = watch.and_then(Watch::events);
        let is_alone = events.is_some_and(|all| all.iter().all(|e| e.access != Access::Child));
        (!is_alone).then_some(Unpublished::ClippyForked)
    }
}

/// The variables that make the linker report its input files.
fn linker_env(link: Option<&(Scratch, &LinkInput)>) -> Vec<(OsString, OsString)> {
    let env = link.and_then(|(file, link)| {
        let program = link.program.as_ref()?;
        Some(msvc::environment(file.path(), program))
    });
    env.unwrap_or_default()
}

fn record_run(s: &Session<'_>, rest: &[OsString], p: &Prepared<'_>, code: i32, run: &run::Run) {
    let outcome = if code == 0 {
        SpoolOutcome::Miss
    } else {
        SpoolOutcome::Failed
    };
    let stderr = run.stderr.as_deref().unwrap_or_default();
    let files = &p.gathered.known_files;
    record_call(s, rest, &p.k1, files, outcome, Some(code), stderr);
}

fn run_and_publish(
    s: &Session<'_>,
    rustc: &OsString,
    rest: &[OsString],
    p: &Prepared<'_>,
) -> Result<Outcome> {
    let mut snapshot = Snapshot::default();
    for (file, _) in &p.gathered.known_files {
        snapshot.record(file);
    }
    let mut run_args: Vec<OsString> = p.driver.map(|_| rustc.clone()).into_iter().collect();
    let scratch = p
        .link
        .map(|link| Ok::<_, Error>((Scratch::create(&s.services.root)?, link)))
        .transpose()?;
    let report = scratch.as_ref().map(|(file, link)| file.flag(link.linkers));
    let report = report.transpose()?;
    let link_env = linker_env(scratch.as_ref());
    run_args.extend(compile_args(s, rest, report));
    let run_start = Nanos::now();
    let program = p.driver.unwrap_or(rustc);
    let watch = watch(s, program)?;
    let mut guard = Guard::of(s, p, watch.as_ref());
    let before_line = |line: &[u8]| keep_dependencies(s, line, &p.gathered.dependencies);
    let tool = |env: &run::Env, attendant: Option<&dyn Attend>| -> Result<run::Run> {
        let env = &[env, &link_env].concat();
        let (stdin, slot) = (stdin_of(p)?, p.slot.handover()?);
        run::tee(
            program,
            &run_args,
            env,
            stdin,
            slot,
            &before_line,
            attendant,
        )
        .context("start rustc")
    };
    let is_first = s.incremental.as_ref().is_none_or(State::is_first);
    let run = run_with_state(s, p.audited.is_none(), &mut |env| {
        let Some(driver) = guard.fenced else {
            return run_watched(watch.as_ref(), env, tool);
        };
        let run = run_watched(watch.as_ref(), env, |env, _| {
            let fenced = sandbox::wrap(driver, &run_args, env);
            let (stdin, slot) = (stdin_of(p)?, p.slot.handover()?);
            fenced.run(stdin, slot).context("start clippy-driver")
        })?;
        if run.code.is_none() {
            guard.by_watch = true;
            return run_watched(watch.as_ref(), env, tool);
        }
        forward_captured(&run);
        Ok(run)
    })?;
    let refused = guard.verdict(watch.as_ref());
    let exit = if run.code == Some(0) { "ok" } else { "fail" };
    coord::trace::event(format_args!("exit {exit}"));
    let Some(code) = run.code else {
        return Ok(Outcome::Done(Status(1)));
    };
    let status = Status::from_code(code);
    let rustc_dep_info = match rustc_dep_info(s, code) {
        Ok(text) => text,
        Err(e) => return Ok(Outcome::DoneWithError(status, e.at(Stage::Publish))),
    };
    let log = s.services.log();
    let label = s.unit.crate_name.to_string();
    record_run(s, rest, p, code, &run);
    if let Some(record) = &p.audited {
        root_unit(s, p.coord, Some(&record.k2));
        return audit(s, record, code, status).map_err(|e| e.at(Stage::Lookup));
    }
    if code != 0 {
        log.event(Event::MissFailed, &label, &format_args!("exit={code}"));
        return Ok(Outcome::Done(status));
    }
    let miss = Miss {
        allowlist: p.allowlist,
        snapshot: &snapshot,
        declared: &p.gathered.known_files,
        stamps: &p.gathered.stamps,
        run: &run,
        run_start,
        is_first,
        dependencies: &p.gathered.dependencies,
        dylibs: &p.gathered.dylibs,
        watched: watch.as_ref().and_then(Watch::events),
        link: scratch.as_ref().map(|(file, link)| (file.path(), *link)),
        clippy_conf: p.clippy_conf,
        refused,
        rustc_dep_info: rustc_dep_info.as_deref(),
    };
    Ok(publish_miss(s, p, &miss, status))
}

/// The loader kills a process whose inserted library it refuses, before rustc starts. rustc then
/// runs again without the library. The same holds for a rustc that chugun cannot follow to its end.
fn run_watched(
    watch: Option<&Watch>,
    env: &run::Env,
    tool: impl Fn(&run::Env, Option<&dyn Attend>) -> Result<run::Run>,
) -> Result<run::Run> {
    let Some(watch) = watch else {
        return tool(env, None);
    };
    watch.clear().context("empty the log of the watch")?;
    let run = tool(&[&watch.env(), env].concat(), watch.attendant())?;
    if run.code != Some(0) && watch.may_have_failed(run.code) {
        return tool(env, None);
    }
    Ok(run)
}

/// Watches the macros of a unit that can load one.
///
/// With System Integrity Protection off, macOS passes the library on to the system tools that a
/// script starts, and each one stops, because the library is not built for `arm64e`. With the
/// protection on, the library gets lost in a script. So a script gets no library.
fn watch(s: &Session<'_>, program: &OsString) -> Result<Option<Watch>> {
    let off = std::env::var_os("CHUGUN_WATCH").is_some_and(|v| v == "off")
        || (cfg!(target_os = "macos") && is_script(Path::new(program)));
    if off || s.unit.externs.iter().all(|e| e.path.is_none()) {
        return Ok(None);
    }
    let root = &s.services.root;
    Watch::prepare(root, &s.toolchain.sysroot, &s.toolchain.host).context("watch the macros")
}

fn is_script(program: &Path) -> bool {
    let mut head = [0u8; 2];
    let read = File::open(program).and_then(|mut file| file.read_exact(&mut head));
    read.is_ok() && head == *b"#!"
}

fn is_metadata_notice(line: &[u8]) -> bool {
    line.starts_with(b"{\"$message_type\":\"artifact\"")
        && line.ends_with(b"\"emit\":\"metadata\"}")
}

/// Cargo starts the dependents of a library when it reads the notice of its metadata, while the
/// compile still runs. The notice waits until the dependencies of the metadata are known.
fn keep_dependencies(s: &Session<'_>, line: &[u8], found: &[Dependency]) {
    if !is_metadata_notice(line) {
        return;
    }
    let metadata = s.unit.output_names().into_iter();
    for (_, name) in metadata.filter(|(emit, _)| *emit == Emit::Metadata) {
        if let Answer::Have(digest) = s.services.digests.answer(&s.out_dir.join(name)) {
            let written = Lineage::new(s.services).record_dependencies(&digest, found);
            s.note("keep the dependencies of the library", written);
        }
    }
}

fn publish_miss(s: &Session<'_>, p: &Prepared<'_>, miss: &Miss<'_>, status: Status) -> Outcome {
    let log = s.services.log();
    let label = s.unit.crate_name.to_string();
    let result = panic::catch_unwind(AssertUnwindSafe(|| publish::publish(s, &p.k1, miss)));
    let outcome = match result {
        Ok(Ok(Published::Yes(record))) => {
            root_unit(s, p.coord, Some(&record));
            coord::trace::event(format_args!("publish"));
            log.event(Event::MissPublished, &label, &"");
            Outcome::Done(status)
        }
        Ok(Ok(Published::Skipped(why))) => {
            root_unit(s, p.coord, None);
            log_unpublished(&log, &label, &why);
            Outcome::Done(status)
        }
        Ok(Err(e)) => Outcome::DoneWithError(status, e.at(Stage::Publish)),
        Err(_) => Outcome::DoneWithError(
            status,
            Error::new("panic while publishing").at(Stage::Publish),
        ),
    };
    // The collector takes the lock of the store, so it starts after the publish.
    start_collection(p.coord, &log);
    outcome
}

/// The fresh output stays in place and goes to the caller. The cached record only serves as
/// the reference.
fn audit(s: &Session<'_>, record: &Record, code: i32, status: Status) -> Result<Outcome> {
    let difference = if code == 0 {
        with_lookup(s, |l| hit::first_difference(l, record))?
    } else {
        Some(hit::Difference {
            file: "rustc".to_owned(),
            offset: 0,
            what: "rustc failed where the cache has a result",
        })
    };
    if let Some(difference) = difference {
        return Ok(Outcome::AuditFailed(status, difference));
    }
    s.services
        .log()
        .event(Event::AuditOk, &s.unit.crate_name.to_string(), &record.k1);
    Ok(Outcome::Done(status))
}

fn rustc_dep_info(s: &Session<'_>, code: i32) -> Result<Option<Vec<u8>>> {
    let added = added_binary_dep_flag(s).is_some();
    if code != 0 || !added && s.portable_out_dir().is_none() {
        return Ok(None);
    }
    publish::show_dep_info(s, added)
}

fn added_binary_dep_flag(s: &Session<'_>) -> Option<OsString> {
    (s.toolchain.channel == Channel::Unstable && !s.unit.has_unstable("binary-dep-depinfo"))
        .then(|| "-Zbinary-dep-depinfo".into())
}

fn log_unpublished(log: &Log, label: &str, why: &publish::Unpublished) {
    let key = why
        .policy()
        .map(|p| Fallback::from(p).key())
        .or_else(|| why.reason_key());
    match &key {
        Some(key) => {
            log.event(
                Event::MissUnpublished,
                label,
                &format_args!("reason={key} {why}"),
            );
            log.count(key);
        }
        None => log.event(Event::MissUnpublished, label, why),
    }
}
