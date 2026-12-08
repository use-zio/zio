//! WP-07 slice 1 contract: names and imports (ADR-024 细则).
//!
//! One test per observable of the adopted 细则: qualified-name syntax and
//! per-module resolution, unexported invisibility, typed import conflicts
//! (module↔module and import↔local), idempotent re-require, definition
//! shadowing an import (and re-require respecting it), the alias channel,
//! the spec sugar (quoted and bare), live qualified access across module
//! re-registration, the definition-time circular policy, the inherited
//! shadowing carve-out, and the import ledger riding through the image.

use std::sync::Arc;
use zio_core::bootstrap::{self, ModuleRoots};
use zio_core::image::{ImageLimits, restore, save};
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
    r.error
        .unwrap_or_else(|| panic!("{name} was expected to fail"))
        .to_string()
}

fn items(out: &Value) -> im::Vector<Value> {
    match out {
        Value::Vector(v) => (**v).clone(),
        other => panic!("expected vector, got {other}"),
    }
}

/// ADR-087 D4.5 热重载边界: the replace-on-redefine semantics this
/// contract observes are a DEVELOPMENT-run capability (the REPL's
/// context). A production run refuses the same-name re-registration,
/// so the live/snapshot observation runs over a context that opts into
/// hot reload — exactly what the CLI's REPL assembles.
fn dev_context() -> zio_core::context::EvalContext {
    let ctx = bootstrap::language_context(ModuleRoots::empty()).expect("language context");
    ctx.set_dev_module_reload(true);
    ctx
}

/// Run one program on the VM face (the production script path).
fn eval_dev(ctx: &zio_core::context::EvalContext, name: &str, src: &str) -> Value {
    zio_core::bytecode::run_source(ctx, name, src)
        .unwrap_or_else(|e| panic!("{name} failed: {e:?}"))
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
        Value::Vector(Arc::new(zio_core::im::vector![
            Value::Integer(1),
            Value::Integer(2)
        ])),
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

/// B5 (ADR-044): a defun member lives in the function slot — exporting
/// and reaching it (qualified head, get-on-module) must work as for def
/// members. Pins the module face of the dual-namespace flip.
#[test]
fn defun_export_resolves_through_both_channels() {
    let s = session();
    let value = eval(
        &s,
        "defun-export",
        r#"(module :demo.syntax :export [double]
             (defun double [x] (* 2 x)))
           (require :demo.syntax :as math)
           [(demo.syntax/double 5)
            (funcall (get math :double) 4)]"#,
    );
    let text = format!("{value:?}");
    assert!(text.contains("10"), "qualified head call: {text}");
    assert!(text.contains("8"), "get-on-module channel: {text}");
}

