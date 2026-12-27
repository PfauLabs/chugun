---- MODULE StoreGc ----
(***************************************************************************)
(* The chugun store collector: crates/chugun-gc and the locks that it shares  *)
(* with the wrapper (crates/chugun-action/src/coord). docs/STORE_GC.md      *)
(* describes the protocol. docs/VERIFICATION.md maps each property to the  *)
(* code.                                                                   *)
(*                                                                         *)
(* A record is named by its key. A session is one wrapper call. It takes a *)
(* lease on one key, then the shared interest lock of the key. Then it     *)
(* loads the record of the key, or it stores the blobs of a record and     *)
(* then the record. At the end it writes its root line and dies. It holds  *)
(* the store lock shared for a whole publish and while it writes the root  *)
(* line. The lease needs the store lock too, for one step.                 *)
(*                                                                         *)
(* The collector does not hold the store lock while it scans and deletes.  *)
(* - It deletes a record under the exclusive interest lock of the key, and *)
(*   only when the stamp of the record is the one of the scan.             *)
(* - It moves the blobs that no record names aside. A session still loads  *)
(*   them, but a publish does not find them and stores them again.         *)
(* - It waits until each publish that began before has ended. One moment   *)
(*   without a holder of the store lock shows that, and so does the end of *)
(*   each session that had a lease.                                        *)
(* - It reads the records again, takes back each blob that one names, and  *)
(*   deletes the others.                                                   *)
(* - It deletes exec clones and shortens manifests in moments in which it  *)
(*   holds the store lock exclusive. Such a moment is one step here.       *)
(*                                                                         *)
(* The collector can die at any step. The next run takes all blobs back    *)
(* that are aside.                                                         *)
(*                                                                         *)
(* With Old = TRUE, a collector of chugun 0.4.5 or older runs too. It holds  *)
(* the store lock exclusive for its whole run and does not know the lock   *)
(* of the new collector.                                                   *)
(*                                                                         *)
(* Each Boolean switch turns one guard of the code on. A mutant cfg turns  *)
(* one switch off, and TLC must find a violation.                          *)
(*                                                                         *)
(* With Tracing = TRUE, each collector step matches the next line of a     *)
(* CHUGUN_TRACE log. TraceGc.tla checks a log against this model.            *)
(***************************************************************************)
EXTENDS Naturals, FiniteSets, Sequences

CONSTANTS
  Recs,         \* record keys
  Blobs,
  Sess,         \* wrapper sessions
  Runners,      \* test runners, which use exec clones
  BlobsOf,      \* BlobsOf[r]: the blobs that record r names
  MaxRuns,      \* collector runs, whole behavior
  Old,          \* TRUE: an old collector can run
  Tracing,      \* TRUE: collector steps match Trace
  Trace,        \* sequence of collector events
  GuardLease,   \* a record is deleted only when no lease of the scan holds its key
  GuardEvictLease, \* a record is evicted only when no lease of the scan holds its key
  GuardRoot,    \* a record is deleted only when no root of the scan holds its key
  GuardInterest, \* a record is deleted only under the exclusive interest lock
  GuardStamp,   \* a record is deleted only when nobody used it since the scan
  Settle,       \* the collector waits for the publishes before it reads the records again
  BySessions,   \* the end of the earlier sessions ends that wait too
  GuardNamed,   \* a blob that a record names after the wait comes back
  PubLock,      \* a session holds the shared store lock for the whole publish
  GuardExec,    \* an exec clone is deleted only when no lease holds it
  GuardExecRoot, \* an exec clone is deleted only when no held record names its blob
  Moment,       \* exec clones and manifests change only without a holder of the store lock
  GuardLine     \* a manifest is replaced only when it got no line since the scan

None == "none"

NoTrace == <<>>

DefBlobsOf == [r \in Recs |-> IF r = "r1" THEN {"b1"} ELSE {"b1", "b2"}]

