# Zio Foreign Ecosystem Interop Reference (`examples/interop/`)

Zio keeps its core runtime (`zio-core`) small and self-contained. Mature
third-party ecosystems (Rust crates, Python data stacks, JS runtimes) live
strictly at **Layer 3 (FFI / Sidecar)** and follow four non-negotiable red lines:

1. **Explicit Capability Grant (Zero Default Authority)**:
   No foreign runtime or native symbol is available in plain script/REPL mode.
   Callers must explicitly grant access (`CffiRuntime::install` with
   `CapabilitySet`, or `--app-py-python` + `--app-py-bridge` for the Python
   sidecar). Missing or partial grants fail closed before user code executes.
2. **Coarse-Grained Buffer / Columnar Crossing**:
   Never cross the FFI boundary per row or per token. Transfer UTF-8/JSON/CSV
   buffers or columnar batches in a single call, and parse/transform inside
   Zio (`zio/json`) or the native library.
3. **Continuation Barrier**:
   Delimited continuations (`call-cc` / `perform`) cannot escape across a
   native CFFI or sidecar frame (`langs/core/src/vm/barrier.rs`).
4. **Deterministic Handle Release**:
   Every foreign handle (`Value::OpaqueHandle`, `py/close`) is released
   exactly once via `unwind-protect` / `with-open` / `Extent`. Double-free is
   rejected as a typed error at the boundary.

## Included Examples

- `js.zio` — Embedded QuickJS engine (`interop/js`) with capability isolation.
- `py.zio` — Minimal Python NDJSON sidecar (`py/start`, `py/eval`, `py/call`, `py/close`).
- `rust-toml/` — Reference Rust `cdylib` exposing a minimal buffer-based C ABI
  + thin Zio wrapper decoding via pure-Zio `zio/json`.
- `py-pandas/` — Reference Python batch-aggregation app using `py-bridge` with
  deterministic `unwind-protect` cleanup and offline wheel-lock template.
