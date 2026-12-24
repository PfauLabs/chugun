#!/usr/bin/env bash
# Fails when a staged change touches a critical component but none of its specs or proofs.
# The pairs are in critical.txt. CHUGUN_SPEC_UNCHANGED=1 accepts a change that keeps every
# modelled property; state the reason in the commit message.
set -euo pipefail
cd "$(dirname "$0")/.."

staged=$(git diff --cached --name-only)
[ -n "$staged" ] || exit 0
failed=0
while read -r critical artifacts; do
  case "$critical" in ''|'#'*) continue ;; esac
  grep -q "^$critical" <<<"$staged" || continue
  covered=0
  for artifact in $artifacts; do
    grep -q "^$artifact" <<<"$staged" && covered=1
  done
  if [ $covered = 0 ]; then
    echo "FAIL $critical changed, but none of: $artifacts"
    failed=1
  fi
done < verification/critical.txt
if [ $failed = 1 ] && [ "${CHUGUN_SPEC_UNCHANGED:-}" = 1 ]; then
  echo "CHUGUN_SPEC_UNCHANGED=1: accepted without a spec or proof change"
  exit 0
fi
exit $failed
