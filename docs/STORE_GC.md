# Store collection

`chugun gc` deletes records and blobs that nothing holds. The model of the protocol is `verification/tla/StoreGc.tla`. See `docs/VERIFICATION.md`.

## Command

- `chugun gc` prints a report and deletes nothing.
- `chugun gc --delete --yes` deletes.
- `--json` prints the report as JSON.

The report shows apparent and physical bytes of the store before and after, and the bytes of each deleted blob kind (`exe`, `rlib`, `rmeta`, `obj`, `diagnostics`, `orphan`). Physical bytes are `st_blocks` times 512, and for a compressed file on btrfs the limit that `docs/COMPACT.md` describes. A worktree file that clones a deleted blob keeps the extents alive, so the physical gain can be lower than the report.

## Collection by itself

After a compile, the wrapper reads the time of `<store>/coord/gc.stamp`. When it is one hour old, the wrapper sets it to now and starts `chugun gc --auto` in the background. A new store waits one hour. The collection writes one line `collected label=gc blobs=<n> bytes=<n>` to the log of the store, or the reason why it failed.

Builds go on while a collection runs, see "Locks". The collection of a store with 50000 records, 200000 blobs and 100000 units in target directories takes one to two minutes on a busy machine. The longest hit in this time took 36 ms, and 10 ms without a collection.

## Settings

The file is `$XDG_CONFIG_HOME/chugun/config.toml`, or `~/.config/chugun/config.toml`. `CHUGUN_CONFIG` names another file. Each field is optional.

| Field | Default | Meaning |
|---|---|---|
| `auto` | `true` | Work in the background after builds. `false` stops the collection and the compression. |
| `compress` | `true` | Compress the store and the target directories in the background, see `docs/COMPACT.md`. |
| `keep_days` | `3` | Days that a record stays after its last use, or after an edit replaced it. |
| `cap_gb` | `100` | The size limit of the store in GiB. `CHUGUN_STORE_CAP_GB` replaces it. |
| `floor_gb` | `20` | The free space of the volume in GiB. For a volume of `chugun volume`, the free space of its disk counts too. `CHUGUN_STORE_FLOOR_GB` replaces it. |

An unknown field or a bad value is an error, and nothing is collected.

## Roots and leases

- A manifest is one file per target directory in `<store>/targets/`. A target directory is the nearest directory with the file `CACHEDIR.TAG` of Cargo.
- After a hit or a publish, the wrapper appends a line with the time, the `K2` of the record, and the dep-info file of the unit. A unit that stays out of the store, such as an edit of an incremental unit, gets a line without a record.
- The last line of a unit holds its record while the dep-info file exists. So a removed worktree, `cargo clean` and `chugun sweep` release the records.
- The line before it holds its record for `keep_days` after the change. A switch back to the earlier source then hits. An executable that a newer record of its group replaces goes at once, because no other compile reads it.
- On a volume of `chugun volume` (`docs/COMPACT.md`), a collection that deletes first removes the build directories of workspaces that are gone.
- A collection drops the lines that hold nothing any more.
- A lease is a live session lease of the coordinator (`docs/COORDINATOR.md`). A leased key is always held. The lease ends after the manifest line is written.
- A session can also lease a path with `Lease::hold_path`. A collection and `chugun sweep --delete` leave a leased path, and everything under it, alone.

## Cap and eviction

A hit sets the modification time of its record file to the time of the hit. The call has no `fsync`. A failed call leaves the old time.

After the plan of superseded and expired records, the collector computes two numbers.

- The usage is the physical bytes of the store, minus the blobs that no remaining record names.
- The free space is the free bytes of the volume, plus those blobs.

If the usage is above the cap, or the free space is below the floor, the collector evicts records until both limits hold. The order is this:

1. Records that no unit in a target directory came from. In this part, the records that no hit used go first, oldest creation first. Then come the others, oldest hit first. A record counts as hit when its file time is at least 60 s later than its creation.
2. The other records in the same order, and only for the cap. The target directory has clones of their blobs, so a delete gives the disk no space. Without this rule, a disk that is almost full would empty the store again and again.

A live lease always holds its key. A file in the record directory whose key is not known is never evicted.

