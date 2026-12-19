//! WP-07 slice 1 contract: names and imports (ADR-024 细则).
//!
//! One test per observable of the adopted 细则: qualified-name syntax and
//! per-module resolution, unexported invisibility, typed import conflicts
//! (module↔module and import↔local), idempotent re-require, definition
//! shadowing an import (and re-require respecting it), the alias channel,
//! the spec sugar (quoted and bare), live qualified access across module
//! re-registration, the definition-time circular policy, the inherited
//! shadowing carve-out, and the import ledger riding through the image.

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use zio_core::bootstrap::{self, ModuleRoots};
use zio_core::error::EvalError;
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

// ── Module imports (ADR-098 unique header) ─────────────────────────────
//
// An importable module opens its source unit with the unique literal
// header; the same-level forms after it are the body. Every case below
// writes real module files under a granted root (or registers a module
// unit on a context) and runs scripts against it, so the observables
// are the production ones.

/// A granted root holding real `.zio` module files.
struct Mods {
    dir: PathBuf,
    roots: ModuleRoots,
}

impl Mods {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("zio-package-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("root dir");
        let roots = ModuleRoots::new(vec![dir.clone()]).expect("granted root");
        Mods { dir, roots }
    }

    fn write(&self, rel: &str, src: &str) {
        let path = self.dir.join(rel);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("module dir");
        }
        fs::write(&path, src).expect("write module");
    }

    fn ctx(&self) -> zio_core::context::EvalContext {
        bootstrap::language_context(self.roots.clone()).expect("language context")
    }

    fn dev_ctx(&self) -> zio_core::context::EvalContext {
        let ctx = self.ctx();
        ctx.set_dev_module_reload(true);
        ctx
    }
}

