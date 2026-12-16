#!/usr/bin/env bash
# Stage a distribution tree for one Zio component: the binary, the share
# tree core runs on, and the manifest that records what the tree holds.
# Compilation belongs to tools/build.sh; this script cleans the
# destination, calls it, and stages everything else.
#
# Usage:
#   tools/package.sh core -o DIR [--profile debug|release] [--target TRIPLE] [--version V]
#   tools/package.sh lsp  -o DIR [--profile debug|release] [--target TRIPLE] [--version V]
#   tools/package.sh mcp  -o DIR [--profile debug|release] [--target TRIPLE] [--version V]
#   tools/package.sh c-embed -o DIR [--profile debug|release] [--target TRIPLE] [--version V]
#
# DIR is replaced wholesale; it is not merged into an existing tree.
# Layout for core:
#   DIR/bin/zio            the language CLI
#   DIR/bin/zio-env.sh     PATH and ZIO_PATH for the installed tree
#   DIR/bin/zio-env.ps1    the same for PowerShell (Windows targets)
#   DIR/share/zio/...      stdlib, libraries, toolchain sources, docs, tools
#   DIR/share/zio/grammar  Tree-sitter grammar and queries
#   DIR/share/zio/registry the pack registry index
#   DIR/share/zio/wasi/zio-wasi-template.wasm prebuilt WASI runtime template
#   DIR/share/tensor/      the tensor backend resource
#   DIR/manifest.json      components with checksums and build provenance
# lsp and mcp stage one binary plus DIR/manifest.json, nothing else: those
# tools are released on their own tag families, never inside the language
# archive.
# c-embed stages the C embedding SDK (ADR-094):
#   DIR/include/zio.h     the published C header
#   DIR/lib/libzio_embed.a the static library (zio_embed.lib on Windows)
#   DIR/examples/host.c   an external C host program
#   DIR/examples/demo.zio the module that program loads
#   DIR/manifest.json     components with checksums and build provenance
#
# Environment (CLI --version wins over ZIO_BUILD_VERSION):
#   ZIO_BUILD_VERSION  version the artifact declares; defaults to the
#                      workspace version, recorded as source_version
#   ZIO_BUILD_COMMIT   commit stamped in the manifest; defaults to HEAD
#   ZIO_BUILD_REF      provenance recorded in the manifest (release tag)
#   ZIO_BUILD_TIME     build timestamp recorded in the manifest
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

die() {
  echo "package.sh: $*" >&2
  exit 2
}

usage() {
  sed -n '7,11p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'
}

PROFILE="debug"
TRIPLE=""
OUT=""
VERSION=""

COMPONENT="${1:-}"
case "$COMPONENT" in
  -h|--help)
    usage
    exit 0
    ;;
  "")
    usage >&2
    exit 2
    ;;
esac
shift

case "$COMPONENT" in
  core) BINARY="zio" ;;
  mcp)  BINARY="zio-mcp" ;;
  lsp)  BINARY="zio-lsp" ;;
  c-embed) BINARY="zio-c-embed" ;;
  *)
    die "unknown component '$COMPONENT' (expected core, lsp, mcp or c-embed)"
    ;;
esac

while [ $# -gt 0 ]; do
  case "$1" in
    -o)
      [ $# -ge 2 ] || die "-o needs a directory"
      OUT="$2"
      shift 2
      ;;
    -o*)
      OUT="${1#-o}"
      shift
      ;;
    --profile)
      [ $# -ge 2 ] || die "--profile needs a value"
      PROFILE="$2"
      shift 2
      ;;
    --profile=*)
      PROFILE="${1#--profile=}"
      shift
      ;;
    --target)
      [ $# -ge 2 ] || die "--target needs a triple"
      TRIPLE="$2"
      shift 2
      ;;
    --target=*)
      TRIPLE="${1#--target=}"
      shift
      ;;
    --version)
      [ $# -ge 2 ] || die "--version needs a value"
      VERSION="$2"
      shift 2
      ;;
    --version=*)
      VERSION="${1#--version=}"
      shift
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      die "unknown argument '$1'"
      ;;
  esac
done