/// The import-conflict ledger counts a local defun as a definition:
/// requiring a module whose export collides with it is a typed conflict.
#[test]
fn import_conflict_with_local_defun_is_typed() {
    let s = session();
    let err = eval_err(
        &s,
        "local-defun",
        r#"(defun v [x] x)
           (module :p :export [v] (def v 1))
           (require :p)"#,
    );
    assert!(
        err.contains("import conflict") && err.contains("already defined in this scope"),
        "defun member must count as a local definition: {err}"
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
        Value::Vector(Arc::new(zio_core::im::vector![
            Value::Integer(99),
            Value::Integer(1)
        ])),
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
/// each other; a quoted bare symbol is a typed spec error.
///
/// ADR-087 D4 splits the two `:as` channels by the spec HEAD, and the
/// sugar never changes which channel a spec rides:
///
/// * a colon-free single-segment head (`p`) selects the v1 declarative
///   channel — `:as` is a scope PREFIX (`m1/v`), never a keyword map;
/// * a legacy keyword or dotted head (`:p`, `demo.math`) keeps the
///   ADR-024 keyword-map channel (`(get alias :v)`).
///
/// Both channels are pinned here, so the sugar cannot silently drift
/// onto the wrong one.
#[test]
fn spec_sugar_quoted_and_bare() {
    let s = session();
    // Quoted sugar on the v1 channel: the alias is a prefix.
    let out = eval(
        &s,
        "sugar",
        r#"(module :p :export [v] (def v 5))
           (require '[p :as m1])
           m1/v"#,
    );
    assert_eq!(out, Value::Integer(5));

    // The bare spelling of the same spec is equivalent.
    let out = eval(
        &s,
        "sugar-bare",
        r#"(module :p2 :export [w] (def w 6))
           (require [p2 :refer [w]])
           w"#,
    );
    assert_eq!(out, Value::Integer(6));

    // The quoted sugar on the LEGACY channel keeps the keyword-map alias.
    let out = eval(
        &s,
        "sugar-legacy",
        r#"(module :p3 :export [v] (def v 7))
           (require '[:p3 :as mp3])
           (get mp3 :v)"#,
    );
    assert_eq!(out, Value::Integer(7));

    // The v1 channel never installs the alias as a keyword map: the
    // alias name stays unbound as a value.
    let err = eval_err(
        &s,
        "sugar-v1-no-map",
        r#"(module :p4 :export [v] (def v 8))
           (require '[p4 :as m4])
           (get m4 :v)"#,
    );
    assert!(
        err.contains("symbol not found"),
        "a v1 alias is a scope prefix, not a keyword map: {err}"
    );

    let err = eval_err(&s, "quoted-symbol", "(require 'p2)");
    assert!(
        err.contains("require spec must be a list or vector"),
        "a quoted bare symbol is not a spec: {err}"
    );
}

/// Qualified access is live: re-registering the module is visible to
/// `mod/name` immediately, while referred names keep their imported
/// snapshot.
///
/// ADR-087 D4.5: the re-registration this observes is a development-run
/// capability, so the program runs over a dev context (hot reload
/// allowed) — the production refusal has its own case below.
#[test]
fn qualified_access_is_live_referred_names_are_snapshots() {
    let ctx = dev_context();
    let out = eval_dev(
        &ctx,
        "live",
        r#"(module :p :export [v] (def v 1))
           (require :p :refer [v])
           (def snapshot v)
           (module :p :export [v] (def v 2))
           [snapshot v p/v]"#,
    );
    assert_eq!(
        out,
        Value::Vector(Arc::new(zio_core::im::vector![
            Value::Integer(1),
            Value::Integer(1),
            Value::Integer(2)
        ])),
        "qualified is live, refer is a snapshot: {out}"
    );
}

/// The v1 channel's alias PREFIX is live, exactly like the module's own
/// path: a re-registration is visible through `m1/v` immediately, while
/// a value captured before the replacement keeps the old value.
///
/// The legacy keyword-map alias is the other channel and stays a
/// snapshot (ADR-024 R-MOD-04) — pinned by
/// `legacy_alias_map_is_a_snapshot_not_a_live_route`.
#[test]
fn v1_alias_prefix_is_live() {
    let ctx = dev_context();
    let out = eval_dev(
        &ctx,
        "live-prefix",
        r#"(module :pv :export [v] (def v 1))
           (require '[pv :as m1])
           (def snapshot m1/v)
           (module :pv :export [v] (def v 2))
           [snapshot m1/v pv/v]"#,
    );
    assert_eq!(
        out,
        Value::Vector(Arc::new(zio_core::im::vector![
            Value::Integer(1),
            Value::Integer(2),
            Value::Integer(2)
        ])),
        "the v1 alias prefix is live: {out}"
    );
}

/// The legacy keyword-map alias is a snapshot: the map installed at
/// require time keeps the values it captured, so a re-registration is
/// NOT visible through `(get alias :v)` — only through the module's own
/// qualified path. This is the ADR-024 R-MOD-04 channel and it is not
/// the v1 prefix channel.
#[test]
fn legacy_alias_map_is_a_snapshot_not_a_live_route() {
    let ctx = dev_context();
    let out = eval_dev(
        &ctx,
        "snapshot-map",
        r#"(module :pl :export [v] (def v 1))
           (require :pl :as ml)
           (module :pl :export [v] (def v 2))
           [(get ml :v) pl/v]"#,
    );
    assert_eq!(
        out,
        Value::Vector(Arc::new(zio_core::im::vector![
            Value::Integer(1),
            Value::Integer(2)
        ])),
        "the legacy alias map is a snapshot, the module path is live: {out}"
    );
}

/// ADR-087 D4.5 negative case: a production run refuses the same-name
/// re-registration, so the qualified access never goes live there — the
/// first registration keeps serving its original value.
#[test]
fn production_run_refuses_same_name_re_registration() {
    let ctx = bootstrap::language_context(ModuleRoots::empty()).expect("language context");
    let err = zio_core::bytecode::run_source(
        &ctx,
        "prod",
        r#"(module :pp :export [v] (def v 1))
           (require :pp :refer [v])
           (module :pp :export [v] (def v 2))"#,
    )
    .expect_err("a production run must refuse a same-name re-registration");
    let text = err.to_string();
    assert!(
        text.contains("module-redefine") && text.contains("already registered"),
        "typed refusal, got: {text}"
    );
    // The first registration still serves its original value.
    let value = zio_core::bytecode::run_source(&ctx, "prod-value", "pp/v").expect("qualified read");
    assert_eq!(value, Value::Integer(1), "first registration still serves");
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
        Value::Vector(Arc::new(zio_core::im::vector![
            Value::Keyword("wrapped".into()),
            Value::Keyword("ok".into())
        ])),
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
    let called = bootstrap::eval_source(&ctx2, "call-hold.zio", "(funcall hold)").expect("call");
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

// ── Slice 2: first-class packages (ADR-024 细则 2) ───────────────────

/// defpackage declares a real first-class identity: registered by name,
/// found again as the same object, queryable.
#[test]
fn defpackage_creates_a_first_class_identity() {
    let s = session();
    let out = eval(
        &s,
        "pkg",
        r#"(defpackage :geo :export [point line])
           [(package? (find-package :geo))
            (eqv? (find-package :geo) (defpackage :geo :export [point line]))
            (package-name (find-package :geo))
            (package-exports (find-package :geo))]"#,
    );
    let v = items(&out);
    assert_eq!(v[0], Value::Boolean(true));
    assert_eq!(
        v[1],
        Value::Boolean(false),
        "re-declaration mints a new identity (细则 2)"
    );
    assert_eq!(v[2], Value::Keyword("geo".into()));
    assert_eq!(
        v[3],
        Value::Vector(Arc::new(zio_core::im::vector![
            Value::Symbol("line".into()),
            Value::Symbol("point".into())
        ])),
        "exports are sorted symbols"
    );
    assert_eq!(eval(&s, "miss", "(find-package :nowhere)"), Value::Nil);
}

/// intern is idempotent; lookup reports the three visibilities and nil.
#[test]
fn intern_is_idempotent_and_lookup_reports_status() {
    let s = session();
    let out = eval(
        &s,
        "intern",
        r#"(defpackage :p :export [pub])
           (def pkg (find-package :p))
           (intern pkg 'hidden)
           (intern pkg 'hidden)
           [(package-lookup pkg 'pub)
            (package-lookup pkg 'hidden)
            (package-lookup pkg 'absent)]"#,
    );
    let v = items(&out);
    assert_eq!(v[0], Value::Keyword("external".into()));
    assert_eq!(v[1], Value::Keyword("internal".into()));
    assert_eq!(v[2], Value::Nil);
}

/// Exporting a name that is not interned here is a typed error; after
/// interning it the export succeeds and the status is external.
#[test]
fn package_export_requires_ownership() {
    let s = session();
    let err = eval_err(
        &s,
        "export-unowned",
        "(defpackage :p)\n(package-export (find-package :p) 'x)",
    );
    assert!(
        err.contains("cannot export x") && err.contains("not interned"),
        "typed ownership error: {err}"
    );
    let out = eval(
        &s,
        "export-owned",
        "(defpackage :p)\n(intern (find-package :p) 'x)\n\
         (package-export (find-package :p) 'x)\n\
         (package-lookup (find-package :p) 'x)",
    );
    assert_eq!(out, Value::Keyword("external".into()));
}

/// Use makes the used package's exports inherited; an own symbol shadows
/// the inherited one; package-use composes programmatically.
#[test]
fn use_makes_exports_inherited_and_own_shadows() {
    let s = session();
    let out = eval(
        &s,
        "use",
        r#"(defpackage :p1 :export [x])
           (defpackage :p2)
           (package-use (find-package :p2) (find-package :p1))
           [(package-lookup (find-package :p2) 'x)
            (package-uses (find-package :p2))
            (do (intern (find-package :p2) 'x) (package-lookup (find-package :p2) 'x))]"#,
    );
    let v = items(&out);
    assert_eq!(v[0], Value::Keyword("inherited".into()));
    let used = match &v[1] {
        Value::Vector(v) => v.clone(),
        other => panic!("expected vector, got {other}"),
    };
    assert_eq!(used.len(), 1, "one used package: {v1}", v1 = v[1]);
    assert_eq!(
        v[2],
        Value::Keyword("internal".into()),
        "own shadows inherited"
    );
}

/// An inherited name reachable through two used packages is a typed
/// ambiguity naming both sources.
#[test]
fn ambiguous_inheritance_is_a_typed_error() {
    let s = session();
    let err = eval_err(
        &s,
        "ambiguous",
        r#"(defpackage :p1 :export [x])
           (defpackage :p3 :export [x])
           (defpackage :p2 :use [:p1 :p3])
           (package-lookup (find-package :p2) 'x)"#,
    );
    assert!(
        err.contains("ambiguous symbol x") && err.contains("p1") && err.contains("p3"),
        "ambiguity must name the sources: {err}"
    );
}

/// :use targets must already be registered — a dangling use is a typed
/// error, not a silent placeholder.
#[test]
fn defpackage_use_targets_must_exist() {
    let s = session();
    let err = eval_err(&s, "dangling-use", "(defpackage :q :use [:nowhere])");
    assert!(
        err.contains("no package with that name is registered"),
        "{err}"
    );
}

/// Re-declaration replaces the use/export sets, keeps interned symbols,
/// and mints a NEW identity — the old object survives as a value but is
/// no longer the registered name.
#[test]
fn redeclaration_replaces_and_keeps_interned() {
    let s = session();
    let out = eval(
        &s,
        "redeclare",
        r#"(defpackage :p1 :export [x])
           (def old (find-package :p1))
           (intern old 'kept)
           (defpackage :p1 :export [y])
           (def fresh (find-package :p1))
           [(package-lookup old 'kept)
            (package-lookup fresh 'kept)
            (package-exports fresh)
            (eqv? old old)
            (eqv? old fresh)]"#,
    );
    let v = items(&out);
    assert_eq!(
        v[0],
        Value::Keyword("internal".into()),
        "old keeps its interns"
    );
    assert_eq!(
        v[1],
        Value::Keyword("internal".into()),
        "interned set carries over"
    );
    assert_eq!(
        v[2],
        Value::Vector(Arc::new(zio_core::im::vector![Value::Symbol("y".into())])),
        "export set was replaced"
    );
    assert_eq!(v[3], Value::Boolean(true), "an object is itself");
    assert_eq!(
        v[4],
        Value::Boolean(false),
        "re-declaration mints a new identity"
    );
}

/// Packages are identities: equal content across distinct objects stays
/// distinct; `package?` and type errors pin the surface.
#[test]
fn packages_are_identities_and_the_surface_is_typed() {
    let s = session();
    let out = eval(
        &s,
        "identity",
        r#"(defpackage :a :export [x])
           (defpackage :b :export [x])
           [(eqv? (find-package :a) (find-package :b))
            (eqv? (find-package :a) (find-package :a))]"#,
    );
    let v = items(&out);
    assert_eq!(v[0], Value::Boolean(false));
    assert_eq!(v[1], Value::Boolean(true));

    let err = eval_err(&s, "wrong-type", "(package-name 42)");
    assert!(
        err.contains("type error") || err.contains("expected"),
        "{err}"
    );
}

/// Package identity survives the image: a use cycle closes on single
/// nodes, intern/export sets round trip, and restored packages register
/// under their names in the target context.
#[test]
fn package_identity_round_trips_through_the_image() {
    let ctx1 = bootstrap::language_context(ModuleRoots::empty()).expect("bootstrap");
    let root = bootstrap::eval_source(
        &ctx1,
        "pkg-image.zio",
        r#"(defpackage :pa :export [fa])
           (defpackage :pb :use [:pa] :export [fb])
           (package-use (find-package :pa) (find-package :pb))
           (find-package :pb)"#,
    )
    .expect("package program");
    let image = save::save_image(&ctx1, &[root], &ImageLimits::default()).expect("save");
    let pkg_nodes: Vec<_> = image.nodes.iter().filter(|n| n.kind == "package").collect();
    assert_eq!(
        pkg_nodes.len(),
        2,
        "two packages, cycle closed: {}",
        pkg_nodes.len()
    );

    let ctx2 = bootstrap::language_context(ModuleRoots::empty()).expect("bootstrap");
    let restored =
        restore::restore_image(&ctx2, &image, &ImageLimits::default()).expect("restore packages");
    let Value::Package(pb) = &restored[0] else {
        panic!("expected the package root");
    };
    assert_eq!(pb.name, "pb");
    assert_eq!(pb.exports(), vec!["fb".to_string()]);
    // The use cycle survived: pa ⇄ pb, and pa's export is inherited.
    let uses = pb.uses();
    assert_eq!(uses.len(), 1, "one used package");
    let pa = &uses[0];
    assert_eq!(pa.name, "pa");
    assert!(
        zio_core::gc::ptr_eq(&pb.uses()[0].uses()[0], pb),
        "pa uses pb back: the cycle is the same cells"
    );
    // Registered under its name in the target context, same identity.
    let found = ctx2
        .modules
        .borrow()
        .find_package("pb")
        .expect("registered");
    assert!(
        zio_core::gc::ptr_eq(&found, pb),
        "registration returns the restored cell"
    );
}

// ── Slice 3: current-package context + macro-phase name resolution ──
// (ADR-024 细则 3)

/// The current-package context: `in-package` switches, `current-package`
/// queries, and one-argument `intern` targets it. Explicit package
/// arguments always win over the dynamic context; the context is per-run
/// state (a Session eval is an isolated program).
#[test]
fn current_package_context_switches_and_defaults_intern() {
    let s = session();
    let out = eval(
        &s,
        "switch",
        r#"(defpackage :geo :export [point])
           (def first-current (current-package))
           (in-package :geo)
           (intern 'origin)
           (def geo-origin (package-lookup (find-package :geo) 'origin))
           (defpackage :other)
           (in-package :other)
           [first-current
            (package-name (current-package))
            geo-origin]"#,
    );
    let v = items(&out);
    assert_eq!(v[0], Value::Nil, "no current package before in-package");
    assert_eq!(v[1], Value::Keyword("other".into()));
    assert_eq!(
        v[2],
        Value::Keyword("internal".into()),
        "intern defaulted to :geo"
    );
}

/// One-argument intern without a current package is a typed error that
/// names the remedy; an unregistered in-package is a typed error.
#[test]
fn current_package_context_errors_are_typed() {
    let s = session();
    let err = eval_err(&s, "no-current", "(defpackage :p)\n(intern 'x)");
    assert!(
        err.contains("no current package") && err.contains("in-package"),
        "{err}"
    );
    let err = eval_err(&s, "unregistered", "(in-package :nowhere)");
    assert!(
        err.contains("no package named nowhere is registered"),
        "{err}"
    );
}

/// Explicit package arguments beat the dynamic context: interning into
/// another package while a current package is set lands in the explicit
/// one.
#[test]
fn explicit_package_argument_beats_the_context() {
    let s = session();
    let out = eval(
        &s,
        "explicit",
        r#"(defpackage :a)
           (defpackage :b)
           (in-package :a)
           (intern (find-package :b) 'x)
           [(package-lookup (find-package :a) 'x)
            (package-lookup (find-package :b) 'x)]"#,
    );
    let v = items(&out);
    assert_eq!(v[0], Value::Nil, "a did not receive the intern");
    assert_eq!(v[1], Value::Keyword("internal".into()), "b did");
}

/// Macro-phase name resolution (细则 3): a module-defined macro's body
/// resolves its free names in the DEFINING environment — module-internal
/// names are visible even unexported, and a consumer's same-named
/// binding does not leak into the macro body.
#[test]
fn module_macro_body_resolves_in_the_defining_env() {
    let s = session();
    let out = eval(
        &s,
        "macro-module-env",
        r#"(module :mm :export [run]
             (defn helper [x] (str "mod:" x))
             (defmacro wrap [e] `(helper ,e))
             (defn run [] (wrap "x")))
           (require :mm :refer [run])
           (defn helper [x] (str "user:" x))
           (run)"#,
    );
    assert_eq!(
        out,
        Value::String("mod:x".into()),
        "the macro body sees the module's helper, not the consumer's: {out}"
    );
}

/// The macro surface works end to end through a required module:
/// expansion at the consumer resolves introduced names per the hygiene
/// contract, and the module's internal helper composes with the macro.
#[test]
fn module_defined_macros_expand_for_consumers() {
    let s = session();
    let out = eval(
        &s,
        "module-macros",
        r#"(module :mm :export [greet-twice make-greeter]
             (defn helper [x] (str "<" x ">"))
             (defmacro twice-m [e] `(str ,e ,e))
             (defn greet-twice [n] (twice-m (helper n)))
             (defn make-greeter [] (fn [name] (twice-m (helper name)))))
           (require :mm :refer [greet-twice make-greeter])
           [(greet-twice "hi") (funcall (make-greeter) "yo")]"#,
    );
    let v = items(&out);
    assert_eq!(v[0], Value::String("<hi><hi>".into()));
    assert_eq!(v[1], Value::String("<yo><yo>".into()));
}
