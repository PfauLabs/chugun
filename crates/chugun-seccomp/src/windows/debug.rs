//! Follows the calls that the libraries of a child process make to chosen functions, with the
//! interface of Windows for debuggers. The child must start with the flag [`FOLLOW`].
//!
//! The process stops when it loads a library, before the library is bound to its imports. A
//! breakpoint at the entry point of the library stops it again after that and before the code of the
//! library runs. Only callbacks for the local values of a thread run earlier. The one of the
//! standard library does nothing there. Then each import of a chosen function gets the address of a stub instead: a
//! breakpoint and a jump to the function. Only that library calls through its import table, so the
//! calls of the program itself never stop.

use std::ffi::{OsString, c_void};
use std::fs::File;
use std::io;
use std::os::windows::ffi::OsStringExt as _;
use std::os::windows::io::{AsRawHandle as _, FromRawHandle as _, OwnedHandle, RawHandle};
use std::path::{Path, PathBuf};
use std::process::Child;
use std::{mem, ptr};

use windows_sys::Win32::Foundation::{
    DBG_CONTINUE, DBG_EXCEPTION_NOT_HANDLED, EXCEPTION_BREAKPOINT, EXCEPTION_INVALID_HANDLE,
    NTSTATUS,
};
use windows_sys::Win32::Storage::FileSystem::GetFinalPathNameByHandleW;
use windows_sys::Win32::System::Diagnostics::Debug::{
    CONTEXT, CONTEXT_CONTROL_AMD64, CONTEXT_INTEGER_AMD64, CREATE_PROCESS_DEBUG_EVENT,
    ContinueDebugEvent, DEBUG_EVENT, DebugActiveProcessStop, EXCEPTION_DEBUG_EVENT,
    EXIT_PROCESS_DEBUG_EVENT, FlushInstructionCache, GetThreadContext, LOAD_DLL_DEBUG_EVENT,
    ReadProcessMemory, SetThreadContext, WaitForDebugEventEx, WriteProcessMemory,
};
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE, PAGE_READWRITE,
    VirtualAllocEx, VirtualProtectEx,
};
use windows_sys::Win32::System::Threading::{
    DEBUG_ONLY_THIS_PROCESS, INFINITE, OpenThread, THREAD_GET_CONTEXT, THREAD_SET_CONTEXT,
    TerminateProcess,
};

use super::done;

/// The creation flag of a process that [`follow`] can follow. Its own children run free.
pub const FOLLOW: u32 = DEBUG_ONLY_THIS_PROCESS;

/// `int3`
const STOP: u8 = 0xcc;
/// A stub is `int3`, then `jmp [rip + 1]`, one spare byte and the address of the function.
const STUB: u64 = 16;
const JUMP: [u8; 7] = [0xff, 0x25, 1, 0, 0, 0, 0];
const PAGE: u64 = 4096;
/// No name of a function and no text in a call that chugun reads is longer.
const LONGEST: usize = 1 << 16;

/// Decides what to follow, and gets the calls.
pub trait Observer {
    /// The functions whose calls by this library count. An import by number has the name
    /// `<library>#<number>`, in small letters.
    fn functions(&mut self, library: &Path) -> &'static [&'static str];
    /// Runs before the call. The process stands still.
    ///
    /// # Errors
    /// Returns an error when the call cannot be read. The process then ends.
    fn called(&mut self, call: &Call<'_>) -> io::Result<()>;
}

/// A call that is about to happen.
pub struct Call<'a> {
    process: Process,
    context: &'a CONTEXT,
    pub library: &'a Path,
    pub function: &'static str,
    pub thread: u32,
}

