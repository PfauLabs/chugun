# Fence

The fence is a Seatbelt profile that `sandbox-exec` applies to a test process. The profile denies by default. Each deny kills the process that makes the call. No denial returns an error to the test.

This part describes macOS. The section "Linux design" describes the fence of Linux. On another platform the runner finds no setup and runs each test plain, so the test cache keeps no record there.

## Profile

- `chugun-fence::Grants::render` builds the text. A grant that is a path is absolute and has no quote, backslash or control character.
- The profile denies `file-test-existence` and `process-fork`. A test that looks up a path outside its grants dies. A test that starts a child dies.
- A granted root is a `subpath` rule. A root inside another root gets no rule of its own.
- A denied tree or file is cut out of a root after the root rule. The runner uses this for compile inputs, `target/` and `.git/`.
- Each ancestor of a grant gets existence and metadata. Metadata of an ancestor lets a test canonicalize a granted path. It also shows the mtime and the link count of the ancestor. The key holds each such literal as a kind or a content digest.
- The system spells `/private/tmp/x` also as `/tmp/x`. The first exec of a new file makes the system policy check look up the short spelling. The profile grants the short spelling and the link for existence and metadata.
- The policy check also looks up the interpreter scripts in the command lines of the ancestors of the runner. `chugun-fence::ancestry` finds them and the profile grants them as lookups. A path with spaces is found by joining tokens, because `ps` does not quote. The relative path of a script is resolved against the working directory of its process, which `lsof` gives. A script that `ps` shows by a rewritten process name is not found. A script that replaced itself with another program is not found either, and `cargo` from the Homebrew formula `rustup` is such a script. Such an ancestor kills each fenced exec, so the runner keeps no record. A real agent session has such ancestors, and the cache does not hit there until the path is found.
- `Options::listing` is off by default. It adds `system-info` and metadata of each ancestor. A test needs both to list a directory, to canonicalize a path or to remove a tree. They also show volume statistics and link counts, and these change between runs. A test that lists is killed by default and runs plain without a record.
- `sysctl-read` is allowed by exact name only. There is no prefix rule and no deny-back list. A read of any other name kills the process. The names are the ones that a libtest binary reads in a run, found by delta debugging against a kill profile. Each name has a positive and a negative control: the set runs, and the set without that name is killed. The probe removed each name and checked that `--list`, `--exact` with `--nocapture`, a thread spawn, `available_parallelism` and a panic still ran. The system log does not record `sysctl` denials, so the log did not help.
- The allowed names are below. The key holds the value of each one, read with `chugun_fence::host::values`. The key also holds `kern.osversion`, the OS build, which is not allowed in the profile.

| Name | Reason |
| --- | --- |
| `hw.ncpu` | `std::thread::available_parallelism`, which libtest calls to size the test threads. A `--list` run does not need it. |
| `hw.pagesize_compat` | Process start, before `main`. A run without it is killed, `--list` included. |
| `kern.bootargs` | Process start, before `main`. A run without it is killed, `--list` included. |
| `kern.iossupportversion` | Process start, before `main`. A run without it is killed, `--list` included. |
| `kern.osproductversion` | Process start, before `main`. A run without it is killed, `--list` included. |
| `kern.osvariant_status` | Process start, before `main`. A run without it is killed, `--list` included. |
| `security.mac.lockdown_mode_state` | Process start, before `main`. A run without it is killed, `--list` included. |

- A name outside this table is a new input. Add it only with its value in the key.

## Givens

The test cache rests on three givens. The audit that runs a plain test sometimes is the only check that finds a break of one.

- The outcome of a test does not depend on the mtime of a granted file. The key leaves the mtime out of the root digest.
- The outcome of a test does not depend on how the process is launched: the binary path, `argv[0]` and the signal state.
- The outcome of a test does not depend on the inode, the device, the link count, the owner, the access, change and birth times, the flags or the block count of an allowed path.

## Process state

The runner starts the test through `/bin/sh`. The shell sets umask 022, 256 open files and no core file, and closes each descriptor above 2. The key holds these values.

## Exec directory

`chugun_fence::exec::clone_binary` copies the binary to `<store>/exec/<digest>/<file name>` and hashes the copy. The directory holds the file only. The caller leases the directory path with `Lease::hold_path`, and the collector removes unleased directories.

`current_exe` of a fenced test is the exec path. A test that checks its own path fails fenced. The runner confirms each fenced failure with a plain run before it keeps a record.

## Linux design

The fence of Linux is a seccomp filter with a supervisor. It runs on `x86_64` and `aarch64`.

### Requirement

A Linux fence must give the same guarantee as Seatbelt. Each access outside the grants kills the test before the test sees an answer. An access is an open, an exec, a metadata read or an existence check of a path. An error such as `ENOENT` or `EACCES` is not enough. A test can read an error and still pass, and a plain run of the same test can read the file. The record would then hold a verdict that a plain run does not give.

### Options

