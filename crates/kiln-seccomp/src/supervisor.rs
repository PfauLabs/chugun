//! Linux fence: a seccomp filter sends each path system call of the test to a supervisor
//! thread in this process. The supervisor reads the path from the memory of the test,
//! resolves it, and compares it with the rules. A path outside the rules kills the process
//! group of the test before the call returns.

use std::ffi::OsString;
use std::fmt;
use std::fs::File;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStringExt;
use std::os::unix::fs::FileExt;
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Output};
use std::sync::mpsc;
use std::thread;

use crate::Rules;
use crate::rules::Access;

const PATH_MAX: usize = 4096;
const POLL_MS: i32 = 50;
const X32_SYSCALL_BIT: u32 = 0x4000_0000;
const AUDIT_ARCH_X86_64: u32 = 0xc000_003e;
const CLONE_THREAD: u32 = 0x0001_0000;

#[derive(Clone, Copy)]
struct PathCall {
    nr: i64,
    dirfd: Option<usize>,
    path: usize,
    access: Access,
}

/// The path system calls of `x86_64` and the argument that holds each path. Descriptor calls
/// such as `read` and `fstat` stay in the kernel.
const PATH_CALLS: &[PathCall] = &[
    call(libc::SYS_open, None, 0, Access::Read),
    call(libc::SYS_openat, Some(0), 1, Access::Read),
    call(libc::SYS_openat2, Some(0), 1, Access::Read),
    call(libc::SYS_creat, None, 0, Access::Write),
    call(libc::SYS_execve, None, 0, Access::Exec),
    call(libc::SYS_execveat, Some(0), 1, Access::Exec),
    call(libc::SYS_stat, None, 0, Access::Exists),
    call(libc::SYS_lstat, None, 0, Access::Exists),
    call(libc::SYS_newfstatat, Some(0), 1, Access::Exists),
    call(libc::SYS_statx, Some(0), 1, Access::Exists),
    call(libc::SYS_statfs, None, 0, Access::Exists),
    call(libc::SYS_access, None, 0, Access::Exists),
    call(libc::SYS_faccessat, Some(0), 1, Access::Exists),
    call(libc::SYS_faccessat2, Some(0), 1, Access::Exists),
    call(libc::SYS_readlink, None, 0, Access::Exists),
    call(libc::SYS_readlinkat, Some(0), 1, Access::Exists),
    call(libc::SYS_getxattr, None, 0, Access::Exists),
    call(libc::SYS_lgetxattr, None, 0, Access::Exists),
    call(libc::SYS_listxattr, None, 0, Access::Exists),
    call(libc::SYS_llistxattr, None, 0, Access::Exists),
    call(libc::SYS_chdir, None, 0, Access::Exists),
    call(libc::SYS_inotify_add_watch, None, 1, Access::Exists),
    call(libc::SYS_truncate, None, 0, Access::Write),
    call(libc::SYS_mkdir, None, 0, Access::Write),
    call(libc::SYS_mkdirat, Some(0), 1, Access::Write),
    call(libc::SYS_rmdir, None, 0, Access::Write),
    call(libc::SYS_unlink, None, 0, Access::Write),
    call(libc::SYS_unlinkat, Some(0), 1, Access::Write),
    call(libc::SYS_rename, None, 0, Access::Write),
    call(libc::SYS_rename, None, 1, Access::Write),
    call(libc::SYS_renameat, Some(0), 1, Access::Write),
    call(libc::SYS_renameat, Some(2), 3, Access::Write),
    call(libc::SYS_renameat2, Some(0), 1, Access::Write),
    call(libc::SYS_renameat2, Some(2), 3, Access::Write),
    call(libc::SYS_link, None, 0, Access::Write),
    call(libc::SYS_link, None, 1, Access::Write),
    call(libc::SYS_linkat, Some(0), 1, Access::Write),
    call(libc::SYS_linkat, Some(2), 3, Access::Write),
    call(libc::SYS_symlink, None, 1, Access::Write),
    call(libc::SYS_symlinkat, Some(1), 2, Access::Write),
    call(libc::SYS_setxattr, None, 0, Access::Write),
    call(libc::SYS_lsetxattr, None, 0, Access::Write),
    call(libc::SYS_removexattr, None, 0, Access::Write),
    call(libc::SYS_lremovexattr, None, 0, Access::Write),
    call(libc::SYS_utime, None, 0, Access::Write),
    call(libc::SYS_utimes, None, 0, Access::Write),
    call(libc::SYS_futimesat, Some(0), 1, Access::Write),
    call(libc::SYS_utimensat, Some(0), 1, Access::Write),
    call(libc::SYS_chmod, None, 0, Access::Write),
    call(libc::SYS_fchmodat, Some(0), 1, Access::Write),
    call(libc::SYS_chown, None, 0, Access::Write),
    call(libc::SYS_lchown, None, 0, Access::Write),
    call(libc::SYS_fchownat, Some(0), 1, Access::Write),
    call(libc::SYS_mknod, None, 0, Access::Write),
    call(libc::SYS_mknodat, Some(0), 1, Access::Write),
];

