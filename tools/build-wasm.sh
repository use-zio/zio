#!/usr/bin/env bash
set -euo pipefail
# ── Rebuild the site's WASM engine from langs/core ───────────────
# The playground loads apps/site/public/wasm/zio_core.js (wasm-bindgen `web`
# glue), and the asset build copies public/ verbatim into dist-zio/. The
# bundle is committed, so a stale bundle means the page silently runs an old
# engine.
# Run this after any langs/core/src or langs/core/assets/std/core.zio change.
# Requires: rustup target wasm32-unknown-unknown, wasm-bindgen-cli.
# Usage: ./tools/build-wasm.sh

cd "$(dirname "$0")/.."

# The engine states which build produced it (ADR-049): the page that loads
# this wasm reads the stamp out of the module itself. A release pipeline
# injects the exact values; a local build derives them from the tree and
# falls back to the `dev` placeholder rather than inventing a value.
if [ -z "${ZIO_BUILD_COMMIT:-}" ]; then
  ZIO_BUILD_COMMIT="$(git rev-parse HEAD 2>/dev/null || true)"
  ZIO_BUILD_COMMIT="${ZIO_BUILD_COMMIT:-dev}"
fi
if [ -z "${ZIO_BUILD_REF:-}" ]; then
  ZIO_BUILD_REF="$(git branch --show-current 2>/dev/null || true)"
  if [ -z "$ZIO_BUILD_REF" ]; then
    ZIO_BUILD_REF="$(git tag --points-at HEAD 2>/dev/null | head -1 || true)"
  fi
  ZIO_BUILD_REF="${ZIO_BUILD_REF:-dev}"
fi
if [ -z "${ZIO_BUILD_TIME:-}" ]; then
  # The commit's own timestamp as UTC. `%cI` would print the committer's
  # local offset, and a build time that shifts with the builder's
  # timezone is not a timestamp.
  epoch="$(git log -1 --format=%ct 2>/dev/null || true)"
  if [ -n "$epoch" ]; then
    if date -u -d "@$epoch" >/dev/null 2>&1; then
      ZIO_BUILD_TIME="$(date -u -d "@$epoch" +%Y-%m-%dT%H:%M:%SZ)"
    else
      ZIO_BUILD_TIME="$(date -u -r "$epoch" +%Y-%m-%dT%H:%M:%SZ)"
    fi
  else
    ZIO_BUILD_TIME=dev
  fi
fi
export ZIO_BUILD_COMMIT ZIO_BUILD_REF ZIO_BUILD_TIME
echo "wasm build stamp: commit=$ZIO_BUILD_COMMIT ref=$ZIO_BUILD_REF time=$ZIO_BUILD_TIME"

cargo rustc --locked -p zio-core --lib --target wasm32-unknown-unknown \
  --release --features wasm --crate-type cdylib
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
