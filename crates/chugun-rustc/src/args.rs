use std::env::consts::{DLL_PREFIX, DLL_SUFFIX, EXE_SUFFIX};
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::path::{Path, PathBuf};

use crate::policy::Unsupported;

/// One option in normalized form: `--flag value`, `-Cvalue` and `-C value` all become the same pair.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Opt {
    pub flag: String,
    pub value: Option<OsString>,
}

impl Opt {
    /// The value as text, or the empty string when there is none or it is not UTF-8.
    #[must_use]
    pub fn value_str(&self) -> &str {
        self.value.as_deref().and_then(OsStr::to_str).unwrap_or("")
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Extern {
    pub prefix: String,
    pub name: String,
    pub path: Option<PathBuf>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkDir {
    pub kind: Option<String>,
    pub path: PathBuf,
}

impl LinkDir {
    #[must_use]
    pub fn is_rust_search_dir(&self) -> bool {
        matches!(self.kind.as_deref(), Some("dependency" | "crate"))
    }

    #[must_use]
    pub fn is_native_dir(&self) -> bool {
        self.kind.as_deref() == Some("native")
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Emit {
    Link,
    Metadata,
    DepInfo,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct CrateName(String);

impl fmt::Display for CrateName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// What the compile produces. An executable is a `bin` crate or a test harness. A proc macro is
/// a dynamic library that rustc loads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnitKind {
    Library,
    Executable { harness: bool },
    ProcMacro,
}

#[derive(Clone, Debug)]
pub struct Unit {
    pub kind: UnitKind,
    pub opts: Vec<Opt>,
    pub input: PathBuf,
    pub crate_name: CrateName,
    pub extra_filename: String,
    pub out_dir: PathBuf,
    pub emit: Vec<Emit>,
    pub externs: Vec<Extern>,
    pub link_dirs: Vec<LinkDir>,
    pub target: Option<String>,
}

const VALUE_LONG: &[&str] = &[
    "--crate-name",
    "--edition",
    "--error-format",
    "--json",
    "--crate-type",
    "--emit",
    "--check-cfg",
    "--cfg",
    "--out-dir",
    "--extern",
    "--target",
    "--cap-lints",
    "--force-warn",
    "--allow",
    "--warn",
    "--deny",
    "--forbid",
    "--diagnostic-width",
    "--color",
    "--remap-path-prefix",
    "--remap-path-scope",
    "--jobs-frontend",
];

const VALUE_SHORT: &[&str] = &["-C", "-L", "-l", "-A", "-W", "-D", "-F", "-Z"];
const BARE: &[&str] = &["-O", "-g", "--test"];

const SAFE_Z: &[&str] = &[
    "unstable-options",
    "macro-backtrace",
    "binary-dep-depinfo",
    "threads",
    "checksum-hash-algorithm",
    "embed-metadata",
    "share-generics",
    "cache-proc-macros",
    "terminal-urls",
];

/// A compile whose only crate type is `proc-macro`. When chugun does not cache it, chugun still adds
/// the path flags.
#[derive(Clone, Debug)]
pub struct ProcMacroCall {
    pub opts: Vec<Opt>,
    pub input: PathBuf,
    pub out_dir: PathBuf,
}

impl ProcMacroCall {
    /// The file name of the dylib.
    #[must_use]
    pub fn file_name(&self) -> Option<String> {
        let last = |flag: &str, prefix: &str| {
            self.opts
                .iter()
                .rev()
                .filter(|o| o.flag == flag)
                .find_map(|o| o.value_str().strip_prefix(prefix).map(str::to_owned))
        };
        let name = last("--crate-name", "")?;
        let extra = last("-C", "extra-filename=").unwrap_or_default();
        Some(dylib_name(&format!("{name}{extra}")))
    }
}

fn dylib_name(stem: &str) -> String {
    format!("{DLL_PREFIX}{stem}{DLL_SUFFIX}")
}

#[must_use]
pub fn proc_macro_call(args: &[OsString]) -> Option<ProcMacroCall> {
    let (opts, inputs) = parse(args).ok()?;
    let [input] = inputs.as_slice() else {
        return None;
    };
    let values = |flag: &'static str| {
        opts.iter()
            .filter(move |o| o.flag == flag)
            .filter_map(|o| o.value.as_deref())
    };
    if !values("--crate-type").eq(["proc-macro"].map(OsStr::new)) {
        return None;
    }
    let out_dir = PathBuf::from(values("--out-dir").next_back()?);
    Some(ProcMacroCall {
        opts: opts.clone(),
        input: PathBuf::from(input),
        out_dir,
    })
}

/// The arguments without the options that change only how rustc works, for every compile.
///
/// A front end with more than one thread can give other bytes for the same source. Each unit that
/// loads them keys on them, also when they come from a compile that chugun does not cache.
///
/// `-Z cache-proc-macros` keeps the output of a derive macro in the incremental state. rustc does
/// not know which files and variables the macro read, so a state with such an output cannot serve
/// another worktree. Without state, the option does nothing.
#[must_use]
pub fn plain_frontend(args: &[OsString]) -> Vec<OsString> {
    let is_dropped = |piece: &Piece<'_>| match (piece.flag, piece.value) {
        ("--jobs-frontend", _) => true,
        ("-Z", Some(value)) => {
            let value = value.as_encoded_bytes();
            let name = value.split(|b| *b == b'=').next();
            value.starts_with(b"threads=") || name == Some(b"cache-proc-macros")
        }
        _ => false,
    };
    pieces(args)
        .filter(|piece| !is_dropped(piece))
        .flat_map(|piece| piece.parts.iter().cloned())
        .collect()
}

/// The arguments with another spelling of the output directory.
#[must_use]
pub fn with_out_dir(args: &[OsString], dir: &Path) -> Vec<OsString> {
    pieces(args)
        .flat_map(|piece| match piece.flag {
            "--out-dir" => vec!["--out-dir".into(), dir.into()],
            _ => piece.parts.to_vec(),
        })
        .collect()
}

/// One option with its value, or one argument that is no option.
struct Piece<'a> {
    flag: &'a str,
    value: Option<&'a OsStr>,
    parts: &'a [OsString],
}

/// The arguments by option, so that a value that looks like an option is not taken for one.
fn pieces(args: &[OsString]) -> impl Iterator<Item = Piece<'_>> {
    let mut rest = args;
    std::iter::from_fn(move || {
        let (flag, inline) = split_flag(rest.first()?.to_str().unwrap_or_default());
        // An option that chugun does not know can have a value too.
        let is_open = flag.starts_with('-') && inline.is_none() && !BARE.contains(&flag);
        let len = if is_open { 2 } else { 1 };
        let (parts, after) = rest.split_at_checked(len).unwrap_or((rest, &[]));
        rest = after;
        let value = inline.map(OsStr::new);
        Some(Piece {
            flag,
            value: value.or_else(|| parts.get(1).map(OsString::as_os_str)),
            parts,
        })
    })
}

/// The parts of `--json` that shape only the rendered text of a diagnostic.
const RENDERING_JSON: &[&str] = &[
    "diagnostic-rendered-ansi",
    "diagnostic-unicode",
    "diagnostic-short",
];

/// The options of a call, by what they can change.
pub struct SplitOpts {
    /// Options that can change an output.
    pub keyed: Vec<Opt>,
    /// Options that change only how rustc renders a diagnostic.
    pub rendering: Vec<Opt>,
}

/// Splits the options into the ones that can change an output and the ones that change only
/// how rustc renders a diagnostic: `--color`, `--diagnostic-width`, `-Z terminal-urls` and the
/// rendering parts of `--json`. A terminal of another width, or a call without colour, then
/// gives the same key.
#[must_use]
pub fn split_rendering(opts: &[Opt]) -> SplitOpts {
    let mut keyed = Vec::with_capacity(opts.len());
    let mut rendering = Vec::new();
    for opt in opts {
        let text = opt.value.as_deref().and_then(OsStr::to_str).unwrap_or("");
        match opt.flag.as_str() {
            "--color" | "--diagnostic-width" => rendering.push(opt.clone()),
            "-Z" if text.split('=').next() == Some("terminal-urls") => rendering.push(opt.clone()),
            // An incremental compile splits the crate into other codegen units. The path of its
            // state has no effect on a compile that starts without state.
            "-C" if text.starts_with("incremental=") => keyed.push(Opt {
                flag: opt.flag.clone(),
                value: Some("incremental".into()),
            }),
            "--json" => {
                let (shown, kept): (Vec<&str>, Vec<&str>) = text
                    .split(',')
                    .partition(|part| RENDERING_JSON.contains(part));
                keyed.push(Opt {
                    flag: opt.flag.clone(),
                    value: Some(kept.join(",").into()),
                });
                rendering.push(Opt {
                    flag: opt.flag.clone(),
                    value: Some(shown.join(",").into()),
                });
            }
            _ => keyed.push(opt.clone()),
        }
    }
    SplitOpts { keyed, rendering }
}

/// Classifies one rustc command line. `Err` holds the passthrough reason.
///
/// # Errors
/// Returns the reason when the invocation is not a cacheable library compile.
pub fn classify(args: &[OsString]) -> Result<Unit, Unsupported> {
    let (opts, inputs) = parse(args)?;
    let [input] = inputs.as_slice() else {
        return Err(Unsupported::InputCount(inputs.len()));
    };
    let harness = opts.iter().any(|o| o.flag == "--test");
    let mut unit = Unit {
        kind: UnitKind::Library,
        opts,
        input: PathBuf::from(input),
        crate_name: CrateName(String::new()),
        extra_filename: String::new(),
        out_dir: PathBuf::new(),
        emit: Vec::new(),
        externs: Vec::new(),
        link_dirs: Vec::new(),
        target: None,
    };
    let mut crate_types = Vec::new();
    let mut out_dir = None;
    for opt in &unit.opts.clone() {
        let value = opt.value.as_deref().and_then(OsStr::to_str);
        match (opt.flag.as_str(), value) {
            ("--crate-name", Some(v)) => v.clone_into(&mut unit.crate_name.0),
            ("--crate-type", Some(v)) => crate_types.push(v.to_owned()),
            ("--out-dir", _) => out_dir = opt.value.clone().map(PathBuf::from),
            ("--target", Some(v)) => unit.target = Some(v.to_owned()),
            ("--emit", Some(v)) => unit.emit.extend(parse_emit(v)?),
            ("--extern", Some(v)) => unit.externs.push(Extern::parse(v)),
            ("-L", Some(v)) => unit.link_dirs.push(parse_link_dir(v)),
            ("-C", Some(v)) => check_codegen(v, &mut unit)?,
            ("-Z", Some(v)) => check_z(v)?,
            (_, None) if opt.flag == "-L" || opt.flag == "--extern" => {
                return Err(Unsupported::NonUtf8Argument);
            }
            _ => {}
        }
    }
    if let Some(dir) = unit
        .link_dirs
        .iter()
        .find(|d| !d.is_rust_search_dir() && !d.is_native_dir())
    {
        let kind = dir.kind.clone().unwrap_or_default();
        return Err(Unsupported::LinkSearchKind(kind));
    }
    if unit.crate_name.0.is_empty() {
        return Err(Unsupported::NoCrateName);
    }
    unit.kind = unit_kind(&crate_types, harness, is_check_only(&unit.emit))?;
    if !unit.emit.contains(&Emit::DepInfo) {
        return Err(Unsupported::NoDepInfo);
    }
    if unit.is_linked() && (!unit.emit.contains(&Emit::Link) || unit.emit.contains(&Emit::Metadata))
    {
        return Err(Unsupported::ExecutableEmit);
    }
    unit.out_dir = out_dir.ok_or(Unsupported::NoOutDir)?;
    Ok(unit)
}

/// A check emits metadata and no code, so each crate type has the outputs of a library check and
/// needs no linker.
fn is_check_only(emit: &[Emit]) -> bool {
    emit.contains(&Emit::Metadata) && !emit.contains(&Emit::Link)
}

fn unit_kind(
    crate_types: &[String],
    harness: bool,
    check_only: bool,
) -> Result<UnitKind, Unsupported> {
    let types: Vec<&str> = crate_types.iter().map(String::as_str).collect();
    let is_library = |t: &str| {
        matches!(t, "lib" | "rlib") || check_only && matches!(t, "cdylib" | "dylib" | "staticlib")
    };
    match (harness, types.as_slice()) {
        (true, []) | (false, ["bin" | "proc-macro"]) if check_only => Ok(UnitKind::Library),
        (true, []) => Ok(UnitKind::Executable { harness: true }),
        (false, ["bin"]) => Ok(UnitKind::Executable { harness: false }),
        (false, ["proc-macro"]) => Ok(UnitKind::ProcMacro),
        (false, [_, ..]) if types.iter().all(|t| is_library(t)) => Ok(UnitKind::Library),
        _ => Err(Unsupported::CrateType(crate_types.to_vec())),
    }
}

type Parsed = (Vec<Opt>, Vec<OsString>);

fn parse(args: &[OsString]) -> Result<Parsed, Unsupported> {
    let mut opts = Vec::new();
    let mut inputs = Vec::new();
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        let Some(text) = arg.to_str() else {
            return Err(Unsupported::NonUtf8Argument);
        };
        if !text.starts_with('-') || text == "-" {
            if text == "-" {
                return Err(Unsupported::StdinInput);
            }
            inputs.push(arg.clone());
            continue;
        }
        let (flag, inline) = split_flag(text);
        let takes_value = VALUE_LONG.contains(&flag) || VALUE_SHORT.contains(&flag);
        if !takes_value && !BARE.contains(&flag) {
            if matches!(flag, "-vV" | "-V" | "--version" | "--print") {
                return Err(Unsupported::Probe(flag.to_owned()));
            }
            return Err(Unsupported::Flag(flag.to_owned()));
        }
        let value = if !takes_value {
            None
        } else if let Some(v) = inline {
            Some(OsString::from(v))
        } else {
            Some(
                iter.next()
                    .ok_or_else(|| Unsupported::MissingFlagValue(flag.to_owned()))?
                    .clone(),
            )
        };
        opts.push(Opt {
            flag: flag.to_owned(),
            value,
        });
    }
    Ok((opts, inputs))
}

