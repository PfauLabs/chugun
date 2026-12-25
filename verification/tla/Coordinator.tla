---- MODULE Coordinator ----
(***************************************************************************)
(* The chugun build coordinator as built: crates/chugun-action/src/coord and   *)
(* the call order in crates/chugun-rustc/src/wrapper.rs. docs/COORDINATOR.md *)
(* describes the protocol. docs/VERIFICATION.md maps each property to the  *)
(* code.                                                                   *)
(*                                                                         *)
(* One process is one wrapper call. Its rustc child is a separate process  *)
(* that outlives a killed wrapper. Every lock is a flock that the kernel   *)
(* releases when the last descriptor closes. Rustc inherits the live lock  *)
(* and the slot lock.                               *)
(*                                                                         *)
(* Each Boolean switch turns one guard of the code on. A mutant cfg turns  *)
(* one switch off, and TLC must find a violation.                          *)
(*                                                                         *)
(* With Logged = TRUE, each step that the code reports in its CHUGUN_TRACE   *)
(* log puts the event in pend[p]. A separate Log step emits it. The code   *)
(* writes the line after the operation, so other processes can act in     *)
(* between. TraceSpec.tla matches Log steps against a recorded log.        *)
(***************************************************************************)
EXTENDS Naturals, FiniteSets, Sequences

CONSTANTS
  Procs,          \* wrapper calls
  Keys,
  N,              \* compile slots
  MaxFaults,      \* SIGKILLs of a wrapper, whole run
  Logged,         \* TRUE: steps emit trace events (TraceSpec)
  FlightExcl,     \* the flight lock is exclusive
  Recheck,        \* step 3a: look up again after the flight lock is won
  AwaitOrphans,   \* the owner takes the live lock before rustc starts
  LiveInherit,    \* rustc inherits the live lock as standard input
  SlotLock,       \* a slot is taken only when its lock is free
  SlotInherit,    \* rustc inherits the slot lock, so an orphan keeps the slot
  MemEscape,      \* the memory wait ends when no other compile holds a slot
  BlobsFirst,     \* blobs are committed before the record
  LinkPublish,    \* the record is written to a temp file and hard-linked
  OwnFailOnly,    \* a failed owner writes no failure record
  BlockClaim      \* TRUE as built: one blocking exclusive lock. FALSE: try, wait shared, retry

None == "none"
Slots == 1..N
Terminal == {"done", "dead"}

VARIABLES
  pc,        \* pc[p]: step of the wrapper
  want,      \* want[p]: the key of the call
  got,       \* got[p]: "none" "hit" "ok" "fail"
  lease,     \* lease[p]: the lease file of p is locked and lists want[p]
  interest,  \* interest[k]: holders of the shared interest lock
  flight,    \* flight[k]: holder of the exclusive flight lock, or None
  flightSh,  \* flightSh[k]: holders of the shared wait lock on the flight file
  liveOwn,   \* liveOwn[p]: the wrapper holds the live lock of want[p]
  slot,      \* slot[s]: holder of slot s, or None
  rustc,     \* rustc[p]: "none" "running" "ok" "failed"
  blobs,     \* blobs[k]: the blobs of the result of k are in the store
  rec,       \* rec[k]: "none" "partial" "full", the record file under its final name
  failRec,   \* failRec[k]: a failure record exists (only when OwnFailOnly is off)
  runs,      \* runs[k]: rustc starts for k
  excuse,    \* excuse[k]: lost or failed compiles of k, the allowed reasons for a rerun
  faults,
  pend       \* pend[p]: trace event not yet written, or <<>>

vars == <<pc, want, got, lease, interest, flight, flightSh, liveOwn, slot, rustc,
          blobs, rec, failRec, runs, excuse, faults, pend>>

