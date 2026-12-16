//! The handle-only face of the native JS binding: a value that crossed
//! back from a vendored (or `js/new`) realm as `#js<engine>:<slot>`
//! is opaque but usable — it goes back into JS as the very object it
//! names, and the `js/handle-*` entries read, write, call, render and
//! release it. The engine id in the handle is the whole authority: a
//! handle of another engine, a released handle and a revoked grant all
//! refuse by name.
//!
//! The fixture package goes through the real vendored path
//! (`vendor_module_slots` over a verified snapshot), so the test covers
//! the same engine registration a `#js` require performs.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use zio_core::bootstrap::{ModuleRoots, eval_source, language_context};
use zio_core::context::EvalContext;
use zio_core::error::EvalError;
use zio_core::harness::{Capability, CapabilitySet};
use zio_core::value::Value;

const VENDOR_SOURCE: &str = r#"
let kept = null;

export function makeArray() {
  kept = [1, 2, 3];
  return kept;
}

export function sameArray(value) {
  return value === kept;
}

export function singleton(value) {
  return [value];
}

export function only(items) {
  return items[0];
}

export function box(value) {
  return { held: value };
}

export function heldOf(container) {
  return container.held;
}

export function typeOf(object, key) {
  return typeof object[key];
}

export function makeObject() {
  return {
    label: 'kept',
    count: 1,
    bump() {
      this.count += 1;
      return this.count;
    },
  };
}

export function cyclic() {
  const node = {};
  node.self = node;
  return node;
}

export function deep() {
  const root = {};
  let node = root;
  for (let at = 0; at < 100; at += 1) {
    node.next = {};
    node = node.next;
  }
  return root;
}
"#;

fn context() -> Rc<EvalContext> {
    let ctx = Rc::new(language_context(ModuleRoots::empty()).expect("language context"));
    zio_js::interop::register(Rc::clone(&ctx));
    ctx.set_capabilities(CapabilitySet::from_bits([Capability::JsEngine]));
    ctx
}

/// Load the fixture through the vendored path a `#js` require uses and
/// bind its exports like the foreign module loader does.
fn vendored(ctx: &Rc<EvalContext>) {
    let root = Path::new("vendor/handles");
    let verified: BTreeMap<PathBuf, Vec<u8>> =
        BTreeMap::from([(root.join("index.mjs"), VENDOR_SOURCE.as_bytes().to_vec())]);
    let slots = zio_js::interop::vendor_module_slots(ctx, &verified, root, "index.mjs")
        .expect("vendor slots");
    for (name, value) in slots {
        if matches!(value, Value::NativeFunction(_)) {
            ctx.env.set_fn(name, value);
        } else {
            ctx.env.set(name, value);
        }
    }
}

fn run(ctx: &EvalContext, source: &str) -> Result<Value, EvalError> {
    eval_source(ctx, "handles.zio", source)
}

fn items(value: Value) -> Vec<Value> {
    match value {
        Value::Vector(items) => items.iter().cloned().collect(),
        other => panic!("expected a vector, got {other:?}"),
    }
}

fn denied(error: &EvalError) -> bool {
    matches!(&error, EvalError::CapabilityDenied { capability, .. } if capability.as_str() == "JsEngine")
}

#[test]
fn a_vendored_array_crosses_as_a_handle_and_passes_back_by_identity() {
    let ctx = context();
    vendored(&ctx);
    let value = run(
        &ctx,
        r#"
        (let* ((xs (makeArray)))
          [(js/handle-type xs)
           (js/handle-length xs)
           (js/handle-get xs 0)
           (js/handle-get xs 2)
           (sameArray xs)])
        "#,
    )
    .expect("evaluates");
    let value = items(value);
    assert_eq!(value[0], Value::Keyword("array".into()));
    assert_eq!(value[1], Value::Integer(3));
    assert_eq!(value[2], Value::Integer(1));
    assert_eq!(value[3], Value::Integer(3));
    // The handle crossed back INTO the vendored realm as the same array,
    // not as a copy and not as text.
    assert_eq!(value[4], Value::Boolean(true));
}