fn split_flag(text: &str) -> (&str, Option<&str>) {
    if text.starts_with("--") {
        return match text.split_once('=') {
            Some((flag, value)) => (flag, Some(value)),
            None => (text, None),
        };
    }
    match text.split_at_checked(2) {
        Some((flag, value)) if !value.is_empty() && VALUE_SHORT.contains(&flag) => {
            (flag, Some(value.strip_prefix('=').unwrap_or(value)))
        }
        _ => (text, None),
    }
}

fn parse_emit(value: &str) -> Result<Vec<Emit>, Unsupported> {
    value
        .split(',')
        .map(|kind| match kind {
            "link" => Ok(Emit::Link),
            "metadata" => Ok(Emit::Metadata),
            "dep-info" => Ok(Emit::DepInfo),
            other => Err(Unsupported::EmitKind(other.to_owned())),
        })
        .collect()
}

impl Extern {
    #[must_use]
    pub fn parse(value: &str) -> Self {
        let (spec, path) = match value.split_once('=') {
            Some((spec, path)) => (spec, Some(PathBuf::from(path))),
            None => (value, None),
        };
        let (prefix, name) = match spec.rsplit_once(':') {
            Some((prefix, name)) => (format!("{prefix}:"), name),
            None => (String::new(), spec),
        };
        Self {
            prefix,
            name: name.to_owned(),
            path,
        }
    }
}

