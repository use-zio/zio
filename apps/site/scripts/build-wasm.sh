#!/usr/bin/env bash
set -euo pipefail
# ── Rebuild the site's WASM engine from langs/core ───────────────
# The playground loads apps/site/public/wasm/zio.js (wasm-bindgen `web`
# glue), and the asset build copies public/ verbatim into dist-zio/. The
# bundle is a generated build artifact (ignored by git), so run this before
# a local site build; the site Dockerfile runs it in its wasm-build stage.
# Run this after any langs/core/src or langs/core/assets/std/core.zio change.
# Requires: rustup target wasm32-unknown-unknown, wasm-bindgen-cli.
# Usage: ./apps/site/scripts/build-wasm.sh

SITE_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
REPO_ROOT="$(cd "$SITE_ROOT/../.." && pwd)"
WASM_DIR="$SITE_ROOT/public/wasm"
cd "$REPO_ROOT"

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
mkdir -p "$WASM_DIR"
wasm-bindgen --target web --out-name zio \
  target/wasm32-unknown-unknown/release/zio_core.wasm \
  --out-dir "$WASM_DIR"

# wasm-bindgen emits zio.js, zio.d.ts, zio_bg.wasm and zio_bg.wasm.d.ts.
# The public browser artifact is zio.js/zio.d.ts/zio.wasm/zio.wasm.d.ts;
# the internal import-object key './zio_bg.js' is baked into the wasm
# module's own import namespace and must NOT be renamed.
mv "$WASM_DIR/zio_bg.wasm" "$WASM_DIR/zio.wasm"
mv "$WASM_DIR/zio_bg.wasm.d.ts" "$WASM_DIR/zio.wasm.d.ts"
perl -pi -e 's/zio_bg\.wasm/zio.wasm/g; s/zio_core\.wasm/zio.wasm/g; s/zio_core\.d\.ts/zio.d.ts/g' "$WASM_DIR/zio.js"

echo "$WASM_DIR updated"
