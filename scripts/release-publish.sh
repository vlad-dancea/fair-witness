#!/usr/bin/env bash
# Assembles global installers and checksums from downloaded per-target artifacts, verifies the
# exact 15-file release asset set, confirms the tag still points to the validated commit, and
# publishes the GitHub release when PUBLISH=true.
set -euo pipefail
cd "$(git rev-parse --show-toplevel)"

tag="${DIST_TAG:?DIST_TAG is required}"
commit="${RELEASE_COMMIT:?RELEASE_COMMIT is required}"
publish="${PUBLISH:-true}"

scratch=$(mktemp -d)
cleanup() {
  for f in "$scratch"/plan-dist-manifest.json "$scratch"/global-dist-manifest.json "$scratch"/dist-manifest.json; do
    if [ -e "$f" ]; then rm "$f"; fi
  done
  if [ -d "$scratch" ]; then rmdir "$scratch" 2>/dev/null || true; fi
}
trap cleanup EXIT

mkdir -p target/distrib

# Write manifests outside target/distrib first: dist scans target/distrib/*-dist-manifest.json
# on startup and fails if a shell redirection already created an empty file there.
dist host --steps=create --tag="$tag" --output-format=json > "$scratch/plan-dist-manifest.json"
cp "$scratch/plan-dist-manifest.json" target/distrib/plan-dist-manifest.json

dist build --tag="$tag" --output-format=json --artifacts=global > "$scratch/global-dist-manifest.json"
cp "$scratch/global-dist-manifest.json" target/distrib/global-dist-manifest.json

dist host --tag="$tag" --steps=upload --steps=release --output-format=json > "$scratch/dist-manifest.json"

expected_files=(
  "fair-witness-aarch64-apple-darwin.tar.xz"
  "fair-witness-aarch64-apple-darwin.tar.xz.sha256"
  "fair-witness-aarch64-unknown-linux-gnu.tar.xz"
  "fair-witness-aarch64-unknown-linux-gnu.tar.xz.sha256"
  "fair-witness-x86_64-apple-darwin.tar.xz"
  "fair-witness-x86_64-apple-darwin.tar.xz.sha256"
  "fair-witness-x86_64-pc-windows-msvc.zip"
  "fair-witness-x86_64-pc-windows-msvc.zip.sha256"
  "fair-witness-x86_64-unknown-linux-gnu.tar.xz"
  "fair-witness-x86_64-unknown-linux-gnu.tar.xz.sha256"
  "fair-witness-installer.sh"
  "fair-witness-installer.ps1"
  "sha256.sum"
  "source.tar.gz"
  "source.tar.gz.sha256"
)

mkdir -p artifacts
for existing in artifacts/*; do
  if [ -e "$existing" ]; then rm "$existing"; fi
done

for name in "${expected_files[@]}"; do
  if [ ! -f "target/distrib/$name" ]; then
    echo "error: missing expected release asset: target/distrib/$name" >&2
    ls -la target/distrib/ >&2
    exit 1
  fi
  cp "target/distrib/$name" "artifacts/$name"
done
echo "Verified all ${#expected_files[@]} expected release assets."

if [ "$publish" != true ]; then
  echo "Dry run (PUBLISH=$publish): skipping GitHub release creation."
  ls -lh artifacts/
  exit 0
fi

# Re-verify the tag still resolves to the exact validated commit right before publishing.
git fetch --quiet origin "refs/tags/$tag:refs/tags/$tag"
live_commit=$(git rev-parse --verify "refs/tags/$tag^{commit}")
if [ "$live_commit" != "$commit" ]; then
  echo "error: tag $tag moved from $commit to $live_commit before publishing" >&2
  exit 1
fi

title=$(jq -r '.announcement_title' "$scratch/dist-manifest.json")
prerelease=$(jq -r 'if .announcement_is_prerelease then "--prerelease" else "" end' "$scratch/dist-manifest.json")
notes="${RUNNER_TEMP:-/tmp}/release-notes.txt"
jq -r '.announcement_github_body' "$scratch/dist-manifest.json" > "$notes"

# shellcheck disable=SC2086
gh release create "$tag" \
  --verify-tag \
  --target "$commit" \
  $prerelease \
  --title "$title" \
  --notes-file "$notes" \
  artifacts/*
