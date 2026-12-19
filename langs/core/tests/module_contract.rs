//! ADR-098 module contract (ADR-083 semantics retained where the ADR
//! keeps them): the unique literal file header, the body as the sibling
//! top-level forms after it, and the script/interactive boundary.
//!
//! One source unit whose first form is the module header is a module
//! unit; its body is every later same-level form. The retired wrapped
//! shape `(module M …body…)`, the old keyword/dotted names, a second or
//! nested header, and header declarations in the body are typed
//! refusals — never a silent reinterpretation.
//!
//! Every case runs on all three faces (AST, meta, VM) and every face
//! must observe the same value or the same kind of typed error.

use std::sync::Arc;

use zio_core::bootstrap::{self, ModuleRoots};
use zio_core::bytecode;
use zio_core::error::EvalError;
use zio_core::interpreter;
use zio_core::io::CapturingIoHost;
use zio_core::value::Value;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Face {
    Ast,
    Meta,
    Vm,
}

impl Face {
    const ALL: [Face; 3] = [Face::Ast, Face::Meta, Face::Vm];
    fn name(self) -> &'static str {
        match self {
            Face::Ast => "bootstrap",
            Face::Meta => "interpreter",
            Face::Vm => "bytecode",
        }
    }
}

/// ADR-087 D4.5: a production run refuses a same-name module
/// re-registration; a development run (the REPL's context) keeps the
/// replace-on-redefine semantics.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Mode {
    Production,
    Development,
}

fn context(mode: Mode) -> zio_core::context::EvalContext {
    let io = Arc::new(CapturingIoHost::new());
    let ctx =
        bootstrap::language_context_with_io(ModuleRoots::empty(), io).expect("language context");
    if mode == Mode::Development {
        ctx.set_dev_module_reload(true);
    }
    ctx
}

fn run_on(
    ctx: &zio_core::context::EvalContext,
    face: Face,
    name: &str,
    src: &str,
) -> Result<Value, EvalError> {
    match face {
        Face::Ast => bootstrap::eval_source(ctx, name, src),
        Face::Meta => interpreter::eval_source(ctx, name, src),
        Face::Vm => bytecode::run_source(ctx, name, src),
    }
}

/// Run a sequence of source units on one context; the last unit's value
/// is the observable. A module header must open its own unit, so a case
/// that requires an earlier module runs two units.
fn run_units(
    ctx: &zio_core::context::EvalContext,
    face: Face,
    name: &str,
    units: &[&str],
) -> Result<Value, EvalError> {
    let mut value = Value::Nil;
    for (index, unit) in units.iter().enumerate() {
        value = run_on(ctx, face, &format!("{name}-{index}"), unit)?;
    }
    Ok(value)
}

fn same_value_on_all_faces(name: &str, units: &[&str]) -> Value {
    let mut observed: Option<(Face, Value)> = None;
    for face in Face::ALL {
        let ctx = context(Mode::Production);
        let value = run_units(&ctx, face, name, units)
            .unwrap_or_else(|e| panic!("{name} failed on {}: {e}", face.name()));
        match &observed {
            None => observed = Some((face, value)),
            Some((first_face, first)) => assert_eq!(
                first,
                &value,
                "{name}: face {} and {} disagree",
                first_face.name(),
                face.name()
            ),
        }
    }
    observed.expect("three faces were run").1
}

fn typed_error_on_all_faces(name: &str, units: &[&str], needle: &str) {
    for face in Face::ALL {
        let ctx = context(Mode::Production);
        let err = run_units(&ctx, face, name, units)
            .map(|v| panic!("{name} succeeded on {} with {v}", face.name()))
            .expect_err("expected a typed error");
        assert!(
            err.to_string().contains(needle),
            "{name} on {}: error text missing {needle:?}: {err}",
            face.name()
        );
    }
}