/// Calls that reach a file without a path that the supervisor can see. `clone3` keeps its
/// flags in memory, so the filter cannot tell a thread from a fork; the C library then uses
/// `clone`.
const REFUSED: &[i64] = &[
    libc::SYS_io_uring_setup,
    libc::SYS_clone3,
    libc::SYS_name_to_handle_at,
    libc::SYS_open_by_handle_at,
    libc::SYS_fanotify_init,
];

/// Calls that start a process. The default fence kills the caller.
const FORKS: &[i64] = &[libc::SYS_fork, libc::SYS_vfork];

const fn call(nr: i64, dirfd: Option<usize>, path: usize, access: Access) -> PathCall {
    PathCall {
        nr,
        dirfd,
        path,
        access,
    }
}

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

/// The filter program. It kills a foreign architecture and an x32 call, sends each listed
/// path call to the supervisor, refuses a call that hides a path, and kills a fork.
fn program(deny_fork: bool) -> Vec<libc::sock_filter> {
    use libc::{BPF_ABS, BPF_JEQ, BPF_JGE, BPF_JMP, BPF_JSET, BPF_K, BPF_LD, BPF_RET, BPF_W};
    const NR: u32 = 0;
    const ARCH: u32 = 4;
    const ARG0_LOW: u32 = 16;
    let kill = libc::SECCOMP_RET_KILL_PROCESS;
    let mut p = vec![
        stmt(BPF_LD | BPF_W | BPF_ABS, ARCH),
        jump(BPF_JMP | BPF_JEQ | BPF_K, AUDIT_ARCH_X86_64, 1, 0),
        stmt(BPF_RET | BPF_K, kill),
        stmt(BPF_LD | BPF_W | BPF_ABS, NR),
        jump(BPF_JMP | BPF_JGE | BPF_K, X32_SYSCALL_BIT, 0, 1),
        stmt(BPF_RET | BPF_K, kill),
    ];
    let mut notify: Vec<u32> = PATH_CALLS.iter().map(|c| nr(c.nr)).collect();
    notify.sort_unstable();
    notify.dedup();
    for n in notify {
        p.push(jump(BPF_JMP | BPF_JEQ | BPF_K, n, 0, 1));
        p.push(stmt(BPF_RET | BPF_K, libc::SECCOMP_RET_USER_NOTIF));
    }
    for &n in REFUSED {
        p.push(jump(BPF_JMP | BPF_JEQ | BPF_K, nr(n), 0, 1));
        p.push(stmt(
            BPF_RET | BPF_K,
            libc::SECCOMP_RET_ERRNO | nr(i64::from(libc::ENOSYS)),
        ));
    }
    if deny_fork {
        for &n in FORKS {
            p.push(jump(BPF_JMP | BPF_JEQ | BPF_K, nr(n), 0, 1));
            p.push(stmt(BPF_RET | BPF_K, kill));
        }
        p.push(jump(BPF_JMP | BPF_JEQ | BPF_K, nr(libc::SYS_clone), 0, 3));
        p.push(stmt(BPF_LD | BPF_W | BPF_ABS, ARG0_LOW));
        p.push(jump(BPF_JMP | BPF_JSET | BPF_K, CLONE_THREAD, 1, 0));
        p.push(stmt(BPF_RET | BPF_K, kill));
    }
    p.push(stmt(BPF_RET | BPF_K, libc::SECCOMP_RET_ALLOW));
    p
}

