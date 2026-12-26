//! `link.exe` of Visual Studio. It writes no list of the files that it opened. So chugun takes its
//! place for rustc, starts it, and makes the list: the files that the arguments name, and the
//! libraries that `/VERBOSE:LIB` names.

use std::collections::BTreeSet;
use std::ffi::{OsStr, OsString};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::{env, fs, io};

use super::{Finder, unbounded};
use crate::args::{Opt, Unit};
use crate::policy::RustcPolicy;
use crate::toolchain::Toolchain;
use chugun_action::digest::KeyHasher;

/// The file for the list, and the program that links.
const REPORT: &str = "CHUGUN_LINK_REPORT";
const PROGRAM: &str = "CHUGUN_LINK_PROGRAM";

/// Variables that `link.exe` reads more arguments from.
const UNBOUNDED_ENV: &[&str] = &["LINK", "_LINK_"];

/// The files of Visual Studio beside `link.exe` that take part in a link.
const PARTS: &[&str] = &[
    "cvtres.exe",
    "mspdbcore.dll",
    "mspdbsrv.exe",
    "msobj140.dll",
];

/// Arguments that read no file and add no directory.
const ALLOWED: &[&str] = &[
    "/BREPRO",
    "/DEBUG",
    "/DYNAMICBASE",
    "/ENTRY:",
    "/GUARD:",
    "/HIGHENTROPYVA",
    "/INCREMENTAL:NO",
    "/LARGEADDRESSAWARE",
    "/NXCOMPAT",
    "/OPT:",
    "/PDBALTPATH:",
    "/STACK:",
    "/SUBSYSTEM:",
];

/// Adds `link.exe` and its search directories to the key.
pub(super) fn identify(
    h: &mut KeyHasher,
    unit: &Unit,
    toolchain: &Toolchain,
    find: &Finder<'_>,
) -> Result<(PathBuf, Vec<PathBuf>), RustcPolicy> {
    super::check_unset(UNBOUNDED_ENV)?;
    super::check_options(unit, check_option)?;
    // rustc looks for the program with the same code.
    let tool = find_msvc_tools::find_tool(&toolchain.host, "link.exe")
        .ok_or_else(|| unbounded("link.exe is not found"))?;
    let program = tool.path().to_path_buf();
    h.os("link", program.as_os_str());
    find.digest(h, "link", &program)?;
    for part in PARTS.iter().map(|part| program.with_file_name(part)) {
        if part.is_file() {
            find.digest(h, "link-part", &part)?;
        }
    }
    let given = tool.env().into_iter().find(|(name, _)| name == "LIB");
    let libraries = given.map(|(_, value)| value.clone());
    let libraries = libraries.or_else(|| env::var_os("LIB")).unwrap_or_default();
    h.os("libraries", &libraries);
    // The search starts in the working directory.
    let mut search = vec![find.cwd.to_path_buf()];
    search.extend(super::rust_search(unit, toolchain));
    search.extend(env::split_paths(&libraries).filter(|dir| !dir.as_os_str().is_empty()));
    Ok((program, search))
}

fn check_option(opt: &Opt) -> Result<(), RustcPolicy> {
    if opt.flag != "-C" {
        return Ok(());
    }
    let value = opt.value_str();
    let allowed = |arg: &str| {
        let arg = arg.to_ascii_uppercase();
        if ALLOWED.iter().any(|known| arg.starts_with(known)) {
            Ok(())
        } else {
            Err(unbounded(format!("link argument {arg}")))
        }
    };
    match value.split_once('=').unwrap_or((value, "")) {
        ("linker", program) => Err(unbounded(format!("the linker {program}"))),
        ("split-debuginfo", setting) if setting != "packed" => {
            Err(unbounded(format!("-C split-debuginfo={setting}")))
        }
        ("linker-plugin-lto", _) => Err(unbounded("a linker plugin")),
        ("link-arg", arg) => allowed(arg),
        ("link-args", args) => args.split_whitespace().try_for_each(allowed),
        _ => Ok(()),
    }
}

/// The variables that make this program link, see [`stands_in`].
pub fn environment(report: &Path, program: &Path) -> Vec<(OsString, OsString)> {
    vec![
        (REPORT.into(), report.into()),
        (PROGRAM.into(), program.into()),
    ]
}

/// True when rustc started this program in the place of the linker.
#[must_use]
pub fn stands_in(args: &[OsString]) -> bool {
    let first = args.first().map(|arg| arg.as_encoded_bytes());
    env::var_os(REPORT).is_some() && first.is_some_and(|arg| matches!(arg, [b'/' | b'@', ..]))
}

/// Links, and writes the list of the files after a success.
pub fn main(args: &[OsString]) -> ExitCode {
    let (Some(report), Some(program)) = (env::var_os(REPORT), env::var_os(PROGRAM)) else {
        eprintln!("chugun: no linker");
        return ExitCode::FAILURE;
    };
    link(Path::new(&report), &program, args).unwrap_or_else(|e| {
        eprintln!("chugun: cannot run {}: {e}", program.display());
        ExitCode::FAILURE
    })
}

