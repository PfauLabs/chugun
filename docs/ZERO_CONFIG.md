# Zero configuration

This note states, for each class of call that chugun does not cache without configuration, whether chugun can cache it soundly with no `chugun.toml`, and how.

## Rule

A record is sound when its key covers every input that can change the outputs. A proc macro and a workspace wrapper are code that runs inside the compile. chugun caches such code only when chugun can bound what it reads. The bound comes from a review (the global list), a declaration (`chugun.toml`), or a check that chugun runs itself.

## Proc macro

Answer: yes, with no list and no source check. chugun watches the calls of the macro while rustc runs, and each read becomes a read of the record. See `docs/WRAPPER.md`, "Watch". The next section applies where no watch runs, such as on Linux without glibc.

## Workspace proc macro and registry macro that the list does not name

Answer: yes, with a source check, for a macro that does no I/O. Configuration stays as a fallback.

- A macro reads the world only through a named API. Examples are `std::fs`, `std::env`, `std::process`, `std::net`, the clock, a `Path` method such as `exists`, a foreign function, inline assembly, and the span file APIs of `proc_macro`.
- chugun reads the sources of each crate in the closure of the macro and rejects the macro when one source names such an API. The list of names is in `crates/chugun-rustc/src/macros/scan.rs`.
- The closure comes from the lineage of the dylib: the libraries that it links, and the files that rustc read for each one (`docs/WRAPPER.md`, "Lineage"). A file whose digest moved since the compile stops the check. A macro that chugun did not compile has no lineage, and the check then rejects it until it is compiled again.
- Some names are harmless in most places. `env` can be a variable and `metadata` can be a field. The check rejects a module name such as `fs` or `env` only as a step of a path, in a `use` or in an `extern crate`, and a method name such as `exists` only in a call or a path. A name after `.` or before `(` is no module, and a name with `::` on both sides is no method.
- A `macro_rules` macro can take a step of a path from its caller (`$a.$b()`, `std::$m`). A name that such a macro gets in its arguments counts too, also when it comes through another macro.
- `env::var("NAME")` with a literal name is accepted. The record of each unit that loads the macro then holds the variable, whether the macro reads it in this unit or not.
- The code in `quote!`, `quote_spanned!` and `parse_quote!` is for the unit that calls the macro. The macro does not run it, so the check skips it. The expression for the span in `quote_spanned!` does run.
- Some libraries hold a use that a review found harmless. For example, `proc-macro2` has methods that name a source file, and a caller that uses one names it too. The global list holds each such expression (`[[known]]`), and the check accepts it in each version of the package. Any other use of such a name is refused, so a new version of the package needs no review and cannot bring in a read.
- Compile-time macros of the macro crate (`env!`, `include_str!`) are allowed. They run when the macro builds, and the digest of the dylib covers their result.
- The check reads the sources with the lexer that rustc uses (`ra-ap-rustc_lexer`), so no literal and no comment can hide a name. A raw C string is rejected, because its extent depends on the edition.
- The check rejects `include!`, a `#[path]` that does not name a `.rs` file, `extern` with an ABI, `#[link]`, metavariable expressions, a glob import of `std`, another name for `std`, and a second proc-macro crate in the closure. Each can hide a name from a scan of the text.
- The expansion of a second macro is code of the first one. The check accepts such a macro when the global list names it (`emitters`). The review states that each name in its expansion is in its sources or in the code that calls it. The check then reads its sources with the code in `quote!` too.
- The result is kept under the store, keyed by the digest of the dylib, the lists and the producer identity, which holds the source of the check. A change of the check gives new keys, so a record that an older check let in cannot hit.

Limit: the check is a deny list. It is sound only if the list holds every std API that reads the world. A Seatbelt or seccomp fence could observe file reads, but neither can observe a read of the environment or the clock, so a fence alone is not enough. `CHUGUN_AUDIT=1` checks the result on real builds.

## Workspace wrapper (for example, the mcrs lint driver)

Answer: no. It stays configuration only.

- The wrapper is a script that runs a driver. Both can read any file and any variable. The mcrs driver reads `Cargo.lock` and does not write it into dep-info.
- The digest of the driver binary fixes its code, but not its reads. A fence could find file reads, but not variable reads.
- `chugun.toml` declares the reads (`env`, `files`, `sidecar`). Without the declaration, the call passes through.

## Flags `-vV`, `--print` and `--version`

Answer: there is nothing to cache. These calls are probes of Cargo. They do not compile and take milliseconds. chugun passes them through with the reason `policy:probe`, so they do not count as unsupported flags.
