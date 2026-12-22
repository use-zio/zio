#!/usr/bin/env bash
set -euo pipefail
# Pack the full site zioge (S2): the P7-a SSR entry plus every static asset
# and content JSON in the container's application-resource region. §11.4-1 —
# the deliverable starts with no checkout and no web-root: pages render from
# the resource region, statics serve from it too (statics--serve reads
# host/resource-bytes before falling back to a host web-root).
#
#   bun scripts/build-assets.mjs          # produce apps/site/dist-zio first
#   apps/site/scripts/build-site-zioge.sh -o /tmp/site.zioge
#   ZIO_APP_ENTRY=main zio --app /tmp/site.zioge \
#     --app-bind 127.0.0.1:8099 --app-root /tmp/app-root
#
# The runner binary must sit beside the runtime (or ZIO_EXPERIMENT_RUNNER
# must name it): `cargo build --release -p zio-lang -p zio-host`.
#
# Resource names are the dist-zio relative paths, verbatim: data/ holds the
# content JSONs (site-content/star-graph/symbols/concepts-graph/map-graph/
# release-latest/site-build-info), _assets/ the bundled JS+CSS, wasm/ the
# playground engine, favicon+brand the shell chrome. Archive name rules
# (langs/core/src/archive.rs) allow all of these — reserved prefixes are
# only snapshot/ and hooks/.

site_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
root="$(cd "$site_root/../.." && pwd)"
output="/tmp/zio-site.zioge"
site_dist="$site_root/dist-zio"
# ZIO_CLI overrides the runtime binary — the Docker pack stage has zio on
# PATH instead of a repo-local target/release.
zio_bin="${ZIO_CLI:-$root/target/release/zio}"

while [[ $# -gt 0 ]]; do
  case "$1" in
    -o) output="$2"; shift 2 ;;
    --site-dist) site_dist="$2"; shift 2 ;;
    *) printf 'unknown flag %s\n' "$1" >&2; exit 2 ;;
  esac
done

# Resolve path arguments before switching to the server source directory.
[[ "$output" = /* ]] || output="$PWD/$output"
[[ "$site_dist" = /* ]] || site_dist="$PWD/$site_dist"
if [[ "$zio_bin" = */* && "$zio_bin" != /* ]]; then
  zio_bin="$PWD/$zio_bin"
fi

# Fail closed before packing: the SSR startup only hard-fails on
# site-content/symbols, so a dist missing star-graph or the wasm would boot
# into a half-dead site. Everything the container needs must be here.
for required in \
  data/site-content.json \
  data/star-graph.json \
  data/symbols.json \
  data/concepts-graph.json \
  data/site-build-info.json \
  wasm/zio.wasm; do
  if [[ ! -f "$site_dist/$required" ]]; then
    printf 'missing %s in site dist %s\n' "$required" "$site_dist" >&2
    exit 1
  fi
done
if [[ ! -d "$site_dist/_assets" ]]; then
  printf 'missing _assets/ in site dist %s\n' "$site_dist" >&2
  exit 1
fi

# One resource per dist file, in stable name order — the archive writer
# stores entries sorted anyway, but stable order keeps the CLI output
# comparable between runs.
resources=()
while IFS= read -r rel; do
  resources+=(--resource "$rel=$site_dist/$rel")
done < <(cd "$site_dist" && find . -type f -print | sed 's|^\./||' | LC_ALL=C sort)

count="${#resources[@]}"
printf 'packing %s dist files as resources\n' "$((count / 2))"

cd "$root/apps/site/server"
"$zio_bin" image save main.zio \
  --kind app --entry main --root main \
  -o "$output" \
  "${resources[@]}"

printf 'packed: %s\n' "$output"
printf 'launch:\n  ZIO_APP_ENTRY=main zio --app %s --app-bind 127.0.0.1:8099 --app-root <dir>\n' \
  "$output"