fn link(report: &Path, program: &OsStr, args: &[OsString]) -> io::Result<ExitCode> {
    let mut command = Command::new(program);
    // Without `/Brepro`, the time of the link is in the output.
    command.args(args).args(["/Brepro", "/VERBOSE:LIB"]);
    let out = command.stdin(Stdio::null()).output()?;
    let said = String::from_utf8_lossy(&out.stdout);
    if out.status.success() {
        let mut inputs: BTreeSet<PathBuf> = said.lines().filter_map(searched).collect();
        // The names of the libraries are the only proof that the text is the expected one.
        if !inputs.is_empty() {
            inputs.extend(named(args)?);
            fs::write(report, serde_json::to_vec(&inputs)?)?;
        }
    }
    let mut to = io::stdout().lock();
    for line in said.lines().filter(|line| is_message(line)) {
        writeln!(to, "{line}")?;
    }
    io::stderr().write_all(&out.stderr)?;
    Ok(if out.status.success() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

/// The library of a line such as `    Searching C:\x\kernel32.lib:`. The words around the path depend
/// on the language of Visual Studio.
fn searched(line: &str) -> Option<PathBuf> {
    let line = line.strip_prefix("    ")?;
    let start = line.find(":\\")?.checked_sub(1)?;
    let end = line.to_ascii_lowercase().rfind("lib")?.checked_add(3)?;
    line.get(start..end).map(PathBuf::from)
}

/// `/VERBOSE:LIB` adds lines that rustc would show as a warning. A message has a number.
fn is_message(line: &str) -> bool {
    line.split_once("LNK")
        .is_some_and(|(_, number)| number.starts_with(|c: char| c.is_ascii_digit()))
}

/// The files that the arguments name. A long command is in a file, one argument in a line.
fn named(args: &[OsString]) -> io::Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    for arg in args {
        let text = arg.to_string_lossy();
        if let Some(file) = text.strip_prefix('@') {
            let lines = response(&fs::read(file)?)?;
            found.extend(lines.iter().filter_map(|line| file_of(line)));
        } else {
            found.extend(file_of(&text));
        }
    }
    Ok(found)
}

/// The arguments of a response file, as rustc writes it: UTF-16 with a mark, and quotes.
fn response(bytes: &[u8]) -> io::Result<Vec<String>> {
    let units: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| u16::from_le_bytes(*pair))
        .collect();
    let text = match units.split_first() {
        Some((0xfeff, rest)) => String::from_utf16(rest).map_err(io::Error::other)?,
        _ => String::from_utf8(bytes.to_vec()).map_err(io::Error::other)?,
    };
    let plain = |line: &str| {
        let inner = line.strip_prefix('"').and_then(|l| l.strip_suffix('"'));
        inner.unwrap_or(line).replace("\\\"", "\"")
    };
    Ok(text.lines().map(plain).collect())
}

/// The file that an argument reads: the argument itself, or the value of an option. A library
/// without a directory is one that the search finds.
fn file_of(arg: &str) -> Option<PathBuf> {
    let Some(option) = arg.strip_prefix('/') else {
        let path = Path::new(arg);
        return path.is_absolute().then(|| path.to_path_buf());
    };
    let (name, value) = option.split_once(':')?;
    let writes = ["OUT", "PDB", "IMPLIB", "PDBALTPATH", "MAP", "ILK"];
    let path = Path::new(value);
    let reads = !writes.contains(&name.to_ascii_uppercase().as_str()) && path.is_file();
    reads.then(|| path.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_names_a_library_in_each_language() {
        for (line, path) in [
            (
                "    Searching C:\\x y\\kernel32.Lib:",
                Some("C:\\x y\\kernel32.Lib"),
            ),
            (
                "    \"C:\\x\\a.rlib\" wird durchsucht:",
                Some("C:\\x\\a.rlib"),
            ),
            ("    Recherche de D:\\a.lib :", Some("D:\\a.lib")),
            ("      Found main", None),
            ("Searching libraries", None),
        ] {
            assert_eq!(searched(line), path.map(PathBuf::from), "{line}");
        }
        assert!(is_message("app.o : warning LNK4099: no PDB"));
        assert!(!is_message("Finished searching libraries"));
    }

    #[test]
    fn a_link_argument_that_names_only_the_stored_pdb_path_is_allowed() {
        let link_arg = |arg: &str| Opt {
            flag: "-C".to_owned(),
            value: Some(format!("link-arg={arg}").into()),
        };
        assert!(check_option(&link_arg("/PDBALTPATH:%_PDB%")).is_ok());
        assert!(check_option(&link_arg("/pdbaltpath:app.pdb")).is_ok());
        assert!(check_option(&link_arg("/DEF:exports.def")).is_err());
    }

    #[test]
    fn a_response_file_reads_as_its_arguments() {
        let text = "\"/NOLOGO\"\n\"C:\\\\a \\\"b\\\"\"\n";
        let units = [0xfeff].into_iter().chain(text.encode_utf16());
        let bytes: Vec<u8> = units.flat_map(u16::to_le_bytes).collect();
        assert_eq!(response(&bytes).unwrap(), ["/NOLOGO", "C:\\\\a \"b\""]);
        assert!(response(&[0xff, 0xfe, 0x00, 0xd8]).is_err());
    }
}
