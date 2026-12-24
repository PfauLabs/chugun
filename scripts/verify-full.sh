#!/usr/bin/env bash
# The on-demand verification tier. docs/VERIFICATION.md lists what it adds to the gate.
set -euo pipefail

cd "$(dirname "$0")/.."

export RUSTC_WRAPPER=
export CARGO_BUILD_RUSTC_WRAPPER=
export CARGO_INCREMENTAL=0
export PROPTEST_CASES=${PROPTEST_CASES:-4096}

verification/tla/check.sh full
verification/tla/check-spec.sh full
export CHUGUN_TRACE_DIR=$PWD/target/chugun-traces-full
rm -rf "$CHUGUN_TRACE_DIR"
cargo test --locked -p chugun --test coordinator
export CHUGUN_GC_TRACE_DIR=$PWD/target/chugun-gc-traces-full
rm -rf "$CHUGUN_GC_TRACE_DIR"
cargo test --locked -p chugun --test gc
verification/tla/trace-gc.sh "$CHUGUN_GC_TRACE_DIR"/*.log verification/tla/traces/gc/negative/*.log
verification/tla/trace.sh "$CHUGUN_TRACE_DIR"/*.log verification/tla/traces/negative/*.log
cargo test --workspace --locked --lib proofs
cargo kani -p chugun-action
cargo kani -p chugun-test
cargo kani -p chugun-facts --harness kani_sequences::
verification/rx.sh full