An evicted record is a later miss. The wrapper then compiles again and publishes a new record. A hit never delivers an evicted record, because a lookup needs the record file and all its blobs. A record that lost a blob in another way, or whose file is damaged, does not stay in the way: a compile with the same reads puts its own record in its place (`Services::publish_record`).

Physical bytes of a blob count in full, also when a worktree file clones it. So the bytes that eviction frees on disk can be lower than the plan.

## Facts about files

`<store>/answers/`, `<store>/lineage/` and `<store>/statcache/` hold facts about files outside the store. A collection removes an entry 30 days after chugun wrote it, but not the lineage of a library that a record delivers. A lost entry costs a new read of the file, or a key that shares less.

## Files that are not records

A file in the record directory can fail to read as a record of this format. Examples are a record of an older shape and a record of a newer version. No lookup of this build delivers such a file.

- The collector holds every blob whose content key, `sha256:<64 hex digits>`, occurs in the text of the file.
- The collector deletes the file when it is older than 14 days and than `keep_days`, and no lease holds its key.
- Eviction treats the file as a record that no hit used, with its modification time as its creation.

If the bytes of a record file cannot be read, the blob sweep and the eviction do not run.

## Exec directory

`<store>/exec/<blob digest>/` holds the private clone of a binary for a test run. The directory name is the lower-case hex digest of the blob. A clone shares extents with its blob, so the bytes stay on disk until the clone goes.

A collection removes an exec directory unless one of these holds.

1. A live session leases a path under the directory.
2. A held record names the blob of the directory.

The report counts the removed directories as kind `exec`. A directory that found no moment of the store lock in 10 s stays for the next collection, and the report counts it as postponed.

## Rules

1. A record is deleted only if it is superseded or expired, and no lease and no target directory holds it. A record that a build uses at the time of the delete, or used since the scan, is not deleted.
2. A record is expired when its last use is `keep_days` old.
3. A record is evicted only if the store is above its cap or the volume is below its floor, and no lease holds its key.
4. A blob is deleted only if no remaining record and no remaining file that is not a record names it. This holds at the scan, and again after each publish that began before the blob went aside.
5. If the bytes of one record file or one directory of records cannot be read, the blob sweep and the eviction are skipped. If this occurs at the second look, each blob comes back.
6. Staging directories and temporary files older than one hour are removed.

## Locks

The collector scans the store without a lock that a build waits for. The scan takes most of the time, and the time grows with the store. The kernel releases each lock when its process dies.

| Lock | Holder | Purpose |
|---|---|---|
| `<store>/coord/collect.lock` | The collector for its whole run, and `chugun compact` for one batch, exclusive | Only one process deletes or replaces objects. No build takes this lock. |
| `<store>/coord/gc.lock`, the store lock | A wrapper, shared: while it creates its lease, while it writes a manifest line, and during a whole publish | The collector sees no half publish. |
| The same | The collector, exclusive, for moments | See "Moments". |
| `<store>/coord/flight/<xx>/<rest>.interest` | A wrapper, shared, from before the first lookup of the key until its end | The record of the key is in use. |
| The same | The collector, exclusive, for the delete of one record | A build that wants the same key waits for one delete. |

### Steps of a collection

1. Take the lock of the collector. Bring back each object that a killed collection left aside.
2. Read the records, then the leases, then the manifests. The order is important. A build that used a record before step 2 has its lease until its manifest line is there, so the collector sees one of the two. A build that uses a record later changes the time of the record file.
3. Make the plan of the superseded, expired and evicted records.
4. Delete each record of the plan. The collector tries the exclusive interest lock of the key. If a build has the key, the record stays. If the time of the record file is not the one of step 2, the record stays. The clock of some file systems moves in steps of up to 16 ms. A build that uses a record in the same step as step 2, and ends before the delete, is not seen. That costs a later compile.
5. Move each blob that no remaining record names from `objects/` and `packed/` to `aside/`. A reader looks there too, so it finds the blob at each instant. A publish does not look there, so it stores the same bytes again.
6. Wait until each publish that runs now has ended. Such a publish can have found the blob before step 5, and its record can come later.
7. Read the record files that are new or have another time than in step 2. Bring back each blob that one of them names. Delete the others.
8. Delete the exec directories that nothing holds.
9. Remove old staging files, shorten the manifests, and remove old facts.

