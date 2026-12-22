//! The `zio` package's library face: the language core under one name.
//!
//! The core lives in the `zio-core` package: the host and engine crates
//! depend on it and this package's binary depends on them, so one
//! package holding both ends of that edge would be a cargo dependency
//! cycle. Re-exporting it here makes a single `zio` dependency provide
//! both the `zio` binary and the language API (`zio::bytecode`,
//! `zio::bootstrap`, `zio::harness`, …).

pub use zio_core::*;