impl Call<'_> {
    /// The argument `n`, counted from 0, of a function that takes integers and pointers.
    ///
    /// # Errors
    /// Returns an error when the stack cannot be read.
    pub fn argument(&self, n: u64) -> io::Result<u64> {
        Ok(match n {
            0 => self.context.Rcx,
            1 => self.context.Rdx,
            2 => self.context.R8,
            3 => self.context.R9,
            // The return address comes first, then a place for each argument.
            _ => self.process.number(self.context.Rsp + 8 + 8 * n)?,
        })
    }

    /// The text that argument `n` points to. `None` for a null pointer.
    ///
    /// # Errors
    /// Returns an error when the text cannot be read.
    pub fn wide_text(&self, n: u64) -> io::Result<Option<OsString>> {
        let start = self.argument(n)?;
        if start == 0 {
            return Ok(None);
        }
        let bytes = self.process.until_zero::<2>(start)?;
        let units: Vec<u16> = bytes.into_iter().map(u16::from_le_bytes).collect();
        Ok(Some(OsString::from_wide(&units)))
    }

    /// The path in the `OBJECT_ATTRIBUTES` that argument `n` points to, which a call of the kernel
    /// takes. It starts at an open file when it is no full path.
    ///
    /// # Errors
    /// Returns an error when the path cannot be read.
    pub fn object_name(&self, n: u64) -> io::Result<OsString> {
        let name = self.process.number(self.argument(n)? + 16)?;
        let [low, high] = self.process.read::<2>(name)?;
        let mut bytes = vec![0u8; usize::from(u16::from_le_bytes([low, high]))];
        if !bytes.is_empty() {
            self.process
                .fill(self.process.number(name + 8)?, &mut bytes)?;
        }
        let units = bytes.as_chunks::<2>().0.iter();
        let units: Vec<u16> = units.map(|unit| u16::from_le_bytes(*unit)).collect();
        Ok(OsString::from_wide(&units))
    }

    /// The name of a function in argument `n`. `None` when it is a number.
    ///
    /// # Errors
    /// Returns an error when the name cannot be read.
    pub fn function_name(&self, n: u64) -> io::Result<Option<String>> {
        let start = self.argument(n)?;
        if u16::try_from(start).is_ok() {
            return Ok(None);
        }
        let bytes = self.process.until_zero::<1>(start)?.concat();
        Ok(Some(String::from_utf8_lossy(&bytes).into_owned()))
    }
}

/// Follows `child` to its end. Only the thread that started the child can do this.
///
/// # Errors
/// Returns an error when the child cannot be followed. The child is then ended.
pub fn follow(child: &Child, observer: &mut dyn Observer) -> io::Result<()> {
    attend(child, observer).inspect_err(|_| {
        Process(child.as_raw_handle()).end();
        // The process can end only when no debugger holds it. Best effort: mostly it ended already.
        // SAFETY: the call takes a number only.
        let _ = unsafe { DebugActiveProcessStop(child.id()) };
    })
}

fn attend(child: &Child, observer: &mut dyn Observer) -> io::Result<()> {
    let mut session = Session {
        process: Process(child.as_raw_handle()),
        observer,
        libraries: Vec::new(),
        attached: false,
    };
    let mut failed = None;
    loop {
        let mut event = DEBUG_EVENT::default();
        // SAFETY: the system writes the structure to the local above.
        done(unsafe { WaitForDebugEventEx(&raw mut event, INFINITE) })?;
        let answer = if failed.is_none() {
            session.handle(&event).unwrap_or_else(|e| {
                failed = Some(e);
                session.process.end();
                DBG_CONTINUE
            })
        } else {
            close_file(&event);
            DBG_EXCEPTION_NOT_HANDLED
        };
        // SAFETY: the call takes numbers only.
        done(unsafe { ContinueDebugEvent(event.dwProcessId, event.dwThreadId, answer) })?;
        if event.dwDebugEventCode == EXIT_PROCESS_DEBUG_EVENT {
            return failed.map_or(Ok(()), Err);
        }
    }
}

/// The file of a new process or library, which the debugger must close.
fn close_file(event: &DEBUG_EVENT) -> Option<File> {
    let handle = match event.dwDebugEventCode {
        // SAFETY: the code says which part of the union the system wrote.
        CREATE_PROCESS_DEBUG_EVENT => unsafe { event.u.CreateProcessInfo.hFile },
        // SAFETY: as above.
        LOAD_DLL_DEBUG_EVENT => unsafe { event.u.LoadDll.hFile },
        _ => return None,
    };
    if handle.is_null() {
        return None;
    }
    // SAFETY: the system gives this handle to the debugger, and nothing else owns it.
    Some(File::from(unsafe { OwnedHandle::from_raw_handle(handle) }))
}

