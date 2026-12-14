#!/usr/bin/env bash
# Artifact smoke: save in one process, inspect and run in another, from
# outside the source tree, with grants. Proves the image carries no
# authority (a canary file and an env token do not travel), that restore
# needs a grant to touch the filesystem, and that a granted file is
# readable through the restored context.
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$root"

fail() {
  printf 'FAIL %s\n' "$1" >&2
  exit 1
}

cargo build -q -p zio-lang
bin="$root/target/debug/zio"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

mkdir -p "$work/granted"
printf 'granted payload' > "$work/granted/resource.txt"
printf 'top secret canary\n' > "$work/canary-secret.txt"

# ── Process A: save ──────────────────────────────────────────────
token='super-secret-token'
ZIO_SESSION_TOKEN="$token" "$bin" image save \
  examples/toolchain/image-session.zio \
  -o "$work/session.zioge" \
  || fail 'image save failed'
grep -q "$token" "$work/session.zioge" \
  && fail 'env token leaked into the image'
grep -q 'canary-secret' "$work/session.zioge" \
  && fail 'canary path leaked into the image'

# ── Process B: inspect (metadata only) ───────────────────────────
inspect_out="$(cd "$work" && "$bin" image inspect "$work/session.zioge")" \
  || fail 'image inspect failed'
case "$inspect_out" in
  *"format: zioge"*) ;;
  *) fail "inspect did not report the format: $inspect_out" ;;
esac
case "$inspect_out" in
  *"root: root-0"*) ;;
  *) fail "inspect did not report the root: $inspect_out" ;;
esac
case "$inspect_out" in
  *"module: session"*) ;;
  *) fail "inspect did not report the module: $inspect_out" ;;
esac
printf 'inspect ok\n'

# ── Process B: run outside the source tree, empty module roots ────
run_out="$(cd "$work" && "$bin" image run "$work/session.zioge" \
  --eval '(do (call (get root-0 :bump)) (call (get root-0 :get)))')" \
  || fail 'image run failed'
[ "$run_out" = "1" ] || fail "restored shared binding did not carry: $run_out"

canary_out="$(cd "$work" && "$bin" image run "$work/session.zioge" \
  --eval "(slurp \"$work/canary-secret.txt\")" 2>&1)" \
  && fail 'canary file was readable without a grant'
case "$canary_out" in
  *"outside every granted root"*) ;;
  *) fail "canary refusal did not name the grant boundary: $canary_out" ;;
esac

granted_out="$(cd "$work" && "$bin" image run "$work/session.zioge" \
  --grant-dir "$work/granted" \
  --eval "(slurp \"$work/granted/resource.txt\")")" \
  || fail 'granted file was not readable'
[ "$granted_out" = '"granted payload"' ] \
  || fail "granted resource returned: $granted_out"

# ── Legacy conversion boundary ───────────────────────────────────
# The old name keeps one door: write a legacy graph, convert it once,
# and the container runs. The legacy graph itself is refused by name.
ZIO_SESSION_TOKEN="$token" "$bin" image save \
  examples/toolchain/image-session.zio \
  -o "$work/legacy.zio-image" \
  || fail 'legacy conversion-boundary save failed'
legacy_refused="$(cd "$work" && "$bin" image run "$work/legacy.zio-image" 2>&1)" \
  && fail 'legacy image ran'
case "$legacy_refused" in
  *"zio image convert"*) ;;
  *) fail "legacy refusal did not point at the conversion boundary: $legacy_refused" ;;
esac
"$bin" image convert "$work/legacy.zio-image" -o "$work/converted.zioge" \
  || fail 'legacy convert failed'
converted_out="$(cd "$work" && "$bin" image run "$work/converted.zioge" \
  --eval '(do (call (get root-0 :bump)) (call (get root-0 :get)))')" \
  || fail 'converted image run failed'
[ "$converted_out" = "1" ] || fail "converted image returned: $converted_out"

# ── compile to a portable module ─────────────────────────────────
"$bin" compile examples/toolchain/semantics.zio -o "$work/semantics.zioc" \
  || fail 'compile failed'
[ -s "$work/semantics.zioc" ] || fail 'compiled module is empty'

# ── bundled applications ─────────────────────────────────────────
# Source app: static output plus explicit dynamic eval, run with no zio
# or rustc on PATH and no checkout in sight.
"$bin" build examples/toolchain/app.zio --target native -o "$work/app" \
  || fail 'bundle build failed'
app_out="$(cd "$work" && env -i PATH=/usr/bin:/bin HOME="$HOME" ./app)" \
  || fail 'bundled app failed'
case "$app_out" in
  *"49"*) ;;
  *) fail "bundled app did not print 49: $app_out" ;;
esac
case "$app_out" in
  *"50"*) ;;
  *) fail "bundled app dynamic eval did not print 50: $app_out" ;;
esac

# Image app: the entry restores the still image and keeps its state.
"$bin" build "$work/session.zioge" --target native -o "$work/img-app" \
  --entry '((get root-0 :bump))' || fail 'image bundle build failed'
img_out="$(cd "$work" && env -i PATH=/usr/bin:/bin HOME="$HOME" ./img-app)" \
  || fail 'bundled image app failed'
[ "$img_out" = "1" ] || fail "bundled image app returned: $img_out"

# Damaged payload: one flipped byte must refuse the run by name.
cp "$work/app" "$work/broken-app"
python3 - "$work/broken-app" <<'PY'
import sys
path = sys.argv[1]
data = bytearray(open(path, 'rb').read())
data[len(data) - 36 - 8] ^= 0xff
open(path, 'wb').write(data)
PY
broken_out="$(cd "$work" && env -i PATH=/usr/bin:/bin HOME="$HOME" ./broken-app 2>&1)" \
  && fail 'damaged payload ran'
case "$broken_out" in
  *"checksum mismatch"*) ;;
  *) fail "damage was not named: $broken_out" ;;
esac

# A manifest cannot hash itself: the archive checksum covers that file.
bash "$root/tools/package.sh" core -o "$work/dist" --profile debug
python3 - "$work/dist" <<'PY'
import hashlib
import json
import pathlib
import sys

root = pathlib.Path(sys.argv[1])
manifest = json.loads((root / "manifest.json").read_text())
assert all(c["path"] != "manifest.json" for c in manifest["components"])
for component in manifest["components"]:
    data = (root / component["path"]).read_bytes()
    assert len(data) == component["bytes"], component["path"]
    assert hashlib.sha256(data).hexdigest() == component["sha256"], component["path"]
print("PASS installed manifest component sizes and hashes")
PY

printf 'PASS toolchain artifacts: save/inspect/run (.zioge), convert boundary, grants, canary, compile, bundled apps\n'