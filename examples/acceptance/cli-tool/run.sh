#!/usr/bin/env bash
# M1.8 acceptance (cli-tool): run the multi-module app from a packaged tree.
#   examples/acceptance/cli-tool/run.sh <packaged-tree>
#
# The tree is what `tools/package.sh core -o DIR` stages: DIR/bin/zio and
# DIR/share/zio/libs. Nothing else from the checkout is used at run time.
set -euo pipefail

TREE="${1:?usage: run.sh <packaged-tree>}"
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ZIO="$TREE/bin/zio"
LIBS="$TREE/share/zio/libs"

[ -x "$ZIO" ] || { echo "cli-tool: missing executable $ZIO" >&2; exit 1; }
[ -f "$LIBS/zio/io.zio" ] || { echo "cli-tool: missing libraries at $LIBS" >&2; exit 1; }

WORK="$(mktemp -d "${TMPDIR:-/tmp}/zio-accept-cli.XXXXXX")"
trap 'rm -rf "$WORK"' EXIT
mkdir -p "$WORK/data/locked" "$WORK/share"
printf 'keep-bytes' > "$WORK/data/locked/keep.txt"
# 1 MiB, byte for byte, so the chunk count is a real number.
dd if=/dev/zero of="$WORK/payload.bin" bs=1048576 count=1 status=none

set +e
ZIO_APP_ENTRY=main "$ZIO" \
  --lib-dir "$LIBS" \
  --app "$HERE/main.zio" \
  --app-root "$WORK" \
  --app-root-dir "$WORK/data" \
  --app-share "$WORK/share" \
  >"$WORK/stdout" 2>"$WORK/stderr"
status=$?
set -e

cat "$WORK/stdout"
if [ "$status" -ne 0 ]; then
  echo "cli-tool: app exited $status" >&2
  cat "$WORK/stderr" >&2
  exit 1
fi

grep -qx 'count-bytes: 1048576' "$WORK/stdout"
grep -qx 'count-chunks: 16' "$WORK/stdout"
grep -qx 'echo-bytes: 34' "$WORK/stdout"
grep -qx 'echo-match: true' "$WORK/stdout"
grep -qx 'echo-code: 0' "$WORK/stdout"
grep -qx 'atomic-failed: true' "$WORK/stdout"

# The pre-existing bytes under the directory target survive.
[ -f "$WORK/data/locked/keep.txt" ]
[ "$(cat "$WORK/data/locked/keep.txt")" = "keep-bytes" ]
# The atomic temporary never survives a failed commit.
if ls -a "$WORK/data" | grep -q 'zio-atomic-'; then
  echo "cli-tool: atomic temporary file left behind" >&2
  ls -a "$WORK/data" >&2
  exit 1
fi

echo "cli-tool: PASS"
