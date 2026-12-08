#!/usr/bin/env bash
# Validates a release tag before any build runner starts: checks SemVer tag format, confirms the
# tag exists on origin, checks that its parent commit is on origin/main, verifies the detached
# release commit only touched the version manifests/lockfile, and emits the verified commit SHA.
set -euo pipefail
cd "$(git rev-parse --show-toplevel)"

tag="${DIST_TAG:?DIST_TAG is required}"
if ! grep -Eq '^v[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$' <<<"$tag"; then
  echo "error: invalid release tag format: $tag" >&2
  exit 1
fi

git fetch --quiet origin "refs/tags/$tag:refs/tags/$tag" "refs/heads/main:refs/remotes/origin/main"
commit=$(git rev-parse --verify "refs/tags/$tag^{commit}")
parent=$(git rev-parse --verify "${commit}^")

if ! git merge-base --is-ancestor "$parent" origin/main; then
  echo "error: parent $parent of tag $tag ($commit) is not reachable from origin/main" >&2
  exit 1
fi

expected=$(printf '%s\n' Cargo.lock crates/fair-witness-core/Cargo.toml crates/fair-witness/Cargo.toml)
changed=$(git diff --name-only "$parent" "$commit" | sort)
if [ -n "$changed" ]; then
  while IFS= read -r f; do
    if ! grep -qxF "$f" <<<"$expected"; then
      echo "error: release commit $commit modified unexpected path: $f" >&2
      exit 1
    fi
  done <<<"$changed"
fi

version="${tag#v}"
for crate in fair-witness fair-witness-core; do
  found=$(git show "$commit:crates/$crate/Cargo.toml" | sed -n 's/^version = "\(.*\)"$/\1/p' | head -1)
  if [ "$found" != "$version" ]; then
    echo "error: crates/$crate/Cargo.toml at $tag has version '$found', expected '$version'" >&2
    exit 1
  fi
done

for script in scripts/release-build.sh scripts/release-publish.sh; do
  if ! git cat-file -e "$commit:$script" 2>/dev/null; then
    echo "error: tag $tag ($commit) predates $script and cannot run this release workflow" >&2
    exit 1
  fi
done

printf 'tag=%s\ncommit=%s\n' "$tag" "$commit" >> "${GITHUB_OUTPUT:-/dev/stdout}"
echo "Validated $tag at commit $commit (parent $parent on origin/main)."
