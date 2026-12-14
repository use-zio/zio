//! The collection crossing of the native JS face: a Zio proper list or
//! vector reaches JS as an array and a plain map as an object, nested
//! values cross by the same rule at every depth, exact integers stay
//! exact, and a map key is ordinary data — never source, never a
//! prototype. The scalar forms keep their existing shapes.
//!
//! The engine-level half runs against `Engine` directly; the
//! language-level half runs through the real interpreter.

use std::rc::Rc;

use zio_core::bootstrap::{ModuleRoots, eval_source, language_context};
use zio_core::context::EvalContext;
use zio_core::error::EvalError;
use zio_core::value::Value;

use zio_js::{Engine, JsArg, JsOutcome};

fn engine() -> Engine {
    Engine::new().expect("engine")
}

fn handle(engine: &Engine, source: &str) -> zio_js::Handle {
    match engine.eval(source) {
        Ok(JsOutcome::Handle(handle)) => handle,
        other => panic!("{source} should cross as a handle, got {other:?}"),
    }
}

fn zio_context() -> Rc<EvalContext> {
    let ctx = Rc::new(language_context(ModuleRoots::empty()).expect("language context"));
    zio_js::interop::register(Rc::clone(&ctx));
    ctx
}

fn run(ctx: &EvalContext, source: &str) -> Result<Value, EvalError> {
    eval_source(ctx, "collections.zio", source)
}

// ---------------------------------------------------------------------------
// Engine level

#[test]
fn scalar_arguments_keep_their_existing_forms() {
    let engine = engine();
    let kind = handle(&engine, "((v) => typeof v)");
    assert_eq!(
        engine.call(kind, &[JsArg::Int(42)]),
        Ok(JsOutcome::String("number".into()))
    );
    assert_eq!(
        engine.call(kind, &[JsArg::Float(1.5)]),
        Ok(JsOutcome::String("number".into()))
    );
    assert_eq!(
        engine.call(kind, &[JsArg::Bool(true)]),
        Ok(JsOutcome::String("boolean".into()))
    );
    assert_eq!(
        engine.call(kind, &[JsArg::String("kept".into())]),
        Ok(JsOutcome::String("string".into()))
    );
    let is_null = handle(&engine, "((v) => v === null)");
    assert_eq!(
        engine.call(is_null, &[JsArg::Null]),
        Ok(JsOutcome::Bool(true))
    );
}

#[test]
fn a_list_crosses_as_a_js_array() {
    let engine = engine();
    let probe = handle(
        &engine,
        "(function (v) { return [Array.isArray(v), v.length, v[0], v[2]].join('|') })",
    );
    let argument = JsArg::List(vec![JsArg::Int(1), JsArg::Int(2), JsArg::Int(3)]);
    assert_eq!(
        engine.call(probe, &[argument]),
        Ok(JsOutcome::String("true|3|1|3".into()))
    );
}

#[test]
fn a_map_crosses_as_a_js_object() {
    let engine = engine();
    let probe = handle(
        &engine,
        "(function (v) { return [typeof v, Object.keys(v).sort().join(','), v.a + v.b].join('|') })",
    );
    let argument = JsArg::Object(vec![
        ("a".into(), JsArg::Int(1)),
        ("b".into(), JsArg::Int(2)),
    ]);
    assert_eq!(
        engine.call(probe, &[argument]),
        Ok(JsOutcome::String("object|a,b|3".into()))
    );
}

#[test]
fn nested_collections_cross_by_value_at_every_depth() {
    let engine = engine();
    let probe = handle(
        &engine,
        "(function (v) { return [v[0].k, v[1][0], v[1][1].inner[0]].join('|') })",
    );
    let argument = JsArg::List(vec![
        JsArg::Object(vec![("k".into(), JsArg::String("x".into()))]),
        JsArg::List(vec![
            JsArg::Int(7),
            JsArg::Object(vec![("inner".into(), JsArg::List(vec![JsArg::Int(9)]))]),
        ]),
    ]);
    assert_eq!(
        engine.call(probe, &[argument]),
        Ok(JsOutcome::String("x|7|9".into()))
    );
}

