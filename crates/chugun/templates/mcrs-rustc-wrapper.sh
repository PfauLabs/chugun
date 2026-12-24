#!/bin/sh
# Stable-path workspace wrapper for the mcrs ECS lint driver.
#   rustc-wrapper <rustc> <rustc args>...   run the driver in place of rustc
#   rustc-wrapper --print-driver            print the path of the driver
# The driver is built once for each content hash of lints/ and the toolchain, then shared.
# A memo keeps the hash until a file or directory under lints/ is newer than the memo. The
# memo has the time at which the hashing started, so a write during the hashing is newer.
set -u

cache="${MCRS_LINT_CACHE:-${XDG_CACHE_HOME:-$HOME/.cache}/mcrs-lints}"

fail() {
    echo "error: $*" >&2
    exit 1
}

find_root() {
    for start in "$PWD" "${CARGO_MANIFEST_DIR:-}"; do
        dir=$start
        while [ -n "$dir" ] && [ "$dir" != / ]; do
            if [ -f "$dir/lints/Cargo.toml" ] && [ -f "$dir/lints/rust-toolchain.toml" ]; then
                echo "$dir"
                return 0
            fi
            dir=$(dirname "$dir")
        done
    done
    return 1
}

sources() {
    find Cargo.toml Cargo.lock rust-toolchain.toml build.rs src "$@" 2>/dev/null
}

content_hash() {
    memo="$cache/memo/$(printf '%s' "$1" | cksum | cut -d' ' -f1)"
    if [ -f "$memo" ] && [ -z "$(cd "$1/lints" && sources -newer "$memo" | head -n 1)" ]; then
        cat "$memo"
        return 0
    fi
    mkdir -p "$cache/memo" || return 1
    start="$memo.start.$$"
    : >"$start" || return 1
    channel=$(sed -n 's/^channel *= *"\(.*\)"/\1/p' "$1/lints/rust-toolchain.toml" | head -n 1)
    hash=$({
        echo "channel=$channel"
        env -u RUSTUP_TOOLCHAIN rustup run "$channel" rustc -vV 2>/dev/null
        cd "$1/lints" || exit 1
        sources -type f | LC_ALL=C sort | while read -r file; do
            echo "$file"
            shasum -a 256 <"$file"
        done
    } | shasum -a 256 | cut -c1-24)
    printf '%s\n' "$hash" >"$memo.$$" && touch -r "$start" "$memo.$$" && mv "$memo.$$" "$memo"
    rm -f "$start" "$memo.$$"
    echo "$hash"
}

build() {
    root=$1
    hash=$2
    scratch="$cache/$hash.tmp.$$"
    mkdir -p "$scratch/out" || return 1
    (
        cd "$root/lints" || exit 1
        env -i HOME="$HOME" PATH="$PATH" \
            ${RUSTUP_HOME:+RUSTUP_HOME="$RUSTUP_HOME"} \
            ${CARGO_HOME:+CARGO_HOME="$CARGO_HOME"} \
            ${TMPDIR:+TMPDIR="$TMPDIR"} \
            cargo build --release --locked --target-dir "$scratch/target" >&2
    ) || {
        rm -rf "$scratch"
        return 1
    }
    cp "$scratch/target/release/mcrs-lint-driver" "$scratch/out/" || return 1
    [ -d "$cache/$hash" ] || mv "$scratch/out" "$cache/$hash" 2>/dev/null
    rm -rf "$scratch"
    [ -x "$cache/$hash/mcrs-lint-driver" ]
}

ensure_driver() {
    root=$(find_root) || fail "no mcrs lints/ directory above $PWD"
    hash=$(content_hash "$root")
    driver="$cache/$hash/mcrs-lint-driver"
    if [ ! -x "$driver" ]; then
        mkdir -p "$cache" || fail "cannot create $cache"
        lock="$cache/$hash.lock"
        waited=0
        while ! mkdir "$lock" 2>/dev/null; do
            [ -x "$driver" ] && break
            holder=$(cat "$lock/pid" 2>/dev/null)
            if [ -n "$holder" ] && ! kill -0 "$holder" 2>/dev/null; then
                rm -rf "$lock"
                continue
            fi
            waited=$((waited + 1))
            [ "$waited" -gt 1800 ] && fail "timed out waiting for the lint driver build"
            sleep 1
        done
        if [ ! -x "$driver" ]; then
            echo $$ >"$lock/pid"
            echo "building the ECS lint driver $hash" >&2
            build "$root" "$hash" || {
                rm -rf "$lock"
                fail "the ECS lint driver does not build"
            }
        fi
        rm -rf "$lock"
    fi
    echo "$driver"
}

if [ "${1:-}" = --print-driver ]; then
    ensure_driver
    exit
fi
driver=$(ensure_driver) || exit 1
exec "$driver" "$@"