case "$PROFILE" in
  debug|release) ;;
  *) die "unknown profile '$PROFILE' (expected debug or release)" ;;
esac

case "$OUT" in
  ""|"/") die "-o DIR is required" ;;
esac

case "$TRIPLE" in
  *windows*) EXE=".exe"; IS_WINDOWS=1; STATICLIB="zio_embed.lib" ;;
  *) EXE=""; IS_WINDOWS=0; STATICLIB="libzio_embed.a" ;;
esac

# sha256 of a file, by whichever tool this platform has. An archive
# built without any of them records no checksum rather than failing the
# whole install.
checksum() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$1" | cut -d' ' -f1
  elif command -v shasum >/dev/null 2>&1; then
    shasum -a 256 "$1" | cut -d' ' -f1
  elif command -v openssl >/dev/null 2>&1; then
    openssl dgst -sha256 "$1" | awk '{print $NF}'
  else
    printf 'unavailable'
  fi
}

# The release manifest: one file that says what this tree contains, and
# that the bytes on disk are the bytes that shipped. A consumer
# verifying an installed tree reads checksums from here instead of
# trusting the filesystem.
write_manifest() {
  local version source_version commit ref build_time
  source_version="$(awk -F'"' '/^version/ {print $2; exit}' "$ROOT/Cargo.toml")"
  # A tool release declares the version in its own tag. The workspace
  # version it was built from stays recorded as source_version, so the
  # artifact never claims a provenance it does not have.
  version="${VERSION:-${ZIO_BUILD_VERSION:-$source_version}}"
  commit="${ZIO_BUILD_COMMIT:-}"
  if [ -z "$commit" ]; then
    if [ -e "$ROOT/.git" ]; then
      commit="$(git -C "$ROOT" rev-parse HEAD 2>/dev/null || echo unknown)"
    else
      commit="unknown"
    fi
  fi
  ref="${ZIO_BUILD_REF:-unknown}"
  build_time="${ZIO_BUILD_TIME:-unknown}"

  {
    printf '{\n'
    printf '  "name": "%s",\n' "$BINARY"
    printf '  "version": "%s",\n' "$version"
    printf '  "source_version": "%s",\n' "$source_version"
    printf '  "commit": "%s",\n' "$commit"
    printf '  "ref": "%s",\n' "$ref"
    printf '  "build_time": "%s",\n' "$build_time"
    printf '  "target": "%s",\n' "${TRIPLE:-host}"
    printf '  "profile": "%s",\n' "$PROFILE"
    printf '  "components": [\n'
    local first=1 f rel sum size
    while IFS= read -r f; do
      rel="${f#"$OUT"/}"
      sum="$(checksum "$f")"
      size="$(wc -c < "$f" | tr -d ' ')"
      if [ "$first" = "1" ]; then first=0; else printf ',\n'; fi
      printf '    {"path": "%s", "bytes": %s, "sha256": "%s"}' "$rel" "$size" "$sum"
    done < <(cd "$OUT" && find . -type f ! -name '._*' ! -name '.DS_Store' ! -path './manifest.json' | sed 's|^\./||' | LC_ALL=C sort | while IFS= read -r f; do printf '%s\n' "$OUT/$f"; done)
    printf '\n  ]\n'
    printf '}\n'
  } > "$OUT/manifest.json"
}

# ── Build the binary ──────────────────────────────────────────────
rm -rf "$OUT"

# The C embedding SDK stages a header, one library, the example sources an
# external host needs, and the manifest — no binary and no share tree
# (ADR-094). The examples travel with the SDK so a consumer that
# downloaded only this archive can compile, link and run a C host.
if [ "$COMPONENT" = "c-embed" ]; then
  mkdir -p "$OUT/include" "$OUT/lib" "$OUT/examples"
  build_args=("c-embed" -o "$OUT/lib/$STATICLIB" "--profile" "$PROFILE")
  if [ -n "$TRIPLE" ]; then
    build_args+=("--target" "$TRIPLE")
  fi
  bash "$ROOT/tools/build.sh" "${build_args[@]}"
  cp "$ROOT/contribs/native/c-embed/include/zio.h" "$OUT/include/zio.h"
  cp "$ROOT/contribs/native/c-embed/probe/host.c" "$OUT/examples/host.c"
  cp "$ROOT/examples/c-embed/demo.zio" "$OUT/examples/demo.zio"
  write_manifest
  echo
  echo "packaged zio-c-embed to $OUT"
  exit 0
