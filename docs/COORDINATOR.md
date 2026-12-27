# Build coordinator

The coordinator makes one process compile a key while the other processes wait. It also limits the number of rustc processes on the machine. The model of the protocol is `verification/tla/Coordinator.tla`. See `docs/VERIFICATION.md`. All state is in `<store>/coord/` and `<store>/stats/`. The kernel releases every lock when its holder dies, so no lock needs stale-lock recovery.

## Wrapper flow

1. Derive `K1`. Create a session lease and append `K1` to it.
2. Take the shared interest lock of the key.
3. Look up the key. On a hit, deliver and stop. A hit takes no slot.
4. Take the exclusive flight lock of the key. If the lock is busy, one blocking call waits for it.
5. Look up the key again (step 3a). On a hit, stop.
6. Take the live lock. Wait for memory admission. Take a slot.
7. Run rustc and publish. Release the slot, then the flight lock.

A passthrough call and a probe such as `-vV` never reach step 1. They take no lock and no slot.

## Files

| Path | Holder | Meaning |
|---|---|---|
| `coord/flight/<xx>/<rest>.lock` | Owner, exclusive | Single flight of one key. |
| `coord/flight/<xx>/<rest>.interest` | Each interested process, shared. The collector, exclusive, for one delete | Interest in one key. |
| `coord/leases/<pid>-<ns>` | Session, exclusive | Body lists the keys that the session read. |
| `coord/flight/<xx>/<rest>.live` | Owner and its rustc, exclusive | Live compile of one key. |
| `coord/slots/<n>.lock` | Compile and its rustc, exclusive | One running compile. |
| `stats/events` | Nobody | Append-only counter lines. |
| `stats/fallbacks` | Nobody | Append-only fallback reasons. |

Every lock file is opened with close-on-exec. Rustc inherits two locks: the live lock as standard input, and the slot lock as a copy of the slot descriptor. See "Orphans".

## Failure hints

The owner writes no failure record. A waiter that gets the flight lock after a failed compile looks up the key again, finds no record, and compiles itself. The owner returns its own failure only. This satisfies `FailOnlyOwn`.

## Slots

- The slot count is `CHUGUN_SLOTS`. The default is the available parallelism, which is also the default job count of Cargo. With fewer slots than Cargo jobs, a compile waits for a slot where plain Cargo runs it.
- A process tries each slot with a non-blocking lock, starting at its pid modulo the count. If all slots are busy, it sleeps 20 ms and tries again.
- Cargo's jobserver still limits one Cargo process. Slots limit the sum over all processes.
- Processes with different `CHUGUN_SLOTS` values use the first N slot files each. The limit of the machine is then the largest value in use.

## Memory admission

Before a slot, the wrapper asks the system for the memory that it can hand out without paging. On macOS, the wrapper runs `vm_stat` and adds free, inactive, speculative and purgeable pages. On Linux, the wrapper reads `MemAvailable` from `/proc/meminfo`. Each cgroup v2 level above the process that sets `memory.max` lowers the answer to `memory.max` minus `memory.current`. The processes of one store share the answer in `coord/memory` for 250 ms, because a spawn of `vm_stat` takes 3 to 40 ms on a loaded machine. A stale answer only moves the gate in time, and the model lets the gate pass at any time. If the sum is below `CHUGUN_MIN_FREE_MB` (default 2048) and another compile holds a slot, the wrapper sleeps 500 ms and checks again. If no other compile runs, or the system gives no answer, the wrapper continues. The wait never lasts forever.

The check uses system-wide free memory. Per-process footprint accounting (`ri_phys_footprint`) needs unsafe code and is not built.

## Orphans

The owner holds an exclusive lock on `coord/flight/<xx>/<rest>.live`. The wrapper gives the descriptor to rustc as standard input, so rustc and its children keep the lock after the wrapper dies. A new owner takes the same lock before it starts rustc. If an orphan holds the lock, the new owner waits until the orphan exits. Two rustc processes never write one key at the same time, and the new compile overwrites any partial output. The wait is counted as `orphan-wait`.

The slot works the same way. Just before rustc starts, the wrapper makes a copy of the slot descriptor and clears its close-on-exec flag, with the safe `rustix` call `fcntl_setfd`. `Command` cannot pass an extra descriptor without unsafe code. The child inherits the copy, and the wrapper closes its copy at once after the spawn, so no later child gets the slot. The slot stays held until rustc and its children exit, also when the wrapper dies first. A killed wrapper then cannot raise the number of rustc processes above N.

Residual risk: a process that is not chugun, for example another Cargo run on the same output directory, is not excluded. Cargo holds its own build lock against that case.

## Windows

A lock of `LockFileEx` ends with the process that took it, also when a child has the file, and it stops each reader. So the locks that a child takes over are no such locks there.

