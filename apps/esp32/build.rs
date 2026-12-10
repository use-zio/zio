//! Build script for the Zio ESP32-C3 firmware.
//!
//! Two jobs, both host-side:
//!
//! 1. ESP-IDF metadata. `esp-idf-sys` publishes the IDF build's cfg
//!    flags, include paths and link arguments through Cargo metadata
//!    (`DEP_ESP_IDF_*`). `embuild` reads that metadata back and re-emits
//!    it as `cargo:rustc-cfg`, `cargo:rustc-link-search` and
//!    `cargo:rustc-link-lib` lines for THIS crate — without it the
//!    firmware crate would be compiled without the IDF's `__idf__` cfg
//!    and would fail to link against the IDF runtime. The `espidf`
//!    feature of `embuild` must be enabled for `embuild::espidf::sysenv`
//!    to exist; it is declared in `Cargo.toml`.
//!
//! 2. Fixture compilation (ADR: every platform runs the SAME VM). The
//!    shared fixture `fixture.zio` (macro expansion at compile time, an
//!    effect+resume, and arithmetic — see the file) is compiled to a
//!    bytecode module by the FULL host compiler (`zio-core` as a
//!    build-dependency, on the host toolchain) and written to `OUT_DIR`
//!    as canonical wire JSON. The firmware embeds that JSON with
//!    `include_str!`, deserializes it and executes it on the same VM
//!    `zio-core` carries for every platform. The device never reads
//!    source, never macro-expands, never runs `eval::eval_in_context`.
//!    No generated artifact is committed: the wire JSON is a build
//!    output, regenerated on every build. This step needs no ESP
//!    hardware and no network — only the host compiler, which runs
//!    entirely in-process. The same `compile_source` + `serialize_module`
//!    calls with the same module name and source produce byte-identical
//!    wire to the documented `zio compile` pipeline, so the native /
//!    WASM acceptance can execute the exact bytes this script emits.

use std::fs;
use std::path::Path;

/// The shared fixture source, committed next to this build script.
const FIXTURE_FILE: &str = "fixture.zio";

/// Module name recorded in the wire artifact. The documented
/// `zio compile fixture.zio` records the same name, keeping the wire
/// byte-identical across producers.
const MODULE_NAME: &str = "fixture.zio";

/// The generated wire JSON the firmware `include_str!`s.
const WIRE_FILE: &str = "esp_app_module.json";

fn main() {
    embuild::espidf::sysenv::output();
    compile_fixture_module();
}

/// Compile [`FIXTURE_FILE`] on the host and write its canonical wire
/// JSON to `OUT_DIR`/`WIRE_FILE`, atomically. A host compilation failure
/// is a build failure: panic with the compiler's error so the firmware
/// is never built against a stale or missing module. Compilation is
/// deterministic — the same source and module name always produce the
/// same bytes, which is what makes the cross-platform acceptance
/// byte-for-byte.
fn compile_fixture_module() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed={FIXTURE_FILE}");

    let out_dir = std::env::var_os("OUT_DIR")
        .unwrap_or_else(|| panic!("ZIO-ESP32 build: cargo OUT_DIR unset"));
    let source = include_str!("fixture.zio");

    let host_ctx = zio_core::bootstrap::language_context(zio_core::bootstrap::ModuleRoots::empty())
        .unwrap_or_else(|e| panic!("ZIO-ESP32 build: host language context failed: {e}"));

    let module =
        zio_core::bytecode::compile_source(&host_ctx, MODULE_NAME, source).unwrap_or_else(|e| {
            panic!("ZIO-ESP32 build: compiling {MODULE_NAME} on the host failed: {e}")
        });

    let wire = zio_core::bytecode::serialize_module(&module).unwrap_or_else(|e| {
        panic!("ZIO-ESP32 build: serializing {MODULE_NAME} to wire JSON failed: {e}")
    });

    // Atomic publish: write a sibling temp file, then rename over the
    // destination, so a concurrent/interrupted build never embeds a
    // half-written module.
    let dest = Path::new(&out_dir).join(WIRE_FILE);
    let tmp = dest.with_extension("json.tmp");
    fs::write(&tmp, wire.as_bytes())
        .unwrap_or_else(|e| panic!("ZIO-ESP32 build: writing {} failed: {e}", tmp.display()));
    fs::rename(&tmp, &dest)
        .unwrap_or_else(|e| panic!("ZIO-ESP32 build: publishing {} failed: {e}", dest.display()));
}