fi

mkdir -p "$OUT/bin"

build_args=("$COMPONENT" -o "$OUT/bin/$BINARY$EXE" "--profile" "$PROFILE")
if [ -n "$TRIPLE" ]; then
  build_args+=("--target" "$TRIPLE")
fi
bash "$ROOT/tools/build.sh" "${build_args[@]}"

# A tool artifact is the binary and its manifest, nothing else: it must
# not smuggle a share tree that its own release never verified.
if [ "$COMPONENT" != "core" ]; then
  write_manifest
  echo
  echo "packaged $BINARY to $OUT"
  exit 0
fi

# ── Stage the share tree ──────────────────────────────────────────
mkdir -p "$OUT/share/zio" "$OUT/share/tensor"

# The share tree mirrors the repository layout; the libraries tree is
# granted as its own root, so a local module name (`rill/cli`, `zio/io`)
# resolves to `libs/<name>.zio`. Preserving the layout is what keeps those
# names meaningful outside the checkout. This tree carries the
# language's built-in packages only (std/numa/rill plus the interop
# wrapper); the loom packages live in their own repository and grant a
# second `--app-share` root.
if [ -d "$ROOT/libs" ]; then
  cp -R "$ROOT/libs" "$OUT/share/zio/"
fi

# Zio sources: stdlib, metacircular interpreter, compiler. Their
# canonical home is inside the zio-core crate, which embeds them at
# build time; staging them back under the paths a checkout would have
# had (`langs/interpreter`, `langs/compiler`, `std`) means the shipped
# tree carries the toolchain it runs rather than only its binary.
for part in std/core.zio langs/interpreter/reader.zio langs/interpreter/expand.zio langs/interpreter/evaluator.zio langs/compiler/analyze.zio langs/compiler/compiler.zio; do
  # The asset path inside the crate drops the staged `langs/` prefix.
  asset="langs/core/assets/${part#langs/}"
  if [ ! -f "$ROOT/$asset" ]; then
    die "missing asset $asset"
  fi
  mkdir -p "$OUT/share/zio/$(dirname "$part")"
  cp "$ROOT/$asset" "$OUT/share/zio/$part"
done

# Editor grammar: Tree-sitter sources and queries. Queries are what an
# editor loads; the rest is what regenerates them.
if [ -d "$ROOT/contribs/tree-sitter-zio" ]; then
  mkdir -p "$OUT/share/zio/grammar"
  for f in grammar.js tree-sitter.json package.json queries; do
    if [ -e "$ROOT/contribs/tree-sitter-zio/$f" ]; then
      cp -R "$ROOT/contribs/tree-sitter-zio/$f" "$OUT/share/zio/grammar/"
    fi
  done
  if [ -d "$ROOT/contribs/tree-sitter-zio/src" ]; then
    mkdir -p "$OUT/share/zio/grammar/src"
    cp -R "$ROOT/contribs/tree-sitter-zio/src/." "$OUT/share/zio/grammar/src/"
  fi
fi

# Documentation, examples and the self-hosted tooling travel with the
# tree: a language release whose reference and tools live only in a git
# remote is not self-contained. docs/ carries the language corpus
# (design/book); docs/plan/ is internal engineering planning and does not
# ship; tools/zio/ is the zio-written toolchain (its bash wrapper stays
# repo-side — an installed tree has no repo to check).
for dir in docs examples tools/zio; do
  if [ -d "$ROOT/$dir" ]; then
    mkdir -p "$OUT/share/zio/$(dirname "$dir")"
    cp -R "$ROOT/$dir" "$OUT/share/zio/$(dirname "$dir")/"
  fi
done
rm -rf "$OUT/share/zio/docs/plan"

