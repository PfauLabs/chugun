# Test cache

`chugun test` runs `cargo nextest` with `chugun test-runner` as the runner of each test binary. The runner keeps the result of a test and replays it when every input of the test is unchanged.

## Switch

The cache is off by default. When `CHUGUN_TEST_PUBLISH` is not `1`, the runner starts the binary with `exec` and does not read or write the cache. When it is `1`, the runner reads records and writes records.

| Variable | Meaning |
| --- | --- |
| `CHUGUN_TEST_PUBLISH=1` | Turns the cache on. |
| `CHUGUN_AUDIT=1` | Runs a plain test on each hit and compares the normal form. A difference logs `audit-mismatch` and keeps the plain result. `CHUGUN_TEST_AUDIT` is a synonym. |
| `CHUGUN_TEST_RERUN=1` | Skips the replay of a record. |
| `CHUGUN_STORE` | Store directory. The cache lives in `<store>/tests`. |

## Key

The key of a test holds these fields:

- the digest of the binary and the name of the test;
- the arguments, the working directory, the toolchain digest and the limits of the process;
- the digest of each granted root, with names, type, permission bits, and bytes or link text;
- the digest of each shared image;
- each allowed literal outside the sealed volume, as absent, directory, file digest or unreadable;
- the value of each allowed `sysctl` name and the OS build (`kern.osversion`). On Linux, the key holds `kernel.osrelease`, `kernel.ostype` and `kernel.version` from `/proc/sys/kernel` and the number of CPUs that the process can use;
- the keyed environment.

The key does not hold the removed and the not-keyed environment. `TERM`, `PWD`, `OLDPWD`, `SHLVL`, `_`, `TERM_SESSION_ID`, `RUST_BACKTRACE`, `RUST_LIB_BACKTRACE` and `SSH_*` are removed from the child. The nextest run identifiers and the `CHUGUN_*` switches are not keyed. The paths of the package, the temporary root and the store are tokens.

The mtime of a file is not part of its root digest. A file that is touched but equal gives a hit. The cache rests on three givens:

- The outcome of a test does not depend on the mtime of a granted file.
- The outcome of a test does not depend on how the process is launched: the binary path, `argv[0]` and the signal state.
- The outcome of a test does not depend on the inode, the device, the link count, the owner, the access, change and birth times, the flags or the block count of an allowed path.

Only the sampled plain audit can find a break of a given.

## Run

1. On a miss the runner clones the binary to `<store>/exec/<digest>/` and takes a lease on the path. It holds the shared GC lock while it clones and while it publishes.
2. The runner runs the test fenced, in a new temporary directory. A fence kill makes one retry. The retry has a new temporary directory.
3. A fenced pass is published after the checks below. A fenced failure needs a plain confirm run with the original path, the full environment and no fence. A different normal form gives a `contract` mark and no record.
4. A killed test runs plain and leaves no record. The runner classifies the kill with relaxed profiles and stores the class in a mark: `fork`, `file-test-existence` or `other`.
5. A mark makes the next runs plain. Each 20th run retries the fence.

The checks of step 3 are one pure function, `policy::may_publish`. It refuses when the switch is off, the test was killed, the fence was not available, the attempt is not the first, the inputs moved during the run, a failure is not confirmed, or the verdict differs from an older record.

## Normal form

The normal form removes the timing of `test result:` lines and the thread number of panic lines. The runner replays the stored output and the verdict. A replayed failure prints a banner with the age of the record.

## Records

Records are files under `<store>/tests`: `result` and `list` records, `marks`, `index` and `set`. A record holds the verdict, the output blobs and the key. The runner writes the blobs first, then the record, by a temporary file and a rename. A missing blob is a miss.

`tests/events.log` counts `publish`, `fence-retry`, `fence-killed:<class>`, `fence-unavailable`, `contract-mismatch`, `audit-mismatch` and `flaky`.

The list cache stores the output of `--list` under the full key of a test record. A change of a root moves it.

## Workspace skip

`chugun test` lists the binaries with `cargo nextest list`. It skips each binary whose tests all have a kept successful record. The user filter options `-E` and `--filterset` turn the skip off.

## Limits

- `current_exe` of a fenced test is the exec path. A fenced failure that depends on it is confirmed plain. A fenced pass that differs from the plain result is not found without the audit. This is a residual.
- A test that lists a directory, forks a child or looks up a path outside its roots is killed and runs plain.
- On Linux, the cache needs a kernel that permits a seccomp filter with a listener. In a container that does not, each test runs plain.
- On macOS, the cache needs release 27 or later. Seatbelt of macOS 26 does not kill a test that lists a directory, so a test there can read the state of the volume, such as the free space, and the key does not hold it. On an older release, `host::values` gives no key, and each test runs plain.
- A `#!` script in the ancestors of the runner makes each fenced exec die. The runner grants the script path as a lookup. A future daemon can replace this.
- Records are not known to the store collector. It can remove a blob, and the runner then sees a miss.
