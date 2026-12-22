# `examples/interop/rust-toml` — Rust `cdylib` CFFI Reference

Demonstrates how to wrap a Rust crate behind Zio's **Layer 3 CFFI** boundary
without pulling third-party crates into `zio-core`.

## Build & Verify the Native Library

```bash
cargo test --manifest-path examples/interop/rust-toml/Cargo.toml
cargo build --release --manifest-path examples/interop/rust-toml/Cargo.toml
```

## Architecture (Four FFI Red Lines)

1. **Explicit Capability Grant**: Bind `zio_toml_parse_to_json` and
   `zio_toml_free_buf` through `CffiRuntime::install` with an explicit
   `CapabilitySet`; plain scripts without the grant fail closed.
2. **Coarse-Grained Buffer Crossing**: Pass the entire UTF-8 TOML document
   once, receive a single UTF-8 JSON buffer back, and decode it on the Zio
   side with pure-Zio `std/json` (`json-decode`).
3. **Continuation Barrier**: Native calls run behind `barrier.rs`; no Zio
   callback or `perform`/`call-cc` can escape across the C ABI.
4. **Deterministic Handle Release**: `toml.zio` wraps the opaque handle in
   `unwind-protect` so `zio_toml_free_buf` runs exactly once, even on decode
   error, and Zio's `Value::OpaqueHandle` rejects double-free at the boundary.
