#!/usr/bin/env bash
# Compile, link and run the external C host probe against an unpacked
# zio-c-embed SDK tree.
#
#   tools/c-embed-probe.sh <sdk-tree> <artifact.zioc>
#
# <sdk-tree> is a directory holding `include/zio.h`, the static library
# (`lib/libzio_embed.a`, `lib/zio_embed.lib`) and `examples/host.c` — the
# contents of a released `zio-c-embed` archive. The probe compiles
# against THAT header, links THAT library and builds THAT program
# source; no other include or library path is added, so a green run
# proves the archive alone carries a usable SDK. A tree without
# `examples/host.c` is not a usable SDK and the run fails.
#
# <artifact.zioc> is a portable module the host loads and calls.
#
# The C compiler is the host platform's: cc on Unix, MSVC cl on Windows.
# The probe therefore matches the SDK archive's target — a cross-target
# mix would link a library the host cannot load.
set -euo pipefail

die() {
  echo "c-embed-probe: $*" >&2
  exit 2
}

SDK="${1:-}"
ARTIFACT="${2:-}"
[ -n "$SDK" ] && [ -n "$ARTIFACT" ] \
  || die "usage: c-embed-probe.sh <sdk-tree> <artifact.zioc>"
[ -f "$SDK/include/zio.h" ] || die "missing $SDK/include/zio.h"
[ -f "$ARTIFACT" ] || die "missing artifact $ARTIFACT"

if [ -f "$SDK/lib/libzio_embed.a" ]; then
  LIB="$SDK/lib/libzio_embed.a"
elif [ -f "$SDK/lib/zio_embed.lib" ]; then
  LIB="$SDK/lib/zio_embed.lib"
else
  die "no static library under $SDK/lib"
fi

# The host program is part of the SDK archive. There is no fallback to
# the checkout: a tree without it is not a usable SDK and must fail.
SOURCE="$SDK/examples/host.c"
[ -f "$SOURCE" ] || die "missing host program $SOURCE"

WORK="$(mktemp -d "${TMPDIR:-/tmp}/zio-c-embed-probe.XXXXXX")"
trap 'rm -rf "$WORK"' EXIT

if [ "${OS:-}" = "Windows_NT" ]; then
  # MSVC: the Rust static library is an MSVC import library, so the host
  # is built with the same toolchain inside a Developer Command Prompt.
  vcvars=""
  vswhere="/c/Program Files (x86)/Microsoft Visual Studio/Installer/vswhere.exe"
  if [ -x "$vswhere" ]; then
    vs_install="$("$vswhere" -latest -products '*' -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath | tr -d '\r')"
    if [ -n "$vs_install" ]; then
      candidate="$(cygpath -u "$vs_install")/VC/Auxiliary/Build/vcvars64.bat"
      [ -f "$candidate" ] && vcvars="$candidate"
    fi
  fi
  if [ -z "$vcvars" ]; then
    for base in "/c/Program Files/Microsoft Visual Studio/2022" \
                "/c/Program Files/Microsoft Visual Studio/2019" \
                "/c/Program Files (x86)/Microsoft Visual Studio/2022"; do
      for edition in Enterprise Professional Community BuildTools; do
        candidate="$base/$edition/VC/Auxiliary/Build/vcvars64.bat"
        if [ -f "$candidate" ]; then
          vcvars="$candidate"
          break 2
        fi
      done
    done
  fi
  [ -n "$vcvars" ] || die "no vcvars64.bat found"

  vcvars_win="$(cygpath -w "$vcvars")"
  cat > "$WORK/build.bat" <<BAT
@echo off
call "$vcvars_win" >nul || exit /b 1
cl /nologo /std:c11 /MD /I "$(cygpath -w "$SDK/include")" "$(cygpath -w "$SOURCE")" "$(cygpath -w "$LIB")" /Fe:"$(cygpath -w "$WORK/embed-host-probe.exe")" advapi32.lib bcrypt.lib ntdll.lib userenv.lib ws2_32.lib
BAT
  cmd //c "$(cygpath -w "$WORK/build.bat")"
  "$WORK/embed-host-probe.exe" "$ARTIFACT"
  exit $?
fi
# The compiler must match the SDK's own target: a musl SDK links with
# musl-gcc, and glibc's cc cannot link a musl-built static library.
CC_BIN="${CC:-cc}"
if [ -z "${CC:-}" ] && [ -f "$SDK/manifest.json" ]; then
  target="$(sed -n 's/.*"target"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' \
    "$SDK/manifest.json" | head -n 1)"
  case "$target" in
    *-musl)
      CC_BIN=musl-gcc
      command -v musl-gcc >/dev/null 2>&1 || die "the SDK targets musl but musl-gcc is missing"
      ;;
  esac
fi
if [ "$(uname -s)" = "Darwin" ]; then
  # libdl is part of libSystem on macOS and absent as a separate library.
  "$CC_BIN" -std=c11 -Wall -Wextra \
    -I "$SDK/include" \
    "$SOURCE" \
    "$LIB" \
    -lpthread -lm \
    -o "$WORK/embed-host-probe"
else
  "$CC_BIN" -std=c11 -Wall -Wextra \
    -I "$SDK/include" \
    "$SOURCE" \
    "$LIB" \
    -lpthread -ldl -lm \
    -o "$WORK/embed-host-probe"
fi
"$WORK/embed-host-probe" "$ARTIFACT"
