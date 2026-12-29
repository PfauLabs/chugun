# Changelog

All notable changes to `chugun` are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the project uses
[Semantic Versioning](https://semver.org/).

## [Unreleased]

## [0.4.8] - 2026-12-29

### Changed

- With `mode = "chugun-runs-driver"`, a hit of a workspace member no longer starts `cargo metadata`. In mcrs, with its 451 members, this took 120 ms of each such call. chugun asks Cargo again only when a manifest of the workspace changes.
- A hit takes less time. chugun reads what it knows about the libraries and the search directories of a target directory from one file, in place of one file for each library and one list for each directory. For a crate of mcrs under clippy, the best time of a hit goes from 21 ms to 12 ms.

### Fixed

- The first edit of a crate in a new worktree starts from the incremental state of another worktree also when the project sets `-Z cache-proc-macros`. Before, the whole crate compiled again: 11 s in place of 3 s for a crate of mcrs. chugun removes the flag from each compile, so derive macros run again after each edit.
- A variable such as `CARGO_SLOT_HELD`, which a script exports and Cargo does not know, no longer changes the key of each crate. Before, a new value of it made every build on the machine compile everything again. A crate that reads such a variable still compiles again.
- After the store was deleted, chugun no longer refuses each crate that loads a macro from before that. It keeps what it knows about a macro beside the macro too. This matters where no watch runs, such as with a script as the workspace wrapper on macOS. A macro of the workspace that `cargo clippy` compiled is known now as well.
- chugun cached nothing, and the build did not say so, when the environment held an empty `LD_PRELOAD`, `DYLD_INSERT_LIBRARIES`, `DYLD_LIBRARY_PATH` or `DYLD_FRAMEWORK_PATH`. Some shells of coding agents set these. On Linux, a `DYLD_*` variable no longer matters at all.

## [0.4.7] - 2026-12-28

### Changed

- On btrfs, also in a volume of `chugun volume`, the background work keeps equal parts of different files once. After an edit, the old and the new build of a crate share most of their space. Two worktrees of helix after an edit take 2.2 GB in place of 2.8 GB.

## [0.4.6] - 2026-12-28

### Fixed

- Builds go on while chugun collects the store. Before, each build on the machine stopped once an hour until the collection had read the whole store, which took minutes for a large one. Now a build waits for a few hundredths of a second at most, whatever the size of the store. The same holds for `chugun gc --delete`.
- `chugun q` could lose the facts of a crate when a collection ran at the same time.
- `chugun init` now keeps a stable symlink from `PATH` or `argv[0]` instead of the resolved target path, and writes `"chugun"` when run directly from `/nix/store` without a profile link. On Nix and Linuxbrew, builds no longer break after an upgrade and garbage collection.
- A crate that uses `#[wasm_bindgen]` of wasm-bindgen 0.2.123 to 0.2.131 is shared between worktrees. Such a crate, and each crate that depends on it, compiled again in every new worktree. A crate still does when it imports a local JS module, or any JS module and has a `package.json`.

## [0.4.5] - 2026-12-27

### Changed

- The first build with chugun loses less time. chugun reads what it knows about the libraries of a target directory from one file instead of thousands, one process hashes a large file of the toolchain while the others wait, and on macOS the tools of Xcode are asked once instead of on every link.

## [0.4.4] - 2026-12-27

### Added

- On Windows, chugun now watches what a macro reads, as on macOS and Linux. It caches crates that use macros which read files, variables or `Cargo.toml`, such as the ones of alloy, borsh, `include_dir`, `paste` and sqlx. `cargo clippy` profits too.

### Fixed

- On Windows, and on Linux without glibc, chugun did not cache a crate that uses a macro when the macro was built with a version of `proc-macro2`, `quote`, `syn` or `unicode-ident` that this chugun did not know. This was the case for most macros after each release of these libraries. The version does not count any more.
- On Linux without glibc, and on Windows without a watch, chugun now also caches crates that use macros such as the ones of `clap`, `strum`, `prost`, `schemars`, `darling`, `utoipa` and `derive_more`.
- chugun now caches crates that use a macro which can start a program but does not, such as the macros of salsa. They start `rustfmt` only when `SALSA_DEBUG_MACRO` is set. On Linux this needs a macro whose sources never ask for all variables.

## [0.4.3] - 2026-12-26

### Added

- chugun caches crates that use the derive macros of borsh (1.5.7 to 1.9.0) on macOS and Linux. Most crates of a Solana project depend on them.

### Fixed

- `cargo check` and `cargo clippy` compiled a crate with the crate type `cdylib`, `dylib` or `staticlib` again in each worktree, and each crate that depends on it.
- A crate that Cargo compiles for a `--target`, such as `wasm32-unknown-unknown`, was compiled again in each worktree.
- A crate that reads a file in the `target` directory of another worktree by its full path, or links a library there through `LIBRARY_PATH`, could get an old result from the cache.
- The builds that `chugun check` and `chugun clippy` start in advance were of no use with incremental compilation, which is the default of Cargo. The next command compiled the crates of the workspace again.
- On Windows, `chugun mcrs-lint install` wrote an sh script, which Cargo cannot run. It now writes `rustc-wrapper.exe`, which builds and runs the lint driver as the script does.
- On Windows, a `workspace-wrapper` entry of `chugun.toml` now finds a script that it names without `.exe`, so one file serves Unix and Windows.
- On Windows, `chugun spec cancel` did not end a process of a pre-run whose parent had already ended. A pre-run is now in a job object, and a cancel ends the job.
- On Windows, chugun started pre-runs also when all CPUs were busy, because it did not measure the load.
- On Windows, a link with `-C link-arg=/PDBALTPATH:...` was not cached. This argument reads no file, so chugun now caches such a link.
- The first build of a project was slow on a hard disk, because chugun flushed two directories to the disk for each file that it stored. It now flushes only the file.
- When a file of the store was lost or damaged, the crate that needed it could stay out of the cache for good. The next compile now repairs it.

## [0.4.2] - 2026-12-25

### Fixed

- On Linux on x86-64 with glibc older than 2.36, such as Ubuntu 22.04, `cargo clippy` failed with `error finding Clippy's configuration file`, and a build with `sqlx::migrate!` failed with `error canonicalizing migration directory`.
- `cargo clippy` ran twice, and without a cache, for a crate that uses the query macros of sqlx.
- On Windows, a crate that uses `rustversion` 1.0.23 was not cached.

## [0.4.1] - 2026-12-25

### Added

- `chugun volume` for Linux on ext4. It puts the store and the build directories of Cargo on a btrfs volume in a file, so worktrees share files there and chugun compresses them. `chugun init` and `chugun doctor` tell about it on ext4.
- chugun caches crates that depend on sqlx (0.8.6, 0.9.0 and 0.9.1) on macOS and Linux. A crate whose queries come from `.sqlx` is cached too. A crate whose queries ask a database while it compiles is still compiled in each worktree.

### Fixed

- On Linux, chugun did not cache a crate that uses a proc macro linked with mold 3, because it took the names of functions that mold had removed for calls.

## [0.4.0] - 2026-12-25

### Added

- chugun runs on Windows with the MSVC toolchain. It caches libraries, executables, tests, build scripts, proc macros and `cargo clippy`, and an edited crate in a new worktree starts from the incremental state of another worktree.
- On NTFS, chugun compresses the store and the target directories. On ReFS, such as a Dev Drive, worktrees share their files with the store.
- An archive for Windows on x86-64 in each release.

### Fixed

- `chugun` failed on macOS when it was started with the lowest priority (`nice -n 20`).

## [0.3.0] - 2026-12-25

### Added

- On Linux, chugun caches executables, tests, build scripts and proc macros. It works with ld, gold, lld and mold.
- On Linux, `cargo clippy` uses the cache.
- On Linux with glibc, chugun watches what a proc macro reads, as on macOS. A macro needs no list entry any more.
- Archives for Linux on x86-64 and arm64, for glibc 2.28 and later, and a Homebrew formula that installs them.
- `chugun test` can keep test results on Linux, on x86-64 and arm64, with `CHUGUN_TEST_PUBLISH=1`.
- On btrfs, chugun compresses the store and the target directories with zstd, as it does on macOS with APFS. It needs no root and no mount option.
- On Linux file systems without clones, such as ext4, chugun compresses its store.
- On Linux, an edited crate in a new worktree starts from the incremental state of another worktree, also on a file system without clones.

### Fixed

- On Linux, a second `cargo build` after hits could build some crates again, because a delivered file had a time some milliseconds too late.
- When `RUSTC` named the proxy of rustup or a script, and the compiler behind it changed, a build got the results of the old compiler.
- A macro that reads a variable or a file got an old result when `RUSTC` named the proxy of rustup. The watch stayed in the proxy and did not see the macro.
- Executables are cached with older toolchains, such as 1.90. rustc keeps the temporary files of a link in another directory there.
- `chugun doctor` on Linux accepts a working setup. It always reported an error.
- On Linux, a crate whose macro loads a library from `LD_LIBRARY_PATH` is not shared with a build that has another path.

## [0.2.1] - 2026-12-24

### Fixed

- A crate that calls `embed_migrations!` of refinery 0.10 is shared between worktrees. Such a crate, and each crate that depends on it, compiled again in every new worktree.
- On macOS, `cargo clippy` caches crates whose macros read files, such as `sol!` of alloy. clippy checked them again on every run.
- On macOS, a workspace crate that uses the derive macros of bevy 0.20 is shared between worktrees. The watch of the macros tied it to the path of its `Cargo.toml`.
- On a nightly toolchain with incremental compilation, a workspace crate that depends on another one is cached. chugun took the link that rustc makes to the metadata file for a change of the input, and did not store the crate.
- `cargo clippy` in a workspace with a `clippy.toml` uses the cache in another worktree. The dep-info of clippy names the file by its full path, and that tied each crate to one worktree.
- `cargo clippy` in a worktree at another directory depth uses the cache. The search for `clippy.toml` counted the directories above the worktree.

## [0.2.0] - 2026-12-24

### Added

- Nix flake (`flake.nix`) with the `pfaulabs` Cachix binary cache and CI checks on Linux and macOS.
- Workspace metadata and standalone build support for publishing `chugun` to crates.io (`cargo install --locked chugun`).

### Changed

- Rename the project, CLI, crates, environment variables, and configuration paths from `kiln` to `chugun`.

## [0.1.0] - 2026-12-24

### Added

- `brew install PfauLabs/tap/chugun` installs chugun on a Mac with Apple silicon.
- `chugun init` sets chugun as the rustc wrapper in the Cargo configuration of the user, and `chugun init --remove` takes it out. `chugun doctor` names the wrapper that a build uses and tests the cache with a small package.
- On macOS, chugun compresses the store and the target directories in the background after builds, with the compression of APFS. Files keep their bytes and times, so Cargo builds nothing again. `chugun compact` does it at once, and `compress = false` in `config.toml` stops it.
- The first edit in a new worktree starts from the incremental state that another worktree has for the crate, and takes as long as an edit there. This needs a nightly toolchain, version 1.98 or later, and a file system with clones. `CHUGUN_SEED=off` turns it off.
- On macOS, chugun watches what each proc macro reads during a compile and keys the unit on it. Macros need no list entry any more, and a macro that reads files or variables no longer stops the cache for every crate above it. `CHUGUN_WATCH=off` turns this off.
- Units with `-l static` are cached.
- A registry crate with a macro that asks for the working directory is cached on macOS. `pest_derive` does this, so `insta` and each test that uses it compiled again in every worktree.
- chugun collects its store by itself, at most once per hour after a build. A record stays while a target directory has a unit that came from it, and 3 days after its last use. `~/.config/chugun/config.toml` sets `auto`, `keep_days`, `cap_gb` and `floor_gb`.
- `chugun explain <crate>` lists the last compiles of a crate and the inputs that differ between its records.
- `chugun sweep` reads the target layout of Cargo before 1.100, and removes the incremental state of units that are gone.
- Units with `-C incremental` are cached. Cargo sets the option for each workspace crate by default. The first compile of a unit in a target directory is published, and an edit stays incremental and adds nothing to the store.
- Units that load a proc macro are cached on a stable toolchain, when the macro is on the list or passes the source check.
- Proc-macro crates are cached on macOS.
- Executables and proc macros with `-C strip` are cached. Cargo sets this option for each build script when `debug` is off.

### Changed

- `chugun gc --delete` removes each record that nothing used for `keep_days`. The option `--evict-expired` is gone.
- The free-space limit of the store evicts only records that no target directory uses. The others are clones, so their delete gave no space, and a full disk emptied the store.
- On stable, the key of a unit holds only the libraries that rustc can load. With Cargo before 1.100, all libraries share one directory, and almost no unit hit in another worktree.
- The source check of a macro reads the files that rustc compiled, not the whole package, and needs no `Cargo.lock`. It accepts a field or a variable that has the name of a world API, such as `metadata` or `env`.

### Fixed

- A build with `RUSTC_BOOTSTRAP` set to a list of crate names, or to `-1` on a nightly toolchain, no longer fails. chugun passed an unstable flag to each crate.
- Each build script has its own incremental state directory. With Cargo 1.100, all build scripts of a workspace shared one.
- Speculative pre-runs run at background priority on macOS. Before, chugun called `taskpolicy` by a wrong path and hid the error, so they competed with the user's own builds.
- chugun reports errors that it hid before: `chugun status` for unreadable counters, `chugun gc` and `chugun sweep` for files that they cannot examine, and `chugun spec` for a pre-run that does not start. A damaged input gives an error, not a panic.
- `chugun spool` prints the entries in the order of the calls. Before, it sorted them by process id.
- A collection knew only the package directory of a registry crate, not the target directory that used it. The records of a live worktree could go after 14 days, and the records of a removed worktree stayed.
- An edit that stayed out of the store kept the record of the version before it for as long as the worktree was in use.
- A proc macro could hide a file or environment read from the source check behind a quote in a char literal, such as `'\''|'"'`, or behind a literal suffix. A unit that used the macro then hit after the file changed. The check now uses the lexer of rustc, and records of older versions no longer hit.
- `chugun gc` and `chugun sweep --delete` stop when a lease cannot be read. Before, an unreadable lease counted as no lease, so a collection could delete records that a live build held.
- `chugun status` or `chugun sweep` could delete the lease of a build that started at the same instant, so a collection did not see what that build used. A lease now looks for its file after it has the lock.
- `chugun test` runs a test plain when a directory that the test can read cannot be read by chugun. Before, such a directory counted as absent, so a later run could replay a result of other content.
- A `Cargo.toml` that chugun cannot read stops the publish of a unit that loads a package-class macro through a dependency.
- `chugun test` reports a contradicted result that it cannot delete.

[unreleased]: https://github.com/PfauLabs/chugun/compare/v0.4.8...HEAD
[0.4.8]: https://github.com/PfauLabs/chugun/compare/v0.4.7...v0.4.8
[0.4.7]: https://github.com/PfauLabs/chugun/compare/v0.4.6...v0.4.7
[0.4.6]: https://github.com/PfauLabs/chugun/compare/v0.4.5...v0.4.6
[0.4.5]: https://github.com/PfauLabs/chugun/compare/v0.4.4...v0.4.5
[0.4.4]: https://github.com/PfauLabs/chugun/compare/v0.4.3...v0.4.4
[0.4.3]: https://github.com/PfauLabs/chugun/compare/v0.4.2...v0.4.3
[0.4.2]: https://github.com/PfauLabs/chugun/compare/v0.4.1...v0.4.2
[0.4.1]: https://github.com/PfauLabs/chugun/compare/v0.4.0...v0.4.1
[0.4.0]: https://github.com/PfauLabs/chugun/compare/v0.3.0...v0.4.0
[0.3.0]: https://github.com/PfauLabs/chugun/compare/v0.2.1...v0.3.0
[0.2.1]: https://github.com/PfauLabs/chugun/compare/v0.2.0...v0.2.1
[0.2.0]: https://github.com/PfauLabs/chugun/compare/v0.1.0...v0.2.0
[0.1.0]: https://github.com/PfauLabs/chugun/releases/tag/v0.1.0
