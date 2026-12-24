---- MODULE StoreGc ----
(***************************************************************************)
(* The chugun store collector: crates/chugun-gc and the lock that the wrapper  *)
(* takes in crates/chugun-action/src/coord/gc.rs. docs/STORE_GC.md describes *)
(* the protocol. docs/VERIFICATION.md maps each property to the code.      *)
(*                                                                         *)
(* A record is named by its key. A session holds a lease on one key and    *)
(* loads the record of that key. A publisher stores the blobs of a record  *)
(* and then the record. The collector holds the exclusive store lock for   *)
(* its whole run. Each wrapper takes the shared store lock for the step    *)
(* that writes its lease and for a whole publish.                          *)
(*                                                                         *)
(* A session writes its root line after the load or the publish, and its   *)
(* lease holds the key until then. The model gives the root at the lease,  *)
(* and ExpireRoot can take it away at any time, so it covers both orders.  *)
(*                                                                         *)
(* Above the size cap of the store, the collector evicts records that no   *)
(* lease holds, also when a root holds them. A load needs the record, so a *)
(* session that comes after an eviction misses and does not load.          *)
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
  Pubs,         \* publishers
  BlobsOf,      \* BlobsOf[r]: the blobs that record r names
  MaxRuns,      \* collector runs, whole behavior
  Tracing,      \* TRUE: collector steps match Trace
  Trace,        \* sequence of collector events
  GuardLease,   \* a record is deleted only when no lease scanned at the start holds its key
  GuardRoot,    \* a record is deleted only when no root holds its key
  GuardEvictLease, \* a record is evicted only when no lease scanned at the start holds its key
  GuardExec,    \* an exec clone is deleted only when no lease holds it
  GuardExecRoot, \* an exec clone is deleted only when no held record names its blob
  GuardRef,     \* a blob is deleted only when no record names it
  PubLock,      \* a publisher holds the shared store lock for the whole publish
  LeaseLock     \* a session holds the shared store lock while it writes its lease

None == "none"

NoTrace == <<>>

DefBlobsOf == [r \in Recs |-> IF r = "r1" THEN {"b1"} ELSE {"b1", "b2"}]

VARIABLES
  blobs,      \* blobs in the store
  recs,       \* records in the store
  roots,      \* keys that a target directory holds: a unit in it came from the record, or did a short time ago
  lease,      \* lease[s]: the key that session s leases
  held,       \* held[s]: the record that session s loaded
  pst,        \* pst[p]: "idle", "begun" or "blobbed"
  pw,         \* pw[p]: the record that publisher p writes
  gc,         \* collector phase
  runs,
  snap1,      \* keys leased when the collector scanned the first time
  snapR,      \* keys that roots held at that scan
  deletedLeased,  \* ghost: a record was deleted while a session leased its key
  deletedRooted,  \* ghost: a record was deleted while a root held its key
  ex,         \* blobs that have a private exec clone
  xl,         \* xl[s]: the blob whose exec clone session s leases
  snapX,      \* blobs whose exec clone a lease held at the scan
  deletedExecLeased,  \* ghost: an exec clone was deleted while a session leased it
  deletedExecRooted,  \* ghost: an exec clone was deleted while a held record named its blob
  ti          \* trace lines matched

vars == <<blobs, recs, roots, lease, held, pst, pw, gc, runs, snap1, snapR, ex, xl, snapX, deletedExecLeased, deletedExecRooted,
          deletedLeased, deletedRooted, ti>>

