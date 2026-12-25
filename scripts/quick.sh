#!/usr/bin/env bash
# The local tier, before each commit. CI runs the full gate before a merge.
set -euo pipefail

cd "$(dirname "$0")/.."

export RUSTC_WRAPPER=
export CARGO_BUILD_RUSTC_WRAPPER=
export CARGO_INCREMENTAL=0
export PROPTEST_CASES=${PROPTEST_CASES:-64}

for tool in korsai cargo-nextest; do
  command -v "$tool" >/dev/null || { echo "$tool is not on PATH, see AGENTS.md" >&2; exit 1; }
done

verification/guard.sh
verification/structure.sh
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
korsai check .
cargo nextest run --workspace --lib --bins --locked
