# chugun as RUSTC_WRAPPER

chugun caches the result of one rustc call. This document describes the M2a wrapper. It runs as one process and has no coordinator.

## Use with Cargo

```
export RUSTC_WRAPPER=<path>/chugun
export CHUGUN_STORE=<store directory>
cargo build
```

- `CHUGUN_STORE` sets the store directory. The default is `~/Library/Caches/chugun` on macOS `%LOCALAPPDATA%\chugun` on Windows, and `$XDG_CACHE_HOME/chugun` elsewhere.
- `CHUGUN_LOG_FILE` sets the log file. The default is `<store>/chugun.log`. `CHUGUN_LOG=off` stops logging.
- `CHUGUN_AUDIT=1` treats each hit as a miss. See "Audit".
- `CHUGUN_STRICT=1` makes an internal chugun error fail the rustc call with exit status 70 and a message. See "Fail-open".
- `CHUGUN_ALLOWLIST=<file>` replaces the global proc-macro allowlist.
- Cargo can run the wrapper with `CARGO_INCREMENTAL=0` or without it. See "Incremental compilation".

`chugun explain <crate>` prints the last log lines of a crate. For each unit it also compares each record with the one before it, and names the files, the variables and the dependencies that differ.

The log has one line per wrapper decision: `<ms> pid=<pid> <event> label=<name> <detail>`.

| Event | Meaning |
|---|---|
| `hit` | Outputs came from the store. Detail is `K1`. |
| `miss-published` | rustc ran and the result is now in the store. |
| `miss-unpublished` | rustc ran. A publish gate refused the result. Detail is the reason. |
| `miss-failed` | rustc failed. Nothing is stored. |
| `miss-error` | rustc ran. A store write failed. The build result is valid, unless `CHUGUN_STRICT=1`. |
| `passthrough` | Policy: the call is not cacheable. Detail has `reason=policy:<name>`. |
| `audit-ok` | `CHUGUN_AUDIT=1`: rustc ran and its outputs equal the cached ones. |
| `seeded` | An edited unit starts from the incremental state of another target directory. Detail names that directory. The next line of the unit is the result. |
| `degraded` | The build result is right, but a later step failed. Detail names the step. It costs a later hit or disk space. |
| `collected` | A collection ran in the background. Detail is what it deleted, or why it failed. |
| `audit-failure` | `CHUGUN_AUDIT=1`: an output differs. Detail names the first file and byte. |
| `fallback` | An internal error happened before rustc started. chugun ran plain rustc. Detail has `reason=internal:<stage>`. |

## What the wrapper caches

The wrapper caches a rustc call only when all of these hold.

- The crate type is `lib` or `rlib`, or the unit is an executable: `--crate-type bin`, or a test harness (`--test`, which has no crate type). See "Executables". A check, which emits no link output, can also have the type `cdylib`, `dylib` or `staticlib`. A `proc-macro` crate is cached too, under the rules of an executable. Its output is the dynamic library.
- `--emit` lists only `link`, `metadata` and `dep-info`, and includes `dep-info`.
- Every flag is known. `-C lto`, `-C target-cpu=native` and profile flags pass through. A `-l static` library must be a `.a` file in a `-L native` directory. K1 holds each such file.
- A `-L` kind other than `dependency`, `crate` and `native` (including a bare `-L dir`) runs plain rustc. So does `--sysroot`.
- Only these `-Z` flags are known: `unstable-options`, `macro-backtrace`, `binary-dep-depinfo`, `threads`, `checksum-hash-algorithm`, `embed-metadata`, `share-generics`, `cache-proc-macros` and `terminal-urls`, and `codegen-backend` with a plain backend name. Cargo adds `-Z terminal-urls=yes` when its terminal shows links. The flag changes only the text of diagnostics, and the key holds it. A backend path runs plain rustc. The toolchain identity covers the backend libraries of the sysroot. `share-generics` changes only which generic instances a crate exports. A crate decides this from its own flag and from the metadata of the libraries that it loads, and the record reads those libraries. The lint level flags `--allow`, `--warn`, `--deny` and `--forbid` are known. `--jobs-frontend` is the new name of `-Z threads`. `--jobs-frontend`, `-Z threads` and `-Z cache-proc-macros` never reach rustc, see below.
- The environment holds no `LD_PRELOAD` and, on macOS, no `DYLD_*` variable except `DYLD_FALLBACK_LIBRARY_PATH`. `LD_PRELOAD`, `DYLD_INSERT_LIBRARIES`, `DYLD_LIBRARY_PATH` and `DYLD_FRAMEWORK_PATH` can be there with an empty value, which changes nothing. Other variables act also when they are empty: `DYLD_PRINT_LIBRARIES` prints into the diagnostics of rustc.
- The target is a built-in triple, or a JSON file that chugun can read.

Builds of dynamic libraries and static libraries, and all probe calls (`-vV`, `--print`), pass through. Each compile runs without `-Z threads` and `--jobs-frontend`, and the key does not hold them. A front end with more than one thread can give other bytes for the same source. A second run of one key then makes a new blob, and each unit that loads it keys on its digest, so the misses go up the graph. A serial front end gives one blob for one key, also for a compile that passes through, such as a proc-macro dylib. Each compile also runs without `-Z cache-proc-macros`. The flag keeps the output of each derive macro in the incremental state (`rustc_expand/src/proc_macro.rs`). rustc does not know which files and variables the macro read. So such a state is right only in the worktree that made it, and rustc drops a state that has another value of the flag. Without the flag, an edited unit runs its derive macros again and can start from the state of another worktree. Without state, the flag does nothing. A check (`--emit=dep-info,metadata`) of a binary, a test harness, a dynamic library or a static library is cached like a library check.

## Executables

An executable is a `bin` crate (also an example or a build script) or a test or bench harness. The wrapper caches the compile and the link as one action. The record holds the executable, the object files of its debug map, and the dep-info file.

K1 holds the same parts as for a library, and these parts in addition.

- The linker identity: the digest of the linker program (`-C linker`, or `cc` from `PATH`), its `--version` text, and the digests of the `ld` and `clang` programs that it names. A switch of Xcode changes K1. "Links on Linux" has the parts of a GNU linker.
- On macOS, the SDK: the real path of `SDKROOT` or of `xcrun --show-sdk-path --sdk macosx`, and the digests of `SDKSettings.json` and `usr/lib/libSystem.tbd`. The answers of `xcrun`, `cc` and `ld` are kept in `<store>/answers/` for the version and the tool directories of Xcode, the version of the system and the environment. Tools outside Xcode and `/usr/bin` are asked on each link. `MACOSX_DEPLOYMENT_TARGET` and `SDKROOT` are key environment variables already. These digests are a cheap pre-filter. The exact SDK inputs are read facts, see "Linker inputs".
- On macOS, the libraries named by `-l`: a `-L native` directory file, or the SDK file that `ld` finds. A `.dylib` or `.tbd` file in a `-L native` directory is a key input, like a `.a` file.
- The path of the output directory and the path of each `--extern` file, with root tokens, because the debug map holds them.
- For a stable toolchain, the digest of each `.rlib` in the `-L dependency` directories that rustc can load. See "Lineage". An `.rmeta` does not stand for its `.rlib`, because the link reads the rlib bytes.

On nightly, binary dep-info lists every `.rlib` that the link loaded, also the transitive ones. Each one is a `file` read of the record.

These inputs make the call a pass-through, with the reason `policy:unbounded-link-input`.

- The host is neither `*-apple-darwin`, `*-linux-gnu` nor `*-windows-msvc`, or `--target` differs from the host.
- The output directory has no `build` or `deps` ancestor.
- `COMPILER_PATH` or `GCC_EXEC_PREFIX` is set. They change which tools the driver finds.
- `LIBRARY_PATH` has a relative or empty entry. Such an entry names a directory below the working directory, which the key does not hold.
- The `ld` of the linker cannot report the files that it reads. On macOS, this is each linker other than ld64.
- `-C split-debuginfo=packed`, `-C linker-flavor` or `-C link-self-contained` is set.
- A `-C link-arg` or `-C link-args` value is not one of these forms: `-Wl,-dead_strip`, `-Wl,-export_dynamic`, `-Wl,-undefined,dynamic_lookup`, `-Wl,-headerpad,<number>`, `-Wl,-stack_size,<number>`, `-Wl,-rpath,<string>`. Other forms could read a file or change the search path. Linux has a list of its own, see "Links on Linux".
- A `-l` kind other than the default, `dylib` and `framework`, or a name that no native directory and no SDK file provides.
- A linked dynamic library that is not an allowlisted proc macro (see "Publish gates").