/// The limits of `LIMITS`: umask 022, at most 256 open files, no core file, and each
/// descriptor above 2 closed at exec.
fn limits() -> io::Result<()> {
    let files = libc::rlimit {
        rlim_cur: 256,
        rlim_max: 256,
    };
    let core = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: umask, setrlimit and close_range take integers and pointers to the locals
    // above, and each is an async-signal-safe system call.
    unsafe {
        libc::umask(0o022);
        if libc::setrlimit(libc::RLIMIT_NOFILE, &raw const files) != 0
            || libc::setrlimit(libc::RLIMIT_CORE, &raw const core) != 0
            || libc::syscall(
                libc::SYS_close_range,
                3u32,
                u32::MAX,
                libc::CLOSE_RANGE_CLOEXEC,
            ) != 0
        {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

/// Installs the filter in the calling process and returns the listener descriptor.
fn install(program: &[libc::sock_filter]) -> io::Result<RawFd> {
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
            libc::SECCOMP_FILTER_FLAG_NEW_LISTENER,
            &raw const prog,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    RawFd::try_from(fd).map_err(|_| io::Error::from(io::ErrorKind::InvalidData))
}

/// Sends one descriptor over the socket with system calls only, so a forked child may call it.
fn send_fd(socket: RawFd, fd: RawFd) -> io::Result<()> {
    let mut byte = [0u8; 1];
    let mut iov = libc::iovec {
        iov_base: byte.as_mut_ptr().cast(),
        iov_len: 1,
    };
    let mut space = [0u8; 64];
    // SAFETY: a zeroed msghdr is a valid empty header.
    let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
    msg.msg_iov = &raw mut iov;
    msg.msg_iovlen = 1;
    msg.msg_control = space.as_mut_ptr().cast();
    // SAFETY: CMSG_SPACE and CMSG_LEN only compute sizes. `msg` names a control buffer of
    // `msg_controllen` bytes, so the first header and one descriptor fit in `space`.
    unsafe {
        let one = u32::try_from(size_of::<RawFd>()).unwrap_or(4);
        msg.msg_controllen = (libc::CMSG_SPACE(one) as usize).min(space.len());
        let cmsg = libc::CMSG_FIRSTHDR(&raw const msg);
        if cmsg.is_null() {
            return Err(io::Error::from(io::ErrorKind::InvalidInput));
        }
        (*cmsg).cmsg_level = libc::SOL_SOCKET;
        (*cmsg).cmsg_type = libc::SCM_RIGHTS;
        (*cmsg).cmsg_len = libc::CMSG_LEN(one) as usize;
        libc::CMSG_DATA(cmsg).cast::<RawFd>().write_unaligned(fd);
    }
    // SAFETY: `msg` and the buffers that it names are valid for the call.
    if unsafe { libc::sendmsg(socket, &raw const msg, 0) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn recv_fd(socket: &UnixStream) -> io::Result<OwnedFd> {
    let mut byte = [0u8; 1];
    let mut iov = libc::iovec {
        iov_base: byte.as_mut_ptr().cast(),
        iov_len: 1,
    };
    let mut space = [0u8; 64];
    // SAFETY: a zeroed msghdr is a valid empty header.
    let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
    msg.msg_iov = &raw mut iov;
    msg.msg_iovlen = 1;
    msg.msg_control = space.as_mut_ptr().cast();
    msg.msg_controllen = space.len();
    // SAFETY: `msg` and the buffers that it names are valid for the call.
    if unsafe { libc::recvmsg(socket.as_raw_fd(), &raw mut msg, libc::MSG_CMSG_CLOEXEC) } <= 0 {
        return Err(io::Error::from(io::ErrorKind::UnexpectedEof));
    }
    // SAFETY: the kernel filled `msg`, and the header pointers stay inside `space`.
    let fd = unsafe {
        let cmsg = libc::CMSG_FIRSTHDR(&raw const msg);
        if cmsg.is_null() || (*cmsg).cmsg_type != libc::SCM_RIGHTS {
            return Err(io::Error::from(io::ErrorKind::InvalidData));
        }
        libc::CMSG_DATA(cmsg).cast::<RawFd>().read_unaligned()
    };
    // SAFETY: SCM_RIGHTS gave this process a new descriptor that nothing else owns.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

/// Why the fence did not start.
#[derive(Debug)]
pub enum FenceError {
    /// The channel for the descriptor of the filter.
    Channel(io::Error),
    /// The descriptor of the filter did not arrive.
    Listener(io::Error),
    Spawn(io::Error),
    Panicked,
}

impl fmt::Display for FenceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Channel(e) => write!(f, "socketpair: {e}"),
            Self::Listener(e) => write!(f, "seccomp listener: {e}"),
            Self::Spawn(e) => write!(f, "spawn: {e}"),
            Self::Panicked => f.write_str("the fence supervisor panicked"),
        }
    }
}

impl std::error::Error for FenceError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Channel(e) | Self::Listener(e) | Self::Spawn(e) => Some(e),
            Self::Panicked => None,
        }
    }
}