Init ==
  /\ pc = [p \in Procs |-> "idle"]
  /\ want \in [Procs -> Keys]
  /\ got = [p \in Procs |-> "none"]
  /\ lease = [p \in Procs |-> FALSE]
  /\ interest = [k \in Keys |-> {}]
  /\ flight = [k \in Keys |-> None]
  /\ flightSh = [k \in Keys |-> {}]
  /\ liveOwn = [p \in Procs |-> FALSE]
  /\ slot = [s \in Slots |-> None]
  /\ rustc = [p \in Procs |-> "none"]
  /\ blobs = [k \in Keys |-> FALSE]
  /\ rec = [k \in Keys |-> "none"]
  /\ failRec = [k \in Keys |-> FALSE]
  /\ runs = [k \in Keys |-> 0]
  /\ excuse = [k \in Keys |-> 0]
  /\ faults = 0
  /\ pend = [p \in Procs |-> <<>>]

(***************************************************************************)
(* Helpers                                                                 *)
(***************************************************************************)

Alive(p) == pc[p] \notin Terminal

\* The live lock of p is held while the wrapper keeps its descriptor, or while
\* rustc keeps the inherited copy as standard input.
HoldsLive(p) == liveOwn[p] \/ (LiveInherit /\ rustc[p] = "running")

LiveBusy(p) == \E q \in Procs \ {p} : want[q] = want[p] /\ HoldsLive(q)

HoldsSlot(p) == \E s \in Slots : slot[s] = p

BusySlots(p) == {s \in Slots : slot[s] \notin {None, p}}

Visible(k) == rec[k] = "full" /\ blobs[k]

\* A step of p that the code reports. The event waits in pend[p] for Log(p).
Note(p, ev) ==
  IF Logged THEN pend' = [pend EXCEPT ![p] = ev] ELSE UNCHANGED pend

Quiet(p) == UNCHANGED pend

Ready(p) == ~Logged \/ pend[p] = <<>>

Goto(p, s) == pc' = [pc EXCEPT ![p] = s]

\* Every lock of the wrapper process closes with it. The rustc child keeps its copy
\* of the live lock and, with SlotInherit, of the slot lock.
Release(p) ==
  /\ lease' = [lease EXCEPT ![p] = FALSE]
  /\ interest' = [k \in Keys |-> interest[k] \ {p}]
  /\ flight' = [k \in Keys |-> IF flight[k] = p THEN None ELSE flight[k]]
  /\ flightSh' = [k \in Keys |-> flightSh[k] \ {p}]
  /\ liveOwn' = [liveOwn EXCEPT ![p] = FALSE]
  /\ slot' = [s \in Slots |->
               IF slot[s] = p /\ ~(SlotInherit /\ rustc[p] = "running") THEN None ELSE slot[s]]

\* The call returns and the process exits. The lease and interest locks guard
\* nothing in the model, so their release is part of the last step of the call.
Finish(p) == Release(p) /\ Goto(p, "done")

(***************************************************************************)
(* Wrapper steps, in the order of wrapper.rs and coord::resolve            *)
(***************************************************************************)

\* Step 1: create the lease and append K1.
Start(p) ==
  /\ pc[p] = "idle" /\ Ready(p)
  /\ lease' = [lease EXCEPT ![p] = TRUE]
  /\ Goto(p, "interest")
  /\ Note(p, <<"lease">>)
  /\ UNCHANGED <<want, got, interest, flight, flightSh, liveOwn, slot, rustc, blobs, rec,
                 failRec, runs, excuse, faults>>

\* Step 2: the shared interest lock. Nobody takes it exclusively, so it never blocks.
TakeInterest(p) ==
  /\ pc[p] = "interest" /\ Ready(p)
  /\ interest' = [interest EXCEPT ![want[p]] = @ \cup {p}]
  /\ Goto(p, "lookup")
  /\ Note(p, <<"interest">>)
  /\ UNCHANGED <<want, got, lease, flight, flightSh, liveOwn, slot, rustc, blobs, rec,
                 failRec, runs, excuse, faults>>

