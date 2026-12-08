#!/usr/bin/env bash
# Classifies a CI run and writes strict boolean job flags (`lint`, `linux`, `record`, `docs_only`)
# plus provenance metadata (`tree`, `base`, `head`) to GITHUB_OUTPUT.
#
# Fails safe to the full suite whenever inputs are unfamiliar, API lookups fail, or exact-tree
# provenance cannot be confirmed.
set -euo pipefail
cd "$(git rev-parse --show-toplevel)"

emit() {
  printf '%s=%s\n' "$1" "$2" >> "${GITHUB_OUTPUT:-/dev/stdout}"
}

tree=$(git rev-parse 'HEAD^{tree}')
emit tree "$tree"

event="${GITHUB_EVENT_NAME:-}"

# Always run everything for manual dispatches or unknown events.
if [ "$event" != pull_request ] && [ "$event" != push ]; then
  emit lint true
  emit linux true
  emit record true
  emit docs_only false
  emit base ""
  emit head "${GITHUB_SHA:-$(git rev-parse HEAD)}"
  exit 0
fi

is_docs_only_path() {
  case "$1" in
    README.md|AGENTS.md|CLAUDE.md|LICENSE|scenarios/README.md|\
    .github/pull_request_template.md|.github/renovate.json5|.github/rulesets/*)
      return 0 ;;
    docs/recording.md)
      # check:autostart executes code blocks from docs/recording.md on all three OSes.
      return 1 ;;
    docs/*)
      return 0 ;;
    *)
      return 1 ;;
  esac
}

is_linux_only_path() {
  if is_docs_only_path "$1"; then
    return 0
  fi
  case "$1" in
    scenarios/*|dist-workspace.toml|.github/workflows/release.yml|\
    scripts/release-validate.sh|scripts/release-build.sh|scripts/release-publish.sh|\
    scripts/release-dispatch.sh|scripts/check-names.sh|scripts/check-commits.sh|\
    scripts/check-docs.sh|scripts/check-dist.sh|scripts/run-scenarios.sh)
      return 0 ;;
    *)
      return 1 ;;
  esac
}

is_cache_or_policy_path() {
  case "$1" in
    Cargo.toml|Cargo.lock|crates/*/Cargo.toml|mise.toml|.cargo/*|\
    .github/workflows/ci.yml|scripts/ci-scope.sh|scripts/ci-result.sh)
      return 0 ;;
    *)
      return 1 ;;
  esac
}

if [ "$event" = pull_request ]; then
  base_sha="${PR_BASE_SHA:-}"
  head_sha="${PR_HEAD_SHA:-}"
  base_ref="${GITHUB_BASE_REF:-}"
  emit base "$base_sha"
  emit head "$head_sha"

  # Only classify PRs targeting main whose merge checkout has PR_BASE_SHA as first parent.
  parent1=$(git rev-parse 'HEAD^1' 2>/dev/null || true)
  if [ "$base_ref" != main ] || [ -z "$base_sha" ] || [ "$parent1" != "$base_sha" ]; then
    emit lint true
    emit linux true
    emit record true
    emit docs_only false
    exit 0
  fi

  count=0
  all_docs=true
  all_linux_only=true
  while IFS= read -r -d '' path; do
    count=$((count + 1))
    if ! is_docs_only_path "$path"; then
      all_docs=false
    fi
    if ! is_linux_only_path "$path"; then
      all_linux_only=false
    fi
  done < <(git diff --name-only -z --no-renames "$base_sha" HEAD)

  if [ "$count" -eq 0 ]; then
    emit lint true
    emit linux true
    emit record true
    emit docs_only false
  elif [ "$all_docs" = true ]; then
    emit lint true
    emit linux false
    emit record false
    emit docs_only true
  elif [ "$all_linux_only" = true ]; then
    emit lint true
    emit linux true
    emit record false
    emit docs_only false
  else
    emit lint true
    emit linux true
    emit record true
    emit docs_only false
  fi
  exit 0
fi

# Push to main: skip heavy jobs only when caches need no refresh and GitHub confirms the pushed
# tree is identical to a PR commit whose `check` gate passed in this workflow on the same base.
parent1=$(git rev-parse 'HEAD^1' 2>/dev/null || true)
emit base "$parent1"
emit head "${GITHUB_SHA:-$(git rev-parse HEAD)}"

needs_cache_seed=false
before="${BEFORE:-}"
if [ -z "$before" ] || ! git cat-file -e "$before^{commit}" 2>/dev/null; then
  needs_cache_seed=true
else
  while IFS= read -r -d '' path; do
    if is_cache_or_policy_path "$path"; then
      needs_cache_seed=true
      break
    fi
  done < <(git diff --name-only -z --no-renames "$before" "${GITHUB_SHA:-HEAD}")
fi

if [ "$needs_cache_seed" = false ] && [ -n "${GH_TOKEN:-}" ] && [ -n "${GITHUB_REPOSITORY:-}" ]; then
  keys=$(gh api "repos/$GITHUB_REPOSITORY/actions/caches?ref=refs/heads/main&key=v0-rust-ci-&per_page=100" \
    --jq '.actions_caches[].key' 2>/dev/null || true)
  for prefix in v0-rust-ci-lint- v0-rust-ci-linux- v0-rust-ci-record-macos-26- v0-rust-ci-record-windows-2025-; do
    if ! grep -q "^$prefix" <<<"$keys"; then
      needs_cache_seed=true
      break
    fi
  done
fi

proven=false
if [ "$needs_cache_seed" = false ] && [ -n "${GH_TOKEN:-}" ] && [ -n "${GITHUB_REPOSITORY:-}" ] && [ -n "$parent1" ]; then
  repo="repos/$GITHUB_REPOSITORY"
  sha="${GITHUB_SHA:-$(git rev-parse HEAD)}"
  pr_json=$(gh api "$repo/commits/$sha/pulls" \
    --jq "[.[] | select(.merge_commit_sha == \"$sha\" and .base.ref == \"main\" and .head.repo.id == .base.repo.id)] | .[0] // empty" \
    2>/dev/null || true)
  if [ -n "$pr_json" ]; then
    pr_num=$(jq -r '.number // empty' <<<"$pr_json")
    pr_head=$(jq -r '.head.sha // empty' <<<"$pr_json")
    pr_head_tree=$(gh api "$repo/git/commits/$pr_head" --jq '.tree.sha // empty' 2>/dev/null || true)

    if [ -n "$pr_num" ] && [ -n "$pr_head" ] && [ "$pr_head_tree" = "$tree" ]; then
      run_id=$(gh api "$repo/actions/workflows/ci.yml/runs?event=pull_request&head_sha=$pr_head&status=completed&per_page=10" \
        --jq '[.workflow_runs[] | select(.conclusion == "success")] | .[0].id // empty' \
        2>/dev/null || true)

      if [ -n "$run_id" ]; then
        check_ok=$(gh api "$repo/actions/runs/$run_id/jobs?per_page=30" \
          --jq '[.jobs[] | select(.name == "check" and .conclusion == "success")] | length' \
          2>/dev/null || echo 0)

        if [ "$check_ok" -ge 1 ]; then
          artifact_id=$(gh api "$repo/actions/runs/$run_id/artifacts?per_page=20" \
            --jq "[.artifacts[] | select(.name == \"ci-receipt-$tree\" and .expired == false)] | .[0].id // empty" \
            2>/dev/null || true)

          if [ -n "$artifact_id" ]; then
            scratch=$(mktemp -d)
            if gh api "$repo/actions/artifacts/$artifact_id/zip" > "$scratch/receipt.zip" 2>/dev/null &&
               unzip -q -o "$scratch/receipt.zip" -d "$scratch" 2>/dev/null &&
               [ -f "$scratch/receipt.json" ]; then
              match=$(jq -r \
                --arg tree "$tree" \
                --arg base "$parent1" \
                --arg head "$pr_head" \
                --argjson pr "$pr_num" \
                '(.schema == 1 and .tree == $tree and .base == $base and .head == $head and .pr == $pr)' \
                "$scratch/receipt.json" 2>/dev/null || echo false)
              if [ "$match" = true ]; then
                proven=true
              fi
            fi
            if [ -f "$scratch/receipt.zip" ]; then rm "$scratch/receipt.zip"; fi
            if [ -f "$scratch/receipt.json" ]; then rm "$scratch/receipt.json"; fi
            if [ -d "$scratch" ]; then rmdir "$scratch" 2>/dev/null || true; fi
          fi
        fi
      fi
    fi
  fi
fi

if [ "$proven" = true ]; then
  echo "Exact tree $tree on base $parent1 already passed CI on PR #$pr_num; skipping duplicate checks."
  emit lint false
  emit linux false
  emit record false
  emit docs_only false
else
  emit lint true
  emit linux true
  emit record true
  emit docs_only false
fi
