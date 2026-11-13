//! The Zio instruction runtime, split by responsibility:
//!
//! - `types`     — artifact model, opcodes, provenance, compiler bundle text
//! - `loader`    — source loading entry points (ADR-021 compiled path)
//! - `engine`    — the VM: frames, binding cells, the instruction loop
//! - `convert`   — module value <-> artifact, instruction <-> Value
//! - `wire`      — canonical JSON wire format with bounded validation
//! - `frontend`  — native `compiler/*` hooks and compiled-frontend install
//!
//! `crate::bytecode` remains the public façade: every historical
//! `crate::bytecode::*` path resolves here through its re-exports.

mod convert;
pub(crate) mod engine;
mod frontend;
mod loader;
pub(crate) mod scheduler;
#[cfg(test)]
mod tests;
mod types;
mod wire;

pub(crate) use convert::*;
pub use engine::*;
pub use frontend::*;
pub use loader::*;
pub use types::*;
pub(crate) use wire::*;