VARIABLES
  blobs,      \* blobs that a publish finds in the store
  aside,      \* blobs that only a reader finds
  recs,       \* records in the store
  roots,      \* keys that a target directory holds: a unit in it came from the record, or did a short time ago
  used,       \* keys whose record got a new stamp since the last scan of the records
  lease,      \* lease[s]: the key that session s leases
  st,         \* st[s]: the step of session s
  held,       \* held[s]: session s loaded or published the record of its key
  gc,         \* collector phase
  runs,
  kept,       \* records of the scan that the collector did not delete
  snap1,      \* keys leased at the scan
  snapR,      \* keys that roots held at the scan
  wait,       \* sessions whose end the collector waits for
  named,      \* blobs that a record names after the wait
  grown,      \* a manifest got a line since the scan
  old,        \* the old collector holds the store lock
  ex,         \* blobs that have a private exec clone
  xl,         \* xl[x]: the blob whose exec clone runner x uses
  xs,         \* xs[x]: "none", "cloned" or "leased"
  bad,        \* ghost: the rules that the collector broke
  ti          \* trace lines matched

world == <<blobs, aside, recs, roots, used>>
sessions == <<lease, st, held>>
scan == <<kept, snap1, snapR, named>>
execs == <<ex, xl, xs>>
vars == <<world, sessions, gc, runs, scan, wait, grown, old, execs, bad, ti>>

