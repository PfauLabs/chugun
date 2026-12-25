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
cp README.md LICENSE-MIT LICENSE-APACHE "dist/$name/"

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
mkdir "$work/bin"
if [[ $host == *-windows-* ]]; then
  cp target/release/chugun.exe "dist/$name/"
  (cd dist && 7z a -bso0 "$name.zip" "$name")
  7z x -bso0 -o"$work" "dist/$name.zip"
  export PATH="$work/$name:$PATH"
else
  cp target/release/chugun "dist/$name/"
  tar -C dist -czf "dist/$name.tar.gz" "$name"
  tar -xzf "dist/$name.tar.gz" -C "$work"
  # Homebrew also puts a link to the program on PATH.
  ln -s "$work/$name/chugun" "$work/bin/chugun"
  export PATH="$work/bin:$PATH"
fi
rm -r "dist/$name"

test "$(chugun --version)" = "chugun $version"
chugun init
chugun doctor
chugun init --remove
