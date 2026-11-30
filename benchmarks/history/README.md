# Benchmark history

The legacy files listed below are original, not re-labeled measurement
artifacts from past baselines. They were recorded against revisions that
are no longer current and are not comparison targets for new measurements.
`capture-anchors-2026-11-29.md` and `capture-anchors-2026-11-30.md` are
direct Criterion records for the dirty v0.8 checkpoint checkout; their
limits and environments are recorded with the results, and neither is
comparable with the historical external control runs.

## `ast-baseline.json` — AST evaluator snapshot (2026-08-10)

A reproducible snapshot for the **AST evaluator** (the stage-0 Rust
mechanism, reader time included), recorded with the pre-WP-03
`tools/record-ast-baseline.sh` at revision `0665b5ad`. That script
hardcoded `engine: "ast"` while the default CLI had already moved to the
VM, so the artifact is kept as history and nothing re-labels it. It is
not a VM baseline and must not be compared against VM numbers. The
recorder itself was removed when WP-03 renamed it by execution surface;
calls were migrated to `tools/record-vm-baseline.sh`.

## `vm-baseline.json` — first VM baseline (2026-11-05, WP-03)

The first default-CLI baseline, recorded at revision `3f3493d4` on
Darwin/arm64 with `tools/record-vm-baseline.sh` (result-verified, 3
external wall-clock samples per workload). It evidences the WP-03
measurement entry, not the current code: the recording revision is 345
commits behind main. Re-record against the current revision before any
comparison.

## `control-run-2026-11-05.jsonl` / `.tsv` / `.env.txt` — WP-03 control run

The WP-03 cross-language control group (Rust / Python / Node / SBCL /
Zio, fresh-process external wall-clock window) with its environment
record, same revision `3f3493d4`. Historical evidence for the WP-03
acceptance gate ("actual completion of a small cross-language control
group"), not a current comparison.

## `results-control.jsonl` / `.tsv` — earlier control-run records

An earlier control-run capture from the same WP-03 commit, including one
`invalid` Rust map_1000x1000 record (wrong result, no timing) — kept
verbatim as recorded, including its failures.

The AST snapshot and the VM snapshot describe different execution
surfaces; never compare their elapsed values directly.
