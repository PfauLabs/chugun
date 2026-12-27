# Store collection

`chugun gc` deletes records and blobs that nothing holds. The model of the protocol is `verification/tla/StoreGc.tla`. See `docs/VERIFICATION.md`.

## Command

- `chugun gc` prints a report and deletes nothing.
- `chugun gc --delete --yes` deletes.
- `--json` prints the report as JSON.

The report shows apparent and physical bytes of the store before and after, and the bytes of each deleted blob kind (`exe`, `rlib`, `rmeta`, `obj`, `diagnostics`, `orphan`). Physical bytes are `st_blocks` times 512, and for a compressed file on btrfs the limit that `docs/COMPACT.md` describes. A worktree file that clones a deleted blob keeps the extents alive, so the physical gain can be lower than the report.

## Collection by itself

After a compile, the wrapper reads the time of `<store>/coord/gc.stamp`. When it is one hour old, the wrapper sets it to now and starts `chugun gc --auto` in the background. A new store waits one hour. The collection writes one line `collected label=gc blobs=<n> bytes=<n>` to the log of the store, or the reason why it failed.

A collection holds the store lock, so a build waits for it. The collection of a store with 288 records takes 0.05 s.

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

The report counts the removed directories as kind `exec`.

## Rules

1. A record is deleted only if it is superseded or expired, and no lease and no target directory holds it.
2. A record is expired when its last use is `keep_days` old.
3. A record is evicted only if the store is above its cap or the volume is below its floor, and no lease holds its key.
4. A blob is deleted only if no remaining record and no remaining file that is not a record names it.
5. If the bytes of one record file cannot be read, the blob sweep and the eviction are skipped.
6. Staging directories and temporary files older than one hour are removed.

## Store lock

`<store>/coord/gc.lock` is a `flock`. A wrapper holds it shared while it creates its lease, while it writes a manifest line, and during a whole publish. The collector holds it exclusive for the whole run. So the collector never sees a half publish or a new lease, and a publish that shares a blob with a deleted record cannot lose the blob. The kernel releases the lock when a process dies.

## Trace log

With `CHUGUN_TRACE=<file>`, a collection writes these lines.

| Event | Meaning |
|---|---|
| `lock` | The exclusive lock is held. |
| `rec <K1> <blob>...` | A record key and the blobs that its records name. |
| `exec <digest>` | An exec directory exists. |
| `scan1 <leased>... \| <rooted>... \| <digest>...` | The leased keys, the held keys, and the exec directories that a lease holds. |
| `delrec <K1>` | The last record of the key is deleted. |
| `evict <K1>` | The last record of the key is deleted, and the run evicted at least one record of the key. |
| `sweep` | The blob phase starts. |
| `delblob <blob>` | A blob is deleted. |
| `delexec <digest>` | An exec directory is deleted. |
| `unlock` | The collection ends. |

`verification/tla/trace-gc.sh` checks a log against the model.

## Known windows

- The model starts a trace in the state that the log describes. It does not check that the scan found every live lease.
- A process that dies between a publish and its manifest line leaves a record that nothing holds. The record stays for `keep_days`.
- A key is the unit of the model. Two records of one key are one record there.
- The model does not contain files that are not records. Rule 4 for them has an example test.

## Target directories

`chugun sweep <target-dir>...` reports the superseded units of target directories, and `--delete` removes them. It never runs by itself, because a target directory can hold files that Cargo did not make. It reads both layouts of Cargo: `build/<package>/<hash>/`, and the older `.fingerprint/<package>-<hash>/` with the outputs in `deps`, `examples` and `build`. The incremental state that chugun keeps for a unit goes with the unit. A state whose unit is gone goes too. The state directories that rustc names itself stay, because their names do not tell the unit. A state that chugun cloned from another target directory is a state of the unit like any other. The store holds no incremental state, and a target directory that gave a state does not have to stay.
