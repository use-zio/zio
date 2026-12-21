#!/usr/bin/env bash
set -euo pipefail
# ── Version bump / version-drift gate ────────────────────────────
#
# The workspace version lives in exactly one place: the
# [workspace.package] version of Cargo.toml. Everything else is a
# copy of that number:
#
#   Cargo.toml [workspace.dependencies]  zio-core, zio-host, zio-js,
#                                         zio-py, zio-proc
#   contribs/node/zio-core/package.json  the npm engine package
#   contribs/node/zio/package.json       the npm CLI package
#
# A copy that drifted is a release that ships two different versions
# of the same thing: the npm tarball says 0.8.0 while the crate on
# crates.io says 0.7.4. So this script has two modes: one that rewrites
# every copy, and one that only reports drift.
#
# Usage:
#   tools/bump-version.sh <new-version>   # rewrite every sync point
#   tools/bump-version.sh --check         # read-only drift check
#
# The python wheel is deliberately NOT a sync point:
# contribs/python/zio-lang/pyproject.toml declares dynamic = ["version"],
# so maturin reads the version out of Cargo.toml and the wheel cannot
# drift from it. --check asserts that declaration is still there — it
# is the thing that makes the wheel safe.

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$root"

CARGO_TOML="Cargo.toml"
NODE_CORE_PKG="contribs/node/zio-core/package.json"
NODE_PKG="contribs/node/zio/package.json"
# The python binding crate is standalone since the M0 decoupling (no longer
# a workspace member), but its [package] version is still a copy of the
# workspace version — maturin reads it through pyproject's dynamic version.
PY_CARGO="contribs/python/zio-lang/Cargo.toml"
PYPROJECT="contribs/python/zio-lang/pyproject.toml"
# The internal crates that carry a version requirement next to their
# path: a member published to crates.io cannot depend on a path
# dependency without one.
DEP_CRATES="zio-core zio-zioge zio-host zio-js zio-py zio-proc"

die() { printf 'bump-version: %s\n' "$1" >&2; exit "${2:-1}"; }

need_node() {
  command -v node >/dev/null 2>&1 \
    || die "node is required (the npm package versions and the build identity are node's job)"
}

# ── Reading the version out of Cargo.toml ────────────────────────
#
# Two parsers, one per question. They read the same file with
# different grammars on purpose: the section walker knows TOML
# sections, the dependency reader knows that an internal crate is
# written as `zio-core = { version = "...", path = "..." }`.

# The one true version: [workspace.package] version.
workspace_version() {
  awk '
    /^[ \t]*\[[^]]+\][ \t]*$/ {
      section = $0
      gsub(/^[ \t]*\[|\][ \t]*$/, "", section)
      next
    }
    section == "workspace.package" && /^[ \t]*version[ \t]*=/ {
      if (match($0, /"[^"]*"/)) {
        print substr($0, RSTART + 1, RLENGTH - 2)
        exit
      }
    }
  ' "$CARGO_TOML"
}

# The version requirement of one internal crate inside
# [workspace.dependencies].
dependency_version() {
  awk -v crate="$1" '
    /^[ \t]*\[[^]]+\][ \t]*$/ {
      section = $0
      gsub(/^[ \t]*\[|\][ \t]*$/, "", section)
      next
    }
    section == "workspace.dependencies" && $0 ~ ("^[ \t]*" crate "[ \t]*=") {
      if (match($0, /version[ \t]*=[ \t]*"[^"]*"/)) {
        v = substr($0, RSTART, RLENGTH)
        sub(/^[^"]*"/, "", v)
        sub(/"$/, "", v)
        print v
        exit
      }
    }
  ' "$CARGO_TOML"
}

# The standalone python crate's own [package] version.
python_crate_version() {
  awk '
    /^[ \t]*\[[^]]+\][ \t]*$/ {
      section = $0
      gsub(/^[ \t]*\[|\][ \t]*$/, "", section)
      next
    }
    section == "package" && /^[ \t]*version[ \t]*=/ {
      if (match($0, /"[^"]*"/)) {
        print substr($0, RSTART + 1, RLENGTH - 2)
        exit
      }
    }
  ' "$PY_CARGO"
}

