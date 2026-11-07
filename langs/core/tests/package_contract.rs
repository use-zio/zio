//! WP-07 slice 1 contract: names and imports (ADR-024 细则).
//!
//! One test per observable of the adopted 细则: qualified-name syntax and
//! per-module resolution, unexported invisibility, typed import conflicts
//! (module↔module and import↔local), idempotent re-require, definition
//! shadowing an import (and re-require respecting it), the alias channel,
//! the spec sugar (quoted and bare), live qualified access across module
//! re-registration, the definition-time circular policy, the inherited
//! shadowing carve-out, and the import ledger riding through the image.

use zio_core::bootstrap::{self, ModuleRoots};
use zio_core::image::{restore, save, ImageLimits};
use zio_core::value::Value;
use zio_core::{CapabilitySet, Session, SessionDefaults};

fn session() -> Session {
    Session::new(CapabilitySet::empty(), SessionDefaults::default())
}

fn eval(s: &Session, name: &str, src: &str) -> Value {
    let r = s.eval(name, src);
    assert!(r.error.is_none(), "{name} failed: {:?}", r.error);
    r.value.unwrap()
}

fn eval_err(s: &Session, name: &str, src: &str) -> String {
    let r = s.eval(name, src);
    r.error.unwrap_or_else(|| panic!("{name} was expected to fail"))
        .to_string()
}

/// Same spelling, different modules: `a/x` and `b/x` are different names
/// and resolve to each module's own export.
#[test]
fn same_spelling_in_different_modules_resolves_distinctly() {
    let s = session();
    let out = eval(
        &s,
        "distinct",
        r#"(module :a :export [x] (def x 1))
           (module :b :export [x] (def x 2))
           [a/x b/x]"#,
    );
    assert_eq!(
        out,
        Value::Vector(zio_core::im::vector![Value::Integer(1), Value::Integer(2)]),
        "qualified names resolve per module: {out}"
    );
}

/// Unexported names are invisible both to :refer and to qualified access.
/// Each program is self-contained: a Session eval is an isolated context.
#[test]
fn unexported_names_are_invisible() {
    let s = session();
    let refer_err = eval_err(
        &s,
        "refer-hidden",
        "(module :m :export [visible] (def visible 1) (def hidden 2))\n\
         (require :m :refer [hidden])",
    );
    assert!(
        refer_err.contains("does not export"),
        "refer of an unexported name must be typed: {refer_err}"
    );
    let r = s.eval(
        "qualified-hidden",
        "(module :m :export [visible] (def visible 1) (def hidden 2))\n\
         (require :m)\n\
         m/hidden",
    );
    let err = r
        .error
        .expect("qualified access to an unexported name must fail");
    assert!(
        err.to_string().contains("symbol not found"),
        "qualified miss must be the lookup error: {err}"
    );
}

/// Default refer from a second module colliding with an existing import
/// from a first module is a typed conflict naming both sources.
#[test]
fn import_conflict_between_modules_is_typed() {
    let s = session();
    let err = eval_err(
        &s,
        "cross-module",
        r#"(module :p :export [v] (def v 1))
           (module :q :export [v] (def v 2))
           (require :p)
           (require :q)"#,
    );
    assert!(
        err.contains("import conflict"),
        "must be a typed conflict: {err}"
    );
    assert!(
        err.contains("already imported from p"),
        "must name the existing source: {err}"
    );
}

/// An import colliding with a local definition is a typed conflict —
/// a distant require must not silently rewrite what existing code sees.
#[test]
fn import_conflict_with_local_definition_is_typed() {
    let s = session();
    let err = eval_err(
        &s,
        "local-def",
        r#"(def v 10)
           (module :p :export [v] (def v 1))
           (require :p)"#,
    );
    assert!(
        err.contains("import conflict") && err.contains("already defined in this scope"),
        "must be a typed conflict against the local definition: {err}"
    );
}

/// Re-requiring the same module refreshes its own imports — idempotent,
/// not a conflict.
#[test]
fn re_require_of_the_same_module_is_idempotent() {
    let s = session();
    let out = eval(
        &s,
        "idempotent",
        r#"(module :p :export [v] (def v 1))
           (require :p)
           (require :p :refer [v])
           v"#,
    );
    assert_eq!(out, Value::Integer(1));
}

/// A definition after an import replaces the referral; qualified access
/// still sees the module's own value; a later re-require does not
/// overwrite the local definition (定义遮蔽导入, ADR-024 细则).
#[test]
fn def_after_import_shadows_and_re_require_respects_it() {
    let s = session();
    let out = eval(
        &s,
        "shadow",
        r#"(module :p :export [v] (def v 1))
           (require :p :refer [v])
           (def v 99)
           (def from-module p/v)
           (require :p :refer [v])
           [v from-module]"#,
    );
    assert_eq!(
        out,
        Value::Vector(zio_core::im::vector![Value::Integer(99), Value::Integer(1)]),
        "local def wins on re-require; qualified access sees the module: {out}"
    );
}

