#!/usr/bin/env bash
# The pre-commit hook: nothing for a change of documents only, else the local tier.
set -euo pipefail

cd "$(dirname "$0")/.."

staged=$(git diff --cached --name-only --no-renames)
if scripts/needs-checks.sh <<<"$staged"; then
  exec scripts/quick.sh
fi
echo "only documents changed: no checks"
