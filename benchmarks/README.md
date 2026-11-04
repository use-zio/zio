# Benchmarks

Recorded artifacts live in this directory; the measurement contract is
[plan/benchmarks.md](../plan/benchmarks.md). Every artifact states its
engine, revision, machine and window — numbers from different engines,
machines or time windows are not comparable.

## `ast-baseline.json` — historical

A reproducible snapshot for the **AST evaluator** (the stage-0 Rust
mechanism, reader time included), recorded with the pre-WP-03
`tools/record-ast-baseline.sh`. That script hardcoded `engine: "ast"`
while the default CLI had already moved to the VM, so the artifact is
kept as history and nothing re-labels it. It is not a VM baseline and
must not be compared against VM numbers.

## `vm-baseline.json` — default CLI (compile→VM)

Record with:

```bash
tools/record-vm-baseline.sh --output benchmarks/vm-baseline.json
```

The recorder builds `zio-cli` in release mode, **verifies each workload's
printed result before any timing is recorded**, then takes three external
wall-clock samples per workload (fresh process each: bootstrap + compile +
execute) and records samples plus the median. It records the revision,
machine and profile. A workload process failing, printing a wrong result,
or producing an unparseable time aborts the recording without leaving an
artifact — enforced by `tools/test-record-vm-baseline.sh`.

The AST snapshot and the VM snapshot describe different execution
surfaces; never compare their elapsed values directly.

## `tools/bench.sh` — cross-language control group

Runs the fixed sum/fn-call/map/fib workloads for Rust, Python, Node,
SBCL and Zio. Every workload runs in a **fresh process and is timed
through the same external wall-clock window**; the program's own
`SELF_MS` (where reported) is recorded as a secondary field, never mixed
into the cross-language window. A run counts only after its printed
result is verified against the expected value; classifications:

| status | meaning |
| --- | --- |
| `completed` | result verified, time recorded |
| `failed` | process exited non-zero — no timing reported |
| `timed-out` | exceeded the per-workload ceiling — no timing reported |
| `invalid` | process succeeded but printed a wrong result |
| `skipped` | that language's toolchain is not installed |

Missing toolchains are reported and skipped; any failed/timed-out/invalid
measurement makes the script exit non-zero — the trailing "Done" banner
carries no success meaning. `--output PATH` writes one JSON record per
workload (with `language`/`engine`/`status`/windows/result); `ZIO_BENCH_SCALE`
shrinks the workloads for contract testing. The Zio section runs the
production default entry (per-form compile→VM, fresh process), labelled
`zio-vm-perform` — it is a cold-window control group, not a hot-VM
measurement.

`tools/test-benchmark-contract.sh` is the unified acceptance entry: it
replays controlled non-zero exits, deadline overruns, wrong results and
missing toolchains through the same classification path, runs a shrunk
end-to-end bench, and runs Criterion in `--test` mode.

## Criterion (`langs/core/benches/zio_bench.rs`)

Groups are prefixed by execution engine so no number masquerades as
another surface's cost:

| group prefix | what it measures |
| --- | --- |
| `stage0_ast/` | Rust AST evaluator with reader time — stage-0 machinery only |
| `vm_compile/` | the Zio compiler producing a module artifact (bootstrap excluded) |
| `vm_execute_precompiled/` | hot VM: executing a module compiled outside the timed loop |
| `production_run_source/` | the default script entry: read + per-form compile + execute |