Leased == {lease[s] : s \in {x \in Sess : lease[x] # None}}
XLeased == {xl[s] : s \in {x \in Sess : xl[x] # None}}

Ev(e) ==
  IF Tracing THEN /\ ti < Len(Trace) /\ Trace[ti + 1] = e /\ ti' = ti + 1
  ELSE ti' = ti

Quiet == ~Tracing \/ gc = "idle"

Init ==
  /\ blobs = {} /\ recs = {} /\ roots = {}
  /\ lease = [s \in Sess |-> None] /\ held = [s \in Sess |-> None]
  /\ pst = [p \in Pubs |-> "idle"] /\ pw = [p \in Pubs |-> None]
  /\ gc = "idle" /\ runs = 0
  /\ snap1 = {} /\ snapR = {}
  /\ deletedLeased = FALSE /\ deletedRooted = FALSE
  /\ ex = {} /\ xl = [s \in Sess |-> None] /\ snapX = {}
  /\ deletedExecLeased = FALSE /\ deletedExecRooted = FALSE
  /\ ti = 0

Hold(s, k) ==
  /\ lease[s] = None
  /\ (LeaseLock => gc = "idle")
  /\ lease' = [lease EXCEPT ![s] = k]
  /\ roots' = roots \cup {k}
  /\ UNCHANGED <<blobs, recs, held, pst, pw, gc, runs, snap1, snapR, deletedLeased, deletedRooted, ti, ex, xl, snapX, deletedExecLeased, deletedExecRooted>>

Load(s) ==
  /\ lease[s] # None /\ held[s] = None
  /\ lease[s] \in recs /\ BlobsOf[lease[s]] \subseteq blobs
  /\ held' = [held EXCEPT ![s] = lease[s]]
  /\ UNCHANGED <<blobs, recs, roots, lease, pst, pw, gc, runs, snap1, snapR, deletedLeased, deletedRooted, ti, ex, xl, snapX, deletedExecLeased, deletedExecRooted>>

SessEnd(s) ==
  /\ Quiet
  /\ lease' = [lease EXCEPT ![s] = None]
  /\ held' = [held EXCEPT ![s] = None]
  /\ xl' = [xl EXCEPT ![s] = None]
  /\ UNCHANGED <<blobs, recs, roots, pst, pw, gc, runs, snap1, snapR, deletedLeased, deletedRooted, ti, ex, snapX, deletedExecLeased, deletedExecRooted>>

ExpireRoot(k) ==
  /\ Quiet
  /\ k \in roots
  /\ roots' = roots \ {k}
  /\ UNCHANGED <<blobs, recs, lease, held, pst, pw, gc, runs, snap1, snapR, deletedLeased, deletedRooted, ti, ex, xl, snapX, deletedExecLeased, deletedExecRooted>>

PubBegin(p, r) ==
  /\ pst[p] = "idle" /\ r \notin recs
  /\ (PubLock => gc = "idle")
  /\ pst' = [pst EXCEPT ![p] = "begun"]
  /\ pw' = [pw EXCEPT ![p] = r]
  /\ UNCHANGED <<blobs, recs, roots, lease, held, gc, runs, snap1, snapR, deletedLeased, deletedRooted, ti, ex, xl, snapX, deletedExecLeased, deletedExecRooted>>

PubBlobs(p) ==
  /\ pst[p] = "begun"
  /\ blobs' = blobs \cup BlobsOf[pw[p]]
  /\ pst' = [pst EXCEPT ![p] = "blobbed"]
  /\ UNCHANGED <<recs, roots, lease, held, pw, gc, runs, snap1, snapR, deletedLeased, deletedRooted, ti, ex, xl, snapX, deletedExecLeased, deletedExecRooted>>

PubRecord(p) ==
  /\ pst[p] = "blobbed"
  /\ recs' = recs \cup {pw[p]}
  /\ pst' = [pst EXCEPT ![p] = "idle"]
  /\ pw' = [pw EXCEPT ![p] = None]
  /\ UNCHANGED <<blobs, roots, lease, held, gc, runs, snap1, snapR, deletedLeased, deletedRooted, ti, ex, xl, snapX, deletedExecLeased, deletedExecRooted>>

PubKill(p) ==
  /\ Quiet
  /\ pst[p] # "idle"
  /\ pst' = [pst EXCEPT ![p] = "idle"]
  /\ pw' = [pw EXCEPT ![p] = None]
  /\ UNCHANGED <<blobs, recs, roots, lease, held, gc, runs, snap1, snapR, deletedLeased, deletedRooted, ti, ex, xl, snapX, deletedExecLeased, deletedExecRooted>>

GcLock ==
  /\ gc = "idle" /\ runs < MaxRuns
  /\ (PubLock => \A p \in Pubs : pst[p] = "idle")
  /\ gc' = "locked" /\ runs' = runs + 1
  /\ Ev(<<"lock">>)
  /\ UNCHANGED <<blobs, recs, roots, lease, held, pst, pw, snap1, snapR, deletedLeased, deletedRooted, ex, xl, snapX, deletedExecLeased, deletedExecRooted>>

GcRead ==
  /\ gc = "locked"
  /\ gc' = "read"
  /\ Ev(<<"read", recs>>)
  /\ UNCHANGED <<blobs, recs, roots, lease, held, pst, pw, runs, snap1, snapR, deletedLeased, deletedRooted, ex, xl, snapX, deletedExecLeased, deletedExecRooted>>

GcScan1 ==
  /\ gc = "read"
  /\ gc' = "recs"
  /\ snap1' = Leased /\ snapR' = roots /\ snapX' = XLeased
  /\ Ev(<<"scan1", Leased, roots, XLeased>>)
  /\ UNCHANGED <<blobs, recs, roots, lease, held, pst, pw, runs, deletedLeased, deletedRooted, ex, xl, deletedExecLeased, deletedExecRooted>>

GcDelRec(r) ==
  /\ gc = "recs" /\ r \in recs
  /\ (GuardLease => r \notin snap1)
  /\ (GuardRoot => r \notin snapR)
  /\ recs' = recs \ {r}
  /\ deletedLeased' = (deletedLeased \/ r \in Leased)
  /\ deletedRooted' = (deletedRooted \/ r \in roots)
  /\ Ev(<<"delrec", r>>)
  /\ UNCHANGED <<blobs, roots, lease, held, pst, pw, gc, runs, snap1, snapR, ex, xl, snapX, deletedExecLeased, deletedExecRooted>>

GcEvict(r) ==
  /\ gc = "recs" /\ r \in recs
  /\ (GuardEvictLease => r \notin snap1)
  /\ recs' = recs \ {r}
  /\ deletedLeased' = (deletedLeased \/ r \in Leased)
  /\ Ev(<<"evict", r>>)
  /\ UNCHANGED <<blobs, roots, lease, held, pst, pw, gc, runs, snap1, snapR, deletedRooted, ex, xl, snapX, deletedExecLeased, deletedExecRooted>>

GcSweep ==
  /\ gc = "recs"
  /\ gc' = "blobs"
  /\ Ev(<<"sweep">>)
  /\ UNCHANGED <<blobs, recs, roots, lease, held, pst, pw, runs, snap1, snapR, deletedLeased, deletedRooted, ex, xl, snapX, deletedExecLeased, deletedExecRooted>>

GcDelBlob(b) ==
  /\ gc = "blobs" /\ b \in blobs
  /\ (GuardRef => \A r \in recs : b \notin BlobsOf[r])
  /\ blobs' = blobs \ {b}
  /\ Ev(<<"delblob", b>>)
  /\ UNCHANGED <<recs, roots, lease, held, pst, pw, gc, runs, snap1, snapR, deletedLeased, deletedRooted, ex, xl, snapX, deletedExecLeased, deletedExecRooted>>

RunHold(s, b) ==
  /\ xl[s] = None /\ b \in blobs
  /\ (LeaseLock => gc = "idle")
  /\ xl' = [xl EXCEPT ![s] = b]
  /\ ex' = ex \cup {b}
  /\ UNCHANGED <<blobs, recs, roots, lease, held, pst, pw, gc, runs, snap1, snapR, deletedLeased, deletedRooted, ti, snapX, deletedExecLeased, deletedExecRooted>>

GcDelExec(b) ==
  /\ gc = "blobs" /\ b \in ex
  /\ (GuardExec => b \notin snapX)
  /\ (GuardExecRoot => \A k \in (snap1 \cup snapR) \cap recs : b \notin BlobsOf[k])
  /\ ex' = ex \ {b}
  /\ deletedExecLeased' = (deletedExecLeased \/ b \in XLeased)
  /\ deletedExecRooted' = (deletedExecRooted \/ \E k \in (Leased \cup roots) \cap recs : b \in BlobsOf[k])
  /\ Ev(<<"delexec", b>>)
  /\ UNCHANGED <<blobs, recs, roots, lease, held, pst, pw, gc, runs, snap1, snapR, deletedLeased, deletedRooted, xl, snapX>>

GcUnlock ==
  /\ gc = "blobs"
  /\ gc' = "idle"
  /\ Ev(<<"unlock">>)
  /\ UNCHANGED <<blobs, recs, roots, lease, held, pst, pw, runs, snap1, snapR, deletedLeased, deletedRooted, ex, xl, snapX, deletedExecLeased, deletedExecRooted>>

Next ==
  \/ \E s \in Sess, k \in Recs : Hold(s, k)
  \/ \E s \in Sess : Load(s) \/ SessEnd(s)
  \/ \E k \in Recs : ExpireRoot(k)
  \/ \E p \in Pubs, r \in Recs : PubBegin(p, r)
  \/ \E p \in Pubs : PubBlobs(p) \/ PubRecord(p) \/ PubKill(p)
  \/ GcLock \/ GcRead \/ GcScan1 \/ GcSweep \/ GcUnlock
  \/ \E r \in Recs : GcDelRec(r) \/ GcEvict(r)
  \/ \E b \in Blobs : GcDelBlob(b) \/ GcDelExec(b)
  \/ \E s \in Sess, b \in Blobs : RunHold(s, b)

Spec == Init /\ [][Next]_vars

TypeOK ==
  /\ blobs \subseteq Blobs /\ recs \subseteq Recs /\ roots \subseteq Recs
  /\ lease \in [Sess -> Recs \cup {None}]
  /\ held \in [Sess -> Recs \cup {None}]
  /\ pst \in [Pubs -> {"idle", "begun", "blobbed"}]
  /\ ex \subseteq Blobs /\ xl \in [Sess -> Blobs \cup {None}]
  /\ gc \in {"idle", "locked", "read", "recs", "blobs"}

\* A record under its final name has all its blobs in the store.
RecordHasBlobs == \A r \in recs : BlobsOf[r] \subseteq blobs

\* A session that loaded a record finds all its blobs while the session lives. With
\* eviction this is the "never served wrong" half: an evicted record is a miss, never a
\* record without its blobs.
HeldHasBlobs == \A s \in Sess : held[s] # None => BlobsOf[held[s]] \subseteq blobs

\* The collector never deletes or evicts a record whose key a session leases.
NoLeasedDelete == ~deletedLeased

\* The collector never deletes a record whose key a root holds, except by eviction.
NoRootedDelete == ~deletedRooted

\* The collector never deletes an exec clone that a live session leases.
NoLeasedExecDelete == ~deletedExecLeased

\* The collector never deletes an exec clone whose blob a held record names.
NoRootedExecDelete == ~deletedExecRooted

====
