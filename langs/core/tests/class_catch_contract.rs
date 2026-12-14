//! ADR-087 决定 2 class-catch contract: a `(catch <Class> ...)` clause
//! resolves its selector as an ordinary value BEFORE the protected body,
//! matches the projected kernel condition instance in WRITTEN order
//! (first match wins, interleaved with category clauses), and binds the
//! instance the match actually tested — eq?-identical with an explicit
//! `(error inst)`, projected exactly once per episode.
//!
//! Pinned on all three faces:
//! - bootstrap: the Rust special form (`do_try`, special/zos_forms.rs),
//! - meta: the source-defined evaluator (`zi-e-exit-step`,
//!   assets/interpreter/evaluator.zio, through the memoized
//!   `catch-match` mechanism),
//! - vm: the compiled handler table (vm/engine.rs catch/unwind walk).
//!
//! The wire schema of a mixed class+category handler table is pinned by
//! `vm::wire::tests::legacy_handler_category_json_still_decodes` — not
//! duplicated here.

use zio_core::bootstrap::{self, ModuleRoots};
use zio_core::interpreter;
use zio_core::value::Value;

fn ctx() -> zio_core::context::EvalContext {
    bootstrap::language_context(ModuleRoots::empty()).expect("bootstrap context")
}

fn bootstrap_face(source: &str) -> Result<Value, String> {
    bootstrap::eval_source(&ctx(), "class-catch.zio", source).map_err(|e| e.to_string())
}

fn meta_face(source: &str) -> Result<Value, String> {
    interpreter::eval_source(&ctx(), "class-catch.zio", source).map_err(|e| e.to_string())
}

fn vm_face(source: &str) -> Result<Value, String> {
    zio_core::bytecode::run_source(&ctx(), "class-catch.zio", source).map_err(|e| e.to_string())
}

