#!/usr/bin/env bash
set -euo pipefail
# Build the site zioge: an app-kind container carrying the P7-a SSR entry,
# the concepts graph and the static resources. §11.4-1 — the deliverable
# starts with no checkout: only this container, the zio runtime, the
# experiment runner beside it, and the explicit host flags.
#
#   tools/build-site-zioge.sh -o /tmp/p7a-site.zioge
#   ZIO_APP_ENTRY=main zio --app /tmp/p7a-site.zioge \
#     --app-bind 127.0.0.1:8099 --app-root /tmp/p7a-app-root
#
# The runner binary must sit beside the runtime (or ZIO_EXPERIMENT_RUNNER
# must name it): `cargo build -p zio-host --bin zio-experiment-runner`.

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
output="/tmp/p7a-site.zioge"
styles_dir="$(mktemp -d)"
trap 'rm -rf "$styles_dir"' EXIT

while [[ $# -gt 0 ]]; do
  case "$1" in
    -o) output="$2"; shift 2 ;;
    *) printf 'unknown flag %s\n' "$1" >&2; exit 2 ;;
  esac
done

# A minimal stylesheet ships in the container (the SSR links /styles.css).
printf 'body { font-family: system-ui, sans-serif; margin: 2rem; }\n' \
  > "$styles_dir/styles.css"

cd "$root/apps/server"
"$root/target/release/zio-cli" image save main.zio \
  --kind app --entry main --root main \
  -o "$output" \
  --resource "data/concepts-graph.json=$root/apps/site/public/data/concepts-graph.json" \
  --resource "styles.css=$styles_dir/styles.css"

printf 'launch:\n  ZIO_APP_ENTRY=main zio --app %s --app-bind 127.0.0.1:8099 --app-root <dir>\n' \
  "$output"