/// Runs `command` under the fence and waits for it. The command runs in its own process
/// group, so a denial kills the test and each process that it started.
///
/// # Errors
/// Returns why the fence could not start. The program then did not run.
pub fn run(command: &mut Command, rules: Rules) -> Result<Output, FenceError> {
    let (parent, child) = UnixStream::pair().map_err(FenceError::Channel)?;
    let child_fd = child.as_raw_fd();
    let program = program(rules.deny_fork);
    // SAFETY: the closure runs in the forked child before exec. It calls only umask,
    // setrlimit, close_range, prctl, seccomp, sendmsg and close, which are async-signal-safe
    // system calls, and it does not allocate: `program` was built before the fork.
    unsafe {
        command.pre_exec(move || {
            limits()?;
            let listener = install(&program)?;
            send_fd(child_fd, listener)?;
            libc::close(listener);
            Ok(())
        });
    }
    command.process_group(0);
    let (done_tx, done_rx) = mpsc::channel::<()>();
    let supervisor = thread::spawn(move || -> Result<(), FenceError> {
        let listener = recv_fd(&parent).map_err(FenceError::Listener)?;
        serve(&listener, &rules, &done_rx);
        Ok(())
    });
    let out = command.output();
    drop(child);
    let _ = done_tx.send(());
    let served = supervisor.join().map_err(|_| FenceError::Panicked)?;
    let out = out.map_err(FenceError::Spawn)?;
    served?;
    Ok(out)
}

fn serve(listener: &OwnedFd, rules: &Rules, done: &mpsc::Receiver<()>) {
    let fd = listener.as_raw_fd();
    loop {
        let mut poll = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: `poll` is one valid pollfd.
        let ready = unsafe { libc::poll(&raw mut poll, 1, POLL_MS) };
        if ready == 0
            || (ready < 0 && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted)
        {
            if done.try_recv().is_ok() {
                return;
            }
            continue;
        }
        if ready < 0 || poll.revents & (libc::POLLHUP | libc::POLLERR) != 0 {
            return;
        }
        // SAFETY: a zeroed seccomp_notif is the buffer that NOTIF_RECV expects.
        let mut req: libc::seccomp_notif = unsafe { std::mem::zeroed() };
        // SAFETY: `req` is a valid seccomp_notif for the ioctl to fill.
        if unsafe { libc::ioctl(fd, libc::SECCOMP_IOCTL_NOTIF_RECV, &raw mut req) } != 0 {
            continue;
        }
        let allowed = decide(fd, &req, rules);
        if !allowed {
            let pid = i32::try_from(req.pid).unwrap_or(i32::MAX);
            // SAFETY: getpgid and kill take integers only. The test leads its own group, so
            // the group holds the test and each process that it started.
            unsafe {
                let group = libc::getpgid(pid);
                if group > 1 {
                    libc::kill(-group, libc::SIGKILL);
                }
                libc::kill(pid, libc::SIGKILL);
            }
        }
        let resp = libc::seccomp_notif_resp {
            id: req.id,
            val: 0,
            error: if allowed { 0 } else { -libc::EPERM },
            flags: if allowed {
                u32::try_from(libc::SECCOMP_USER_NOTIF_FLAG_CONTINUE).unwrap_or(1)
            } else {
                0
            },
        };
        // SAFETY: `resp` is a valid seccomp_notif_resp for the ioctl to read.
        unsafe {
            libc::ioctl(fd, libc::SECCOMP_IOCTL_NOTIF_SEND, &raw const resp);
        }
    }
}

fn still_valid(fd: RawFd, id: u64) -> bool {
    // SAFETY: `id` is a valid u64 for the ioctl to read.
    unsafe { libc::ioctl(fd, libc::SECCOMP_IOCTL_NOTIF_ID_VALID, &raw const id) == 0 }
}

