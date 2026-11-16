#!/usr/bin/env bash
set -euo pipefail
# ── Rebuild the site's WASM engine from langs/core ───────────────
# The playground loads apps/site/public/wasm/zio_core.js (wasm-bindgen `web`
# glue), and Astro copies public/ verbatim into dist/. The bundle is
# committed, so a stale bundle means the page silently runs an old engine.
# Run this after any langs/core/src or langs/core/assets/std/core.zio change.
# Requires: rustup target wasm32-unknown-unknown, wasm-bindgen-cli.
# Usage: ./tools/build-wasm.sh

cd "$(dirname "$0")/.."

cargo build -p zio-core --target wasm32-unknown-unknown --release --features wasm
wasm-bindgen --target web \
  target/wasm32-unknown-unknown/release/zio_core.wasm \
  --out-dir apps/site/public/wasm

# wasm-bindgen emits the module as <out-name>_bg.wasm; issue #33 unifies the
# public name onto zio_core.wasm (breaking: no legacy alias is kept). The glue
# is patched to match so the delivered file set stays self-consistent: the
# no-arg init() fallback fetches the renamed module (the site loader and the
# browser harness pass module_or_path explicitly and never hit the fallback,
# but npm consumers calling init() do). The "./zio_core_bg.js" import-object
# key inside the glue is the wasm module's own import namespace — it is baked
# into the binary and must NOT be renamed, hence the .wasm suffix in the
# pattern.
WASM_DIR=apps/site/public/wasm
mv "$WASM_DIR/zio_core_bg.wasm" "$WASM_DIR/zio_core.wasm"
mv "$WASM_DIR/zio_core_bg.wasm.d.ts" "$WASM_DIR/zio_core.wasm.d.ts"
perl -pi -e 's/zio_core_bg\.wasm/zio_core.wasm/g' "$WASM_DIR/zio_core.js"

echo "apps/site/public/wasm updated"
