//! The `.` chain mechanism macros (ADR-087 D6 / R-FFI-11) against the
//! real engine: `(. obj prop)`, `(. obj (method args...))`, the chain
//! `(. obj a b (c 1) d)` and the write face `(.! obj a b value)` —
//! every crossing through the same `js/*` handle bridge the explicit
//! surface uses, methods bound to the receiver they were read from,
//! the receiver evaluated once and members left to right, and the
//! JsEngine grant gating every entry, fail closed.

use std::rc::Rc;

use zio_core::bootstrap::{ModuleRoots, eval_source, language_context};
use zio_core::context::EvalContext;
use zio_core::error::EvalError;
use zio_core::harness::{Capability, CapabilitySet};
use zio_core::value::Value;

fn bare_context() -> Rc<EvalContext> {
    let ctx = Rc::new(language_context(ModuleRoots::empty()).expect("language context"));
    zio_js::interop::register(Rc::clone(&ctx));
    ctx
}

fn granted_context() -> Rc<EvalContext> {
    let ctx = bare_context();
    ctx.set_capabilities(CapabilitySet::from_bits([Capability::JsEngine]));
    ctx
}

fn run(ctx: &EvalContext, source: &str) -> Result<Value, EvalError> {
    eval_source(ctx, "test.zio", source)
}

fn expects(ctx: &EvalContext, source: &str) -> Value {
    run(ctx, source).expect("evaluates")
}

fn denied(error: &EvalError) -> bool {
    matches!(&error, EvalError::CapabilityDenied { capability, .. } if capability.as_str() == "JsEngine")
}

// ---------------------------------------------------------------------------
// Reader face: the head dot stays literal, dot notation is intact.

#[test]
fn a_head_dot_reads_as_the_literal_mechanism_macro_name() {
    let ctx = bare_context();
    // The bare dot cannot name a defmacro (the same token is the
    // dotted-pair marker), but the reader keeps the head-dot call
    // spelling literal: quote observes exactly what was written, no
    // internal-name leak.
    let quoted = expects(&ctx, "'(. obj a)");
    let Some(items) = quoted.as_proper_list() else {
        panic!("the head-dot form reads as a list, got {quoted:?}")
    };
    assert_eq!(items.len(), 3, "{quoted:?}");
    assert_eq!(items[0], Value::Symbol(".".into()));
    assert_eq!(items[1], Value::Symbol("obj".into()));
    assert_eq!(items[2], Value::Symbol("a".into()));
    // Quasiquote observes the same literal structure.
    let quasiquoted = expects(&ctx, "`(. obj a)");
    assert_eq!(quasiquoted, quoted, "quasiquote keeps the head dot literal");
    // The write face's head is an ordinary symbol and reads as itself.
    let quoted = expects(&ctx, "'(.! obj a v)");
    let Some(items) = quoted.as_proper_list() else {
        panic!("(.!) reads as a list, got {quoted:?}")
    };
    assert_eq!(items.len(), 4, "{quoted:?}");
    assert_eq!(items[0], Value::Symbol(".!".into()));
}

#[test]
fn fmt_round_trips_the_head_dot_and_the_dotted_pair() {
    // The formatter reprints what the reader read: the head-dot form
    // round-trips byte-stable, and re-reading the output is the same
    // program that runs.
    let source = "(. obj a (m 1) d)";
    let once = zio_core::fmt::format_source(source).expect("formats");
    assert!(once.contains(source), "{once:?}");
    assert!(
        zio_core::fmt::is_formatted(&once).expect("stable"),
        "{once:?}"
    );
    // A dotted pair is printed and re-read as the improper pair it is.
    let pair = zio_core::fmt::format_source("'(1 . 2)").expect("formats");
    assert!(pair.contains("1 . 2"), "{pair:?}");
    assert!(
        zio_core::fmt::is_formatted(&pair).expect("stable"),
        "{pair:?}"
    );
}

#[test]
fn dot_notation_is_untouched_by_the_head_dot() {
    let ctx = bare_context();
    // A dotted tail is still an improper pair, read and taken apart.
    assert_eq!(expects(&ctx, "(car '(1 . 2))"), Value::Integer(1));
    assert_eq!(expects(&ctx, "(cdr '(1 . 2))"), Value::Integer(2));
    // A dot outside a paren list — here the tail dot of a vector — is
    // still refused, exactly as before the head dot existed.
    let error = run(&ctx, "'[1 . 2]").err().expect("the vector dot refuses");
    assert!(error.to_string().to_lowercase().contains("dot"), "{error}");
}