/// A library whose calls count.
struct Library {
    path: PathBuf,
    base: u64,
    entry: u64,
    /// The first byte of the entry point, until the breakpoint there is gone.
    first: Option<u8>,
    functions: &'static [&'static str],
    stubs: u64,
}

impl Library {
    /// The number of the stub at `address`.
    fn stub(&self, address: u64) -> Option<usize> {
        let within = address
            .checked_sub(self.stubs)
            .filter(|_| self.stubs != 0)?;
        let number = usize::try_from(within / STUB).ok()?;
        (number < self.functions.len()).then_some(number)
    }
}

struct Session<'a> {
    process: Process,
    observer: &'a mut dyn Observer,
    libraries: Vec<Library>,
    /// True after the breakpoint that Windows itself sets for a debugger.
    attached: bool,
}

impl Session<'_> {
    fn handle(&mut self, event: &DEBUG_EVENT) -> io::Result<NTSTATUS> {
        let file = close_file(event);
        match event.dwDebugEventCode {
            LOAD_DLL_DEBUG_EVENT => {
                // SAFETY: the code says that the system wrote this part of the union.
                let base = unsafe { event.u.LoadDll.lpBaseOfDll };
                let file = file.ok_or(io::ErrorKind::NotFound)?;
                self.load(base as u64, &path_of(&file)?)?;
                Ok(DBG_CONTINUE)
            }
            EXCEPTION_DEBUG_EVENT => {
                // SAFETY: as above.
                let record = unsafe { event.u.Exception.ExceptionRecord };
                match record.ExceptionCode {
                    EXCEPTION_BREAKPOINT => {
                        self.stop(event.dwThreadId, record.ExceptionAddress as u64)
                    }
                    // Windows raises this one for a bad handle only when a debugger is there.
                    EXCEPTION_INVALID_HANDLE => Ok(DBG_CONTINUE),
                    _ => Ok(DBG_EXCEPTION_NOT_HANDLED),
                }
            }
            _ => Ok(DBG_CONTINUE),
        }
    }

    fn load(&mut self, base: u64, path: &Path) -> io::Result<()> {
        let functions = self.observer.functions(path);
        if functions.is_empty() {
            return Ok(());
        }
        let entry = base + u64::from(self.header(base, 16)?);
        if entry == base {
            return Err(io::Error::other("a library without an entry point"));
        }
        let [first] = self.process.read::<1>(entry)?;
        self.process.write(entry, &[STOP], PAGE_EXECUTE_READWRITE)?;
        self.libraries.push(Library {
            path: path.to_path_buf(),
            base,
            entry,
            first: Some(first),
            functions,
            stubs: 0,
        });
        Ok(())
    }

    /// The 32-bit number at `offset` in the optional header of a 64-bit library.
    fn header(&self, base: u64, offset: u64) -> io::Result<u32> {
        let start = base + u64::from(self.process.word(base + 0x3c)?);
        self.process.word(start + 24 + offset)
    }

    fn stop(&mut self, thread: u32, at: u64) -> io::Result<NTSTATUS> {
        let found = self.libraries.iter_mut().find(|library| {
            library.stub(at).is_some() || library.first.is_some() && library.entry == at
        });
        let Some(library) = found else {
            let is_first = !mem::replace(&mut self.attached, true);
            let ours = is_first.then_some(DBG_CONTINUE);
            return Ok(ours.unwrap_or(DBG_EXCEPTION_NOT_HANDLED));
        };
        let thread = Thread::open(thread)?;
        let mut context = thread.context()?;
        if let Some(first) = library.first.take() {
            library.stubs = bind(self.process, library.base, library.functions)?;
            self.process.write(at, &[first], PAGE_EXECUTE_READWRITE)?;
            context.0.Rip = at;
            thread.set(&context)?;
            return Ok(DBG_CONTINUE);
        }
        let function = library.stub(at).and_then(|n| library.functions.get(n));
        // The thread goes on after the breakpoint, with the jump to the function.
        self.observer.called(&Call {
            process: self.process,
            context: &context.0,
            library: &library.path,
            function: function.copied().unwrap_or_default(),
            thread: thread.id,
        })?;
        Ok(DBG_CONTINUE)
    }
}

