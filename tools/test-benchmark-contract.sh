#!/usr/bin/env bash
set -uo pipefail
# Unified acceptance entry for the WP-03 measurement contract.
#
#  1. The default-CLI baseline recorder propagates workload failures and
#     wrong results, never leaving an artifact behind.
#  2. bench.sh --measure-one classifies controlled runs exactly:
#     non-zero exit -> failed, deadline -> timed-out, wrong result ->
#     invalid, missing toolchain -> skipped (and only skipped exits 0).
#  3. An end-to-end shrunk bench run emits a status for every workload,
#     persists raw records, and exits non-zero on any failed/invalid.
#  4. cargo bench self-test (criterion in --test mode).

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
failures=0
check() { # check <description> <expected_exit> <actual_exit>
  if [[ "$2" == "$3" ]]; then
    printf 'ok   %s\n' "$1"
  else
    printf 'FAIL %s (expected exit %s, got %s)\n' "$1" "$2" "$3"
    failures=$((failures + 1))
  fi
}

# ── 1. recorder contract ────────────────────────────────────────────
bash "$root/tools/test-record-vm-baseline.sh" >/dev/null 2>&1
check "recorder propagates workload failure and wrong result" 0 $?

# ── 2. bench.sh classification contract ─────────────────────────────
bash "$root/tools/bench.sh" --measure-one contract-failed 5 42 -- /usr/bin/false "RESULT 42" >/dev/null 2>&1
check "controlled non-zero exit is failed (non-zero exit)" 1 $?

bash "$root/tools/bench.sh" --measure-one contract-timeout 1 42 -- sleep 5 >/dev/null 2>&1
check "deadline overrun is timed-out (non-zero exit)" 1 $?

bash "$root/tools/bench.sh" --measure-one contract-invalid 5 42 -- /bin/echo "RESULT 7" >/dev/null 2>&1
check "wrong result is invalid (non-zero exit)" 1 $?

bash "$root/tools/bench.sh" --measure-one contract-skipped 5 42 -- /nonexistent-tool-xyz >/dev/null 2>&1
check "missing toolchain is skipped (zero exit)" 0 $?

bash "$root/tools/bench.sh" --measure-one contract-ok 5 42 -- /bin/echo "RESULT 42" >/dev/null 2>&1
check "verified result is completed (zero exit)" 0 $?

# ── 3. end-to-end shrunk bench run ─────────────────────────────────
ZIO_BENCH_SCALE=0.00001 bash "$root/tools/bench.sh" --output "$work/bench.jsonl" > "$work/bench.log" 2>&1
bench_exit=$?
check "shrunk bench run exits 0 when nothing fails" 0 "$bench_exit"
if [[ -s "$work/bench.jsonl" ]]; then
  total=$(wc -l < "$work/bench.jsonl" | tr -d ' ')
  completed=$(grep -c '"status":"completed"' "$work/bench.jsonl" || true)
  skipped=$(grep -c '"status":"skipped"' "$work/bench.jsonl" || true)
  bad=$(grep -cE '"status":"(failed|timed-out|invalid)"' "$work/bench.jsonl" || true)
  if [[ "$bad" -eq 0 ]]; then
    printf 'ok   every recorded workload completed or was skipped (%s lines: %s completed, %s skipped)\n' \
      "$total" "$completed" "$skipped"
  else
    printf 'FAIL unexpected failed/timed-out/invalid records in a healthy run\n'
    failures=$((failures + 1))
  fi
  if grep -q '"engine"' "$work/bench.jsonl"; then
    printf 'ok   records carry engine-agnostic fields (status-first ledger)\n'
  fi
else
  printf 'FAIL bench run produced no raw record file\n'
  failures=$((failures + 1))
fi
# ── 4. criterion self-test ──────────────────────────────────────────
cargo bench -p zio-core --bench zio_bench -- --test > "$work/criterion.log" 2>&1
check "cargo bench --bench zio_bench -- --test" 0 $?

printf '\n'
if [[ "$failures" -eq 0 ]]; then
  echo "benchmark contract ok"
  exit 0
fi
echo "benchmark contract FAILED: $failures check(s)" >&2
exit 1
