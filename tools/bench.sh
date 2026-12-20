#!/usr/bin/env bash
set -uo pipefail
# ── Cross-Language Benchmark Runner (WP-03 measurement contract) ──
#
# Every workload runs in a fresh process and is timed through the same
# external wall-clock window, so the cold-process numbers of different
# languages share one time window. A run is only counted after its
# printed result has been verified; classification is explicit:
#
#   completed  result verified, time recorded
#   failed     process exited non-zero (no time reported)
#   timed-out  exceeded the per-workload ceiling (no time reported)
#   invalid    process succeeded but the result was wrong
#   skipped    the language's toolchain is not installed
#
# A missing toolchain is reported as skipped and the run continues; any
# failed/timed-out/invalid measurement makes the script exit non-zero.
# The trailing "Done" banner carries no success meaning.
#
# Workload scale can be shrunk for contract testing with ZIO_BENCH_SCALE
# (a positive float; 1 = full size). Raw structured lines can be saved
# with `--output PATH` (one JSON object per line, TSV on stdout).
#
# Contract hook for the classification contract (replayable via just bench / --measure-one):
#   bench.sh --measure-one LABEL TIMEOUT_SECONDS EXPECTED_RESULT -- CMD...
# classifies one controlled run with the same code path.

RED='\033[0;31m'; GREEN='\033[0;32m'; YELLOW='\033[0;33m'; CYAN='\033[0;36m'; NC='\033[0m'
BENCH_DIR="/tmp/zio-bench-$$"
mkdir -p "$BENCH_DIR"; trap "rm -rf '$BENCH_DIR'" EXIT

MODE="run"
OUTPUT=""
LABEL=""; TIMEOUT_S=5; EXPECTED=""; MEASURE_CMD=()
if [[ "${1:-}" == "--measure-one" ]]; then
  MODE="measure-one"
  shift
  LABEL="$1"; TIMEOUT_S="$2"; EXPECTED="$3"; shift 3
  [[ "${1:-}" == "--" ]] || { echo "measure-one requires -- before the command" >&2; exit 2; }
  shift
  MEASURE_CMD=("$@")
fi
# Domain mode: the Zio-only seven-domain release baseline defined in
# docs/plan/benchmarks.md. It runs before --output so `--domains
# --output PATH` works; the cross-language control group still runs in
# the default (no-flag) mode.
if [[ "${1:-}" == "--domains" ]]; then
  MODE="domains"; shift
fi
if [[ "${1:-}" == "--output" ]]; then
  OUTPUT="${2:-}"; shift 2
  [[ -n "$OUTPUT" ]] || { echo "--output requires a path" >&2; exit 2; }
fi
# One run per file: truncate at start so a repeated --output path cannot
# mix this run's samples with an earlier run's (the .tsv is overwritten
# at the end, the .jsonl would otherwise be appended to).
if [[ -n "$OUTPUT" ]]; then
  : > "$OUTPUT"
fi

SCALE="${ZIO_BENCH_SCALE:-1}"
case "$SCALE" in ''|*[!0-9.]*) SCALE=1 ;; esac
scale() { python3 -c "print(int($1*$SCALE))" 2>/dev/null || echo "$1"; }

N=$(scale 10000000); MN=$(scale 1000); MI=$(scale 1000); FN=$(scale 30)
if (( N < 1 )); then N=1; fi
if (( MN < 1 )); then MN=1; fi
if (( MI < 1 )); then MI=1; fi
if (( FN < 2 )); then FN=2; fi
# Exact results each language's program must print; derived from the same
# scaled parameters so a shrunk contract run validates honestly. Checked
# before any timing is believed.
SUM_EXPECTED=$(( N * (N - 1) / 2 ))
FNCALL_EXPECTED="$N"
MAP_EXPECTED=$(( 2 * (MN - 1) ))
FIB_EXPECTED=0; FIB_PREV=1
for (( _i=0; _i<FN; _i++ )); do _t=$((FIB_EXPECTED+FIB_PREV)); FIB_EXPECTED=$FIB_PREV; FIB_PREV=$_t; done

