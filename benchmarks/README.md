# Benchmarks

Active benchmarks live in this directory; the measurement contract is
[plan/benchmarks.md](../docs/plan/benchmarks.md). Every artifact states its
engine, revision, machine and window — numbers from different engines,
machines or time windows are not comparable. Results recorded against
past baselines are kept verbatim in [history/](history/README.md) and
carry no current meaning.

## Recording a new baseline

Record the default CLI (compile→VM) baseline with:

```bash
tools/record-vm-baseline.sh --output benchmarks/vm-baseline.json
```

The recorder builds `zio-cli` in release mode, **verifies each workload's
printed result before any timing is recorded**, then takes three external
wall-clock samples per workload (fresh process each: bootstrap + compile +
execute) and records samples plus the median. It records the revision,
machine and profile. A workload process failing, printing a wrong result,
or producing an unparseable time aborts the recording without leaving an
artifact — enforced by `tools/test-record-vm-baseline.sh`. The recorder's
output is a fresh snapshot of its own run; it is not a comparison target
and must not be read as one.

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

## `history/` — past baselines, verbatim

Committed measurement artifacts from superseded baselines (the AST
evaluator snapshot and the WP-03 control runs) live in
[history/](history/README.md) with their original content unchanged.
They describe old revisions on old machines; nothing in this directory
re-labels or compares them, and no number from `history/` may be
presented as a current measurement.