- The live lock and a slot are files that chugun opens without sharing (`os::try_exclusive`). Nobody else can open such a file until the last process with a handle closes it. rustc gets the live lock as standard input, and the slot as an inherited handle.
- A lease is a file that chugun opens for writing and shares only for reading and deletion (`os::lease_file`). A scan that can open it for writing knows that the holder is gone, and it keeps this hold until the file is deleted (`os::take_over`).
- The interest lock, the flight lock and the store lock never go to a child. They use `File::lock` as elsewhere.
- A rustc that chugun watches ends when its wrapper is killed, because chugun is its debugger. The live lock and the slot are then free at once.
- A background process of chugun gets no handle of Cargo (`os::detach`). With one, Cargo would wait for the end of that process.

## Counters

`stats/events` has one line per event: `hit`, `miss`, or `<kind>-wait <ms>` where kind is `flight`, `slot`, `memory` or `orphan`. A writer appends one line with one write call and takes no lock. A total is the count or the sum of the lines. Two logs merge by concatenation, so the merge is a join. `chugun status` prints the totals, the fallback reasons, the busy slots now, and the number of live sessions. It removes lease files of dead sessions.

## Test map

| Test | TLA+ property or mutant |
|---|---|
| `sixteen_processes_on_one_key_compile_once` | `OneOwner`, `NoDoubleExec`, step 3a (`m-no-recheck`) |
| `killed_holder_does_not_block_the_waiter` | `EventualTerminal`, kernel release in `Kill`, dead lease reaped |
| `failure_of_the_owner_is_not_replayed_to_the_waiter` | `FailOnlyOwn`, `m-failure-record` |
| `compile_waits_for_the_orphan_of_a_killed_owner` | `OrphanExclusion`, `m-no-orphan-wait`, `m-no-live-stdin` |
| `slots_cap_concurrent_compiles` | `SlotCap`, `m-no-slot-lock` |
| `orphan_of_a_killed_wrapper_keeps_its_slot` | `SlotCap`, `m-no-slot-inherit` |
| `status_prints_counters` | Not modelled. |

The trace of each test above is checked against the model. See `docs/VERIFICATION.md`.

## Differences from the model

- Free memory is not modelled. The memory gate passes at any time (`MemOk`), or when no other compile holds a slot (`MemFree`). Only `MemFree` is fair.
- The model takes any free slot. The code tries the slots in a fixed order from its pid.
- A record is one variable per key. The model does not hold record contents, read sets or delivery.
- Faults are SIGKILLs of a wrapper. A power loss is not modelled.

## Design notes

- The wrapper is the runner. Only the store collector takes the interest lock exclusive. It deletes a record only while no process is interested in its key.
- No staging directory is used for the flight. Staging changes the output path that rustc sees, and path-neutral bytes are not proven for every output kind. chugun keeps the output directory and excludes an orphan with the live lock instead. See "Orphans".
- Slots wait by polling, not by a blocking lock. A blocking lock on one slot file cannot wait for any of N files.
- The wrapper takes a lease. Store collection (`docs/STORE_GC.md`) is the only reader of leases. The wrapper creates the lease under the shared store lock.

## Trace log

`CHUGUN_TRACE=<file>` makes the wrapper append one line per coordinator step to the file: `<pid> <event>`. Without the variable no event is formatted or written. Each line is one write call on a file opened for append. A step writes its line after it took effect.

| Event | Step |
|---|---|
| `lease <K1>` | The lease holds `K1`. |
| `interest` | The shared interest lock is held. |
| `lookup hit`, `lookup miss` | Step 3. |
| `claim won` | Step 4: the flight lock is held. |
| `recheck hit`, `recheck miss` | Step 3a. |
| `live` | The live lock is held. |
| `mem <N>` | Memory admission passed. N is the slot count. |
| `slot` | A slot is held. |
| `spawn` | rustc started. |
| `exit ok`, `exit fail` | rustc ended. |
| `publish` | The record is under its final name. |
| `release` | The slot and the flight lock are released. |

With `CHUGUN_TRACE_DIR=<dir>`, `crates/chugun/tests/coordinator.rs` gives each test its own log, `<dir>/<test name>.log`. `verification/tla/trace.sh` checks the logs against the model.

## Fair acquisition

The flight lock is one blocking exclusive `flock`, not a loop of tries. A waiter that makes a try can fail because another waiter holds a lock for a moment. A scheduler that alternates two such waiters for ever then gives a livelock. A blocking call has no such gap. Each call takes the flight lock at most once and then ends, so under weak fairness of each process step every call ends (`EventualTerminal`). The mutant `m-try-claim` is the old try-and-retry protocol, and TLC finds the livelock in it.

## Known windows

The model has no known window. Every property of `docs/VERIFICATION.md` holds for the code as built.
