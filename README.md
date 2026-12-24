# kiln

kiln caches Cargo build actions across git worktrees. It is a `RUSTC_WRAPPER`, a linker wrapper, and a CLI.

Status: early development.

## Use

```
cargo install --path crates/kiln
kiln init              # each Cargo build uses kiln from now on, `kiln init --remove` undoes it
kiln doctor            # builds a small package twice and tells whether the cache works here
kiln status
kiln explain <crate>   # why a crate was compiled
```

The store collects itself after builds, and on macOS kiln compresses the store and the target directories (`docs/COMPACT.md`). Optional settings are in `~/.config/kiln/config.toml`, see `docs/STORE_GC.md`:

```toml
keep_days = 3    # days that an unused or replaced record stays
cap_gb = 100     # size limit of the store
floor_gb = 20    # free space that the disk keeps
```

`docs/WRAPPER.md` states what the wrapper caches and which calls pass through to plain rustc. `kiln help` lists the commands.

## Crates

| Crate | Content |
|---|---|
| `kiln` | The binary: the wrapper and the CLI |
| `kiln-rustc` | The rustc and Cargo adapter, with the `RUSTC_WRAPPER` entry point |
| `kiln-action` | The compiler-agnostic action cache: two-phase keys, records, hit delivery, coordinator |
| `kiln-store` | The content-addressed blob store |
| `kiln-watch` | The library that observes the proc macros inside rustc on macOS |
| `kiln-gc` | The collector of the store |
| `kiln-compact` | The compression of the store and the target directories |
| `kiln-sweep` | The collector of superseded Cargo build units |
| `kiln-spec` | Speculative pre-runs of the next Cargo command |
| `kiln-test` | The test result cache and the test runner |
| `kiln-fence`, `kiln-seccomp` | The fence for test processes on macOS and Linux |
| `kiln-facts`, `kiln-rx` | The facts of rustc and the queries of `kiln q` |

Dependencies point one way: `kiln-rustc` to `kiln-action` to `kiln-store`.

## Develop

```
just hooks   # once per clone
just check   # the full gate
just         # list the recipes
```

`AGENTS.md` holds the rules and the tools that the gate needs. `docs/` holds the design:

- `docs/WRAPPER.md`: the wrapper, its keys and its publish gates.
- `docs/ACTION_RECORD.md`: the record format.
- `docs/STORE_GC.md`: the collection of the store.
- `docs/COORDINATOR.md`: slots, leases and locks.
- `docs/VERIFICATION.md`: the critical properties and their evidence.

## License

Licensed under either of the [Apache License, Version 2.0](LICENSE-APACHE) or the [MIT license](LICENSE-MIT), at your option.
