#!/usr/bin/env bash
# Checks CHUGUN_TRACE logs against Coordinator.tla. Usage: trace.sh <log>...
# A good log must be accepted. A log under negative/ must be rejected.
# An empty log, a TLC error or an unexpected verdict fails the script.
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
out=${TLA_OUT:-$here/../../target/tla}/traces
command -v tlc >/dev/null || { echo "tlc is not on PATH" >&2; exit 1; }
[ $# -gt 0 ] || { echo "trace.sh: no logs" >&2; exit 1; }

# Writes TraceData.tla for one log. A process whose last line is not a final
# step was killed, so the log allows one fault for it.
trace_data() {
  awk '
    function q(s) { return "\"" s "\"" }
    {
      if (!($1 in proc)) { procs++; proc[$1] = "p" procs }
      p = proc[$1]
      if ($2 == "lease") {
        if (!($3 in key)) { keys++; key[$3] = "k" keys }
        want[p] = key[$3]; ev = q("lease")
      } else if ($2 == "mem") {
        if ($3 > slots) slots = $3; ev = q("mem")
      } else {
        ev = q($2); for (i = 3; i <= NF; i++) ev = ev ", " q($i)
      }
      last[p] = $2 " " $3
      lines[++n] = "<<" q(p) ", <<" ev ">> >>"
    }
    END {
      if (n == 0) exit 1
      for (id in proc) { p = proc[id]; ps = ps sep q(p); wl = wl wsep "(" q(p) " :> " q(want[p]) ")"; sep = ", "; wsep = " @@ "
        if (last[p] != "lookup hit" && last[p] != "release ") faults++ }
      for (k in key) { ks = ks ksep q(key[k]); ksep = ", " }
      print "---- MODULE TraceData ----"
      print "EXTENDS TLC, Sequences"
      print "TraceProcs == {" ps "}"
      print "TraceKeys == {" ks "}"
      print "TraceWant == " wl
      print "TraceSlots == " (slots ? slots : 1)
      print "TraceFaults == " (faults + 0)
      printf "Trace == <<"
      for (i = 1; i <= n; i++) printf "%s%s", (i > 1 ? ",\n  " : "\n  "), lines[i]
      print " >>"
      print "===="
    }' "$1"
}

# Runs TLC on TraceSpec in <dir>. Prints the verdict.
verdict() {
  local dir=$1
  {
    echo "SPECIFICATION TraceBehavior"
    echo "CHECK_DEADLOCK FALSE"
    echo "CONSTANTS"
    echo "  Procs <- TraceProcs"
    echo "  Keys <- TraceKeys"
    echo "  N <- TraceSlots"
    echo "  MaxFaults <- TraceFaults"
    echo "  Logged = TRUE"
    for s in FlightExcl Recheck AwaitOrphans LiveInherit SlotLock SlotInherit MemEscape BlobsFirst \
             LinkPublish OwnFailOnly BlockClaim; do
      echo "  $s = TRUE"
    done
    echo "INVARIANT NotAccepted"
  } > "$dir/trace.cfg"
  mkdir -p "$dir/tmp"
  (cd "$dir" && TLA_JAVA_OPTS="-XX:+UseParallelGC -Djava.io.tmpdir=$dir/tmp" tlc -noGenerateSpecTE -metadir "$dir/meta" -workers "${TLC_WORKERS:-2}" -nowarning \
    -config trace.cfg TraceSpec.tla > "$dir/tlc.out" 2>&1) || true
  if grep -qxF "Error: Invariant NotAccepted is violated." "$dir/tlc.out"; then
    echo accepted
  elif grep -qxF "Model checking completed. No error has been found." "$dir/tlc.out"; then
    echo rejected
  else
    echo "tlc error"
  fi
}

failed=0
for log in "$@"; do
  name=$(basename "$log" .log)
  case "$log" in */negative/*) expect=rejected ;; *) expect=accepted ;; esac
  dir=$out/$name
  rm -rf "$dir"; mkdir -p "$dir"
  if ! trace_data "$log" > "$dir/TraceData.tla"; then
    echo "FAIL $name: empty or unreadable log"; failed=1; continue
  fi
  cp "$here/Coordinator.tla" "$here/TraceSpec.tla" "$dir/"
  got=$(verdict "$dir")
  states=$(grep -E "states generated" "$dir/tlc.out" | tail -1 | cut -d, -f1 || true)
  if [ "$got" = "$expect" ]; then
    echo "ok   $name: $got ($states)"
  else
    echo "FAIL $name: expected $expect, got $got, see $dir/tlc.out"
    failed=1
  fi
done
exit $failed
