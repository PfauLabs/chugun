---- MODULE TraceGc ----
(***************************************************************************)
(* Trace validation. The log of a collector run holds the records that it  *)
(* read, the leases and roots that it scanned, the records that were new   *)
(* at its second look, and the exec clones that a runner had. TraceGc      *)
(* starts in that state and lets only the collector steps run. A new       *)
(* record appears during the wait. Each step must write the next recorded  *)
(* line, and the guards of StoreGc must allow each delete. What the        *)
(* sessions do meanwhile is not part of this check; the mutants of         *)
(* StoreGc.tla cover it.                                                   *)
(*                                                                         *)
(* TLC checks the invariant NotAccepted. A violation is a behavior that    *)
(* writes the whole log. "No error" means that the guards reject the log.  *)
(***************************************************************************)
\* TraceData (written by trace-gc.sh for each log) defines TraceRecs, TraceBlobs,
\* TraceSess, TraceRunners, TraceBlobsOf, TraceEvents, the records that appear, TraceAdded,
\* and the state at the start: TraceRecsInit, TraceBlobsInit, TraceRootsInit, TraceLease,
\* TraceExecInit, TraceXl.
EXTENDS StoreGc, TraceData

TInit ==
  /\ blobs = TraceBlobsInit /\ aside = {} /\ recs = TraceRecsInit /\ roots = TraceRootsInit
  /\ used = {}
  /\ lease = TraceLease /\ held = [s \in Sess |-> FALSE]
  /\ st = [s \in Sess |-> IF TraceLease[s] = None THEN "none" ELSE "ready"]
  /\ gc = "idle" /\ runs = 0
  /\ kept = {} /\ snap1 = {} /\ snapR = {} /\ named = {}
  /\ wait = {} /\ grown = FALSE /\ old = FALSE
  /\ ex = TraceExecInit /\ xl = TraceXl
  /\ xs = [x \in Runners |-> IF TraceXl[x] = None THEN "none" ELSE "leased"]
  /\ bad = {} /\ ti = 0

Appear ==
  /\ gc = "wait" /\ ~(TraceAdded \subseteq recs)
  /\ recs' = recs \cup TraceAdded
  /\ UNCHANGED <<blobs, aside, roots, used, sessions, gc, runs, scan, wait, grown, old, execs, bad, ti>>

TSpec == TInit /\ [][GcStep \/ Appear]_vars

NotAccepted == ~(ti = Len(Trace) /\ gc = "idle")

====
