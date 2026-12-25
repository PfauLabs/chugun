#!/usr/bin/env bash
# Checks the logs of the coordinator and collector tests against the models. The tests write them
# when CHUGUN_TRACE_DIR and CHUGUN_GC_TRACE_DIR are set.
set -euo pipefail

cd "$(dirname "$0")/.."

# The trace of the 16-process test takes about a minute of TLC. verify-full.sh checks it.
traces=()
for log in "$CHUGUN_TRACE_DIR"/*.log; do
  case "$log" in */sixteen_processes_*) ;; *) traces+=("$log") ;; esac
done
[ "${#traces[@]}" -ge 5 ] || { echo "expected 5 coordinator traces, found ${#traces[@]}" >&2; exit 1; }
verification/tla/trace.sh "${traces[@]}" verification/tla/traces/negative/*.log
verification/tla/trace-gc.sh "$CHUGUN_GC_TRACE_DIR"/*.log verification/tla/traces/gc/negative/*.log