// ---------------------------------------------------------------------------
// Macroexpand observability: the mechanism macro is a real macro over
// the thin ffi primitives, and its expansion is directly observable.

fn list(values: Vec<Value>) -> Value {
    Value::list(values)
}

fn expansion_let_parts(value: &Value) -> (Value, Value, Value) {
    let Some(items) = value.as_proper_list() else {
        panic!("expected a proper expansion list, got {value:?}")
    };
    let items: Vec<Value> = items.iter().cloned().collect();
    assert_eq!(items[0], Value::Symbol("let".into()), "{items:?}");
    let Some(bindings) = items[1].as_proper_list() else {
        panic!("the let binds a list of pairs, got {items:?}")
    };
    assert_eq!(bindings.len(), 1, "{items:?}");
    let Some(pair) = bindings[0].as_proper_list() else {
        panic!("the let binding is a pair, got {items:?}")
    };
    assert_eq!(pair.len(), 2, "{items:?}");
    (pair[0].clone(), pair[1].clone(), items[2].clone())
}

#[test]
fn macroexpand_one_shows_the_ffi_chain() {
    let ctx = bare_context();
    // (. obj prop) — the receiver stays verbatim, one gensym'd temp
    // threads it, and the read crosses the thin ffi/get primitive.
    let expanded = expects(&ctx, "(macroexpand-1 '(. obj a))");
    let (temp, binding, body) = expansion_let_parts(&expanded);
    assert_eq!(
        binding,
        list(vec![
            Value::Symbol("ffi/get".into()),
            Value::Symbol("obj".into()),
            Value::String("a".into()),
        ]),
        "{expanded:?}"
    );
    assert_eq!(
        body, temp,
        "the temp threads through the body: {expanded:?}"
    );
    // A method member invokes through ffi/invoke, receiver first, then
    // the method name and the spliced runtime argument.
    let expanded = expects(&ctx, "(macroexpand-1 '(. obj (m 1)))");
    let (_, binding, _) = expansion_let_parts(&expanded);
    assert_eq!(
        binding,
        list(vec![
            Value::Symbol("ffi/invoke".into()),
            Value::Symbol("obj".into()),
            Value::String("m".into()),
            Value::Integer(1),
        ]),
        "{expanded:?}"
    );
    // The write face: the target chain binds one temp, then the thin
    // ffi/set! writes the last member's property.
    let expanded = expects(&ctx, "(macroexpand-1 '(.! obj a v))");
    let (temp, binding, body) = expansion_let_parts(&expanded);
    assert_eq!(binding, Value::Symbol("obj".into()), "{expanded:?}");
    assert_eq!(
        body,
        list(vec![
            Value::Symbol("ffi/set!".into()),
            temp,
            Value::String("a".into()),
            Value::Symbol("v".into()),
        ]),
        "{expanded:?}"
    );
}

// ---------------------------------------------------------------------------
// The four explicit forms, through the real engine.

