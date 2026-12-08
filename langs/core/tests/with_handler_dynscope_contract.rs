//! Native `with-handler` × outer dynamic scope behavior contract
//! (no `with-assembly` — the assembly face has its own file).
//!
//! L6 differential evidence (local://assembly-dynscope-probes.zio, fresh
//! CLI): a performed-and-delivered effect under a native `with-handler`
//! thunk, composed with an OUTER `:layer` dyn scope, refused at Return
//! with "return with an unclosed dynamic scope" — abort AND explicit
//! `(resume …)` clauses alike — while the ADR-088 `handle` prompt stays
//! green on the identical composition. These tests pin the REQUIRED
//! end state: both delivery faces compose with any outer dyn scope and
//! restore it, so the with-handler call entry keeps one coordinate
//! system with the frames it inherits.
//!
//! Baseline note: the two `outer_layer_*` cases are the L6 reds — on a
//! binary without the with-handler call-entry fix they fail with the
//! unclosed-dynamic-scope refusal; the controls are green throughout.
use zio_core::bootstrap::{self, ModuleRoots};
use zio_core::error::EvalError;
use zio_core::value::Value;

fn ctx() -> zio_core::context::EvalContext {
    bootstrap::language_context(ModuleRoots::empty()).expect("bootstrap")
}

fn run(
    ctx: &zio_core::context::EvalContext,
    name: &str,
    source: &str,
) -> Result<Value, EvalError> {
    zio_core::bytecode::run_source(ctx, name, source)
}

fn run_ok(source: &str) -> Value {
    run(&ctx(), "with-handler-dynscope", source)
        .expect("program must compile and run")
}

const COMMON: &str = r#"
(defgeneric describe (x))
(defmethod describe (x) "base")
(deflayer L ())
(defmethod describe (x) :in L "a")
"#;

/// Abort delivery (clause without `resume`): the outer layer method is
/// active inside the body, the effect delivers the clause's value, and
/// both the layer increment and the handler install restore exactly —
/// the same method table and the same unhandled-effect refusal the
/// defining context had.
#[test]
fn abort_delivery_composes_with_the_outer_layer_and_restores_it() {
    let source = format!(
        "{COMMON}\n\
(def pong (handler (:ping (n) (list :pong n))))\n\
(def out\n\
  (with-layers [L]\n\
    (with-handler pong\n\
      (fn [] [(describe 1) (perform :ping 7)]))))\n\
[(describe 1) out]\n"
    );
    let value = run_ok(&source);
    assert_eq!(
        format!("{value}"),
        r#"["base" (:pong 7)]"#,
        "abort delivery must compose with the outer layer and restore: {value}"
    );
    // The handler install restored too: the same effect is unhandled
    // one form later, on the context the program defined into.
    let context = ctx();
    run(&context, "setup", &source).expect("setup");
    let err = run(&context, "after", "(perform :ping 7)")
        .expect_err("the handler lane must restore after the abort delivery");
    let text = err.to_string().to_lowercase();
    assert!(
        text.contains("unhandled") || text.contains("no handle"),
        "the unhandled effect must be the typed refusal, got: {err}"
    );
}

/// Actual resume (clause with explicit `(resume …)`): the body
/// CONTINUES after the perform — the sealed `:before` prefix and the
/// resumed value both arrive — and the outer layer restores exactly.
#[test]
fn resumed_delivery_composes_with_the_outer_layer_and_restores_it() {
    let source = format!(
        "{COMMON}\n\
(def pong (handler (:ping (n) (resume (list :pong n)))))\n\
(def out\n\
  (with-layers [L]\n\
    (with-handler pong\n\
      (fn [] [(list :before) (perform :ping 7)]))))\n\
[(describe 1) out]\n"
    );
    let value = run_ok(&source);
    assert_eq!(
        format!("{value}"),
        r#"["base" [(:before) (:pong 7)]]"#,
        "resumed delivery must continue the body and restore the layer: {value}"
    );
}

/// Control (green throughout): the same resumed shape with no outer
/// dyn scope — the nested-run coordinate baseline.
#[test]
fn the_resumed_shape_without_an_outer_scope_stays_green() {
    let value = run_ok(
        r#"(def pong (handler (:ping (n) (resume (list :pong n)))))
(def out (with-handler pong (fn [] [(list :before) (perform :ping 7)])))
out
"#,
    );
    assert_eq!(format!("{value}"), r#"[(:before) (:pong 7)]"#);
}

/// Control (green throughout): the ADR-088 `handle` prompt composes
/// with the outer layer on the identical resumed shape — the coordinate
/// discipline the native face must match.
#[test]
fn the_handle_prompt_composes_with_the_outer_layer() {
    let source = format!(
        "{COMMON}\n\
(def out\n\
  (with-layers [L]\n\
    (handle [(list :before) (perform :ping 7)]\n\
      (:ping (n) (resume (list :pong n))))))\n\
out\n"
    );
    let value = run_ok(&source);
    assert_eq!(format!("{value}"), r#"[(:before) (:pong 7)]"#);
}
/// The abort face is UNIFORM across both entry faces: a clause that
/// returns without calling its resume continuation completes the
/// prompt — the with-handler form's value IS the clause value and the
/// thunk's remaining forms do not run — exactly the `handle` prompt's
/// completion. This is the semantic parity the same-frame call entry
/// exists to preserve.
#[test]
fn the_abort_face_completes_the_prompt_like_handle() {
    let handle = run_ok(
        r#"(def out (handle [(list :before) (perform :ping 7)]
                  (:ping (n) (list :pong n))))
out
"#,
    );
    assert_eq!(format!("{handle}"), r#"(:pong 7)"#);
    let native = run_ok(
        r#"(def pong (handler (:ping (n) (list :pong n))))
(def out (with-handler pong (fn [] [(list :before) (perform :ping 7)])))
out
"#,
    );
    assert_eq!(format!("{native}"), r#"(:pong 7)"#);
}
