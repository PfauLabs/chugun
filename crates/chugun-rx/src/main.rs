#![feature(rustc_private)]

extern crate rustc_abi;
extern crate rustc_ast;
extern crate rustc_driver;
extern crate rustc_hir;
extern crate rustc_interface;
extern crate rustc_middle;
extern crate rustc_span;

mod alloc;
mod files;
mod ide;
mod iface;
mod keys;
mod kir;
mod probe;
mod resolve;
mod table;

use std::collections::BTreeSet;
use std::env;
use std::ffi::OsString;
use std::fmt::Write;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use chugun_facts::codec::{TooLong, decode, encode};
use chugun_facts::model::{Facts, FileRow, Header, InputRow, NONE, Names, UnitKind, sections};
use rustc_driver::Compilation;
use rustc_hir::def_id::LOCAL_CRATE;
use rustc_interface::interface::Compiler;
use rustc_middle::ty::TyCtxt;
use sha2::{Digest, Sha256};

const PRODUCER: &str = "chugun-rx/1";

struct Rx {
    out: Option<PathBuf>,
    sections: u32,
    probe: Option<(PathBuf, PathBuf)>,
    args: Vec<String>,
}

fn sha(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

fn parse_sections(text: &str) -> u32 {
    text.split(',').fold(0, |acc, name| {
        acc | match name.trim() {
            "ide" => sections::IDE,
            "iface" => sections::IFACE,
            "kir" => sections::KIR,
            "alloc" => sections::ALLOC,
            _ => 0,
        }
    })
}

fn unit_kind(args: &[String], crate_name: &str) -> UnitKind {
    let value_of = |flag: &str| {
        args.iter()
            .position(|a| a == flag)
            .and_then(|i| args.get(i + 1))
            .map(String::as_str)
    };
    if crate_name == "build_script_build" {
        UnitKind::BuildScript
    } else if args.iter().any(|a| a == "--test") {
        UnitKind::Test
    } else {
        match value_of("--crate-type") {
            Some("lib" | "rlib" | "dylib" | "cdylib" | "staticlib") => UnitKind::Lib,
            Some("bin") => UnitKind::Bin,
            Some("proc-macro") => UnitKind::ProcMacro,
            _ => UnitKind::Other,
        }
    }
}

fn argv_hash(args: &[String]) -> String {
    let mut hasher = Sha256::new();
    for a in args {
        hasher.update(a.as_bytes());
        hasher.update([0]);
    }
    hasher
        .finalize()
        .iter()
        .take(8)
        .fold(String::new(), |mut acc, b| {
            let _ = write!(acc, "{b:02x}");
            acc
        })
}

fn collect_inputs(tcx: TyCtxt<'_>) -> Vec<InputRow> {
    let sysroot = tcx.sess.opts.sysroot.path().to_path_buf();
    let mut paths = BTreeSet::new();
    for cnum in tcx.crates(()) {
        let source = tcx.used_crate_source(*cnum);
        for path in [&source.dylib, &source.rlib, &source.rmeta]
            .into_iter()
            .flatten()
        {
            if !path.starts_with(&sysroot) {
                paths.insert(path.clone());
            }
        }
    }
    paths
        .into_iter()
        .map(|p| InputRow {
            digest: fs::read(&p).map_or([0; 32], |b| sha(&b)),
            path: p.display().to_string(),
        })
        .collect()
}

impl Rx {
    fn facts(&self, tcx: TyCtxt<'_>) -> Result<Facts, TooLong> {
        let crate_name = tcx.crate_name(LOCAL_CRATE).to_string();
        let cwd = env::current_dir().unwrap_or_default();
        let mut names = Names::default();
        let mut files = files::Files::new(tcx.sess.source_map());
        let mut facts = Facts {
            header: Header {
                toolchain: tcx.sess.cfg_version.to_owned(),
                producer: PRODUCER.to_owned(),
                unit: unit_kind(&self.args, &crate_name),
                crate_name,
                sections: self.sections,
                cwd: cwd.display().to_string(),
                argv: self.args.clone(),
            },
            files: Vec::new(),
            inputs: collect_inputs(tcx),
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
            alloc: chugun_facts::model::AllocFacts {
                has_global_allocator: false,
                has_alloc_error_handler: false,
                kind: chugun_facts::model::AllocatorKind::None,
                items: Vec::new(),
            },
        };
        if self.sections & sections::IDE != 0 {
            let mut ide = ide::Ide::new(tcx, &mut files, &mut names);
            ide.run();
            ide.finish(&mut facts)?;
        }
        if self.sections & sections::IFACE != 0 {
            facts.iface = iface::build(tcx, &mut names);
        }
        if self.sections & sections::ALLOC != 0 {
            facts.alloc = alloc::facts(tcx, &mut names);
            facts.exported = alloc::exported(tcx, &mut names);
        }
        if self.sections & sections::KIR != 0 {
            (facts.instances, facts.layouts) = kir::build(tcx, &mut names);
        }
        facts.files = files
            .paths
            .iter()
            .map(|path| {
                let bytes = fs::read(path).ok();
                FileRow {
                    path: path.clone(),
                    digest: bytes.as_deref().map_or([0; 32], sha),
                    len: bytes
                        .as_ref()
                        .map_or(0, |b| u32::try_from(b.len()).unwrap_or(u32::MAX)),
                    external: bytes.is_none() || files::is_external(path, &cwd),
                }
            })
            .collect();
        facts.names = names.into_table()?;
        Ok(facts)
    }
}

impl Rx {
    fn write_facts(&self, tcx: TyCtxt<'_>, dir: &Path) -> std::io::Result<()> {
        let facts = self.facts(tcx)?;
        let name = format!(
            "{}-{}-{}.krx",
            facts.header.crate_name,
            facts.header.unit.text(),
            argv_hash(&self.args)
        );
        fs::create_dir_all(dir)?;
        write_atomic(&dir.join(name), &encode(&facts)?)
    }
}

fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let temp = path.with_extension(format!("tmp{}", std::process::id()));
    fs::write(&temp, bytes)?;
    fs::rename(&temp, path)
}