\* Step 3: look up the key. A hit delivers and ends the call. A hit takes no slot.
Lookup(p) ==
  LET k == want[p] IN
  /\ pc[p] = "lookup" /\ Ready(p)
  /\ \/ /\ Visible(k)
        /\ Finish(p)
        /\ got' = [got EXCEPT ![p] = "hit"]
        /\ Note(p, <<"lookup", "hit">>)
     \/ /\ ~Visible(k) /\ failRec[k]
        /\ Finish(p)
        /\ got' = [got EXCEPT ![p] = "fail"]
        /\ Note(p, <<"lookup", "fail">>)
     \/ /\ ~Visible(k) /\ ~failRec[k]
        /\ Goto(p, "claim")
        /\ Note(p, <<"lookup", "miss">>)
        /\ UNCHANGED <<got, lease, interest, flight, flightSh, liveOwn, slot>>
  /\ UNCHANGED <<want, rustc, blobs, rec, failRec, runs, excuse, faults>>

\* Step 4: take the exclusive flight lock. With BlockClaim the call blocks until the
\* lock is free. Without it the call tries once, and a shared waiter makes it busy.
Claim(p) ==
  LET k == want[p]
      free == ~FlightExcl \/ (flight[k] = None /\ (BlockClaim \/ flightSh[k] = {}))
  IN
  /\ pc[p] = "claim" /\ Ready(p)
  /\ BlockClaim => free
  /\ IF free
       THEN /\ flight' = [flight EXCEPT ![k] = p]
            /\ Goto(p, "recheck")
            /\ Note(p, <<"claim", "won">>)
       ELSE /\ Goto(p, "wait")
            /\ Note(p, <<"claim", "busy">>)
            /\ UNCHANGED flight
  /\ UNCHANGED <<want, got, lease, interest, flightSh, liveOwn, slot, rustc, blobs, rec,
                 failRec, runs, excuse, faults>>

\* Step 5, only without BlockClaim: block on a shared lock until the owner releases
\* the flight lock. The lock and the unlock are two steps.
WaitShared(p) ==
  LET k == want[p] IN
  /\ pc[p] = "wait" /\ Ready(p)
  /\ flight[k] = None
  /\ flightSh' = [flightSh EXCEPT ![k] = @ \cup {p}]
  /\ Goto(p, "unwait")
  /\ Quiet(p)
  /\ UNCHANGED <<want, got, lease, interest, flight, liveOwn, slot, rustc, blobs, rec,
                 failRec, runs, excuse, faults>>

\* Release the shared lock at once and go back to step 3.
Unwait(p) ==
  /\ pc[p] = "unwait" /\ Ready(p)
  /\ flightSh' = [flightSh EXCEPT ![want[p]] = @ \ {p}]
  /\ Goto(p, "lookup")
  /\ Note(p, <<"woke">>)
  /\ UNCHANGED <<want, got, lease, interest, flight, liveOwn, slot, rustc, blobs, rec,
                 failRec, runs, excuse, faults>>

\* Step 3a: the new owner looks up again. Another owner may have published
\* between the miss of step 3 and the won lock.
Recheck3a(p) ==
  /\ pc[p] = "recheck" /\ Ready(p)
  /\ IF Recheck /\ Visible(want[p])
       THEN /\ Goto(p, "unflight")
            /\ got' = [got EXCEPT ![p] = "hit"]
            /\ Note(p, <<"recheck", "hit">>)
       ELSE /\ Goto(p, "live")
            /\ Note(p, <<"recheck", "miss">>)
            /\ UNCHANGED got
  /\ UNCHANGED <<want, lease, interest, flight, flightSh, liveOwn, slot, rustc, blobs, rec,
                 failRec, runs, excuse, faults>>