fn decide(fd: RawFd, req: &libc::seccomp_notif, rules: &Rules) -> bool {
    let nr = i64::from(req.data.nr);
    for c in PATH_CALLS.iter().filter(|c| c.nr == nr) {
        let Some(path) = call_path(req, *c) else {
            return false;
        };
        if !still_valid(fd, req.id) {
            return false;
        }
        let Target::Path(path) = path else {
            continue;
        };
        let own = Path::new("/proc").join(req.pid.to_string());
        let access = effective_access(req, *c);
        if path.starts_with(&own) && matches!(access, Access::Read | Access::Exists) {
            continue;
        }
        if !rules.allows(&path, access) {
            return false;
        }
    }
    true
}

/// An open with a write flag or `O_CREAT` writes, an open with `O_DIRECTORY` lists, and any
/// other open reads. The flags of `openat2` are in memory, so it counts as a write.
fn effective_access(req: &libc::seccomp_notif, c: PathCall) -> Access {
    let flags = match c.nr {
        libc::SYS_open => req.data.args[1],
        libc::SYS_openat => req.data.args[2],
        libc::SYS_openat2 => return Access::Write,
        _ => return c.access,
    };
    let flags = i32::try_from(flags & 0xffff_ffff).unwrap_or(0);
    if flags & (libc::O_WRONLY | libc::O_RDWR | libc::O_CREAT | libc::O_TRUNC) != 0 {
        Access::Write
    } else if flags & libc::O_DIRECTORY != 0 {
        Access::List
    } else {
        Access::Read
    }
}

/// The target of a path call: a descriptor form with an empty path, or a resolved path.
enum Target {
    Descriptor,
    Path(PathBuf),
}

/// The target of the call, or `None` when the path cannot be read.
fn call_path(req: &libc::seccomp_notif, c: PathCall) -> Option<Target> {
    let pid = req.pid;
    let raw = read_string(pid, *req.data.args.get(c.path)?)?;
    if raw.is_empty() {
        return Some(Target::Descriptor);
    }
    let path = PathBuf::from(OsString::from_vec(raw));
    if path.is_absolute() {
        return Some(Target::Path(resolve(pid, &path)));
    }
    let dirfd = c
        .dirfd
        .and_then(|i| req.data.args.get(i))
        .and_then(|a| i32::try_from(*a & 0xffff_ffff).ok())
        .filter(|d| *d != libc::AT_FDCWD);
    let base = match dirfd {
        Some(d) => std::fs::read_link(format!("/proc/{pid}/fd/{d}")).ok()?,
        None => std::fs::read_link(format!("/proc/{pid}/cwd")).ok()?,
    };
    Some(Target::Path(resolve(pid, &base.join(path))))
}

fn read_string(pid: u32, address: u64) -> Option<Vec<u8>> {
    let mem = File::open(format!("/proc/{pid}/mem")).ok()?;
    let mut out = Vec::new();
    let mut buf = [0u8; 256];
    while out.len() < PATH_MAX {
        let at = address.checked_add(u64::try_from(out.len()).ok()?)?;
        let n = mem.read_at(&mut buf, at).ok()?;
        let read = buf.get(..n)?;
        if n == 0 {
            return None;
        }
        if let Some(end) = read.iter().position(|b| *b == 0) {
            out.extend_from_slice(read.get(..end)?);
            return Some(out);
        }
        out.extend_from_slice(read);
    }
    None
}

/// The path that the kernel reaches. `/proc/self` names the test, not the supervisor, and a
/// path under the own `/proc` directory of the test stays as written.
/// Symbolic links resolve for the longest existing prefix, so a link inside a granted tree
/// that points outside it is judged by its target.
fn resolve(pid: u32, path: &Path) -> PathBuf {
    let mut lexical = PathBuf::new();
    for part in path.components() {
        match part {
            Component::RootDir => lexical.push("/"),
            Component::ParentDir => {
                lexical.pop();
            }
            Component::Normal(p) => lexical.push(p),
            Component::CurDir | Component::Prefix(_) => {}
        }
    }
    let own = Path::new("/proc").join(pid.to_string());
    for alias in ["/proc/self", "/proc/thread-self"] {
        if let Ok(rest) = lexical.strip_prefix(alias) {
            lexical = own.join(rest);
        }
    }
    if lexical.starts_with(&own) {
        return lexical;
    }
    let mut existing = lexical.as_path();
    let mut tail = Vec::new();
    loop {
        if let Ok(mut real) = existing.canonicalize() {
            for part in tail.iter().rev() {
                real.push(part);
            }
            return real;
        }
        let (Some(parent), Some(name)) = (existing.parent(), existing.file_name()) else {
            return lexical;
        };
        tail.push(name.to_owned());
        existing = parent;
    }
}
