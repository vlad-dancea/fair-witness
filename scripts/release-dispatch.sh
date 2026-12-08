#!/usr/bin/env bash
# Decides whether `main` differs from the latest published or in-progress release in files that
# change the shipped binaries. When it does, tags a detached version-bump commit and dispatches
# `release.yml` on `main` (so release builds share `refs/heads/main` caches across tags).
set -euo pipefail
cd "$(git rev-parse --show-toplevel)"

sha="${GITHUB_SHA:-$(git rev-parse HEAD)}"
repo="${GITHUB_REPOSITORY:?GITHUB_REPOSITORY is required}"

# Active release runs on main (new layout) and on tag refs (legacy transition).
active_runs=$(gh api "repos/$repo/actions/workflows/release.yml/runs?per_page=30" \
  --jq '[.workflow_runs[] | select(.status != "completed") | {title: .display_title, branch: .head_branch}]')

base=""
for tag in $(git tag --list 'v[0-9]*.[0-9]*.[0-9]*' --sort=-v:refname); do
  if jq -e --arg tag "$tag" 'any(.[]; .title == ("Release " + $tag) or .branch == $tag)' <<<"$active_runs" >/dev/null; then
    base="$tag"
    break
  fi
  # Asked only after active runs are checked: a run publishes its release before it completes.
  if gh api "repos/$repo/releases/tags/$tag" --jq .tag_name >/dev/null 2>"${RUNNER_TEMP:-/tmp}/release-check.err"; then
    base="$tag"
    break
  fi
  err=$(cat "${RUNNER_TEMP:-/tmp}/release-check.err")
  if ! grep -q "HTTP 404" <<<"$err"; then
    echo "error: could not read the release for $tag ($err)" >&2
    exit 1
  fi
  echo "$tag was not released, comparing with an older tag."
done

if [ -n "$base" ]; then
  set +e
  git diff --quiet "$base^" "$sha" -- \
    'crates' ':(exclude)crates/fair-witness-scenarios' \
    'Cargo.toml' 'Cargo.lock' 'dist-workspace.toml' \
    '.github/workflows/release.yml' \
    'scripts/release-validate.sh' 'scripts/release-build.sh' 'scripts/release-publish.sh'
  diff_status=$?
  set -e
  if [ "$diff_status" -eq 0 ]; then
    echo "Nothing that goes into the release changed since $base, so there is no new release."
    exit 0
  elif [ "$diff_status" -ne 1 ]; then
    echo "error: git diff against $base^ failed with status $diff_status" >&2
    exit "$diff_status"
  fi
else
  echo "No published or building release found; releasing $sha."
fi

manifest=crates/fair-witness/Cargo.toml
current=$(sed -n 's/^version = "\(.*\)"$/\1/p' "$manifest" | head -1)
latest=$(git tag --list 'v[0-9]*.[0-9]*.[0-9]*' --sort=-v:refname | head -1)
latest=${latest#v}
if [ -z "$latest" ] || [ "$(printf '%s\n%s\n' "$latest" "$current" | sort -V | tail -1)" != "$latest" ]; then
  next=$current
else
  IFS=. read -r major minor patch <<<"${latest%%-*}"
  next="$major.$minor.$((patch + 1))"
fi
echo "Releasing $next (Cargo.toml: $current, latest tag: ${latest:-none})"

# The core puts its own version in the User-Agent of its requests.
for crate in fair-witness fair-witness-core; do
  sed -i "0,/^version = \".*\"$/s//version = \"$next\"/" "crates/$crate/Cargo.toml"
  sed -i "/^name = \"$crate\"$/{n;s/^version = \".*\"$/version = \"$next\"/;}" Cargo.lock
done

changed=$(git diff --name-only | sort)
expected=$(printf '%s\n' Cargo.lock crates/fair-witness-core/Cargo.toml crates/fair-witness/Cargo.toml)
if [ -n "$changed" ]; then
  while IFS= read -r f; do
    if ! grep -qxF "$f" <<<"$expected"; then
      echo "error: unexpected file modified by version bump: $f" >&2
      exit 1
    fi
  done <<<"$changed"
fi

git config user.name "github-actions[bot]"
git config user.email "41898282+github-actions[bot]@users.noreply.github.com"
git commit --allow-empty -am "Release v$next"
git tag "v$next"
git push origin "v$next"

gh workflow run release.yml --ref main -f "tag=v$next"
