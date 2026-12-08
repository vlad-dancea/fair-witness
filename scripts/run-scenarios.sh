#!/usr/bin/env bash
# Builds the workspace binaries once (sharing the feature graph of `cargo test`) and executes the
# exact `fair-witness-scenarios` binary Cargo produced, honoring CARGO_TARGET_DIR,
# CARGO_BUILD_TARGET_DIR, build.target-dir, and CARGO_BUILD_TARGET.
set -euo pipefail
cd "$(git rev-parse --show-toplevel)"

bin=$(cargo build --locked --workspace --bins --message-format=json \
  | jq -r 'select(.reason == "compiler-artifact" and .target.name == "fair-witness-scenarios" and (.target.kind | index("bin")) and .executable != null) | .executable' \
  | tail -1)

if [ -z "$bin" ] || [ ! -x "$bin" ]; then
  echo "error: cargo build did not report an executable for fair-witness-scenarios" >&2
  exit 1
fi

exec "$bin" "$@"
