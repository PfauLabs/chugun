# Changelog

All notable changes to `kiln` are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the project uses
[Semantic Versioning](https://semver.org/).

## [Unreleased]

### Added

- `brew install PfauLabs/tap/kiln` installs kiln on a Mac with Apple silicon.
- `kiln init` sets kiln as the rustc wrapper in the Cargo configuration of the user, and `kiln init --remove` takes it out. `kiln doctor` names the wrapper that a build uses and tests the cache with a small package.
- On macOS, kiln compresses the store and the target directories in the background after builds, with the compression of APFS. Files keep their bytes and times, so Cargo builds nothing again. `kiln compact` does it at once, and `compress = false` in `config.toml` stops it.
- The first edit in a new worktree starts from the incremental state that another worktree has for the crate, and takes as long as an edit there. This needs a nightly toolchain, version 1.98 or later, and a file system with clones. `KILN_SEED=off` turns it off.
- On macOS, kiln watches what each proc macro reads during a compile and keys the unit on it. Macros need no list entry any more, and a macro that reads files or variables no longer stops the cache for every crate above it. `KILN_WATCH=off` turns this off.
- Units with `-l static` are cached.
- A registry crate with a macro that asks for the working directory is cached on macOS. `pest_derive` does this, so `insta` and each test that uses it compiled again in every worktree.
- kiln collects its store by itself, at most once per hour after a build. A record stays while a target directory has a unit that came from it, and 3 days after its last use. `~/.config/kiln/config.toml` sets `auto`, `keep_days`, `cap_gb` and `floor_gb`.
- `kiln explain <crate>` lists the last compiles of a crate and the inputs that differ between its records.
- `kiln sweep` reads the target layout of Cargo before 1.100, and removes the incremental state of units that are gone.
- Units with `-C incremental` are cached. Cargo sets the option for each workspace crate by default. The first compile of a unit in a target directory is published, and an edit stays incremental and adds nothing to the store.
- Units that load a proc macro are cached on a stable toolchain, when the macro is on the list or passes the source check.
- Proc-macro crates are cached on macOS.
- Executables and proc macros with `-C strip` are cached. Cargo sets this option for each build script when `debug` is off.

### Changed

- `kiln gc --delete` removes each record that nothing used for `keep_days`. The option `--evict-expired` is gone.
- The free-space limit of the store evicts only records that no target directory uses. The others are clones, so their delete gave no space, and a full disk emptied the store.
- On stable, the key of a unit holds only the libraries that rustc can load. With Cargo before 1.100, all libraries share one directory, and almost no unit hit in another worktree.
- The source check of a macro reads the files that rustc compiled, not the whole package, and needs no `Cargo.lock`. It accepts a field or a variable that has the name of a world API, such as `metadata` or `env`.

### Fixed

- A build with `RUSTC_BOOTSTRAP` set to a list of crate names, or to `-1` on a nightly toolchain, no longer fails. kiln passed an unstable flag to each crate.
- Each build script has its own incremental state directory. With Cargo 1.100, all build scripts of a workspace shared one.
- Speculative pre-runs run at background priority on macOS. Before, kiln called `taskpolicy` by a wrong path and hid the error, so they competed with the user's own builds.
- kiln reports errors that it hid before: `kiln status` for unreadable counters, `kiln gc` and `kiln sweep` for files that they cannot examine, and `kiln spec` for a pre-run that does not start. A damaged input gives an error, not a panic.
- `kiln spool` prints the entries in the order of the calls. Before, it sorted them by process id.
- A collection knew only the package directory of a registry crate, not the target directory that used it. The records of a live worktree could go after 14 days, and the records of a removed worktree stayed.
- An edit that stayed out of the store kept the record of the version before it for as long as the worktree was in use.
- A proc macro could hide a file or environment read from the source check behind a quote in a char literal, such as `'\''|'"'`, or behind a literal suffix. A unit that used the macro then hit after the file changed. The check now uses the lexer of rustc, and records of older versions no longer hit.
- `kiln gc` and `kiln sweep --delete` stop when a lease cannot be read. Before, an unreadable lease counted as no lease, so a collection could delete records that a live build held.
- `kiln status` or `kiln sweep` could delete the lease of a build that started at the same instant, so a collection did not see what that build used. A lease now looks for its file after it has the lock.
- `kiln test` runs a test plain when a directory that the test can read cannot be read by kiln. Before, such a directory counted as absent, so a later run could replay a result of other content.
- A `Cargo.toml` that kiln cannot read stops the publish of a unit that loads a package-class macro through a dependency.
- `kiln test` reports a contradicted result that it cannot delete.