- **bwrap**. Mount namespaces show only the granted paths. An access to another path gets `ENOENT`, and nothing kills the test. bwrap alone does not meet the requirement. It can give the namespace layer under another mechanism.
- **Landlock**. The kernel denies an open or an exec outside the rule set with `EACCES`. It does not cover a metadata read or an existence check, and it does not kill. Landlock alone does not meet the requirement.
- **fanotify permission events**. `FAN_OPEN_PERM` and `FAN_OPEN_EXEC_PERM` stop an open or an exec until a listener answers. A listener needs `CAP_SYS_ADMIN`, which a CI container does not have. There is no event for `stat`, `access` or `readlink`, so an existence check is not seen. fanotify does not meet the requirement.
- **seccomp user notification** (`SECCOMP_RET_USER_NOTIF`, Linux 5.0, `SECCOMP_USER_NOTIF_FLAG_CONTINUE` from 5.5). A filter sends each path syscall to a supervisor: `open`, `openat`, `openat2`, `execve`, `execveat`, `stat` and its variants, `statx`, `access`, `faccessat`, `faccessat2`, `readlink`, `readlinkat`, `chdir`, `mkdir`, `unlink` and `rename` and their `at` forms. The supervisor reads the path from the memory of the test, resolves it against the working directory or the directory descriptor, and compares it with the grants. A granted path continues. Any other path makes the supervisor kill the process group of the test with `SIGKILL` before it answers. Descriptor syscalls such as `read`, `write` and `fstat` stay in the kernel. The mechanism needs no privilege after `PR_SET_NO_NEW_PRIVS`. This option meets the requirement.

### Choice

The fence uses seccomp user notification, with bwrap as an optional namespace layer.

- The kill path is the same as on macOS. The runner sees `SIGKILL`, keeps no record, and runs the test plain.
- `SECCOMP_USER_NOTIF_FLAG_CONTINUE` checks the path before the kernel reads it again. A second thread of the test can change the path memory between the two reads. The fence guards against a test that reads an input by accident, not against a hostile test, so this gap is accepted. `SECCOMP_IOCTL_NOTIF_ADDFD` (Linux 5.9) closes the gap for `open`: the supervisor opens the file and gives the descriptor to the test.
- The grants, the key and the givens stay as they are. The host values of the key come from `/proc/sys/kernel` and the CPU count.

### Cost

Each path syscall of the test makes two context switches and one read of the test memory. That is about 5 to 20 µs. A libtest binary makes some hundred path syscalls at start, and a test that reads assets makes some thousand. The fence then adds 1 to 50 ms for each test process. A test with more path syscalls is slower fenced than plain, and the runner can mark it to run plain.

### Implementation

The crate `chugun-seccomp` holds the fence. It is the only crate of the workspace with `unsafe` code, and its lints require a `// SAFETY:` comment on each `unsafe` block.

- The child installs the filter after `fork` and before `exec`. It sends the listener descriptor to the supervisor thread over a socket pair.
- The supervisor reads the path from `/proc/<pid>/mem` and resolves it. `/proc/self` and `/proc/thread-self` resolve to `/proc/<pid>`. A call without a path runs, because it fails. The standard library of Rust makes such a call to find out whether the kernel has `statx`.
- The rules are `Rules` of `chugun-seccomp/src/rules.rs`, with the access kinds read, write, exists, list and exec. The grants come from the same `Grants` and `Options` as the Seatbelt profile.
- `/usr` is no grant, other than on macOS. There, the key holds the OS build, and only an update of the system changes `/usr`. On Linux a package manager changes it at any time. The shared libraries of the test are grants of their own, and the key holds their digests. A test that reads another file of a package, such as a time zone, runs plain.
- A denied path kills the process group with `SIGKILL`. A `fork`, a `vfork` or a `clone` without `CLONE_THREAD` gets `SIGSYS` from the filter. The same holds for a call whose answer no key holds: `statfs`, `fstatfs`, `sysinfo`, `uname`, `socket`, the System V and POSIX queues, `ptrace` and `process_vm_readv`. `clone3`, `io_uring_setup`, the handle calls and `fanotify_init` return `ENOSYS`.
- The runner reads `SIGKILL` and `SIGSYS` as a denial.
- The loader looks for each library in every directory of `LD_LIBRARY_PATH`. Cargo puts build directories there. The runner removes each directory that holds no library of the test.

The test `chugun-fence/tests/seccomp.rs` runs the probe tests of the Seatbelt fence. A granted read, a temporary file, a thread and a panic run. A read outside the grants, a fork, a listing of a root, a socket, and a question about the free space, the memory or the host name kill. A listing grant and the relaxed options remove only their own kill.

Gaps:

- The kernel reads the path again after the supervisor lets the call continue. Another thread of the test can change the path between the two reads. The supervisor does not stop this race.
- A test can read all files of its own `/proc` directory, such as its memory use. The standard library reads the cgroup there.
- A `stat` of an ancestor of a granted path continues, so the test sees the metadata of the ancestor.
- `realpath` and `canonicalize` continue on granted paths.
- `openat2` is a write for the rules, because the supervisor does not read its flags from the `open_how` structure.

### Open points

- The default seccomp profile of Docker must allow `seccomp(SECCOMP_SET_MODE_FILTER)` with `SECCOMP_FILTER_FLAG_NEW_LISTENER`. When the call fails, the fence is unavailable and the runner runs each test plain.
