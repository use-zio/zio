#!/usr/bin/env bash
set -euo pipefail
# ── Pre-release verification gate ────────────────────────────────
#
# Runs the fast, local checks that must pass before tagging a release:
#   - version sync across Cargo.toml and npm packages (bump-version.sh --check)
#   - docs/plan/status.md and feature-matrix evidence links (project-status.sh --check)
#   - Rust formatting (cargo fmt --all -- --check)
#   - build provenance contracts (check-build-info.mjs, build-info tests)
#   - npm CLI packaging layout contract (package-contract.test.mjs)
#   - Node WASM build_info() + eval smoke probe
#   - crate manifest file-list check (cargo package --list -p zio-core)
#
# Optional --full mode additionally exercises:
#   - tools/install.sh staging into a temporary directory
#   - tools/lsp_probe.py against the staged zio-lsp
#   - tools/build-registry-packs.sh --smoke-install against staged zio & zio-mcp
#
# Usage:
#   tools/release-check.sh           # fast local gate
#   tools/release-check.sh --full    # also build & smoke staged distribution

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

FULL=0
case "${1:-}" in
  "") ;;
  --full) FULL=1 ;;
  -h|--help)
    sed -n '3,25p' "$0"
    exit 0
    ;;
  *)
    printf 'release-check: unknown option %s (usage: %s [--full])\n' "$1" "$0" >&2
    exit 2
    ;;
esac

step() {
  printf '\n==> %s\n' "$1"
}

step "Version sync check"
bash tools/bump-version.sh --check

step "Project status and evidence links"
if [ -z "${ZIO_BIN:-}" ] && [ -n "${CARGO_TARGET_DIR:-}" ] && [ -x "${CARGO_TARGET_DIR}/debug/zio-cli" ]; then
  export ZIO_BIN="${CARGO_TARGET_DIR}/debug/zio-cli"
fi
bash tools/project-status.sh --check

step "Rust formatting"
cargo fmt --all -- --check

step "Site and npm build-info contracts"
node apps/site/scripts/check-build-info.mjs
if [ -f apps/site/src/lib/build-info.test.mjs ]; then
  node --test apps/site/src/lib/build-info.test.mjs
fi
node --test contribs/node/zio-core/build-info.test.mjs
node contribs/node/zio/package-contract.test.mjs

step "Node WASM build_info() and eval smoke probe"
node --input-type=module <<'JS'
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { getBuildInfo } from './apps/site/src/lib/build-info.mjs';
import { initSync, build_info, eval_zio } from './apps/site/public/wasm/zio_core.js';

initSync({ module: readFileSync('apps/site/public/wasm/zio_core.wasm') });
const info = JSON.parse(build_info());
const expectedVersion = getBuildInfo(process.cwd()).version;
assert.equal(info.version, expectedVersion, `wasm version ${info.version} != ${expectedVersion}`);
assert.equal(eval_zio('(+ 1 2)'), '3');
console.log(`wasm smoke ok: version=${info.version} eval=(+ 1 2) => 3`);
JS

step "Cargo package manifest list (zio-core)"
cargo package --list -p zio-core >/dev/null
echo "cargo package --list -p zio-core ok"

if [ "$FULL" -eq 1 ]; then
  WORK_DIR="$(mktemp -d "${TMPDIR:-/tmp}/zio-release-check.XXXXXX")"
  trap 'rm -rf "$WORK_DIR"' EXIT
  STAGE="$WORK_DIR/zio-stage"
  PACKS="$WORK_DIR/packs"

  step "Staging distribution with tools/install.sh"
  ZIO_PROFILE="${ZIO_RELEASE_CHECK_PROFILE:-release}" bash tools/install.sh "$STAGE"

  step "LSP protocol smoke (tools/lsp_probe.py)"
  python3 tools/lsp_probe.py "$STAGE/bin/zio-lsp"

  step "Official registry packs smoke (tools/build-registry-packs.sh --smoke-install)"
  arch="$(uname -m)"
  case "$(uname -s)" in
    Darwin) host_triple="${arch}-apple-darwin" ;;
    Linux) host_triple="${arch}-unknown-linux-gnu" ;;
    *)
      printf 'release-check: unsupported host OS for --full registry smoke: %s\n' "$(uname -s)" >&2
      exit 1
      ;;
  esac
  bash tools/build-registry-packs.sh \
    --cli "$STAGE/bin/zio" \
    -o "$PACKS" \
    --mcp-target "$host_triple" \
    --mcp-bin "$STAGE/bin/zio-mcp" \
    --smoke-install
fi

printf '\nrelease-check: all checks passed\n'
