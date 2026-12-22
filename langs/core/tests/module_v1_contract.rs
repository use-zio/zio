//! R-MOD-13 v1 slice 1 contract: the declarative module header running
//! for real — same-package `require`, alias/bare-name separation, dual
//! -slot import fidelity (双槽保真), qualified-access gating (限定访问
//! 必须显式 require), import-conflict rollback (导入冲突回滚), and the
//! literal header clauses the spec pins (exact arity, singleton clauses,
//! legal option enums).
//!
//! Faces: the AST face (bootstrap::eval_source) and the VM face
//! (bytecode::run_source — the CLI production path) must agree. The meta
//! face (evaluator.zio) does not carry the v1 header yet; wiring it is a
//! registered remaining item of the R-MOD-13 slice, so these contracts
//! pin the two faces that produce it.

use std::fs;
use std::path::PathBuf;

use zio_core::bootstrap::{self, ModuleRoots};
use zio_core::bytecode;
use zio_core::context::EvalContext;
use zio_core::error::EvalError;
use zio_core::value::Value;

fn int(n: i64) -> Value {
    Value::Integer(n)
}

struct Root {
    dir: PathBuf,
    ctx: EvalContext,
}

impl Root {
    /// A granted module root with one dependency module on disk:
    /// `pkg/base.zio`, exporting the function `run` and the value `tag`.
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("zio-module-v1-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("pkg")).expect("root dir");
        fs::write(
            dir.join("pkg/base.zio"),
            "(module pkg/base (edition 1) (export [run tag]))\n(defun run (x) (+ x 1))\n(def tag \"base-v1\")",
        )
        .expect("write pkg/base.zio");
        let roots = ModuleRoots::new(vec![dir.clone()]).expect("granted root");
        let ctx = bootstrap::language_context(roots).expect("language context");
        Root { dir, ctx }
    }

    fn run_vm(&self, name: &str, src: &str) -> Result<Value, EvalError> {
        bytecode::run_source(&self.ctx, name, src)
    }

    fn run_ast(&self, name: &str, src: &str) -> Result<Value, EvalError> {
        bootstrap::eval_source(&self.ctx, name, src)
    }

    /// A fresh production context over the same granted root. A test
    /// that runs the same module definition on a second face uses this:
    /// ADR-087 D4.5 热重载边界 refuses a same-name re-registration on
    /// one production context, so the second face's definition runs on
    /// its own context instead of silently replacing.
    fn run_ast_fresh(&self, name: &str, src: &str) -> Result<Value, EvalError> {
        let roots = ModuleRoots::new(vec![self.dir.clone()]).expect("granted root");
        let ctx = bootstrap::language_context(roots).expect("language context");
        bootstrap::eval_source(&ctx, name, src)
    }

    fn vector(value: &Value) -> Vec<Value> {
        match value {
            Value::Vector(v) => v.iter().cloned().collect(),
            other => panic!("expected vector, got {other:?}"),
        }
    }
}

