//! The `.` dot faces on the COMPILED path (ADR-087 D6 / R-FFI-11):
//! `bytecode::run_source` is the CLI's own per-form compile→VM entry, so
//! every form here runs through the self-hosted compiler's zc-function-form
//! / zc-dot-* faces, not the AST evaluator. The deep face contract lives in
//! `dot_interop_macro_contract.rs` (meta face); this file pins only that the
//! same faces resolve identically when compiled — the head sugar, the
//! unbound selector, the bound references, and the fail-closed gate.

use std::rc::Rc;

use zio_core::bootstrap::{ModuleRoots, language_context};
use zio_core::bytecode;
use zio_core::context::EvalContext;
use zio_core::harness::{Capability, CapabilitySet};
use zio_core::value::Value;

fn context(granted: bool) -> Rc<EvalContext> {
    let ctx = Rc::new(language_context(ModuleRoots::empty()).expect("language context"));
    zio_js::interop::register(Rc::clone(&ctx));
    if granted {
        ctx.set_capabilities(CapabilitySet::from_bits([Capability::JsEngine]));
    }
    ctx
}

fn run(ctx: &EvalContext, source: &str) -> Result<Value, zio_core::error::EvalError> {
    bytecode::run_source(ctx, "dot-compiled.zio", source)
}

fn expects(ctx: &EvalContext, source: &str) -> Value {
    run(ctx, source).expect("evaluates")
}