#[test]
fn a_composite_return_handle_passes_directly_back_into_another_wrapper() {
    let ctx = context();
    vendored(&ctx);
    let value = run(
        &ctx,
        r#"
        (let* ((xs (makeArray))
               (pair (singleton xs))
               (back (only pair))
               (holder (box xs))
               (inner (heldOf holder)))
          [(sameArray back)
           (sameArray inner)
           (sameArray (js/handle-get holder "held"))])
        "#,
    )
    .expect("evaluates");
    let value = items(value);
    assert_eq!(
        value,
        vec![
            Value::Boolean(true),
            Value::Boolean(true),
            Value::Boolean(true),
        ],
        "the object kept inside a composite return crosses back as itself"
    );
}

#[test]
fn a_handle_nested_in_a_zio_collection_crosses_back_by_identity() {
    let ctx = context();
    vendored(&ctx);
    let value = run(
        &ctx,
        r#"
        (let* ((xs (makeArray))
               (pair (singleton xs)))
          [(sameArray (only [xs]))
           (sameArray (only (only [pair])))
           (sameArray (heldOf {:held xs}))])
        "#,
    )
    .expect("evaluates");
    let value = items(value);
    assert_eq!(
        value,
        vec![
            Value::Boolean(true),
            Value::Boolean(true),
            Value::Boolean(true),
        ],
        "a handle nested in a vector or map is the very object it names"
    );
}

#[test]
fn a_nested_foreign_or_released_handle_is_refused_by_name() {
    let ctx = context();
    vendored(&ctx);
    let error = run(
        &ctx,
        r#"
        (let* ((e (js/new 0))
               (xs (js/eval e "[1, 2, 3]")))
          (only [xs]))
        "#,
    )
    .expect_err("a foreign handle nested in a vector is refused");
    assert!(
        error.to_string().contains("cannot cross into engine"),
        "{error}"
    );
    let error = run(
        &ctx,
        r#"
        (let* ((xs (makeArray))
               (_ (js/handle-release xs)))
          (only [xs]))
        "#,
    )
    .expect_err("a released handle nested in a vector is refused");
    assert!(error.to_string().contains("released"), "{error}");
}

#[test]
fn an_object_handle_is_read_written_called_and_rendered() {
    let ctx = context();
    vendored(&ctx);
    let value = run(
        &ctx,
        r#"
        (let* ((obj (makeObject))
               (bump (js/handle-get obj "bump"))
               (kind (js/handle-type bump))
               (bumped (js/handle-call bump []))
               (_ (js/handle-set obj "label" "changed"))
               (_ (js/handle-set obj "index" 7))
               (label (js/handle-get obj "label"))
               (keys (js/handle-keys obj))
               (json (js/handle-json obj)))
          [kind bumped label keys json])
        "#,
    )
    .expect("evaluates");
    let value = items(value);
    assert_eq!(value[0], Value::Keyword("function".into()));
    // The method ran with the receiver JS reached it with.
    assert_eq!(value[1], Value::Integer(2));
    assert_eq!(value[2], Value::String("changed".into()));
    assert_eq!(
        items(value[3].clone()),
        vec![
            Value::String("bump".into()),
            Value::String("count".into()),
            Value::String("index".into()),
            Value::String("label".into()),
        ]
    );
    let json = match &value[4] {
        Value::String(json) => json.clone(),
        other => panic!("expected the JSON text, got {other:?}"),
    };
    assert!(json.contains("{\"label\":\"changed\""), "{json}");
    assert!(json.contains("\"count\":2"), "{json}");
    // The function member has no JSON form: `JSON.stringify` omits it.
    assert!(!json.contains("bump"), "{json}");
}

