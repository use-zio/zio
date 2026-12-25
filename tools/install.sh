#!/usr/bin/env sh
# Install Zio (or zio-lsp / zio-mcp) from GitHub Releases.
#
# Usage:
#   sh tools/install.sh
#   sh tools/install.sh --version 0.1.0-rc.3
#   ZIO_INSTALL_DIR="$HOME/.local/zio" sh tools/install.sh --component zio-lsp --version 0.1.0
set -eu

REPO="${ZIO_REPO:-use-zio/zio}"
COMPONENT="${ZIO_COMPONENT:-zio}"
VERSION="${ZIO_VERSION:-}"
INSTALL_DIR="${ZIO_INSTALL_DIR:-$HOME/.zio}"
FORCE_MUSL="${ZIO_MUSL:-0}"

usage() {
  cat <<'EOF'
Usage: install.sh [OPTIONS]

Options:
  --version <ver>       Version to install (e.g. 0.1.0-rc.3 or v0.1.0-rc.3).
                        Defaults to the latest published release (including pre-releases).
  --component <name>    Component to install: zio (default), zio-lsp, or zio-mcp.
  --dir <path>          Installation directory (default: $HOME/.zio).
  --musl                Force musl archive on Linux.
  -h, --help            Show this help message.
EOF
}

while [ "$#" -gt 0 ]; do
  case "$1" in
    --version)
      VERSION="${2:?--version requires a value}"
      shift 2
      ;;
    --component)
      COMPONENT="${2:?--component requires a value}"
      shift 2
      ;;
    --dir)
      INSTALL_DIR="${2:?--dir requires a value}"
      shift 2
      ;;
    --musl)
      FORCE_MUSL=1
      shift
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      printf 'error: unknown option: %s\n' "$1" >&2
      usage >&2
      exit 1
      ;;
  esac
done

case "$COMPONENT" in
  zio)     TAG_PREFIX="v" ;;
  zio-lsp) TAG_PREFIX="lsp-v" ;;
  zio-mcp) TAG_PREFIX="mcp-v" ;;
  *)
    printf 'error: unsupported component %s (expected zio, zio-lsp, or zio-mcp)\n' "$COMPONENT" >&2
    exit 1
    ;;
esac

need_cmd() {
  if ! command -v "$1" >/dev/null 2>&1; then
    printf 'error: required command not found: %s\n' "$1" >&2
    exit 1
  fi
}

need_cmd tar
if command -v curl >/dev/null 2>&1; then
  FETCH="curl"
elif command -v wget >/dev/null 2>&1; then
  FETCH="wget"
else
  printf 'error: either curl or wget is required\n' >&2
  exit 1
fi

fetch_to() {
  url="$1"
  dest="$2"
  if [ "$FETCH" = "curl" ]; then
    curl -fsSL "$url" -o "$dest"
  else
    wget -qO "$dest" "$url"
  fi
}

fetch_stdout() {
  url="$1"
  if [ "$FETCH" = "curl" ]; then
    curl -fsSL "$url"
  else
    wget -qO- "$url"
  fi
}

detect_target() {
  os="$(uname -s)"
  arch="$(uname -m)"
  case "$arch" in
    x86_64|amd64)  arch="x86_64" ;;
    arm64|aarch64) arch="aarch64" ;;
    *)
      printf 'error: unsupported architecture: %s\n' "$arch" >&2
      exit 1
      ;;
  esac

  case "$os" in
    Darwin)
      printf '%s-apple-darwin' "$arch"
      ;;
    Linux)
      libc="gnu"
      if [ "$FORCE_MUSL" = "1" ]; then
        libc="musl"
      elif command -v ldd >/dev/null 2>&1 && ldd --version 2>&1 | grep -qi musl; then
        libc="musl"
      elif [ -e /etc/alpine-release ]; then
        libc="musl"
      fi
      printf '%s-unknown-linux-%s' "$arch" "$libc"
      ;;
    *)
      printf 'error: unsupported OS: %s (on Windows, use tools/install.ps1)\n' "$os" >&2
      exit 1
      ;;
  esac
}