#[test]
fn the_dot_faces_run_identically_through_the_compiled_frontend() {
    let ctx = context(true);
    // The setup: one engine, one object with a this-reading method.
    expects(
        &ctx,
        "(do (def e (js/new 0))
             (def obj (js/eval e \"({ n: 5, getN: function () { return this.n; } })\")))",
    );
    // Head sugar: (.method obj args…) compiles to the same (. obj (method))
    // expansion on the compiled path, methods bound to the receiver.
    assert_eq!(
        expects(&ctx, "(.getN obj)"),
        Value::Integer(5)
    );
    // The explicit chain spelling agrees.
    assert_eq!(
        expects(&ctx, "(. obj (getN))"),
        Value::Integer(5)
    );
    // The unbound selector reads the member on the target it is given.
    assert_eq!(
        expects(
            &ctx,
            "(funcall #'.getN (js/eval e \"({ n: 7, getN: function () { return this.n; } })\"))"
        ),
        Value::Integer(7)
    );
    // The bound faces — chain and dotted-symbol spellings — resolve once
    // at reference time and stay bound to the receiver they read.
    expects(&ctx, "(def bound #'(. obj getN))");
    expects(&ctx, "(def bound2 #'obj.getN)");
    assert_eq!(expects(&ctx, "(funcall bound)"), Value::Integer(5));
    assert_eq!(expects(&ctx, "(funcall bound2)"), Value::Integer(5));
    // A later property write never rebinds either spelling.
    expects(
        &ctx,
        "(js/set e obj \"getN\" (js/eval e \"(function () { return 9; })\"))",
    );
    assert_eq!(expects(&ctx, "(funcall bound)"), Value::Integer(5));
    assert_eq!(expects(&ctx, "(funcall bound2)"), Value::Integer(5));
}

#[test]
fn the_compiled_dot_chain_reads_and_calls_through_the_same_helpers() {
    let ctx = context(true);
    expects(
        &ctx,
        "(do (def e (js/new 0))
             (def deep (js/eval e \"({a: {b: {c: 42}}})\"))
             (def obj (js/eval e \"({helper: {base: 10, add(x) { return this.base + x; }}})\")))",
    );
    // Value position: a.b.c reads the property chain.
    assert_eq!(expects(&ctx, "deep.a.b.c"), Value::Integer(42));
    // Head position: the last member keeps its this binding.
    assert_eq!(expects(&ctx, "(obj.helper.add 3)"), Value::Integer(13));
    // Quote keeps the source spelling on both faces.
    assert_eq!(
        expects(&ctx, "'deep.a.b.c"),
        Value::Symbol("deep.a.b.c".into())
    );
    // A slashed name stays a module-qualified reference, never a chain.
    let error = run(&ctx, "demo.math/run").err().expect("refused");
    assert!(
        error.to_string().contains("symbol not found"),
        "{error}"
    );
}

#[test]
fn the_compiled_dot_faces_fail_closed_without_the_grant() {
    let ctx = context(false);
    for form in [
        "(.getN (js/eval (js/new 0) \"({ n: 1, getN: function () { return this.n; } })\"))",
        "(funcall #'.getN (js/eval (js/new 0) \"({ n: 1, getN: function () { return this.n; } })\"))",
        "(def b #'(. (js/eval (js/new 0) \"({ n: 1, getN: function () { return this.n; } })\") getN))",
        // The dotted-symbol face on a computed receiver: the receiver
        // spelling must bind first (`.getN` after a closing paren reads
        // as a separate form), so the alias carries the crossing.
        "(def b (let [o (js/eval (js/new 0) \"({ n: 1 })\")] #'o.getN))",
    ] {
        let error = run(&ctx, form).err().unwrap_or_else(|| panic!("{form} ran"));
        assert!(
            matches!(&error, zio_core::error::EvalError::CapabilityDenied { capability, .. }
                if capability.as_str() == "JsEngine"),
            "{form}: {error}"
        );
    }
}

#[test]
fn the_compiled_refusals_stay_typed() {
    let ctx = context(true);
    // A bare dot-initial symbol in value position reads only the value
    // slot: the selector exists only behind #' (Lisp-2).
    assert!(run(&ctx, ".getN").is_err());
    // A compound call head stays the D1 typed refusal on the compiled
    // path too — function values reach the call through funcall.
    let error = run(&ctx, "((function .getN) 1)").err().expect("refused");
    assert!(error.to_string().contains("compound call head"), "{error}");
    // A slashed dotted name is a module-qualified reference, never a
    // chain: with no module loaded it is a plain miss, not a JS crossing.
    let error = run(&ctx, "(def b #'demo.math/run)").err().expect("refused");
    assert!(
        error.to_string().contains("symbol not found"),
        "{error}"
    );
}

// ADR-087 §6.2: the compiled chain yields to the effective binding
// rules on both compile disciplines — a local alias inside one
// compiled unit, an earlier form's global value binding (per-form
// runtime lookup), and the native function slot of the full dotted
// name all shadow the chain exactly as the meta face's env walk does.
#[test]
fn the_compiled_chain_yields_to_bindings_on_both_disciplines() {
    let ctx = context(true);
    expects(
        &ctx,
        "(do (def e (js/new 0))
             (def deep (js/eval e \"({a: {b: {c: 42}}})\"))
             (def held (js/eval e \"({a: {b: {c: 7}}})\"))
             (def obj (js/eval e \"({helper: {base: 10, add(x) { return this.base + x; }}})\")))",
    );
    // One compiled unit: a local alias of a chain head shadows the
    // chain — the compile state knows the binding.
    assert_eq!(
        expects(&ctx, "(let [deep.a :alias] deep.a)"),
        Value::Keyword("alias".into())
    );
    // Per-form runtime lookup: the chain reads before any binding.
    assert_eq!(expects(&ctx, "held.a.b.c"), Value::Integer(7));
    // A def in an earlier form lands in the value slot; the later
    // form's compile sees it and the slot wins over the chain.
    expects(&ctx, "(def held.a :bound)");
    assert_eq!(expects(&ctx, "held.a"), Value::Keyword("bound".into()));
    // The native function slot: a defn of the full dotted name (an
    // earlier form) wins the head over the chain, and the bound
    // reference face reads the same slot.
    expects(&ctx, "(defn obj.helper.add [x] :fn)");
    assert_eq!(
        expects(&ctx, "(obj.helper.add 3)"),
        Value::Keyword("fn".into())
    );
    assert_eq!(
        expects(&ctx, "(funcall #'obj.helper.add 3)"),
        Value::Keyword("fn".into())
    );
}

// The whole-file discipline: one compile_source unit runs the chain
// faces exactly like the per-form path. The unit's own local alias
// shadows inside it; bindings from the executed unit reach later
// per-form reads. Same-unit defs of a dotted name follow the
// compile-file rule every compile-time sugar follows (the chain
// resolves at compile time, like macros and the .method head sugar).
#[test]
fn the_whole_file_unit_compiles_the_chain_faces_identically() {
    let ctx = context(true);
    let source = "(def e (js/new 0))\n\
                  (def deep (js/eval e \"({a: {b: {c: 42}}})\"))\n\
                  (def obj (js/eval e \"({helper: {base: 10, add(x) { return this.base + x; }}})\"))\n\
                  (defn via-unit [] (obj.helper.add 3))\n\
                  (def alias (let [deep.a :alias] deep.a))\n";
    let module =
        zio_core::bytecode::compile_source(&ctx, "dot-unit.zio", source).expect("compiles");
    zio_core::bytecode::execute_module(&ctx, &module).expect("runs");
    assert_eq!(
        run(&ctx, "deep.a.b.c").expect("value chain"),
        Value::Integer(42)
    );
    assert_eq!(run(&ctx, "(via-unit)").expect("head chain"), Value::Integer(13));
    assert_eq!(
        run(&ctx, "alias").expect("unit local alias"),
        Value::Keyword("alias".into())
    );
}
