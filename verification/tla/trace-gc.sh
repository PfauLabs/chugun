#!/usr/bin/env bash
# Checks CHUGUN_TRACE logs of `chugun gc` against StoreGc.tla. Usage: trace-gc.sh <log>...
# A good log must be accepted. A log under negative/ must be rejected.
# An empty log, a TLC error or an unexpected verdict fails the script.
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
out=${TLA_OUT:-$here/../../target/tla}/gc-traces
command -v tlc >/dev/null || { echo "tlc is not on PATH" >&2; exit 1; }
[ $# -gt 0 ] || { echo "trace-gc.sh: no logs" >&2; exit 1; }

# Writes TraceData.tla for one log. Keys and blobs get model names in order of appearance.
# A record that is new since the scan gets a key of its own.
trace_data() {
  awk '
    function q(s) { return "\"" s "\"" }
    function key(x) { if (!(x in kn)) { nk++; kn[x] = "k" nk; recs[kn[x]] = 1 } return kn[x] }
    function blob(x) { if (!(x in bn)) { nb++; bn[x] = "b" nb } return bn[x] }
    function set(arr,   s, sep, x) { s = "{"; sep = ""; for (x in arr) { s = s sep q(x); sep = ", " } return s "}" }
    function flush() { if (!flushed) { ev[++n] = "<<" q("read") ", " set(seen) ">>"; flushed = 1 } }
    {
      if ($2 == "lock") ev[++n] = "<<" q("lock") ">>"
      else if ($2 == "rec") {
        k = key($3); seen[k] = 1
        for (i = 4; i <= NF; i++) { b = blob($i); has[k, b] = 1; named[b] = 1; blobs[b] = 1 }
      } else if ($2 == "exec") { b = blob($3); allblobs[b] = 1; execinit[b] = 1 }
      else if ($2 == "moment") {
        c = 0; for (i = 3; i <= NF; i++) { b = blob($i); allblobs[b] = 1; execinit[b] = 1; if (!(b in xleased)) { nx++; xk[nx] = b } xleased[b] = 1 }
      }
      else if ($2 == "delexec") { b = blob($3); allblobs[b] = 1; ev[++n] = "<<" q("delexec") ", " q(b) ">>" }
      else if ($2 == "scan1") {
        flush()
        side = 0; delete l; delete r
        for (i = 3; i <= NF; i++) { if ($i == "|") side++; else if (side == 1) r[key($i)] = 1; else l[key($i)] = 1 }
        c = 0; for (x in l) { c++; leasedkeys[x] = 1 } for (x in r) rootkeys[x] = 1
        if (c > sess) sess = c
        ev[++n] = "<<" q("scan1") ", " set(l) ", " set(r) ">>"
      } else if ($2 == "delrec") ev[++n] = "<<" q("delrec") ", " q(key($3)) ">>"
      else if ($2 == "evict") ev[++n] = "<<" q("evict") ", " q(key($3)) ">>"
      else if ($2 == "sweep") ev[++n] = "<<" q("sweep") ">>"
      else if ($2 == "aside") { b = blob($3); blobs[b] = 1; ev[++n] = "<<" q("aside") ", " q(b) ">>" }
      else if ($2 == "settled") ev[++n] = "<<" q("settled") ">>"
      else if ($2 == "added") {
        k = key("new " $3); added[k] = 1
        for (i = 4; i <= NF; i++) { b = blob($i); has[k, b] = 1; named[b] = 1; blobs[b] = 1 }
      }
      else if ($2 == "rescan") ev[++n] = "<<" q("rescan") ", " set(added) ">>"
      else if ($2 == "back" || $2 == "delblob") ev[++n] = "<<" q($2) ", " q(blob($3)) ">>"
      else if ($2 == "unlock") ev[++n] = "<<" q("unlock") ">>"
    }
    END {
      if (n == 0) exit 1
      for (b in named) init[b] = 1
      ss = ""; sep = ""; lf = ""; lsep = ""; i = 0
      for (x in leasedkeys) { i++; lk[i] = x }
      for (j = 1; j <= (sess ? sess : 1); j++) { ss = ss sep q("s" j); sep = ", "
        lf = lf lsep "(" q("s" j) " :> " q(j <= i ? lk[j] : "none") ")"; lsep = " @@ " }
      xf = ""; lsep = ""; rs = ""; sep = ""
      for (j = 1; j <= (nx ? nx : 1); j++) { rs = rs sep q("x" j); sep = ", "
        xf = xf lsep "(" q("x" j) " :> " q(j <= nx ? xk[j] : "none") ")"; lsep = " @@ " }
      fn = ""; sep = ""
      for (rr in recs) {
        bs = "{"; bsep = ""
        for (bb in blobs) if ((rr, bb) in has) { bs = bs bsep q(bb); bsep = ", " }
        fn = fn sep "(" q(rr) " :> " bs "})"; sep = " @@ "
      }
      print "---- MODULE TraceData ----"
      print "EXTENDS TLC, Sequences"
      print "TraceRecs == " set(recs)
      for (b in blobs) allblobs[b] = 1
      print "TraceBlobs == " set(allblobs)
      print "TraceSess == {" ss "}"
      print "TraceRunners == {" rs "}"
      print "TraceBlobsOf == " (fn == "" ? "[x \\in {} |-> {}]" : fn)
      print "TraceRecsInit == " set(seen)
      print "TraceAdded == " set(added)
      print "TraceBlobsInit == " set(blobs)
      print "TraceRootsInit == " set(rootkeys)
      print "TraceLease == " lf
      print "TraceExecInit == " set(execinit)
      print "TraceXl == " xf
      printf "TraceEvents == <<"
      for (i = 1; i <= n; i++) printf "%s%s", (i > 1 ? ",\n  " : "\n  "), ev[i]
      print " >>"
      print "===="
    }' "$1"
}

verdict() {
  local dir=$1
  {
    echo "SPECIFICATION TSpec"
    echo "CHECK_DEADLOCK FALSE"
    echo "CONSTANTS"
    echo "  Recs <- TraceRecs"
    echo "  Blobs <- TraceBlobs"
    echo "  Sess <- TraceSess"
    echo "  Runners <- TraceRunners"
    echo "  Old = FALSE"
    echo "  BlobsOf <- TraceBlobsOf"
    echo "  MaxRuns = 1"
    echo "  Tracing = TRUE"
    echo "  Trace <- TraceEvents"
    for s in GuardLease GuardEvictLease GuardRoot GuardInterest GuardStamp Settle BySessions GuardNamed PubLock GuardExec GuardExecRoot Moment GuardLine; do echo "  $s = TRUE"; done
    echo "INVARIANT NotAccepted"
  } > "$dir/trace.cfg"
  mkdir -p "$dir/tmp"
  (cd "$dir" && TLA_JAVA_OPTS="-XX:+UseParallelGC -Djava.io.tmpdir=$dir/tmp" tlc -noGenerateSpecTE -metadir "$dir/meta" -workers "${TLC_WORKERS:-2}" -nowarning \
    -config trace.cfg TraceGc.tla > "$dir/tlc.out" 2>&1) || true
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
  cp "$here/StoreGc.tla" "$here/TraceGc.tla" "$dir/"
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
