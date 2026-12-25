# Show the recipes
default:
    @just --list

# The local tier, the same as the pre-commit hook for a change of code
quick:
    scripts/quick.sh

# The full gate, the same steps as CI
check:
    scripts/check.sh

# The on-demand verification tier: full models, traces and proofs
verify-full:
    scripts/verify-full.sh

# Make git run the local tier before each commit
hooks:
    scripts/install-hooks.sh

# Formatting matches rustfmt
fmt:
    cargo fmt --all --check

# Clippy pedantic with warnings denied
clippy:
    cargo clippy --workspace --all-targets --locked -- -D warnings

# Whole-workspace lints with zero findings
korsai:
    korsai check .

# Unit and integration tests
test:
    cargo nextest run --workspace --locked