\* Flight::await_orphans: an orphan rustc of an earlier owner holds the live lock.
TakeLive(p) ==
  /\ pc[p] = "live" /\ Ready(p)
  /\ AwaitOrphans => ~LiveBusy(p)
  /\ liveOwn' = [liveOwn EXCEPT ![p] = AwaitOrphans]
  /\ Goto(p, "mem")
  /\ Note(p, <<"live">>)
  /\ UNCHANGED <<want, got, lease, interest, flight, flightSh, slot, rustc, blobs, rec,
                 failRec, runs, excuse, faults>>

\* Memory admission. Free memory is not modelled: MemOk passes at any time.
\* MemFree passes when no other compile holds a slot.
MemOk(p) ==
  /\ pc[p] = "mem" /\ Ready(p)
  /\ Goto(p, "slot")
  /\ Note(p, <<"mem">>)
  /\ UNCHANGED <<want, got, lease, interest, flight, flightSh, liveOwn, slot, rustc, blobs,
                 rec, failRec, runs, excuse, faults>>

MemFree(p) ==
  /\ MemEscape
  /\ BusySlots(p) = {}
  /\ MemOk(p)

\* admit: poll the slot files with try-lock until one is free.
TakeSlot(p) ==
  /\ pc[p] = "slot" /\ Ready(p)
  /\ \E s \in Slots :
       /\ SlotLock => slot[s] = None
       /\ slot' = [slot EXCEPT ![s] = p]
  /\ Goto(p, "spawn")
  /\ Note(p, <<"slot">>)
  /\ UNCHANGED <<want, got, lease, interest, flight, flightSh, liveOwn, rustc, blobs, rec,
                 failRec, runs, excuse, faults>>

Spawn(p) ==
  /\ pc[p] = "spawn" /\ Ready(p)
  /\ rustc' = [rustc EXCEPT ![p] = "running"]
  /\ runs' = [runs EXCEPT ![want[p]] = @ + 1]
  /\ Goto(p, "compile")
  /\ Note(p, <<"spawn">>)
  /\ UNCHANGED <<want, got, lease, interest, flight, flightSh, liveOwn, slot, blobs, rec,
                 failRec, excuse, faults>>

\* The rustc child ends. It also ends when its wrapper is dead (an orphan).
RustcEnd(p) ==
  /\ rustc[p] = "running"
  /\ slot' = [s \in Slots |-> IF slot[s] = p /\ pc[p] = "dead" THEN None ELSE slot[s]]
  /\ \E r \in {"ok", "failed"} :
       /\ rustc' = [rustc EXCEPT ![p] = r]
       /\ excuse' = IF r = "failed" THEN [excuse EXCEPT ![want[p]] = @ + 1] ELSE excuse
  /\ UNCHANGED <<pc, want, got, lease, interest, flight, flightSh, liveOwn, blobs, rec,
                 failRec, runs, faults, pend>>

\* The wrapper sees the exit status.
Collect(p) ==
  LET k == want[p] IN
  /\ pc[p] = "compile" /\ Ready(p)
  /\ rustc[p] \in {"ok", "failed"}
  /\ IF rustc[p] = "ok"
       THEN \/ /\ Goto(p, IF BlobsFirst THEN "blobs" ELSE "tmp")
               /\ UNCHANGED <<got, excuse>>
            \* A publish gate refuses the result. The call succeeds and stores nothing.
            \/ /\ Goto(p, "unslot")
               /\ got' = [got EXCEPT ![p] = "ok"]
               /\ excuse' = [excuse EXCEPT ![k] = @ + 1]
       ELSE /\ Goto(p, "unslot")
            /\ got' = [got EXCEPT ![p] = "fail"]
            /\ UNCHANGED excuse
  /\ failRec' = IF OwnFailOnly \/ rustc[p] = "ok" THEN failRec
                ELSE [failRec EXCEPT ![k] = TRUE]
  /\ Note(p, <<"exit", IF rustc[p] = "ok" THEN "ok" ELSE "fail">>)
  /\ UNCHANGED <<want, lease, interest, flight, flightSh, liveOwn, slot, rustc, blobs, rec,
                 runs, faults>>

