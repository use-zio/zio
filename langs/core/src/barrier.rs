//! The continuation barrier (ADR-065; implementation contract frozen in
//! ADR-079 §9).
//!
//! A *continuation barrier* is the uniform wrapping domain for every
//! cross-host call boundary: the host calls Zio, or Zio calls a host
//! callback through a native face. The domain is the dynamic range from
//! the host call entry to its return.
//!
//! One contract, four gates (ADR-079 §9.7):
//!
//! * gate 1 — capture marking: a continuation captured inside a barrier
//!   domain records the domain that owns it.
//! * gate 2 — invoke-point rejection: invoking such a continuation after
//!   its domain exited is a typed rejection
//!   (`{:type :continuation-barrier :boundary <entry>}`).
//! * gate 3 — ownership: the run-token check (ADR-023 / 0.3 L6) stays
//!   independent; the capability exception never lifts it.
//! * gate 4 — representation: continuations have no mirror, JSON, or
//!   script value form (`Savability::Refused` and the FFI value
//!   boundaries).
//!
//! The barrier refuses exactly ONE action: invoking a continuation that
//! was captured inside a barrier domain after that domain exited. A
//! capture inside a domain stays legal, an in-domain synchronous
//! transfer stays legal (the `call_value` transfer channel is
//! unchanged), and a host callback's normal return and error propagation
//! are unchanged.

use std::cell::{Cell, RefCell};
use std::sync::atomic::Ordering;

// ADR-076/077: espidf (riscv32imc) has no AtomicU64 in std.
#[cfg(target_os = "espidf")]
use portable_atomic::AtomicU64;
#[cfg(not(target_os = "espidf"))]
use std::sync::atomic::AtomicU64;

use crate::error::SpanContext;

/// The host-entry vocabulary (ADR-079 §9.3). One word per FFI face; the
/// list grows when a face is added, and every face uses the same words
/// for the same kind of boundary.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Boundary {
    /// The Rust host's native-function callback face (`NativeFn`).
    HostCallback,
    /// The JavaScript face's registered-callback domain.
    JsCallback,
    /// The Python sidecar face (JSON text only).
    PySidecar,
    /// The WebAssembly export face (string / JSON text only).
    WasmExport,
    /// The C callback face (ADR-082 decision 6): C calls into Zio
    /// through a generated bridge callback. Tier1 forbids cross-thread
    /// callbacks, but the barrier domain is the same dynamic range.
    CCallback,
}

impl Boundary {
    /// The stable keyword of the host entry. This word is what the
    /// rejection carries (ADR-079 §9.3) — the same word on every FFI
    /// face, so a host can switch on it.
    pub fn keyword(self) -> &'static str {
        match self {
            Boundary::HostCallback => ":host-callback",
            Boundary::JsCallback => ":js-callback",
            Boundary::PySidecar => ":py-sidecar",
            Boundary::WasmExport => ":wasm-export",
            Boundary::CCallback => ":c-callback",
        }
    }
}

/// The whole vocabulary, in the ADR-079 §9.3 order. ADR-082 decision 6
/// appends the C callback face; the original four words are unchanged.
pub const BOUNDARIES: [Boundary; 5] = [
    Boundary::HostCallback,
    Boundary::JsCallback,
    Boundary::PySidecar,
    Boundary::WasmExport,
    Boundary::CCallback,
];

/// Monotonic domain identity. Global (not thread-local): the identity
/// must never be reused, and a continuation may outlive the thread that
/// captured it.
static DOMAIN_SEQ: AtomicU64 = AtomicU64::new(1);

thread_local! {
    /// The stack of ACTIVE barrier domains, innermost last.
    static DOMAINS: RefCell<Vec<Domain>> = const { RefCell::new(Vec::new()) };
    /// The session capability exception (ADR-079 §9.4): the host declared
    /// that this session MAY re-enter a continuation captured inside a
    /// barrier domain, promising that both ends keep compatible stack
    /// representations. It lifts the gate-2 refusal ONLY — gate 3 (run
    /// ownership) stays independent, so a cross-run invoke is still
    /// refused by ownership even with the exception on.
    static ESCAPE_ALLOWED: Cell<bool> = const { Cell::new(false) };
}

/// An entered barrier domain.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Domain {
    /// The unique identity of this domain activation.
    pub id: u64,
    /// Which host entry opened it.
    pub boundary: Boundary,
}

/// The mark a continuation carries when it was captured inside a barrier
/// domain (gate 1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoundaryMark {
    /// The host entry that owns the domain.
    pub boundary: Boundary,
    /// The domain identity — the "is it still open?" probe at gate 2.
    pub domain: u64,
    /// The capture point's location (ADR-079 §9.3: the rejection lands
    /// on the capture point, R-ERR-02).
    pub span: SpanContext,
}

/// Guard for an entered barrier domain: dropping it closes the domain
/// (the dynamic range ends with the host call's return).
#[derive(Debug)]
pub struct DomainGuard {
    id: u64,
}

impl Drop for DomainGuard {
    fn drop(&mut self) {
        close(self.id);
    }
}

/// Open a barrier domain: the dynamic range from a host call entry to
/// its return. Nested domains stack; the innermost one owns a capture.
pub fn enter(boundary: Boundary) -> DomainGuard {
    let id = DOMAIN_SEQ.fetch_add(1, Ordering::Relaxed);
    DOMAINS.with(|domains| {
        domains.borrow_mut().push(Domain { id, boundary });
    });
    DomainGuard { id }
}

/// Close a domain. Idempotent: an explicit close followed by the
/// guard's drop must not unbalance the stack.
fn close(id: u64) {
    DOMAINS.with(|domains| {
        let mut domains = domains.borrow_mut();
        if let Some(index) = domains.iter().rposition(|domain| domain.id == id) {
            domains.remove(index);
        }
    });
}

/// The innermost active domain, if any. A capture inside a host call
/// belongs to this one.
pub fn current() -> Option<Domain> {
    DOMAINS.with(|domains| domains.borrow().last().copied())
}

/// Whether the domain with `id` is still open. A continuation whose
/// domain exited is out of bounds (gate 2).
pub fn is_active(id: u64) -> bool {
    DOMAINS.with(|domains| domains.borrow().iter().any(|domain| domain.id == id))
}

/// The session capability exception (ADR-079 §9.4).
pub fn escape_allowed() -> bool {
    ESCAPE_ALLOWED.with(|cell| cell.get())
}

/// Publish the session capability exception; returns the previous value
/// so the caller can restore it when the session's run ends.
pub fn set_escape_allowed(allowed: bool) -> bool {
    ESCAPE_ALLOWED.with(|cell| cell.replace(allowed))
}
