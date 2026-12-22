#!/usr/bin/env bash
# M1.8 acceptance (interop): a real C library behind a supervised child, and
# the same portable Zio artifact loaded through the versioned C host ABI.
#   examples/acceptance/interop/run.sh <core-tree> <c-embed-tree>
#
# Trees are what tools/package.sh stages:
#   tools/package.sh core    -o DIR  -> DIR/bin/zio, DIR/share/zio/libs
#   tools/package.sh c-embed -o DIR  -> DIR/include/zio.h, DIR/lib/libzio_embed.a
# Nothing else from the checkout is used at run time: the module source
# and the C program come from the archives themselves.
set -euo pipefail

CORE="${1:?usage: run.sh <core-tree> <c-embed-tree>}"
CEMBED="${2:?usage: run.sh <core-tree> <c-embed-tree>}"
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ZIO="$CORE/bin/zio"
LIBS="$CORE/share/zio/libs"

[ -x "$ZIO" ] || { echo "interop: missing executable $ZIO" >&2; exit 1; }
[ -f "$LIBS/std/src/io.zio" ] || { echo "interop: missing libraries at $LIBS" >&2; exit 1; }
[ -f "$CEMBED/include/zio.h" ] || { echo "interop: missing header" >&2; exit 1; }
[ -f "$CEMBED/lib/libzio_embed.a" ] || { echo "interop: missing library" >&2; exit 1; }

# The C compiler must match the SDK's target: a musl SDK links with
# musl-gcc, and glibc's cc cannot link a musl-built static library.
CC_BIN="${CC:-cc}"
if [ -z "${CC:-}" ] && [ -f "$CEMBED/manifest.json" ]; then
  target="$(sed -n 's/.*"target"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' \
    "$CEMBED/manifest.json" | head -n 1)"
  case "$target" in
    *-musl)
      CC_BIN=musl-gcc
      command -v musl-gcc >/dev/null 2>&1 \
        || { echo "interop: the SDK targets musl but musl-gcc is missing" >&2; exit 1; }
      ;;
  esac
fi

WORK="$(mktemp -d "${TMPDIR:-/tmp}/zio-accept-interop.XXXXXX")"
trap 'rm -rf "$WORK"' EXIT
mkdir -p "$WORK/data" "$WORK/share" "$WORK/bin"

# 1. The real C library, built as a standalone executable.
"$CC_BIN" -O2 -Wall -Wextra -o "$WORK/bin/zlib-helper" "$HERE/zlib-helper.c" -lz

# The app mounts this HOST directory read-only at /helper; the path is data,
# not configuration, so it travels through the granted data root.
printf '%s' "$WORK/bin" > "$WORK/data/helper-path"

# 2. The Zio app talks to it through the jail (process grant, byte pipes).
ZIO_APP_ENTRY=main "$ZIO" \
  --lib-dir "$LIBS" \
  --app "$HERE/app.zio" \
  --app-root "$WORK" \
  --app-root-dir "$WORK/data" \
  --app-share "$WORK/share" \
  >"$WORK/app.out" 2>"$WORK/app.err"
cat "$WORK/app.out"
grep -qx 'restored: 65536' "$WORK/app.out"
grep -qx 'roundtrip: true' "$WORK/app.out"
grep -qx 'interop: done' "$WORK/app.out"

# 3. The same portable artifact, loaded through the C host ABI. The
#    header and the static library come from the SDK archive; the host
#    program is the language archive's own C example (the BigInt, byte
#    round-trip and callback assertions live there), and the module
#    source is the SDK archive's example. A consumer that downloaded
#    only the SDK compiles, links and runs from it alone.
"$ZIO" compile "$CEMBED/examples/demo.zio" -o "$WORK/demo.zioc"
"$CC_BIN" -std=c11 -Wall -Wextra -I "$CEMBED/include" \
  "$CORE/share/zio/examples/c-embed/main.c" "$CEMBED/lib/libzio_embed.a" \
  -lpthread -ldl -lm -o "$WORK/embed-demo"
"$WORK/embed-demo" "$WORK/demo.zioc" >"$WORK/c.out" 2>"$WORK/c.err"
tail -n 3 "$WORK/c.out"
grep -qx 'PASS' "$WORK/c.out"

echo "interop: PASS"