\* Store::commit: each blob is linked into objects/ after it is complete.
Blobs(p) ==
  /\ pc[p] = "blobs" /\ Ready(p)
  /\ blobs' = [blobs EXCEPT ![want[p]] = TRUE]
  /\ Goto(p, IF BlobsFirst THEN "tmp" ELSE "done-publish")
  /\ Quiet(p)
  /\ UNCHANGED <<want, got, lease, interest, flight, flightSh, liveOwn, slot, rustc, rec,
                 failRec, runs, excuse, faults>>

\* ActionCache::publish, first write. With LinkPublish the bytes go to a temp
\* file that no lookup reads. Without it they go to the final name.
WriteRecord(p) ==
  LET k == want[p] IN
  /\ pc[p] = "tmp" /\ Ready(p)
  /\ rec' = IF ~LinkPublish /\ rec[k] = "none" THEN [rec EXCEPT ![k] = "partial"] ELSE rec
  /\ Goto(p, "link")
  /\ Quiet(p)
  /\ UNCHANGED <<want, got, lease, interest, flight, flightSh, liveOwn, slot, rustc, blobs,
                 failRec, runs, excuse, faults>>

\* The hard link fails on an existing record, which stays as it is.
LinkRecord(p) ==
  LET k == want[p] IN
  /\ pc[p] = "link" /\ Ready(p)
  /\ rec' = IF rec[k] = "full" THEN rec ELSE [rec EXCEPT ![k] = "full"]
  /\ Goto(p, IF BlobsFirst THEN "done-publish" ELSE "blobs")
  /\ Quiet(p)
  /\ UNCHANGED <<want, got, lease, interest, flight, flightSh, liveOwn, slot, rustc, blobs,
                 failRec, runs, excuse, faults>>

Published(p) ==
  /\ pc[p] = "done-publish" /\ Ready(p)
  /\ got' = [got EXCEPT ![p] = "ok"]
  /\ Goto(p, "unslot")
  /\ Note(p, <<"publish">>)
  /\ UNCHANGED <<want, lease, interest, flight, flightSh, liveOwn, slot, rustc, blobs, rec,
                 failRec, runs, excuse, faults>>

\* wrapper.rs drops the slot first, then the flight lock with the live lock.
DropSlot(p) ==
  /\ pc[p] = "unslot" /\ Ready(p)
  /\ slot' = [s \in Slots |-> IF slot[s] = p THEN None ELSE slot[s]]
  /\ Goto(p, "unflight")
  /\ Quiet(p)
  /\ UNCHANGED <<want, got, lease, interest, flight, flightSh, liveOwn, rustc, blobs, rec,
                 failRec, runs, excuse, faults>>

DropFlight(p) ==
  /\ pc[p] = "unflight" /\ Ready(p)
  /\ Finish(p)
  /\ Note(p, <<"release">>)
  /\ UNCHANGED <<want, got, rustc, blobs, rec, failRec, runs, excuse, faults>>

\* The code writes the trace line of the last step.
Log(p) ==
  /\ Logged /\ pend[p] # <<>>
  /\ pend' = [pend EXCEPT ![p] = <<>>]
  /\ UNCHANGED <<pc, want, got, lease, interest, flight, flightSh, liveOwn, slot, rustc,
                 blobs, rec, failRec, runs, excuse, faults>>

(***************************************************************************)
(* Faults                                                                  *)
(***************************************************************************)

\* SIGKILL of the wrapper. A compile that has started and is not published is lost.
Kill(p) ==
  /\ faults < MaxFaults
  /\ Alive(p)
  /\ Release(p)
  /\ Goto(p, "dead")
  /\ pend' = [pend EXCEPT ![p] = <<>>]
  /\ faults' = faults + 1
  /\ excuse' = IF rustc[p] \in {"running", "ok"} /\ got[p] = "none"
                 THEN [excuse EXCEPT ![want[p]] = @ + 1] ELSE excuse
  /\ UNCHANGED <<want, got, rustc, blobs, rec, failRec, runs>>

