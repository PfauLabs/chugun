# AGENTS.md

Guidance for coding agents working in `chugun` (`PfauLabs/chugun`).

## Architecture

`chugun` is a `RUSTC_WRAPPER`, a linker wrapper, and a CLI that cache Cargo build actions across many git worktrees. It removes repeated compiles and bounds disk use.

- `crates/chugun-rustc` is the rustc and Cargo adapter: argument policy, keys, publish gates and the wrapper entry point.
- `crates/chugun-action` is the compiler-agnostic action cache: records, reads, hit delivery, leases and the coordinator. `crates/chugun-store` is the content-addressed blob store.
- `crates/chugun-watch` observes what proc macros read inside rustc, with a C library for each system that chugun puts into the process.
- `crates/chugun-gc` collects the store, also by itself after a build. `crates/chugun-sweep` removes superseded units from target directories.
- `crates/chugun-compact` compresses the store and the target directories in place on APFS and btrfs, and packs the store elsewhere.
- `crates/chugun-test`, `chugun-fence` and `chugun-seccomp` run and cache tests. `chugun-seccomp` holds all `unsafe` code. `crates/chugun-spec` starts speculative pre-runs.
- `crates/chugun-facts` and `crates/chugun-rx` answer `chugun q`. `chugun-rx` is its own Cargo workspace, because it needs `rustc-dev`.
- `docs/WRAPPER.md` is the entry point to the design. `docs/VERIFICATION.md` lists each critical property and its evidence.

Research and the approved plan are in `~/PfauLabs/rust-compile-research/` (`research/`, `PLAN.md`). This directory is not in the repository and can be absent on a machine.

## Invariants

- **Fail-open**: any wrapper error must fall back to plain rustc.
- **A false hit is worse than a miss**: do not weaken a check to get more hits.
- **Specs move with the code**: a critical component gets its spec or proof with the code, from the start. A change to a critical component updates its spec or proof in the same commit. `verification/guard.sh` fails the commit when a path in `verification/critical.txt` changes without one of its artifacts. Set `CHUGUN_SPEC_UNCHANGED=1` only when the change keeps every modelled property, and give the reason in the commit message.
- **Production mcrs is off limits**: never touch the production mcrs repo or its worktrees. Use the lab clone `~/PfauLabs/rust-compile-research/lab/mcrs`.

## Coding Rules

- `unsafe_code = "forbid"` outside `chugun-seccomp`, and `clippy::pedantic` with warnings denied.
- Do not add `#[allow]`. Add one only with a written reason that the user approved.
- Do not use a `korsai` baseline, a `korsai-ignore` comment or an ignore list. `verification/structure.sh` fails on each. Fix the finding.
- Code cannot panic. Do not index, slice or `expect`: take a value apart with a pattern, `split_once` or an iterator, or return the failure.
- Do not drop an error. Return it, or tell the user or the log of the store. Only an absent file can count as an empty one (`chugun_action::files`).
- Write no code comments unless the WHY is non-obvious.
- Add no stub code and no placeholder modules. Add code when a milestone needs it.
- Write docs in English per ASD-STE100.

## Verification

The checks have two tiers. What changed decides what runs:

| Change | Before a commit | Before a merge, in CI |
|---|---|---|
| Documents and pictures only (`scripts/needs-checks.sh`) | Nothing | Nothing |
| All else | `just quick`: the rule for critical paths, the structural checks, rustfmt, clippy pedantic, `korsai` with zero findings, the unit tests | The full gate: the lints and structural checks, all tests on Linux and Windows, Kani, the TLA+ models with the trace checks, `chugun-rx` |

Run `just hooks` once per clone to make git run the first tier. Merge a pull request only when the job `gate` of CI is green.

GitHub often has no free macOS runner, so CI runs the tests on macOS only after a merge, on `main`. Before you merge a change that can behave differently on macOS, run `CARGO_INCREMENTAL=0 cargo nextest run --workspace --locked` on a Mac.

`just check` runs the full gate on your machine. It is optional. Use it when you change a critical component and do not want to wait for CI.

`just fmt`, `just clippy`, `just korsai` and `just test` run one step each.

Run `just verify-full` after a change to `verification/tla/Coordinator.tla` and before a release.

`just quick` needs `just`, `korsai` and `cargo-nextest`. `just check` also needs these tools:

- `cargo-kani` (the command is `cargo kani`).
- `tlc` (TLA+ tools 1.8.0) and `sany` on `PATH`. They are global tools, not part of this repository.
- The component `rustc-dev` on the pinned toolchain and on `nightly-2026-09-02`, for `chugun-rx`.

## Changelog

Record every user-facing change in `CHANGELOG.md` under `## [Unreleased]`, in the form of [Keep a Changelog](https://keepachangelog.com/en/1.1.0/) (`Added`, `Changed`, `Fixed`, `Removed`).

## Releases

Do not change a version, cut a changelog heading or push a tag by hand. Only the workflow `Release` does this.

1. Run `just verify-full` on `main`.
2. Start the workflow with the version: `gh workflow run release.yml -f version=0.2.0`.

The workflow builds and tests the archives for Linux and Windows (`archives.yml`). Then it cuts the changelog, sets the version, runs the tests on macOS, builds the archive there and tests it. Meanwhile, `defender.yml` builds a project with the archive for Windows while Microsoft Defender is on. Only then it commits, tags, publishes the GitHub release and writes `Formula/chugun.rb` in `PfauLabs/homebrew-tap`. The secret `HOMEBREW_TAP_DEPLOY_KEY` is a deploy key of the tap. If only the tap step fails, run `.github/scripts/update-tap.sh` by hand. If only the job for crates.io fails, start that job again. If the job itself needs a fix, merge the fix and start the workflow with the same version and `-f only_crates=true`.
