#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "$0")/.."

export RUSTC_WRAPPER=
export CARGO_BUILD_RUSTC_WRAPPER=
export CARGO_INCREMENTAL=0
export PROPTEST_CASES=${PROPTEST_CASES:-64}

for tool in korsai cargo-nextest tlc cargo-kani; do
  command -v "$tool" >/dev/null || { echo "$tool is not on PATH, see docs/VERIFICATION.md" >&2; exit 1; }
done

verification/guard.sh
mkdir -p target
verification/tla/check.sh fast > target/tla-check.log 2>&1 &
model_check=$!
verification/tla/check-spec.sh fast > target/tla-spec.log 2>&1 &
spec_check=$!

cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
korsai check .
export CHUGUN_TRACE_DIR=$PWD/target/chugun-traces
export CHUGUN_GC_TRACE_DIR=$PWD/target/chugun-gc-traces
rm -rf "$CHUGUN_TRACE_DIR" "$CHUGUN_GC_TRACE_DIR"
cargo test --workspace --locked
cargo kani -p chugun-action --output-format terse
cargo kani -p chugun-test --output-format terse
cargo kani -p chugun-facts --harness kani_rows:: --output-format terse
verification/structure.sh
verification/rx.sh

wait "$model_check" || { cat target/tla-check.log; exit 1; }
cat target/tla-check.log
wait "$spec_check" || { cat target/tla-spec.log; exit 1; }
cat target/tla-spec.log

# The trace of the 16-process test takes about a minute of TLC. verify-full.sh checks it.
traces=()
for log in "$CHUGUN_TRACE_DIR"/*.log; do
  case "$log" in */sixteen_processes_*) ;; *) traces+=("$log") ;; esac
done
[ "${#traces[@]}" -ge 5 ] || { echo "expected 5 coordinator traces, found ${#traces[@]}" >&2; exit 1; }
verification/tla/trace.sh "${traces[@]}" verification/tla/traces/negative/*.log
verification/tla/trace-gc.sh "$CHUGUN_GC_TRACE_DIR"/*.log verification/tla/traces/gc/negative/*.log
