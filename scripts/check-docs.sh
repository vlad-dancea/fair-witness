#!/usr/bin/env bash
# Compiles and runs crates/fair-witness/tests/docs.rs directly with rustc so docs checks run
# without waiting on Cargo or restoring a full dependency cache.
set -euo pipefail
cd "$(git rev-parse --show-toplevel)"

scratch=$(mktemp -d)
bin="$scratch/docs-check"
cleanup() {
  if [ -e "$bin" ]; then rm "$bin"; fi
  if [ -d "$scratch" ]; then rmdir "$scratch"; fi
}
trap cleanup EXIT

CARGO_MANIFEST_DIR="$PWD/crates/fair-witness" \
  rustc --edition 2024 --test crates/fair-witness/tests/docs.rs -o "$bin"
CARGO_MANIFEST_DIR="$PWD/crates/fair-witness" "$bin"
