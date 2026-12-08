#!/usr/bin/env bash
# Builds local release artifacts for one target with `dist` and records the upload file list.
# Cross-compilation targets (such as x86_64-apple-darwin on Apple Silicon) add their rustup target
# automatically before building.
set -euo pipefail
cd "$(git rev-parse --show-toplevel)"

tag="${DIST_TAG:?DIST_TAG is required}"
target="${DIST_TARGET:?DIST_TARGET is required}"

if command -v rustup >/dev/null 2>&1; then
  rustup target add "$target"
fi

cargo metadata --locked --format-version 1 --no-deps >/dev/null

mkdir -p target/distrib
dist build --tag="$tag" --print=linkage --output-format=json --artifacts=local --target="$target" > dist-manifest.json
echo "dist built $target successfully."

if ! git diff --quiet Cargo.lock; then
  echo "error: Cargo.lock changed during release build for $target" >&2
  exit 1
fi

case "$target" in
  x86_64-apple-darwin) expected_arch=x86_64 ;;
  aarch64-apple-darwin) expected_arch=arm64 ;;
  *) expected_arch="" ;;
esac

if [ -n "$expected_arch" ]; then
  bin="target/$target/dist/fair-witness"
  if [ ! -f "$bin" ]; then
    echo "error: expected built macOS binary at $bin" >&2
    exit 1
  fi
  archs=$(lipo -archs "$bin")
  echo "Verified $bin archs: $archs"
  if ! grep -qw "$expected_arch" <<<"$archs"; then
    echo "error: expected $expected_arch in $bin, got: $archs" >&2
    exit 1
  fi
fi

manifest_name="target/distrib/${target}-dist-manifest.json"
cp dist-manifest.json "$manifest_name"

{
  echo "paths<<EOF"
  dist print-upload-files-from-manifest --manifest dist-manifest.json
  echo "$manifest_name"
  echo "EOF"
} >> "${GITHUB_OUTPUT:-/dev/null}"