impl Drop for Root {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

/// A declarative module requires its same-package dependency and calls
/// it through the required full path — on both faces.
#[test]
fn same_package_require_enables_qualified_access() {
    let root = Root::new("gated");
    let script = "\
(require [pkg/base])
(defun go () (pkg/base/run 41))
(go)";
    for (face, value) in [
        ("vm", root.run_vm("script", script)),
        ("ast", root.run_ast("script", script)),
    ] {
        let value = value.unwrap_or_else(|e| panic!("{face} face failed: {e}"));
        assert_eq!(value, int(42), "{face} face");
    }
}

/// Inside a module scope, a qualified name whose module IS loaded but
/// was NOT required by this module is refused — the gate is closed even
/// though the global table could answer (禁止绕过 require 查全局表).
#[test]
fn qualified_access_without_require_is_refused() {
    let root = Root::new("unrequired");
    // Load the dependency into the shared table, into a throwaway script
    // scope — not into any module.
    root.run_vm("load", "(require [pkg/base :refer []])")
        .expect("load pkg/base");
    // The gate bites when the qualified symbol is actually RESOLVED:
    // call the exported wrapper from outside.
    let src =
        "(module pkg/app (edition 1) (export [go]))\n(defun go () (pkg/base/run 41))\n(pkg/app/go)";
    let err = root
        .run_ast("app", src)
        .expect_err("unrequired qualified access must fail");
    assert!(
        err.to_string().contains("symbol not found"),
        "typed miss, got: {err}"
    );
}

/// `:as` NEVER imports bare names (R-MOD-13): the alias resolves, the
/// bare export name stays unbound.
#[test]
fn alias_does_not_pollute_bare_names() {
    let root = Root::new("alias");
    let script = "(require [pkg/base :as b]) (b/run 1)";
    let value = root.run_vm("script", script).expect("alias script");
    assert_eq!(value, int(2));
    let probe = root
        .run_vm("probe", "(run 1)")
        .expect_err("bare `run` must stay unbound");
    assert!(
        probe.to_string().contains("symbol not found"),
        "got: {probe}"
    );
}

/// `:refer` imports bare names; a name exported in BOTH slots arrives in
/// both (双槽保真): head position calls it, value position reads it.
#[test]
fn refer_is_dual_slot_faithful() {
    let root = Root::new("dual");
    fs::write(
        root.dir.join("pkg/base.zio"),
        "(module pkg/base (export [run tag]))\n(defun run (x) (+ x 1))\n(defun tag () :fn-slot)\n(def tag :value-slot)",
    )
    .expect("rewrite pkg/base.zio");
    let script = "(require [pkg/base :refer [run tag]]) [(run 1) (tag) tag]";
    let value = root.run_vm("script", script).expect("dual-slot script");
    let items = Root::vector(&value);
    assert_eq!(items[0], int(2));
    assert_eq!(items[1], Value::Keyword("fn-slot".into()));
    assert_eq!(items[2], Value::Keyword("value-slot".into()));
}

/// ADR-087 D4: the vector spec shape selects the declarative semantics
/// for a colon-free SINGLE-SEGMENT name too — `[app :as m]` rides the
/// same `parse_require_spec`/`install_require_spec` path as a `/`-path,
/// so `:as` is a scope prefix and no bare name lands. Legacy dotted and
/// keyword heads keep the pre-v1 branch.
#[test]
fn single_segment_vector_spec_is_declarative() {
    let root = Root::new("single");
    fs::write(
        root.dir.join("app.zio"),
        "(module app (edition 1) (export [hi]))\n(defun hi () \"app-v1\")",
    )
    .expect("write app.zio");
    let script = "(require [app :as m]) (m/hi)";
    for (face, value) in [
        ("vm", root.run_vm("script", script)),
        ("ast", root.run_ast_fresh("script", script)),
    ] {
        let value = value.unwrap_or_else(|e| panic!("{face} face failed: {e}"));
        assert_eq!(value, Value::String("app-v1".into()), "{face} face");
    }
    // `:as` is a prefix only: the bare export name stays unbound.
    let probe = root
        .run_ast_fresh("probe", "(require [app :as m]) (hi)")
        .expect_err("bare `hi` must stay unbound");
    assert!(probe.to_string().contains("not found"), "got: {probe}");
}

/// A failing name of one require rolls back the names that same require
/// already installed (导入冲突回滚) — and the prefix it registered.
#[test]
fn import_conflict_rolls_back_partial_import() {
    let root = Root::new("rollback");
    let script = "(require [pkg/base :refer [run missing]])";
    let err = root
        .run_vm("script", script)
        .expect_err("missing export must fail");
    assert!(
        err.to_string()
            .contains("does not export owned binding missing"),
        "typed failure, got: {err}"
    );
    // `run` must NOT survive the failed require.
    let probe = root
        .run_vm("probe", "(run 1)")
        .expect_err("`run` must be rolled back");
    assert!(
        probe.to_string().contains("symbol not found"),
        "got: {probe}"
    );
}

/// The header is literal: a recognized clause with a wrong payload shape
/// is a typed parse error, never a silently skipped body form.
#[test]
fn malformed_header_clauses_are_typed_errors() {
    let root = Root::new("malformed");
    // Duplicate singleton clause.
    let src = "(module pkg/dup (shape cl) (shape other))";
    let err = root
        .run_ast("dup", src)
        .expect_err("duplicate shape clause must fail");
    assert!(
        err.to_string()
            .contains("duplicate module header clause (shape)"),
        "got: {err}"
    );
    // Extra payload form: `(edition 1 (effect ...))` swallows nothing.
    let src = "(module pkg/extra (edition 1 (effect (read))))";
    let err = root
        .run_ast("extra", src)
        .expect_err("over-long clause must fail");
    assert!(
        err.to_string().contains("takes exactly one payload form"),
        "got: {err}"
    );
    // Illegal enum value.
    let src = "(module pkg/bad (safety :paranoid))";
    let err = root
        .run_ast("bad", src)
        .expect_err("illegal safety mode must fail");
    assert!(err.to_string().contains("safety"), "got: {err}");
}

/// An empty require clause is accepted as the empty spec list (and so
/// imports nothing), while header and body still split correctly.
#[test]
fn empty_require_clause_is_the_empty_spec_list() {
    let root = Root::new("empty-require");
    let src = "(module pkg/quiet (edition 1) (require []) (export [go]))\n(defun go () 7)";
    root.run_ast("quiet", src).expect("empty require clause");
    let script = "(require [pkg/quiet :refer [go]]) (go)";
    let value = root.run_vm("script", script).expect("use quiet module");
    assert_eq!(value, int(7));
}

/// The legacy module shapes are REFUSED, not kept working (ADR-098
/// 决定 1): the keyword-named module header and the legacy `:export`
/// clause are retired spellings, and the flat `require` module-name
/// form is retired too. Each refusal is typed and names what is
/// wrong — never a silent re-interpretation.
#[test]
fn legacy_module_shapes_are_refused() {
    let root = Root::new("legacy");
    // The keyword-named header: the name must be a `/`-path.
    let err = root
        .run_vm(
            "lib",
            "(module :legacy.math :export [double] (defun double (x) (* 2 x)))",
        )
        .expect_err("the keyword module name must be refused");
    assert!(
        err.to_string().contains("keyword spelling is retired"),
        "the keyword spelling is retired by name: {err}"
    );
    // The legacy `:export` clause inside the header: the header accepts
    // only the literal declaration clauses.
    let err = root
        .run_vm("lib", "(module legacy/math :export [double])")
        .expect_err("the legacy :export clause must be refused");
    assert!(
        err.to_string()
            .contains("module declaration must be the file's first and only header form"),
        "the retired :export clause is refused by the header rule: {err}"
    );
    // The flat require form: one `[path :as … :refer …]` spec only.
    let err = root
        .run_vm("script", "(require :legacy.math :refer [double])")
        .expect_err("the flat require form must be refused");
    assert!(
        err.to_string()
            .contains("the flat module-name form is retired"),
        "the flat require form is retired by name: {err}"
    );
}

/// `:rename` maps source → target: the local name resolves the export
/// the module PUBLISHED, not whatever happens to share the target
/// spelling (R-MOD-13 rename lookup), and the source spelling stays
/// unbound locally.
#[test]
fn rename_resolves_the_source_export() {
    let root = Root::new("rename");
    let script = "(require [pkg/base :refer [run tag] :rename {run go tag label}])\
                  [(go 41) label]";
    let value = root.run_vm("script", script).expect("renamed require");
    let items = Root::vector(&value);
    assert_eq!(items[0], int(42));
    assert_eq!(items[1], Value::String("base-v1".into()));
    // The source spellings are NOT bare names here.
    for probe_src in ["(run 1)", "tag"] {
        let probe = root
            .run_vm("probe", probe_src)
            .expect_err("source spelling must stay unbound");
        assert!(
            probe.to_string().contains("symbol not found"),
            "got: {probe}"
        );
    }
}

#[test]
fn renamed_macro_expands_the_selected_export_even_when_the_target_exists() {
    let root = Root::new("rename-macro");
    fs::write(
        root.dir.join("pkg/macros.zio"),
        "(module pkg/macros (export [answer local]))\n(defmacro answer () 42)\n(defmacro local () 99)",
    ).unwrap();
    fs::write(
        root.dir.join("pkg/use.zio"),
        "(module pkg/use (require [pkg/macros :refer [answer] :rename {answer local}]) (export [run]))\n(defun run () (local))",
    ).unwrap();
    let script = "(require [pkg/use :as u]) (u/run)";
    assert_eq!(root.run_vm("script", script).unwrap(), int(42));
    assert_eq!(root.run_ast_fresh("script", script).unwrap(), int(42));
}

/// Two selections landing on one target name is a typed conflict —
/// including a `:rename` that collides with another selected export.
#[test]
fn duplicate_target_in_refer_is_typed_error() {
    let root = Root::new("dup-target");
    let script = "(require [pkg/base :refer [run tag] :rename {run tag}])";
    let err = root
        .run_vm("script", script)
        .expect_err("rename collision must fail");
    assert!(err.to_string().contains("installs tag twice"), "got: {err}");
}

/// `:refer` reads the module's EXPORT SURFACE: a private binding is
/// refused as a bare import AND stays invisible behind the qualified
/// gate (R-MOD-13 显式导出).
#[test]
fn refer_private_binding_is_refused() {
    let root = Root::new("private");
    fs::write(
        root.dir.join("pkg/base.zio"),
        "(module pkg/base (export [run]))\n(defun run (x) (+ x 1))\n(defun hidden () :secret)",
    )
    .expect("rewrite pkg/base.zio");
    let err = root
        .run_vm("script", "(require [pkg/base :refer [hidden]])")
        .expect_err("private binding must be refused");
    assert!(
        err.to_string()
            .contains("does not export owned binding hidden"),
        "got: {err}"
    );
    let probe = root
        .run_vm("probe", "(require [pkg/base]) (pkg/base/hidden)")
        .expect_err("qualified private access must be refused");
    assert!(
        probe.to_string().contains("symbol not found"),
        "got: {probe}"
    );
}

/// An alias conflict is refused before anything is registered: the
/// first prefix keeps its module, and the losing module is still
/// requirable under its own path afterwards.
#[test]
fn alias_conflict_keeps_the_first_prefix() {
    let root = Root::new("alias-conflict");
    fs::write(
        root.dir.join("pkg/other.zio"),
        "(module pkg/other (edition 1) (export [bump]))\n(defun bump (x) (+ x 2))",
    )
    .expect("write pkg/other.zio");
    let err = root
        .run_vm(
            "script",
            "(require [pkg/base :as b]) (require [pkg/other :as b])",
        )
        .expect_err("second :as on a taken prefix must fail");
    assert!(
        err.to_string()
            .contains("prefix b already maps to pkg.base"),
        "got: {err}"
    );
    // The losing module still requires cleanly under its own path.
    let value = root
        .run_vm("script2", "(require [pkg/other]) (pkg/other/bump 1)")
        .expect("own-path prefix after conflict");
    assert_eq!(value, int(3));
    // And the winner's alias is unaffected by the failed attempt.
    let value = root
        .run_vm("script3", "(require [pkg/base :as b]) (b/run 41)")
        .expect("first alias intact");
    assert_eq!(value, int(42));
}

/// A header `reexport` forwards the dependency's exports through this
/// module: bare `:refer`, the qualified gate and the dependency's own
/// qualified path all agree (R-MOD-13 reexport).
#[test]
fn reexport_forwards_dependency_exports() {
    let root = Root::new("reexport");
    fs::write(
        root.dir.join("pkg/mid.zio"),
        "(module pkg/mid (edition 1) (require [pkg/base]) (reexport [pkg/base [run]]) (export [own]))\n(defun own () 1)",
    )
    .expect("write pkg/mid.zio");
    let script = "(require [pkg/mid :refer [run own]]) [(run 41) (own)]";
    let value = root.run_vm("script", script).expect("reexported require");
    let items = Root::vector(&value);
    assert_eq!(items[0], int(42));
    assert_eq!(items[1], int(1));
    let value = root
        .run_vm("script2", "(require [pkg/mid]) (pkg/mid/run 41)")
        .expect("reexported qualified access");
    assert_eq!(value, int(42));
}

/// A circular require — A→B→A, or a module requiring itself — is a
/// stable typed error on every attempt: the failed install cleans up,
/// so a retry hits the same refusal instead of a loader re-entry.
#[test]
fn circular_require_is_typed_and_retryable() {
    let root = Root::new("circular");
    fs::write(
        root.dir.join("pkg/a.zio"),
        "(module pkg/a (edition 1) (require [pkg/b]))\n(defun a () 1)",
    )
    .expect("write pkg/a.zio");
    fs::write(
        root.dir.join("pkg/b.zio"),
        "(module pkg/b (edition 1) (require [pkg/a]))\n(defun b () 2)",
    )
    .expect("write pkg/b.zio");
    fs::write(
        root.dir.join("pkg/s.zio"),
        "(module pkg/s (edition 1) (require [pkg/s]))\n(defun s () 3)",
    )
    .expect("write pkg/s.zio");
    for attempt in 0..2 {
        let err = match root.run_vm("script", "(require [pkg/a])") {
            Ok(value) => {
                panic!("attempt {attempt}: circular require must fail, got {value:?}")
            }
            Err(error) => error.to_string(),
        };
        assert!(
            err.contains("circular require") && err.contains("still being defined"),
            "attempt {attempt}: {err}"
        );
    }
    let err = root
        .run_vm("script", "(require [pkg/s])")
        .expect_err("self-require must fail");
    assert!(err.to_string().contains("circular require"), "got: {err}");
}

/// A vector require spec in the header is a declarative clause on the
/// VM face too (the compiler recognizes it, the runtime parses it).
#[test]
fn vector_require_spec_is_a_header_clause_on_vm_face() {
    let root = Root::new("vec-spec");
    let src = "(module pkg/vec (edition 1) (require [pkg/base]) (export [go]))\n(defun go () (pkg/base/run 41))";
    root.run_vm("lib", src).expect("vector spec header");
    let value = root
        .run_vm("script", "(require [pkg/vec :refer [go]]) (go)")
        .expect("vector spec module");
    assert_eq!(value, int(42));
}

/// Malformed literal-clause arity reaches the runtime header parser as
/// a typed parse error on the VM face too — never an ordinary body
/// form (R-MOD-13 字面合同, compiler mirror).
#[test]
fn malformed_header_arity_is_typed_on_vm_face() {
    let root = Root::new("vm-malformed");
    let err = root
        .run_vm("lib", "(module pkg/extra (edition 1 (effect (read))))")
        .expect_err("over-long clause must fail");
    assert!(
        err.to_string().contains("takes exactly one payload form"),
        "got: {err}"
    );
    let err = root
        .run_vm("lib", "(module pkg/none (edition))")
        .expect_err("payload-less clause must fail");
    assert!(err.to_string().contains("needs an integer"), "got: {err}");
}

/// A trailing `//` is the member named `/` (R-MOD-13): `m//` resolves
/// the module's own division alongside the core's standalone `/`.
#[test]
fn member_slash_qualified_name_resolves() {
    let root = Root::new("member-slash");
    fs::write(
        root.dir.join("pkg/slash.zio"),
        "(module pkg/slash (export [/]))\n(defun / (x y) (- x y))",
    )
    .expect("write pkg/slash.zio");
    let value = root
        .run_vm("script", "(require [pkg/slash :as s]) (s// 10 4)")
        .expect("aliased member slash");
    assert_eq!(value, int(6));
    let value = root
        .run_vm("script2", "(require [pkg/slash]) (pkg/slash// 10 5)")
        .expect("full-path member slash");
    assert_eq!(value, int(5));
    // The core's standalone division is untouched.
    let value = root.run_vm("script3", "(/ 10 4)").expect("core division");
    assert_eq!(value.to_string(), "5/2");
}

/// `:exclude` drops a name from the selection — with `:refer :all` AND
/// with an explicit `:refer [names]` list (R-MOD-13 :exclude 组合),
/// and the excluded name stays reachable through the qualified gate.
#[test]
fn exclude_drops_names_from_both_selection_shapes() {
    let root = Root::new("exclude");
    let value = root
        .run_vm(
            "script",
            "(require [pkg/base :refer :all :exclude [tag]]) (run 1)",
        )
        .expect("all-minus-excluded");
    assert_eq!(value, int(2));
    let probe = root
        .run_vm(
            "probe",
            "(require [pkg/base :refer :all :exclude [tag]]) tag",
        )
        .expect_err("excluded name must stay unbound");
    assert!(
        probe.to_string().contains("symbol not found"),
        "got: {probe}"
    );
    // Explicit refer list: the excluded name is dropped, the others land.
    let value = root
        .run_vm(
            "script2",
            "(require [pkg/base :refer [run tag] :exclude [tag]]) (run 41)",
        )
        .expect("explicit-minus-excluded");
    assert_eq!(value, int(42));
    let probe = root
        .run_vm(
            "probe2",
            "(require [pkg/base :refer [run tag] :exclude [tag]]) tag",
        )
        .expect_err("excluded explicit name must stay unbound");
    assert!(
        probe.to_string().contains("symbol not found"),
        "got: {probe}"
    );
    // The qualified gate still reaches the excluded export.
    let value = root
        .run_vm("script3", "(require [pkg/base]) [pkg/base/tag]")
        .expect("qualified access survives exclusion");
    assert_eq!(Root::vector(&value)[0], Value::String("base-v1".into()));
}

/// `(shape cl)` translates into a trailing require of the Shape
/// surface on the SAME require path (ADR-087 §3): the shape macros are
/// bare names in the module body, explicit `:refer` names keep
/// priority, and `clj`/`scheme` are named errors (open item).
#[test]
fn shape_clause_requires_the_shape_surface() {
    let root = Root::new("shape");
    fs::create_dir_all(root.dir.join("std/src/shape")).expect("shape dir");
    fs::write(
        root.dir.join("std/src/shape/cl.zio"),
        "(module std/shape/cl (edition 1) (export [when-shape]))\n(defmacro when-shape (c t e) (list 'if c t e))",
    )
    .expect("write std/src/shape/cl.zio");
    let src = "(module pkg/shaped (edition 1) (shape cl) (export [go]))\n(defun go () (when-shape true 1 2))";
    root.run_ast("shaped", src)
        .expect("shape module on AST face");
    let script = "(require [pkg/shaped :refer [go]]) (go)";
    let value = root.run_vm("script", script).expect("use shaped module");
    assert_eq!(value, int(1));

    let err = root
        .run_ast("clj", "(module pkg/clj (edition 1) (shape clj))")
        .expect_err("clj shape is the open item");
    assert!(
        err.to_string().contains("shape clj") && err.to_string().contains("not enabled"),
        "got: {err}"
    );
    let err = root
        .run_vm(
            "lib",
            "(module pkg/unknown (edition 1) (shape unknown-dialect))",
        )
        .expect_err("unknown shape must be refused");
    assert!(err.to_string().contains("not enabled"), "got: {err}");
}

/// ADR-087 D4.3 直列 spec: a header `(require [pkg/base :as b])` is a
/// declarative clause whose single payload form is ONE spec — the alias
/// resolves qualified and NO bare export name lands in the module
/// (no bare pollution), on both faces.
#[test]
fn inline_require_single_spec_aliases_without_bare_pollution() {
    let root = Root::new("inline-single");
    let src = "(module pkg/app (edition 1) (require [pkg/base :as b]) (export [go]))\n(defun go () (b/run 1))";
    for (face, run) in [
        ("vm", root.run_vm("lib", src)),
        ("ast", root.run_ast_fresh("lib", src)),
    ] {
        run.unwrap_or_else(|e| panic!("{face} face failed: {e}"));
    }
    for face in ["vm", "ast"] {
        let script = "(require [pkg/app :refer [go]]) (go)";
        // `go` works through the alias inside the module…
        let value = root
            .run_vm(&format!("use-{face}"), script)
            .unwrap_or_else(|e| panic!("{face} face: {e}"));
        assert_eq!(value, int(2), "{face} face");
    }
    // …but the bare `run` never entered the module scope: a module-local
    // function reading the bare name is a typed miss, even though the
    // dependency is loaded and aliased.
    let src = "(module pkg/leak (edition 1) (require [pkg/base :as b]) (export [leak]))\n(defun leak () run)";
    for (face, run) in [
        ("vm", root.run_vm("leak-lib", src)),
        ("ast", root.run_ast_fresh("leak-lib", src)),
    ] {
        run.unwrap_or_else(|e| panic!("{face} face failed: {e}"));
    }
    for (face, run) in [
        (
            "vm",
            root.run_vm("leak-use", "(require [pkg/leak :refer [leak]]) (leak)"),
        ),
        (
            "ast",
            root.run_ast("leak-use", "(require [pkg/leak :refer [leak]]) (leak)"),
        ),
    ] {
        let err = run.expect_err("{face}: bare `run` must stay unbound");
        assert!(
            err.to_string().contains("symbol not found"),
            "{face} face: {err}"
        );
    }
}

/// ADR-087 D4.3 直列 spec: one clause carrying MULTIPLE specs —
/// `(require [pkg/base :refer [run]] [pkg/other :refer [bump]])` —
/// lands every spec's names, and a failing LATER spec rolls the
/// earlier spec's install back: the module definition fails typed and
/// the dependency stays cleanly requirable.
#[test]
fn inline_require_multi_spec_installs_and_rolls_back() {
    let root = Root::new("inline-multi");
    fs::write(
        root.dir.join("pkg/other.zio"),
        "(module pkg/other (edition 1) (export [bump]))\n(defun bump (x) (+ x 2))",
    )
    .expect("write pkg/other.zio");
    let src = "(module pkg/multi (edition 1) (require [pkg/base :refer [run]] [pkg/other :refer [bump]]) (export [go]))\n(defun go () [(run 40) (bump 1)])";
    root.run_vm("lib", src)
        .expect("multi-spec module on VM face");
    root.run_ast_fresh("lib", src)
        .expect("multi-spec module on AST face");
    let value = root
        .run_vm("use", "(require [pkg/multi :refer [go]]) (go)")
        .expect("multi-spec module works");
    assert_eq!(Root::vector(&value), vec![int(41), int(3)]);

    // A failing later spec rejects the whole clause — and the first
    // spec's already-installed names go with it.
    let src = "(module pkg/roll (edition 1)\
               (require [pkg/base :refer [run]] [pkg/base :refer [missing]]))";
    let err = root
        .run_vm("roll", src)
        .expect_err("failing later spec must fail the module");
    assert!(
        err.to_string()
            .contains("does not export owned binding missing"),
        "typed failure, got: {err}"
    );
    // The dependency survives the failed definition untouched.
    let value = root
        .run_vm("after", "(require [pkg/base :as b]) (b/run 1)")
        .expect("dependency still requirable after rollback");
    assert_eq!(value, int(2));
}

/// ADR-087 D4.3 直列 spec: a malformed inline spec in a module header
/// is a typed parse/install error on both faces — never a body form
/// and never a partial install.
#[test]
fn inline_require_malformed_spec_is_typed_on_both_faces() {
    let root = Root::new("inline-malformed");
    for (face, run) in [
        (
            "vm",
            root.run_vm(
                "lib",
                "(module pkg/bad (edition 1) (require [pkg/base :as]))",
            ),
        ),
        (
            "ast",
            root.run_ast(
                "lib",
                "(module pkg/bad (edition 1) (require [pkg/base :as]))",
            ),
        ),
    ] {
        let err = run.expect_err("{face}: optionless :as must fail");
        assert!(
            err.to_string().contains(":as needs a value"),
            "{face} face: {err}"
        );
    }
    // A missing export fails the module definition at install time.
    for (face, run) in [
        (
            "vm",
            root.run_vm(
                "lib2",
                "(module pkg/bad2 (edition 1) (require [pkg/base :refer [missing]]))",
            ),
        ),
        (
            "ast",
            root.run_ast(
                "lib2",
                "(module pkg/bad2 (edition 1) (require [pkg/base :refer [missing]]))",
            ),
        ),
    ] {
        let err = run.expect_err("{face}: missing export must fail");
        assert!(
            err.to_string()
                .contains("does not export owned binding missing"),
            "{face} face: {err}"
        );
    }
}

/// ADR-087 D4.3 直列 spec: `(reexport [pkg/base [run]])` forwards the
/// named exports through this module — one entry, no `[[…]]` wrapper —
/// and multiple entries forward from several dependencies.
#[test]
fn inline_reexport_forwards_named_and_multiple_entries() {
    let root = Root::new("inline-reexport");
    fs::write(
        root.dir.join("pkg/other.zio"),
        "(module pkg/other (edition 1) (export [bump]))\n(defun bump (x) (+ x 2))",
    )
    .expect("write pkg/other.zio");
    let src = "(module pkg/mid (edition 1) (require [pkg/base] [pkg/other]) (reexport [pkg/base [run]] [pkg/other [bump]]) (export [own]))\n(defun own () 1)";
    root.run_vm("lib", src).expect("inline reexport on VM face");
    root.run_ast_fresh("lib", src)
        .expect("inline reexport on AST face");
    let value = root
        .run_vm(
            "use",
            "(require [pkg/mid :refer [run bump own]]) [(run 41) (bump 1) (own)]",
        )
        .expect("reexported names land bare");
    assert_eq!(Root::vector(&value), vec![int(42), int(3), int(1)]);
    let value = root
        .run_vm("use2", "(require [pkg/mid]) (pkg/mid/run 41)")
        .expect("reexported name answers the qualified gate");
    assert_eq!(value, int(42));
    // A malformed entry is a typed parse error, not a body form.
    let err = root
        .run_vm(
            "bad",
            "(module pkg/bad (edition 1) (reexport [pkg/base run]))",
        )
        .expect_err("name entry must fail");
    assert!(
        err.to_string().contains("reexport names must be"),
        "got: {err}"
    );
}

/// R-MOD-13 遮蔽登记: a module top-level definition over an explicit
/// `:refer` import is a typed conflict UNLESS the header declared it
/// `(shadow [name …])` — and the rejection happens at the definition
/// itself, before later body forms execute. Good and bad isolation,
/// both faces.
#[test]
fn shadow_gate_rejects_and_allows_module_definitions() {
    let root = Root::new("shadow");
    // The bad case: defn over an unshadowed import is refused, and the
    // body form AFTER the offending definition never runs.
    let src = "(module pkg/bad (edition 1) (require [pkg/base :refer [run]]))\n(def side 1)\n(defun run () :local)\n(def ran :body-after-run)";
    for (face, run) in [
        ("vm", root.run_vm("lib", src)),
        ("ast", root.run_ast("lib", src)),
    ] {
        let err = run.expect_err("{face}: defn over an unshadowed import must fail");
        let text = err.to_string();
        assert!(
            text.contains("definition conflict") && text.contains("run"),
            "{face} face: {err}"
        );
        assert!(
            !text.contains("body-after-run"),
            "{face} face: rejection must be a typed gate, not a later collision: {err}"
        );
    }
    // The module never registered, and the dependency is untouched.
    let err = root
        .run_vm("after", "(require [pkg/bad :refer [run]])")
        .expect_err("failed module must not be registered");
    assert!(err.to_string().contains("pkg.bad"), "got: {err}");
    let value = root
        .run_vm("dep", "(require [pkg/base :as b]) (b/run 41)")
        .expect("dependency intact after the shadow rejection");
    assert_eq!(value, int(42));

    // The good case: `(shadow [run])` lets the module definition land —
    // value slot, function slot and macro slot alike — and the local
    // definition is what the module exports.
    fs::write(
        root.dir.join("pkg/vals.zio"),
        "(module pkg/vals (edition 1) (export [tag]))\n(def tag \"imported\")",
    )
    .expect("write pkg/vals.zio");
    let src = "(module pkg/good (edition 1) (require [pkg/base :refer [run]] [pkg/vals :refer [tag]]) (shadow [run tag]) (export [run tag m tagm]))\n(def tag \"local\")\n(defun run (x) (+ x 100))\n(defmacro m () 7)\n(defmacro tagm () :macro-ok)";
    for (face, run) in [
        ("vm", root.run_vm("good", src)),
        ("ast", root.run_ast_fresh("good", src)),
    ] {
        run.unwrap_or_else(|e| panic!("{face} face: shadowed definitions must land: {e}"));
    }
    let value = root
        .run_vm(
            "use-good",
            "(require [pkg/good :refer [run tag m tagm]]) [(run 1) tag (m) (tagm)]",
        )
        .expect("shadowed module exports the local definitions");
    let items = Root::vector(&value);
    assert_eq!(items[0], int(101));
    assert_eq!(items[1], Value::String("local".into()));
    assert_eq!(items[2], int(7));
    assert_eq!(items[3], Value::Keyword("macro-ok".into()));
}

/// R-MOD-13 遮蔽登记 scope: the gate covers module top-level
/// definitions of every kind (def, defn, defmacro, defgeneric,
/// defclass); a script-level require keeps the ADR-024 定义遮蔽导入
/// behavior — a top-level script definition over an import is legal.
#[test]
fn shadow_gate_covers_definition_kinds_and_spares_scripts() {
    let root = Root::new("shadow-kinds");
    // defclass and defgeneric over an unshadowed import are refused too.
    for (kind, form) in [
        ("defgeneric", "(defgeneric run (x))"),
        ("defclass", "(defclass run [] [])"),
        ("defmacro", "(defmacro run () 1)"),
        ("def", "(def run 1)"),
    ] {
        let src = format!("(module pkg/k (edition 1) (require [pkg/base :refer [run]]))\n{form}");
        let err = root
            .run_vm("kinds", &src)
            .expect_err("{kind} over an unshadowed import must fail");
        assert!(
            err.to_string().contains("definition conflict"),
            "{kind}: {err}"
        );
    }
    // A script-level require keeps definition-wins semantics (ADR-024
    // 定义遮蔽导入): the AST face evaluates form-by-form, so a top-level
    // script definition over an import is legal. (The VM face compiles
    // a whole script with ADR-062 define-begin hoisted to script entry,
    // so a same-script require-then-defn is an import conflict there by
    // design — a separate concern, not the module gate.)
    let value = root
        .run_ast(
            "script",
            "(require [pkg/base :refer [run]]) (defun run (x) (* x 3)) (run 14)",
        )
        .expect("script-level definition over an import is legal");
    assert_eq!(value, int(42));
}

#[test]
fn probe_vm_module_def_leak() {
    let dir = std::env::temp_dir().join(format!("zio-probe-shadow-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("pkg")).expect("root dir");
    fs::write(
        dir.join("pkg/base.zio"),
        "(module pkg/base (export [run tag]))\n(defun run (x) (+ x 1))\n(def tag \"base-v1\")",
    )
    .expect("write pkg/base.zio");
    let roots = ModuleRoots::new(vec![dir.clone()]).expect("granted root");
    let ctx = bootstrap::language_context(roots).expect("language context");
    let run = |name: &str, src: &str| -> Result<Value, EvalError> {
        bytecode::run_source(&ctx, name, src)
    };
    let lib = "(module pkg/good (edition 1) (require [pkg/base :refer [run tag]]) (shadow [run tag]) (export [run tag m]))\n(def tag \"local\")\n(defun run (x) (+ x 100))\n(defmacro m () 7)";
    run("lib", lib).expect("lib");
    for (what, src) in [
        ("m", "m"),
        ("tag", "tag"),
        ("pkg/good qualified", "(require [pkg/good]) (pkg/good/m)"),
    ] {
        match run(&format!("probe-{what}"), src) {
            Ok(v) => println!("PROBE {what}: visible: {v:?}"),
            Err(e) => println!("PROBE {what}: unbound: {e}"),
        }
    }
}

#[test]
fn method_conflict_rejects_the_extension_before_dispatch_and_allows_retry() {
    for (face, run) in [
        (
            "vm",
            Root::run_vm as fn(&Root, &str, &str) -> Result<Value, EvalError>,
        ),
        ("ast", Root::run_ast),
    ] {
        let root = Root::new(&format!("method-conflict-{face}"));
        fs::write(
            root.dir.join("pkg/render.zio"),
            "(module pkg/render (export [render Item Other]))
          (defclass Item () ()) (defclass Other () ())
          (defgeneric render (x)) (defmethod render (x) 0)",
        )
        .unwrap();
        fs::write(
            root.dir.join("pkg/first.zio"),
            "(module pkg/first (require [pkg/render :refer [render Item]]))
          (defmethod render ((x Item)) 1)",
        )
        .unwrap();
        let extension = root.dir.join("pkg/second.zio");
        let prefix =
            "(module pkg/second (require [pkg/render :refer [render Item Other]] [pkg/first]))
          (defmethod render ((x Other)) 2)
          (render (make-instance Other))";
        fs::write(
            &extension,
            format!("{prefix}\n(defmethod render ((different Item)) 3)"),
        )
        .unwrap();
        run(
            &root,
            "base",
            "(require [pkg/render :refer [render Item Other]]) (def saved #'render)",
        )
        .unwrap();
        let require = "(require [pkg/second :as second])";
        let err = run(&root, "conflict", require).unwrap_err().to_string();
        for detail in [
            "ambiguous applicable methods",
            "render",
            "primary",
            "Item",
            "pkg/first",
            "pkg/second",
        ] {
            assert!(err.contains(detail), "{face} missing {detail}: {err}");
        }
        let check = "[(call saved (make-instance Item)) (render (make-instance Other))]";
        assert_eq!(
            Root::vector(&run(&root, "after", check).unwrap()),
            [int(1), int(0)],
            "{face}"
        );
        let origins = run(
            &root,
            "origins",
            "(let ((ms (get (explain-dispatch #'render (make-instance Item)) :primary)))
            [(get (nth ms 0) :module) (get (nth ms 1) :module)])",
        )
        .unwrap();
        assert_eq!(
            Root::vector(&origins),
            [
                Value::String("pkg/first".into()),
                Value::String("pkg/render".into())
            ]
        );
        fs::write(&extension, prefix).unwrap();
        run(&root, "retry", require).unwrap();
        assert_eq!(
            Root::vector(&run(&root, "retried", check).unwrap()),
            [int(1), int(2)],
            "{face}"
        );
    }
}

#[test]
fn method_conflict_is_local_to_the_table_qualifier_and_complete_signature() {
    let root = Root::new("method-layer");
    root.run_vm(
        "define",
        "(defclass A () ()) (defclass B () ())
      (deflayer Preview ()) (deflayer Draft ()) (defgeneric f (x y))
      (defmethod f ((x A) y) 1)
      (defmethod f ((x A) (y B)) 2)
      (defmethod f :before ((x A) (y B)) nil)
      (defmethod f ((x A) (y B)) :in Preview 3)
      (defmethod f ((x A) (y B)) :in Draft 4)
      (def a (make-instance 'A)) (def b (make-instance 'B))",
    )
    .unwrap();
    for (form, detail) in [
        ("(defmethod f :before ((x A) (y B)) nil)", "before"),
        ("(defmethod f ((x A) (y B)) :in Preview 5)", "Preview"),
        ("(defmethod f ((x A) z) 6)", "primary"),
    ] {
        let err = root.run_vm("duplicate", form).unwrap_err();
        assert!(matches!(err, EvalError::InvalidForm(..)), "{err}");
        assert!(err.to_string().contains(detail), "{err}");
    }
    let values = root
        .run_vm(
            "unaffected",
            "[(f a a) (f a b) (with-layers [Preview] (f a b)) (with-layers [Draft] (f a b))]",
        )
        .unwrap();
    assert_eq!(Root::vector(&values), [int(1), int(2), int(3), int(4)]);
}

#[test]
fn method_registration_reverts_layer_changes_on_failed_export_validation() {
    let root = Root::new("method-exports");
    fs::write(
        root.dir.join("pkg/api.zio"),
        "(module pkg/api (export [view Preview]))
        (defgeneric view (x)) (defmethod view (x) 1) (deflayer Preview ())",
    )
    .unwrap();
    root.run_vm("setup", "(require [pkg/api :refer [view Preview]])")
        .unwrap();
    let body = "(defmethod view (x) :in Preview 2) (with-layers [Preview] (view 0))";
    let extension = |exports: &str| {
        format!("(module pkg/broken (require [pkg/api :refer [view Preview]]) {exports}) {body}")
    };
    let err = root
        .run_vm("missing-export", &extension("(export [missing])"))
        .unwrap_err();
    assert!(err.to_string().contains("missing"), "{err}");
    let call = "(with-layers [Preview] (view 0))";
    assert_eq!(root.run_vm("old", call).unwrap(), int(1));
    root.run_vm("retry", &extension("")).unwrap();
    assert_eq!(root.run_vm("new", call).unwrap(), int(2));
}

#[test]
fn method_registration_rejects_malformed_specializers_before_comparing_signatures() {
    let root = Root::new("method-bad-spec");
    let err = root
        .run_vm("bad", "(defgeneric f (x)) (defmethod f ((x :Integer)) 1)")
        .unwrap_err();
    assert!(err.to_string().contains("invalid specializer"), "{err}");
}
