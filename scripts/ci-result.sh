#!/usr/bin/env bash
# Enforces the required `check` gate by reconciling every downstream job's actual result against
# the strict boolean plan emitted by `scope`. On passing pull requests, writes the provenance
# receipt JSON for exact-tree reuse on `main`.
set -euo pipefail

require_bool() {
  case "$2" in
    true|false) ;;
    *)
      echo "error: $1 must be 'true' or 'false', got '$2'" >&2
      exit 1 ;;
  esac
}

verify_job() {
  local name="$1" want="$2" result="$3"
  require_bool "WANT_$name" "$want"
  if [ "$want" = true ]; then
    if [ "$result" != success ]; then
      echo "error: planned job $name did not succeed (result=$result)" >&2
      exit 1
    fi
  else
    if [ "$result" != skipped ]; then
      echo "error: unplanned job $name was not skipped (result=$result)" >&2
      exit 1
    fi
  fi
}

echo "scope=${SCOPE_RESULT:-} lint=${LINT_RESULT:-}(want=${WANT_LINT:-}) linux=${LINUX_RESULT:-}(want=${WANT_LINUX:-}) record=${RECORD_RESULT:-}(want=${WANT_RECORD:-})"

if [ "${SCOPE_RESULT:-}" != success ]; then
  echo "error: scope job did not succeed (result=${SCOPE_RESULT:-})" >&2
  exit 1
fi

verify_job lint "${WANT_LINT:-}" "${LINT_RESULT:-}"
verify_job linux "${WANT_LINUX:-}" "${LINUX_RESULT:-}"
verify_job record "${WANT_RECORD:-}" "${RECORD_RESULT:-}"

if [ -n "${RECEIPT_PATH:-}" ] && [ "${GITHUB_EVENT_NAME:-}" = pull_request ]; then
  require_bool WANT_DOCS_ONLY "${WANT_DOCS_ONLY:-false}"
  jq -n \
    --argjson schema 1 \
    --argjson pr "${PR_NUMBER:?PR_NUMBER is required for receipt}" \
    --arg base "${SCOPE_BASE:?SCOPE_BASE is required for receipt}" \
    --arg head "${SCOPE_HEAD:?SCOPE_HEAD is required for receipt}" \
    --arg tree "${SCOPE_TREE:?SCOPE_TREE is required for receipt}" \
    --argjson lint "${WANT_LINT}" \
    --argjson linux "${WANT_LINUX}" \
    --argjson record "${WANT_RECORD}" \
    --argjson docs_only "${WANT_DOCS_ONLY:-false}" \
    '{schema: $schema, pr: $pr, base: $base, head: $head, tree: $tree, lint: $lint, linux: $linux, record: $record, docs_only: $docs_only}' \
    > "$RECEIPT_PATH"
fi