impl rustc_driver::Callbacks for Rx {
    fn after_analysis(&mut self, _compiler: &Compiler, tcx: TyCtxt<'_>) -> Compilation {
        if let Some((input, output)) = &self.probe
            && let Err(e) = probe::run(tcx, input, output)
        {
            eprintln!("chugun-rx: probe failed: {e}");
        }
        if let Some(dir) = &self.out
            && let Err(e) = self.write_facts(tcx, dir)
        {
            eprintln!("chugun-rx: cannot write facts: {e}");
        }
        Compilation::Continue
    }
}

fn passthrough(rustc: &OsString, args: &[String]) -> ExitCode {
    match Command::new(rustc).args(args).status() {
        Ok(status) => ExitCode::from(u8::try_from(status.code().unwrap_or(1)).unwrap_or(1)),
        Err(e) => {
            eprintln!("chugun-rx: cannot run {}: {e}", rustc.to_string_lossy());
            ExitCode::from(1)
        }
    }
}

fn is_compile(args: &[String]) -> bool {
    let probe = args
        .iter()
        .any(|a| a == "-vV" || a == "-V" || a == "--version" || a.starts_with("--print"));
    !probe
        && args
            .iter()
            .any(|a| Path::new(a).extension().is_some_and(|e| e == "rs"))
}

fn sysroot_of(rustc: &OsString) -> Option<String> {
    let out = Command::new(rustc)
        .args(["--print", "sysroot"])
        .output()
        .ok()?;
    Some(String::from_utf8(out.stdout).ok()?.trim().to_owned())
}