# The pack registry index ships with the tree: `zio pkg add` resolves
# against share/zio/registry/packs.zio unless ZIO_REGISTRY says
# otherwise (docs/design/packages.org).
if [ -f "$ROOT/registry/packs.zio" ]; then
  mkdir -p "$OUT/share/zio/registry"
  cp "$ROOT/registry/packs.zio" "$OUT/share/zio/registry/packs.zio"
fi

# Prebuilt WASI runtime template: `zio build --target wasm-wasi`
# patches the application payload into this module, so an installed CLI
# needs neither a checkout nor a Rust toolchain to build WASI apps.
echo "==> staging the WASI runtime template"
if ! cargo build --locked --release -p zio-wasi --target wasm32-wasip1; then
  die "cannot build the WASI runtime template; install the target with: rustup target add wasm32-wasip1"
fi
mkdir -p "$OUT/share/zio/wasi"
cp "$ROOT/target/wasm32-wasip1/release/zio-wasi.wasm" \
  "$OUT/share/zio/wasi/zio-wasi-template.wasm"

find "$OUT/share/zio" -name '*.rs' -delete

if [ -d "$ROOT/contribs/tensor" ]; then
  cp -R "$ROOT/contribs/tensor/." "$OUT/share/tensor/"
fi

# A published tree is not a working copy. Python test sources and
# interpreter caches are always present in a checkout and never needed
# at runtime, and shipping them makes the artifact claim a completeness
# it does not have. Only Python test files are removed: a directory
# named `tests` may hold data a program reads at runtime, and deleting
# the directory would be a silent data loss rather than a cleanup.
find "$OUT/share" -type d -name '__pycache__' -prune -exec rm -rf {} + 2>/dev/null || true
find "$OUT/share" -type f -name '*.pyc' -delete 2>/dev/null || true
find "$OUT/share" -type f \( -name 'test_*.py' -o -name '*_test.py' \) -delete 2>/dev/null || true
find "$OUT/share" -type d -name 'tests' -empty -delete 2>/dev/null || true

# Environment helpers: an installed tree needs its own ZIO_PATH, since
# the binary resolves module roots relative to whatever root it is
# granted and the share tree sits beside it. The libraries tree is
# granted as its own root: ADR-098 module names are relative to the root
# that serves them (`rill/cli`, `zio/io`, …), and a header must match its
# path under that root.
cat > "$OUT/bin/zio-env.sh" <<'ENVSH'
# Source this to get a Zio that can load the installed libraries.
# bash keeps the sourced file in BASH_SOURCE; zsh and the POSIX shells
# put it in $0 when sourced, so the default covers every one of them.
_zio_self="${BASH_SOURCE[0]:-$0}"
_zio_share="$(cd "$(dirname "$_zio_self")/../share/zio" && pwd)"
export ZIO_PATH="$_zio_share"
# The libraries tree serves the local module names (rill/cli, zio/io…).
if [ -d "$_zio_share/libs" ]; then export ZIO_PATH="$_zio_share:$_zio_share/libs"; fi
export PATH="$(cd "$(dirname "$_zio_self")" && pwd):$PATH"
ENVSH
chmod 0644 "$OUT/bin/zio-env.sh"

if [ "$IS_WINDOWS" = "1" ]; then
  cat > "$OUT/bin/zio-env.ps1" <<'ENVPS1'
# Dot-source this to get a Zio that can load the installed libraries.
$here = Split-Path -Parent $MyInvocation.MyCommand.Path
$share = (Resolve-Path "$here\..\share\zio").Path
$env:ZIO_PATH = $share
if (Test-Path "$share\libs") { $env:ZIO_PATH = "$share;$share\libs" }
$env:PATH = "$here;$env:PATH"
ENVPS1
fi

write_manifest

# macOS materialises extended attributes as AppleDouble sidecars when the
# working copy lives on a non-APFS volume: `cp -R` copies existing ones as
# ordinary files and writing new files creates fresh ones, so this is the
# last staging step. The manifest excludes them, so deleting after it
# cannot desynchronise the two.
find "$OUT" \( -name '._*' -o -name '.DS_Store' \) -delete 2>/dev/null || true

echo
echo "packaged to $OUT"
echo "  ZIO_PATH=$OUT/share/zio"
