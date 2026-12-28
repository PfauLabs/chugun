<p align="center">
  <img src="assets/banner.jpg" alt="chugun: one Rust build for all your git worktrees" width="900">
</p>

<p align="center">
  <a href="https://github.com/PfauLabs/chugun/actions/workflows/ci.yml"><img src="https://github.com/PfauLabs/chugun/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <img src="https://img.shields.io/badge/macOS-Apple%20silicon-c9461e?style=flat-square" alt="macOS on Apple silicon">
  <img src="https://img.shields.io/badge/rustc-stable%20and%20nightly-234b9a?style=flat-square" alt="rustc stable and nightly">
  <a href="#license"><img src="https://img.shields.io/badge/license-MIT%20or%20Apache--2.0-201c1a?style=flat-square" alt="MIT or Apache-2.0"></a>
</p>

Cargo gives every git worktree its own `target/`. Open a second worktree of helix and Cargo compiles the same crates again, then writes another 3 GB to your disk.

chugun is a rustc wrapper that keeps the result of each compile in a store on your machine. The next worktree gets copy-on-write clones of those files. They take no extra space, and changing one never touches the other.

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/story-dark.gif">
    <img src="assets/story-light.gif" width="860" alt="Without chugun, three worktrees of helix need three compiles and 9.8 GB on disk. With chugun they need one compile and 1.1 GB: rustc runs once, the result is saved in the chugun store, compressed to about 40% of its size, and each worktree gets a clone of it.">
  </picture>
</p>

## How much it saves

Two fresh worktrees of one commit, `cargo test --no-run` in the first and then in the second:

| Repository | Second build, Cargo | Second build, chugun | Disk, Cargo | Disk, chugun |
|---|---:|---:|---:|---:|
| `BurntSushi/ripgrep` | 4.2 s | **1.0 s** | 774 MB | **166 MB** |
| `helix-editor/helix` | 32 s | **4.1 s** | 6.5 GB | **1.1 GB** |
| `astral-sh/uv` | 74 s | **54 s** | 18.8 GB | **5.4 GB** |
| `PfauLabs/mcrs` | 242 s | **22 s** | 14.5 GB | **3.0 GB** |

Times are the median of three runs on an 18-core Apple M5 Pro with Rust 1.100.1, and a single run can be off by half. Disk is what both `target/` directories take together. For chugun it includes the store, after the background compression has run.

The first build is slower with chugun, because it hashes and stores everything it compiles. helix took 33 s where plain Cargo took 27 s, and uv took 95 s against 75 s.

## Install

With Homebrew, on a Mac with Apple silicon or on Linux:

```bash
brew install PfauLabs/tap/chugun
chugun init
```

With Cargo, also on Windows (Rust 1.100 or later):

```bash
cargo install --locked chugun
chugun init
```