fn print_rows(f: &Facts) {
    for d in &f.defs {
        println!(
            "def {} {} {} @{}:{}-{}",
            f.name(d.key),
            d.kind.text(),
            d.vis.text(),
            d.file,
            d.lo,
            d.hi
        );
    }
    for u in &f.uses {
        println!(
            "use {}:{}-{} {} {}",
            u.file,
            u.lo,
            u.hi,
            f.defs.get(u.def as usize).map_or(NONE, |d| d.key),
            u.kind.text()
        );
    }
    for t in &f.types {
        println!(
            "type {}:{}-{} {} {}",
            t.file,
            t.lo,
            t.hi,
            f.name(t.ty),
            t.kind.text()
        );
    }
    for m in &f.macros {
        println!(
            "macro {}:{}-{} {} suppressed={}",
            m.file,
            m.lo,
            m.hi,
            m.kind.text(),
            m.suppressed
        );
    }
    for i in &f.iface {
        println!(
            "iface {} {} flags={} generics={} sig={}",
            f.name(i.key),
            i.kind.text(),
            i.flags,
            i.generics,
            f.name(i.sig)
        );
    }
    for e in &f.exported {
        println!("exported {} {}", f.name(e.key), f.name(e.symbol));
    }
    println!("alloc {:?}", f.alloc);
}

fn summary(path: &str, verbose: bool) -> ExitCode {
    let Ok(bytes) = fs::read(path) else {
        eprintln!("chugun-rx: cannot read {path}");
        return ExitCode::from(1);
    };
    match decode::<Facts>(&bytes) {
        Ok(f) => {
            println!(
                "{} {} {} files={} names={} defs={} uses={} types={} impls={} macros={} iface={} instances={} layouts={} exported={}",
                f.header.crate_name,
                f.header.toolchain,
                f.header.unit.text(),
                f.files.len(),
                f.names.len(),
                f.defs.len(),
                f.uses.len(),
                f.types.len(),
                f.impls.len(),
                f.macros.len(),
                f.iface.len(),
                f.instances.len(),
                f.layouts.len(),
                f.exported.len()
            );
            if verbose {
                print_rows(&f);
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("chugun-rx: {path}: {e}");
            ExitCode::from(1)
        }
    }
}

/// The driver links the compiler libraries of one toolchain. A call for another toolchain
/// runs that toolchain's own rustc and writes no facts.
fn built_for(rustc: &OsString) -> bool {
    let built = Path::new(env!("CHUGUN_RX_RUSTC")).ancestors().nth(2);
    let asked = sysroot_of(rustc);
    match (built, asked) {
        (Some(built), Some(asked)) => fs::canonicalize(built).ok() == fs::canonicalize(asked).ok(),
        _ => false,
    }
}

fn main() -> ExitCode {
    let mut argv = env::args_os().skip(1);
    let Some(rustc) = argv.next() else {
        eprintln!("usage: chugun-rx <rustc> <args>... | chugun-rx dump <file>");
        return ExitCode::from(2);
    };
    let rest: Vec<String> = argv.map(|a| a.to_string_lossy().into_owned()).collect();
    if rustc == "dump" {
        return rest
            .first()
            .map_or(ExitCode::from(2), |p| summary(p, rest.len() > 1));
    }
    if !is_compile(&rest) || !built_for(&rustc) {
        return passthrough(&rustc, &rest);
    }
    let mut driver_args = vec![rustc.to_string_lossy().into_owned()];
    driver_args.extend(rest.iter().cloned());
    if !rest.iter().any(|a| a.starts_with("--sysroot"))
        && let Some(sysroot) = sysroot_of(&rustc)
    {
        driver_args.push(format!("--sysroot={sysroot}"));
    }
    let mut rx = Rx {
        out: env::var_os("CHUGUN_RX_OUT").map(PathBuf::from),
        sections: env::var("CHUGUN_RX_SECTIONS").map_or(sections::DEFAULT, |s| parse_sections(&s)),
        probe: env::var_os("CHUGUN_RX_PROBE")
            .zip(env::var_os("CHUGUN_RX_PROBE_OUT"))
            .map(|(a, b)| (PathBuf::from(a), PathBuf::from(b))),
        args: rest,
    };
    rustc_driver::catch_with_exit_code(|| {
        rustc_driver::run_compiler(&driver_args, &mut rx);
    })
}
