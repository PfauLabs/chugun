#!/usr/bin/env bash
# Sets the version of both Cargo workspaces, in the manifests and the lock files.
# usage: set-version.sh <version>
set -euo pipefail

version=${1:?usage: set-version.sh <version>}
for manifest in Cargo.toml crates/chugun-rx/Cargo.toml; do
  perl -0pi -e "s/^version = \"[^\"]*\"\$/version = \"$version\"/m" "$manifest"
  perl -pi -e "s/^(chugun-[a-z0-9-]+ = \\{ version = \")[^\"]*(\", path = )/\${1}$version\${2}/" "$manifest"
  grep -qx "version = \"$version\"" "$manifest" || { echo "$manifest has no version line" >&2; exit 1; }
  cargo metadata --format-version 1 --manifest-path "$manifest" > /dev/null
done