On Windows you can also unpack `chugun-<version>-x86_64-pc-windows-msvc.zip` from the [releases](https://github.com/PfauLabs/chugun/releases) into a directory on your `PATH` and run `chugun init`.

With Nix (binary cache on `pfaulabs.cachix.org`):

```bash
nix profile install --accept-flake-config github:PfauLabs/chugun
chugun init
```

Or run it directly with `nix run --accept-flake-config github:PfauLabs/chugun -- doctor`. If you use Cachix globally, run `cachix use pfaulabs` once so Nix pulls prebuilt binaries automatically.

`chugun init` sets `build.rustc-wrapper` in your Cargo config. It stops if another wrapper such as sccache is already there. `chugun init --remove` takes the setting out again. Do that before you uninstall chugun, or Cargo will look for a wrapper that is gone.

To see whether it works on your machine, let it build a small test project in two directories:

```console
$ chugun doctor
wrapper: /opt/homebrew/bin/chugun, from /Users/you/.cargo/config.toml
store: /Users/you/Library/Caches/chugun
test build: the second directory got every unit that chugun stores
```

Your `cargo` commands stay the same.

## Edits stay incremental

You don't have to turn incremental compilation off. The first compile of a crate goes to the store. Once you edit the crate, rustc works incrementally inside your worktree and the store doesn't grow with every save.

The first edit in a new worktree is the slow one, since rustc has no incremental data there yet. On nightly 1.98 or later chugun copies that data from another worktree. In [korsai](https://github.com/PfauLabs/korsai) this cut the first edit from 8.3 s to 2.5 s. On stable you still wait for one full compile of the crate.

## Why did this crate compile again?

```console
$ chugun explain globset
Last compiles of globset:
  5 s ago: miss-published
  2 s ago: hit
  1 s ago: miss-unpublished an incremental compile after an edit

globset-affb78ff2a81acce: 1 record
```

Here globset was compiled and stored, then a second worktree got it from the store, and then I edited it. If the store has several versions of a crate, `explain` also shows which inputs differ between them. `chugun status` prints the totals.

## When chugun reuses a file

chugun recompiles whenever it can't prove that nothing changed. It looks at the sources, the flags, the environment variables rustc read, the toolchain and every dependency.

Proc macros can read files without telling Cargo. chugun watches the system calls a macro makes while rustc runs, and checks those files and variables again before it reuses the result. If the macro looks at the clock or writes something, that crate isn't cached.

If chugun itself fails, plain rustc runs. To test the cache against your own code, build with `CHUGUN_AUDIT=1 CARGO_INCREMENTAL=0`. rustc then runs for every crate, and chugun compares its output with what the store has.

The locks and the garbage collector are modelled in TLA+. [`docs/VERIFICATION.md`](docs/VERIFICATION.md) lists each property with the test, proof or model behind it.

## Keeping the disk small

After a build, at most once an hour, chugun starts a low-priority process that deletes results nobody has used for three days and compresses the rest with APFS, btrfs or NTFS. It compresses your `target/` directories too, and programs read those files like any others. On the four projects I tried, that made them 2.4 to 2.9 times smaller. On btrfs, chugun also stores a piece that is the same in several files only once. `chugun compact` does the same work right away.

To change the defaults, create `~/.config/chugun/config.toml`:

```toml
keep_days = 3     # days an unused result stays
cap_gb = 100      # size limit of the store
floor_gb = 20     # free space to leave on the disk
compress = true   # false turns compression off
```

`chugun sweep --report target` shows how much space outdated build files of your crates take inside `target/`. Add `--delete` in place of `--report` to remove them.

## File systems

The second build is fast everywhere. The disk space you save depends on the file system of your worktrees:

| File system | Worktrees share files | `target/` is compressed |
|---|---|---|
| APFS (macOS) | yes | yes |
| btrfs | yes | yes |
| XFS | yes | no |
| ext4 (Ubuntu, Debian) | no | no |
| NTFS | no | yes |
| ReFS (Windows Dev Drive) | yes | no |

If you are on ext4, run this once:

```bash
chugun volume
```

It creates a btrfs volume inside a file in `~/.local/share/chugun`, mounts it now and at every boot, and points the store and Cargo's `build-dir` at it. You need btrfs-progs, Cargo 1.91 or later, and your sudo password for the mount. Your worktrees stay where they are, and the finished programs still land in `target/`. For two worktrees of ripgrep this took the disk use from 2.2 GB to 0.6 GB. `chugun volume --remove` undoes it.

## Limits

chugun is young and mostly used on macOS. On Linux it needs glibc to watch macros and to cache executables.

On Windows it works with the MSVC toolchain.

The cache is local. To share builds between machines or with CI, use sccache.

Build scripts run again in every worktree, together with any C code they compile. A crate that puts `env!("CARGO_MANIFEST_DIR")` into its output is compiled again as well, since the path is different each time. Snapshot tests with insta do that. uv has both, a long C build of jemalloc and many insta tests, so it gains less than helix.

Builds with LTO or `target-cpu=native` are not cached.

With sqlx, a crate that checks its queries against a live database is compiled again in every worktree. Run `cargo sqlx prepare` and set `SQLX_OFFLINE=true`, and chugun caches it too.

If you only ever work in one checkout, you'll notice chugun after `cargo clean` or when you switch back to an old branch, and hardly at all otherwise.

## More commands

`chugun help` lists everything. Two that are easy to miss:

- `chugun test` runs nextest and can replay results of tests whose inputs didn't change. The replay is off by default and needs macOS 27 or Linux (on Windows every test runs), see [`docs/TEST_CACHE.md`](docs/TEST_CACHE.md).
- `chugun q def src/lib.rs:10:5` and `chugun q refs` answer "where is this defined" and "who uses it" from the compiler's own data. Both need the extra `chugun-rx` binary, see [`docs/CHUGUN_RX.md`](docs/CHUGUN_RX.md).

## Working on chugun

```bash
just hooks   # once per clone
just quick   # lints and unit tests, before a commit
just check   # all tests, proofs and models, the same as CI
```

Start with [`docs/WRAPPER.md`](docs/WRAPPER.md) for the design. [`AGENTS.md`](AGENTS.md) has the coding rules, the crate map and the tools that these commands need.

## License

[MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option.
