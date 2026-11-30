# Continuation capture anchors — 2026-11-30

This is a direct Criterion measurement for ADR-079 clause 2, rerun after the G1/G2 unwind changes. It is not a clean-revision performance comparison: the checkout was dirty on `wip/v0.8-program-checkpoint` at `ece04197cb0ab178a4da0a86f62e4ce87099c956`.

## Environment and command

- macOS 25.6.0, Darwin arm64, Apple M4
- `rustc 1.99.1 (58cf8f9c3 2026-10-13)`, target `aarch64-apple-darwin`
- Release Criterion bench, 100 samples per case, 1 s warm-up, 3 s measurement window
- `CARGO_TARGET_DIR=/tmp/zio-bench cargo bench -p zio-core --bench capture_bench -- --warm-up-time 1 --measurement-time 3`
- Gnuplot was unavailable; Criterion used its plotters backend.

The pause flag resets before each measured iteration, so each pause is armed at the requested recursion depth. Criterion printed change estimates against the prior saved run; they are omitted because the source tree changed between runs and this is not a controlled comparison.

## Results

Times are Criterion's reported estimate intervals in microseconds, shown as lower / median / upper.

| Depth | `call-cc` capture | pause capture | no-capture baseline |
| ---: | ---: | ---: | ---: |
| 1 | 16.033 / 16.369 / 16.828 | 11.549 / 11.775 / 12.078 | 10.787 / 10.925 / 11.130 |
| 10 | 21.379 / 21.683 / 22.114 | 15.216 / 15.509 / 15.878 | 13.916 / 14.121 / 14.423 |
| 100 | 71.956 / 73.210 / 74.866 | 44.638 / 45.310 / 46.245 | 41.822 / 42.634 / 43.740 |
| 1000 | 553.44 / 560.97 / 570.28 | 325.77 / 331.38 / 338.94 | 306.96 / 311.53 / 318.34 |

Both capture paths grow with recursion depth. At larger depths, the capture medians exceed the recursive baseline; shallow deltas are small and should not be interpreted as independent-process performance differences. This is one in-process Criterion run, not a release-performance claim.