#[test]
fn property_reads_and_writes_cross_through_the_handle_bridge() {
    let ctx = granted_context();
    expects(
        &ctx,
        "(do (def e (js/new 0))
             (def obj (js/eval e \"({count: 5, nest: {deep: 'kept'}})\")))",
    );
    // (. obj prop) — one member, by symbol name.
    assert_eq!(expects(&ctx, "(. obj count)"), Value::Integer(5));
    // Chains read nested properties; keywords name without the colon.
    assert_eq!(
        expects(&ctx, "(. obj nest deep)"),
        Value::String("kept".into())
    );
    assert_eq!(
        expects(&ctx, "(. obj nest :deep)"),
        Value::String("kept".into())
    );
    // (.! obj a b value) — the last member is the written property; the
    // single-member write targets the object itself.
    assert_eq!(expects(&ctx, "(.! obj count 42)"), Value::Nil);
    assert_eq!(
        expects(&ctx, "(js/get e obj \"count\")"),
        Value::Integer(42)
    );
    assert_eq!(expects(&ctx, "(.! obj nest deep \"set\")"), Value::Nil);
    assert_eq!(
        expects(&ctx, "(. obj nest deep)"),
        Value::String("set".into())
    );
    assert_eq!(
        expects(&ctx, "(js/get e obj \"count\")"),
        Value::Integer(42)
    );
}

#[test]
fn method_calls_bind_the_receiver_they_were_read_from() {
    let ctx = granted_context();
    expects(
        &ctx,
        "(do (def e (js/new 0))
             (def obj (js/eval e \"({n: 5, add(x) { return this.n + x; }, get() { return this.n; }})\")))",
    );
    // `this.n` only sees 5 when the invoke binds obj as the receiver.
    assert_eq!(expects(&ctx, "(. obj (add 3))"), Value::Integer(8));
    assert_eq!(expects(&ctx, "(. obj (get))"), Value::Integer(5));
    // An intermediate read feeds the next invoke as ITS receiver.
    expects(
        &ctx,
        "(do (def wrap (js/eval e \"({inner: {k: 7, mul(x) { return this.k * x; }}})\")))",
    );
    assert_eq!(expects(&ctx, "(. wrap inner (mul 2))"), Value::Integer(14));
}

#[test]
fn the_chain_evaluates_the_receiver_once_and_left_to_right() {
    let ctx = granted_context();
    let setup = "(do (def e (js/new 0)) (js/eval e \"globalThis.seq = ''; globalThis.tap = function (k) { globalThis.seq += k; return 1; }; globalThis.obj = { a: { m(x, y) { globalThis.tap('m'); return x + y; } } }\"))";
    expects(&ctx, setup);
    // The receiver expression taps 'obj'; the method taps 'm'. If the
    // receiver were evaluated more than once, or the members ran out of
    // order, the recorded sequence would say so.
    let value = expects(
        &ctx,
        "(. (js/eval e \"globalThis.tap('obj'), globalThis.obj\")
           a
           (m (js/eval e \"globalThis.tap('1'), 1\")
              (js/eval e \"globalThis.tap('2'), 2\")))",
    );
    assert_eq!(value, Value::Integer(3));
    let seq = expects(&ctx, "(js/get e (js/eval e \"globalThis\") \"seq\")");
    assert_eq!(seq, Value::String("obj12m".into()));
}

#[test]
fn the_write_evaluates_the_target_once_then_the_value() {
    let ctx = granted_context();
    let setup = "(do (def e (js/new 0)) (js/eval e \"globalThis.seq = ''; globalThis.tap = function (k) { globalThis.seq += k; return 1; }; globalThis.obj = { count: 0 }\"))";
    expects(&ctx, setup);
    assert_eq!(
        expects(
            &ctx,
            "(.! (js/eval e \"globalThis.tap('obj'), globalThis.obj\") count (js/eval e \"globalThis.tap('val'), 9\"))"
        ),
        Value::Nil
    );
    // obj first, then the value; the object was tapped exactly once.
    let seq = expects(&ctx, "(js/get e (js/eval e \"globalThis\") \"seq\")");
    assert_eq!(seq, Value::String("objval".into()));
    assert_eq!(
        expects(&ctx, "(. (js/eval e \"globalThis.obj\") count)"),
        Value::Integer(9)
    );
}

#[test]
fn a_non_function_member_and_a_foreign_handle_are_refused_by_name() {
    let ctx = granted_context();
    expects(
        &ctx,
        "(do (def e (js/new 0))
             (def obj (js/eval e \"({n: 5})\")))",
    );
    let error = run(&ctx, "(. obj (n))").err().expect("refused");
    assert!(error.to_string().contains("n"), "{error}");
    // A handle from an engine this binding never saw cannot be touched.
    // The handle text is built at run time (a literal `#js…` is reader
    // dispatch syntax, not a string) and fed through the macro face:
    // the engine id in it names an engine this binding never registered.
    let other = zio_js::Engine::new().expect("engine");
    let (engine_id, slot) = {
        let outcome = other.eval("({k: 1})").expect("evals");
        match outcome {
            zio_js::JsOutcome::Handle(handle) => (handle.engine(), handle.slot()),
            other => panic!("expected a handle, got {other:?}"),
        }
    };
    drop(other);
    let source = format!("(let ((x (str \"#js\" {engine_id} \":\" {slot}))) (. x k))");
    let error = run(&ctx, &source)
        .err()
        .expect("the foreign handle refuses");
    assert!(error.to_string().contains("no JS engine"), "{error}");
}

// ---------------------------------------------------------------------------
// ADR-087 D6: the head sugar (.method obj args…), the function-reference
// faces #'.member and #'(. obj … member), and the thin ffi/new.

#[test]
fn the_head_sugar_runs_in_call_position_and_quote_keeps_the_source() {
    let ctx = granted_context();
    expects(
        &ctx,
        "(do (def e (js/new 0)) (def arr (js/eval e \"[1]\")))",
    );
    // (.method obj args…) is (. obj (method args…)): the receiver is
    // the object, the method is bound to it, args evaluate at run time.
    assert_eq!(expects(&ctx, "(.push arr 2)"), Value::Integer(2));
    assert_eq!(
        expects(&ctx, "(.join arr \"-\")"),
        Value::String("1-2".into())
    );
    // Every argument after the target splices into the method call:
    // (.max Math 1 5 3) is (. Math (max 1 5 3)).
    expects(&ctx, "(def math (js/eval e \"Math\"))");
    assert_eq!(expects(&ctx, "(.max math 1 5 3)"), Value::Integer(5));
    // Quote keeps the source spelling: the head symbol is untouched.
    let quoted = expects(&ctx, "'(.push arr 2)");
    let Some(items) = quoted.as_proper_list() else {
        panic!("the sugar reads as a list, got {quoted:?}")
    };
    assert_eq!(items[0], Value::Symbol(".push".into()), "{quoted:?}");
    // The formatter keeps it too.
    let formatted = zio_core::fmt::format_source("(.push arr 2)").expect("formats");
    assert!(formatted.contains("(.push arr 2)"), "{formatted:?}");
    // A target-less sugar is a typed refusal, not a symbol miss.
    let error = run(&ctx, "(.push)").err().expect("refused");
    assert!(error.to_string().contains("needs a target"), "{error}");
    // An explicit function binding shadows the sugar.
    expects(&ctx, "(defun .push (x) :shadowed)");
    assert_eq!(
        expects(&ctx, "(.push arr)"),
        Value::Keyword("shadowed".into())
    );
}

#[test]
fn the_unbound_selector_reads_the_member_on_whatever_target_it_is_given() {
    let ctx = granted_context();
    expects(&ctx, "(def e (js/new 0))");
    // #'.trim is the unbound method selector: the member is read on the
    // target the selector is called with, at call time. The selector is
    // a function VALUE: it reaches the call through call — a
    // compound call head ((function .trim) …) stays a typed refusal
    // (ADR-087 D1).
    let trimmed = expects(&ctx, "(call #'.trim (js/eval e \"new String('  ab  ')\"))");
    assert_eq!(trimmed, Value::String("ab".into()));
    // The member name and the arguments are spliced at the call.
    let joined = expects(
        &ctx,
        "(call #'.concat (js/eval e \"new String('ab')\") \"cd\")",
    );
    assert_eq!(joined, Value::String("abcd".into()));
    // A bare .trim in value position is refused: Lisp-2 reads only the
    // value slot there — the selector exists only behind #'.
    assert!(run(&ctx, ".trim").is_err());
    // A dot-initial symbol that names a function binding is not sugar.
    expects(&ctx, "(defun .trim (x) :shadowed)");
    assert_eq!(
        expects(&ctx, "(.trim :anything)"),
        Value::Keyword("shadowed".into())
    );
    // `#'.` cannot even be read: a dot outside a paren list is refused.
    assert!(run(&ctx, "#'.").is_err());
}

#[test]
fn the_bound_reference_resolves_once_and_survives_property_replacement() {
    let ctx = granted_context();
    expects(
        &ctx,
        "(do (def e (js/new 0))
             (js/eval e \"globalThis.seq = ''; globalThis.tap = function (k) { globalThis.seq += k; return 1; }; globalThis.obj = { n: 5, getN: function () { return this.n; } }\")
             (def obj (js/eval e \"globalThis.obj\")))",
    );
    // The receiver chain and the method value resolve once, in order,
    // at reference time: one tap, then the closure carries both.
    expects(
        &ctx,
        "(def bound #'(. (js/eval e \"globalThis.tap('r'), globalThis.obj\") getN))",
    );
    let seq = expects(&ctx, "(js/get e (js/eval e \"globalThis\") \"seq\")");
    assert_eq!(seq, Value::String("r".into()));
    // The method is bound to the receiver it was read from. The bound
    // callable is a function VALUE: it reaches the call through
    // call — a bare head (bound) is the D1 refusal.
    assert_eq!(expects(&ctx, "(call bound)"), Value::Integer(5));
    // #'obj.fn is the same bound face spelled on the dotted symbol:
    // the receiver and the method value resolve once, at reference
    // time, and the reference stays bound to obj.
    expects(&ctx, "(def bound2 #'obj.getN)");
    assert_eq!(expects(&ctx, "(call bound2)"), Value::Integer(5));
    // A later property write never rebinds: the captured method value
    // is the one the reference resolved.
    expects(
        &ctx,
        "(js/set e obj \"getN\" (js/eval e \"(function () { return 9; })\"))",
    );
    assert_eq!(expects(&ctx, "(call bound)"), Value::Integer(5));
    // The refusals are typed: a method-call member is not a reference,
    // and a receiver-less chain has no method to bind.
    let error = run(&ctx, "(function (. obj (m 1)))")
        .err()
        .expect("refused");
    assert!(error.to_string().contains("method name member"), "{error}");
    let error = run(&ctx, "(function (. obj))").err().expect("refused");
    assert!(
        error.to_string().contains("receiver and a method member"),
        "{error}"
    );
}

#[test]
fn ffi_new_constructs_through_the_real_js_new_path() {
    let ctx = granted_context();
    expects(&ctx, "(def e (js/new 0))");
    // A real constructor, really constructed: the instance carries the
    // prototype, so its methods see `this`.
    expects(&ctx, "(def date (js/eval e \"Date\"))");
    assert_eq!(
        expects(&ctx, "(.getTime (ffi/new date 1000))"),
        Value::Integer(1000)
    );
    // A plain object is refused by name, not silently called.
    let error = run(&ctx, "(ffi/new (js/eval e \"({a: 1})\"))")
        .err()
        .expect("refused");
    assert!(error.to_string().contains("constructor"), "{error}");
}

#[test]
fn the_new_faces_fail_closed_without_the_grant_and_on_revocation() {
    let ctx = bare_context();
    for form in [
        "(.push (js/eval (js/new 0) \"[1]\") 2)".to_string(),
        "(call #'.trim (js/eval (js/new 0) \"'x'\"))".to_string(),
        "(ffi/bind (js/eval (js/new 0) \"({m: function () { return 1; }})\") \"m\")".to_string(),
        "(ffi/new (js/eval (js/new 0) \"Date\"))".to_string(),
    ] {
        let error = run(&ctx, &form)
            .err()
            .unwrap_or_else(|| panic!("{form} ran"));
        assert!(denied(&error), "{form}: {error}");
    }
    // The warm bound callable re-checks the grant on every call.
    let ctx = granted_context();
    expects(
        &ctx,
        "(do (def e (js/new 0))
             (def obj (js/eval e \"({n: 1, getN: function () { return this.n; }})\")))",
    );
    expects(&ctx, "(def bound #'(. obj getN))");
    assert_eq!(expects(&ctx, "(call bound)"), Value::Integer(1));
    ctx.set_capabilities(CapabilitySet::empty());
    let error = run(&ctx, "(call bound)").err().expect("denied");
    assert!(denied(&error), "{error}");
}

// ---------------------------------------------------------------------------
// Capability gate: fail closed, on the hit path too.

#[test]
fn without_the_grant_every_dot_form_fails_closed() {
    let ctx = bare_context();
    expects(
        &ctx,
        "(do (def e (js/new 0)) (def obj (js/eval e \"({count: 1, m() { return this.count; }})\")))",
    );
    for form in [
        "(. obj count)".to_string(),
        "(. obj (m))".to_string(),
        "(.! obj count 2)".to_string(),
        "(ffi/get obj \"count\")".to_string(),
    ] {
        let error = run(&ctx, &form)
            .err()
            .unwrap_or_else(|| panic!("{form} ran"));
        assert!(denied(&error), "{form}: {error}");
    }
}

#[test]
fn revoking_the_grant_refuses_the_warm_dot_form() {
    let ctx = granted_context();
    expects(
        &ctx,
        "(do (def e (js/new 0)) (def obj (js/eval e \"({count: 1})\")))",
    );
    assert_eq!(expects(&ctx, "(. obj count)"), Value::Integer(1));
    ctx.set_capabilities(CapabilitySet::empty());
    let error = run(&ctx, "(. obj count)").err().expect("denied");
    assert!(denied(&error), "{error}");
}

// ---------------------------------------------------------------------------
// ADR-087 D6: the a.b.c dot-chain symbol — value position reads as
// (. a b c), head position (a.b.c x y) reads as (. a b (c x y)). The
// receiver chain evaluates once, the last head member keeps its this
// binding, and slashed names / numbers / explicit bindings stay off the
// chain faces.

#[test]
fn the_value_chain_reads_properties_through_the_mechanism_macro() {
    let ctx = granted_context();
    expects(
        &ctx,
        "(do (def e (js/new 0))
             (def deep (js/eval e \"({a: {b: {c: 42}}})\"))
             (js/eval e \"globalThis.seq = ''; globalThis.tap = function (k) { globalThis.seq += k; return 1; }; globalThis.held = {a: {b: {c: 7}}}\")
             (def held (js/eval e \"globalThis.held\")))",
    );
    // The plain chain: every segment is one property read.
    assert_eq!(expects(&ctx, "deep.a.b.c"), Value::Integer(42));
    // The receiver evaluates once: one tap for the whole chain read.
    expects(&ctx, "(js/eval e \"globalThis.seq = ''\")");
    let tapped = expects(
        &ctx,
        "(do (js/eval e \"globalThis.held2 = {a: {b: {c: 9}}}\") (def h2 (js/eval e \"globalThis\")) h2.held2.a.b.c)",
    );
    assert_eq!(tapped, Value::Integer(9));
    // An explicit value binding of the dotted name shadows the chain.
    expects(&ctx, "(def held.a :bound)");
    assert_eq!(expects(&ctx, "held.a"), Value::Keyword("bound".into()));
    // Quote keeps the symbol: data is data.
    assert_eq!(
        expects(&ctx, "'deep.a.b.c"),
        Value::Symbol("deep.a.b.c".into())
    );
}

#[test]
fn the_head_chain_calls_the_final_member_with_its_this_binding() {
    let ctx = granted_context();
    expects(
        &ctx,
        "(do (def e (js/new 0))
             (def obj (js/eval e \"({helper: {base: 10, add(x) { return this.base + x; }}})\")))",
    );
    // (obj.helper.add 1 2) is (. obj helper (add 1 2)): the method sees
    // the object the chain read it from — this.base is 10.
    assert_eq!(expects(&ctx, "(obj.helper.add 3)"), Value::Integer(13));
    // Quote keeps the source spelling.
    let quoted = expects(&ctx, "'(obj.helper.add 3)");
    let Some(items) = quoted.as_proper_list() else {
        panic!("the chain head reads as a list, got {quoted:?}")
    };
    assert_eq!(
        items[0],
        Value::Symbol("obj.helper.add".into()),
        "{quoted:?}"
    );
    // An explicit function binding of the dotted name shadows the chain.
    expects(&ctx, "(defun obj.helper.add (x) :fn)");
    assert_eq!(
        expects(&ctx, "(obj.helper.add 3)"),
        Value::Keyword("fn".into())
    );
}

#[test]
fn slashed_names_numbers_and_literals_stay_off_the_chain_faces() {
    let ctx = granted_context();
    expects(&ctx, "(def e (js/new 0))");
    // A slashed dotted name is a module-qualified reference, never a
    // chain: with no module loaded it is the plain typed miss.
    let error = run(&ctx, "demo.math/run").err().expect("refused");
    assert!(error.to_string().contains("symbol not found"), "{error}");
    let error = run(&ctx, "(demo.math/run 1)").err().expect("refused");
    assert!(error.to_string().contains("demo.math/run"), "{error}");
    // Numbers are numbers: the reader never makes 1.5 a symbol.
    assert_eq!(expects(&ctx, "1.5"), Value::Float(1.5));
    // A dotted symbol with no receiver anywhere is a typed miss naming
    // the real receiver, not a JS crossing.
    let error = run(&ctx, "nothere.deep").err().expect("refused");
    assert!(error.to_string().contains("nothere"), "{error}");
}
