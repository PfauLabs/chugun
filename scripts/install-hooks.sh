#!/usr/bin/env bash
set -euo pipefail

root="$(git -C "$(dirname "$0")/.." rev-parse --show-toplevel)"
hook="$root/.git/hooks/pre-commit"
printf '#!/usr/bin/env bash\nexec "$(git rev-parse --show-toplevel)/scripts/pre-commit.sh"\n' > "$hook"
chmod +x "$hook"
