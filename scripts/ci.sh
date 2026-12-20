#!/usr/bin/env bash
# Everything that must pass at the end of a milestone.
set -euo pipefail
cd "$(dirname "$0")/.."

cargo fmt --check
cargo clippy --all-targets --locked -- -D warnings
cargo deny check
cargo test --locked
bash scripts/container-check.sh