/// The alias channel: `:as` installs a keyword→value map binding; an
/// alias colliding with an existing binding (import or local) is the
/// same typed conflict.
#[test]
fn alias_maps_work_and_conflict_is_typed() {
    let s = session();
    let out = eval(
        &s,
        "alias",
        r#"(module :p :export [v] (def v 7))
           (require :p :as pp)
           (get pp :v)"#,
    );
    assert_eq!(out, Value::Integer(7));

    let err = eval_err(
        &s,
        "alias-conflict",
        r#"(module :p :export [v] (def v 7))
           (require :p :as pp)
           (module :q :export [w] (def w 1))
           (require :q :as pp)"#,
    );
    assert!(
        err.contains("import conflict") && err.contains("already imported from p"),
        "alias collision with an existing import must be typed: {err}"
    );

    let err = eval_err(
        &s,
        "alias-local-conflict",
        r#"(module :r :export [u] (def u 1))
           (def rr 3)
           (require :r :as rr)"#,
    );
    assert!(
        err.contains("already defined in this scope"),
        "alias collision with a local definition must be typed: {err}"
    );
}

/// The spec sugar: quoted and bare list/vector specs are equivalent to
/// the flat form; a quoted bare symbol is a typed spec error.
#[test]
fn spec_sugar_quoted_and_bare() {
    let s = session();
    let out = eval(
        &s,
        "sugar",
        r#"(module :p :export [v] (def v 5))
           (require '[p :as m1])
           (get m1 :v)"#,
    );
    assert_eq!(out, Value::Integer(5));

    let out = eval(
        &s,
        "sugar-bare",
        r#"(module :p2 :export [w] (def w 6))
           (require [p2 :refer [w]])
           w"#,
    );
    assert_eq!(out, Value::Integer(6));

    let err = eval_err(&s, "quoted-symbol", "(require 'p2)");
    assert!(
        err.contains("require spec must be a list or vector"),
        "a quoted bare symbol is not a spec: {err}"
    );
}

/// Qualified access is live: re-registering the module is visible to
/// `mod/name` immediately, while referred names keep their imported
/// snapshot.
#[test]
fn qualified_access_is_live_referred_names_are_snapshots() {
    let s = session();
    let out = eval(
        &s,
        "live",
        r#"(module :p :export [v] (def v 1))
           (require :p :refer [v])
           (def snapshot v)
           (module :p :export [v] (def v 2))
           [snapshot v p/v]"#,
    );
    assert_eq!(
        out,
        Value::Vector(zio_core::im::vector![
            Value::Integer(1),
            Value::Integer(1),
            Value::Integer(2)
        ]),
        "qualified is live, refer is a snapshot: {out}"
    );
}

/// A require of a module still being defined — self-reference here — is
/// a typed circular error, not a loader miss.
#[test]
fn require_of_defining_module_is_typed_circular() {
    let s = session();
    let err = eval_err(&s, "circular", "(module :cyc (require :cyc))");
    assert!(
        err.contains("circular require") && err.contains("still being defined"),
        "must be the typed definition-time circular error: {err}"
    );
}

/// The carve-out: importing over an inherited name (a builtin) is normal
/// lexical shadowing, not a conflict — only owned bindings collide.
#[test]
fn import_over_inherited_builtin_is_allowed() {
    let s = session();
    let out = eval(
        &s,
        "inherited-shadow",
        r#"(module :m :export [get2] (defn get2 [x] [:wrapped x]))
           (require :m :refer [get2])
           (get2 :ok)"#,
    );
    assert_eq!(
        out,
        Value::Vector(zio_core::im::vector![Value::Keyword("wrapped".into()), Value::Keyword("ok".into())]),
    );
}

/// The import ledger rides through the image: an env carrying required
/// bindings encodes an `imports` provenance map, and the restored
/// closure still resolves its module's function.
#[test]
fn import_ledger_round_trips_through_the_image() {
    let ctx1 = bootstrap::language_context(ModuleRoots::empty()).expect("bootstrap");
    let hold = bootstrap::eval_source(
        &ctx1,
        "ledger.zio",
        r#"(module :m :export [grab] (defn grab [] :from-m))
           (require :m :refer [grab])
           (def hold (fn [] (grab)))
           hold"#,
    )
    .expect("ledger program");
    let image = save::save_image(&ctx1, &[hold], &ImageLimits::default()).expect("save");
    let env_node = image
        .nodes
        .iter()
        .find(|n| n.kind == "env" && n.payload.get("imports").is_some())
        .expect("an env carrying imports must record the ledger");
    let ledger = env_node.payload["imports"].as_object().expect("ledger map");
    assert_eq!(
        ledger.get("grab").and_then(|v| v.as_str()),
        Some("m"),
        "the ledger records the source module: {ledger:?}"
    );

    let ctx2 = bootstrap::language_context(ModuleRoots::empty()).expect("bootstrap");
    let restored = restore::restore_image(&ctx2, &image, &ImageLimits::default())
        .expect("restore with ledger");
    ctx2.env.set("hold".into(), restored[0].clone());
    let called = bootstrap::eval_source(&ctx2, "call-hold.zio", "(hold)").expect("call");
    assert_eq!(called, Value::Keyword("from-m".into()));
    // The encoded ledger must not be silently accepted when malformed.
    let mut broken = image.clone();
    if let Some(node) = broken
        .nodes
        .iter_mut()
        .find(|n| n.kind == "env" && n.payload.get("imports").is_some())
    {
        node.payload["imports"]["grab"] = serde_json::json!(42);
    }
    let err = restore::restore_image(&ctx2, &broken, &ImageLimits::default())
        .expect_err("non-string ledger entry must be rejected");
    assert!(
        err.to_string().contains("module name string"),
        "ledger corruption must be typed: {err}"
    );
}