#[test]
fn an_index_written_through_the_handle_is_visible_to_js() {
    let ctx = context();
    vendored(&ctx);
    let value = run(
        &ctx,
        r#"
        (let* ((xs (makeArray))
               (_ (js/handle-set xs 0 9))
               (_ (js/handle-set xs "held" xs))
               (_ (js/handle-set xs "big" 9007199254740993))
               (held (js/handle-get xs "held")))
          [(js/handle-get xs 0)
           (sameArray held)
           (js/handle-get xs "big")
           (typeOf xs "big")])
        "#,
    )
    .expect("evaluates");
    let value = items(value);
    // A handle written through `js/handle-set` is the same object, so a
    // later read hands back an identity JS agrees with.
    assert_eq!(value[0], Value::Integer(9));
    assert_eq!(value[1], Value::Boolean(true));
    // Above the safe range the integer stays exact: JS sees a BigInt and
    // the read hands the same value back, never a neighbouring double.
    assert_eq!(value[2], Value::Integer(9_007_199_254_740_993));
    assert_eq!(value[3], Value::String("bigint".into()));
}

#[test]
fn the_handle_face_addresses_a_js_new_engine_the_same_way() {
    let ctx = context();
    let value = run(
        &ctx,
        r#"
        (let* ((e (js/new 0))
               (xs (js/eval e "[4, 5]"))
               (f (js/eval e "(function (v) { return v.length + ':' + v[0] })")))
          [(js/handle-type xs)
           (js/handle-length xs)
           (js/handle-get xs 1)
           (js/handle-call f [xs])])
        "#,
    )
    .expect("evaluates");
    let value = items(value);
    assert_eq!(value[0], Value::Keyword("array".into()));
    assert_eq!(value[1], Value::Integer(2));
    assert_eq!(value[2], Value::Integer(5));
    // The handle crosses back as the array it names, in this realm too.
    assert_eq!(value[3], Value::String("2:4".into()));
}

#[test]
fn a_foreign_engine_handle_is_refused_by_name() {
    let ctx = context();
    vendored(&ctx);
    // `sameArray` runs in the vendored realm: an array of another
    // engine must not be indexed into it.
    let error = run(
        &ctx,
        r#"
        (let* ((e (js/new 0))
               (xs (js/eval e "[1, 2, 3]")))
          (sameArray xs))
        "#,
    )
    .expect_err("a foreign handle refuses");
    let text = error.to_string();
    assert!(text.contains("cannot cross into engine"), "{text}");
}

#[test]
fn a_handle_of_an_unregistered_engine_is_refused_by_name() {
    let ctx = context();
    let error = run(&ctx, "(js/handle-length \"#js999999:1\")").expect_err("refused");
    assert!(error.to_string().contains("no JS engine"), "{error}");
}

#[test]
fn a_released_handle_is_refused_by_name() {
    let ctx = context();
    vendored(&ctx);
    let error = run(
        &ctx,
        r#"
        (let* ((xs (makeArray))
               (_ (js/handle-release xs)))
          (js/handle-length xs))
        "#,
    )
    .expect_err("a released handle refuses");
    let text = error.to_string();
    assert!(text.contains("invalid-input"), "{text}");
    assert!(text.contains("released"), "{text}");
}

#[test]
fn revoking_the_grant_refuses_the_handle_face_on_the_hit_path() {
    let ctx = context();
    vendored(&ctx);
    let handle = run(&ctx, "(makeArray)").expect("evaluates");
    ctx.env.set("xs".into(), handle);
    ctx.set_capabilities(CapabilitySet::empty());
    let error = run(&ctx, "(js/handle-length xs)").expect_err("revoked");
    assert!(denied(&error), "{error}");
}

#[test]
fn json_refuses_a_cycle_and_a_too_deep_value_by_name() {
    let ctx = context();
    vendored(&ctx);
    let error = run(&ctx, "(js/handle-json (cyclic))").expect_err("a cycle refuses");
    assert!(error.to_string().contains("cycle"), "{error}");
    let error = run(&ctx, "(js/handle-json (deep))").expect_err("a deep value refuses");
    assert!(error.to_string().contains("nests deeper"), "{error}");
}