fn parse_link_dir(value: &str) -> LinkDir {
    const KINDS: [&str; 5] = ["dependency", "native", "crate", "framework", "all"];
    match value.split_once('=') {
        Some((kind, path)) if KINDS.contains(&kind) => LinkDir {
            kind: Some(kind.to_owned()),
            path: PathBuf::from(path),
        },
        _ => LinkDir {
            kind: None,
            path: PathBuf::from(value),
        },
    }
}

fn check_codegen(value: &str, unit: &mut Unit) -> Result<(), Unsupported> {
    let (name, setting) = value.split_once('=').unwrap_or((value, ""));
    match name {
        "extra-filename" => setting.clone_into(&mut unit.extra_filename),
        "save-temps"
        | "linker-plugin-lto"
        | "profile-generate"
        | "profile-use"
        | "instrument-coverage" => return Err(Unsupported::CodegenOption(name.to_owned())),
        "lto" if !matches!(setting, "off" | "no" | "false") => {
            return Err(Unsupported::CodegenOption("lto".into()));
        }
        "target-cpu" if setting == "native" => {
            return Err(Unsupported::CodegenOption("target-cpu=native".into()));
        }
        _ => {}
    }
    Ok(())
}

fn check_z(value: &str) -> Result<(), Unsupported> {
    let (name, setting) = value.split_once('=').map_or((value, ""), |(n, v)| (n, v));
    if SAFE_Z.contains(&name) || (name == "codegen-backend" && is_builtin_backend(setting)) {
        Ok(())
    } else {
        Err(Unsupported::ZFlag(name.to_owned()))
    }
}

