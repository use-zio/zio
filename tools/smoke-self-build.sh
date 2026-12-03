#!/usr/bin/env bash
set -euo pipefail
root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
out="$(mktemp -d "${TMPDIR:-/tmp}/zio-self-build.XXXXXX")"
trap 'rm -rf -- "$out"' EXIT
cd "$root"
cargo run -p zio-cli -- self-build --verify --out-dir "$out"
cmp "$out/stage-1.json" "$out/stage-2.json"
cmp "$out/stage-2.json" "$out/stage-3.json"
printf 'Portable compiler stages are byte-identical.\n'
for stage in 1 2 3; do
  path="$out/stage-${stage}.json"
  bytes="$(wc -c < "$path" | tr -d ' ')"
  sha="$(sha256sum "$path" | awk '{ print $1 }')"
  printf 'stage-%s bytes=%s sha256=%s\n' "$stage" "$bytes" "$sha"
done
