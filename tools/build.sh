#!/usr/bin/env bash
# Build one Zio component. This script only builds; staging a tree and
# writing its manifest is tools/package.sh's job.
#
# Usage:
#   tools/build.sh core [-o OUTPUT] [--profile debug|release] [--target TRIPLE]
#   tools/build.sh mcp  [-o OUTPUT] [--profile debug|release] [--target TRIPLE]
#   tools/build.sh lsp  -o OUTPUT  [--profile debug|release] [--target TRIPLE]
#
# core is the language CLI (`zio`), mcp the Rust MCP server. lsp is the
# language server: the bootstrap CLI (zio-cli) compiles apps/lsp/main.zio
# to .zioc and bundles the payload into a copy of itself. No Rust
# zio-lsp crate is built or shipped here.
#
# OUTPUT is the file the built artifact is written to; a directory, or a
# path ending in `/`, receives the installed name instead. Without -o the
# cargo artifact stays where cargo put it (target/...), which is all core
# and mcp need when something else will pick it up. lsp has no cargo
# artifact of its own and therefore requires -o.
#
# The build must target the triple the archive claims. An empty --target
# keeps the host build.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

die() {
  echo "build.sh: $*" >&2
  exit 2
}

usage() {
  sed -n '4,8p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'
}

PROFILE="debug"
TRIPLE=""
OUTPUT=""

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
  core) PACKAGE="zio-cli"; BINARY="zio" ;;
  mcp)  PACKAGE="zio-mcp"; BINARY="zio-mcp" ;;
  lsp)  PACKAGE="zio-cli"; BINARY="zio-lsp" ;;
  *)
    die "unknown component '$COMPONENT' (expected core, lsp or mcp)"
    ;;
esac

while [ $# -gt 0 ]; do
  case "$1" in
    -o)
      [ $# -ge 2 ] || die "-o needs a path"
      OUTPUT="$2"
      shift 2
      ;;
    -o*)
      OUTPUT="${1#-o}"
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

case "$TRIPLE" in
  *windows*) EXE=".exe" ;;
  *) EXE="" ;;
esac

# Resolve -o to the file to write: a directory (or a trailing slash)
# means "the installed name inside it", anything else is the path itself.
resolve_output() { # resolve_output INSTALLED_NAME
  local dest="$OUTPUT"
  case "$dest" in
    */) dest="${dest%/}/$1" ;;
  esac
  if [ -d "$dest" ]; then
    dest="$dest/$1"
  fi
  printf '%s' "$dest"
}

CARGO_FLAGS=()
if [ "$PROFILE" = "release" ]; then
  CARGO_FLAGS+=("--release")
fi
if [ -n "$TRIPLE" ]; then
  CARGO_FLAGS+=("--target" "$TRIPLE")
fi

# When a triple is named, the binaries live under target/<triple>/…;
# otherwise they are the host build's target/<profile>/….
if [ -n "$TRIPLE" ]; then
  BIN="$ROOT/target/$TRIPLE/$PROFILE"
else
  BIN="$ROOT/target/$PROFILE"
fi

echo "==> building $COMPONENT (profile: $PROFILE, target: ${TRIPLE:-host})"
# bash 3.2 (macOS system bash) treats an empty array expansion as unbound
# under `set -u`; the conditional expansion keeps the debug profile
# working there.
cargo build --locked -p "$PACKAGE" ${CARGO_FLAGS[@]+"${CARGO_FLAGS[@]}"}

# Stage/copy the one artifact this component builds.
if [ "$COMPONENT" = "lsp" ]; then
  if [ -z "$OUTPUT" ]; then
    die "lsp requires -o OUTPUT"
  fi
  bootstrap="$BIN/zio-cli$EXE"
  if [ ! -f "$bootstrap" ]; then
    die "missing bootstrap binary $bootstrap"
  fi
  source_file="$ROOT/apps/lsp/main.zio"
  if [ ! -f "$source_file" ]; then
    die "missing language server source $source_file"
  fi
  dest="$(resolve_output "$BINARY$EXE")"
  mkdir -p "$(dirname "$dest")"
  tmp="$(mktemp -d)"
  trap 'rm -rf "$tmp"' EXIT
  zioc="$tmp/zio-lsp.zioc"
  "$bootstrap" compile "$source_file" -o "$zioc"
  "$bootstrap" build "$zioc" --target native -o "$dest"
  echo "==> $dest"
else
  src="$BIN/$PACKAGE$EXE"
  if [ -n "$OUTPUT" ]; then
    if [ ! -f "$src" ]; then
      die "missing binary $src"
    fi
    dest="$(resolve_output "$BINARY$EXE")"
    mkdir -p "$(dirname "$dest")"
    install -m 0755 "$src" "$dest"
    echo "==> $dest"
  else
    echo "==> $src"
  fi
fi