#[test]
fn exact_integers_stay_exact_inside_a_collection() {
    let engine = engine();
    // The contract number: a double would fold it to ...992.
    let probe = handle(
        &engine,
        "(function (v) { return [typeof v[0], v[0] === 9007199254740993n].join('|') })",
    );
    let argument = JsArg::List(vec![JsArg::Int(9_007_199_254_740_993)]);
    assert_eq!(
        engine.call(probe, &[argument]),
        Ok(JsOutcome::String("bigint|true".into()))
    );
}

#[test]
fn a_dangerous_name_is_plain_data_not_a_prototype() {
    let engine = engine();
    let probe = handle(
        &engine,
        "(function (v) { return [Object.getPrototypeOf(v) === Object.prototype, \
          Object.prototype.hasOwnProperty.call(v, '__proto__'), \
          Object.prototype.hasOwnProperty.call(v, 'constructor'), \
          v.__proto__, v.constructor].join('|') })",
    );
    let argument = JsArg::Object(vec![
        ("__proto__".into(), JsArg::Int(7)),
        ("constructor".into(), JsArg::String("data".into())),
    ]);
    assert_eq!(
        engine.call(probe, &[argument]),
        Ok(JsOutcome::String("true|true|true|7|data".into()))
    );
}

#[test]
fn a_too_deep_argument_is_refused_by_name() {
    let engine = engine();
    let probe = handle(&engine, "((v) => 1)");
    let mut argument = JsArg::Int(1);
    for _ in 0..(zio_js::MAX_ARG_DEPTH + 2) {
        argument = JsArg::List(vec![argument]);
    }
    let error = engine.call(probe, &[argument]).unwrap_err();
    assert!(error.message().contains("nests deeper"), "{error}");
}

// ---------------------------------------------------------------------------
// Language level

#[test]
fn a_zio_vector_reaches_js_as_an_array() {
    let ctx = zio_context();
    let value = run(
        &ctx,
        r#"
        (let* ((e (js/new 0))
               (f (js/eval e "(function (v) { return Array.isArray(v) + ':' + v.length + ':' + v[1] })")))
          (js/call e f [[1 2 3]]))
        "#,
    )
    .expect("evaluates");
    assert_eq!(value, Value::String("true:3:2".into()));
}

#[test]
fn a_zio_proper_list_reaches_js_as_an_array() {
    let ctx = zio_context();
    let value = run(
        &ctx,
        r#"
        (let* ((e (js/new 0))
               (f (js/eval e "(function (v) { return Array.isArray(v) + ':' + v[0] + ':' + v[2] })")))
          (js/call e f [(list 4 5 6)]))
        "#,
    )
    .expect("evaluates");
    assert_eq!(value, Value::String("true:4:6".into()));
}

#[test]
fn a_plain_map_reaches_js_as_an_object() {
    let ctx = zio_context();
    let value = run(
        &ctx,
        r#"
        (let* ((e (js/new 0))
               (f (js/eval e "(function (v) { return Object.keys(v).sort().join(',') + ':' + (v.a + v.b) })")))
          (js/call e f [{:a 1 :b 2}]))
        "#,
    )
    .expect("evaluates");
    assert_eq!(value, Value::String("a,b:3".into()));
}

#[test]
fn nested_collections_cross_recursively() {
    let ctx = zio_context();
    let value = run(
        &ctx,
        r#"
        (let* ((e (js/new 0))
               (f (js/eval e "(function (v) { return v[0].k + ':' + v[1][0] })")))
          (js/call e f [[{:k "x"} ["y"]]]))
        "#,
    )
    .expect("evaluates");
    assert_eq!(value, Value::String("x:y".into()));
}