header() { echo -e "\n${CYAN}━━━ $1 ━━━${NC}"; }
ok_line()   { echo -e "  ${GREEN}$1${NC}: $2"; }
bad_line()  { echo -e "  ${RED}$1${NC}: $2"; }
warn_line() { echo -e "  ${YELLOW}$1${NC}: $2"; }
have() {
  # `command -v` does not resolve absolute paths on every shell.
  if [[ "$1" == */* ]]; then [[ -x "$1" ]]; else command -v "$1" >/dev/null 2>&1; fi
}

# Portable timed execution; normalizes expiry to exit code 124 (the GNU
# `timeout` convention) so classification does not depend on the host's
# coreutils. macOS ships neither `timeout` nor `gtimeout`, so a perl
# alarm watchdog is the fallback.
run_with_timeout() {
  local secs="$1"; shift
  if command -v timeout >/dev/null 2>&1; then
    timeout "$secs" "$@"
    return
  fi
  if command -v perl >/dev/null 2>&1; then
    perl -e 'alarm shift; exec @ARGV or exit 127' "$secs" "$@"
    local status=$?
    (( status == 142 || status == 14 )) && return 124
    return "$status"
  fi
  "$@"
}

STATUS_TSV="$BENCH_DIR/status.tsv"
: > "$STATUS_TSV"

ENGINE="unknown"
emit() { # emit <lang> <workload> <status> <external_ms|-> <self_ms|-> <result|-> <note>
  printf '%s\t%s\t%s\t%s\t%s\t%s\t%s\n' "$1" "$2" "$3" "$4" "$5" "$6" "$7" >> "$STATUS_TSV"
  if [[ -n "$OUTPUT" ]]; then
    local jext="$4" jself="$5"
    [[ "$jext" == "-" ]] && jext="null"
    [[ "$jself" == "-" ]] && jself="null"
    printf '{"language":"%s","engine":"%s","workload":"%s","status":"%s","external_ms":%s,"self_ms":%s,"result":"%s","note":"%s"}\n' \
      "$1" "$ENGINE" "$2" "$3" "$jext" "$jself" "$6" "$7" >> "$OUTPUT"
  fi
}

# ── Core classification ──────────────────────────────────────────────
# classify <lang> <workload> <timeout_s> <expected> -- cmd...
# The measured program must print `RESULT <expected>` on stdout; optional
# `SELF_MS <number>` lines are recorded as the in-process window.
classify() {
  local lang="$1" workload="$2" timeout_s="$3" expected="$4"
  shift 4
  [[ "${1:-}" == "--" ]] && shift
  local out status ms
  out="$(mktemp "$BENCH_DIR/out.XXXXXX")"
  local t1=$(date +%s%N)
  run_with_timeout "$timeout_s" "$@" >"$out" 2>/dev/null
  status=$?
  local t2=$(date +%s%N)
  ms=$(( (t2 - t1) / 1000000 ))
  if [[ $status -eq 124 ]]; then
    bad_line  "$lang" "$workload: timed-out after ${timeout_s}s"
    emit "$lang" "$workload" "timed-out" "-" "-" "-" "exceeded ${timeout_s}s"
    return 1
  elif [[ $status -ne 0 ]]; then
    bad_line  "$lang" "$workload: failed (exit $status)"
    emit "$lang" "$workload" "failed" "-" "-" "-" "exit $status"
    return 1
  fi
  local result self_ms="-"
  # Lines are `RESULT <workload> <value>` / `SELF_MS <workload> <value>`;
  # one process prints every workload, so match by name. The
  # --measure-one contract hook accepts a bare `RESULT <value>` line.
  local name_pat="${workload}"
  [[ "$MODE" == "measure-one" ]] && name_pat=""
  result="$(grep -E "^RESULT ${name_pat}" "$out" | tail -1 | awk '{print $NF}')"
  self_ms="$(grep -E "^SELF_MS ${name_pat}" "$out" | tail -1 | awk '{print $NF}')"
  if [[ -z "$result" ]]; then
    bad_line  "$lang" "$workload: invalid (no RESULT line)"
    emit "$lang" "$workload" "invalid" "-" "-" "-" "no RESULT line"
    return 1
  fi
  if [[ "$result" != "$expected" ]]; then
    bad_line  "$lang" "$workload: invalid (result $result, expected $expected)"
    emit "$lang" "$workload" "invalid" "-" "-" "$result" "expected $expected"
    return 1
  fi
  # Domain-specific extra verification on the SAME captured stdout ($out),
  # BEFORE the run may be called completed: no second process, no second
  # temporary file, no extra timing. A failing check takes the ordinary
  # `invalid` path and returns non-zero, exactly like a wrong RESULT.
  if declare -F classify_extra_check >/dev/null; then
    local extra_note
    if ! extra_note="$(classify_extra_check "$out" "$workload")"; then
      bad_line  "$lang" "$workload: invalid (${extra_note:-captured output mismatch})"
      emit "$lang" "$workload" "invalid" "-" "-" "$result" "${extra_note:-captured output mismatch}"
      return 1
    fi
  fi
  # Non-time domain metrics: `METRIC <workload> <key> <value>` lines are
  # recorded as `key=value` pairs in the note. They never replace the
  # verified RESULT and are never reported as a time window.
  local metrics
  metrics="$(awk -v lbl="$workload" '$1=="METRIC" && $2==lbl {printf "%s%s=%s", (n++?" ":""), $3, $4}' "$out")"
  local self_disp="n/a"
  [[ -n "$self_ms" && "$self_ms" != "-" ]] && self_disp="${self_ms}ms"
  ok_line "$lang" "$workload: ${ms}ms (self ${self_disp}, result $result${metrics:+, $metrics})"
  emit "$lang" "$workload" "completed" "$ms" "${self_ms:--}" "$result" "$metrics"
  return 0
}

if [[ "$MODE" == "measure-one" ]]; then
  if ! have "${MEASURE_CMD[0]}"; then
    warn_line "$LABEL" "skipped (${MEASURE_CMD[0]} not installed)"
    emit "$LABEL" "measure-one" "skipped" "-" "-" "-" "tool missing"
    exit 0
  fi
  classify "$LABEL" "measure-one" "$TIMEOUT_S" "$EXPECTED" -- "${MEASURE_CMD[@]}"
  exit $?
fi

declare -a OVERALL_STATUS
# The cross-language control group runs in `run` mode only; --domains
# runs the Zio seven-domain suite and no other language.
if [[ "$MODE" == "run" ]]; then

# ── 1. Rust ──────────────────────────────────────────────────────────
if have rustc; then
  ENGINE="native-rustc-O2"
  header "Rust (native, fresh process)"
cat > "$BENCH_DIR/bench.rs" << RUSTEOF
use std::time::Instant;
use std::hint::black_box;
fn report(name: &str, start: Instant, result: i64) {
    println!("SELF_MS {} {:.3}", name, start.elapsed().as_secs_f64()*1000.0);
    println!("RESULT {} {}", name, result);
}
fn main() {
    let target = std::env::args().nth(1).unwrap_or_else(|| "all".to_string());
    if target == "all" || target == "sum_10M" {
        let start = Instant::now();
        let mut s: i64 = 0;
        for i in 0..$N { s = s.wrapping_add(black_box(i)); }
        report("sum_10M", start, s);
    }
    if target == "all" || target == "fn_call_10M" {
        fn a1(x: i64) -> i64 { x.wrapping_add(1) }
        let start = Instant::now();
        let mut v: i64 = 0;
        for _ in 0..$N { v = a1(black_box(v)); }
        report("fn_call_10M", start, v);
    }
    if target == "all" || target == "map_${MN}x${MI}" {
        let seq: Vec<i64> = (0..$MN).collect();
        let start = Instant::now();
        let mut last: i64 = 0;
        for _ in 0..$MI { last = seq.iter().map(|x| black_box(x)*2).last().unwrap_or(0); }
        report("map_${MN}x${MI}", start, last);
    }
    if target == "all" || target == "fib_$FN" {
        fn fib(x: u32) -> u64 { match black_box(x) { 0=>0,1=>1,_=>fib(x-1)+fib(x-2) } }
        let start = Instant::now();
        let r = fib($FN) as i64;
        report("fib_$FN", start, r);
    }
}
RUSTEOF
  if rustc -O "$BENCH_DIR/bench.rs" -o "$BENCH_DIR/bench_rust" 2>/dev/null; then
    for spec in "sum_10M:$SUM_EXPECTED" "fn_call_10M:$FNCALL_EXPECTED" "map_${MN}x${MI}:$MAP_EXPECTED" "fib_$FN:$FIB_EXPECTED"; do
      classify "Rust" "${spec%%:*}" 120 "${spec##*:}" -- "$BENCH_DIR/bench_rust" "${spec%%:*}"
      OVERALL_STATUS+=($?)
    done
  else
    bad_line "Rust" "failed (compile error)"
    emit "Rust" "all" "failed" "-" "-" "-" "compile error"
    OVERALL_STATUS+=(1)
  fi
else
  header "Rust (native, fresh process)"; warn_line "Rust" "skipped (rustc not installed)"
  emit "Rust" "all" "skipped" "-" "-" "-" "rustc missing"
fi

# ── 2. Python ────────────────────────────────────────────────────────
if have python3; then
  ENGINE="cpython3"
  header "Python/CPython (fresh process)"
  cat > "$BENCH_DIR/py.py" << PYEOF
import sys, time
target = sys.argv[1] if len(sys.argv) > 1 else "all"
def report(name, t1, result):
    print("SELF_MS %s %.3f" % (name, (time.perf_counter()-t1)*1000))
    print("RESULT %s %d" % (name, result))
if target in ("all", "sum_10M"):
    s=0; t1=time.perf_counter()
    for i in range($N): s+=i
    report("sum_10M", t1, s)
if target in ("all", "fn_call_10M"):
    def a1(x): return x+1
    v=0; t1=time.perf_counter()
    for _ in range($N): v=a1(v)
    report("fn_call_10M", t1, v)
if target in ("all", "map_${MN}x${MI}"):
    seq=list(range($MN))
    t1=time.perf_counter(); last=0
    for _ in range($MI): last=[x*2 for x in seq][-1]
    report("map_${MN}x${MI}", t1, last)
if target in ("all", "fib_$FN"):
    def fib(x): return x if x<2 else fib(x-1)+fib(x-2)
    t1=time.perf_counter()
    report("fib_$FN", t1, fib($FN))
PYEOF
  for spec in "sum_10M:$SUM_EXPECTED" "fn_call_10M:$FNCALL_EXPECTED" "map_${MN}x${MI}:$MAP_EXPECTED" "fib_$FN:$FIB_EXPECTED"; do
    classify "Python" "${spec%%:*}" 120 "${spec##*:}" -- python3 "$BENCH_DIR/py.py" "${spec%%:*}"
    OVERALL_STATUS+=($?)
  done
else
  header "Python/CPython"; warn_line "Python" "skipped (python3 not installed)"
  emit "Python" "all" "skipped" "-" "-" "-" "python3 missing"
fi

# ── 3. Node.js ───────────────────────────────────────────────────────
if have node; then
  ENGINE="node-v8"
  header "Node/V8 (fresh process)"
  cat > "$BENCH_DIR/bench.js" << JSEOF
const target = process.argv[2] || 'all';
function report(name, t1, result) {
  console.log('SELF_MS ' + name + ' ' + (performance.now()-t1).toFixed(3));
  console.log('RESULT ' + name + ' ' + result);
}
if (target === 'all' || target === 'sum_10M') {
  let s=0; let t1=performance.now();
  for(let i=0;i<$N;i++) s+=i;
  report('sum_10M', t1, s);
}
if (target === 'all' || target === 'fn_call_10M') {
  function a1(x){return x+1}
  let v=0; let t1=performance.now();
  for(let i=0;i<$N;i++) v=a1(v);
  report('fn_call_10M', t1, v);
}
if (target === 'all' || target === 'map_${MN}x${MI}') {
  const seq=Array.from({length:$MN},(_,i)=>i);
  let t1=performance.now(); let last=0;
  for(let it=0;it<$MI;it++) last=seq.map(x=>x*2)[$MN-1];
  report('map_${MN}x${MI}', t1, last);
}
if (target === 'all' || target === 'fib_$FN') {
  function fib(x){return x<2?x:fib(x-1)+fib(x-2)}
  let t1=performance.now();
  report('fib_$FN', t1, fib($FN));
}
JSEOF
  for spec in "sum_10M:$SUM_EXPECTED" "fn_call_10M:$FNCALL_EXPECTED" "map_${MN}x${MI}:$MAP_EXPECTED" "fib_$FN:$FIB_EXPECTED"; do
    classify "Node" "${spec%%:*}" 120 "${spec##*:}" -- node "$BENCH_DIR/bench.js" "${spec%%:*}"
    OVERALL_STATUS+=($?)
  done
else
  header "Node/V8"; warn_line "Node" "skipped (node not installed)"
  emit "Node" "all" "skipped" "-" "-" "-" "node missing"
fi

# ── 4. SBCL Common Lisp ─────────────────────────────────────────────
if have sbcl; then
  ENGINE="sbcl-speed3-safety0"
  header "SBCL (fresh process, speed 3 safety 0)"
cat > "$BENCH_DIR/bench.lisp" << CLEOF
(declaim (optimize (speed 3) (safety 0)))
(defun bench-report (name t1 result)
  (format t "SELF_MS ~A ~,3F~%" name (* (/ (- (get-internal-real-time) t1) internal-time-units-per-second 1.0) 1000))
  (format t "RESULT ~A ~A~%" name result))
(defun run ()
  (let ((s 0)) (declare (fixnum s))
    (let ((t1 (get-internal-real-time)))
      (dotimes (i $N) (incf s i))
      (bench-report "sum_10M" t1 s)))
  (flet ((a1 (x) (declare (fixnum x)) (1+ x)))
    (let ((v 0)) (declare (fixnum v))
      (let ((t1 (get-internal-real-time)))
        (dotimes (i $N) (setf v (a1 v)))
        (bench-report "fn_call_10M" t1 v))))
  (let ((seq (loop for i below $MN collect i)))
    (let ((t1 (get-internal-real-time)) (last-val 0))
      (dotimes (j $MI)
        (let ((xs (loop for x in seq collect (* (the fixnum x) 2))))
          (setf last-val (car (last xs)))))
      (bench-report "map_${MN}x${MI}" t1 last-val)))
  (let ((t1 (get-internal-real-time)))
    (labels ((fib (x)
               (declare (fixnum x))
               (if (< x 2) x (the fixnum (+ (fib (the fixnum (- x 1))) (fib (the fixnum (- x 2))))))))
      (bench-report "fib_$FN" t1 (fib $FN)))))
(run) (sb-ext:quit)
CLEOF
  for spec in "sum_10M:$SUM_EXPECTED" "fn_call_10M:$FNCALL_EXPECTED" "map_${MN}x${MI}:$MAP_EXPECTED" "fib_$FN:$FIB_EXPECTED"; do
    classify "SBCL" "${spec%%:*}" 120 "${spec##*:}" -- sbcl --script "$BENCH_DIR/bench.lisp"
    OVERALL_STATUS+=($?)
  done
else
  ENGINE="sbcl"
  header "SBCL"; warn_line "SBCL" "skipped (sbcl not installed)"
  emit "SBCL" "all" "skipped" "-" "-" "-" "sbcl missing"
fi

# ── 5. Zio (production default: per-form compile→VM) ────────────────
ENGINE="zio-vm-perform"
header "Zio (production compile→VM, fresh process: bootstrap+compile+execute)"
ZIO_DIR="$(cd "$(dirname "$0")/.." && pwd)"
RUN_TARGET="${CARGO_TARGET_DIR:-target}"
case "$RUN_TARGET" in
  /*) ;;
  *) RUN_TARGET="$ZIO_DIR/$RUN_TARGET" ;;
esac
ZIO_BIN="$RUN_TARGET/release/zio"
if [[ ! -x "$ZIO_BIN" ]]; then
  (cd "$ZIO_DIR" && cargo build --release -p zio-lang >/dev/null 2>&1)
fi
run_zio() {
    local name="$1" code="$2" expected="$3"
    printf '%s\n' "$code" > "$BENCH_DIR/bench_$name.zio"
    classify "Zio" "$name" 120 "$expected" -- "$ZIO_BIN" "$BENCH_DIR/bench_$name.zio"
}
if [[ -x "$ZIO_BIN" ]]; then
  run_zio sum_10M    "(def t0 (monotonic-ms)) (def total (loop ((i 0) (s 0)) (if (< i $N) (recur (+ i 1) (+ s i)) s))) (def dt (- (monotonic-ms) t0)) (println (str \"SELF_MS sum_10M \" dt)) (println (str \"RESULT sum_10M \" total))" "$SUM_EXPECTED"
  OVERALL_STATUS+=($?)
  run_zio fn_call_10M "(defun a1 (x) (+ x 1)) (def t0 (monotonic-ms)) (def v (loop ((i 0) (v 0)) (if (< i $N) (recur (+ i 1) (a1 v)) v))) (def dt (- (monotonic-ms) t0)) (println (str \"SELF_MS fn_call_10M \" dt)) (println (str \"RESULT fn_call_10M \" v))" "$FNCALL_EXPECTED"
  OVERALL_STATUS+=($?)
  run_zio "map_${MN}x${MI}" "(def seq (range $MN)) (defun dbl (x) (* x 2)) (def t0 (monotonic-ms)) (def final (loop ((i 0) (acc 0)) (if (< i $MI) (recur (+ i 1) (nth (map #'dbl seq) $(($MN - 1)))) acc))) (def dt (- (monotonic-ms) t0)) (println (str \"SELF_MS map_${MN}x${MI} \" dt)) (println (str \"RESULT map_${MN}x${MI} \" final))" "$MAP_EXPECTED"
  OVERALL_STATUS+=($?)
  run_zio fib_$FN    "(defun fib (n) (if (< n 2) n (+ (fib (- n 1)) (fib (- n 2))))) (def t0 (monotonic-ms)) (def r (fib $FN)) (def dt (- (monotonic-ms) t0)) (println (str \"SELF_MS fib_$FN \" dt)) (println (str \"RESULT fib_$FN \" r))" "$FIB_EXPECTED"
  OVERALL_STATUS+=($?)
else
  bad_line "Zio" "failed (release zio not built and cargo build failed)"
  emit "Zio" "all" "failed" "-" "-" "-" "binary missing"
  OVERALL_STATUS+=(1)
fi

fi # MODE == run

# ── 6. Zio seven-domain release baseline (--domains) ────────────────
# One verified workload per domain of docs/plan/benchmarks.md, fresh
# process each: startup, compile, function call, dispatch, allocation,
# GC, file and stdout I/O. `RESULT` is checked before any number is
# believed; `METRIC` lines carry the domain's own unit (cells,
# collections, bytes) and never stand in for a time window.
if [[ "$MODE" == "domains" ]]; then
  ZIO_DIR="$(cd "$(dirname "$0")/.." && pwd)"
  # Honor CARGO_TARGET_DIR: the built binary must come from the same target
  # directory the build used. A relative value resolves against the build's
  # cwd (the repo root, as the subshell below cd's there), so an artifact
  # from another target directory can never stand in.
  DOMAIN_TARGET="${CARGO_TARGET_DIR:-target}"
  case "$DOMAIN_TARGET" in
    /*) ;;
    *) DOMAIN_TARGET="$ZIO_DIR/$DOMAIN_TARGET" ;;
  esac
  ZIO_BIN="$DOMAIN_TARGET/release/zio"
  # Always confirm the binary is the current tree's build: a stale release
  # binary must never stand in for the tree under test, and a failed build
  # is a failed run, not a reason to reuse the old artifact.
  if ! (cd "$ZIO_DIR" && (cargo build --locked --release -p zio-lang >/dev/null 2>&1 || cargo build --locked --release -p zio-lang --no-default-features --features host-platform,py-bridge >/dev/null 2>&1)) \
     || [[ ! -x "$ZIO_BIN" ]]; then
    bad_line "Zio/domains" "failed (cargo build --locked --release -p zio-lang)"
    emit "Zio/domains" "all" "failed" "-" "-" "-" "release build failed"
    OVERALL_STATUS+=(1)
  else
  D_CALL=$(scale 300000); D_DISP=$(scale 200000); D_ALLOC=$(scale 5000)
  D_IO_KIB=$(scale 64); D_COMPILE=$(scale 200)
  (( D_CALL < 1 )) && D_CALL=1
  (( D_DISP < 1 )) && D_DISP=1
  (( D_ALLOC < 1 )) && D_ALLOC=1
  (( D_IO_KIB < 1 )) && D_IO_KIB=1
  (( D_COMPILE < 1 )) && D_COMPILE=1
  D_IO_BYTES=$((D_IO_KIB * 1024)); D_IO_CHUNKS=$((D_IO_KIB * 64))
  # io_stdout: the payload is stdout line 2 of the same captured run; the
  # bytes actually written must match length AND pattern, not the length
  # the program merely reports. Any other workload has no extra check.
  classify_extra_check() { # <captured-stdout> <workload>
    [[ "$2" == "io_stdout" ]] || return 0
    local line
    line="$(sed -n '2p' "$1")"
    if [[ ${#line} -ne $D_IO_BYTES || ! "$line" =~ ^(0123456789abcdef)+$ ]]; then
      printf 'io_stdout wrote %s bytes, expected %s' "${#line}" "$D_IO_BYTES"
      return 1
    fi
    return 0
  }
  dwork() { # dwork <domain> <name> <expected> <source>
    printf '%s\n' "$4" > "$BENCH_DIR/$2.zio"
    classify "Zio/$1" "$2" 120 "$3" -- "$ZIO_BIN" "$BENCH_DIR/$2.zio"
    local rc=$?
    OVERALL_STATUS+=($rc)
    return $rc
  }
  ENGINE="zio-vm-perform"
  header "Zio domains (release zio, fresh process each)"
  # 启动: bootstrap+compile+execute of the smallest programs.
  dwork startup startup_minimal 0 "(def x 0) (println (str \"RESULT startup_minimal \" x))"
  dwork startup startup_scalar 3 "(println (str \"RESULT startup_scalar \" (+ 1 2)))"
  printf '(module dep (export [m-f]))\n(defun m-f (x) (+ x 1))\n' > "$BENCH_DIR/dep.zio"
  dwork startup startup_module 42 "(require [dep :refer [m-f]]) (println (str \"RESULT startup_module \" (m-f 41)))"
  # 编译: cold `zio compile` of a fixed source. The pre-check (two
  # byte-identical compiles, each under a timeout, OUTSIDE the timed
  # window) is the reference; the timed wrapper compares its own artifact
  # to that reference with cmp and prints RESULT only when they match.
  { i=0; while (( i < D_COMPILE )); do printf '(defun g%s (x) (+ x %s))\n' "$i" "$i"; i=$((i+1)); done
    printf '(println (g0 1))\n'; } > "$BENCH_DIR/compile_src.zio"
  if run_with_timeout 120 "$ZIO_BIN" compile "$BENCH_DIR/compile_src.zio" -o "$BENCH_DIR/compile_a.out" >/dev/null 2>&1 \
     && run_with_timeout 120 "$ZIO_BIN" compile "$BENCH_DIR/compile_src.zio" -o "$BENCH_DIR/compile_b.out" >/dev/null 2>&1 \
     && cmp -s "$BENCH_DIR/compile_a.out" "$BENCH_DIR/compile_b.out" \
     && [[ -s "$BENCH_DIR/compile_a.out" ]]; then
    ENGINE="zio-compile"
    classify "Zio/compile" "compile_n${D_COMPILE}" 120 1 -- \
      bash -c '"$1" compile "$2" -o "$3" >/dev/null 2>&1 && cmp -s "$3" "$4" && echo "RESULT $5 1"' \
      _ "$ZIO_BIN" "$BENCH_DIR/compile_src.zio" "$BENCH_DIR/compile_t.out" \
      "$BENCH_DIR/compile_a.out" "compile_n${D_COMPILE}"
    OVERALL_STATUS+=($?)
  else
    bad_line "Zio/compile" "pre-check failed (compile or determinism)"
    emit "Zio/compile" "compile" "invalid" "-" "-" "-" "pre-check failed"
    OVERALL_STATUS+=(1)
  fi
  # 函数调用: direct 1-arg call, N calls. The in-process window covers the
  # measured top-level form's OWN compile plus its loop; it is not a pure
  # per-call cost and is reported only as that window.
  ENGINE="zio-vm-perform"
  dwork call call_direct "$D_CALL" \
    "(defun f (x) (+ x 1)) (def t0 (monotonic-ms)) (def v (loop ((i 0) (v 0)) (if (< i $D_CALL) (recur (+ i 1) (f v)) v))) (def dt (- (monotonic-ms) t0)) (println (str \"SELF_MS call_direct \" dt)) (println (str \"RESULT call_direct \" v))"
  # 分派: single- and multi-argument generic dispatch. Classes follow
  # ADR-089 (PascalCase class names, kebab-case slots/generics).
  dwork dispatch dispatch_single $((D_DISP * 2)) \
    "(defclass Shape nil ()) (defclass Circle (Shape) ()) (defgeneric draw (x)) (defmethod draw ((x Shape)) 1) (defmethod draw ((x Circle)) 2) (def ci (make-instance Circle)) (def t0 (monotonic-ms)) (def v (loop ((i 0) (acc 0)) (if (< i $D_DISP) (recur (+ i 1) (+ acc (draw ci))) acc))) (def dt (- (monotonic-ms) t0)) (println (str \"SELF_MS dispatch_single \" dt)) (println (str \"RESULT dispatch_single \" v))"
  dwork dispatch dispatch_multi $((D_DISP * 2)) \
    "(defclass Vehicle nil ()) (defclass Car (Vehicle) ()) (defclass Truck (Vehicle) ()) (defgeneric collide (a b)) (defmethod collide ((a Vehicle) (b Vehicle)) 1) (defmethod collide ((a Car) (b Truck)) 2) (def ca (make-instance Car)) (def tr (make-instance Truck)) (def t0 (monotonic-ms)) (def v (loop ((i 0) (acc 0)) (if (< i $D_DISP) (recur (+ i 1) (+ acc (collide ca tr))) acc))) (def dt (- (monotonic-ms) t0)) (println (str \"SELF_MS dispatch_multi \" dt)) (println (str \"RESULT dispatch_multi \" v))"
  # 分配: heap cells allocated for N instances (cells, not bytes/ms).
  dwork alloc alloc_instances "$D_ALLOC" \
    "(defclass Box nil ((value))) (defun make-box (i) (make-instance Box :value i)) (def a0 (get (gc-collect) :total-allocated)) (def keeps (loop ((i 0) (acc nil)) (if (< i $D_ALLOC) (recur (+ i 1) (cons (make-box i) acc)) acc))) (def a1 (get (gc-collect) :total-allocated)) (println (str \"METRIC alloc_instances cells \" (- a1 a0))) (println (str \"RESULT alloc_instances \" (length keeps)))"
  # GC: forced collection on a live set (idempotence + pause) and a
  # churn pass that must not grow live cells. The program fails itself
  # if either contract breaks, so a broken heap cannot look fast.
  dwork gc gc_sweep "$D_ALLOC" \
    "(defclass Box nil ((value))) (defun make-box (i) (make-instance Box :value i)) (def keep (loop ((i 0) (acc nil)) (if (< i $D_ALLOC) (recur (+ i 1) (cons (make-box i) acc)) acc))) (def s1 (gc-collect)) (def t0 (monotonic-ms)) (def s2 (gc-collect)) (def dt (- (monotonic-ms) t0)) (def l1 (get s1 :live-cells)) (def l2 (get s2 :live-cells)) (if (= l1 l2) nil (error (str \"gc not idempotent: \" l1 \" vs \" l2))) (def before (get (gc-collect) :live-cells)) (def churn (loop ((i 0) (acc 0)) (if (< i $D_ALLOC) (recur (+ i 1) (+ acc (let ((b (make-box i))) 1))) acc))) (def s3 (gc-collect)) (def grown (- (get s3 :live-cells) before)) (if (< grown 16) nil (error (str \"churn grew live cells by \" grown))) (println (str \"METRIC gc_sweep live_cells \" l2)) (println (str \"METRIC gc_sweep collections \" (- (get s2 :collections) (get s1 :collections)))) (println (str \"METRIC gc_sweep collected_delta \" (- (get s2 :total-collected) (get s1 :total-collected)))) (println (str \"METRIC gc_sweep pause_ms \" dt)) (println (str \"METRIC gc_sweep steady_grown \" grown)) (println (str \"RESULT gc_sweep \" (length keep)))"
  # I/O: file write+read roundtrip (bytes and equality) and stdout
  # throughput. io_stdout's payload is the second line of the SAME
  # captured stdout, so classify_extra_check verifies the bytes actually
  # written before the run is called completed.
  dwork io io_file "${D_IO_BYTES}-true" \
    "(def payload (apply #'str (map (fn (i) \"0123456789abcdef\") (range $D_IO_CHUNKS)))) (def path \"$BENCH_DIR/bench_io.dat\") (def t0 (monotonic-ms)) (spit path payload) (def back (slurp path)) (def dt (- (monotonic-ms) t0)) (println (str \"METRIC io_file bytes \" (length payload))) (println (str \"SELF_MS io_file \" dt)) (println (str \"RESULT io_file \" (str (length back) \"-\" (= back payload))))"
  dwork io io_stdout "$D_IO_BYTES" \
    "(def payload (apply #'str (map (fn (i) \"0123456789abcdef\") (range $D_IO_CHUNKS)))) (def t0 (monotonic-ms)) (println \"\") (write-stdout payload) (println \"\") (def dt (- (monotonic-ms) t0)) (println (str \"SELF_MS io_stdout \" dt)) (println (str \"RESULT io_stdout \" (length payload)))"
  fi
fi

# ── Summary ─────────────────────────────────────────────────────────
header "Status ledger"
if [[ -n "$OUTPUT" ]]; then
  cp "$STATUS_TSV" "$OUTPUT.tsv"
fi
FAILED=0
while IFS=$'\t' read -r lang workload status; do
  case "$status" in
    completed) ok_line   "$lang/$workload" "$status" ;;
    skipped)   warn_line "$lang/$workload" "$status" ;;
    *)         bad_line  "$lang/$workload" "$status"; FAILED=1 ;;
  esac
done < <(cut -f1-3 "$STATUS_TSV")
echo -e "\n${CYAN}━━━ Done ━━━${NC}"
if [[ $FAILED -ne 0 ]]; then
  echo "One or more measurements failed, timed out or returned invalid results; no timing from this run may be used as a success sample." >&2
  exit 1
fi
exit 0
