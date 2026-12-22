#!/usr/bin/env bash
# M1.8 acceptance (service): run the HTTP server + client app from a
# packaged tree.
#   examples/acceptance/service/run.sh <packaged-tree>
#
# The tree is what `tools/package.sh core -o DIR` stages: DIR/bin/zio and
# DIR/share/zio/libs. The TLS fixtures are test-only input the checkout
# owns; an archive run stages them beside this script, so the unpacked
# tree is self-sufficient, and a checkout run still finds them in the
# repository's fixture directory.
set -euo pipefail

TREE="${1:?usage: run.sh <packaged-tree>}"
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "$HERE/../../.." && pwd)"
ZIO="$TREE/bin/zio"
LIBS="$TREE/share/zio/libs"
FIXTURES="$HERE/tls"
if [ ! -f "$FIXTURES/ca-cert.pem" ]; then
  FIXTURES="$ROOT/contribs/native/host/tests/fixtures/tls"
fi

[ -x "$ZIO" ] || { echo "service: missing executable $ZIO" >&2; exit 1; }
[ -f "$LIBS/std/src/http.zio" ] || { echo "service: missing libraries at $LIBS" >&2; exit 1; }
[ -f "$FIXTURES/ca-cert.pem" ] || { echo "service: missing TLS fixtures at $FIXTURES" >&2; exit 1; }

WORK="$(mktemp -d "${TMPDIR:-/tmp}/zio-accept-service.XXXXXX")"
trap 'rm -rf "$WORK"' EXIT
mkdir -p "$WORK/data/tls" "$WORK/share"
cp "$FIXTURES/ca-cert.pem" "$FIXTURES/leaf-cert.pem" "$FIXTURES/leaf-key.pem" "$WORK/data/tls/"

set +e
ZIO_APP_ENTRY=main "$ZIO" \
  --lib-dir "$LIBS" \
  --app "$HERE/main.zio" \
  --app-root "$WORK" \
  --app-root-dir "$WORK/data" \
  --app-share "$WORK/share" \
  --grant-net 'connect=127.0.0.1:*,listen=127.0.0.1:*,accept=127.0.0.1:*' \
  >"$WORK/stdout" 2>"$WORK/stderr"
status=$?
set -e

cat "$WORK/stdout"
if [ "$status" -ne 0 ]; then
  echo "service: app exited $status" >&2
  cat "$WORK/stderr" >&2
  exit 1
fi

# (a) the buffer echo.
grep -qx 'echo-status: 201' "$WORK/stdout"
grep -qx 'echo-body: hello http' "$WORK/stdout"
# (b) the slow streamed client lost the race to the fast request.
grep -qx 'fast-status: 201' "$WORK/stdout"
grep -qx 'fast-body: quick' "$WORK/stdout"
grep -qx 'slow-answered: true' "$WORK/stdout"
grep -qx 'fast-first: true' "$WORK/stdout"
# (c) the https round trip against the fixture CA.
grep -qx 'tls-status: 200' "$WORK/stdout"
grep -qx 'tls-body: hello' "$WORK/stdout"
# (d) the cancelled parked read closed its socket exactly once and the
# socket refuses a later read.
grep -qx 'cancel-parked: true' "$WORK/stdout"
grep -qx 'closed-once: true' "$WORK/stdout"
grep -qx 'reuse-refused: true' "$WORK/stdout"
grep -qx 'service: done' "$WORK/stdout"

echo "service: PASS"
