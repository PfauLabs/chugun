#!/usr/bin/env bash
# The bounded proofs of the gate tier. scripts/verify-full.sh runs the longer ones.
set -euo pipefail

cd "$(dirname "$0")/.."

export RUSTC_WRAPPER=
export CARGO_BUILD_RUSTC_WRAPPER=

cargo kani -p chugun-action --output-format terse
cargo kani -p chugun-test --output-format terse
cargo kani -p chugun-facts --harness kani_rows:: --output-format terse