### Linker inputs

The wrapper adds `-C link-arg=-Wl,-dependency_info,<file>` to every executable compile. The file is private, in `<store>/tmp`, and chugun removes it after the call. The flag changes no output byte. The tests compare the executables with a plain build that has no such flag. ld64 writes one record per input file that it opened (`.tbd`, `.dylib`, `.a`, `.o`, framework files), one per path that it probed without a result, and the output file.

After a successful run the record gets these reads.

- A `file` read with the digest for each input file. Object files in the output directory are the objects of this run and are skipped. A path that dep-info already lists stays one read.
- An `absent` read for each probed path that does not exist. A new file at such a path, for example a dylib that shadows a `.tbd`, then makes the call a miss.

A file that changed while the linker ran, or a probed path that exists after the run, stops the publish with `raced`. A report that is missing, truncated or has an unknown record stops the publish with `reason=link-report-unreadable`. The build result stays valid in both cases.

`LIBRARY_PATH` with absolute entries is allowed, and its value is part of K1. The reads alone are not enough: another directory order could find a library that the record never probed, and every read would still hold. With the value in K1, a record serves only the same search order. Xcode `git` hooks set this variable, so they no longer pass through.

### Links on Linux

ld, gold, lld and mold take `--dependency-file=<file>`. The wrapper adds it in place of `-dependency_info`. The file is a rule for make that names each file that the linker opened, and one empty rule for each of these files. A report whose two lists differ, or with a path that make would quote, stops the publish with `reason=link-report-unreadable`.

No GNU linker names the paths that it did not find. The wrapper derives them. A search can visit these directories: the ones that `cc -print-search-dirs` names, the `SEARCH_DIR` entries of the script of GNU ld, the entries of `LIBRARY_PATH`, the `-L native` directories, and the library directory of the toolchain. For each input file in one of these directories, the record reads every path with the same name in the other ones. For `lib<name>.so` it also reads `lib<name>.a`, and the reverse. Each path gives a `file` or an `absent` read. A search directory that does not exist gives one `absent` read. So a library that appears earlier in the search is a miss.

K1 holds these parts of the linker.

- The compiler driver with its `--version` text and the configuration files that this text names, `collect2`, the linker plugin and the `specs` file of gcc.
- The `ld` of the driver, or the linker of `-fuse-ld`, with its `--version` text and the shared libraries that it loads, such as `libbfd`. Without `-fuse-ld`, rustc can choose the lld of the toolchain, so K1 also holds that one.
- The search directories, and each variable that starts with `NIX_`, which the compiler driver of Nix reads.

These inputs make the call a pass-through on Linux: `LD_RUN_PATH`, `LDEMULATION` or `CCC_OVERRIDE_OPTIONS` in the environment, a linker without `--dependency-file`, a `-C split-debuginfo` other than `off`, and a link argument that is not on the list in `link/gnu.rs`. The list has the arguments that read no file and add no search directory, such as `-fuse-ld=mold`, `-Wl,-z,<word>`, `-Wl,--as-needed`, `-Wl,-rpath,<path>` and `-l<name>`.

### Links on Windows

`link.exe` of Visual Studio writes no list of its input files. So chugun takes its place: the wrapper adds `-C linker=<chugun>`, and rustc starts chugun as the linker. chugun then starts the real `link.exe` with the same arguments and with `/Brepro` and `/VERBOSE:LIB`.

- `/Brepro` keeps the time of the link out of the output. Executables of different worktrees are byte-equal, also with a plain build that has this argument.
- `/VERBOSE:LIB` names each library that the linker searched. The words of these lines depend on the language of Visual Studio, so chugun takes only the path from them. The report also holds each file that an argument names: the objects, the libraries, and the values of options such as `/DEF:` and `/NATVIS:`. Without a library line, chugun writes no report, and the result is not published.
- rustc gets only the lines with a number of a linker message, such as `LNK4099`.
- The other places of a library come from the same rule as on Linux. The search visits the working directory, the `-L native` directories, the library directory of the toolchain, and the entries of `LIB`.

chugun finds `link.exe` with `find-msvc-tools`, the same code as in rustc. K1 holds the path and the digest of `link.exe`, the digests of the programs and libraries beside it that take part in a link, and the value of `LIB`.

These inputs make the call a pass-through on Windows: the variables `LINK` and `_LINK_`, each `-C linker`, a `-C split-debuginfo` other than `packed`, and a link argument that is not on the list in `link/msvc.rs`.

The PDB file, the import library and the `.exp` file are outputs of the record. A PDB file always names the object files of its link, so two builds never give the same bytes. An audit does not compare it. The paths in it do not tie the record to its worktree, because only a debugger reads them. The names of the source files in it are the remapped ones.

### Paths in executables

The wrapper adds `--remap-path-prefix` for the working directory and the profile directory, as for libraries. On macOS it also adds `-C link-arg=-Wl,-oso_prefix,<profile directory>/`. The linker then writes each object of the debug map relative to the profile directory, for example `build/app/<hash>/out/app.app.<hash>-cgu.0.rcgu.o`. Executables of different worktrees are byte-equal. K1 holds a marker for this flag.

With `-C strip`, rustc runs a tool on the linked file: the `rust-objcopy` of the toolchain, or `/usr/bin/strip` in older versions. K1 holds the digest of each one. When the tool fails, rustc gives a warning and keeps the file as it is. Such a result is not published.

### Debug information

The default `-C split-debuginfo` of macOS is `unpacked`. The executable then holds a debug map, and the object files stay in the output directory. A hit delivers the object files too. The files that the run wrote and that match `<executable name>.*.rcgu.o` are outputs of the record. Cloned files share disk blocks, so this costs almost no disk space. Without the objects, backtraces and debuggers would lose line information.

Because of `-oso_prefix`, a debugger finds the objects only when its working directory is the profile directory (`target/debug`). Start `lldb` from there and add the source map from "Paths":

```
cd target/debug
lldb build/app/<hash>/out/app
```

`-C split-debuginfo=packed` needs `dsymutil`, which chugun does not bound, so it passes through.

### Delivery

A hit removes the old file and clones the blob, so a hard link that Cargo made for the uplifted binary keeps the old content. A hit does not deliver an executable or an object file again when the path already holds a plain file with the same digest and the same execute bits. The file keeps its inode and its time stamps. Libraries are still delivered on every hit, because Cargo tests their time stamps.

### Latest binary

A record of an executable has a `group`: `<package>/<crate name>/<bin|test>:<source directory>/<profile directory>`. The function `chugun_action::retention::superseded` returns the records that a newer record of the same group replaces, except the records that a live root references. `chugun gc` calls it (`docs/STORE_GC.md`). A publish never calls it.

## Fail-open

Every fallback to plain rustc has one typed reason. The log line holds `reason=<key>` and the message. The store counts each reason: `<store>/stats/fallbacks` has one reason key per line.

There are two kinds of reason.

- `policy:*` means that chugun decided not to cache the call. Examples: `policy:unsupported-codegen-option`, `policy:proc-macro-not-allowlisted`. The log event is `passthrough`. These decisions never fail a build.
- `internal:<stage>` means a chugun error. The stage is `setup`, `key`, `lookup`, `deliver` or `publish`. The log event is `fallback`.

An internal error before rustc starts leads to plain rustc with the original arguments. A panic does the same. After rustc starts, chugun never runs it again, except after a break that a state from another worktree can cause (see "State from another worktree"). A publish error goes to the log as `miss-error`, and the exit status of rustc stays. A hit that fails part way also runs plain rustc, which overwrites the partial files.

With `CHUGUN_STRICT=1`, an internal error fails the call: chugun prints the reason on stderr and exits with status 70. A `miss-error` also fails the call. Policy reasons stay non-fatal.

## Key phases

A key is a pure function of an input snapshot (`key::KeyInput`). The module `key` reads no file and no environment variable. The module `key::gather` fills the snapshot. Every key starts with the action kind, `rustc-compile/<producer identity>`. The build script computes the producer identity from the key-relevant adapter sources. The rustc identity is a separate key part.

