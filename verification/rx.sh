#!/usr/bin/env bash
# Builds chugun-rx on both pinned toolchains and runs the O-index oracle. docs/CHUGUN_RX.md describes it.
set -euo pipefail

cd "$(dirname "$0")/.."
root=$PWD
tier=${1:-fast}

export RUSTC_WRAPPER=
export CARGO_BUILD_RUSTC_WRAPPER=
export CARGO_INCREMENTAL=0

stable=$(sed -n 's/^channel *= *"\(.*\)"/\1/p' rust-toolchain.toml)
nightly=nightly-2026-09-02

for tc in "$stable" "$nightly"; do
  rustup run "$tc" rustc --print sysroot >/dev/null 2>&1 || { echo "toolchain $tc is not installed" >&2; exit 1; }
  [ -d "$(rustup run "$tc" rustc --print sysroot)/lib/rustlib/rustc-src" ] ||
    ls "$(rustup run "$tc" rustc --print sysroot)"/lib/librustc_driver* >/dev/null 2>&1 ||
    { echo "toolchain $tc lacks rustc-dev: rustup component add rustc-dev --toolchain $tc" >&2; exit 1; }
done

build() {
  local tc=$1 dir=$2
  (cd crates/chugun-rx &&
    cargo "+$tc" fmt --check &&
    cargo "+$tc" clippy --all-targets --locked --target-dir "$dir" -- -D warnings &&
    cargo "+$tc" test --locked --target-dir "$dir")
}

build "$stable" target
build "$nightly" target-nightly

cd "$root"
CHUGUN_RX=$root/crates/chugun-rx/target/debug/chugun-rx cargo test --locked -p chugun --test oindex -- --ignored
if [ "$tier" = full ]; then
  CHUGUN_RX=$root/crates/chugun-rx/target-nightly/debug/chugun-rx CHUGUN_RX_TOOLCHAIN=$nightly \
    cargo test --locked -p chugun --test oindex -- --ignored
else
  CHUGUN_RX=$root/crates/chugun-rx/target-nightly/debug/chugun-rx CHUGUN_RX_TOOLCHAIN=$nightly \
    cargo test --locked -p chugun --test oindex -- --ignored answers_equal_rustc_facts_on_the_tgrs_sample known_answers
fi