/// The header is the only literal first form; the same-level forms after
/// it are the body. A qualified name needs a prior require (ADR-098
/// 决定 5), so the same context's second unit requires the module before
/// reading it through its own path (R-MOD-13).
#[test]
fn header_module_body_runs_and_qualified_access_needs_require() {
    let value = same_value_on_all_faces(
        "c1",
        &[
            "(module c1/m (export [sq]))
(defun sq (x) (* x x))",
            "(require [c1/m])
[(c1/m/sq 6)
 (count (get (module-exports \"c1/m\") :exports))]",
        ],
    );
    match &value {
        Value::Vector(items) => {
            assert_eq!(items[0], Value::Integer(36), "qualified call: {value}");
            assert_eq!(items[1], Value::Integer(1), "export surface size: {value}");
        }
        other => panic!("expected a vector of observables, got {other}"),
    }
}

/// The retired shapes are typed refusals before the body runs: the old
/// keyword/dotted name, the wrapped body, a second header, a nested
/// header, and a header that is not the first form.
#[test]
fn retired_module_shapes_are_typed_never_silent() {
    typed_error_on_all_faces(
        "c2-keyword-name",
        &["(module :c2.m (export [x]))\n(def x 1)"],
        "module",
    );
    typed_error_on_all_faces(
        "c2-wrapped",
        &["(module c2/w (export [x]) (def x 1))"],
        "module",
    );
    typed_error_on_all_faces(
        "c2-second",
        &["(module c2/s (export [x]))\n(def x 1)\n(module c2/s (export [y]))"],
        "module",
    );
    typed_error_on_all_faces(
        "c2-nested",
        &["(module c2/n (export [x]))\n(def n (module c2/inner (export [y])))\n(def y 1)"],
        "module",
    );
    typed_error_on_all_faces(
        "c2-not-first",
        &["(def before 1)\n(module c2/late (export [x]))\n(def x 1)"],
        "module",
    );
}

/// Header declarations live only in the header: `require`/`export` in the
/// body is a typed refusal, and the export surface is exactly the header
/// clause.
#[test]
fn header_declarations_do_not_appear_in_the_body() {
    typed_error_on_all_faces(
        "c3-body-export",
        &["(module c3/m (export [a]))\n(def a 1)\n(export a)"],
        "module",
    );
    let value = same_value_on_all_faces(
        "c3-surface",
        &[
            "(module c3/m (export [a]))\n(def a 1)\n(def b 2)",
            "(require [c3/m :refer [a]])\n[(module-exports \"c3/m\") a]",
        ],
    );
    let Value::Vector(items) = &value else {
        panic!("expected a vector, got {value}");
    };
    let exports = match &items[0] {
        Value::Map(map) => map.get(&Value::Keyword("exports".into())).cloned(),
        other => panic!("expected the module-exports map, got {other}"),
    };
    let Some(Value::Vector(names)) = exports else {
        panic!("expected the export vector");
    };
    assert_eq!(names.len(), 1, "only the header export is public: {value}");
    assert_eq!(items[1], Value::Integer(1));
}

/// An exported name must be the module's own binding. The diagnostic
/// prints the module's dotted display path (language-reference.org §模块).
#[test]
fn exports_must_be_owned_bindings() {
    typed_error_on_all_faces(
        "c4",
        &["(module c4/m (export [inherited]))\n(def own 1)"],
        "module c4.m export inherited is not an owned binding",
    );
}

/// Unexported names stay private: an explicit `:refer` is a typed
/// refusal, and qualified access misses as symbol-not-found. The
/// diagnostic prints the module's dotted display path.
#[test]
fn unexported_names_are_invisible() {
    typed_error_on_all_faces(
        "c5-refer",
        &[
            "(module c5/m (export [shown]))\n(def hidden 1)\n(def shown 2)",
            "(require [c5/m :refer [hidden]])",
        ],
        "module c5.m does not export owned binding hidden",
    );
    typed_error_on_all_faces(
        "c5-qualified",
        &[
            "(module c5/m (export [shown]))\n(def hidden 1)\n(def shown 2)",
            "(require [c5/m])\nc5/m/hidden",
        ],
        "symbol not found",
    );
}

/// Development re-registration replaces immediately. The `:as` alias is a
/// SCOPE PREFIX, not a keyword map (ADR-098 决定 5: `:as` lands no bare
/// name), so `al/v` re-resolves the module and follows the replacement;
/// a `:refer`-imported bare name keeps its imported value snapshot.
#[test]
fn dev_registration_replaces_and_referred_names_are_snapshots() {
    let mut observed: Option<(Face, Value)> = None;
    for face in Face::ALL {
        let ctx = context(Mode::Development);
        let value = run_units(
            &ctx,
            face,
            "c6",
            &[
                "(module c6/m (export [v]))\n(def v 1)",
                "(require [c6/m :as al :refer [v]])\n(def stale v)",
                "(module c6/m (export [v]))\n(def v 2)",
                "[stale v al/v c6/m/v]",
            ],
        )
        .unwrap_or_else(|e| panic!("c6 failed on {}: {e}", face.name()));
        match &observed {
            None => observed = Some((face, value)),
            Some((first_face, first)) => assert_eq!(
                first,
                &value,
                "c6: face {} and {} disagree",
                first_face.name(),
                face.name()
            ),
        }
    }
    let value = observed.expect("three faces were run").1;
    let Value::Vector(items) = &value else {
        panic!("expected a vector, got {value}");
    };
    assert_eq!(
        items[0],
        Value::Integer(1),
        "the referred name is a snapshot"
    );
    assert_eq!(items[1], Value::Integer(1), "the bare referred name stays");
    assert_eq!(items[2], Value::Integer(2), "the alias prefix follows");
    assert_eq!(items[3], Value::Integer(2), "the qualified read is fresh");
}

/// Production refuses a same-name re-registration before the body runs:
/// the refused definition leaves nothing behind and the first one serves.
#[test]
fn production_refuses_re_registration() {
    for face in Face::ALL {
        let ctx = context(Mode::Production);
        run_on(
            &ctx,
            face,
            "c6p-first",
            "(module c6p/m (export [v]))\n(def v 1)",
        )
        .unwrap_or_else(|e| panic!("first definition failed on {}: {e}", face.name()));
        let err = run_on(
            &ctx,
            face,
            "c6p-second",
            "(module c6p/m (export [v]))\n(def v 2)\n(def leaked 9)",
        )
        .expect_err("a production run must refuse a same-name re-registration");
        let text = err.to_string();
        assert!(
            text.contains("module-redefine") && text.contains("already registered"),
            "{}: typed refusal, got: {text}",
            face.name()
        );
        let err = run_on(&ctx, face, "c6p-leak", "c6p/m/leaked")
            .expect_err("the refused body must leave no definition behind");
        assert!(
            err.to_string().contains("not found"),
            "{}: no leaked definition, got: {err}",
            face.name()
        );
        let value = run_on(&ctx, face, "c6p-value", "(require [c6p/m])\nc6p/m/v")
            .unwrap_or_else(|e| panic!("first registration must still serve: {e}"));
        assert_eq!(value, Value::Integer(1), "{}: first value", face.name());
    }
}

/// Script mode has no host grants: config/argv are ordinary misses.
#[test]
fn script_mode_has_no_host_grants() {
    typed_error_on_all_faces("c7-config", &["(config :argv)"], "symbol not found: config");
    typed_error_on_all_faces("c7-argv", &["argv"], "symbol not found: argv");
}

/// Packages and modules do not proxy each other.
#[test]
fn package_and_module_do_not_proxy_each_other() {
    let value = same_value_on_all_faces(
        "c8",
        &[
            "(module c8/m (export [v]))\n(def v 11)\n(make-package :c8.p :export '[w])",
            "(require [c8/m])
[(find-package :c8.m)
 (package? (find-package :c8.p))
 (get (module-exports :c8.p) :status)
 (count (get (module-exports \"c8/m\") :exports))
 (do (intern (find-package :c8.p) 'w) (package-lookup (find-package :c8.p) 'w))]",
        ],
    );
    let Value::Vector(items) = &value else {
        panic!("expected a vector of observables, got {value}");
    };
    assert_eq!(items[0], Value::Nil, "a module is not a package: {value}");
    assert_eq!(items[1], Value::Boolean(true), "the package is a package");
    assert_eq!(
        items[2],
        Value::Keyword("not-loaded".into()),
        "a package is not a module: {value}"
    );
    assert_eq!(items[3], Value::Integer(1), "the module is a module");
    assert_eq!(
        items[4],
        Value::Keyword("external".into()),
        "package interns and exports on its own terms"
    );
}
