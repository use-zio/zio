#!/usr/bin/env bash
set -euo pipefail
# Record the default-CLI baseline: the production per-form compile→VM path
# (ADR-021). The historical AST evaluator snapshot stays in
# benchmarks/history/ast-baseline.json and is not comparable to this one —
# different execution surface, so the engine field says "vm".

if [[ "$#" -ne 2 || "$1" != "--output" || -z "$2" ]]; then
  printf 'usage: %s --output PATH\n' "$0" >&2
  exit 2
fi

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
output="$2"
work_dir="$(mktemp -d)"
trap 'rm -rf "$work_dir"' EXIT
cd "$root"

# Each workload prints its exact expected result; the recorder refuses to
# record any timing for a workload whose output does not verify.
printf '%s\n' \
  '(def total (loop [i 0 total 0]' \
  '  (if (= i 10000) total (recur (inc i) (+ total i)))))' \
  '(println (str "RESULT " total))' \
  > "$work_dir/sum-loop.zio"
printf '%s\n' \
  '(defn identity-loop [i]' \
  '  (if (= i 10000) i (identity-loop (inc i))))' \
  '(println (str "RESULT " (identity-loop 0)))' \
  > "$work_dir/function-call.zio"
# ADR-044 Lisp-2: a defun name in HOF argument position reads #'name —
# the bare spelling has been a typed rejection since the B5 flip.
printf '%s\n' \
  '(def xs (loop [i 0 xs (list 1 2 3 4 5 6 7 8 9 10)]' \
  '  (if (= i 1000) xs (recur (inc i) (map #'"'"'inc xs)))))' \
  '(println (str "RESULT " (count xs)))' \
  > "$work_dir/map-loop.zio"

# macOS ships bash 3.2: no associative arrays.
expected_for() {
  case "$1" in
    sum-loop)      echo "49995000" ;;
    function-call) echo "10000" ;;
    map-loop)      echo "10" ;;
    *) return 1 ;;
  esac
}

if [[ -n "${ZIO_VM_BASELINE_BINARY:-}" ]]; then
  binary="$ZIO_VM_BASELINE_BINARY"
else
  cargo build --locked --release --bin zio-cli
  binary="$root/target/release/zio-cli"
fi
samples=3

verify() {
  local name="$1" program="$2"
  local out
  if ! out="$("$binary" "$program")"; then
    printf 'verification run failed for %s\n' "$name" >&2
    return 1
  fi
  if [[ "$out" != "RESULT $(expected_for "$name")" ]]; then
    printf 'verification failed for %s: got %q, expected RESULT %s\n' \
      "$name" "$out" "$(expected_for "$name")" >&2
    return 1
  fi
}

measure_samples() {
  local name="$1" program="$2"
  local values=() TIMEFORMAT='%R' elapsed
  for _ in $(seq "$samples"); do
    if { time "$binary" "$program" > "$work_dir/$name.out"; } 2> "$work_dir/$name.time"; then
      :
    else
      local status=$?
      printf 'timed sample failed for %s with status %s\n' "$name" "$status" >&2
      return "$status"
    fi
    if [[ "$(cat "$work_dir/$name.out")" != "RESULT $(expected_for "$name")" ]]; then
      printf 'timed sample for %s produced a wrong result: %q\n' \
        "$name" "$(cat "$work_dir/$name.out")" >&2
      return 1
    fi
    elapsed="$(tr -d '\n' < "$work_dir/$name.time")"
    case "$elapsed" in
      *[!0-9.]*|'') printf 'invalid elapsed value for %s: %s\n' "$name" "$elapsed" >&2; exit 1 ;;
    esac
    values+=("$elapsed")
  done
  printf '%s\n' "${values[@]}"
}

for name in sum-loop function-call map-loop; do
  verify "$name" "$work_dir/$name.zio"
done
for name in sum-loop function-call map-loop; do
  measure_samples "$name" "$work_dir/$name.zio" > "$work_dir/$name.samples"
done

mkdir -p "$(dirname "$output")"
exec > "$output"
printf '{\n'
printf '  "engine": "vm",\n'
printf '  "command": "target/release/zio-cli PROGRAM (default entry: per-form compile, VM execution)",\n'
printf '  "revision": "%s",\n' "$(git rev-parse HEAD)"
printf '  "machine": "%s",\n' "$(uname -srm)"
printf '  "profile": "%s",\n' "${ZIO_PROFILE:-release}"
printf '  "units": "seconds",\n'
printf '  "window": "external wall-clock, fresh process per sample (cold: bootstrap+compile+execute)",\n'
printf '  "samples_per_workload": %s,\n' "$samples"
printf '  "verified_results": {"sum-loop": "%s", "function-call": "%s", "map-loop": "%s"},\n' \
  "$(expected_for sum-loop)" "$(expected_for function-call)" "$(expected_for map-loop)"
printf '  "benchmarks": {\n'
for name in sum-loop function-call map-loop; do
  local_samples="$(< "$work_dir/$name.samples")"
  median="$(printf '%s\n' "$local_samples" | sort -g | awk '{a[NR]=$1} END {print (NR%2) ? a[(NR+1)/2] : (a[NR/2]+a[NR/2+1])/2}')"
  printf '    "%s": {"samples": [%s], "median": %s}%s\n' \
    "$name" \
    "$(printf '%s\n' "$local_samples" | paste -sd ',' -)" \
    "$median" \
    "$([[ "$name" == map-loop ]] || printf ',')"
done
printf '  }\n'
printf '}\n'
