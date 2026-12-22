#!/usr/bin/env bash
# M1.8 acceptance (cli-tool): run the multi-module app from a packaged tree.
#   examples/acceptance/cli-tool/run.sh <packaged-tree>
#
# The tree is what `tools/package.sh core -o DIR` stages: DIR/bin/zio and
# DIR/share/zio/libs. Nothing else from the checkout is used at run time.
set -euo pipefail

TREE="$(realpath "${1:?usage: run.sh <packaged-tree> [delivery-directory]}")"
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ZIO="$TREE/bin/zio"
LIBS="$TREE/share/zio/libs"

[ -x "$ZIO" ] || { echo "cli-tool: missing executable $ZIO" >&2; exit 1; }
[ -f "$LIBS/std/src/io.zio" ] || { echo "cli-tool: missing libraries at $LIBS" >&2; exit 1; }

WORK="$(mktemp -d "${TMPDIR:-/tmp}/zio-accept-cli.XXXXXX")"
trap 'rm -rf "$WORK"' EXIT
PROJECT="$WORK/project"
DELIVERY="${2:-$WORK/delivery}"
mkdir "$DELIVERY"
mkdir -p "$PROJECT" "$WORK/data/locked" "$WORK/share" "$WORK/pack/zio/accept"
DELIVERY="$(realpath "$DELIVERY")"
export HOME="$WORK/home" ZIO_HOME="$WORK/home/zio" ZIO_REGISTRY="$WORK/registry"
unset ZIO_PATH
mkdir -p "$HOME" "$ZIO_REGISTRY"
cp -r "$HERE/main.zio" "$HERE/acc" "$PROJECT/"
printf 'keep-bytes' > "$WORK/data/locked/keep.txt"
dd if=/dev/zero of="$PROJECT/payload.bin" bs=1048576 count=1 status=none

# Publish the formatter to a private registry, then take the registry away.
cd "$WORK"
echo '{:name "zio/accept" :version "1.0.0" :edition 1 :capabilities [] :description "count formatter"}' > pack/PACK.zio
cat > pack/zio/accept/util.zio <<'ZIO'
(module zio/accept/util (export [report]))
(defun report (result) (str (get result :bytes) " bytes in " (get result :chunks) " chunks"))
ZIO
"$ZIO" pkg pack pack -o registry/accept.tar.gz
sha=$(sha256sum registry/accept.tar.gz | cut -d' ' -f1)
cat > registry/packs.zio <<INDEX
{:schema 1 :packs {:zio/accept {:description "count formatter" :versions
 {"1.0.0" {:universal {:archive "accept.tar.gz" :sha256 "$sha"}}}}}}
INDEX
echo '{:schema 1 :name "demo/cli" :deps {:zio/accept "^1.0"}}' > project/zio.pkg
(cd project && "$ZIO" pkg install)
mv registry disconnected
cp project/zio.lock original.lock

app=("$ZIO" --lib-dir "$LIBS" --app "$PROJECT/main.zio" --app-root "$PROJECT"
     --app-root-dir "$WORK/data" --app-share "$WORK/share")
build=("$ZIO" build "$PROJECT/main.zio" --target native --module "std/io=$LIBS/std/src/io.zio"
       --module "std/proc=$LIBS/std/src/proc.zio" -o "$DELIVERY/count")
export ZIO_APP_ENTRY=main
refuse() {
  local reason=$1
  shift
  if "$@" > unexpected.out 2> refusal.err || [ -s unexpected.out ] || ! grep -Ei "$reason" refusal.err; then
    cat unexpected.out refusal.err >&2
    exit 1
  fi
}
reject_graph() {
  refuse "$1" "${app[@]}"
  refuse "$1" "${build[@]}"
  test ! -e "$DELIVERY/count"
}
mv project/zio.lock saved.lock
reject_graph 'zio.lock.*missing'
mv saved.lock project/zio.lock
mv "$ZIO_HOME" cache
reject_graph 'not in the cache'
mv cache "$ZIO_HOME"
sed "s/$sha/$(printf '%064d' 0)/" original.lock > project/zio.lock
reject_graph "archive $sha, lock pins 0{64}"
cp original.lock project/zio.lock

unshare --user --map-root-user --net bash -ec '
  cd project
  "$1" pkg install --offline --frozen
  "$1" pkg verify --offline
  cd ..
  shift
  "$@"
' bash "$ZIO" "${build[@]}"
cmp original.lock project/zio.lock
status=0
"${app[@]}" > stdout 2> stderr || status=$?
cat "$WORK/stdout"
if [ "$status" -ne 0 ]; then
  echo "cli-tool: app exited $status" >&2
  cat "$WORK/stderr" >&2
  exit 1
fi

printf '9 bytes in 3 chunks\n:stream-closed\n' > "$DELIVERY/expected"
head -n 2 stdout | cmp - "$DELIVERY/expected"
grep -qx '1048576 bytes in 16 chunks' stdout
grep -qx 'cancel-before: true' stdout
grep -qx 'cancel-after: true' stdout
printf old | cmp - data/before.txt
printf 'complete replacement' | cmp - data/after.txt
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

# Drop the project and package cache before starting the sealed executable.
rm -rf "$PROJECT" "$WORK/home" pack disconnected
(cd "$DELIVERY" && env -i ./count > "$WORK/actual" && cmp expected "$WORK/actual")

echo "cli-tool: PASS"
