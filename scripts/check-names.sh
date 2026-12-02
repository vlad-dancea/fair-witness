#!/usr/bin/env bash
# Fails when the earlier project name appears in a tracked file or path. AGENTS.md bans it from
# the tree. The pattern is built from parts, so this file does not match itself.
set -euo pipefail
cd "$(git rev-parse --show-toplevel)"

old="damap"
pattern="${old}[-_]?hel""per"

status=0
if hits=$(git grep -n -I -i -E "$pattern" --); then
  printf '%s\n' "$hits"
  status=1
fi
if paths=$(git ls-files | grep -i -E "$pattern"); then
  printf '%s\n' "$paths" | sed 's/$/: the path holds the earlier project name/'
  status=1
fi
if [ "$status" -ne 0 ]; then
  echo "error: the lines above use the earlier project name. AGENTS.md bans it from the tree. Use fair-witness." >&2
fi
exit "$status"
