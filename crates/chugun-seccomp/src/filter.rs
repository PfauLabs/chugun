//! The parts of a seccomp filter program. A program runs in the kernel for each system call and
//! gives the action for it.

use std::io;
use std::os::fd::RawFd;

use libc::{BPF_ABS, BPF_JEQ, BPF_JMP, BPF_JSET, BPF_K, BPF_LD, BPF_RET, BPF_W};

/// The architecture that the kernel names for a native call.
#[cfg(target_arch = "x86_64")]
const NATIVE: u32 = 0xc000_003e;
#[cfg(target_arch = "aarch64")]
const NATIVE: u32 = 0xc000_00b7;

const CLONE_THREAD: u32 = 0x0001_0000;

/// Offsets in `struct seccomp_data`.
const NR: u32 = 0;
const ARCH: u32 = 4;
const ARG0_LOW: u32 = 16;

/// Calls that start a process and take no flags.
#[cfg(target_arch = "x86_64")]
const FORKS: &[i64] = &[libc::SYS_fork, libc::SYS_vfork];
#[cfg(target_arch = "aarch64")]
const FORKS: &[i64] = &[];

const KILL: u32 = libc::SECCOMP_RET_KILL_PROCESS;
/// The call fails as on a kernel that does not have it.
pub(crate) const NOT_SUPPORTED: u32 = libc::SECCOMP_RET_ERRNO | libc::ENOSYS.unsigned_abs();

type Program = Vec<libc::sock_filter>;

fn stmt(code: u32, k: u32) -> libc::sock_filter {
    jump(code, k, 0, 0)
}

fn jump(code: u32, k: u32, jt: u8, jf: u8) -> libc::sock_filter {
    libc::sock_filter {
        code: u16::try_from(code).unwrap_or(u16::MAX),
        jt,
        jf,
        k,
    }
}

fn nr(n: i64) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

/// Kills a call of another architecture. The next instructions see the number of the call.
pub(crate) fn start() -> Program {
    let mut p = vec![
        stmt(BPF_LD | BPF_W | BPF_ABS, ARCH),
        jump(BPF_JMP | BPF_JEQ | BPF_K, NATIVE, 1, 0),
        stmt(BPF_RET | BPF_K, KILL),
        stmt(BPF_LD | BPF_W | BPF_ABS, NR),
    ];
    #[cfg(target_arch = "x86_64")]
    {
        /// A call of the x32 ABI has the native architecture and this bit in its number.
        const X32: u32 = 0x4000_0000;
        p.push(jump(BPF_JMP | libc::BPF_JGE | BPF_K, X32, 0, 1));
        p.push(stmt(BPF_RET | BPF_K, KILL));
    }
    #[cfg(not(target_arch = "x86_64"))]
    p.shrink_to_fit();
    p
}

/// Gives `action` for the system call `n`.
pub(crate) fn answer(p: &mut Program, n: i64, action: u32) {
    p.push(jump(BPF_JMP | BPF_JEQ | BPF_K, nr(n), 0, 1));
    p.push(stmt(BPF_RET | BPF_K, action));
}

/// Kills a process that starts another one. A new thread is no process.
pub(crate) fn kill_forks(p: &mut Program) {
    for &n in FORKS {
        answer(p, n, KILL);
    }
    p.push(jump(BPF_JMP | BPF_JEQ | BPF_K, nr(libc::SYS_clone), 0, 3));
    p.push(stmt(BPF_LD | BPF_W | BPF_ABS, ARG0_LOW));
    p.push(jump(BPF_JMP | BPF_JSET | BPF_K, CLONE_THREAD, 1, 0));
    p.push(stmt(BPF_RET | BPF_K, KILL));
}

pub(crate) fn allow_the_rest(p: &mut Program) {
    p.push(stmt(BPF_RET | BPF_K, libc::SECCOMP_RET_ALLOW));
}

/// Installs the filter in the calling process. The answer is the listener descriptor when `flags`
/// asks for one. It makes system calls only, so a forked child may call it.
pub(crate) fn install(program: &[libc::sock_filter], flags: libc::c_ulong) -> io::Result<RawFd> {
    let prog = libc::sock_fprog {
        len: u16::try_from(program.len())
            .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?,
        filter: program.as_ptr().cast_mut(),
    };
    // SAFETY: prctl with PR_SET_NO_NEW_PRIVS takes integer arguments only.
    if unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `prog` points to `program`, which outlives the call. The kernel copies the
    // program and keeps no pointer.
    let fd = unsafe {
        libc::syscall(
            libc::SYS_seccomp,
            libc::SECCOMP_SET_MODE_FILTER,
            flags,
            &raw const prog,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    RawFd::try_from(fd).map_err(|_| io::Error::from(io::ErrorKind::InvalidData))
}

/// True when the kernel can kill a process from a filter.
pub(crate) fn is_supported() -> bool {
    let action = KILL;
    // SAFETY: the kernel reads the local behind the pointer and changes nothing.
    let answer = unsafe {
        libc::syscall(
            libc::SYS_seccomp,
            libc::SECCOMP_GET_ACTION_AVAIL,
            0,
            &raw const action,
        )
    };
    answer == 0
}