impl Drop for Mods {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn run(ctx: &zio_core::context::EvalContext, name: &str, src: &str) -> Result<Value, EvalError> {
    zio_core::bytecode::run_source(ctx, name, src)
}

fn run_ok(ctx: &zio_core::context::EvalContext, name: &str, src: &str) -> Value {
    run(ctx, name, src).unwrap_or_else(|e| panic!("{name} failed: {e}"))
}

fn run_err(ctx: &zio_core::context::EvalContext, name: &str, src: &str) -> String {
    run(ctx, name, src)
        .map(|v| panic!("{name} was expected to fail, got {v:?}"))
        .expect_err("expected a typed error")
        .to_string()
}

/// Two modules exporting the same spelling: `a/x` and `b/x` are distinct
/// names resolved through each module's own path.
#[test]
fn same_spelling_in_different_modules_resolves_distinctly() {
    let mods = Mods::new("distinct");
    mods.write("a.zio", "(module a (export [x]))\n(def x 1)\n");
    mods.write("b.zio", "(module b (export [x]))\n(def x 2)\n");
    let ctx = mods.ctx();
    let out = run_ok(&ctx, "distinct", "(require [a])\n(require [b])\n[a/x b/x]");
    assert_eq!(items(&out)[0], Value::Integer(1), "{out}");
    assert_eq!(items(&out)[1], Value::Integer(2), "{out}");
}

/// Unexported names are invisible both to `:refer` and to qualified
/// access; both misses are typed, never a nil read.
#[test]
fn unexported_names_are_invisible() {
    let mods = Mods::new("hidden");
    mods.write(
        "m.zio",
        "(module m (export [seen]))\n(def hidden 1)\n(def seen 2)\n",
    );
    let ctx = mods.ctx();
    let refer_err = run_err(&ctx, "refer-hidden", "(require [m :refer [hidden]])");
    assert!(
        refer_err.contains("does not export"),
        "refer of an unexported name must be typed: {refer_err}"
    );
    let miss = run_err(&ctx, "qualified-hidden", "(require [m])\nm/hidden");
    assert!(
        miss.contains("symbol not found"),
        "qualified miss must be the lookup error: {miss}"
    );
}

/// A bare name referred from two modules is a typed conflict naming the
/// existing source.
#[test]
fn import_conflict_between_modules_is_typed() {
    let mods = Mods::new("cross");
    mods.write("p.zio", "(module p (export [v]))\n(def v 1)\n");
    mods.write("q.zio", "(module q (export [v]))\n(def v 2)\n");
    let ctx = mods.ctx();
    let err = run_err(
        &ctx,
        "cross-module",
        "(require [p :refer [v]])\n(require [q :refer [v]])",
    );
    assert!(err.contains("import conflict"), "must be typed: {err}");
    assert!(
        err.contains("already imported from p"),
        "must name the existing source: {err}"
    );
}

/// An import colliding with a local definition is typed: a distant
/// require must not silently rewrite what existing code sees.
#[test]
fn import_conflict_with_local_definition_is_typed() {
    let mods = Mods::new("local-def");
    mods.write("p.zio", "(module p (export [v]))\n(def v 1)\n");
    let ctx = mods.ctx();
    let err = run_err(&ctx, "local-def", "(def v 10)\n(require [p :refer [v]])");
    assert!(
        err.contains("import conflict") && err.contains("already defined in this scope"),
        "must be a typed conflict against the local definition: {err}"
    );
}

/// B5 (ADR-044): a defun member lives in the function slot; the
/// qualified head reaches it, and `#'path` yields the function value.
#[test]
fn defun_export_resolves_through_both_channels() {
    let mods = Mods::new("defun-export");
    mods.write(
        "demo/syntax.zio",
        "(module demo/syntax (export [double]))\n(defun double (x) (* 2 x))\n",
    );
    let ctx = mods.ctx();
    let out = run_ok(
        &ctx,
        "defun-export",
        "(require [demo/syntax :as math])\n[(demo/syntax/double 5) (math/double 5) (call #'demo/syntax/double 4)]",
    );
    assert_eq!(items(&out)[0], Value::Integer(10), "{out}");
    assert_eq!(items(&out)[1], Value::Integer(10), "{out}");
    assert_eq!(items(&out)[2], Value::Integer(8), "{out}");
}

/// The import-conflict ledger counts a local defun as a definition.
#[test]
fn import_conflict_with_local_defun_is_typed() {
    let mods = Mods::new("local-defun");
    mods.write("p.zio", "(module p (export [v]))\n(def v 1)\n");
    let ctx = mods.ctx();
    let err = run_err(
        &ctx,
        "local-defun",
        "(defun v (x) x)\n(require [p :refer [v]])",
    );
    assert!(
        err.contains("import conflict") && err.contains("already defined in this scope"),
        "defun member must count as a local definition: {err}"
    );
}

/// Re-requiring the same module is idempotent, not a conflict.
#[test]
fn re_require_of_the_same_module_is_idempotent() {
    let mods = Mods::new("idempotent");
    mods.write("p.zio", "(module p (export [v]))\n(def v 1)\n");
    let ctx = mods.ctx();
    let out = run_ok(&ctx, "idempotent", "(require [p])\n(require [p])\np/v");
    assert_eq!(out, Value::Integer(1));
}

/// A definition after an import shadows the referral; a later re-require
/// does not overwrite it, while qualified access still sees the module.
#[test]
fn def_after_import_shadows_and_re_require_respects_it() {
    let mods = Mods::new("shadow");
    mods.write("p.zio", "(module p (export [v]))\n(def v 1)\n");
    let ctx = mods.ctx();
    let out = run_ok(
        &ctx,
        "shadow",
        "(require [p :refer [v]])\n(def v 99)\n(require [p :refer [v]])\n[v p/v]",
    );
    assert_eq!(items(&out)[0], Value::Integer(99), "{out}");
    assert_eq!(items(&out)[1], Value::Integer(1), "{out}");
}

/// The `:as` channel is a scope prefix; a collision with an existing
/// import or a local definition is the same typed conflict.
#[test]
fn alias_prefix_works_and_conflict_is_typed() {
    let mods = Mods::new("alias");
    mods.write("p.zio", "(module p (export [v]))\n(def v 7)\n");
    mods.write("q.zio", "(module q (export [w]))\n(def w 1)\n");
    mods.write("r.zio", "(module r (export [v]))\n(def v 3)\n");
    let ctx = mods.ctx();
    let out = run_ok(&ctx, "alias", "(require [p :as pp])\npp/v");
    assert_eq!(out, Value::Integer(7));

    let err = run_err(
        &ctx,
        "alias-conflict",
        "(require [p :as pp])\n(require [q :as pp])",
    );
    assert!(
        err.contains("import conflict"),
        "alias collision with an existing import must be typed: {err}"
    );
    // ADR-098 决定 5: `:as` registers a scope PREFIX, never a bare
    // binding — so a local definition of the same spelling is not a
    // conflict (the prefix table and the env are separate lanes). The
    // prefix still resolves the module's export.
    let out = run_ok(
        &ctx,
        "alias-local-kept",
        "(require [r :as rr])\n(def rr 3)\n[rr rr/v]",
    );
    assert_eq!(
        items(&out).iter().cloned().collect::<Vec<_>>(),
        vec![Value::Integer(3), Value::Integer(3)],
        "a local definition does not collide with an alias prefix, and rr/v still resolves: {out}"
    );
}

/// The spec sugar: quoted and bare list/vector specs are equivalent; a
/// quoted bare symbol is not a spec, and the retired keyword-module
/// spelling is refused.
#[test]
fn spec_sugar_quoted_and_bare() {
    let mods = Mods::new("sugar");
    mods.write("p.zio", "(module p (export [v]))\n(def v 5)\n");
    mods.write("p2.zio", "(module p2 (export [w]))\n(def w 6)\n");
    let ctx = mods.ctx();
    let out = run_ok(&ctx, "sugar", "(require '[p :as m1])\nm1/v");
    assert_eq!(out, Value::Integer(5));
    let out = run_ok(&ctx, "sugar-bare", "(require [p2 :refer [w]])\nw");
    assert_eq!(out, Value::Integer(6));

    let err = run_err(&ctx, "quoted-symbol", "(require 'p2)");
    assert!(
        err.contains("require spec must be a list or vector"),
        "a quoted bare symbol is not a spec: {err}"
    );
    let err = run_err(&ctx, "legacy-module-spec", "(require '[:p3 :as mp3])");
    assert!(
        err.contains("require") || err.contains("module"),
        "the retired keyword-module spec must be refused: {err}"
    );
}

/// A module unit is registered by evaluation, so a development
/// re-registration is immediately visible through the module path while
/// a referred name keeps its imported snapshot.
#[test]
fn qualified_access_is_live_referred_names_are_snapshots() {
    let mods = Mods::new("live");
    let ctx = mods.dev_ctx();
    run_ok(&ctx, "live-1", "(module p (export [v]))\n(def v 1)");
    run_ok(&ctx, "live-2", "(require [p :refer [v]])\n(def snapshot v)");
    run_ok(&ctx, "live-3", "(module p (export [v]))\n(def v 2)");
    let out = run_ok(&ctx, "live-4", "(require [p])\n[snapshot p/v]");
    assert_eq!(items(&out)[0], Value::Integer(1), "refer is a snapshot");
    assert_eq!(items(&out)[1], Value::Integer(2), "qualified is live");
}

/// ADR-087 D4.5: a production run refuses the same-name re-registration;
/// the first registration keeps serving.
#[test]
fn production_run_refuses_same_name_re_registration() {
    let mods = Mods::new("prod");
    let ctx = mods.ctx();
    run_ok(&ctx, "first", "(module p (export [v]))\n(def v 1)");
    let err = run_err(&ctx, "second", "(module p (export [v]))\n(def v 2)");
    assert!(
        err.contains("module-redefine") && err.contains("already registered"),
        "typed refusal, got: {err}"
    );
    let value = run_ok(&ctx, "prod-value", "(require [p])\np/v");
    assert_eq!(value, Value::Integer(1), "first registration still serves");
}

/// A module requiring itself while it is being defined is the typed
/// circular error, not a loader miss.
#[test]
fn require_of_defining_module_is_typed_circular() {
    let mods = Mods::new("circular");
    mods.write("cyc.zio", "(module cyc (require [cyc]))\n(def x 1)\n");
    let ctx = mods.ctx();
    let err = run_err(&ctx, "circular", "(require [cyc])");
    assert!(
        err.contains("circular require") && err.contains("still being defined"),
        "must be the typed definition-time circular error: {err}"
    );
}

/// Importing over an inherited name (a builtin) is ordinary lexical
/// shadowing, not a conflict.
#[test]
fn import_over_inherited_builtin_is_allowed() {
    let mods = Mods::new("inherited");
    mods.write(
        "m.zio",
        "(module m (export [get2]))\n(defun get2 (x) [:wrapped x])\n",
    );
    let ctx = mods.ctx();
    let out = run_ok(
        &ctx,
        "inherited-shadow",
        "(require [m :refer [get2]])\n(get2 :ok)",
    );
    let v = items(&out);
    assert_eq!(v[0], Value::Keyword("wrapped".into()), "{out}");
    assert_eq!(v[1], Value::Keyword("ok".into()), "{out}");
}

/// The import ledger rides through the image: an env carrying required
/// bindings records its source module, the restored closure still
/// resolves it, and a malformed ledger is refused.
#[test]
fn import_ledger_round_trips_through_the_image() {
    let mods = Mods::new("ledger");
    mods.write(
        "m.zio",
        "(module m (export [grab]))\n(defun grab () :from-m)\n",
    );
    let ctx1 = mods.ctx();
    run_ok(&ctx1, "load", "(require [m])");
    let hold = bootstrap::eval_source(
        &ctx1,
        "ledger.zio",
        "(require [m :refer [grab]])\n(def hold (fn () (grab)))\nhold",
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

    let ctx2 = mods.ctx();
    let restored = restore::restore_image(&ctx2, &image, &ImageLimits::default())
        .expect("restore with ledger");
    ctx2.env.set("hold".into(), restored[0].clone());
    let called = bootstrap::eval_source(&ctx2, "call-hold.zio", "(call hold)").expect("call");
    assert_eq!(called, Value::Keyword("from-m".into()));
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
        r#"(make-package :geo :export '[point line])
           [(package? (find-package :geo))
            (eqv? (find-package :geo) (make-package :geo :export '[point line]))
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
        r#"(make-package :p :export '[pub])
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
        "(make-package :p)\n(package-export (find-package :p) 'x)",
    );
    assert!(
        err.contains("cannot export x") && err.contains("not interned"),
        "typed ownership error: {err}"
    );
    let out = eval(
        &s,
        "export-owned",
        "(make-package :p)\n(intern (find-package :p) 'x)\n\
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
        r#"(make-package :p1 :export '[x])
           (make-package :p2)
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
        r#"(make-package :p1 :export '[x])
           (make-package :p3 :export '[x])
           (make-package :p2 :use [:p1 :p3])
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
    let err = eval_err(&s, "dangling-use", "(make-package :q :use [:nowhere])");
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
        r#"(make-package :p1 :export '[x])
           (def old (find-package :p1))
           (intern old 'kept)
           (make-package :p1 :export '[y])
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
        r#"(make-package :a :export '[x])
           (make-package :b :export '[x])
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
        r#"(make-package :pa :export '[fa])
           (make-package :pb :use [:pa] :export '[fb])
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
        r#"(make-package :geo :export '[point])
           (def first-current (current-package))
           (in-package :geo)
           (intern 'origin)
           (def geo-origin (package-lookup (find-package :geo) 'origin))
           (make-package :other)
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
    let err = eval_err(&s, "no-current", "(make-package :p)\n(intern 'x)");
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
        r#"(make-package :a)
           (make-package :b)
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
    let mods = Mods::new("macro-module-env");
    mods.write(
        "mm.zio",
        "(module mm (export [run]))\n(defun helper (x) (str \"mod:\" x))\n(defmacro wrap (e) `(helper ,e))\n(defun run () (wrap \"x\"))\n",
    );
    let ctx = mods.ctx();
    let out = run_ok(
        &ctx,
        "macro-module-env",
        "(require [mm :refer [run]])\n(defun helper (x) (str \"user:\" x))\n(run)",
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
    let mods = Mods::new("module-macros");
    mods.write(
        "mm.zio",
        "(module mm (export [greet-twice make-greeter]))\n(defun helper (x) (str \"<\" x \">\"))\n(defmacro twice-m (e) `(str ,e ,e))\n(defun greet-twice (n) (twice-m (helper n)))\n(defun make-greeter () (fn (name) (twice-m (helper name))))\n",
    );
    let ctx = mods.ctx();
    let out = run_ok(
        &ctx,
        "module-macros",
        "(require [mm :refer [greet-twice make-greeter]])\n[(greet-twice \"hi\") (call (make-greeter) \"yo\")]",
    );
    let v = items(&out);
    assert_eq!(v[0], Value::String("<hi><hi>".into()));
    assert_eq!(v[1], Value::String("<yo><yo>".into()));
}