/// Points each import of one of `functions` at a stub. Returns the address of the stubs.
fn bind(process: Process, base: u64, functions: &[&str]) -> io::Result<u64> {
    let mut stubs = vec![STOP; usize::try_from(STUB).map_err(io::Error::other)? * functions.len()];
    let place = process.reserve(stubs.len())?;
    let start = base + u64::from(process.word(base + 0x3c)?);
    let table = process.word(start + 24 + 112 + 8)?;
    let mut entry = base + u64::from(table);
    while table != 0 && process.word(entry + 12)? != 0 {
        let names = base + u64::from(process.word(entry)?);
        let slots = base + u64::from(process.word(entry + 16)?);
        if names == base {
            return Err(io::Error::other("imports without names"));
        }
        let library = base + u64::from(process.word(entry + 12)?);
        let library = process.until_zero::<1>(library)?.concat();
        let library = String::from_utf8_lossy(&library).to_lowercase();
        for at in (0..).step_by(8) {
            let name = process.number(names + at)?;
            if name == 0 {
                break;
            }
            let text = if name >> 63 == 0 {
                process.until_zero::<1>(base + name + 2)?.concat()
            } else {
                format!("{library}#{}", name & 0xffff).into_bytes()
            };
            let known = functions.iter().zip(stubs.as_chunks_mut::<16>().0);
            for (n, (_, stub)) in (0u64..)
                .zip(known)
                .filter(|(_, (f, _))| f.as_bytes() == text)
            {
                let function = process.read::<8>(slots + at)?;
                let [_, jump @ .., _, _, _, _, _, _, _, _] = stub;
                *jump = JUMP;
                let [_, _, _, _, _, _, _, _, target @ ..] = stub;
                *target = function;
                let address = (place + n * STUB).to_le_bytes();
                process.write(slots + at, &address, PAGE_READWRITE)?;
            }
        }
        entry += 20;
    }
    process.write(place, &stubs, PAGE_READWRITE)?;
    process.protect(place, stubs.len(), PAGE_EXECUTE_READ)?;
    Ok(place)
}

fn path_of(file: &File) -> io::Result<PathBuf> {
    let mut text = vec![0u16; LONGEST];
    let room = u32::try_from(text.len()).map_err(io::Error::other)?;
    // SAFETY: the handle is open, and the system writes at most `room` units to the buffer.
    let length =
        unsafe { GetFinalPathNameByHandleW(file.as_raw_handle(), text.as_mut_ptr(), room, 0) };
    if length == 0 || length >= room {
        return Err(io::Error::last_os_error());
    }
    text.truncate(usize::try_from(length).map_err(io::Error::other)?);
    Ok(OsString::from_wide(&text).into())
}

/// The handle of the child, which lives longer than the session.
#[derive(Clone, Copy)]
struct Process(RawHandle);

impl Process {
    fn read<const N: usize>(self, at: u64) -> io::Result<[u8; N]> {
        let mut bytes = [0u8; N];
        self.fill(at, &mut bytes)?;
        Ok(bytes)
    }

    fn fill(self, at: u64, bytes: &mut [u8]) -> io::Result<()> {
        let (to, size) = (bytes.as_mut_ptr().cast(), bytes.len());
        // SAFETY: the system checks the address in the other process, and it writes at most `size`
        // bytes to the buffer.
        done(unsafe { ReadProcessMemory(self.0, at as *const c_void, to, size, ptr::null_mut()) })
    }

    fn word(self, at: u64) -> io::Result<u32> {
        self.read(at).map(u32::from_le_bytes)
    }

