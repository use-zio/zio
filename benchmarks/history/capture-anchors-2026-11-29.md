# Continuation capture anchors — 2026-11-29

This is a direct Criterion measurement for ADR-079 clause 2. It is not a clean-revision performance comparison: the checkout was dirty on `wip/v0.8-program-checkpoint` at `ece04197cb0ab178a4da0a86f62e4ce87099c956`.

## Environment and command

- macOS 25.6.0, Darwin arm64, Apple M4
- `rustc 1.99.1 (58cf8f9c3 2026-10-13)`, target `aarch64-apple-darwin`
- Release Criterion bench, 100 samples per case, 1 s warm-up, 3 s measurement window
- `CARGO_TARGET_DIR=/tmp/zio-bench cargo bench -p zio-core --bench capture_bench -- --warm-up-time 1 --measurement-time 3`
- Gnuplot was unavailable; Criterion used its plotters backend.

The pause request flag is reset before every measured iteration so every pause is armed inside the recursion at the requested depth. The earlier run without that reset is invalid and excluded. Criterion also printed `change` estimates against that earlier run; those comparisons are not evidence and are omitted here.

## Results

Times are Criterion's reported estimate intervals in microseconds, shown as lower / median / upper.

| Depth | `call-cc` capture | pause capture | no-capture baseline |
| ---: | ---: | ---: | ---: |
| 1 | 15.782 / 16.016 / 16.336 | 11.818 / 12.089 / 12.405 | 12.138 / 12.831 / 13.667 |
| 10 | 20.714 / 21.002 / 21.420 | 15.867 / 16.242 / 16.714 | 17.043 / 18.679 / 20.719 |
| 100 | 67.382 / 68.614 / 70.232 | 52.710 / 55.142 / 57.626 | 43.312 / 44.113 / 45.108 |
| 1000 | 511.56 / 519.22 / 527.70 | 348.41 / 359.08 / 372.46 | 323.47 / 335.21 / 347.98 |

Both capture paths grow with recursion depth, as required by the copied-frame-chain model. At shallow depths, the pause and baseline intervals overlap or nearly overlap; the larger-depth points show the capture cost above the recursive baseline. These are one in-process Criterion run, not independent process samples or a release-performance claim.
