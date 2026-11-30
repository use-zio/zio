#!/usr/bin/env bash
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$root"

# Status table engine is self-hosted: tools/zio/project-status.zio derives
# every fact it can read from the files themselves (workspace members,
# special-form arms, runnable examples). This wrapper only supplies the
# two numbers cargo/rg own — the test list and native-binding count — as
# two stdin lines, and keeps the evidence-link check, which is shell-side
# CI glue (rg over the matrix).
supply_facts() {
  # Use grep rather than ripgrep so the script runs cleanly on minimal
  # CI images (e.g. ubuntu-latest) where `rg` is not preinstalled.
  local tests natives
  tests="$(cargo test --locked --workspace -- --list | awk '/: test$/ { count += 1 } END { print count + 0 }')"
  natives="$( (grep -rn 'NativeFn::new(' langs/core/src/builtins/ || true) | wc -l | tr -d ' ')"

  # Repo build first (respecting CARGO_TARGET_DIR), installed binary second, ZIO_BIN override last.
  local zio_bin target_dir
  target_dir="${CARGO_TARGET_DIR:-target}"
  if [ -x "$target_dir/debug/zio-cli" ]; then
    zio_bin="${ZIO_BIN:-$target_dir/debug/zio-cli}"
  elif [ -x "$target_dir/release/zio-cli" ]; then
    zio_bin="${ZIO_BIN:-$target_dir/release/zio-cli}"
  else
    zio_bin="${ZIO_BIN:-zio}"
  fi
  printf '%s\n%s\n' "$tests" "$natives" | "$zio_bin" tools/zio/project-status.zio
}

# Every markdown link target in the feature matrix must exist in the repo.
# This keeps the authoritative status table honest: an Evidence file that
# disappears breaks the check instead of leaving a dangling claim.
check_matrix_evidence() {
  local plan_dir status=0 target
  plan_dir="$root/docs/plan"
  while IFS= read -r target; do
    [ -z "$target" ] && continue
    case "$target" in
      http://*|https://*|\#*) continue ;;
    esac
    target="${target%%#*}"
    if [ ! -e "$plan_dir/$target" ]; then
      printf 'feature-matrix evidence missing: docs/plan/%s\n' "$target" >&2
      status=1
    fi
  done < <(perl -ne 'while (/\]\(([^)]+)\)/g) { print "$1\n" }' "$plan_dir/feature-matrix.md")
  return $status
}


case "${1:-}" in
  "")
    supply_facts
    ;;
  --check)
    temp_file="$(mktemp)"
    trap 'rm -f "$temp_file"' EXIT
    supply_facts > "$temp_file"
    if ! cmp -s "$temp_file" docs/plan/status.md; then
      printf 'docs/plan/status.md is stale; run tools/project-status.sh > docs/plan/status.md\n' >&2
      exit 1
    fi
    check_matrix_evidence || exit 1
    printf 'status check ok\n'
    ;;
  *)
    printf 'usage: %s [--check]\n' "$0" >&2
    exit 2
    ;;
esac
