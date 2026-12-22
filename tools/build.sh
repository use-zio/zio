#!/usr/bin/env bash
# Build one Zio component. This script only builds; staging a tree and
# writing its manifest is tools/package.sh's job.
#
# Usage:
#   tools/build.sh core [-o OUTPUT] [--profile debug|release] [--target TRIPLE]
#   tools/build.sh mcp  [-o OUTPUT] [--profile debug|release] [--target TRIPLE]
#   tools/build.sh lsp  -o OUTPUT  [--profile debug|release] [--target TRIPLE]
#   tools/build.sh libzio [-o OUTPUT] [--profile debug|release] [--target TRIPLE]
#
# core is the language CLI (`zio`), mcp the Rust MCP server. lsp is the
# language server: the bootstrap CLI (zio) compiles toolchain/lsp/zio/main.zio
# to .zioc and bundles the payload into a copy of itself. No Rust
# zio-lsp crate is built or shipped here.
#
# libzio builds the versioned C embedding SDK library only (ADR-094); its
# header and manifest are staged by tools/package.sh.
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
  sed -n '5,9p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'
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
  core) PACKAGE="zio-lang"; BINARY="zio" ;;
  mcp)  PACKAGE="zio-mcp"; BINARY="zio-mcp" ;;
  lsp)  PACKAGE="zio-lang"; BINARY="zio-lsp" ;;
  libzio) PACKAGE="libzio"; BINARY="libzio.a" ;;
  *)
    die "unknown component '$COMPONENT' (expected core, lsp, mcp or libzio)"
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
  *windows*) EXE=".exe"; CARGO_STATICLIB="zio_embed.lib"; STATICLIB="zio.lib" ;;
  *) EXE=""; CARGO_STATICLIB="libzio_embed.a"; STATICLIB="libzio.a" ;;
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
  bootstrap="$BIN/zio$EXE"
  if [ ! -f "$bootstrap" ]; then
    die "missing bootstrap binary $bootstrap"
  fi
  source_file="$ROOT/toolchain/lsp/zio/main.zio"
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
elif [ "$COMPONENT" = "libzio" ]; then
  src="$BIN/$CARGO_STATICLIB"
  if [ ! -f "$src" ]; then
    die "missing library $src"
  fi
  artifact="$src"
  case "${TARGET:-${TRIPLE:-}}" in
    *-musl)
      # Rust staticlibs for *-unknown-linux-musl omit Rust's musl-compiled
      # libunwind.a, so musl-gcc falls back to host glibc's libgcc_eh.a
      # (which references glibc-only `_dl_find_object` on GCC 13+). Merge
      # Rust's self-contained musl libunwind.a into the static archive so
      # any musl C host links cleanly with plain `musl-gcc`.
      musl_triple="${TARGET:-$TRIPLE}"
      target_libdir="$(rustc --print target-libdir --target "$musl_triple")"
      musl_unwind="$target_libdir/self-contained/libunwind.a"
      if [ ! -f "$musl_unwind" ]; then
        die "missing musl self-contained unwind archive $musl_unwind"
      fi
      tmp_merge="$(mktemp -d)"
      trap 'rm -rf "$tmp_merge"' EXIT
      merged="$tmp_merge/$STATICLIB"
      ar -M <<EOF
CREATE $merged
ADDLIB $src
ADDLIB $musl_unwind
SAVE
END
EOF
      ranlib "$merged"
      if [ -n "$OUTPUT" ]; then
        artifact="$merged"
      else
        mv "$merged" "$src"
        artifact="$src"
      fi
      ;;
  esac
  if [ -n "$OUTPUT" ]; then
    dest="$(resolve_output "$STATICLIB")"
    mkdir -p "$(dirname "$dest")"
    install -m 0644 "$artifact" "$dest"
    echo "==> $dest"
  else
    echo "==> $artifact"
  fi
else
  # cargo names the artifact after the bin target, not the package: the
  # core package's bin is `zio`.
  src="$BIN/$BINARY$EXE"
  if [ -n "$OUTPUT" ]; then
    if [ ! -f "$src" ]; then
      die "missing binary $src"
    fi
    dest="$(resolve_output "$BINARY$EXE")"
    mkdir -p "$(dirname "$dest")"
    # core's cargo artifact and its installed name are both `zio`: a
    # copy onto itself would make `install` fail on the same-file check.
    [ "$src" -ef "$dest" ] || install -m 0755 "$src" "$dest"
    echo "==> $dest"
  else
    echo "==> $src"
  fi
fi