fn faces() -> [(&'static str, fn(&str) -> Result<Value, String>); 3] {
    [
        ("bootstrap", bootstrap_face),
        ("meta", meta_face),
        ("vm", vm_face),
    ]
}

// ── 1. written order, mixed with category clauses ───────────────────────

#[test]
fn first_matching_clause_in_source_order_wins_on_every_face() {
    // The three-face pin for the historical AST defect: catch clauses
    // collected by a backward scan must match in WRITTEN order, mixed
    // with category clauses, in both directions.
    let cases = [
        // A later `any` must not shadow the earlier class clause.
        (
            "(do (defclass Boom (Error) ()) \
              (try (error (make-instance 'Boom)) \
                (catch Boom e :boom) \
                (catch any e :any)))",
            ":boom",
        ),
        // ... nor an earlier class clause shadow the later category that
        // actually matches.
        (
            "(do (defclass Boom (Error) ()) \
              (try (error (make-instance 'Boom)) \
                (catch DivisionByZero e :dz) \
                (catch Boom e :boom) \
                (catch error e :cat)))",
            ":boom",
        ),
        // Native division by zero: the standard class identity matches by
        // subclass through the Error root in written order.
        (
            "(try (/ 1 0) \
              (catch DivisionByZero e :dz) \
              (catch Error e :err))",
            ":dz",
        ),
        (
            "(try (/ 1 0) \
              (catch Error e :err) \
              (catch DivisionByZero e :dz))",
            ":err",
        ),
        // A category clause before an unrelated class clause beats the
        // catch-all `any` written after both.
        (
            "(do (defclass Boom (Error) ()) \
              (try (+ 1 \"x\") \
                (catch type-error e :cat) \
                (catch Boom e :cls) \
                (catch any e :any)))",
            ":cat",
        ),
    ];
    for (source, expected) in cases {
        let expected = Value::Keyword(expected.trim_start_matches(':').into());
        for (face, eval) in faces() {
            let value =
                eval(source).unwrap_or_else(|e| panic!("{face}: {expected:?} must win: {e}"));
            assert_eq!(value, expected, "{face}: first match in written order");
        }
    }
}

#[test]
fn lexical_class_value_selector_resolves_as_a_value_on_every_face() {
    // A selector that is a lexical class VALUE keeps ordinary value
    // resolution — never a compile-time eval — so a lexical alias works
    // on every face.
    let source = "(do (defclass Boom (Error) ()) \
                  (let ((K Boom)) \
                    (try (error (make-instance 'Boom)) (catch K e :hit))))";
    for (face, eval) in faces() {
        let value = eval(source).unwrap_or_else(|e| panic!("{face}: {e}"));
        assert_eq!(
            value,
            Value::Keyword("hit".into()),
            "{face}: lexical selector"
        );
    }
}

// ── 2. the bound instance ───────────────────────────────────────────────

#[test]
fn explicit_error_instance_keeps_identity_on_every_face() {
    // `(error inst)` delivers the ORIGINAL instance; the class clause
    // binds that same object (eq?-identical, ADR-087 决定 3 identity).
    let source = "(do (defclass Boom (Error) ()) \
                  (let ((i (make-instance 'Boom))) \
                    (try (error i) (catch Boom e (eq? e i)))))";
    for (face, eval) in faces() {
        let value = eval(source).unwrap_or_else(|e| panic!("{face}: {e}"));
        assert!(
            matches!(value, Value::Boolean(true)),
            "{face}: the clause binds the delivered instance itself: {value:?}"
        );
    }
}

#[test]
fn native_division_by_zero_message_is_plain_text_with_a_real_span_on_every_face() {
    // R-ERR-08: the projected :message is the bare text — no location
    // suffix ("at line ..."), no debug quotes — and :span carries the
    // division's own position. A second projection would mint a new
    // instance; the bound object is the one the match tested, so the
    // slots read off the binding are the projection's.
    let message_source = "(try (/ 1 0) (catch DivisionByZero e (slot-value e :message)))";
    let span_source = "(try (/ 1 0) (catch DivisionByZero e (get (slot-value e :span) :line)))";
    for (face, eval) in faces() {
        let message = eval(message_source).unwrap_or_else(|e| panic!("{face}: message probe: {e}"));
        assert_eq!(
            message,
            Value::String("division by zero".into()),
            "{face}: plain-text message"
        );
        let line = eval(span_source).unwrap_or_else(|e| panic!("{face}: span probe: {e}"));
        assert_eq!(
            line,
            Value::Integer(1),
            "{face}: the span is the error's own"
        );
    }
}

#[test]
fn unmatched_class_clause_propagates_and_finally_still_runs_on_every_face() {
    // A class clause whose selector does not match never swallows the
    // error: the original error propagates to the enclosing boundary,
    // and the finally clause of the skipped try still ran (R-ERR-07
    // discipline — cleanup on every exit).
    let source = "(do (defclass Boom (Error) ()) \
                  (def log nil) \
                  (set! log []) \
                  (let ((outer \
                    (try (try (/ 1 0) \
                           (catch Boom e :boom) \
                           (finally (set! log (conj log :finally)))) \
                      (catch division-by-zero e :outer)))) \
                    [outer log]))";
    for (face, eval) in faces() {
        let value = eval(source).unwrap_or_else(|e| panic!("{face}: {e}"));
        let text = format!("{value:?}");
        assert!(
            text.contains("outer"),
            "{face}: unmatched propagates: {text}"
        );
        assert!(text.contains("finally"), "{face}: finally ran: {text}");
    }
}

#[test]
fn finally_wraps_body_handler_and_success_paths_on_every_face() {
    // The finally clause runs exactly once on every exit, after the
    // matching handler, and does not abort an unmatched-type
    // propagation (covered above). Success path: body value survives.
    let source = "(do (def log nil) \
                  (set! log []) \
                  (try \
                    (do (set! log (conj log :body)) (/ 1 0)) \
                    (catch division-by-zero e (set! log (conj log :catch))) \
                    (finally (set! log (conj log :finally)))) \
                  [(try 1 (catch any e :unreached) \
                    (finally (set! log (conj log :success)))) log])";
    for (face, eval) in faces() {
        let value = eval(source).unwrap_or_else(|e| panic!("{face}: {e}"));
        let text = format!("{value:?}");
        assert!(
            text.contains("body") && text.contains("catch") && text.contains("finally"),
            "{face}: error path order body→catch→finally: {text}"
        );
        assert!(
            text.contains("success"),
            "{face}: finally on success: {text}"
        );
    }
}

// ── 3. only abortive errors enter the class table ───────────────────────

#[test]
fn ordinary_perform_reaches_the_table_only_as_unhandled_effect() {
    // A resumable `perform` is not an abortive error: with no handle in
    // scope it surfaces as the generic `unhandled-effect` category — the
    // performed condition class never becomes the catch table's
    // condition. (perform/handle are VM-only control forms — ADR-043
    // stage-0 refusals on the bootstrap and meta faces — so this pin
    // runs on the instruction VM alone; the handle delivery faces are
    // condition_delivery_contract.rs's.)
    let source = "(do (defclass Req (Condition) ()) \
                  (try (perform (make-instance 'Req)) \
                    (catch any e (get e :type))))";
    let value = vm_face(source).unwrap_or_else(|e| panic!("vm: {e}"));
    assert_eq!(
        value,
        Value::String("unhandled-effect".into()),
        "vm: unhandled perform is the generic category"
    );
}

#[test]
fn selector_not_under_the_error_root_is_refused_before_the_body_on_every_face() {
    // A class that resolves but is not under the kernel Error root gets
    // the typed selector rejection BEFORE the protected body — the body's
    // side effect never happens.
    let source = "(do (defclass Plain (TObject) ()) \
                  (def ran nil) \
                  (let ((outcome \
                    (try (set! ran :body-ran) 1 \
                      (catch Plain e :unreached)))) \
                    [outcome ran]))";
    for (face, eval) in faces() {
        let error =
            eval(source).expect_err(&format!("{face}: a non-Error class selector is refused"));
        assert!(
            error.contains("is not under the kernel Error root"),
            "{face}: {error}"
        );
    }
}
