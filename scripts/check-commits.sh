#!/usr/bin/env bash
# Checks the commits of the branch that are not on origin/main against the commit rules in
# AGENTS.md. Merge commits are skipped, because AGENTS.md asks for `git merge origin/main`.
set -euo pipefail
cd "$(git rev-parse --show-toplevel)"

if [ "${GITHUB_EVENT_NAME:-}" = push ] && [ "${GITHUB_REF:-}" = refs/heads/main ]; then
  echo "check:commits: a push to main, so there is no branch to check."
  exit 0
fi
if ! git rev-parse --verify --quiet refs/remotes/origin/main >/dev/null; then
  echo "check:commits: origin/main is missing, so there is nothing to compare with. Run git fetch origin."
  exit 0
fi

status=0
fail() {
  echo "error: commit $1 \"$2\": $3" >&2
  status=1
}

while read -r sha; do
  [ -n "$sha" ] || continue
  short=$(git rev-parse --short "$sha")
  title=$(git log -1 --format=%s "$sha")
  body=$(git log -1 --format=%B "$sha")

  if grep -q -i -E '^[a-z]+(\([^)]*\))?!?: ' <<<"$title"; then
    fail "$short" "$title" "the title has a type prefix. AGENTS.md: titles are imperative, in sentence case and without a type prefix."
  fi
  if ! grep -q -E '^[[:upper:]]' <<<"$title"; then
    fail "$short" "$title" "the title does not start with a capital letter. AGENTS.md: titles are in sentence case."
  fi
  if grep -q -E '\.$' <<<"$title"; then
    fail "$short" "$title" "the title ends in a period. AGENTS.md: titles are imperative and in sentence case, like \"Release only pushes that change the binaries\"."
  fi
  if grep -q -i -E '^co-authored-by:' <<<"$body"; then
    fail "$short" "$title" "the message has a Co-Authored-By trailer. AGENTS.md: add no Co-Authored-By lines or other AI attribution."
  fi
  if grep -q -i -E 'generated with' <<<"$body"; then
    fail "$short" "$title" "the message has a \"Generated with\" line. AGENTS.md: add no Co-Authored-By lines or other AI attribution."
  fi
done < <(git rev-list --no-merges --reverse origin/main..HEAD)

exit "$status"