# The standalone python crate's zio-core dependency version requirement.
python_core_dependency_version() {
  awk '
    /^[ \t]*\[[^]]+\][ \t]*$/ {
      section = $0
      gsub(/^[ \t]*\[|\][ \t]*$/, "", section)
      next
    }
    section == "dependencies" && /^[ \t]*zio-core[ \t]*=/ {
      if (match($0, /version[ \t]*=[ \t]*"[^"]*"/)) {
        v = substr($0, RSTART, RLENGTH)
        sub(/^[^"]*"/, "", v)
        sub(/"$/, "", v)
        print v
        exit
      }
    }
  ' "$PY_CARGO"
}

# ── Reading and writing a package.json version ───────────────────
#
# JSON has no comments and no "replace this key" primitive, so the
# rewrite is textual: find the one `"version"` key and replace its
# value, leaving every other byte of the file alone. The helper
# refuses to guess — if the file mentions "version" more than once, or
# if the key it would rewrite is not the package's own version field,
# it fails instead of writing something plausible.
run_json_helper() {
  node - "$@" <<'EOF'
const fs = require("node:fs");

const [mode, path, next] = process.argv.slice(2);
const raw = fs.readFileSync(path, "utf8");
const parsed = JSON.parse(raw);

if (typeof parsed.version !== "string") {
  console.error(`bump-version: ${path} has no top-level "version" string`);
  process.exit(1);
}
const hits = raw.match(/"version"\s*:/g) || [];
if (hits.length !== 1) {
  console.error(
    `bump-version: ${path} mentions "version" ${hits.length} times; ` +
    `refusing to guess which one is the package version`
  );
  process.exit(1);
}
const re = /("version"\s*:\s*")([^"]*)(")/;
const m = re.exec(raw);
if (!m || m[2] !== parsed.version) {
  console.error(`bump-version: ${path} does not carry its version in the expected shape`);
  process.exit(1);
}

if (mode === "read") {
  process.stdout.write(parsed.version);
} else if (mode === "write") {
  const out = raw.replace(re, `$1${next}$3`);
  if (JSON.parse(out).version !== next) {
    console.error(`bump-version: rewriting ${path} did not produce version ${next}`);
    process.exit(1);
  }
  // Write-then-rename: a reader never sees a half-written manifest.
  // The mode is carried over because the rename replaces the inode.
  const tmp = `${path}.bump-tmp`;
  try {
    fs.writeFileSync(tmp, out);
    fs.chmodSync(tmp, fs.statSync(path).mode & 0o777);
  } catch (err) {
    fs.rmSync(tmp, { force: true });
    throw err;
  }
  fs.renameSync(tmp, path);
} else {
  console.error(`bump-version: unknown helper mode ${mode}`);
  process.exit(1);
}
EOF
}

json_version() {
  run_json_helper read "$1"
}

json_set_version() {
  run_json_helper write "$1" "$2"
}

# ── Mode: --check (read-only) ────────────────────────────────────
check_mode() {
  local expected crate pkg found actual
  local mismatches=0

  expected="$(workspace_version)"
  [ -n "$expected" ] || die "cannot read [workspace.package] version from $CARGO_TOML"

  for crate in $DEP_CRATES; do
    actual="$(dependency_version "$crate")"
    found="$crate"
    if [ "$actual" != "$expected" ]; then
      printf 'version mismatch: %s [workspace.dependencies] %s = "%s" (expected "%s")\n' \
        "$CARGO_TOML" "$found" "$actual" "$expected" >&2
      mismatches=$((mismatches + 1))
    fi
  done

  for pkg in "$NODE_CORE_PKG" "$NODE_PKG"; do
    actual="$(json_version "$pkg")"
    if [ "$actual" != "$expected" ]; then
      printf 'version mismatch: %s version = "%s" (expected "%s")\n' \
        "$pkg" "$actual" "$expected" >&2
      mismatches=$((mismatches + 1))
    fi
  done

  actual="$(python_crate_version)"
  if [ "$actual" != "$expected" ]; then
    printf 'version mismatch: %s [package] version = "%s" (expected "%s")\n' \
      "$PY_CARGO" "$actual" "$expected" >&2
    mismatches=$((mismatches + 1))
  fi

  actual="$(python_core_dependency_version)"
  if [ "$actual" != "$expected" ]; then
    printf 'version mismatch: %s [dependencies] zio-core version = "%s" (expected "%s")\n' \
      "$PY_CARGO" "$actual" "$expected" >&2
    mismatches=$((mismatches + 1))
  fi

  # The wheel reads its version from Cargo.toml (maturin, dynamic =
  # ["version"]). A hardcoded version here would put a second number
  # into the release, and Cargo itself rejects a project that declares
  # both a static version and a dynamic one.
  if ! grep -Eq '^[ \t]*dynamic[ \t]*=[ \t]*\[[ \t]*"version"[ \t]*\]' "$PYPROJECT"; then
    printf 'version drift risk: %s no longer declares dynamic = ["version"]; ' \
      "$PYPROJECT" >&2
    printf 'the python wheel would stop following the Cargo.toml version\n' >&2
    mismatches=$((mismatches + 1))
  fi
  if grep -Eq '^[ \t]*version[ \t]*=' "$PYPROJECT"; then
    printf 'version drift risk: %s hardcodes a version next to dynamic = ["version"]\n' \
      "$PYPROJECT" >&2
    mismatches=$((mismatches + 1))
  fi

  if [ "$mismatches" -ne 0 ]; then
    printf 'bump-version: %d version sync point(s) drifted from %s version %s\n' \
      "$mismatches" "$CARGO_TOML" "$expected" >&2
    return 1
  fi

  printf 'version %s is in sync across the root Cargo.toml, %s, the two npm packages and %s\n' \
    "$expected" "$CARGO_TOML" "$PY_CARGO"
  printf 'version: %s\n' "$expected"
}

# ── Mode: bump ───────────────────────────────────────────────────
bump_mode() {
  local new="$1" expected crate pkg tmp

  case "$new" in
    [0-9]*.[0-9]*.[0-9]*) ;;
    *) die "malformed version '$new' (expected X.Y.Z or X.Y.Z-suffix)" 2 ;;
  esac
  if ! printf '%s' "$new" | grep -Eq '^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$'; then
    die "malformed version '$new' (expected X.Y.Z or X.Y.Z-suffix)" 2
  fi

  expected="$(workspace_version)"
  [ -n "$expected" ] || die "cannot read [workspace.package] version from $CARGO_TOML"
  if [ "$new" = "$expected" ]; then
    die "version $new is already the current version; nothing to bump" 2
  fi

  # Cargo.toml: the workspace version and the five internal crate
  # requirements. The rewrite is line-scoped — a `version = "..."` in
  # any other section is somebody else's business.
  tmp="$(mktemp "$root/.bump-cargo.XXXXXX")"
  NEW_VERSION="$new" perl -pe '
    if (/^[ \t]*\[[^]]+\][ \t]*$/) {
      $section = $_;
      $section =~ s/^[ \t]*\[|\][ \t\r\n]*$//g;
    }
    elsif ($section eq "workspace.package" && /^[ \t]*version[ \t]*=/) {
      s/(version[ \t]*=[ \t]*")[^"]*(")/$1$ENV{NEW_VERSION}$2/;
    }
    elsif ($section eq "workspace.dependencies"
           && /^[ \t]*(zio-core|zio-zioge|zio-host|zio-js|zio-py|zio-proc)[ \t]*=/) {
      s/(version[ \t]*=[ \t]*")[^"]*(")/$1$ENV{NEW_VERSION}$2/;
    }
  ' "$CARGO_TOML" > "$tmp"
  mv "$tmp" "$CARGO_TOML"

  for pkg in "$NODE_CORE_PKG" "$NODE_PKG"; do
    json_set_version "$pkg" "$new"
  done

  # The standalone python crate carries its own copy of the version; the
  # rewrite is line-scoped to its [package] section, like the root file.
  tmp="$(mktemp "$root/.bump-pycargo.XXXXXX")"
  NEW_VERSION="$new" perl -pe '
    if (/^[ \t]*\[[^]]+\][ \t]*$/) {
      $section = $_;
      $section =~ s/^[ \t]*\[|\][ \t\r\n]*$//g;
    }
    elsif ($section eq "package" && /^[ \t]*version[ \t]*=/) {
      s/(version[ \t]*=[ \t]*")[^"]*(")/$1$ENV{NEW_VERSION}$2/;
    }
    elsif ($section eq "dependencies" && /^[ \t]*zio-core[ \t]*=/) {
      s/(version[ \t]*=[ \t]*")[^"]*(")/$1$ENV{NEW_VERSION}$2/;
    }
  ' "$PY_CARGO" > "$tmp"
  mv "$tmp" "$PY_CARGO"

  # Update workspace entries while keeping the resolved third-party versions.
  cargo update --workspace
  # The standalone python crate has its own lockfile; moving its zio-core
  # requirement must move that lock entry too, or --locked breaks.
  cargo update --manifest-path "$PY_CARGO" -p zio-core

  # The npm build identity states the version of the artifact it was
  # built from; regenerate it so the package does not claim to be an
  # older build.
  node contribs/node/zio-core/scripts/build-info.mjs

  printf '\nbumped %s -> %s\n' "$expected" "$new"
  printf '  %s [workspace.package] and the %s internal crate requirements\n' \
    "$CARGO_TOML" "$(printf '%s' "$DEP_CRATES" | wc -w | tr -d ' ')"
  printf '  %s\n  %s\n' "$NODE_CORE_PKG" "$NODE_PKG"
  printf '  %s [package] and zio-core requirement (python binding crate)\n' "$PY_CARGO"
  printf '  Cargo.lock (regenerated)\n'
  printf '  contribs/node/zio-core/build-info.json (regenerated)\n'

  printf '\nreminder:\n'
  printf '  - CHANGELOG.md needs a section for %s\n' "$new"
  printf '  - if langs/ changed, rebuild the wasm bundle with\n'
  printf '    apps/site/scripts/build-wasm.sh (build output is not committed)\n'
}

# ── Entry point ──────────────────────────────────────────────────
case "${1:-}" in
  --check)
    [ "$#" -eq 1 ] || die "usage: $0 --check" 2
    need_node
    check_mode
    ;;
  "")
    die "usage: $0 <new-version> | $0 --check" 2
    ;;
  -*)
    die "unknown option '$1' (usage: $0 <new-version> | $0 --check)" 2
    ;;
  *)
    [ "$#" -eq 1 ] || die "usage: $0 <new-version> | $0 --check" 2
    need_node
    bump_mode "$1"
    ;;
esac
