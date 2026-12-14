# Benchmarks

Active benchmarks live in this directory; the measurement contract is
[plan/benchmarks.md](../docs/plan/benchmarks.md). Every artifact states its
engine, revision, machine and window — numbers from different engines,
machines or time windows are not comparable. Results recorded against
past baselines are kept verbatim in [history/](history/README.md) and
carry no current meaning.

## Recording a new baseline

Record benchmarks through the justfile entry, which wraps
`tools/bench.sh`:

```bash
just bench                    # full-size control-group run, JSONL to benchmarks/bench.jsonl
just bench SCALE=0.00001      # shrunk run for contract/CI purposes
```

`tools/bench.sh` builds `zio` in release mode, **verifies each
workload's printed result before any timing is recorded**, and takes
**one external wall-clock sample per workload per run** (fresh process
each: bootstrap + compile + execute). Re-run the command for more
samples; each run writes its own file — `--output PATH` truncates that
path at start, so one file holds exactly one run's records and a
repeated path never mixes two runs. A workload process failing,
printing a wrong result, or producing an unparseable time aborts the
run with a non-zero exit and never leaves a half-written artifact. The
output is a fresh snapshot of its own run; it is not a comparison
target and must not be read as one. The former
`tools/record-vm-baseline.sh` and its contract scripts were retired in
the M0 cleanup — the Zio control row of `bench.sh` (`zio-vm-perform`)
is the same compile→VM surface, so one runner now serves both;
superseded baselines stay verbatim in [history/](history/README.md).

## `tools/bench.sh --domains` — Zio seven-domain baseline

Runs one verified workload per domain of
[plan/benchmarks.md](../docs/plan/benchmarks.md) against the release
binary built by `cargo build --locked --release -p zio-lang` (always
re-checked; a failed build is a failed run, never a reason to reuse an
older binary). The binary comes from `CARGO_TARGET_DIR` when set (a
relative value resolves against the repo root, like the build's cwd),
so an artifact from another target directory is never used. Domains:
startup, compile, function call, dispatch, allocation, GC, file and
stdout I/O. The compile workload's pre-check (two byte-identical
compiles under a timeout) is compared with the timed artifact, and
`io_stdout`'s payload — line 2 of the same captured stdout — is
checked before the run is called completed (no second process, no
extra file, no extra timing; a mismatch is the ordinary `invalid`
path). The same `RESULT`/status contract as the control group applies;
non-time domain units (heap cells, collections, bytes) travel as
`METRIC <workload> <key> <value>` lines and land in the JSONL `note`
as `key=value` — they are never reported as time.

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
