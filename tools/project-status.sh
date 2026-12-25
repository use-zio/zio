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
#
# The test count is a SOURCE count, not a "tests that happen to run on this
# machine" count. `cargo test -- --list` only reports what the current
# target's cfg gates let through, so it disagrees between macOS/arm64 and
# Linux/x86_64: the jit feature is gated on `target_arch = "x86_64"` and two
# contracts are `target_os = "linux"`-only. A committed status.md holding
# one platform's number can never satisfy `--check` on the other, so the
# count is taken from the sources instead and is therefore identical on
# every machine.
supply_facts() {
  # Use grep rather than ripgrep so the script runs cleanly on minimal
  # CI images (e.g. ubuntu-latest) where `rg` is not preinstalled.
  local tests natives
  tests="$(count_test_fns)"
  natives="$( (grep -rn 'NativeFn::new(' langs/core/src/builtins/ || true) | wc -l | tr -d ' ')"

  zio_bin="$(resolve_zio_bin)"
  printf '%s\n%s\n' "$tests" "$natives" | "$zio_bin" tools/zio/project-status.zio
}

# Locate the `zio` binary that renders the status table.
#
# The table is produced by the repo's own binary (tools/zio/project-status.zio),
# so something has to have built it. In order: an explicit ZIO_BIN override,
# the repo build (respecting CARGO_TARGET_DIR), an installed `zio` on PATH,
# and finally a build of the workspace binary itself.
#
# The last step matters: on a fresh clone — and in the fast CI gate, which
# only type-checks and runs --lib tests, neither of which links the binary —
# no `zio` exists yet, and the status check would fail with a bare
# "zio: command not found" instead of doing its job.
resolve_zio_bin() {
  local target_dir candidate
  target_dir="${CARGO_TARGET_DIR:-target}"

  if [ -n "${ZIO_BIN:-}" ]; then
    printf '%s\n' "$ZIO_BIN"
    return 0
  fi
  if [ -x "$target_dir/debug/zio" ]; then
    printf '%s\n' "$target_dir/debug/zio"
    return 0
  fi
  if [ -x "$target_dir/release/zio" ]; then
    printf '%s\n' "$target_dir/release/zio"
    return 0
  fi
  if command -v zio >/dev/null 2>&1; then
    command -v zio
    return 0
  fi

  printf 'project-status: no zio binary found; building the workspace binary...\n' >&2
  cargo build --locked -p zio-lang --bin zio >&2
  candidate="$target_dir/debug/zio"
  if [ ! -x "$candidate" ]; then
    printf 'project-status: cannot find a zio binary at %s\n' "$candidate" >&2
    return 1
  fi
  printf '%s\n' "$candidate"
}

# Count the test functions declared in the workspace's own sources.
#
# Every workspace member's Cargo.toml is read so the count covers exactly
# the crates `cargo test --workspace` would build — fixtures and examples
# outside the workspace (examples/interop/rust-toml) are not tests of this
# repository's workspace and are left out.
#
# `#[test]` is the only test attribute in the tree apart from one
# `#[tokio::test]` (contribs/native/host), so both are counted.
count_test_fns() {
  local member count total=0
  while IFS= read -r member; do
    [ -n "$member" ] || continue
    # `-path '*/target/*'` keeps a nested build directory (a crate that
    # vendors another workspace) from being counted twice.
    count="$(find "$member" -name '*.rs' -type f -not -path '*/target/*' \
      -exec grep -hoE '^[[:space:]]*#\[(test|tokio::test)' {} + 2>/dev/null | wc -l | tr -d ' ')"
    total=$((total + count))
  done < <(workspace_members)
  printf '%s\n' "$total"
}

# The workspace member directories, one per line, in Cargo.toml order.
workspace_members() {
  # The members array may wrap across lines, so collect everything from
  # `members = [` up to the closing bracket before splitting it.
  awk '
    /^[[:space:]]*members[[:space:]]*=/ {
      collecting = 1
      line = $0
      sub(/^[^=]*=/, "", line)
      gsub(/[",\[\]]/, " ", line)
      n = split(line, parts, /[[:space:]]+/)
      for (i = 1; i <= n; i++) if (parts[i] != "") print parts[i]
      if (index($0, "]") > 0) exit
      next
    }
    collecting {
      line = $0
      gsub(/[",\[\]]/, " ", line)
      n = split(line, parts, /[[:space:]]+/)
      for (i = 1; i <= n; i++) if (parts[i] != "") print parts[i]
      if (index($0, "]") > 0) exit
    }
  ' Cargo.toml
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