/// A backend name resolves to a library in the sysroot, which the toolchain identity covers.
/// A path would name a file that the key does not cover.
fn is_builtin_backend(setting: &str) -> bool {
    !setting.is_empty()
        && setting
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_')
}

impl Unit {
    /// The directory that Cargo gives for incremental state. `None` when it asks for none.
    #[must_use]
    pub fn incremental_dir(&self) -> Option<&Path> {
        let mut from_last = self.opts.iter().rev().filter(|o| o.flag == "-C");
        from_last
            .find_map(|o| o.value_str().strip_prefix("incremental="))
            .map(Path::new)
    }

    #[must_use]
    pub fn is_executable(&self) -> bool {
        matches!(self.kind, UnitKind::Executable { .. })
    }

    /// True when the call runs the linker.
    #[must_use]
    pub fn is_linked(&self) -> bool {
        self.kind != UnitKind::Library
    }

    /// The file name of the executable, which the object files of the unit extend.
    #[must_use]
    pub fn executable_name(&self) -> String {
        format!("{}{}", self.crate_name, self.extra_filename)
    }

    /// True for a file that a link leaves beside its output: an object file that a debug map names,
    /// and with MSVC the debug information and the import library.
    #[must_use]
    pub fn is_companion(&self, name: &str) -> bool {
        let Some(rest) = name.strip_prefix(&self.executable_name()) else {
            return false;
        };
        self.is_executable() && rest.starts_with('.') && rest.ends_with(".rcgu.o")
            || cfg!(windows)
                && self.is_linked()
                && [".pdb", ".lib", ".exp", ".dll.lib", ".dll.exp"].contains(&rest)
    }