resolve_tag() {
  if [ -n "$VERSION" ]; then
    case "$VERSION" in
      "${TAG_PREFIX}"*) printf '%s' "$VERSION" ;;
      v*)               printf '%s%s' "$TAG_PREFIX" "${VERSION#v}" ;;
      *)                printf '%s%s' "$TAG_PREFIX" "$VERSION" ;;
    esac
    return
  fi

  api_url="https://api.github.com/repos/${REPO}/releases?per_page=30"
  tag="$(fetch_stdout "$api_url" \
    | tr ',' '\n' \
    | sed -n 's/^[[:space:]]*"tag_name"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' \
    | grep "^${TAG_PREFIX}" \
    | head -n 1 || true)"

  if [ -z "$tag" ]; then
    printf 'error: no published GitHub release found for %s (prefix %s); pass --version explicitly\n' "$COMPONENT" "$TAG_PREFIX" >&2
    exit 1
  fi
  printf '%s' "$tag"
}

verify_sha256() {
  archive_path="$1"
  sha_path="$2"
  expected="$(awk '{print $1}' "$sha_path")"
  if [ -z "$expected" ]; then
    printf 'error: empty checksum file %s\n' "$sha_path" >&2
    exit 1
  fi
  if command -v sha256sum >/dev/null 2>&1; then
    actual="$(sha256sum "$archive_path" | awk '{print $1}')"
  elif command -v shasum >/dev/null 2>&1; then
    actual="$(shasum -a 256 "$archive_path" | awk '{print $1}')"
  else
    printf 'error: sha256sum or shasum is required to verify download integrity\n' >&2
    exit 1
  fi
  if [ "$expected" != "$actual" ]; then
    printf 'error: SHA-256 mismatch for %s\n  expected: %s\n  actual:   %s\n' "$archive_path" "$expected" "$actual" >&2
    exit 1
  fi
}

TARGET="$(detect_target)"
TAG="$(resolve_tag)"
CLEAN_VERSION="${TAG#"$TAG_PREFIX"}"
ARCHIVE_BASE="${COMPONENT}-${CLEAN_VERSION}-${TARGET}"
ARCHIVE_FILE="${ARCHIVE_BASE}.tar.gz"
BASE_URL="https://github.com/${REPO}/releases/download/${TAG}"

TMPDIR="$(mktemp -d)"
trap 'rm -rf "$TMPDIR"' EXIT INT TERM

printf 'Installing %s %s (%s)...\n' "$COMPONENT" "$CLEAN_VERSION" "$TARGET"
fetch_to "${BASE_URL}/${ARCHIVE_FILE}" "${TMPDIR}/${ARCHIVE_FILE}"
fetch_to "${BASE_URL}/${ARCHIVE_FILE}.sha256" "${TMPDIR}/${ARCHIVE_FILE}.sha256"
verify_sha256 "${TMPDIR}/${ARCHIVE_FILE}" "${TMPDIR}/${ARCHIVE_FILE}.sha256"

tar -xzf "${TMPDIR}/${ARCHIVE_FILE}" -C "$TMPDIR"
EXTRACTED="${TMPDIR}/${ARCHIVE_BASE}"
if [ ! -d "$EXTRACTED" ]; then
  printf 'error: unexpected archive layout (missing %s)\n' "$ARCHIVE_BASE" >&2
  exit 1
fi

mkdir -p "$INSTALL_DIR/bin"
cp -R "${EXTRACTED}/bin/." "$INSTALL_DIR/bin/"
if [ -d "${EXTRACTED}/share" ]; then
  mkdir -p "$INSTALL_DIR/share"
  cp -R "${EXTRACTED}/share/." "$INSTALL_DIR/share/"
fi
if [ -f "${EXTRACTED}/manifest.json" ]; then
  cp "${EXTRACTED}/manifest.json" "$INSTALL_DIR/manifest-${COMPONENT}.json"
fi
chmod +x "$INSTALL_DIR/bin/${COMPONENT}"

printf '\nInstalled %s %s to %s\n' "$COMPONENT" "$CLEAN_VERSION" "$INSTALL_DIR"
if [ "$COMPONENT" = "zio" ] && [ -f "$INSTALL_DIR/bin/zio-env.sh" ]; then
  printf 'Add Zio to your shell:\n'
  printf '  source "%s/bin/zio-env.sh"\n' "$INSTALL_DIR"
else
  printf 'Add to your PATH:\n'
  printf '  export PATH="%s/bin:$PATH"\n' "$INSTALL_DIR"
fi
