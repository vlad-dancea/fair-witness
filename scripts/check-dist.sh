#!/usr/bin/env bash
# Checks that `dist plan` succeeds and that `.github/workflows/release.yml` builds the exact set
# of target triples configured in `dist-workspace.toml`.
set -euo pipefail
cd "$(git rev-parse --show-toplevel)"

planned=$(dist plan --output-format=json \
  | jq -r '.ci.github.artifacts_matrix.include[].targets[]' \
  | sort -u)

workflow=$(sed -n 's/^[[:space:]]*-[[:space:]]*target:[[:space:]]*\([a-zA-Z0-9_-]*\).*/\1/p' \
  .github/workflows/release.yml \
  | sort -u)

if [ -z "$planned" ]; then
  echo "error: dist plan returned no release targets" >&2
  exit 1
fi

if [ "$planned" != "$workflow" ]; then
  echo "error: .github/workflows/release.yml targets do not match dist-workspace.toml" >&2
  echo "planned by dist:" >&2
  printf '%s\n' "$planned" >&2
  echo "configured in .github/workflows/release.yml:" >&2
  printf '%s\n' "$workflow" >&2
  exit 1
fi
