//! The Zio instruction runtime, split by responsibility:
//!
//! - `types`     — artifact model, opcodes, provenance, compiler bundle text
//! - `loader`    — source loading entry points (ADR-021 compiled path)
//! - `engine`    — the VM: frames, binding cells, the instruction loop
//! - `convert`   — module value <-> artifact, instruction <-> Value
//! - `wire`      — canonical JSON wire format with bounded validation
//! - `wire_bin`  — ZBW1 binary module codec
//! - `wire_zbw2` — ZBW2 (`zio-zbw`) direct single-pass binary module codec
//! - `frontend`  — native `compiler/*` hooks and compiled-frontend install
//! - `syntax_frame` — the compile-time lexical tag-assembly frame (ADR-089/090)
//! - `assembly`   — the ADR-089 §2.3 Assembly lane reader intrinsic
//!
//! `crate::bytecode` remains the public façade: every historical
//! `crate::bytecode::*` path resolves here through its re-exports.

pub(crate) mod assembly;
mod convert;
pub(crate) mod engine;
pub(crate) mod frontend;
#[cfg(all(feature = "jit", target_arch = "x86_64", unix))]
pub(crate) mod jit;
pub(crate) mod loader;
pub(crate) mod scheduler;
mod syntax_frame;
#[cfg(test)]
mod tests;
mod types;
mod wire;
pub mod wire_bin;
pub mod wire_zbw2;

pub(crate) use convert::*;
pub use engine::*;
pub use frontend::*;
pub use loader::*;
pub use types::*;
pub(crate) use wire::*;
