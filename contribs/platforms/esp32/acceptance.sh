#!/usr/bin/env bash
# Cross-platform acceptance for the shared fixture (contribs/platforms/esp32/fixture.zio),
# HOST-VERIFIED SCOPE ONLY: one wire artifact, executed byte-for-byte on
# native and on the shipped WASM engine. Both steps fail closed when their
# prerequisites are missing.
#
# The firmware/QEMU step is deliberately NOT part of this script (it cannot
# be verified without the ESP-IDF SDK + Espressif QEMU, absent on this
# machine). The manual, reproducible QEMU procedure — including the
# byte-for-byte comparison against THIS build's build.rs output and the
# full stdout assertion — lives in contribs/platforms/esp32/README.md ("QEMU 手动流程").
#
# Usage:  contribs/platforms/esp32/acceptance.sh
# Env:
#   ZIO_CLI      zio CLI binary (default <repo>/target/release/zio)
#   WORK         output dir (default /tmp/zio-esp32-acceptance)
#
# Outputs in $WORK: fixture.zioc (the single shared artifact),
# fixture.zioc.sha256, native-stdout.txt, wasm-stdout.txt.
#
# Expected program output (before the runner's own markers):
#   3
#   :macro-ok
#   :macro-ok
#   42
set -euo pipefail

APP_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$APP_DIR/../../.." && pwd)"
# Normalize user-supplied relative paths BEFORE any cd: a relative
# ZIO_CLI/WORK must resolve against the caller's cwd, not the platform dir.
ZIO="${ZIO_CLI:-$REPO_ROOT/target/release/zio}"
ZIO="$(realpath -m -- "$ZIO")"
WORK="$(realpath -m -- "${WORK:-/tmp/zio-esp32-acceptance}")"

fail() { echo "acceptance: FAIL: $*" >&2; exit 1; }
note() { echo "== $*"; }
# Compare with CRLF normalization so a runner's line endings never matter.
assert_output() { # $1=file, rest=expected lines
  local file="$1"; shift
  local expected
  expected="$(printf '%s\n' "$@")"
  diff <(tr -d '\r' < "$file") <(printf '%s\n' "$expected") \
    || fail "output differs (see $file)"
}

[ -x "$ZIO" ] || fail "zio CLI not found at $ZIO (set ZIO_CLI or build the CLI)"
mkdir -p "$WORK"

# ── 1. The single shared artifact ──────────────────────────────────────
note "compiling fixture.zio -> fixture.zioc"
( cd "$APP_DIR" && "$ZIO" compile fixture.zio -o "$WORK/fixture.zioc" )
sha256sum "$WORK/fixture.zioc" | tee "$WORK/fixture.zioc.sha256"
note "wire sha256: $(cut -d' ' -f1 "$WORK/fixture.zioc.sha256")"

# ── 2. Native (bundle launcher consumes the same wire) ────────────────
note "native bundle run"
"$ZIO" build --target native -o "$WORK/zio-fixture-app" "$WORK/fixture.zioc" >/dev/null
"$WORK/zio-fixture-app" > "$WORK/native-stdout.txt"
assert_output "$WORK/native-stdout.txt" 3 :macro-ok :macro-ok 42
note "native output exact match"

# ── 3. WASM (shipped engine, ZioSession.run_bundle) ───────────────────
WASM_GLUE="$REPO_ROOT/apps/site/public/wasm/zio.js"
WASM_BIN="$REPO_ROOT/apps/site/public/wasm/zio.wasm"
[ -f "$WASM_GLUE" ] && [ -f "$WASM_BIN" ] \
  || fail "shipped WASM engine missing under apps/site/public/wasm (build it first)"
note "wasm bundle run"
cat > "$WORK/wasm-fixture.mjs" <<'EOF'
// Paths arrive as argv[2..4]: glue, wasm binary, wire JSON. Quoted
// heredoc + positional args keep apostrophes/spaces in user paths from
// corrupting the JS.
import { readFileSync } from 'node:fs';
const [glue, bin, wirePath] = process.argv.slice(2);
const { initSync, ZioSession } = await import(glue);
initSync({ module: readFileSync(bin) });
const wire = readFileSync(wirePath, 'utf8');
const payload = JSON.stringify({ format: 'zio-bundle', version: 2,
  entry: { kind: 'module', name: 'fixture.zio', json: wire }, modules: {} });
console.log('WASM-RESULT:', new ZioSession().run_bundle(payload));
EOF
node "$WORK/wasm-fixture.mjs" "$WASM_GLUE" "$WASM_BIN" "$WORK/fixture.zioc" \
  > "$WORK/wasm-stdout.txt"
assert_output "$WORK/wasm-stdout.txt" 3 :macro-ok :macro-ok 42 'WASM-RESULT: nil'
note "wasm output exact match"

note "HOST+WASM ACCEPTANCE PASSED"