Publishing == {"begun", "blobbed"}
Interested == {s \in Sess : st[s] \notin {"none", "leased"}}
Leased == {lease[s] : s \in {x \in Sess : st[x] # "none"}}
XLeased == {xl[x] : x \in {y \in Runners : xs[y] = "leased"}}
XUsed == {xl[x] : x \in {y \in Runners : xs[y] # "none"}}
NamedBy(rs) == UNION {BlobsOf[r] : r \in rs}

\* The stamp of a record matters only between the scan and the deletes. Without this limit, the
\* same states exist many times.
Use(k) == IF gc \in {"read", "leases", "recs"} THEN used \cup {k} ELSE used

\* Nobody holds the store lock.
Free ==
  /\ ~old
  /\ \A s \in Sess : st[s] # "opened" /\ (PubLock => st[s] \notin Publishing)
  /\ \A x \in Runners : xs[x] # "cloned"

Ev(e) ==
  IF Tracing THEN /\ ti < Len(Trace) /\ Trace[ti + 1] = e /\ ti' = ti + 1
  ELSE ti' = ti

Init ==
  /\ blobs = {} /\ aside = {} /\ recs = {} /\ roots = {} /\ used = {}
  /\ lease = [s \in Sess |-> None] /\ st = [s \in Sess |-> "none"]
  /\ held = [s \in Sess |-> FALSE]
  /\ gc = "idle" /\ runs = 0
  /\ kept = {} /\ snap1 = {} /\ snapR = {} /\ named = {}
  /\ wait = {} /\ grown = FALSE /\ old = FALSE
  /\ ex = {} /\ xl = [x \in Runners |-> None] /\ xs = [x \in Runners |-> "none"]
  /\ bad = {} /\ ti = 0

\* ---- Sessions ----

SetSt(s, step) == st' = [st EXCEPT ![s] = step]

Lease(s, k) ==
  /\ st[s] = "none" /\ ~old
  /\ lease' = [lease EXCEPT ![s] = k] /\ SetSt(s, "leased")
  /\ UNCHANGED <<world, held, gc, runs, scan, wait, grown, old, execs, bad, ti>>

Interest(s) ==
  /\ st[s] = "leased"
  /\ SetSt(s, "ready")
  /\ UNCHANGED <<world, lease, held, gc, runs, scan, wait, grown, old, execs, bad, ti>>

Load(s) ==
  /\ st[s] = "ready" /\ ~held[s]
  /\ lease[s] \in recs /\ BlobsOf[lease[s]] \subseteq (blobs \cup aside)
  /\ SetSt(s, "found") /\ held' = [held EXCEPT ![s] = TRUE]
  /\ UNCHANGED <<world, lease, gc, runs, scan, wait, grown, old, execs, bad, ti>>

\* A hit gives the record a new stamp after the delivery.
Stamp(s) ==
  /\ st[s] = "found"
  /\ SetSt(s, "ready") /\ used' = Use(lease[s])
  /\ UNCHANGED <<blobs, aside, recs, roots, lease, held, gc, runs, scan, wait, grown, old, execs, bad, ti>>

PubBegin(s) ==
  /\ st[s] = "ready" /\ ~held[s] /\ (PubLock => ~old)
  /\ SetSt(s, "begun")
  /\ UNCHANGED <<world, lease, held, gc, runs, scan, wait, grown, old, execs, bad, ti>>

\* A blob that is there stays as it is.
PubBlobs(s) ==
  /\ st[s] = "begun"
  /\ blobs' = blobs \cup BlobsOf[lease[s]]
  /\ SetSt(s, "blobbed")
  /\ UNCHANGED <<aside, recs, roots, used, lease, held, gc, runs, scan, wait, grown, old, execs, bad, ti>>

PubRecord(s) ==
  /\ st[s] = "blobbed"
  /\ recs' = recs \cup {lease[s]} /\ used' = Use(lease[s])
  /\ SetSt(s, "ready") /\ held' = [held EXCEPT ![s] = TRUE]
  /\ UNCHANGED <<blobs, aside, roots, lease, gc, runs, scan, wait, grown, old, execs, bad, ti>>

RootOpen(s) ==
  /\ st[s] = "ready" /\ held[s] /\ lease[s] \notin roots /\ ~old
  /\ SetSt(s, "opened")
  /\ UNCHANGED <<world, lease, held, gc, runs, scan, wait, grown, old, execs, bad, ti>>

RootWrite(s) ==
  /\ st[s] = "opened"
  /\ roots' = roots \cup {lease[s]} /\ grown' = (gc # "idle")
  /\ SetSt(s, "ready")
  /\ UNCHANGED <<blobs, aside, recs, used, lease, held, gc, runs, scan, wait, old, execs, bad, ti>>

\* The end of the call, or a kill at any step.
SessEnd(s) ==
  /\ st[s] # "none"
  /\ SetSt(s, "none")
  /\ lease' = [lease EXCEPT ![s] = None] /\ held' = [held EXCEPT ![s] = FALSE]
  /\ wait' = wait \ {s}
  /\ UNCHANGED <<world, gc, runs, scan, grown, old, execs, bad, ti>>

ExpireRoot(k) ==
  /\ k \in roots
  /\ roots' = roots \ {k}
  /\ UNCHANGED <<blobs, aside, recs, used, sessions, gc, runs, scan, wait, grown, old, execs, bad, ti>>

\* A test runner makes or finds the exec clone and then leases it, in one hold of the store lock.
RunClone(x, b) ==
  /\ xs[x] = "none" /\ ~old
  /\ xs' = [xs EXCEPT ![x] = "cloned"] /\ xl' = [xl EXCEPT ![x] = b] /\ ex' = ex \cup {b}
  /\ UNCHANGED <<world, sessions, gc, runs, scan, wait, grown, old, bad, ti>>

RunLease(x) ==
  /\ xs[x] = "cloned"
  /\ xs' = [xs EXCEPT ![x] = "leased"]
  /\ UNCHANGED <<world, sessions, gc, runs, scan, wait, grown, old, ex, xl, bad, ti>>

RunEnd(x) ==
  /\ xs[x] # "none"
  /\ xs' = [xs EXCEPT ![x] = "none"] /\ xl' = [xl EXCEPT ![x] = None]
  /\ UNCHANGED <<world, sessions, gc, runs, scan, wait, grown, old, ex, bad, ti>>

\* ---- The collector ----

GcStart ==
  /\ gc = "idle" /\ runs < MaxRuns
  /\ gc' = "locked" /\ runs' = runs + 1
  /\ blobs' = blobs \cup aside /\ aside' = {}
  /\ Ev(<<"lock">>)
  /\ UNCHANGED <<recs, roots, used, sessions, scan, wait, grown, old, execs, bad>>

GcRead ==
  /\ gc = "locked"
  /\ gc' = "read"
  /\ kept' = recs /\ used' = {}
  /\ Ev(<<"read", recs>>)
  /\ UNCHANGED <<blobs, aside, recs, roots, sessions, runs, snap1, snapR, named, wait, grown, old, execs, bad>>

GcLeases ==
  /\ gc = "read"
  /\ gc' = "leases"
  /\ snap1' = Leased
  /\ UNCHANGED <<world, sessions, runs, kept, snapR, named, wait, grown, old, execs, bad, ti>>

GcRoots ==
  /\ gc = "leases"
  /\ gc' = "recs"
  /\ snapR' = roots /\ grown' = FALSE
  /\ Ev(<<"scan1", snap1, roots>>)
  /\ UNCHANGED <<world, sessions, runs, kept, snap1, named, wait, old, execs, bad>>

CanDelete(r) ==
  /\ gc = "recs" /\ r \in kept
  /\ (GuardInterest => \A s \in Interested : lease[s] # r)
  /\ (GuardStamp => r \notin used)

Interfering(r) ==
  IF \E s \in Interested : lease[s] = r THEN {"leased"} ELSE {}

GcDelRec(r) ==
  /\ CanDelete(r)
  /\ (GuardLease => r \notin snap1)
  /\ (GuardRoot => r \notin snapR)
  /\ recs' = recs \ {r} /\ kept' = kept \ {r}
  /\ bad' = bad \cup Interfering(r) \cup (IF r \in roots THEN {"rooted"} ELSE {})
  /\ Ev(<<"delrec", r>>)
  /\ UNCHANGED <<blobs, aside, roots, used, sessions, gc, runs, snap1, snapR, named, wait, grown, old, execs>>

GcEvict(r) ==
  /\ CanDelete(r)
  /\ (GuardEvictLease => r \notin snap1)
  /\ recs' = recs \ {r} /\ kept' = kept \ {r}
  /\ bad' = bad \cup Interfering(r) \cup (IF r \in snap1 THEN {"evicted"} ELSE {})
  /\ Ev(<<"evict", r>>)
  /\ UNCHANGED <<blobs, aside, roots, used, sessions, gc, runs, snap1, snapR, named, wait, grown, old, execs>>

GcSweep ==
  /\ gc = "recs"
  /\ gc' = "sweep" /\ used' = {}
  /\ Ev(<<"sweep">>)
  /\ UNCHANGED <<blobs, aside, recs, roots, sessions, runs, scan, wait, grown, old, execs, bad>>

GcAside(b) ==
  /\ gc = "sweep" /\ b \in blobs /\ b \notin NamedBy(kept)
  /\ blobs' = blobs \ {b} /\ aside' = aside \cup {b}
  /\ Ev(<<"aside", b>>)
  /\ UNCHANGED <<recs, roots, used, sessions, gc, runs, scan, wait, grown, old, execs, bad>>

GcWait ==
  /\ gc = "sweep" /\ aside # {}
  /\ gc' = "wait"
  /\ wait' = {s \in Sess : st[s] # "none"}
  /\ UNCHANGED <<world, sessions, runs, scan, grown, old, execs, bad, ti>>

GcSettled ==
  /\ gc = "wait"
  /\ (Settle => Free \/ (BySessions /\ wait = {}))
  /\ gc' = "settled" /\ wait' = {}
  /\ Ev(<<"settled">>)
  /\ UNCHANGED <<world, sessions, runs, scan, grown, old, execs, bad>>

GcRescan ==
  /\ gc = "settled"
  /\ gc' = "drop"
  /\ named' = NamedBy(recs)
  /\ Ev(<<"rescan", recs \ kept>>)
  /\ UNCHANGED <<world, sessions, runs, kept, snap1, snapR, wait, grown, old, execs, bad>>

GcBack(b) ==
  /\ gc = "drop" /\ b \in aside \cap named
  /\ blobs' = blobs \cup {b} /\ aside' = aside \ {b}
  /\ Ev(<<"back", b>>)
  /\ UNCHANGED <<recs, roots, used, sessions, gc, runs, scan, wait, grown, old, execs, bad>>

GcDelBlob(b) ==
  /\ gc = "drop" /\ b \in aside
  /\ (GuardNamed => b \notin named)
  /\ aside' = aside \ {b}
  /\ Ev(<<"delblob", b>>)
  /\ UNCHANGED <<blobs, recs, roots, used, sessions, gc, runs, scan, wait, grown, old, execs, bad>>

GcSwept ==
  /\ gc \in {"sweep", "drop"} /\ aside = {}
  /\ gc' = "exec"
  /\ UNCHANGED <<world, sessions, runs, scan, wait, grown, old, execs, bad, ti>>

GcDelExec(b) ==
  /\ gc = "exec" /\ b \in ex
  /\ (Moment => Free)
  /\ (GuardExec => b \notin XLeased)
  /\ (GuardExecRoot => b \notin NamedBy(kept \cap (snap1 \cup snapR)))
  /\ ex' = ex \ {b}
  /\ bad' = bad \cup (IF b \in XUsed THEN {"exec leased"} ELSE {})
                \cup (IF b \in NamedBy(kept \cap (snap1 \cup snapR)) THEN {"exec rooted"} ELSE {})
  /\ Ev(<<"delexec", b>>)
  /\ UNCHANGED <<world, sessions, gc, runs, scan, wait, grown, old, xl, xs>>

\* Replaces the manifest with its lines of the scan. A session that has the file open writes
\* its line to the replaced file.
GcShorten ==
  /\ gc = "exec" /\ ~Tracing
  /\ (Moment => Free)
  /\ (GuardLine => ~grown)
  /\ gc' = "end"
  /\ bad' = bad \cup (IF grown \/ \E s \in Sess : st[s] = "opened" THEN {"line lost"} ELSE {})
  /\ UNCHANGED <<world, sessions, runs, scan, wait, grown, old, execs, ti>>

Forget ==
  /\ gc' = "idle" /\ wait' = {} /\ used' = {} /\ grown' = FALSE
  /\ kept' = {} /\ snap1' = {} /\ snapR' = {} /\ named' = {}
  /\ UNCHANGED <<blobs, aside, recs, roots, sessions, runs, old, execs, bad>>

GcEnd ==
  /\ gc \in {"exec", "end"}
  /\ Forget
  /\ Ev(<<"unlock">>)

GcKill ==
  /\ ~Tracing /\ gc # "idle"
  /\ Forget
  /\ UNCHANGED ti

\* ---- A collector of chugun 0.4.5 or older ----

OldLock ==
  /\ Old /\ Free
  /\ old' = TRUE
  /\ UNCHANGED <<world, sessions, gc, runs, scan, wait, grown, execs, bad, ti>>

OldDelRec(r) ==
  /\ old /\ r \in recs \ (Leased \cup roots)
  /\ recs' = recs \ {r}
  /\ UNCHANGED <<blobs, aside, roots, used, sessions, gc, runs, scan, wait, grown, old, execs, bad, ti>>

OldDelBlob(b) ==
  /\ old /\ b \in blobs \ NamedBy(recs)
  /\ blobs' = blobs \ {b}
  /\ UNCHANGED <<aside, recs, roots, used, sessions, gc, runs, scan, wait, grown, old, execs, bad, ti>>

OldUnlock ==
  /\ old
  /\ old' = FALSE
  /\ UNCHANGED <<world, sessions, gc, runs, scan, wait, grown, execs, bad, ti>>

SessStep(s) ==
  \/ Interest(s) \/ Load(s) \/ Stamp(s) \/ PubBegin(s) \/ PubBlobs(s) \/ PubRecord(s)
  \/ RootOpen(s) \/ RootWrite(s) \/ SessEnd(s)

GcStep ==
  \/ GcStart \/ GcRead \/ GcLeases \/ GcRoots \/ GcSweep \/ GcWait \/ GcSettled \/ GcRescan
  \/ GcSwept \/ GcEnd
  \/ \E r \in Recs : GcDelRec(r) \/ GcEvict(r)
  \/ \E b \in Blobs : GcAside(b) \/ GcBack(b) \/ GcDelBlob(b) \/ GcDelExec(b)

Next ==
  \/ \E s \in Sess, k \in Recs : Lease(s, k)
  \/ \E s \in Sess : SessStep(s)
  \/ \E k \in Recs : ExpireRoot(k)
  \/ \E x \in Runners, b \in Blobs : RunClone(x, b)
  \/ \E x \in Runners : RunLease(x) \/ RunEnd(x)
  \/ GcStep \/ GcShorten \/ GcKill
  \/ OldLock \/ OldUnlock
  \/ \E r \in Recs : OldDelRec(r)
  \/ \E b \in Blobs : OldDelBlob(b)

Spec == Init /\ [][Next]_vars

\* Each session ends at some time, and the collector goes on. New sessions can come for ever.
FairSpec == Spec /\ WF_vars(GcStep) /\ \A s \in Sess : WF_vars(SessEnd(s))

TypeOK ==
  /\ blobs \subseteq Blobs /\ aside \subseteq Blobs /\ recs \subseteq Recs /\ roots \subseteq Recs
  /\ used \subseteq Recs /\ kept \subseteq Recs /\ named \subseteq Blobs
  /\ lease \in [Sess -> Recs \cup {None}]
  /\ st \in [Sess -> {"none", "leased", "ready", "found", "begun", "blobbed", "opened"}]
  /\ held \in [Sess -> BOOLEAN]
  /\ ex \subseteq Blobs /\ xl \in [Runners -> Blobs \cup {None}]
  /\ gc \in {"idle", "locked", "read", "leases", "recs", "sweep", "wait", "settled", "drop", "exec", "end"}

\* A record under its final name has all its blobs in the store.
RecordHasBlobs == \A r \in recs : BlobsOf[r] \subseteq (blobs \cup aside)

\* A session that loaded a record finds all its blobs while the session lives. With
\* eviction this is the "never served wrong" half: an evicted record is a miss, never a
\* record without its blobs.
HeldHasBlobs == \A s \in Sess : held[s] => BlobsOf[lease[s]] \subseteq (blobs \cup aside)

\* A session that loaded or published a record finds the record while the session lives.
HeldRecordStays == \A s \in Sess : held[s] => lease[s] \in recs

\* The collector never deletes or evicts a record that a session can load or has loaded.
NoLeasedDelete == "leased" \notin bad

\* The collector never evicts a record whose key a lease of the scan holds.
NoLeasedEvict == "evicted" \notin bad

\* The collector never deletes a record whose key a root holds, except by eviction.
NoRootedDelete == "rooted" \notin bad

\* The collector never deletes an exec clone that a live runner uses.
NoLeasedExecDelete == "exec leased" \notin bad

\* The collector never deletes an exec clone whose blob a held record of the scan names.
NoRootedExecDelete == "exec rooted" \notin bad

\* No line of a manifest is lost.
NoLostLine == "line lost" \notin bad

\* The wait of the collector ends, also when builds never stop.
WaitEnds == (gc = "wait") ~> (gc # "wait")

====
