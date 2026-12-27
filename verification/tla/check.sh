#!/usr/bin/env bash
# Model-checks Coordinator.tla and StoreGc.tla. Usage: check.sh fast|full
# fast: the gate tier. full: larger configs, on demand.
# A row passes only when TLC ends as expected: "No error has been found" for a
# property that must hold, or the exact violation line for a mutant.
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
out=${TLA_OUT:-$here/../../target/tla}
tier=${1:-fast}
mkdir -p "$out/cfg"
command -v tlc >/dev/null || { echo "tlc is not on PATH" >&2; exit 1; }

# Writes a cfg from a base cfg: replaces switches and sets the checked properties.
# usage: derive <name> <base> <INVARIANT|PROPERTY> <property> [Switch=VALUE...]
derive() {
  local name=$1 base=$2 kind=$3 prop=$4
  shift 4
  local cfg=$out/cfg/$name.cfg
  grep -vE '^(INVARIANT|PROPERTY) ' "$here/cfg/$base.cfg" > "$cfg"
  for switch in "$@"; do
    local key=${switch%%=*} value=${switch#*=}
    grep -qE "^  $key = " "$cfg" || { echo "$name: no switch $key" >&2; exit 1; }
    sed -i.bak -E "s/^  $key = .*/  $key = $value/" "$cfg"
  done
  rm -f "$cfg.bak"
  echo "$kind $prop" >> "$cfg"
  echo "$cfg"
}

module=Coordinator
pids=()
names=()
# usage: row <name> <cfg path> <expected line>
row() {
  local name=$1 cfg=$2 expect=$3
  (
    rm -rf "$out/meta-$name" "$out/tmp-$name"
    mkdir -p "$out/tmp-$name"
    # TLC unpacks its standard modules into java.io.tmpdir. Parallel runs that share
    # one directory can read a half-written module and fail to parse.
    TLA_JAVA_OPTS="-XX:+UseParallelGC -Djava.io.tmpdir=$out/tmp-$name" nice -n 10 tlc -noGenerateSpecTE -metadir "$out/meta-$name" -workers "${TLC_WORKERS:-2}" -nowarning \
      -config "$cfg" "$here/$module.tla" > "$out/$name.out" 2>&1 || true
    if grep -qxF "$expect" "$out/$name.out"; then
      echo "ok   $name: $expect"
    else
      echo "FAIL $name: expected \"$expect\", see $out/$name.out"
      exit 1
    fi
  ) &
  pids+=($!)
  names+=("$name")
}

PASS="Model checking completed. No error has been found."
violated() { echo "Error: Invariant $1 is violated."; }
TEMPORAL="Error: Temporal property EventualTerminal was violated."

mutant() {
  local name=$1 prop=$2
  shift 2
  if [ "$prop" = EventualTerminal ]; then
    row "$name" "$(derive "$name" live-fast PROPERTY "$prop" "$@")" "$TEMPORAL"
  else
    row "$name" "$(derive "$name" fast INVARIANT "$prop" "$@")" "$(violated "$prop")"
  fi
}

if [ "$tier" = full ]; then
  row safety-full "$here/cfg/full.cfg" "$PASS"
  row liveness "$here/cfg/live.cfg" "$PASS"
else
  row safety "$here/cfg/fast.cfg" "$PASS"
  row liveness-fast "$here/cfg/live-fast.cfg" "$PASS"
fi

# Every call ends with three callers on one key. Two callers on two keys cannot show a livelock.
THREE='Procs={"p1", "p2", "p3"}'
ONE_KEY='Keys={"k1"}'
row liveness-one-key "$(derive liveness-one-key live-fast PROPERTY EventualTerminal "$THREE" "$ONE_KEY")" "$PASS"

# Mutants: each removes one guard of the code.
mutant m-no-flight-lock   OneOwner          FlightExcl=FALSE
mutant m-no-recheck       NoDoubleExec      Recheck=FALSE
# With one slot an inherited slot already keeps a second rustc of the key out, so these use two.
mutant m-no-orphan-wait   OrphanExclusion   AwaitOrphans=FALSE N=2
mutant m-no-live-stdin    OrphanExclusion   LiveInherit=FALSE N=2
mutant m-no-slot-lock     SlotCap           SlotLock=FALSE
mutant m-no-slot-inherit  SlotCap           SlotInherit=FALSE
mutant m-no-mem-escape    EventualTerminal  MemEscape=FALSE
mutant m-record-first     RecordHasBlobs    BlobsFirst=FALSE
mutant m-write-in-place   NoPartialRecord   LinkPublish=FALSE
mutant m-failure-record   FailOnlyOwn       OwnFailOnly=FALSE
row m-try-claim "$(derive m-try-claim live-fast PROPERTY EventualTerminal BlockClaim=FALSE "$THREE" "$ONE_KEY")" "$TEMPORAL"

# The store collector. Each mutant removes one guard of the code.
module=StoreGc
# usage: gc_mutant <name> <base> <property> <switch>
gc_mutant() {
  row "$1" "$(derive "$1" "$2" INVARIANT "$3" "$4=FALSE")" "$(violated "$3")"
}
GC_ALL=$(sed -n 's/^INVARIANT //p' "$here/cfg/gc-fast.cfg" | tr '\n' ' ')
if [ "$tier" = full ]; then
  row gc-safety-full "$(derive gc-safety-full gc-fast INVARIANT "$GC_ALL" MaxRuns=1 Old=TRUE 'Sess={"s1", "s2"}')" "$PASS"
fi
row gc-safety "$here/cfg/gc-fast.cfg" "$PASS"
row gc-exec "$here/cfg/gc-exec.cfg" "$PASS"
# Two versions of chugun on one store.
row gc-old "$(derive gc-old gc-fast INVARIANT "$GC_ALL" MaxRuns=1 Old=TRUE)" "$PASS"
row gc-liveness "$here/cfg/gc-live.cfg" "$PASS"
gc_mutant m-gc-leased-record  gc-fast NoRootedDelete     GuardLease
gc_mutant m-gc-evict-leased   gc-fast NoLeasedEvict      GuardEvictLease
gc_mutant m-gc-rooted-record  gc-fast NoRootedDelete     GuardRoot
gc_mutant m-gc-no-interest    gc-fast HeldHasBlobs       GuardInterest
gc_mutant m-gc-no-stamp       gc-fast NoRootedDelete     GuardStamp
gc_mutant m-gc-no-wait        gc-fast RecordHasBlobs     Settle
gc_mutant m-gc-named-blob     gc-fast RecordHasBlobs     GuardNamed
gc_mutant m-gc-no-publish-lock gc-fast RecordHasBlobs    PubLock
gc_mutant m-gc-leased-exec    gc-exec NoLeasedExecDelete GuardExec
gc_mutant m-gc-rooted-exec    gc-exec NoRootedExecDelete GuardExecRoot
gc_mutant m-gc-no-moment      gc-exec NoLeasedExecDelete Moment
gc_mutant m-gc-lost-line      gc-exec NoLostLine         GuardLine
row m-gc-starved "$(derive m-gc-starved gc-live PROPERTY WaitEnds BySessions=FALSE)" \
  "Error: Temporal property WaitEnds was violated."

failed=0
for i in "${!pids[@]}"; do
  wait "${pids[$i]}" || failed=1
done
exit $failed
