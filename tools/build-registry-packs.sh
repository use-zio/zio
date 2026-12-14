#!/usr/bin/env bash
set -euo pipefail
# ── Build the official registry packs locally (P03/C12 slice) ────
# Stage zio/rill, zio/numa and (optionally) zio/mcp into a temporary
# tree, run the real `zio pkg pack`, and emit a SOURCE-LESS local
# index next to the archives so installs work fully offline:
#
#   ZIO_REGISTRY=<out>/registry zio pkg add zio/rill
#
# The index deliberately carries no :source: a local Dir registry
# serves archives from the index's own directory
# (langs/cli/src/pkg.rs registry_source), and any :source — including
# a not-yet-published release URL — would override that. Release-URL
# generation is a later slice, wired only after real release assets
# exist (never fabricate a SHA or claim a published tag).
#
# Archive names keep the pack- prefix. Do NOT point this output at
# the native dist/ tree: release-info first_archive globs dist/*
# lexicographically and pack-*.tar.gz would win over zio-<version>-<target>*
# without a manifest.json. Native dist archives are integrated
# separately.
#
# Usage:
#   tools/build-registry-packs.sh -o OUT_DIR [--cli ZIO_BIN]
#       [--rill-version V] [--numa-version V] [--mcp-version V]
#       [--mcp-target TRIPLE --mcp-bin PATH]... [--smoke-install]
#
#   --mcp-target/--mcp-bin come in pairs, one pair per mcp binary
#   build (use the release-matrix triples for CI). Without a pair,
#   zio/mcp is left out of the index and reported as such. For
#   --smoke-install with mcp, provide the HOST triple so
#   targets[<current>] resolves locally.
#
# Smoke-install (--smoke-install) uses a temporary project and ZIO_HOME.
# It installs the local packs, repeats `pkg install --offline --frozen`
# with an unavailable registry, runs installed Rill and Numa modules,
# and checks `zio mcp` initialization when given a host binary.
# The index and every artifact's SHA-256 are checked on each build.
#
# Everything lands under OUT_DIR/registry: packs.zio + pack-*.tar.gz.
# The repository's own registry/packs.zio is never touched.

OUT=""
CLI=""
RILL_V="0.5.0"
NUMA_V="0.5.0"
MCP_V="0.5.0"
SMOKE=0
MCP_TARGETS=()
MCP_BINS=()

while [ $# -gt 0 ]; do
  case "$1" in
    -o|--out) OUT="${2:?}"; shift 2 ;;
    --cli) CLI="${2:?}"; shift 2 ;;
    --rill-version) RILL_V="${2:?}"; shift 2 ;;
    --numa-version) NUMA_V="${2:?}"; shift 2 ;;
    --mcp-version) MCP_V="${2:?}"; shift 2 ;;
    --mcp-target) MCP_TARGETS+=("${2:?}"); shift 2 ;;
    --mcp-bin) MCP_BINS+=("${2:?}"); shift 2 ;;
    --smoke-install) SMOKE=1; shift ;;
    -h|--help) sed -n '2,40p' "$0"; exit 0 ;;
    *) echo "build-registry-packs: unknown argument: $1" >&2; exit 2 ;;
  esac
done

[ -n "$OUT" ] || { echo "build-registry-packs: -o OUT_DIR is required" >&2; exit 2; }
target_count=0
bin_count=0
[ -z "${MCP_TARGETS[0]:-}" ] || target_count="${#MCP_TARGETS[@]}"
[ -z "${MCP_BINS[0]:-}" ] || bin_count="${#MCP_BINS[@]}"
if [ "$target_count" -ne "$bin_count" ]; then
  echo "build-registry-packs: --mcp-target and --mcp-bin must come in pairs" >&2
  exit 2
