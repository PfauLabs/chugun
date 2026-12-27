//! chugun follows rustc as a debugger. The process stops at each call of a macro to a system
//! function that reads or changes the world, and chugun notes the call before it happens.

use std::ffi::{OsStr, OsString};
use std::io;
use std::os::windows::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::{Mutex, PoisonError};

use chugun_action::run::Attend;
use chugun_seccomp::windows::debug::{Call, FOLLOW, Observer, follow};
use chugun_store::os;

use crate::imports::WINDOWS;
use crate::pe::can_hold_macros;
use crate::{Access, Event};

/// What the compiler itself calls to start a program. A lint of clippy reads what one answers.
const COMPILER: &[&str] = &["CreateProcessW"];
const HOST: &str = "x86_64-pc-windows-msvc";

/// The observation of one rustc process.
pub struct Watch {
    /// Directories of libraries that are no macros.
    system: Vec<PathBuf>,
    seen: Mutex<Option<Vec<Event>>>,
}

impl Watch {
    /// `None` when chugun cannot follow the rustc of `host`.
    ///
    /// # Errors
    /// Returns an error when the directory of the toolchain or of Windows cannot be found.
    pub fn prepare(_store: &Path, sysroot: &Path, host: &str) -> io::Result<Option<Self>> {
        let Some(windows) = std::env::var_os("SystemRoot").filter(|_| host == HOST) else {
            return Ok(None);
        };
        let system = [sysroot, Path::new(&windows)];
        let system = system.map(|dir| Ok(folded(&os::canonical(dir)?)));
        Ok(Some(Self {
            system: system.into_iter().collect::<io::Result<_>>()?,
            seen: Mutex::new(None),
        }))
    }

    /// The variables of the rustc process. Without this one, Windows gives a process with a debugger
    /// a slow heap that finds errors.
    #[must_use]
    pub fn env(&self) -> Vec<(OsString, OsString)> {
        vec![("_NO_DEBUG_HEAP".into(), "1".into())]
    }

    #[must_use]
    pub fn attendant(&self) -> Option<&dyn Attend> {
        Some(self)
    }

    /// Forgets the run before.
    ///
    /// # Errors
    /// Never.
    pub fn clear(&self) -> io::Result<()> {
        self.keep(None);
        Ok(())
    }

    /// The calls of all macros, each one once. `None` when chugun did not follow a rustc to its end.
    #[must_use]
    pub fn events(&self) -> Option<Vec<Event>> {
        self.seen
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn keep(&self, events: Option<Vec<Event>>) {
        *self.seen.lock().unwrap_or_else(PoisonError::into_inner) = events;
    }
}

impl Attend for Watch {
    fn prepare(&self, command: &mut Command) {
        command.creation_flags(FOLLOW);
    }

    fn follow(&self, child: &mut Child) -> io::Result<()> {
        let mut calls = Calls {
            system: &self.system,
            holds_the_compiler: false,
            opened: Vec::new(),
            events: Vec::new(),
        };
        follow(child, &mut calls).or_else(|_| child.kill())?;
        let mut events = calls.events;
        events.sort();
        events.dedup();
        self.keep(calls.holds_the_compiler.then_some(events));
        Ok(())
    }
}

/// Windows compares paths without a difference between large and small letters.
fn folded(path: &Path) -> PathBuf {
    path.to_string_lossy().to_lowercase().into()
}

struct Calls<'a> {
    /// The toolchain comes first.
    system: &'a [PathBuf],
    /// A proxy such as the one of rustup starts rustc as a child, which nobody follows.
    holds_the_compiler: bool,
    /// The library and the path of each file that a macro opened.
    opened: Vec<(PathBuf, PathBuf)>,
    events: Vec<Event>,
}

impl Calls<'_> {
    fn is_of_compiler(&self, library: &Path) -> bool {
        let toolchain = self.system.first();
        toolchain.is_some_and(|dir| folded(library).starts_with(dir))
    }
}

