#!/usr/bin/env bash
set -euo pipefail
# Contract: the default-CLI (VM) baseline recorder propagates workload
# failures instead of recording a number, and never leaves an artifact.

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
test_dir="$(mktemp -d)"
trap 'rm -rf "$test_dir"' EXIT
output="$test_dir/failed-workload.json"

if ZIO_VM_BASELINE_BINARY=/bin/false \
  "$root/tools/record-vm-baseline.sh" --output "$output"; then
  printf 'expected recorder to fail when a workload process fails\n' >&2
  exit 1
fi

if [[ -e "$output" ]]; then
  printf 'recorder created an artifact after a workload process failed\n' >&2
  exit 1
fi

# A wrong result must also refuse to record.
wrong_dir="$(mktemp -d)"
trap 'rm -rf "$wrong_dir"' EXIT
cat > "$wrong_dir/fake-zio" <<'FAKE'
#!/usr/bin/env bash
echo "RESULT 1"
FAKE
chmod +x "$wrong_dir/fake-zio"
output2="$wrong_dir/wrong-result.json"
if ZIO_VM_BASELINE_BINARY="$wrong_dir/fake-zio" \
  "$root/tools/record-vm-baseline.sh" --output "$output2"; then
  printf 'expected recorder to fail when a workload prints a wrong result\n' >&2
  exit 1
fi
if [[ -e "$output2" ]]; then
  printf 'recorder created an artifact after a wrong workload result\n' >&2
  exit 1
fi
echo "record-vm-baseline contract ok"
