#!/usr/bin/env bash
# The full gate. CI runs the same steps in parallel jobs (.github/workflows/ci.yml).
set -euo pipefail

cd "$(dirname "$0")/.."

export RUSTC_WRAPPER=
export CARGO_BUILD_RUSTC_WRAPPER=
export CARGO_INCREMENTAL=0
export PROPTEST_CASES=${PROPTEST_CASES:-64}

for tool in tlc cargo-kani; do
  command -v "$tool" >/dev/null || { echo "$tool is not on PATH, see docs/VERIFICATION.md" >&2; exit 1; }
done

mkdir -p target
verification/tla/check.sh fast > target/tla-check.log 2>&1 &
model_check=$!
verification/tla/check-spec.sh fast > target/tla-spec.log 2>&1 &
spec_check=$!

scripts/quick.sh
export CHUGUN_TRACE_DIR=$PWD/target/chugun-traces
export CHUGUN_GC_TRACE_DIR=$PWD/target/chugun-gc-traces
rm -rf "$CHUGUN_TRACE_DIR" "$CHUGUN_GC_TRACE_DIR"
cargo nextest run --workspace --locked -E 'kind(test)'
verification/kani.sh
verification/rx.sh

wait "$model_check" || { cat target/tla-check.log; exit 1; }
cat target/tla-check.log
wait "$spec_check" || { cat target/tla-spec.log; exit 1; }
cat target/tla-spec.log
verification/traces.sh