impl Observer for Calls<'_> {
    fn functions(&mut self, library: &Path) -> &'static [&'static str] {
        let file = os::plain(library.to_path_buf());
        let library = folded(&file);
        let name = library.file_name().unwrap_or_default().to_string_lossy();
        let is_driver = name.starts_with("rustc_driver-");
        self.holds_the_compiler |= is_driver;
        if self.is_of_compiler(&file) && (is_driver || name.starts_with("std-")) {
            COMPILER
        } else if self.system.iter().any(|dir| library.starts_with(dir)) || !can_hold_macros(&file)
        {
            &[]
        } else {
            WINDOWS.watched
        }
    }

    fn called(&mut self, call: &Call<'_>) -> io::Result<()> {
        let image = os::plain(call.library.to_path_buf());
        if self.is_of_compiler(&image) {
            let access = Access::Child;
            self.events.push(Event { image, access });
            return Ok(());
        }
        let path = || Ok::<_, io::Error>(call.wide_text(0)?.map(|p| os::plain(p.into())));
        let access = match call.function {
            "GetEnvironmentVariableW" => call.wide_text(0)?.map(Access::Env),
            "CreateFileW" => {
                let path = path()?.unwrap_or_default();
                self.opened.push((image.clone(), path.clone()));
                Some(open(path, call.argument(1)?, call.argument(4)?))
            }
            "GetFileAttributesW" | "GetFileAttributesExW" => path()?.map(Access::Stat),
            "FindFirstFileExW" => path()?.map(search),
            // The answer of a full path rests on nothing but the path.
            "GetFullPathNameW" if path()?.is_some_and(|p| p.is_absolute()) => return Ok(()),
            // The function that it gives has no stub.
            "GetProcAddress" => match call.function_name(1)? {
                Some(name) if WINDOWS.is_harmless(&name) => return Ok(()),
                name => name.map(|name| Access::Effect(format!("GetProcAddress of {name}"))),
            },
            // The standard library makes the pipes of a child process so. An empty name opens the file
            // of a handle again.
            "NtOpenFile" if is_pipe(&call.object_name(2)?) => return Ok(()),
            "GetFinalPathNameByHandleW" => {
                let opened = self.opened.iter().filter(|(by, _)| *by == image);
                let events = opened.map(|(image, path)| Event {
                    image: image.clone(),
                    access: Access::Resolve(path.clone()),
                });
                self.events.extend(events);
                return Ok(());
            }
            _ => None,
        };
        let access = access.unwrap_or_else(|| Access::Effect(effect(call.function).to_owned()));
        self.events.push(Event { image, access });
        Ok(())
    }
}

fn is_pipe(name: &OsStr) -> bool {
    name.is_empty() || name.to_string_lossy().starts_with(r"\Device\NamedPipe\")
}

/// The name of an effect. The lists use the names of Unix for the calls that both have.
fn effect(function: &str) -> &str {
    match function {
        "CreateProcessW" => "posix_spawnp",
        "GetCurrentDirectoryW" | "GetFullPathNameW" => "getcwd",
        "GetEnvironmentStringsW" => "environ",
        other => other,
    }
}

/// What `CreateFileW` does with a path.
fn open(path: PathBuf, access: u64, disposition: u64) -> Access {
    const OPEN_EXISTING: u64 = 3;
    /// The rights to ask for the attributes and to wait.
    const ASK: u64 = 0x0010_0080;
    /// `GENERIC_READ`, and the rights that it stands for.
    const READ: u64 = 0x8000_0000 | 0x0012_0089 | ASK;
    // Both arguments have 32 bits, and the rest of a register or of the stack can hold anything.
    let (access, disposition) = (access & 0xffff_ffff, disposition & 0xffff_ffff);
    if disposition != OPEN_EXISTING || access & !READ != 0 {
        Access::Effect("CreateFileW".to_owned())
    } else if access & !ASK == 0 {
        Access::Stat(path)
    } else {
        Access::Open(path)
    }
}

/// What `FindFirstFileExW` does with a pattern. The standard library lists a directory with
/// `<directory>\*`, and asks for one file by its name.
fn search(pattern: PathBuf) -> Access {
    let text = pattern.to_string_lossy();
    let is_pattern = |text: &str| text.contains(['*', '?', '<', '>', '"']);
    if let Some(dir) = text
        .strip_suffix(['/', '\\', '*'])
        .filter(|_| text.ends_with('*'))
    {
        if dir.ends_with(['/', '\\']) && !is_pattern(dir) {
            return Access::List(dir.into());
        }
    } else if !is_pattern(&text) {
        return Access::Stat(pattern);
    }
    Access::Effect("FindFirstFileExW".to_owned())
}