#[test]
fn exact_integers_survive_nesting() {
    let ctx = zio_context();
    let value = run(
        &ctx,
        r#"
        (let* ((e (js/new 0))
               (f (js/eval e "(function (v) { return (typeof v[0] === 'bigint' && v[0] === 9007199254740993n) })")))
          (js/call e f [[9007199254740993]]))
        "#,
    )
    .expect("evaluates");
    assert_eq!(value, Value::Boolean(true));
}

#[test]
fn a_keyword_key_is_a_plain_object_key() {
    let ctx = zio_context();
    let value = run(
        &ctx,
        r#"
        (let* ((e (js/new 0))
               (f (js/eval e "(function (v) { return Object.prototype.hasOwnProperty.call(v, 'a') + ':' + v.a })")))
          (js/call e f [{:a 7}]))
        "#,
    )
    .expect("evaluates");
    assert_eq!(value, Value::String("true:7".into()));
}

#[test]
fn a_dangerous_zio_key_is_data_in_js_too() {
    let ctx = zio_context();
    let value = run(
        &ctx,
        r#"
        (let* ((e (js/new 0))
               (f (js/eval e "(function (v) { return Object.getPrototypeOf(v) === Object.prototype })")))
          (js/call e f [{"__proto__" 7}]))
        "#,
    )
    .expect("evaluates");
    assert_eq!(value, Value::Boolean(true));
}

#[test]
fn an_improper_list_is_refused_by_name() {
    let ctx = zio_context();
    let error = run(
        &ctx,
        r#"
        (let* ((e (js/new 0))
               (f (js/eval e "(function (v) { return 1 })")))
          (js/call e f [(cons 1 2)]))
        "#,
    )
    .expect_err("an improper list has no JS argument form");
    assert!(error.to_string().contains("improper list"), "{error}");
}

#[test]
fn a_map_key_without_a_name_form_is_refused_by_name() {
    let ctx = zio_context();
    let error = run(
        &ctx,
        r#"
        (let* ((e (js/new 0))
               (f (js/eval e "(function (v) { return 1 })")))
          (js/call e f [{1 2}]))
        "#,
    )
    .expect_err("a non-name key has no JS key form");
    assert!(
        error
            .to_string()
            .contains("key must be a string or a keyword"),
        "{error}"
    );
}

#[test]
fn two_keys_that_normalize_to_one_js_key_are_refused() {
    let ctx = zio_context();
    let error = run(
        &ctx,
        r#"
        (let* ((e (js/new 0))
               (f (js/eval e "(function (v) { return 1 })")))
          (js/call e f [{:a 1 "a" 2}]))
        "#,
    )
    .expect_err("a normalized key collision must not lose a value");
    assert!(error.to_string().contains("same JS key"), "{error}");
}

#[test]
fn a_deep_zio_value_is_refused_by_name() {
    let ctx = zio_context();
    let depth = zio_js::MAX_ARG_DEPTH + 2;
    let argument = format!("{}1{}", "[".repeat(depth), "]".repeat(depth));
    let source = format!(
        r#"
        (let* ((e (js/new 0))
               (f (js/eval e "(function (v) {{ return 1 }})")))
          (js/call e f [{argument}]))
        "#
    );
    let error = run(&ctx, &source).expect_err("a too-deep value is refused");
    assert!(error.to_string().contains("nests deeper"), "{error}");
}

#[test]
fn the_same_mapping_writes_a_property() {
    // `js/set` shares the argument mapper, so a collection is data on
    // the write face too — and the written value is a real array, not
    // a rendered string.
    let ctx = zio_context();
    let value = run(
        &ctx,
        r#"
        (let* ((e (js/new 0))
               (g (js/eval e "globalThis"))
               (_ (js/set e g "xs" [1 2 3])))
          (js/eval e "Array.isArray(globalThis.xs) + ':' + globalThis.xs.length + ':' + globalThis.xs[2]"))
        "#,
    )
    .expect("evaluates");
    assert_eq!(value, Value::String("true:3:3".into()));
}