Phase 1 is `K1`, a digest of the declared inputs:

- the `rustc -vV` text, the digest of the rustc driver, and the digests of the standard library files for host and target;
- the target-spec file digest;
- the full normalized argument list, without `--out-dir`, with `--cfg` and `--check-cfg` sorted;
- the digest of each `--extern` file, the kind and tokenized path of each `-L` directory, and the archive digests of all `.a` files in every `-L native` directory. An archive digest sets the date field of each member header to zero before it hashes the file. On macOS, `ranlib` writes the time of the run into the date of the symbol table member, so each run of a build script that compiles C gives another archive. No linker and no rustc reads the date field. A file that does not parse as an archive hashes as its bytes. The recheck after the run still compares the bytes;
- on stable only: the digests of the `.rmeta`, `.rlib` (when no `.rmeta` exists) and dynamic library files in the search directories that rustc can load. See "Lineage";
- the digest of the allowlist texts;
- keyed digests of the environment variables that rustc reads on its own, and of the `CARGO_*` variables that Cargo sets for rustc (`gather::CARGO_SETS`). Any other `CARGO_*` variable, such as one that a wrapper script exports, is no key input. A unit that reads it with `env!` or `option_env!`, or through a macro, has an `env` read of it;
- the digest of the crate root file, and the path of the sysroot;
- the path mode, which names the token that stands for the working directory (see "Paths"), or `pinned` and the Cargo home and working directory paths.

The flags that the wrapper adds (`-Zbinary-dep-depinfo` on nightly, and the remap flags) are not part of the argument list. The options that shape only rendered diagnostics are not part of it either: `--color`, `--diagnostic-width`, `-Z terminal-urls` and the parts `diagnostic-rendered-ansi`, `diagnostic-unicode` and `diagnostic-short` of `--json`. A record whose stderr holds a diagnostic has a derived read `rustc-rendering/v1` of these options. A record with only artifact notices serves every terminal. The channel, the allowlist digest and the path mode stand for them in K1.

Phase 2 is the read set of a record. A hit needs one record whose reads all hold. See `ACTION_RECORD.md`.

On nightly, the wrapper always adds `-Zbinary-dep-depinfo`. Rustc then lists in dep-info each rmeta, rlib and dynamic library that it loaded. Each of them is a `file` read with a digest. K1 does not hold the content of the search directories, so a directory with extra files gives the same K1 and the same hit. One K1 can have several records, and a hit needs the record whose reads hold. A file that rustc did not load cannot change the result, with one exception: rustc fails when two files with the same name match in two search directories. The record holds one `unique` read. It states that no `-L dependency` or `-L crate` directory holds a file with the name of a loaded library, except at the loaded path. Chugun and plain Cargo builds are not interchangeable on nightly, because the flag is a tracked option.

Cargo does not need the library entries that the flag adds. Cargo checks each listed path on every later call, so the entries make each call slower. For mcrs, a Cargo call with no work took 4.0 s with the entries and 1.2 s without them. After a successful run, chugun therefore replaces the dep-info file with the text that rustc writes without the flag. chugun removes only these entries: a library in the sysroot, an `--extern` file, and a library in a `-L dependency` directory. Cargo builds each of these files in an earlier unit, or takes it from the toolchain, so the unit graph of Cargo already orders the rebuild. The record keys on the full text. The record stores the replaced text, and a hit writes it. When the caller passes `-Zbinary-dep-depinfo`, the file stays as rustc wrote it.

## Incremental compilation

A unit with `-C incremental` is looked up like any other unit. K1 holds the option without its path, because an incremental compile splits a crate into other codegen units.

- On a miss, rustc runs with incremental compilation, as with plain Cargo. chugun gives each unit its own state directory, `<incremental directory of Cargo>/<crate><extra-filename>/`, by a last `-C incremental` option. Since Cargo 1.100, a build script and a program have no extra file name, so the name ends with the hash in the path of the output directory. Else the build scripts of all members would share one directory. `cargo clean -p` removes it, because its name starts with the crate name.
- chugun publishes the result only when the unit has no state in this target directory. The compile then reuses nothing, so its result depends only on the inputs that the key and the record hold. A session that a kill cut short does not count as state, because rustc never reads it. chugun looks for state again just before the compile.
- After a hit, chugun puts a mark into the state directory. The next miss there follows an edit, and its result is not published. An edit thus adds nothing to the store, and the log has `miss-unpublished an incremental compile after an edit`.
- A hit brings no state. The first edit of a delivered unit starts from the state of another target directory, when rustc can use it. See "State from another worktree". Without such a state, it compiles the whole crate. Each later edit is incremental.

### State from another worktree

