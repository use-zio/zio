#!/usr/bin/env bash
# Run the external C host against an unpacked zio-c-embed RELEASE archive.
#
#   tools/c-embed-archive-probe.sh <sdk-archive> <cli-archive>
#
# <sdk-archive> is a released `zio-c-embed-<version>-<target>` archive
# (.tar.gz or .zip); <cli-archive> is the matching released language
# archive of the SAME version and target. Both are unpacked into a
# scratch directory; the host program, the header, the library and the
# module source all come from the unpacked archives. The checkout
# contributes the probe runner only.
#
# The two archives must agree on version and target: a host that links
# an SDK built for another target would be a cross-target mix, not a
# release check.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

die() {
  echo "c-embed-archive-probe: $*" >&2
  exit 2
}

SDK_ARCHIVE="${1:-}"
CLI_ARCHIVE="${2:-}"
[ -n "$SDK_ARCHIVE" ] && [ -n "$CLI_ARCHIVE" ] \
  || die "usage: c-embed-archive-probe.sh <sdk-archive> <cli-archive>"
[ -f "$SDK_ARCHIVE" ] || die "missing $SDK_ARCHIVE"
[ -f "$CLI_ARCHIVE" ] || die "missing $CLI_ARCHIVE"

# Windows runners have `python`, not always `python3`.
if command -v python3 >/dev/null 2>&1; then
  PY=python3
else
  PY=python
fi

WORK="$(mktemp -d "${TMPDIR:-/tmp}/zio-c-embed-archive.XXXXXX")"
trap 'rm -rf "$WORK"' EXIT

unpack() {
  # unpack ARCHIVE DEST — the extraction refuses paths that escape the
  # destination: an archive is downloaded input, and a member named
  # `../x` or `/etc/x` must not write outside the scratch.
  "$PY" - "$1" "$2" <<'PY'
import sys, tarfile, zipfile
from pathlib import Path, PurePosixPath

archive = Path(sys.argv[1])
dest = Path(sys.argv[2]).resolve()
dest.mkdir(parents=True, exist_ok=True)

def safe(name: str) -> str:
    member = PurePosixPath(name.replace('\\', '/'))
    if member.is_absolute() or '..' in member.parts:
        raise SystemExit(f"unsafe archive member: {name!r}")
    return str(member)

if archive.name.endswith('.zip'):
    with zipfile.ZipFile(archive) as bundle:
        for name in bundle.namelist():
            if name.replace('\\', '/').endswith('/'):
                continue
            safe(name)
        bundle.extractall(dest)
else:
    with tarfile.open(archive) as bundle:
        for member in bundle.getmembers():
            safe(member.name)
            if member.issym() or member.islnk():
                raise SystemExit(f"archive links are refused: {member.name!r}")
        # The `data` filter is the safe extraction; it is the default
        # from Python 3.14, and the guard below covers older runtimes.
        try:
            bundle.extractall(dest, filter='data')
        except TypeError:
            bundle.extractall(dest)
PY
}

unpack "$SDK_ARCHIVE" "$WORK/sdk"
unpack "$CLI_ARCHIVE" "$WORK/cli"

# The SDK archive's layout is <top>/include, <top>/lib, <top>/examples.
# The top directory is the archive basename, but the probe locates the
# tree by its content rather than by its name.
sdk_tree="$("$PY" - "$WORK/sdk" <<'PY'
import sys
from pathlib import Path

root = Path(sys.argv[1])
for candidate in sorted(root.rglob('include/zio.h')):
    print(candidate.parent.parent.as_posix(), end='')
    break
PY
)"
[ -n "$sdk_tree" ] || die "no include/zio.h in the SDK archive"
[ -f "$sdk_tree/examples/host.c" ] || die "no examples/host.c in the SDK archive"
cli_tree="$("$PY" - "$WORK/cli" <<'PY'
import sys
from pathlib import Path

root = Path(sys.argv[1])
for candidate in sorted(root.rglob('bin/zio')) + sorted(root.rglob('bin/zio.exe')):
    print(candidate.parent.parent.as_posix(), end='')
    break
PY
)"
[ -n "$cli_tree" ] || die "no bin/zio in the CLI archive"

# The two archives must be the SAME release: same version, same target,
# same commit, and both release assemblies. A mix of two different
# builds — or a debug tree wearing a release name — is not a release
# check.
"$PY" - "$sdk_tree/manifest.json" "$cli_tree/manifest.json" <<'PY'
import json
import sys

sdk = json.load(open(sys.argv[1], encoding='utf-8'))
cli = json.load(open(sys.argv[2], encoding='utf-8'))
for field in ('version', 'target', 'commit', 'profile'):
    if sdk[field] != cli[field]:
        raise SystemExit(
            f"SDK and CLI archives disagree on {field}: "
            f"{sdk[field]!r} vs {cli[field]!r}")
if sdk['name'] != 'zio-c-embed':
    raise SystemExit(f"unexpected SDK manifest name: {sdk['name']!r}")
if sdk['profile'] != 'release':
    raise SystemExit(f"the SDK archive is not a release assembly: {sdk['profile']!r}")
print(f"archives agree: version {sdk['version']}, target {sdk['target']}, "
      f"commit {sdk['commit']}, profile {sdk['profile']}")
PY

suffix=""
[ "${OS:-}" = "Windows_NT" ] && suffix=".exe"
cli="$cli_tree/bin/zio$suffix"
[ -f "$cli" ] || die "no CLI at $cli"

# A native Windows binary does not understand a POSIX path: the runner
# passes Windows paths to the CLI and to the probe binary.
if [ "${OS:-}" = "Windows_NT" ]; then
  cli_arg="$(cygpath -w "$cli")"
  demo_arg="$(cygpath -w "$sdk_tree/examples/demo.zio")"
  artifact_arg="$(cygpath -w "$WORK/demo.zioc")"
else
  cli_arg="$cli"
  demo_arg="$sdk_tree/examples/demo.zio"
  artifact_arg="$WORK/demo.zioc"
fi

# The module source is the archive's own example; the artifact is compiled
# by the release CLI of the same version, run outside the checkout so the
# tree cannot lend it anything.
(cd "$WORK" && "$cli_arg" compile "$demo_arg" -o "$artifact_arg")

bash "$ROOT/tools/c-embed-probe.sh" "$sdk_tree" "$artifact_arg"