    /// A name that no other unit of the target directory has. Since the layout with one directory
    /// for each unit, Cargo gives a build script or a program no extra file name.
    #[must_use]
    pub fn state_name(&self) -> String {
        let mut above = self.out_dir.iter().rev();
        let unit = match (above.next(), above.next()) {
            _ if !self.extra_filename.is_empty() => None,
            (Some(out), Some(hash)) if out == "out" => hash.to_str(),
            _ => None,
        };
        let name = self.executable_name();
        unit.map_or_else(|| name.clone(), |hash| format!("{name}-{hash}"))
    }

    /// The file name that the linker writes for a proc macro.
    #[must_use]
    pub fn link_name(&self) -> String {
        dylib_name(&self.executable_name())
    }

    #[must_use]
    pub fn keeps_metadata_separate(&self) -> bool {
        self.has_unstable("embed-metadata=no")
    }

    /// True for a unit with the option `-Z <value>`.
    #[must_use]
    pub fn has_unstable(&self, value: &str) -> bool {
        let is_it = |o: &Opt| o.flag == "-Z" && o.value.as_deref() == Some(OsStr::new(value));
        self.opts.iter().any(is_it)
    }

    #[must_use]
    pub fn output_names(&self) -> Vec<(Emit, String)> {
        let stem = format!("{}{}", self.crate_name, self.extra_filename);
        self.emit
            .iter()
            .map(|e| {
                let name = match e {
                    Emit::Link if self.is_executable() => format!("{stem}{EXE_SUFFIX}"),
                    Emit::Link if self.kind == UnitKind::ProcMacro => dylib_name(&stem),
                    Emit::Link => format!("lib{stem}.rlib"),
                    Emit::Metadata => format!("lib{stem}.rmeta"),
                    Emit::DepInfo => format!("{stem}.d"),
                };
                (*e, name)
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(parts: &[&str]) -> Vec<OsString> {
        parts.iter().map(OsString::from).collect()
    }

    #[test]
    fn two_build_scripts_of_one_target_directory_have_other_state_names() {
        let name = |out_dir: &str, extra: &str| {
            let args = argv(&[
                "--crate-name=build_script_build",
                "--crate-type=bin",
                "--emit=dep-info,link",
                "--out-dir",
                out_dir,
                "-C",
                &format!("extra-filename={extra}"),
                "build.rs",
            ]);
            classify(&args).unwrap().state_name()
        };
        let script = "build_script_build";
        let new_layout = "/w/target/debug/build/a/0b99771055956acf/out";
        assert_eq!(name(new_layout, ""), format!("{script}-0b99771055956acf"));
        assert_eq!(name(new_layout, "-1f"), format!("{script}-1f"));
        assert_eq!(name("/w/target/debug/deps", ""), script);
    }

    #[test]
    fn a_passthrough_compile_loses_every_spelling_of_the_thread_count() {
        let args = argv(&[
            "--crate-type=proc-macro",
            "-Zthreads=4",
            "-Z",
            "threads=8",
            "-Zunstable-options",
            "--jobs-frontend=4",
            "--jobs-frontend",
            "8",
            "-Zcache-proc-macros",
            "-Z",
            "cache-proc-macros=yes",
            "-Z",
            "share-generics=y",
            "--remap-path-prefix",
            "-Zcache-proc-macros=/mapped",
            "--cfg",
            "-Zthreads=4",
            "src/lib.rs",
        ]);
        assert_eq!(
            plain_frontend(&args),
            argv(&[
                "--crate-type=proc-macro",
                "-Zunstable-options",
                "-Z",
                "share-generics=y",
                "--remap-path-prefix",
                "-Zcache-proc-macros=/mapped",
                "--cfg",
                "-Zthreads=4",
                "src/lib.rs",
            ])
        );
    }

    #[test]
    fn configured_codegen_flags_of_a_library_are_known() {
        let args = argv(&[
            "--crate-name=a",
            "--crate-type=lib",
            "--emit=dep-info,metadata,link",
            "--out-dir=out",
            "-Zshare-generics=y",
            "-Zcache-proc-macros",
            "-Zthreads=4",
            "-Zterminal-urls=yes",
            "src/lib.rs",
        ]);
        assert!(classify(&args).is_ok());
        let args = argv(&[
            "--crate-name=a",
            "--crate-type=lib",
            "--emit=dep-info,metadata,link",
            "--out-dir=out",
            "-Zunstable-options",
            "--jobs-frontend=8",
            "src/lib.rs",
        ]);
        assert!(classify(&args).is_ok());
    }

    #[test]
    fn a_check_of_a_binary_or_a_test_harness_is_a_library_unit() {
        for extra in [&["--crate-type", "bin"][..], &["--test"][..]] {
            let mut args = argv(&[
                "--crate-name=a",
                "--emit=dep-info,metadata",
                "--out-dir=out",
                "src/main.rs",
            ]);
            args.extend(extra.iter().map(OsString::from));
            let unit = classify(&args).unwrap();
            assert_eq!(unit.kind, UnitKind::Library, "{extra:?}");
        }
        let linked = argv(&[
            "--crate-name=a",
            "--crate-type=bin",
            "--emit=dep-info,metadata,link",
            "--out-dir=out",
            "src/main.rs",
        ]);
        assert!(matches!(
            classify(&linked),
            Err(Unsupported::ExecutableEmit)
        ));
    }

    #[test]
    fn an_unlisted_unstable_flag_is_refused() {
        let args = argv(&[
            "--crate-name=a",
            "--crate-type=lib",
            "--emit=dep-info,link",
            "--out-dir=out",
            "-Zshare-generics=y",
            "-Zsanitizer=address",
            "src/lib.rs",
        ]);
        assert!(matches!(classify(&args), Err(Unsupported::ZFlag(n)) if n == "sanitizer"));
    }
}
