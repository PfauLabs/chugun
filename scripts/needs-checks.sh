#!/usr/bin/env bash
# Reads changed paths, one per line. Succeeds when one of them can change what the checks see:
# every path except the documents and pictures that no code reads.
set -euo pipefail

grep -vE '^([^/]+\.md|docs/.*|assets/.*|LICENSE-[^/]*)$' > /dev/null