When step 5 finds no blob, steps 6 and 7 do not run.

### The wait for publishes

Step 6 ends when one of these occurs. The collector looks each 20 ms.

- For one moment, nobody holds the store lock. The collector takes the exclusive lock without a wait and releases it at once.
- Each build that had a lease on a key at the start of step 6 has ended. New builds do not count. So the wait ends also when builds hold the store lock all the time.

A build that hangs during its publish stops the collection at this step. Other builds do not notice it.

### Moments

Steps 8 and 9 need the exclusive store lock, because a test runner finds a clone and leases it in one hold of the store lock, and a wrapper opens a manifest and writes its line in one hold.

- The collector takes the lock only when nobody holds it. It never waits in the lock, so no build waits for a build.
- The collector starts no new work 10 ms after it took the lock. Then it releases the lock for at least 20 ms.
- In one moment, the collector reads the leases of the live sessions, renames exec directories to `staging/`, and replaces manifests. It deletes the renamed directories without the lock.
- A manifest that got a line since step 2 stays as it is until the next collection.
- When no moment comes for 10 s, the rest of the work stays for the next collection.

So a build waits for one moment at most each time it takes the store lock. The length of a moment depends on the number of live sessions and not on the size of the store.

### Two versions of chugun on one store

A collector of chugun 0.4.5 or older holds the store lock exclusive for its whole run, and builds wait for it. It does not know `aside/` and `collect.lock`. Both collectors can run at the same time. Each one deletes only what no record names, and the later one deletes less.

A wrapper of chugun 0.4.5 or older has the same leases and takes the same interest lock and store lock, so its publish loses no blob. It does not look in `aside/`. If it needs a blob that is aside, it compiles.

## Trace log

With `CHUGUN_TRACE=<file>`, a collection writes these lines.

| Event | Meaning |
|---|---|
| `lock` | The collection starts. |
| `rec <K1> <blob>...` | A record key and the blobs that its records name. |
| `exec <digest>` | An exec directory exists. |
| `scan1 <leased>... \| <rooted>...` | The leased keys and the held keys. |
| `delrec <K1>` | The last record of the key is deleted. |
| `evict <K1>` | The last record of the key is deleted, and the run evicted at least one record of the key. |
| `sweep` | The blob phase starts. |
| `aside <blob>` | A blob that no record names is aside. |
| `settled` | Each publish that began before has ended. |
| `added <K1> <blob>...` | A record that is new, or was used, since the scan. |
| `rescan` | The collector knows each new record. |
| `back <blob>` | A new record names the blob. |
| `delblob <blob>` | A blob is deleted. |
| `moment <digest>...` | The store lock is held. The exec directories that a lease holds. |
| `delexec <digest>` | An exec directory is deleted. |
| `unlock` | The collection ends. |

`verification/tla/trace-gc.sh` checks a log against the model.

## Known windows

- The model starts a trace in the state that the log describes. It does not check that the scan found every live lease.
- A process that dies between a publish and its manifest line leaves a record that nothing holds. The record stays for `keep_days`.
- A key is the unit of the model. Two records of one key are one record there.
- The model does not contain files that are not records. Rule 4 for them has an example test.
- A hit tells its use of a record by the time of the file. If that call fails, or if two uses and the scan between them fall into one tick of the clock of the file system, the collector can delete a record that a target directory holds. This costs a later compile.
- A wrapper of chugun 0.4.5 or older that publishes a record which is there already does not change its time. The same result is possible.
- The test cache has no records that the collector knows (`docs/TEST_CACHE.md`), so the collector can delete its blobs as before.

## Target directories

`chugun sweep <target-dir>...` reports the superseded units of target directories, and `--delete` removes them. It never runs by itself, because a target directory can hold files that Cargo did not make. It reads both layouts of Cargo: `build/<package>/<hash>/`, and the older `.fingerprint/<package>-<hash>/` with the outputs in `deps`, `examples` and `build`. The incremental state that chugun keeps for a unit goes with the unit. A state whose unit is gone goes too. The state directories that rustc names itself stay, because their names do not tell the unit. A state that chugun cloned from another target directory is a state of the unit like any other. The store holds no incremental state, and a target directory that gave a state does not have to stay.