(***************************************************************************)
(* Specification                                                           *)
(***************************************************************************)

Step(p) ==
  \/ Start(p) \/ TakeInterest(p) \/ Lookup(p) \/ Claim(p) \/ WaitShared(p) \/ Unwait(p)
  \/ Recheck3a(p) \/ TakeLive(p) \/ MemOk(p) \/ TakeSlot(p) \/ Spawn(p) \/ Collect(p)
  \/ Blobs(p) \/ WriteRecord(p) \/ LinkRecord(p) \/ Published(p) \/ DropSlot(p)
  \/ DropFlight(p)

Next ==
  \/ \E p \in Procs : Step(p) \/ RustcEnd(p) \/ Kill(p) \/ Log(p)
  \/ /\ \A p \in Procs : pc[p] \in Terminal /\ rustc[p] # "running" /\ pend[p] = <<>>
     /\ UNCHANGED vars

Spec == Init /\ [][Next]_vars

\* Free memory may stay low forever, so MemOk has no fairness. MemFree has.
\* Kill has none. Every other step has weak fairness.
Fair(p) ==
  /\ WF_vars(Start(p) \/ TakeInterest(p) \/ Lookup(p) \/ Claim(p) \/ WaitShared(p)
             \/ Unwait(p) \/ Recheck3a(p) \/ TakeLive(p) \/ TakeSlot(p) \/ Spawn(p)
             \/ Collect(p) \/ Blobs(p) \/ WriteRecord(p) \/ LinkRecord(p)
             \/ Published(p) \/ DropSlot(p) \/ DropFlight(p))
  /\ WF_vars(MemFree(p))
  /\ WF_vars(RustcEnd(p))
  /\ WF_vars(Log(p))

LiveSpec == Spec /\ \A p \in Procs : Fair(p)

(***************************************************************************)
(* Properties                                                              *)
(***************************************************************************)

TypeOK ==
  /\ pc \in [Procs -> {"idle", "interest", "lookup", "claim", "wait", "unwait",
                       "recheck", "live", "mem", "slot", "spawn", "compile", "blobs",
                       "tmp", "link", "done-publish", "unslot", "unflight",
                       "done", "dead"}]
  /\ want \in [Procs -> Keys]
  /\ got \in [Procs -> {"none", "hit", "ok", "fail"}]
  /\ flight \in [Keys -> Procs \cup {None}]
  /\ slot \in [Slots -> Procs \cup {None}]
  /\ rustc \in [Procs -> {"none", "running", "ok", "failed"}]
  /\ rec \in [Keys -> {"none", "partial", "full"}]

InCompile(p) == pc[p] \in {"live", "mem", "slot", "spawn", "compile", "blobs", "tmp",
                           "link", "done-publish", "unslot"}

\* Single flight: at most one live wrapper compiles a key.
OneOwner ==
  \A k \in Keys : Cardinality({p \in Procs : want[p] = k /\ InCompile(p)}) <= 1

\* A rerun of a key needs a lost or a failed compile.
NoDoubleExec == \A k \in Keys : runs[k] <= 1 + excuse[k]

\* A failure reaches only the call whose own rustc failed.
FailOnlyOwn == \A p \in Procs : got[p] = "fail" => rustc[p] = "failed"

\* Two rustc processes never write one key at the same time, orphans included.
OrphanExclusion ==
  \A k \in Keys : Cardinality({p \in Procs : want[p] = k /\ rustc[p] = "running"}) <= 1

\* All rustc processes, orphans included, never exceed the slot count.
SlotCap == Cardinality({p \in Procs : rustc[p] = "running"}) <= N

\* A record under its final name is complete, and its blobs are in the store.
NoPartialRecord == \A k \in Keys : rec[k] # "partial"
RecordHasBlobs == \A k \in Keys : rec[k] = "full" => blobs[k]

EventualTerminal == \A p \in Procs : <>(pc[p] \in Terminal)

====
