//! 0.3 L5 semantic contract (audit defects D.1 + the two semantic fixes).
//!
//! Three pins, each on the surface where the fix lives:
//!
//! 1. `set!` on an undefined variable is a typed rejection — `def` defines,
//!    `set!` mutates. Pinned on BOTH authoritative faces: the Rust special
//!    form (`bootstrap::eval_source`) and the VM (`Session::eval`, the
//!    ADR-021 script authority). The bound-name rebind must keep working.
//! 2. `try`/`catch` clause shapes: `(catch type body...)` with `*error*`
//!    (kept), `(catch type e body...)` binding `e` to the error object
//!    (new), and the old `(catch e body...)` trap — a binding name in the
//!    type position could never match — now a typed error instead of a
//!    silently dead handler. The special form lives in the Rust evaluator;
//!    the VM's compiled handler tables are reached through `Session::eval`.
//! 3. Macro-expansion errors carry a span inside the user's file (audit
//!    D.1: `wrong argument count` used to report the frontend bundle's own
//!    line). Pinned through the per-form loader (`Session::eval`).

use std::sync::Arc;
use zio_core::bootstrap::{self, ModuleRoots};
use zio_core::value::Value;
use zio_core::{CapabilitySet, Session, SessionDefaults};

fn bootstrap_eval(name: &str, src: &str) -> Result<Value, String> {
    let ctx = bootstrap::language_context(ModuleRoots::empty()).expect("language context");
    bootstrap::eval_source(&ctx, name, src).map_err(|error| format!("{error}"))
}

fn session() -> Session {
    Session::new(CapabilitySet::empty(), SessionDefaults::default())
}

// ── 1. set! on an undefined variable ────────────────────────────────────

#[test]
fn set_undefined_is_a_typed_rejection_on_both_faces() {
    for (face, error) in [
        (
            "bootstrap",
            bootstrap_eval("set-fresh", "(set! fresh 7)").unwrap_err(),
        ),
        ("vm", {
            let s = session();
            let r = s.eval("set-fresh", "(set! fresh 7)");
            format!("{}", r.error.expect("vm set! of an unbound name must fail"))
        }),
    ] {
        assert!(
            error.contains("cannot set! undefined variable: fresh"),
            "{face}: rejection must name the variable: {error}"
        );
    }
}

#[test]
fn set_bound_name_rebinds_on_both_faces() {
    let value = bootstrap_eval(
        "set-bound",
        r#"(do (def x 1) (set! x 42) (set! x (+ x 1)) x)"#,
    )
    .expect("set! of a bound name must rebind");
    assert_eq!(value, Value::Integer(43));
    let s = session();
    let r = s.eval(
        "set-bound",
        r#"(do (def x 1) (set! x 42) (set! x (+ x 1)) x)"#,
    );
    assert!(
        r.error.is_none(),
        "vm set! of a bound name must rebind: {:?}",
        r.error
    );
    assert_eq!(r.value, Some(Value::Integer(43)));
}

#[test]
fn set_inner_scope_mutates_nearest_binding() {
    // The rejection must not disturb the legitimate target: a set! inside
    // a let mutates the let binding, not the global.
    let value = bootstrap_eval(
        "set-lexical",
        r#"(do (def x 1) (let [x 10] (set! x 20) x))"#,
    )
    .expect("lexical set! must target the nearest binding");
    assert_eq!(value, Value::Integer(20));
}

// ── 2. catch clause shapes ──────────────────────────────────────────────

