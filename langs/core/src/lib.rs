#![recursion_limit = "256"]
pub use zio_zbw;
pub mod bytecode;
pub mod cffi;
pub mod intern;
pub mod value;
pub use intern::{ListPair, Sym, ZStr};
mod vm;
#[doc(hidden)]
pub mod im {
    pub use ::im::*;
}
/// The exact-numeric types the numeric tower is built on (ADR-053):
/// `BigInt` for arbitrary-precision integers, `Ratio` for exact
/// rationals. A caller that builds or compares tower values needs the
/// same types the runtime uses.
pub mod num {
    pub use num_bigint::BigInt;
    pub use num_rational::Ratio;
}
pub mod archive;
// The tar.gz face is host-side package plumbing: `tar`/`filetime` need
// newlib syscalls ESP-IDF's newlib does not provide (see the manifest
// note). The embedded core therefore has no tar module at all — a
// missing module, not a stubbed one.
#[cfg(all(feature = "archive", not(target_os = "espidf")))]
pub mod archive_tar;
pub mod barrier;
pub mod bootstrap;
pub mod build;
pub mod builtins;
pub mod bundle;
pub mod bundle_zbw2;
pub mod context;
pub mod doc;
pub mod env;
pub mod error;
pub mod eval;
pub mod experiment;
pub mod fmt;
pub mod gc;
pub mod harness;
pub mod hof;
pub mod hostio;
mod hostnet;
mod hostproc;
pub mod hygiene;
#[cfg(feature = "json")]
pub mod image;
pub mod interpreter;
pub mod io;
pub mod macros;
pub mod module;
pub mod mvalues;
pub mod observer;
pub mod prelude_artifact;
pub mod reader;
pub mod sexp;
pub mod span;
pub mod special;
pub mod syntax;
pub mod vfs;
pub mod wasm;
pub mod zos;
pub use experiment::{
    ExperimentBudgets, ExperimentConfig, ExperimentDescription, ExperimentObservation,
    ExperimentSession,
};
pub use harness::{
    Capability, CapabilitySet, CompileResult, Diagnostic, ObserverEvent, RunId, RunResult, Session,
    SessionDefaults, SessionId,
};
// S2-P4 尾链 O(1) 探针：pending_resumes 峰值深度（vm 模块私有，仅合同
// 探针使用，故在此重导出）。
pub use vm::engine::{effect_pending_peak, effect_pending_probe_reset};
/// Return the embedded core standard library source.
pub fn stdlib_source() -> &'static str {
    include_str!("../assets/std/core.zio")
}

/// Return the embedded S6b higher-order traversal source — the single
/// readable authority for `map`/`reduce`/`mapcar` (ADR-087 §2.3 补丁 6).
pub fn hof_source() -> &'static str {
    include_str!("../assets/std/hof.zio")
}

/// Return the embedded compiled S6b traversal artifact: the canonical
/// wire JSON of [`hof_source`], regenerated with
/// `zio compile hof.zio -o hof.wire.json` from `assets/std`. The drift
/// guard contract test recompiles the source and byte-compares.
pub fn hof_artifact_wire() -> &'static str {
    include_str!("../assets/std/hof.wire.json")
}

/// Return the embedded canonical compiled core prelude artifact: the
/// wire JSON of [`stdlib_source`], regenerated with
/// `zio compile core.zio -o core.wire.json` from `assets/std`. The drift
/// guard contract test recompiles the source and byte-compares.
pub fn core_artifact_wire() -> &'static str {
    include_str!("../assets/std/core.wire.json")
}

/// Return the embedded canonical compiled S6b traversal artifact in compact
/// zero-dependency `ZBW1` binary wire format (materialized from
/// `assets/std/hof.zbw1.b64` at build time).
pub fn hof_artifact_zbw1() -> &'static [u8] {
    include_bytes!(concat!(env!("OUT_DIR"), "/hof.zbw1"))
}

/// Return the embedded canonical compiled core prelude artifact in compact
/// zero-dependency `ZBW1` binary wire format (materialized from
/// `assets/std/core.zbw1.b64` at build time).
pub fn core_artifact_zbw1() -> &'static [u8] {
    include_bytes!(concat!(env!("OUT_DIR"), "/core.zbw1"))
}

/// Return the optional embedded precompiled self-hosted compiler artifact in
/// `ZBW1` binary wire format (materialized from
/// `assets/compiler/compiler.zbw1.b64` at build time when present).
#[cfg(has_compiler_zbw1)]
pub fn compiler_artifact_zbw1() -> &'static [u8] {
    include_bytes!(concat!(env!("OUT_DIR"), "/compiler.zbw1"))
}

/// Return the optional embedded precompiled self-hosted compiler artifact in
/// `ZBW2` binary container format (materialized from
/// `assets/compiler/compiler.zbw2.b64` at build time when present).
#[cfg(has_compiler_zbw2)]
pub fn compiler_artifact_zbw2() -> &'static [u8] {
    include_bytes!(concat!(env!("OUT_DIR"), "/compiler.zbw2"))
}
