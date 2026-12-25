# chugun-rx and chugun q

`chugun-rx` is a rustc driver. It runs the front end of rustc for one crate and writes the facts of that crate in an owned format. `chugun q` reads these facts and answers navigation queries.

## Swap boundary

- `rustc_private` appears only in `crates/chugun-rx`. `verification/structure.sh` checks this.
- `crates/chugun-facts` owns the format: row types, the canonical encoding, the merged index, the queries and the store records. It names no rustc type.
- The format is `CRXF` version 1. A change of the rows changes the version and the producer name `chugun-rx/1`.
- A native front end can write the same rows. The index and the queries do not change.

## Build

- `crates/chugun-rx` is its own Cargo workspace. The root workspace excludes it, because the driver needs `rustc-dev` and `RUSTC_BOOTSTRAP=1`.
- `crates/chugun-rx/.cargo/config.toml` sets `RUSTC_BOOTSTRAP=1`. Cargo reads it when the working directory is inside `crates/chugun-rx`. The variable never reaches a crate of the user.
- One source builds on `1.101.0` and on `nightly-2026-09-02`. Install `rustc-dev` for each toolchain. `build.rs` reads `rustc-src` when it exists, to select two API shapes.
- A driver links the compiler libraries of the toolchain that built it. `build.rs` sets the rpath. A call for another toolchain runs that rustc unchanged and writes no facts.
- `chugun` finds the driver in `CHUGUN_RX`, or as `chugun-rx` beside the `chugun` executable.

## Driver

- Call: `chugun-rx <rustc> <rustc arguments>`. Cargo starts it as `RUSTC_WORKSPACE_WRAPPER`. Probe calls of Cargo run plain rustc.
- The driver runs rustc to the end. The rmeta of the crate is the same as a plain run gives.
- `CHUGUN_RX_OUT` is the directory for the fact files. Without it the driver writes nothing.
- `CHUGUN_RX_SECTIONS` lists the tables: `ide`, `iface`, `alloc`, `kir`. The default is `ide,iface,alloc`.
- `chugun-rx dump <file> [-v]` prints a decoded fact file.

## Tables

| Table | Rows |
|---|---|
| files | path, SHA-256 of the bytes that the driver read, length, external flag |
| defs | key, name, kind, visibility, byte range of the name token |
| uses | byte range of the token, index of the def, kind: read, write, call, impl, import |
| types | byte range of an expression or pattern, printed type, kind |
| impls | def, trait, self type, byte range |
| macros | call site range and the count of rows that its expansion left out |
| iface | `IfaceV1`: kind, visibility, flags, generics count, signature, fields |
| instances, layouts | KIR dump: symbol, body digest, position digest, block and statement counts, size and alignment |
| exported | symbols that the crate exports |
| alloc | `has_global_allocator`, `has_alloc_error_handler`, `allocator_kind`, allocator items |

- A def key is the crate name and the definition path. A local binding has the key of its owner, its name and the local id.
- A type prints with definition paths. Trimmed and visible paths depend on the other crates in scope, so they are not used.
- A resolution site is an identifier token. A span from a macro expansion gives no row. The macro table counts it.
- Spans are byte ranges of a file. The design wants token indexes under an item anchor. That needs the lexer of a later milestone.
- The body digest holds no position. The position digest holds file, line and column of each statement.
- An `--emit=metadata` run gives no `exported` rows and no KIR. Those tables need a run that generates code.

## Store

- The fact file of a unit is a blob. A record of kind `chugun-rx-facts/1` names it, with the group `rx:<workspace>:<unit>`. A newer record of a unit supersedes the older one.
- K1 holds the toolchain, the producer, the sections and the unit label. The unit label holds the crate name, the unit kind and a digest of cfg, edition and crate type.
- The reads of a record are the source files with their digests, and the dependency crate files.
- `<store>/rx/<workspace>/units.json` maps each unit label to its current record.
- `<store>/rx/<workspace>/index-<digest>.bin` is the merged index. It is derived data. The name holds the format version and the K2 of each unit.
- A unit is published only when each source file still has the digest that the driver saw.

## chugun q

```
chugun q [--json] [--no-refresh] def|refs|type <file>:<line>:<col>
chugun q [--json] [--no-refresh] symbols <text>
```

- A column counts characters, from 1.
- Without `--no-refresh`, `chugun q` runs `cargo check --workspace --all-targets` with the driver. It uses a target directory of its own under the store. Cargo reruns only the units that changed.
- The index is read with `pread`. A query reads a few rows.
- Every answer has a status. `Exact`: each file that the answer names has the digest that the facts saw. `Stale(files)`: a named file changed. `Partial(reason)`: the last refresh failed, or the position is inside a macro call that left out rows.
- A position in a file that changed gives `Stale`, never an answer from the old bytes.
- Each answered query appends `q:answered` to `<store>/stats/queries`.

## Checks

- O-index: `crates/chugun/tests/oindex.rs`. The driver runs a probe that walks the HIR once per point. The test compares the probe with the answers of the index for every word start of the sample files. The samples are chugun itself and a copy of `loom-format` of tgrs in `crates/chugun/tests/fixtures/rx-mini`.
- The probe shares the resolution helpers with the table builder. It is independent in traversal and lookup only.
- Run: `CHUGUN_RX=<driver> cargo test -p chugun --test oindex -- --ignored`. `CHUGUN_RX_TOOLCHAIN` selects the toolchain.