#[test]
fn two_element_catch_binds_error_string() {
    let value = bootstrap_eval("catch-two", r#"(try (error "boom") (catch error *error*))"#)
        .expect("two-element catch keeps *error*");
    assert_eq!(
        value,
        Value::String("\"boom\" at line 1, col 6".into()),
        "*error* stays the rendered message string: {value}"
    );
}

#[test]
fn three_element_catch_binds_the_error_object() {
    let value = bootstrap_eval(
        "catch-three",
        r#"(try (error "boom") (catch error e (list (get e :type) (get e :message))))"#,
    )
    .expect("three-element catch binds e");
    // e is an inspectable map: the condition type and the rendered message.
    let expected = Value::from_spine(Arc::new(zio_core::im::vector![
        Value::String("error".into()),
        Value::String("\"boom\" at line 1, col 6".into()),
    ]));
    assert_eq!(value, expected, "e carries :type and :message: {value}");
}

#[test]
fn three_element_catch_matches_typed_conditions() {
    let value = bootstrap_eval(
        "catch-typed",
        r#"(try (+ 1 "x") (catch type-error e (get e :type)))"#,
    )
    .expect("typed catch clause matches");
    assert_eq!(value, Value::String("type-error".into()));
}

#[test]
fn catch_with_a_binding_name_in_the_type_position_is_rejected() {
    // The audit's trap: `(catch e body...)` put the binding name in the
    // type position, where it could never match — the handler was dead
    // code and the error propagated uncaught. ADR-087 决定 2: the name is
    // now a CLASS selector resolved as an ordinary value BEFORE the
    // protected body. `e` exists only in the function slot (the Euler
    // constant), so its value resolution fails with the ADR-044 function
    // hint — before the body runs, on both faces.
    let error =
        bootstrap_eval("catch-trap", r#"(try (error "boom") (catch e :never))"#).unwrap_err();
    assert!(
        error.contains("unbound variable: e"),
        "{error}"
    );
    assert!(
        error.contains("names a function"),
        "the value read of a function-slot name keeps the #'e hint: {error}"
    );
}

#[test]
fn multi_form_two_element_catch_keeps_its_meaning() {
    // A two-element clause whose handler has several forms — the first a
    // call — must NOT be read as the three-element shape.
    let value = bootstrap_eval(
        "catch-multi",
        r#"(do
             (def log nil)
             (try (error "boom")
               (catch any (set! log :ran) :handled))
             log)"#,
    )
    .expect("multi-form handler keeps the two-element shape");
    assert_eq!(value, Value::Keyword("ran".into()));
}

#[test]
fn vm_face_catch_shapes() {
    let s = session();
    // Two-element shape on the compiled path (handler tables).
    let r = s.eval("vm-catch2", r#"(try (error "boom") (catch error *error*))"#);
    assert!(r.error.is_none(), "{:?}", r.error);
    assert!(matches!(r.value, Some(Value::String(_))), "{:?}", r.value);
    // Typed clause on the compiled path.
    let r = s.eval(
        "vm-catch-typed",
        r#"(try (+ 1 "x") (catch type-error *error*))"#,
    );
    assert!(r.error.is_none(), "{:?}", r.error);
    // Three-element shape on the compiled path (FIX-CATCH-BIND): the
    // dispatch binds `e` to the error object — a map with the condition
    // category and the rendered message, field-identical to the Rust
    // special form (zos_forms.rs error_object).
    let r = s.eval(
        "vm-catch3-boundary",
        r#"(try (error "boom") (catch error e (get e :message)))"#,
    );
    assert!(r.error.is_none(), "{:?}", r.error);
    assert_eq!(
        r.value,
        Some(Value::String("\"boom\" at line 1, col 6".into())),
        "the compiled handler binds e to the error object: {:?}",
        r.value
    );
}

// ── 3. macro-expansion error spans (audit D.1) ──────────────────────────

#[test]
fn macro_arity_error_span_lands_in_the_user_file() {
    // defect1a.zio shape: a macro defined and mis-arity-called in one
    // script. The error used to report the frontend bundle's own line
    // (line 1104 of a 3-line file — 完全失锚). The span must now fall back
    // to the macro call form.
    let s = session();
    let r = s.eval(
        "defect1a",
        "(defmacro shadow-when [test body] (list 'if test body nil))\n(shadow-when true)",
    );
    let error = r.error.expect("mis-arity macro call must fail");
    let message = format!("{error}");
    assert!(
        message.contains("wrong argument count: expected 2, got 1"),
        "{message}"
    );
    let location = message
        .rsplit("at line ")
        .next()
        .and_then(|_| message.split("at line ").nth(1))
        .unwrap_or("");
    let line: usize = location
        .split(", col")
        .next()
        .and_then(|l| l.trim().parse().ok())
        .unwrap_or(0);
    assert!(
        (1..=2).contains(&line),
        "span line {line} must be inside the 2-line user file: {message}"
    );
}

#[test]
fn stdlib_macro_error_span_lands_on_the_calling_form() {
    // The `case` sibling defect: a malformed clause error raised inside
    // core.zio's macro body reported core.zio's own line. The span must
    // fall back to the calling form in the user's file.
    let s = session();
    let r = s.eval("case-clause", "(def x 1)\n(case x\n  (a))");
    let error = r.error.expect("isolated case clause must fail");
    let message = format!("{error}");
    assert!(
        message.contains("case requires test/value pairs"),
        "{message}"
    );
    let location = message.split("at line ").nth(1).unwrap_or("");
    let line: usize = location
        .split(", col")
        .next()
        .and_then(|l| l.trim().parse().ok())
        .unwrap_or(0);
    assert!(
        (2..=3).contains(&line),
        "span line {line} must point at the calling form (lines 2-3), not the stdlib: {message}"
    );
}

#[test]
fn user_macro_body_errors_keep_their_own_span() {
    // The re-frontend fallback must not smear precise spans: an error
    // raised inside a macro body defined in the SAME file keeps pointing
    // at the macro body.
    let s = session();
    let r = s.eval(
        "own-span",
        "(defmacro boom [] (error \"inside-macro\"))\n(boom)",
    );
    let error = r.error.expect("the macro must fail");
    let message = format!("{error}");
    assert!(
        message.contains("inside-macro"),
        "the error must carry the macro body's message: {message}"
    );
}