fi

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
case "$OUT" in
  /*) ;;
  *) OUT="$PWD/$OUT" ;;
esac
if [ -n "$CLI" ]; then
  case "$CLI" in
    /*) ;;
    *) CLI="$PWD/$CLI" ;;
  esac
fi
for ((i = 0; i < bin_count; i++)); do
  case "${MCP_BINS[$i]}" in
    /*) ;;
    *) MCP_BINS[$i]="$PWD/${MCP_BINS[$i]}" ;;
  esac
done
cd "$ROOT"

if [ -z "$CLI" ]; then
  for candidate in target/debug/zio target/release/zio; do
    if [ -x "$candidate" ]; then CLI="$candidate"; break; fi
  done
  [ -n "$CLI" ] || CLI="$(command -v zio || true)"
fi
# ── input validation BEFORE any interpolation into names/keys ─────
semver_re='^[0-9]+\.[0-9]+\.[0-9]+$'
for v in "$RILL_V" "$NUMA_V" "$MCP_V"; do
  [[ "$v" =~ $semver_re ]] \
    || { echo "build-registry-packs: malformed version '$v' (expected X.Y.Z)" >&2; exit 2; }
done
triple_re='^([a-z0-9_]+-){2,}[a-z0-9_]+$'
for ((i = 0; i < target_count; i++)); do
  t="${MCP_TARGETS[$i]}"
  [[ "$t" =~ $triple_re ]] \
    || { echo "build-registry-packs: malformed target triple '$t'" >&2; exit 2; }
done
if [ "$target_count" -gt 1 ]; then
  # reject duplicate targets before interpolation into archive names
  if [ -n "$(printf '%s\n' "${MCP_TARGETS[@]}" | sort | uniq -d)" ]; then
    echo "build-registry-packs: duplicate --mcp-target values" >&2
    exit 2
  fi
fi

[ -n "$CLI" ] || { echo "build-registry-packs: no zio CLI found (use --cli)" >&2; exit 2; }
# Subshells cd elsewhere; a relative CLI path would break. Anchor it.
case "$CLI" in
  /*) ;;
  *) CLI="$(cd "$(dirname "$CLI")" && pwd)/$(basename "$CLI")" ;;
esac

STAGING="$(mktemp -d "${TMPDIR:-/tmp}/zio-packs-staging.XXXXXX")"
trap 'rm -rf "$STAGING"' EXIT

mkdir -p "$OUT/registry"
# ── SHA-256 gate: recompute every archive against the index ───────
# C12 requires the gate to check real files, not just index shapes.
sha_of() { sha256sum "$1" | awk '{print $1}'; }
case "$(uname -s)" in
  Darwin)
    # macOS has no sha256sum; shasum -a 256 is the standard fallback.
    sha_of() { shasum -a 256 "$1" | awk '{print $1}'; } ;;
esac

# pack_one NAME SHORT VERSION [EXTRA_KEY_LINE] — stages a single-literal
# PACK.zio; EXTRA_KEY_LINE goes inside the map (e.g. :bin for mcp).
pack_one() {
  local name="$1" short="$2" ver="$3" extra="${4:-}"
  local dir="$STAGING/$short"
  mkdir -p "$dir"
  {
    cat <<EOF
{:name "$name"
 :version "$ver"
 :capabilities []
 :description "Official zio/$short pack"
EOF
    [ -n "$extra" ] && printf '%s\n' "$extra"
    printf '}\n'
  } > "$dir/PACK.zio"
}
# ── staged module headers: installed-path names (ADR-098) ──────────
# `pkg pack` copies sources verbatim, but a module file's header name and
# its intra-package require paths must name the installed layout: the
# source tree serves local names (`--lib-dir libs` → `rill/cli`,
# `numa/vector`), while an installed pack root is
# `packs/zio/<short>/<version>` and its modules live at `zio/<short>/…`.
# Only the FIRST form's `(module …)` header (leading blank lines and `;;`
# comments skipped) and `[path …` specs INSIDE a `(require …)` clause are
# rewritten — comments, strings and data files (PACK.zio) stay untouched.
# A staged module with no leading literal header is a packaging FAILURE:
# the installer could not import what the pack claims to ship.
retarget_pack_headers() { # <pack-root>
  local root="$1" i j file rel map tmp
  local -a files=() names=()
  while IFS= read -r -d '' file; do
    rel="${file#"$root"/}"
    rel="${rel%.zio}"
    files+=("$file")
    names+=("$rel")
  done < <(find "$root" -type f -name '*.zio' ! -name 'PACK.zio' -print0)
  for i in "${!files[@]}"; do
    file="${files[$i]}"
    rel="${names[$i]}"
    map=""
    for j in "${!files[@]}"; do
      [ "$j" = "$i" ] && continue
      map="${map}${map:+,}${names[$j]#zio/}=${names[$j]}"
    done
    tmp="$file.retarget"
    # The names ride the environment: a `/`-path spliced into the program
    # text would terminate a substitution delimiter.
    if REL="$rel" MAP="$map" perl -0pe '
      my @map = map { [split /=/, $_, 2] } grep { length } split /,/ => ($ENV{MAP} // "");
      my @l = split /(?<=\n)/, $_;
      my $k = 0;
      $k++ while $k < @l && $l[$k] =~ /^\s*(?:;.*)?$/;
      exit 1 if $k >= @l;
      exit 1 unless $l[$k] =~ s!^\s*\(module\s+[^\s()]+!(module $ENV{REL}!;
      $_ = join "", @l;
      for my $pair (@map) {
        my ($from, $to) = @$pair;
        s{(\(require\b[^()]*\))}{
          my $c = $1;
          $c =~ s!(\[\s*)\Q$from\E(?=[[:space:]:)\]])!$1$to!g;
          $c
        }ge;
      }
    ' "$file" > "$tmp"; then
      mv "$tmp" "$file"
    else
      rm -f "$tmp"
      echo "build-registry-packs: $rel has no leading literal (module …) header; refusing to pack a module the installer cannot import" >&2
      return 1
    fi
  done
}

# ── zio/rill — universal source pack ─────────────────────────────
pack_one "zio/rill" rill "$RILL_V"
mkdir -p "$STAGING/rill/zio/rill"
cp libs/rill/cli.zio "$STAGING/rill/zio/rill/cli.zio"
retarget_pack_headers "$STAGING/rill" || exit 1
RILL_ARCHIVE="pack-rill-$RILL_V.tar.gz"
"$CLI" pkg pack "$STAGING/rill" -o "$OUT/registry/$RILL_ARCHIVE"
RILL_SHA="$(sha_of "$OUT/registry/$RILL_ARCHIVE")"

# ── zio/numa — universal source pack ─────────────────────────────
pack_one "zio/numa" numa "$NUMA_V"
mkdir -p "$STAGING/numa/zio/numa"
cp libs/numa/numeric.zio libs/numa/vector.zio libs/numa/tensor.zio \
  "$STAGING/numa/zio/numa/"
retarget_pack_headers "$STAGING/numa" || exit 1
NUMA_ARCHIVE="pack-numa-$NUMA_V.tar.gz"
"$CLI" pkg pack "$STAGING/numa" -o "$OUT/registry/$NUMA_ARCHIVE"
NUMA_SHA="$(sha_of "$OUT/registry/$NUMA_ARCHIVE")"

# ── zio/mcp — per-target binary pack (only when a pair is given) ──
MCP_INDEX=""
if [ "$target_count" -gt 0 ]; then
  pack_one "zio/mcp" mcp "$MCP_V" ':bin "bin/zio-mcp"'
  MCP_INDEX=""
  for i in "${!MCP_TARGETS[@]}"; do
    triple="${MCP_TARGETS[$i]}"
    bin="${MCP_BINS[$i]}"
    [ -f "$bin" ] || { echo "build-registry-packs: mcp binary not found: $bin" >&2; exit 2; }
    [ -x "$bin" ] || { echo "build-registry-packs: mcp binary not executable: $bin" >&2; exit 2; }
    mkdir -p "$STAGING/mcp/bin"
    cp "$bin" "$STAGING/mcp/bin/zio-mcp"
    chmod +x "$STAGING/mcp/bin/zio-mcp"
    archive="pack-mcp-$MCP_V-$triple.tar.gz"
    "$CLI" pkg pack "$STAGING/mcp" -o "$OUT/registry/$archive"
    sha="$(sha_of "$OUT/registry/$archive")"
    entry="{:archive \"$archive\" :sha256 \"$sha\"}"
    # Triple keys are STRINGS: pkg.rs read_data accepts keyword/string
    # map keys only, and a rust triple is not a keyword-safe symbol.
    if [ -z "$MCP_INDEX" ]; then
      MCP_INDEX="\"$triple\" $entry"
    else
      MCP_INDEX="$MCP_INDEX
                    \"$triple\" $entry"
    fi
    rm -f "$STAGING/mcp/bin/zio-mcp"
  done
fi

# ── source-less local index (zio data, string keys for full names) ─
{
  printf '{:schema 1\n'
  printf ' :packs {"zio/rill" {:versions {"%s" {:universal {:archive "%s" :sha256 "%s"}}}}\n' \
    "$RILL_V" "$RILL_ARCHIVE" "$RILL_SHA"
  printf '         "zio/numa" {:versions {"%s" {:universal {:archive "%s" :sha256 "%s"}}}}\n' \
    "$NUMA_V" "$NUMA_ARCHIVE" "$NUMA_SHA"
  if [ -n "$MCP_INDEX" ]; then
    printf '         "zio/mcp" {:versions {"%s" {:targets {%s}}}}}}\n' \
      "$MCP_V" "$MCP_INDEX"
  else
    printf '}}\n'
    echo "build-registry-packs: note: no --mcp-target/--mcp-bin given; zio/mcp left out of the index" >&2
  fi
} > "$OUT/registry/packs.zio"

# ── the generated index is a release index, never an author template:
#    :template true exempts an empty index from C12, so it must not
#    survive into anything we build ──────────────────────────────────
if grep -q ':template' "$OUT/registry/packs.zio"; then
  echo "build-registry-packs: generated index carries :template; refusing to publish an author template" >&2
  exit 1
fi

# ── validate with the repo validator (runs from OUT, which holds
#    registry/packs.zio — the validator's path is CWD-relative) ─────
( cd "$OUT" && "$CLI" "$ROOT/tools/zio/pkg-registry.zio" )

# ── SHA-256 gate: recompute every archive against the index ───────
# C12 requires the gate to check real files, not just index shapes.
verify_index_shas() {
  local dir="$1" archive="" sha="" actual="" expected=0 found=0
  # One archive+sha pair per universal/targets entry; comments and the
  # wrapper keys stay untouched because the grep pattern is exact.
  while IFS=$'\t' read -r archive sha; do
    [ -n "$archive" ] || continue
    [ -n "$sha" ] || { echo "sha gate: pair without sha for $archive" >&2; return 1; }
    found=$((found + 1))
    [ -f "$dir/$archive" ] || { echo "sha gate: missing archive file: $archive" >&2; return 1; }
    actual="$(sha_of "$dir/$archive")"
    [ "$actual" = "$sha" ] || { echo "sha gate: $archive index=$sha actual=$actual" >&2; return 1; }
  done < <(grep -o '"[^"]*\.tar\.gz" :sha256 "[0-9a-f]\{64\}"' "$dir/packs.zio" \
             | awk -F '"' 'BEGIN { OFS = "\t" } { print $2, $4 }')
  # Zero matches means the extraction pattern and index layout drifted
  # apart — fail the gate instead of passing vacuously.
  expected="$(grep -c ':archive "' "$dir/packs.zio")"
  [ "$expected" -ge 1 ] || { echo "sha gate: index has no archive entries" >&2; return 1; }
  [ "$found" -eq "$expected" ] \
    || { echo "sha gate: extracted $found pairs but index declares $expected" >&2; return 1; }
  echo "sha gate: all $found archive files match their indexed SHA-256"
}
verify_index_shas "$OUT/registry"

# ── optional offline smoke: real adds, frozen reinstall, real proxy ─
if [ "$SMOKE" -eq 1 ]; then
  SMOKE_DIR="$(mktemp -d "${TMPDIR:-/tmp}/zio-packs-smoke.XXXXXX")"
  trap 'rm -rf "$STAGING" "$SMOKE_DIR"' EXIT   # fresh cleanup even on failure
  proj="$SMOKE_DIR/proj"
  home="$SMOKE_DIR/home"                       # ZIO_HOME = packs_dir root
  mkdir -p "$proj" "$home"
  cat > "$proj/zio.pkg" <<EOF
{:schema 1 :name "smoke"}
EOF
  run_pkg() { ( cd "$proj" && env -u ZIO_PATH ZIO_HOME="$home" "$@" ); }
  run_pkg ZIO_REGISTRY="$OUT/registry" "$CLI" pkg add "zio/rill@$RILL_V" >/dev/null
  run_pkg ZIO_REGISTRY="$OUT/registry" "$CLI" pkg add "zio/numa@$NUMA_V" >/dev/null
  [ -f "$home/packs/zio/rill/$RILL_V/zio/rill/cli.zio" ] \
    || { echo "smoke: rill pack tree missing under ZIO_HOME/packs" >&2; exit 1; }

  mcp_added=0
  if [ -n "$MCP_INDEX" ]; then
    host_triple="$(uname -m)-unknown-linux-gnu"
    case "$(uname -s)" in Darwin) host_triple="$(uname -m)-apple-darwin" ;; esac
    if printf '%s' "$MCP_INDEX" | grep -q "$host_triple"; then
      run_pkg ZIO_REGISTRY="$OUT/registry" "$CLI" pkg add "zio/mcp@$MCP_V" >/dev/null
      mcp_added=1
    else
      echo "smoke: skipping mcp (host triple $host_triple not among provided targets)"
    fi
  fi

  # Reinstall purely from cache with the lock frozen: the registry is
  # removed from resolution (dead path) and downloads are forbidden.
  run_pkg ZIO_REGISTRY="$SMOKE_DIR/no-such-registry" \
    "$CLI" pkg install --offline --frozen >/dev/null \
    || { echo "smoke: pkg install --offline --frozen failed with a dead registry" >&2; exit 1; }

  # Real modules from the installed pack roots, through the public
  # require surface (exports only): rill's CLI spec count and a real
  # numa-sum over finite values.
  cat > "$proj/app.zio" <<'EOF'
(require [zio/rill/cli :refer [rill-grove-spec]])
(require [zio/numa/numeric :refer [numa-sum]])
(prn (count (get rill-grove-spec :command-order)))
(prn :numa-sum (numa-sum [1.5 2.5 28.0]))
EOF
  out="$( run_pkg ZIO_REGISTRY="$OUT/registry" "$CLI" app.zio )"
  echo "$out"
  echo "$out" | grep -q "^11$" \
    || { echo "smoke: rill-grove-spec command count != 11" >&2; exit 1; }
  echo "$out" | grep -q ":numa-sum 32" \
    || { echo "smoke: numa-sum wrong (expected :numa-sum 32)" >&2; exit 1; }

  if [ "$mcp_added" -eq 1 ]; then
    # Real proxy entry (langs/cli/src/main.rs `zio mcp`): resolves the
    # namespaced lock entry and execs the pack's bin. Strict JSON +
    # subprocess timeout via python3 (macOS has no timeout(1)).
    python3 - "$CLI" "$proj" "$home" <<'PY' \
      || { echo "smoke: zio mcp proxy handshake failed" >&2; exit 1; }
import json, os, subprocess, sys
cli, proj, home = sys.argv[1], sys.argv[2], sys.argv[3]
env = {k: v for k, v in os.environ.items()
       if k not in ("ZIO_PATH", "ZIO_REGISTRY")}
env["ZIO_HOME"] = home
line = json.dumps({"jsonrpc": "2.0", "id": 1, "method": "initialize",
                   "params": {"protocolVersion": "2025-06-18",
                              "capabilities": {},
                              "clientInfo": {"name": "smoke", "version": "0"}}})
p = subprocess.run([cli, "mcp"], cwd=proj, env=env, input=line + "\n",
                   capture_output=True, text=True, timeout=15)
p.check_returncode()
reply = json.loads(p.stdout.strip().splitlines()[0])
assert reply.get("id") == 1, reply
pv = reply.get("result", {}).get("protocolVersion")
assert pv == "2025-06-18", f"protocolVersion mismatch: {pv}"
print("smoke: zio mcp proxy initialize ok (protocolVersion 2025-06-18)")
PY
  fi
  echo "smoke: ok"
fi

echo "build-registry-packs: index  $OUT/registry/packs.zio"
echo "build-registry-packs: rill   $RILL_ARCHIVE  $RILL_SHA"
echo "build-registry-packs: numa   $NUMA_ARCHIVE  $NUMA_SHA"
[ -z "$MCP_INDEX" ] || echo "build-registry-packs: mcp    $MCP_V targets: ${MCP_TARGETS[*]}"
