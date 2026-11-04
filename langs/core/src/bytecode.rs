//! Self-hosted Zio instruction runtime (façade).
//!
//! The implementation lives in [`crate::vm`], split by responsibility;
//! this module re-exports it so every historical
//! `crate::bytecode::*` / `zio_core::bytecode::*` path keeps working.
//! The compiler in `langs/core/assets/compiler/compiler.zio` lowers Zio
//! source into the constant pool and opcode table this runtime
//! understands; `bootstrap_compiler` installs the interpreted frontend
//! bundle, `run_source`/`execute_module` run programs on the VM (the
//! ADR-021 default for scripts, the REPL, `require`, bundles and
//! harness sessions), and `self_build` performs the three-stage build
//! that proves the compiler compiles itself.

pub use crate::vm::*;