    fn number(self, at: u64) -> io::Result<u64> {
        self.read(at).map(u64::from_le_bytes)
    }

    /// The units of `N` bytes before the first one that is zero.
    fn until_zero<const N: usize>(self, start: u64) -> io::Result<Vec<[u8; N]>> {
        let mut bytes = Vec::new();
        while bytes.len() < LONGEST {
            let at = start + bytes.len() as u64;
            // The next page need not exist, and a unit can lie across the border.
            let room = usize::try_from(PAGE - at % PAGE).map_err(io::Error::other)?;
            let mut part = vec![0u8; room.clamp(N, 256)];
            self.fill(at, &mut part)?;
            bytes.extend_from_slice(&part);
            let units = bytes.as_chunks::<N>().0;
            if let Some(end) = units.iter().position(|unit| *unit == [0; N]) {
                return Ok(units.iter().take(end).copied().collect());
            }
        }
        Err(io::Error::other("a text without an end"))
    }

    /// Writes to memory that has `access` meanwhile.
    fn write(self, at: u64, bytes: &[u8], access: u32) -> io::Result<()> {
        let before = self.protect(at, bytes.len(), access)?;
        // SAFETY: the system checks the address in the other process and only reads `bytes`.
        done(unsafe {
            WriteProcessMemory(
                self.0,
                at as *const c_void,
                bytes.as_ptr().cast(),
                bytes.len(),
                ptr::null_mut(),
            )
        })?;
        self.protect(at, bytes.len(), before)?;
        // SAFETY: the call takes an address of the other process and touches no memory here.
        done(unsafe { FlushInstructionCache(self.0, at as *const c_void, bytes.len()) })
    }

    fn protect(self, at: u64, size: usize, access: u32) -> io::Result<u32> {
        let mut before = 0;
        // SAFETY: the system checks the address in the other process, and it writes the old access to
        // the local above.
        done(unsafe {
            VirtualProtectEx(self.0, at as *const c_void, size, access, &raw mut before)
        })?;
        Ok(before)
    }

    fn reserve(self, size: usize) -> io::Result<u64> {
        let kind = MEM_COMMIT | MEM_RESERVE;
        // SAFETY: the call takes numbers and gives an address of the other process.
        let place = unsafe { VirtualAllocEx(self.0, ptr::null(), size, kind, PAGE_READWRITE) };
        if place.is_null() {
            return Err(io::Error::last_os_error());
        }
        Ok(place as u64)
    }

    fn end(self) {
        // Best effort: a process that ended already refuses.
        // SAFETY: the call takes the handle and a number.
        let _ = unsafe { TerminateProcess(self.0, 1) };
    }
}

/// The system wants this structure at a multiple of 16.
#[repr(C, align(16))]
struct Registers(CONTEXT);

struct Thread {
    id: u32,
    handle: OwnedHandle,
}

impl Thread {
    fn open(id: u32) -> io::Result<Self> {
        // SAFETY: the call takes numbers only.
        let handle = unsafe { OpenThread(THREAD_GET_CONTEXT | THREAD_SET_CONTEXT, 0, id) };
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the handle is valid, and nothing else owns it.
        let handle = unsafe { OwnedHandle::from_raw_handle(handle) };
        Ok(Self { id, handle })
    }

    fn context(&self) -> io::Result<Registers> {
        let mut found = Registers(CONTEXT {
            ContextFlags: CONTEXT_CONTROL_AMD64 | CONTEXT_INTEGER_AMD64,
            ..CONTEXT::default()
        });
        // SAFETY: the thread stands still, and the system writes the structure to the local above.
        done(unsafe { GetThreadContext(self.handle.as_raw_handle(), &raw mut found.0) })?;
        Ok(found)
    }

    fn set(&self, registers: &Registers) -> io::Result<()> {
        // SAFETY: the thread stands still, and the system only reads the structure.
        done(unsafe { SetThreadContext(self.handle.as_raw_handle(), &raw const registers.0) })
    }
}
