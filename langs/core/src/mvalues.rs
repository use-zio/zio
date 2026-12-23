//! Multiple Values register (ADR-050).
//!
//! The return protocol's delivery channel: `values` delivery SETS the
//! register, function-call ENTRY clears it, the multiple-value contexts
//! (`multiple-value-bind` / `multiple-value-list` / `nth-value` /
//! `multiple-value-call`) take-and-clear it. A `None` register means the
//! last delivery was a plain single value — the consumer falls back to
//! the primary on the stack. Non-local exits clear the register first;
//! continuation resume then re-delivers the full value vector from the
//! continuation snapshot — multiple values DO survive a call-cc round
//! trip via the reentry channel. Effect completions transfer the live
//! delivery into their pending target before running unwind cleanups.
//!
//! Thread-local because the VM run loop, the AST evaluator and the
//! bootstrap meta evaluator all live on the evaluating thread (the same
//! precedent as the ADR-043 S2 scheduler registry). Nothing here is
//! public beyond the three faces' delivery/consumption helpers.

use std::cell::Cell;
use std::sync::Arc;

use im::Vector;

use crate::value::Value;

thread_local! {
    static HAS_PENDING: Cell<bool> = const { Cell::new(false) };
    static VALUES_PENDING: Cell<Option<Arc<Vector<Value>>>> = const { Cell::new(None) };
}

/// Call-entry / non-local-exit delivery: the last delivery is no longer
/// pending. ADR-050 §3 — this is what bounds the register's staleness.
#[inline]
pub fn clear() {
    if HAS_PENDING.with(Cell::get) {
        HAS_PENDING.with(|flag| flag.set(false));
        VALUES_PENDING.with(|cell| cell.set(None));
    }
}

/// `values` delivery (n != 1): the full value vector rides the register
/// while the primary returns through the ordinary value channel.
pub fn set(values: Vector<Value>) {
    HAS_PENDING.with(|flag| flag.set(true));
    VALUES_PENDING.with(|cell| cell.set(Some(Arc::new(values))));
}

/// Consumer-side read-and-clear: `Some` when the last delivery carried
/// multiple values, `None` for the single-value fast path.
/// The live register content, without consuming it (ADR-073: the
/// continuation snapshot carries this state; the live delivery stays
/// on the register for the current run).
pub fn peek() -> Option<Arc<Vector<Value>>> {
    if !HAS_PENDING.with(Cell::get) {
        return None;
    }
    // Cell<Option<Arc<_>> is not Copy — take and put back.
    let current = VALUES_PENDING.with(Cell::take);
    if current.is_some() {
        let restore = current.clone();
        VALUES_PENDING.with(|cell| cell.set(restore));
    }
    current
}

pub fn take() -> Option<Arc<Vector<Value>>> {
    if !HAS_PENDING.with(Cell::get) {
        return None;
    }
    HAS_PENDING.with(|flag| flag.set(false));
    VALUES_PENDING.with(Cell::take)
}

/// The register's current length for debug display (`v1; v2; …` at the
/// top-level exit). Reading does not clear: the exit display observes the
/// protocol without consuming it.
pub fn peek_len() -> Option<usize> {
    peek().map(|values| values.len())
}

/// Format the top-level exit display from the live register (ADR-050 §7):
/// `Some(1..)` renders `v1; v2; …` from the real delivery; `None` or a
/// single value leaves the ordinary single-value rendering untouched.
pub fn exit_display(primary: &Value) -> String {
    match take() {
        Some(values) if values.len() > 1 => {
            let parts: Vec<String> = values.iter().map(Value::to_string).collect();
            parts.join("; ")
        }
        _ => primary.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peek_len_does_not_clear_pending_values() {
        clear();
        assert_eq!(peek_len(), None);
        let mut vals = Vector::new();
        vals.push_back(Value::Integer(1));
        vals.push_back(Value::Integer(2));
        set(vals);
        assert_eq!(peek_len(), Some(2));
        assert_eq!(peek_len(), Some(2));
        let taken = take().expect("pending values must remain after peek_len");
        assert_eq!(taken.len(), 2);
        assert_eq!(peek_len(), None);
    }
}
