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
cat > "$test_dir/fake-zio" <<'FAKE'
#!/usr/bin/env bash
echo "RESULT 1"
FAKE
chmod +x "$test_dir/fake-zio"
output2="$test_dir/wrong-result.json"
if ZIO_VM_BASELINE_BINARY="$test_dir/fake-zio" \
  "$root/tools/record-vm-baseline.sh" --output "$output2"; then
  printf 'expected recorder to fail when a workload prints a wrong result\n' >&2
  exit 1
fi
if [[ -e "$output2" ]]; then
  printf 'recorder created an artifact after a wrong workload result\n' >&2
  exit 1
fi
# A workload can pass preflight and still fail during measurement.
cat > "$test_dir/intermittent-zio" <<'FAKE'
#!/usr/bin/env bash
set -eu
case "${1##*/}" in
  sum-loop.zio)
    [[ ! -e "$ZIO_TEST_VERIFIED_SUM" ]] || exit 7
    touch "$ZIO_TEST_VERIFIED_SUM"
    echo 'RESULT 49995000' ;;
  function-call.zio) echo 'RESULT 10000' ;;
  map-loop.zio) echo 'RESULT 10' ;;
  *) exit 2 ;;
esac
FAKE
chmod +x "$test_dir/intermittent-zio"
output3="$test_dir/intermittent.json"
if ZIO_VM_BASELINE_BINARY="$test_dir/intermittent-zio" \
  ZIO_TEST_VERIFIED_SUM="$test_dir/verified-sum" \
  "$root/tools/record-vm-baseline.sh" --output "$output3"; then
  printf 'expected recorder to fail when a timed sample fails\n' >&2
  exit 1
fi
if [[ -e "$output3" ]]; then
  printf 'recorder created an artifact after a timed sample failed\n' >&2
  exit 1
fi
echo "record-vm-baseline contract ok"