rustc keeps a hash of its options in the state, and it drops a state with another hash. `--remap-path-prefix` puts the path of the worktree into this hash. From 1.98, `-Zremap-cwd-prefix` does not (rust-lang/rust#157348). So this feature needs a toolchain that takes `-Z` flags, version 1.98 or later: a nightly toolchain, or a caller that sets `RUSTC_BOOTSTRAP` to `1` or to a list with the name of the crate. chugun never sets that variable, because it lets a crate use unstable features. A stable toolchain has no flag for this.

For a unit with `-C incremental` on such a toolchain, chugun changes two arguments. This also applies to a compile that chugun publishes.

- `-Zremap-cwd-prefix=/chugun/cwd` replaces the two `--remap-path-prefix` flags. The directory `target` of the working directory gets the path that follows from it, such as `/chugun/cwd/target/debug`. For each other target directory, such as `target/ra` or one outside the working directory, chugun adds `--remap-path-prefix=<$TARGET>=/chugun/cwd/target/<profile>`, so the outputs hold the same paths and one record serves both. K1 holds the path that stands for `$TARGET`.
- `--out-dir` gets the path relative to the working directory. Each object file depends on the text of `--out-dir`, so with the full path rustc would compile all of them again. The outputs do not change. chugun writes the full path into the dep-info file and into the notices of the record. Cargo reads a notice while rustc runs, with the relative path. It uses only the end of that path.

The first edit of a delivered unit then does these steps before rustc starts. Before them, chugun writes the file `borrowed` into the directory. The first compile that succeeds removes it.

1. chugun looks for the state directory of the unit in each other target directory of `<store>/targets/`. A directory counts only when its last compile named no path of its worktree in an option. The file `portable` in the directory states this.
2. It takes the newest session that rustc finished, for each crate id. It takes the shared lock of the session, as rustc does to read one, so no rustc removes the session.
3. It copies each file into `seeding/`, and reads the list of files again. A changed list means that another process deletes the session, and chugun leaves it out.
4. It writes the lock file of the session and renames `seeding/` to the name of the session. rustc reads no other name, so a crash leaves nothing that rustc can read.

- A copy has its own inode. rustc makes hard links between its sessions and its outputs, and none of them reaches the donor.
- On macOS the copy is a clone. On another volume, the unit there compiles without state. On Linux, many file systems have no clones, so chugun then copies the bytes. Only a unit that the user edits gets a state, so the copies stay few.
- rustc decides whether the state fits. It compares its version and the hash of its options, and then each input. The result is the one that an edit in the other worktree gives.
- The result is never published, because the unit came from the store in this target directory.
- Two projects can have a package with the same name and version. The newest state wins, also when it is of the other project. rustc then compiles all of the crate again.
- An error here goes to the log as `degraded`, and chugun goes on with the next state. rustc has no checksum for its state, so a damaged one can break it. When `borrowed` is there and rustc ends with a status other than 0 and 1, chugun removes the state and runs rustc again. This also works in a later call, after a compile that ended with an error in the source. The user sees the message of the break, but rustc writes no `rustc-ice` file. It does not run rustc again when Cargo already has the notice of the metadata file. That call then fails, and the next one starts without state, because a unit with `borrowed` takes no other state.
- A proc macro and a call with its own `--remap-path-prefix` keep the older flags and get no state. A call with a target directory other than `target` in the working directory, or whose `PWD` names the working directory by another path, shares records but gets no state.
- `CHUGUN_SEED=off` turns this off.

The metadata of an incremental compile can differ from the metadata of a compile without state: rustc writes some tables in another order. This is so with plain Cargo too. In a crate that LLVM optimizes, object files can differ too, also with plain Cargo: LLVM puts another number at the end of the name of some local symbols. The code and the data are equal. With `-C embed-bitcode=yes`, the bitcode in an unchanged object can hold the checksum of an earlier version of its source file, as after each incremental compile. Cargo passes `-C embed-bitcode=no` unless the profile uses LTO.

## Lineage

On stable, rustc does not say which libraries it loaded. In a target directory of Cargo before 1.100, all libraries of a build are in one `deps` directory, so a key over all files there depends on the order of the build. chugun therefore keeps what each library was compiled from, in `<store>/lineage/`:

- `<digest>.externs`: the file name and the digest of each `--extern` library of the compile;
- `<digest>.sources`: the path and the digest of each file that rustc read;
- `<digest>.macro-<version>`: the answer of the source check, for a macro.

A macro also has these entries in the file `<dylib stem>.lineage` beside it, such as `libpm-1a2b.lineage` for `libpm-1a2b.dylib`, with the entries of each library that it was compiled with. Cargo does not compile a macro again when the store loses its entries. Without the file, each unit that loads the macro then stays out of the store until some worktree compiles the same macro again. chugun writes the file after each compile and each hit of the macro. A compile that needs an entry takes it from there when the store lacks an entry of the macro or of one of these libraries, and the file names the digest of the dylib. The source check then compares each source with its digest, as before.

An entry is keyed by the digest of the library, so it holds in each worktree and never goes stale.

- Rustc loads the `--extern` libraries, and then each crate that the metadata of a loaded crate names. That metadata names only crates that its own compile got with `--extern`. The closure over the `externs` entries is thus a superset of what rustc can load. K1 holds each file in the search directories that has the name of a member of the closure, also a twin in another directory. A proc macro ends a branch, because rustc does not load the dependencies of a macro.
- All units of a target directory ask for the same libraries. So chugun keeps the digests of the libraries in one file per target directory (`<store>/statcache/batch/`), and the names from the `externs` entries in another one (`<store>/lineage/<target directory>.stems`). Each call reads both files once and appends what is new. A digest counts only while the file has the same size, times and inode, so a library that Cargo writes again is read again. The lookup of a record asks the first file too, for each library in the target directory and in the sysroot, and for the names in each search directory. A list of names counts only while the directory has the same times: each file that comes, goes or gets another name changes them. A long list of names, as in a directory for all units, is not kept, and neither is any list on Windows. A file whose lines are for the most part about earlier libraries starts again with the last line of each path. Each file also starts again at 4 MB.
- When one entry is missing, or a `-L crate` directory is set, K1 holds all library files in the search directories. K1 names the case.
- Cargo starts a dependent when it reads the notice of the metadata file, before the compile ends. chugun writes the `externs` entry of the metadata before it passes this notice on.

## Publish gates

The wrapper publishes a result only when all of these hold.

1. rustc exited with status 0.
2. The dep-info file parses, and every file in it can be hashed.
3. Each `# checksum:` line equals the digest that chugun computes. Only `sha256` is supported.
4. Each file in dep-info has the same stat fingerprint (device, inode, size, mtime, ctime) before and after the run. A file that was not known before the run needs a `ctime` older than the run start. A library can also have only a new `ctime`, see "Read answers and races".
5. All expected outputs exist.
6. The captured stdout and stderr hold no token separator byte (0x1f).
7. On nightly: dep-info lists at least one library file, which shows that the flag had effect (an `--extern` file that rustc never loaded is not listed, and it stays a key input), and every dynamic library outside the sysroot passes the allowlist. See "Proc macros".

## Paths

A record names every path by token: `$CWD`, `$CARGO_HOME`, `$TARGET`, `$HOST_TARGET`, `$OUT`, `$SYSROOT`. A hit resolves tokens against the roots of the new call. `$OUT` is `--out-dir`. `$TARGET` is the parent of the `build` or `deps` directory above `--out-dir`. With `--target`, Cargo puts proc macros and build scripts in a second profile directory, and passes both directories to rustc. `$HOST_TARGET` is that directory: `<dir>/debug` for the `$TARGET` `<dir>/<triple>/debug`. Captured stderr, stdout and dep-info are stored with tokens and expanded on a hit. The new `--out-dir` therefore appears in replayed artifact messages.

If an output holds the text of `$TARGET` or `$HOST_TARGET`, the record gets a `roots` read. A consumer then needs the same target directory.

A path in a build directory can also stay the same for each worktree. It then comes from a literal, or from a variable such as `LIBRARY_PATH`. The token would name another file in another worktree, so the record gets a `roots` read for the directory (`fixed_paths::pin`). This applies to each file in `$TARGET`, `$HOST_TARGET` or `$OUT` that rustc, a macro or the linker read, except for the paths that Cargo gives to each worktree:

- a file below the value of a variable that the unit read, such as `$OUT_DIR`. The record holds that value by its place.
- a library of the arguments, when rustc loaded it. In `$HOST_TARGET` this is only a proc macro, because a unit of the target loads no other library of the host.
- an input of the linker that an argument names, that is in a `-L native` directory, or that the key covers. This does not apply in a directory of `LIBRARY_PATH` or `LIB`.

Limit: on nightly, dep-info also lists the libraries that rustc loaded. A source that includes the bytes of a library in a `-L dependency` directory is not told apart from them.

### Path modes

The wrapper has two path modes for the working directory.

- `remapped`: the input path is relative, the working directory is outside the Cargo home, and the caller gave no `--remap-path-scope`. The wrapper puts `--remap-path-prefix=<cwd>=/chugun/cwd` before the caller arguments, for the working directory and for the `PWD` spelling of it. A later caller flag wins. K1 holds the token and not the working directory, so workspace members share across worktrees. Cargo gives a relative input path to workspace members only.
- A `remapped` unit with incremental state gets other flags on some toolchains, see "State from another worktree".
- `pinned`: all other calls, such as registry crates. K1 holds the working directory and the Cargo home, as before. Registry crates run in their package directory, so they share across worktrees in any case.

The wrapper also puts `--remap-path-prefix=<$TARGET>=/chugun/target` after the working directory flag in both modes. Rustc uses the last mapping that matches, so a target directory inside the working directory maps to the target token. A generated file that a unit includes by path (for example under `$OUT_DIR`) then leaves no target path in the rlib or rmeta. Dep-info is not remapped by rustc: it keeps the real paths, and a hit writes the real paths of the new call. An `env!("OUT_DIR")` read still gives an `env` read with the real value, because the value can reach the output as text or as a length. Such a unit shares only within one target directory.

The wrapper keeps the default remap scope. The metadata of a crate holds its source paths with the diagnostics scope applied. A narrower scope leaves the real path in the rmeta, and the unit cannot share.

A `$CWD` token applies to relative paths only. A relative path that rustc reads (dep-info, `-L` directories) becomes `$CWD/<path>` in a read. An absolute path under the working directory comes from source text, such as `include_bytes!("/abs/file")`. It stays literal in reads, in dep-info and in captured output, because the same source text reads the same file in every worktree. The sysroot path is a key input. Rustc writes it into debuginfo when `rust-src` is installed.

After the run, the wrapper looks for the working directory path in the outputs (rlib, rmeta, dep-info, stdout and stderr). A hit makes a `roots` read for `$CWD`, so the record needs the same path. This is a safety net for what the remap does not cover.

### Environment values that hold a path

`CARGO_*` variables such as `CARGO_MANIFEST_DIR` and `CARGO_MANIFEST_PATH` hold the worktree path. In `remapped` mode, K1 holds the digest of the value with the working directory replaced by a token. This is safe only because of this rule: a variable that dep-info lists in a `# env-dep:` line (read through `env!` or `option_env!`) gets an `env` read with the digest of the real value. A unit that embeds `env!("CARGO_MANIFEST_DIR")` therefore hits only in the same directory. Other variables, such as the ones in `KEY_ENV`, keep their real value in K1.

`DYLD_FALLBACK_LIBRARY_PATH`, and `LD_LIBRARY_PATH` on Linux, is a key variable only when a dylib that the unit loads can reach it. On Linux, a library reaches it when it needs more than the libraries of glibc and gcc, which each process of rustc has loaded. `cargo run` sets it with a path into the worktree, so a tool that `cargo run` starts gives each worktree a different value. rustc finds its own libraries through the run paths of the toolchain, and the toolchain identity covers them. A proc-macro dylib reaches the fallback path when one of its dependencies has a name outside `/usr/lib/` and `/System/Library/`, the paths of the dyld shared cache. A file that chugun cannot read as a 64-bit Mach-O also reaches it. A Rust proc macro depends only on `libSystem`, so its unit keys no loader path.

An `env` read of a value that is an absolute path under the target directory, such as `OUT_DIR`, hashes the `$TARGET` token path in place of the real path. Two worktrees then share the record of a crate that includes a generated file. The files under the path stay `file` reads by content digest. A path that reaches an output as text makes the leak check pin `$TARGET`. Any other value keeps its real text. The crate hash in the rmeta holds the value of each `env!` literal that stays in the code, so a value under the working directory, such as `MCRS_WORKSPACE_ROOT`, gives another rmeta in another worktree even when no output holds the path as text. The value of `CARGO_TARGET_TMPDIR` is the root `$TEST_TMP`. The key holds the variable as a token path, so an integration test harness that does not read it hits in another target directory, and an `env` read of it keeps the real value.

Allowlisted proc macros assume this: a `safe` macro reads no environment variable and no file and calls no `current_dir`. A `manifest` macro reads only `$CARGO_MANIFEST_DIR/Cargo.toml` and puts no path in its output. A macro that breaks this assumption leaks a path that chugun does not see.

### Other path sources

- `file!()`, `Location::caller()` and `#[track_caller]` use the relative input path, or the token path after the remap.
- `include_str!` and `include_bytes!` put the file content in the output. Dep-info lists the file, and the record has a `file` read.
- Debuginfo uses the token for the working directory.
- The dep-info that a hit writes holds the paths of the new call: the relative source paths stay relative, `$TARGET` and `$OUT` expand, and `# env-dep:` values come from the current environment. Cargo reads it as fresh. A test checks this.

### Debugger cost

Backtraces, panic locations from debuginfo, and debugger paths show `/chugun/cwd/...` instead of the worktree path for workspace members. Diagnostics of rustc for spans in another workspace crate also show the token. In lldb, map the token back:

```
settings set target.source-map /chugun/cwd /path/to/worktree
```

Put the command in `~/.lldbinit`, or in a project `.lldbinit`, for the worktree that you debug. With gdb, use `set substitute-path /chugun/cwd /path/to/worktree`.

A proc macro gets the same working directory and target remap flags as a library, also when it passes through. On macOS it also gets `-C link-arg=-Wl,-oso_prefix,<profile directory>/` and `-C link-arg=-Wl,-install_name,@rpath/<file>`. Without the last flag, the linker writes the full output path of the dylib as its install name, and no remap flag changes that. Rustc loads a proc macro by path, so the install name has no other use. A macro dylib then has the same bytes in every worktree and target directory, on stable and on nightly.

## Environment

The wrapper starts rustc with the environment that Cargo gave. It does not clear any variable. Environment values never enter the store. Records hold HMAC-SHA256 digests, keyed by `<store>/hmac.key`. The stored dep-info drops the values of `# env-dep:` lines. A hit writes them again from the current environment, which the read set has proved equal.

## Proc macros

A proc-macro dynamic library can reach a unit by `--extern` or by a `-L` directory. chugun has two ways to bound what such a macro reads. It watches the macro. Where no watch runs, such as on Linux without glibc, it judges the code of the macro.

### Watch

On a miss, chugun puts a small library into the rustc process: with `DYLD_INSERT_LIBRARIES` on macOS (`crates/chugun-watch/src/macos.c`), and with `LD_PRELOAD` on Linux with glibc (`linux.c`). The library replaces the system functions that read or change the world. When the return address of a call lies in a proc-macro dylib, the library writes one line to a private log. A call of rustc itself gives no line. After the run, the lines become reads of the record.

| Call of the macro | Read of the record |
|---|---|
| reads a variable | `env` |
| opens a file, or asks whether it exists | `file` or `absent`, or the kind of a directory (`macro-stat/1`) |
| lists a directory | names and kinds (`macro-list/1`) |
| resolves links | the resulting path (`macro-real/1`) |
| opens a file, in a macro whose sources name a detail such as `modified` | also size, mode and time (`macro-details/1`) |
| asks for the working directory, in a `pinned` unit | none is needed, because K1 holds the directory |
| asks for the working directory in a `remapped` unit, writes, starts a process, reads the clock, lists all variables | none. The unit is not published, with the reason `the macro ... calls ...` |

- A unit that loads a macro and never calls its reading part has no such read. It is cached, whatever the code of the macro could do.
- The lines are complete, because a dylib reaches the world only through functions that it imports. chugun reads the symbol table of each loaded macro. Each import must be watched or be on the list of harmless functions (`crates/chugun-watch/src/imports.rs`). For another import, a stripped table or a direct system call, the macro must pass the allowlist. On Linux the table is the one of the loader, which `strip` cannot remove. There, a name counts only when a relocation binds it: mold also leaves the names of functions whose callers it removed, and no code can reach those. On `x86_64` the two bytes of a system call are often a part of another instruction, so chugun decodes the code of the macro.
- A macro that can start a program is followed too, and a start is an effect. Between `fork` and the start of the program, the standard library calls functions such as `chdir` and `dup2`. They are effects only in the rustc process itself, because the fork is one already.
- On Linux, the standard library takes the list of all variables from `environ` without a call, also to pass it to a program. So a macro that imports `environ` is followed only when the sources of all crates that it links name no way to that list, such as `vars` or a foreign interface, and no second macro is among them (`scan::lists_variables`).
- The library watches only in a process that has loaded `librustc_driver`. A proxy, such as the one of rustup, or a script loads the library too, and passes the variables on to the rustc that it starts. On macOS, a script gets no library, and the macro must pass the allowlist: the library is not built for `arm64e`, so with System Integrity Protection off each system tool that the script starts would stop.
- In rustc, the library removes its own variables at the start, so the linker does not load it. When the loader refuses the library, rustc runs again without it.
- On macOS, the fence of a clippy call starts the driver through `sandbox-exec` and `/bin/sh`. macOS removes the `DYLD_` variables from the environment of such programs, so the script of the fence sets them again before it starts the driver. The fence itself never gets `DYLD_INSERT_LIBRARIES`: with System Integrity Protection off, as on the runners of GitHub, macOS keeps the variable, and `sandbox-exec` stops because it cannot load the library.
- Before glibc 2.36, `dlsym` with `RTLD_NEXT` gives the first version of a function. On x86-64, `realpath` and `posix_spawnp` got another meaning later, so the library asks for the later version by name.
- `CHUGUN_WATCH=off` turns the watch off.
- On Windows, no library goes into rustc. chugun follows the process as a debugger, see "Watch on Windows".
- A watch adds about 10 ms to a rustc run on a miss. A hit needs no watch.

#### Watch on Windows

Windows has no variable that puts a library into one process. chugun starts rustc with the flag `DEBUG_ONLY_THIS_PROCESS` and follows it with the interface for debuggers (`chugun-seccomp/src/windows/debug.rs`). The calls get the same reads as on the other systems (`chugun-watch/src/debugger.rs`).

- rustc stops when it loads a macro. chugun puts a breakpoint at the entry point of the macro. There, the loader has bound the imports, and no code of the macro ran. Then chugun points each import of a watched function at a stub: a breakpoint and a jump to the function. Only the macro calls through its import table, so rustc does not stop at its own calls.
- In the library of the compiler and in `std`, only `CreateProcessW` has a stub. So chugun also sees the programs that a lint of clippy starts.
- Each import must be watched or harmless, as on the other systems. An import by number, a late import, a function of a library that is not a part of Windows, a direct system call, or a read of the block of the process that holds the variables leaves the macro to the source check.
- `GetProcAddress` gives a function that has no stub, so the call is an effect unless the function is harmless. No review of a macro covers this effect.
- The network functions of `ws2_32.dll` are often imports by number. `connect` and `socket` get a stub also then.
- `GetFinalPathNameByHandleW` gives the real path of an open file. It adds a `macro-real/1` read for each file that the macro opened since it last asked.
- A list of a directory gives the size and the times of each file without another call. So the read `macro-list/1` holds the sizes on Windows, and a macro whose sources name a detail such as `modified` gets a `macro-details/1` read for each entry. A directory that a macro opens as a file counts as listed.
- A macro of class `watched` must need only libraries of Windows, because nobody follows the calls of another library.
- The programs that rustc starts, such as the linker, run without a debugger. So the rustc that a proxy such as the one of rustup starts gets no watch. Cargo starts the rustc of the toolchain itself.
- rustc ends when chugun is killed, because it would stop at the next breakpoint for good.
- When chugun cannot follow rustc to its end, or rustc crashes, rustc runs again without the watch.
- This needs a chugun and a rustc for `x86_64-pc-windows-msvc`.

A macro that reads `CARGO_MANIFEST_DIR` pins a workspace unit to its worktree, because the value could reach the output in a form that no check finds. A list entry of class `located` states that the macro uses the value only to find a file, and that it names the file to rustc by its full path, as `sol!` of alloy and `embed_migrations!` of refinery do. A directory that the macro walks gives `macro-list/1` reads, so a new file is a miss. `#[wasm_bindgen]` also puts the full path of a `package.json` into its output. The check of the outputs finds the path, and the record then serves only its own worktree. `with` lists the reviewed packages that the macro links. For such a unit, a full path below the working directory is a path of each worktree, so the record serves a worktree whose own file is equal. clippy names its configuration file in the dep-info by the full path that it found from `CARGO_MANIFEST_DIR`, so the same rule applies to a clippy unit with such a file. This does not apply when a source of the unit holds the path of the working directory as text, or when another macro read `CARGO_MANIFEST_DIR`.

A list entry of class `watched` is for a macro such as the ones of sqlx, which link a database client. Such a macro imports many functions that no list knows, so the check of its imports fails. The review states that it gets no answer from outside without a call that the watch reports, and that it uses `CARGO_MANIFEST_DIR` and the working directory only to find files. `effects` names the calls that the review covers: sqlx starts `cargo metadata` to find the workspace root. These rules hold for such a macro:

- A unit that loads the macro and never calls it is cached.
- A unit whose queries come from the files of `.sqlx` has reads of these files, of `.env` and of the variables. Another file is a miss.
- A unit that asks a database is not published: the watch reports `connect`, and for SQLite the open for writing or the clock.
- sqlx 0.8 looks for `.env` in each directory above the workspace. When there is none, the record has the read `macro-above/1`: a lookup asks for the same file in each directory above its own workspace. A file that exists there, and any other path outside the workspace, stops the publish.

The derive macros of borsh have this class too. They use the library `proc-macro-crate`, which starts `cargo locate-project --workspace` and looks up the name of borsh in the manifest of the package and in the one that Cargo names. The watch does not see what Cargo reads, so `finds_workspace` in the entry adds reads that decide the answer (`macros/workspace.rs`):

- The answer is the `Cargo.toml` of the working directory. The record holds this manifest, the one of the package, and each `Cargo.toml` between them, also an absent one. Cargo takes the first workspace above the package that has it as a member. The package is a member, because Cargo builds it from this workspace. One exception exists: a package that only `[patch]` names is not a member, and there the macro fails. A worktree with equal manifests in which a path dependency makes the package a member can give that worktree a record, and the crate then compiles with the right name.
- The macro opened only the manifest of the package, and this manifest has a table `workspace`. No other file counts, because the macro takes the same manifest when Cargo fails.
- The macro opened only the manifest of the package, which is in the working directory, as for a package of a registry. Then no directory above has a `Cargo.toml`, and the record has the read `macro-above/1`.
- Any other answer stops the publish. Examples are a package of a git repository with a workspace, an excluded package, and a package with `package.workspace` that is not below the workspace.

`finds_workspace` lists the reviewed versions of the library. The macro must link one of them.

The derive macro of `rust-embed` cannot have this class. With `debug_assertions`, its expansion holds the full path of the folder, and the program reads the files from there when it runs. A shared record would make the program of one worktree serve the files of another one. Without `debug_assertions`, the expansion holds the times of the files.

### Allowlist

- Stable toolchain: each such library that rustc can load counts as a macro that ran. K1 holds the digest of each one. On a miss, rustc runs, and each macro must pass the allowlist, as on nightly.
- Nightly toolchain: the wrapper does not decide before the run. A lookup runs first, and a hit needs the record reads to hold, among them the digest of each loaded macro library. On a miss, rustc runs, and the dynamic libraries in the binary dep-info (outside the sysroot) are the macros that ran. Each must pass the allowlist. If one does not, the wrapper publishes nothing, logs `miss-unpublished` with `reason=policy:proc-macro-not-allowlisted`, and counts the reason in `<store>/stats/fallbacks`.

The wrapper reads the identity of a macro from the `.d` file that Cargo leaves next to the library. A registry macro must be in the global list (`allowlist/registry.toml`) with the same version. A workspace macro must be in the nearest `chugun.toml` above the working directory.

```toml
[[workspace-macro]]
name = "my_macros"
```

A project `chugun.toml` cannot allow a registry macro.

A macro that neither list names passes when a source check accepts it. The check reads the files that rustc compiled for each crate that the macro links, and refuses a crate whose sources name a construct that reads the world. An expression that the global list names as reviewed is accepted. A variable that the sources read by a literal name becomes an `env` read of the record. `docs/ZERO_CONFIG.md` describes the check and its limit.

A hit does not look at the allowlist again. K1 therefore holds the digest of the allowlist texts. A change of a list, such as the removal of a macro, gives new keys, and old records cannot hit.

A macro of class `manifest` reads `Cargo.toml`. The record then holds a `derived` read. The wrapper uses the projection spec of the allowlist entry, or the digest of `Cargo.toml` and `Cargo.toml.orig` when the spec does not apply. A unit with such a macro needs `CARGO_MANIFEST_DIR`; without it the result is not published. This also applies to a run with a watch: the projection replaces the reads of `CARGO_MANIFEST_DIR` and of the manifest that the watch saw from this macro. Each other call of the macro stays a read. So the derive macros of bevy do not tie a workspace unit to its worktree.

A macro of class `package` reads `CARGO_MANIFEST_DIR` joined with its string literal argument, and nothing else. `wayland-scanner` 0.31.11 is on the list with this class: it reads a protocol XML file of the package that invokes it. Rustc does not list such a file in dep-info. The record then holds the `derived` read `package-files/1`: the digest of every file of the package, by relative path and content. The read applies only to a package in `$CARGO_HOME/registry/src`, whose sources fix the literal arguments. A Rust source of the package must not hold `"/`, `"..` or `/..`, so each literal names a file inside the package. A symbolic link in the package, a package outside the registry, or a source with such a pattern stops the publish with the reason `a macro reads package files`.

The `package-files/1` read applies only to a unit with an `--extern` for the macro. With `-Zbinary-dep-depinfo`, dep-info also lists a macro that rustc loaded only as a dependency of a dependency. Such a macro runs in the unit only through a path that names its crate. The unit has no `--extern` for it, so the path needs `extern crate` through a `-L dependency` directory, or a re-export in a loaded crate. Each re-export names the crate by its library name or by a rename in a manifest above the crate. chugun reads the dep-info file beside each loaded library and scans each source of the library and of the unit. The crate name may only occur as `name::macro!`, as part of a longer identifier, or in a line comment. Each other occurrence stops the publish with the reason `names a macro crate of class package`. The reason is the same for a library with no dep-info, for a source newer than that dep-info, and for an unreadable manifest. A library that passes gets a marker under `reach/` in the store, keyed by the library digest and the names. The metadata of a library holds a hash of each source, so the same digest means the same sources. One more marker covers the set of all loaded library digests, so a unit whose libraries all passed reads no file of them.

The publish step avoids work that does not change a result. An input that the key covers keeps the digest of the key after `settle` has checked it. The other dep-info files go through a batch of the stat cache: one file per unit holds the entries of that unit, with the trust rule of the stat cache. The toolchain identity is kept for the stat fingerprints of the toolchain files. The answer of the allowlist for a macro is kept for the digest of its dylib. On the bench server, these steps cut the time of chugun around a rustc run from about 98 ms to about 30 ms.

An entry can list `forbid_literals`. The wrapper reads the macro dylib and attests the macro only when the dylib holds none of the byte strings. This detects a Cargo feature of the macro crate that adds an impure code path. `bevy_reflect_derive` 0.20.1 is on the list with class `manifest`. Its feature `auto_register_static` makes derive expansion write files under `target/bevy_reflect_type_registrations` and read `BEVY_REFLECT_AUTO_REGISTER_STATIC`, and makes `load_type_registrations!` read that directory. With the feature off, the dylib holds neither the directory name nor the export name format `_bevy_reflect_register_`, at opt-level 0 and 3. The variable name itself is not a usable literal: the doc comments in the dylib metadata hold it. The other reads of the crate and of `bevy_macro_utils` are `CARGO_MANIFEST_DIR` and `Cargo.toml`, which the manifest projection covers.

## Read answers and races

A read of a file has one of three answers: `Have(digest)`, `Absent` or `Refused(kind)`. An unreadable file is `Refused`, never `Absent`. At lookup, a `Refused` read makes the record fail, so the call is a miss. At publish, a `Refused` input stops the publish. The log has `reason=refused:<kind>`, and the counter file has the same key.

After rustc exits, the wrapper reads each declared input again: the root source, the `--extern` files and the library files in the search directories. It also checks the stat data of each file in the read set. If one digest moved during the run, the wrapper publishes nothing and does not run rustc again. The user gets the real rustc output. The log has `miss-unpublished` with `reason=raced`, and the counter file has `raced`.

At the end of an incremental compile, rustc links the metadata file into the state directory as `metadata.rmeta`. Cargo starts the dependents before that, at the notice of the metadata, so the link moves the `ctime` of the file while they run. The wrapper accepts a library with a new `ctime` only when the device, the inode, the size and the `mtime` stayed, and when its digest after the run is the digest from before the run. That digest comes from the key for an `--extern` file. For a library that another one was compiled with, it comes from the `externs` entry of that library. Without the entry, the result has `reason=raced`.

## Audit

With `CHUGUN_AUDIT=1`, a lookup that finds a record does not deliver it. rustc runs in the real output directory, because Cargo reads the artifact messages of that run. The wrapper then compares each fresh output with the cached output, in record order. It reports the first differing file and byte. No new record is published.

An incremental compile puts a random id of the run into the name of each object file. The rlib of a workspace crate then differs between two runs with equal inputs, and the audit reports it. The object files themselves are equal. Set `CARGO_INCREMENTAL=0` for an audit.

- No difference: the log has `audit-ok`.
- A difference: the log has `audit-failure`, and the counter file has `audit-failure`. With `CHUGUN_STRICT=1` the call exits with status 70. Otherwise the exit status of rustc stays.

An audit can also report an `.rmeta` that differs in one short range at the same length. rustc 1.95 writes the link definitions of doc comments in an order that can change from build to build. Three builds of a large workspace with plain Cargo gave 2 to 4 such files of 461, and four audits gave 3 to 17 of about 500 hits. The crates differ from run to run. One rustc call that runs alone gives the same bytes each time. Compare the two files before you call such a report a false hit.

## Check and clippy

`chugun check` and `chugun clippy` run `cargo check` and `cargo clippy` with the same arguments and with chugun as `RUSTC_WRAPPER`. No daemon is involved. The wrapper replays each unit.

- A check of a library, a binary or a test harness is a unit with the outputs `rmeta` and dep-info. The record holds the stdout and the stderr of the run, so a hit prints the same diagnostics, rendered text and JSON, as a real run. A run with a non-zero exit status stores nothing, so a failing check always runs again.
- Cargo calls `chugun clippy-driver rustc ...` for a workspace unit. The wrapper accepts this call only when the driver is the `bin/clippy-driver` of the probed sysroot. A workspace wrapper that `chugun.toml` declares is a known driver, see "Workspace wrapper". Any other workspace wrapper, and any call with `__CARGO_FIX_PLZ` in the environment, passes through.
- The key of a clippy unit adds the digest of the driver binary and every variable that starts with `CLIPPY_`, and `SYSROOT`. A call passes through when `SYSROOT` names another directory than the probed sysroot, or when `CLIPPY_CONF_DIR` is set and empty. `CARGO_PRIMARY_PACKAGE` is a key variable through the `CARGO_` rule. A crate that is not primary gets no lints from the driver, so its record never answers a primary request.
- The record holds one derived read for the configuration lookup. It answers `File` or `Absent` for `.clippy.toml` and `clippy.toml` in the start directory and in each ancestor, by the lexical path and by the resolved path. The digest holds each file that exists and the number of directories below it. It holds no path and nothing about the directories above the last file, so a record serves a worktree at another depth whose directories answer the same way. A candidate that cannot be read stops the publish.
- A lint of the `clippy::cargo` group runs `cargo metadata`, whose answer no read covers. A call whose flags or `CLIPPY_ARGS` name such a lint passes through. The check splits `CLIPPY_ARGS` at `__CLIPPY_HACKERY__`, strips `-W`, `-A`, `-D` and `-F`, and compares whole names. The scan of a source ignores blanks around `::`. A source file that names one stops the publish. The list of names is checked against `clippy-driver -W help`. The name check is only a fast path. A call of a clippy-driver that will be recorded runs under a guard that kills a process that forks: a Seatbelt profile on macOS, a seccomp filter on Linux. The `cargo` lints start `cargo metadata`, so such a run is killed, runs again without the guard, and publishes nothing. On a system without a guard, a clippy call publishes nothing. The guard also holds back the output of the first run until it ends.
- The fence cannot tell a program of a lint from one of a macro. When a unit can load a macro of class `watched` that starts programs, such as the ones of sqlx, clippy runs without the fence. The watch then reports each program that clippy itself starts or waits for, and one such line stops the publish. The same check decides when the fence killed a run, because on nightly the macro is not known before.
- A diagnostic that names a `.long-type-` file under the target directory stops the publish.
- Before the publish, each rule-derived `Absent` read is read again. A file that appeared stops the publish with `raced`.

## Workspace wrapper

Cargo runs a workspace wrapper before rustc for each workspace member: `chugun <wrapper> rustc ...`. chugun caches such a call only when the nearest `chugun.toml` above the working directory declares the wrapper. An undeclared wrapper passes through with the reason `policy:nested-wrapper`.

```
[[workspace-wrapper]]
script = "scripts/rustc-wrapper"
binary = "lints/target/release/lint-driver"
env = ["LINT_LEVEL"]
files = ["lint.toml"]
sidecar = "lint.json"
```

- `script` is the program that Cargo runs. `binary` is the driver that the script runs. Both paths are relative to the directory of `chugun.toml`. A path that starts with `~/` is relative to `HOME`.
- `binary-from-script = true` replaces `binary`. chugun then runs `<script> --print-driver` and reads the path of the driver from its stdout. A failure of that command makes the call pass through.
- `mode` is `cargo-wrapper` (default) or `chugun-runs-driver`. See "Modes".
- The identity of the wrapper is part of K1. It holds the digests of the script and of the binary, the value of each name in `env`, the digest or absence of each path in `files`, and the `sidecar` extension.
- A `binary` that does not exist makes the call pass through with the reason `policy:workspace-driver-missing`. The script then prints its own "not built" error.
- A declared wrapper runs without the fork guard of clippy, because a script may start subprocesses. The declaration states that the wrapper reads only rustc inputs, the listed variables and files, and the side files.
- `sidecar` names a side file that the driver writes at `lib<crate><extra-filename>.<sidecar>` in the output directory, and reads at the same name next to each library that it loads. A fresh side file is an output of the record, so a hit restores it. The record holds a `file` or `absent` read for the side file of each `rlib` and `rmeta` that the unit loads, except the libraries of the sysroot.
- The stdout, the stderr and the exit status of the wrapper are replayed as for rustc. A failed run stores nothing.
- The wrapper is not run in the fence. A driver that reads another file, or a variable that the declaration does not list, makes a record wrong. Declare each read.
- Cargo hashes the path of the workspace wrapper into the metadata of each workspace member. Two worktrees with different wrapper paths get different `-C metadata` values, so their workspace units never share a record. The modes below remove this limit.
- `cargo clippy` sets `RUSTC_WORKSPACE_WRAPPER`, which replaces the wrapper of the Cargo configuration. A clippy call therefore never runs a declared wrapper.

### Modes

| Case | Cargo sees | Who runs the driver | Cross-worktree hits |
|---|---|---|---|
| chugun active, `mode = "chugun-runs-driver"` | `CARGO_BUILD_RUSTC_WORKSPACE_WRAPPER` is empty, which overrides the tracked configuration | chugun, for each workspace member | yes |
| chugun active, stable-path wrapper | `CARGO_BUILD_RUSTC_WORKSPACE_WRAPPER` names a script at a fixed path, and `chugun.toml` declares it | the script | yes |
| chugun not active, stable-path wrapper | the same script, no `chugun.toml` needed | the script | not applicable |
| neither | the tracked wrapper of the worktree | the script of the worktree | no |

- In `chugun-runs-driver` mode chugun runs `<script> <rustc> <args>` for a unit when its package is a workspace member. A call that has no `--crate-name`, such as `rustc -vV`, never runs the script.
- Only the workspace in the directory of `chugun.toml` gets the driver. Cargo runs rustc for a member in the workspace root, so chugun compares that directory with the directory of `chugun.toml`. A nested workspace below it, such as the workspace that builds the driver, compiles without the driver.
- chugun asks `cargo metadata --no-deps --offline` for the member list. Members are not only the `members` entries: a path dependency inside the workspace directory is a member unless `exclude` names it. Packages of a registry or a git checkout are never members and need no question.
- Each compile of a member asks this, and `cargo metadata` reads every manifest of the workspace, so chugun keeps the member list in `<store>/answers`. The list answers only for a member, and only while the root manifest and the manifest of each member have the device, inode, size and times of before. A list with a manifest that was younger than 2 seconds is not kept. A new package can only add a member, so it needs no check. A path that is not in the list goes to Cargo.
- When Cargo cannot answer, chugun runs the driver and does not cache the call (`policy:membership-unknown`).
- `cargo clippy` sets its own workspace wrapper. The mode does not apply to it.
- `chugun mcrs-lint install [--dir <directory>]` writes the stable-path script for the mcrs ECS lint driver, by default to `~/.local/mcrs/rustc-wrapper`. The script finds `lints/` above its working directory or `CARGO_MANIFEST_DIR`. It builds the driver once for each content hash of `lints/` and the toolchain into `$MCRS_LINT_CACHE` (default `~/.cache/mcrs-lints`). A lock directory and a rename make a concurrent first build safe. It then runs the driver as `scripts/rustc-wrapper` does.
- A stable-path setup uses `script = "~/.local/mcrs/rustc-wrapper"` and `binary-from-script = true`. The script runs for each call that chugun declares. It keeps the content hash in a memo and hashes `lints/` again only when a file or a directory under `lints/` is newer than the memo. The memo does not see a new build of the same toolchain channel, so a pinned dated channel is required.
- `cargo xtask lint` of mcrs sets `RUSTC_WORKSPACE_WRAPPER` to the driver in the `lints/` directory of the worktree. Cargo hashes that path into the metadata of each workspace member, so the records of one worktree never answer another worktree. Set `RUSTC_WORKSPACE_WRAPPER` to the stable-path script for a lint run that shares records between worktrees.
- On Windows the file is `~/.local/mcrs/rustc-wrapper.exe`, and the same `script` line names it, see "Windows".

## Speculation

After a successful `chugun check`, chugun starts a detached `chugun spec run` that runs `cargo clippy` and then `cargo test --no-run` for the same arguments. After `chugun clippy`, it runs the test build. `CHUGUN_SPECULATE=off` turns this off.

- The pre-run uses a private target directory under `<store>/spec/<worktree id>/`. It runs with `--locked --offline -j 2`, so it never writes `Cargo.lock`, never uses the network and uses two jobs at most. It drops `--fix` and `--target-dir`.
- A pre-run uses incremental compilation when the build of the user does, because the key holds this option. A wrapper call of a pre-run first removes the incremental state of its unit. The compile then starts from nothing, so chugun can publish its result also after an edit.
- The runner lowers its own priority with `nice` and `taskpolicy -b -p`. It starts only when the load average is below `CHUGUN_SPEC_LOAD_LIMIT` (default: the CPU count), when at least two compile slots exist, and when one of two runner locks is free. It stops itself when the load average passes twice the limit. On Windows, see "Windows".
- The wrapper calls of a pre-run set `CHUGUN_SPECULATIVE=1`. Each takes a speculative slot before a compile slot. There is one speculative slot fewer than compile slots, so a pre-run never holds every compile slot.
- The private directories share 16 GiB (`CHUGUN_SPEC_DISK_GIB`). The oldest directory without a live runner goes first.
- `chugun spec cancel [--all]` ends the live pre-runs of the worktree, or of all worktrees. It kills the process group of Cargo and then the runner, only while the runner holds its run lock. On Windows it ends the job of the pre-run, see "Windows". A killed wrapper publishes nothing.
- `chugun check` and `chugun clippy` cancel the live pre-runs of the worktree before they run Cargo. A speculative wrapper call takes its speculative slot before the flight lock.
- A pre-run runs build scripts and procedural macros of the project, as a real build does. It drops `--config`, `--artifact-dir` and `--out-dir`.
- A pre-run publishes through the normal publish path. Its records are ordinary records, and the settle step checks each input again, so an edit during the run stops the publish. The check reads an input again unless its stat fingerprint is unchanged since the stamp taken before the hash, and the input was older than the stamp by 2 s.
- A real call that needs a unit that a pre-run compiles now waits for that compile through the flight lock, as for any other process.

## Spool

`CHUGUN_SPOOL=<dir>` makes the wrapper write one file per call: the label, `K1`, the outcome (`hit`, `miss` or `failed`), the exit status, the argument list and the stderr with root tokens, and the digests of the inputs. `chugun spool <dir>` prints one line per entry. A pass-through call writes no entry.

## Linux

- chugun builds and runs on Linux. The store, the key, the coordinator and the hit path are the same as on macOS.
- A store file system without clones gives a copy in place of each clone. A hit then costs a copy of each output.
- Links are cached on `*-linux-gnu` hosts, see "Links on Linux".
- A clippy-driver call runs under a seccomp filter. When the kernel does not permit the filter, as in some containers, the call is not published.

## Windows

- chugun runs on hosts with the MSVC toolchain. The GNU toolchain of Windows gets libraries from the cache, and its links pass through.
- NTFS has no clones. A hit costs a copy of each output. ReFS, which a Dev Drive has, gives clones.
- chugun watches macros as a debugger of rustc, see "Watch on Windows".
- Windows has no fence that stops a clippy-driver from starting a program. The watch reports each program that the driver starts. When no watch runs, chugun puts itself into a job object and compares the count of processes before and after the call. A call in which the driver started another program is not published.
- `chugun test` runs each test. The test cache keeps no record, because the runner has no fence.
- A path can hold both separators. The key and the records use the components of a path, not its text. A dep-info file of a nightly rustc names a library as `\\?\C:\...`. chugun removes this prefix.
- A program that runs cannot be deleted or replaced. A hit for such a file then fails, and the build runs rustc, which reports the same problem as with plain Cargo.
- The runner of a pre-run puts itself into a job object with the name `Global\chugun-prerun-<hash of its directory>`, and each process that it starts is in the job too. `chugun spec cancel` ends the job, so it also ends a process whose parent ended before, such as a store collection that the pre-run started. A runner that stops because of the load ends its job too. A `Global\` name is valid in all logon sessions, so a cancel from another session, for example over SSH, also finds the job. A cancel without the right to end the job writes this to the log.
- Windows has no load average. chugun reads the CPU times two times, 250 ms apart, and uses the number of busy CPUs. This number is never higher than the number of CPUs. With the default limit, chugun thus skips a pre-run only when all CPUs are busy, and a running pre-run never stops itself.
- Cargo cannot run an sh script. `chugun mcrs-lint install` therefore writes `rustc-wrapper.exe`, which rustc builds during the install. A batch file is not sufficient, because `cmd.exe` limits a command line to 8191 characters. The program holds the path of chugun and starts `chugun mcrs-lint wrapper`. Run the install again when chugun moves. An install with the MSVC toolchain gives the same bytes each time, so a new install causes no miss.
- A `workspace-wrapper` entry of `chugun.toml` can name a script without `.exe`. When the file with `.exe` exists, chugun uses it, because that is the file that starts. One `chugun.toml` thus serves Unix and Windows.
- `chugun mcrs-lint wrapper` does the work of the script, with these differences. The memo also compares the change time of each file, so an edit with a restored write time is found. When `rustc -vV` of the toolchain gives no answer, the wrapper fails. The driver gets the `bin` directory of its sysroot on `PATH`.
