# Zio Official Libraries (`libs/`) — Layering & Stability Matrix (`v0.1.0`)

`libs/` contains **only** pure Zio runtime/application libraries shipped with Zio.
Build, packaging, and plugin toolchain modules live separately under `toolchain/`
(see `toolchain/README.md`).

## Unidirectional Four-Layer Dependency Contract

Dependencies flow strictly downward and are enforced by `pure_zio_libs_contract`:

1. **Layer 1 — Official Prelude (`langs/core/assets/std/core.zio`)**:
   Always loaded; depends on zero `libs/*` or `toolchain/*` modules.
2. **Layer 2 — Core Protocol & Battery Libraries (`libs/zio/*`)**:
   May depend only on Prelude and sibling `zio/*` modules.
3. **Layer 3 — Standard Libraries (`libs/std/*`)**:
   May depend only on Prelude, `zio/*`, and `std/*`.
4. **Layer 4 — Domain & Interop Libraries (`libs/numa/*`, `libs/rill/*`, `libs/interop/*`)**:
   May depend on Prelude, `zio/*`, `std/*`, and sibling Layer 4 modules.

No library under `libs/` may ever depend on `toolchain/*`.

## `v0.1.0` Stability Matrix

| Module | Layer | Stability (`v0.1.0`) | Scope & Contract |
|---|---|---|---|
| `zio/io` | Layer 2 | **Stable** | Effectful streaming IO (`IOStream`, `ExclusiveResource`, `with-open`, files, TCP, TLS). |
| `zio/proc` | Layer 2 | **Stable** | Authorized streaming subprocesses (`spawn-process`, stdout/stderr chunks, timeout/kill/reap). |
| `zio/http` | Layer 2 | **Stable** | Incremental streaming HTTP/1.1 client & server (`HTTPBody`, chunked transfer, `max-body-bytes`, TLS). |
| `zio/json` | Layer 2 | **Stable** | Pure Zio JSON parser & serializer (zero `serde_json` in `zio-core`). |
| `zio/archive` | Layer 2 | **Stable** | Archive/compression effect protocol (`ZipPack`, `ZipUnpack`, `TarGzExtract`, `Sha256Digest`) & ADR-045 entry validation. |
| `zio/shape/protocol` | Layer 2 | **Stable** | Lightweight protocol dispatch helper. |
| `std/persistent` | Layer 3 | **Stable** | Persistent collection operations (`conj`, `pop`, `peek`, `merge`, `contains?`, `disj`) aligned with ADR-069. |
| `std/pipeline` | Layer 3 | **Stable** | Zero-engine S-expression pipeline DSL macro expanding to Prelude collection calls. |
| `std/datalog` | Layer 3 | **Experimental** | In-memory Datalog fact store and query prototype. |
| `std/entity` | Layer 3 | **Experimental** | Lightweight entity wrapper over ZOS classes. |
| `numa/*` | Layer 4 | **Experimental** | Vector space & numerical index helpers. |
| `rill/*` | Layer 4 | **Experimental** | Stream/channel composition experiments. |
| `interop/*` | Layer 4 | **Experimental** | Foreign-ecosystem adapter helpers (strictly Layer 3 FFI boundary; see `examples/interop/`). |
