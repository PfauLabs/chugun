# Action record format, version 1

An action record is one JSON file. It maps a `K1` to the outputs of one rustc call and to the reads that the call made.

## Location

`<store>/actions/<first 2 hex of K1>/<remaining hex of K1>/<K2>.json`

One `K1` can have several records. A reader tries them newest first. The first publish for a `K2` stays. The file is written to a temporary name and then hard-linked, so a reader never sees a partial record. A record that does not parse, or has another `v`, is ignored. A record is at most 1 MiB.

## Fields

| Field | Type | Meaning |
|---|---|---|
| `v` | number | Format version. Always 1. |
| `k1` | hex | Digest of the declared inputs. |
| `k2` | hex | Digest of `k1` and the `reads` array. |
| `tool` | string | First line of `rustc -vV`. For people only. |
| `kind` | string | Action kind with the producer identity, `rustc-compile/<32 hex digits>`. The build script hashes the key-relevant adapter sources (`chugun-rustc/build/identity.rs` lists them). Every key preimage starts with it. A change of a listed source gives new keys. Other files do not change it. |
| `crate` | string | Crate name. For people only. |
| `reads` | array | Facts that a consumer must check. |
| `outputs` | array | Files that a hit writes to `--out-dir`. |
| `stdout_blob`, `stderr_blob` | string or null | Store key of the captured text, with path tokens. |
| `created_ns` | number | Creation time. |
| `group` | string, optional | Records of one group replace each other. Only executables have it. It is not part of `K1` or `K2`. |

The keys are sorted. Digests are lower-case SHA-256 hex.

## Reads

| `t` | Fields | Holds when |
|---|---|---|
| `file` | `path`, `digest` | The file at the resolved path has this digest. |
| `absent` | `path` | Nothing exists at the resolved path. |
| `env` | `name`, `digest` | The HMAC of the current value equals `digest`. `UNSET` means the variable is not set. |
| `roots` | `names`, `digest` | The digest of the named roots equals the producer one. |
| `unique` | `files`, `dirs` | No listed directory holds a file with the name of a listed file, except at the path of that file. One entry covers all pairs. |
| `derived` | `spec`, `digest` | The tool recomputes the digest for `spec` and gets the same value. Today the tool derives the projection of `$CARGO_MANIFEST_DIR/Cargo.toml`. |

A path is `$TOKEN/relative`, or an absolute path that is outside every root. In `remapped` mode (see `WRAPPER.md`) an absolute path under the working directory also stays absolute, because `$CWD` stands for relative paths only. For each file in dep-info there is one `file` read. An executable record has more reads from the linker (see "Linker reads"). For each Rust source file that is not the crate root there is one `absent` read for the other module path: `n.rs` gives `n/mod.rs`, and `n/mod.rs` gives `n.rs`. Rustc does not report these candidates.

### Linker reads

An executable compile runs ld64 with `-dependency_info`. After a successful run the record gets these reads in addition to the dep-info reads.

- A `file` read for each input file that ld64 opened (`.tbd`, `.dylib`, `.a`, framework files). Object files in the output directory are skipped, and a path that dep-info lists stays one read.
- An `absent` read for each path that ld64 probed and did not find. A file that appears at such a path makes the call a miss.

A changed input or an existing probed path at publish time stops the publish. See "Linker inputs" in `WRAPPER.md`.

## Key preimage

`K1` is the SHA-256 of the action kind and a sequence of fields. Each field is the tag length, the tag, the value length and the value. The lengths are 8-byte little-endian integers. The framing makes one sequence decode in one way only.

An `--extern` input has two fields, `extern-prefix` (for example `noprelude:`, or empty) and `extern` (the crate name). A prefix and a name cannot move bytes into each other. An executable adds the `link-identity` field. Its digest covers the value of `LIBRARY_PATH` when it is set with absolute entries. `chugun-rustc/src/key.rs` lists all fields in order.

## Outputs

Each output has `role` (`rlib`, `rmeta`, `dep-info`, `exe` or `obj`), `exposure`, `form`, `name`, `blob` (a store key, `sha256:<hex>`) and `size`. Two optional flags default to false. `executable` makes a hit set the execute bits. `keep` makes a hit leave an existing file as it is when its digest equals the blob.

- `exposure` tells what dependents read. `interface` means that a dependent reads the output as its input and keys on its digest. `implementation` and `auxiliary` outputs do not enter dependent keys. For rustc, `rmeta` is `interface`. An `rlib` is `implementation` when rustc keeps metadata in a separate file (the argument vector has `-Z embed-metadata=no`), and `interface` otherwise. The dep-info file is `auxiliary`.
- `form` is `file` or `template`. A `template` blob is text with root tokens. The tool finishes it on a hit. The dep-info template has the value of each `# env-dep:` line removed.

A hit writes a template by a temporary file and a rename. A killed process leaves a temporary file, never a short output file.

After a publish, the wrapper replaces each `rlib` and `exe` output in the output directory with a clone of its blob. The clone has the bytes, the mode and the modification time of the file that it replaces, so Cargo sees no change. The clone goes to a temporary name beside the output and a rename puts it in place. If any step fails, the original file stays. On a Linux file system without clones, such as ext4, the original file stays, because a copy saves nothing.

A failed run is never stored, so a record has no exit status.

## Store layout around records

```
<store>/objects/sha256/<2 hex>/<62 hex>   blobs, mode 0444
<store>/packed/sha256/<2 hex>/<62 hex>    blobs that `chugun compact` packed on Linux, see `COMPACT.md`
<store>/aside/<objects or packed>/...      blobs that a collection looks at once more before it deletes them
<store>/actions/...                        records
<store>/targets/                         target directory manifests, the roots of store collection
<store>/coord/gc.lock                      store lock
<store>/coord/collect.lock                 lock of the collector
<store>/statcache/                         stat fingerprint to digest cache
<store>/answers/                           what the tools of Xcode answered
<store>/probe/                             rustc probe results
<store>/hmac.key                           key for environment digests
<store>/chugun.log                           decision log
```
