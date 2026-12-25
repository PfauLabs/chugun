#!/usr/bin/env bash
# Builds the release archive for this machine into dist/, installs it into an empty directory and
# lets it check itself.
# usage: build-archive.sh <version>
set -euo pipefail

version=${1:?usage: build-archive.sh <version>}
host=$(rustc -vV | sed -n 's/^host: //p')
name="chugun-$version-$host"

cargo build --release --locked -p chugun
rm -rf "dist/$name"
mkdir -p "dist/$name"
cp target/release/chugun README.md LICENSE-MIT LICENSE-APACHE "dist/$name/"
tar -C dist -czf "dist/$name.tar.gz" "$name"
rm -r "dist/$name"

# Homebrew also puts a link to the program on PATH.
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
mkdir "$work/bin"
tar -xzf "dist/$name.tar.gz" -C "$work"
ln -s "$work/$name/chugun" "$work/bin/chugun"
export PATH="$work/bin:$PATH"
test "$(chugun --version)" = "chugun $version"
chugun init
chugun doctor
chugun init --remove
