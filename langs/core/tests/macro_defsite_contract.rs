//! R-MACR-08. A `defsyntax` template can refer to local definitions,
//! explicit imports and the defining module's selected prelude. A free
//! identifier resolved there lowers to a scoped definition-site
//! reference (`Sexp::DsRef`/`NodeKind::DsRef` carrying the opaque lane
//! key `name,ds-<identity>`): the binding lives in the definition env's
//! PRIVATE defsite lane — a separate env table plain symbol resolution
//! never consults — and the require-install path mirrors `defsite_deps`
//! into the importing env's lane. One Gc value, no public mirror slot,
//! no guessable public-symbol route to the private binding, no
//! recompiled copy. Caller data stays opaque: a caller argument
//! substituted through a pattern variable keeps its own lexical world
//! even when its spelling collides with a defsite name.
//!
//! Exercise bootstrap::eval_source, interpreter::eval_source and
//! bytecode::run_source. The interpreter API delegates to the VM.
//! The cross-module case is the
//! require-install seam: the require lands the macro AND its defsite
//! deps in the caller's lane before any call expands.

use std::fs;
use std::path::PathBuf;

use zio_core::bootstrap::{self, ModuleRoots};
use zio_core::bytecode;
use zio_core::context::EvalContext;
use zio_core::error::EvalError;
use zio_core::value::Value;

#[derive(Clone, Copy, PartialEq)]
enum Face {
    Ast,
    Meta,
    Vm,
}

impl Face {
    fn name(self) -> &'static str {
        match self {
            Face::Ast => "ast",
            Face::Meta => "meta",
            Face::Vm => "vm",
        }
    }
}

fn run_on(face: Face, ctx: &EvalContext, name: &str, source: &str) -> Result<Value, EvalError> {
    match face {
        Face::Ast => bootstrap::eval_source(ctx, name, source),
        Face::Meta => zio_core::interpreter::eval_source(ctx, name, source),
        Face::Vm => bytecode::run_source(ctx, name, source),
    }
}

fn run(face: Face, source: &str) -> Value {
    run_on(face, &fresh_ctx(), "defsite.zio", source)
        .unwrap_or_else(|e| panic!("{} face run failed: {e}\n{source}", face.name()))
}

fn fresh_ctx() -> EvalContext {
    bootstrap::language_context(ModuleRoots::empty()).expect("language context")
}

fn int(n: i64) -> Value {
    Value::Integer(n)
}

// ── 1. the defsite reference beats a consumer function binding ──────

/// The macro's free reference to its definition-module helper resolves
/// to the DEFINITION env's binding even when the caller has bound the
/// same name in a local function namespace — the frozen rule that a
/// macro body's free name never resolves to a consumer's same-name
/// binding, now for pattern macros too.
#[test]
fn defsite_reference_is_not_captured_by_a_consumer_binding() {
    let source = "\
(defun times10-helper (x) (* x 10))
(defsyntax times10 () ((_ e) (times10-helper e)))
(flet ((times10-helper (x) (* x 1000))) (times10 4))";
    for face in [Face::Ast, Face::Meta, Face::Vm] {
        let value = run(face, source);
        assert_eq!(
            value,
            int(40),
            "{} face: the defsite helper must answer",
            face.name()
        );
    }
}

// ── 2. caller arguments keep their own lexical world ────────────────

/// A caller argument substituted through a pattern variable is opaque
/// caller data: it keeps ITS spelling and resolves in the CALLER's
/// lexical world, even when that spelling collides with a binding the
/// definition env owns. Defsite resolution renames template-origin
/// references only — never caller data.
#[test]
fn caller_argument_keeps_its_lexical_capture() {
    let source = "\
(defun helper (x) (* x 10))
(defsyntax invoke () ((_ f v) (call f v)))
(flet ((helper (x) (* x 1000))) (invoke #'helper 4))";
    for face in [Face::Ast, Face::Meta, Face::Vm] {
        let value = run(face, source);
        assert_eq!(
            value,
            int(4000),
            "{} face: the caller's local helper binding must answer",
            face.name()
        );
    }
}

// ── 3. the frozen legacy reading for unowned free names ─────────────

/// A free template identifier the definition env does NOT own keeps the
/// pre-defsite reading: a bare name resolved at the call site. This is
/// the compatibility guard for every non-module defsyntax whose free
/// names are caller-side.
#[test]
fn unowned_free_identifier_stays_call_site_resolved() {
    let source = "\
(defsyntax later-call () ((_ e) (later e)))
(flet ((later (x) (+ x 1))) (later-call 41))";
    for face in [Face::Ast, Face::Meta, Face::Vm] {
        let value = run(face, source);
        assert_eq!(value, int(42), "{} face", face.name());
    }
}

// ── 4. the cross-module counterexample (Loader 前置) ────────────────

struct Root {
    dir: PathBuf,
    ctx: EvalContext,
}

impl Root {
    /// A granted module root whose `pkg/defsite` module exports one
    /// defsyntax macro whose template references the module's PRIVATE
    /// helper — never exported.
    fn new(name: &str) -> Self {
        let dir =
            std::env::temp_dir().join(format!("zio-macro-defsite-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("pkg")).expect("root dir");
        fs::write(
            dir.join("pkg/defsite.zio"),
            "(module pkg/defsite (edition 1) (export [times10]))\n(defun hidden (x) (* x 10))\n(defsyntax times10 () ((_ e) (hidden e)))\n",
        )
        .expect("write pkg/defsite.zio");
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
}

impl Drop for Root {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

/// THE counterexample: a real exported macro used from a calling
/// module, whose template references the definition module's PRIVATE
/// fn. The expansion lowers the reference to a scoped dsref route; the
/// caller's env answers it once the require-install path mirrors
/// `defsite_deps` into the importing env's lane — the same durable
/// lane key on every face, so cross-module compiled units resolve.
///
/// Harness shape (R-MOD-13): a straight require installs NO bare
/// names, so the macro is `:refer`'d explicitly; the VM face compiles
/// each unit separately — require lands the macro (and its defsite
/// deps) in one unit, the macro call expands in the next.
#[test]
fn exported_macro_resolves_its_definition_site_private_fn() {
    let root = Root::new("cross");
    let load = "(require [pkg/defsite :refer [times10]])";
    for (face, value) in [
        (
            "vm",
            root.run_vm("load", load)
                .and_then(|_| root.run_vm("use", "(times10 4)")),
        ),
        (
            "ast",
            root.run_ast("load", load)
                .and_then(|_| root.run_ast("use", "(times10 4)")),
        ),
    ] {
        let value = value.unwrap_or_else(|e| panic!("{face} face failed: {e}"));
        assert_eq!(value, int(40), "{face} face");
    }
}
// R-MACR-08: a template's lexical scope and its module of origin must
// survive expansion independently of the caller's spelling choices.
#[test]
fn template_initializers_observe_the_right_scope() {
    let source = r#"
(def x 40)
(defsyntax probe () ((_ arg)
  [(let ((x 1) (y x)) [x y arg])
   (let* ((x x) (y x)) [x y arg])
   (loop ((x 2) (y x)) [x y arg])
   (let ((x 3)) [(let ((x 4)) x) x])
   x]))
(let ((x 7)) (probe x))"#;
    for face in [Face::Ast, Face::Meta, Face::Vm] {
        assert_eq!(
            run(face, source).to_string(),
            "[[1 40 7] [40 40 7] [2 40 7] [4 3] 40]",
            "{}",
            face.name()
        );
    }
}

#[test]
fn template_defsite_preserves_both_namespaces_and_nil() {
    let source = r#"
(def x 40) (defun x () 2) (def missing nil)
(defsyntax probe () ((_) [x (x) missing]))
(let ((x 7) (missing 9)) (flet ((x () 11)) (probe)))"#;
    for face in [Face::Ast, Face::Meta, Face::Vm] {
        assert_eq!(
            run(face, source).to_string(),
            "[40 2 nil]",
            "{}",
            face.name()
        );
    }
}

#[test]
fn template_keeps_value_and_function_binders_independent() {
    let source = r#"
(def x 40) (defun x () 2)
(defsyntax probe () ((_ arg)
  [(let ((x 7)) [x (x) (call #'x) arg])
   (flet ((x () (+ (x) 1))) [x (x) (call #'x) arg])
   (let ((x 7)) (labels ((x (n) (if (= n 0) x (y (- n 1)))) (y (n) (x n))) (x 1)))
   (flet ((x (x) (+ x 1))) (let ((x 4)) [x (x x)]))]))
(let ((x 9)) (flet ((x () 99)) (probe x)))"#;
    for face in [Face::Ast, Face::Meta, Face::Vm] {
        assert_eq!(
            run(face, source).to_string(),
            "[[7 2 2 9] [40 3 3 9] 7 [4 5]]",
            "{}",
            face.name()
        );
    }
}

fn run_imported_template(label: &str, source: &str, expected: &str) {
    for face in [Face::Ast, Face::Vm] {
        let root = Root::new(label);
        fs::write(
            root.dir.join("pkg/mac.zio"),
            r#"
(module pkg/mac (edition 1) (export [calc pair caller]))
(def x 40)
(defsyntax calc () ((_ e) (+ x e)))
(defsyntax pair () ((_ e) (let ((x 1) (y x)) [x y e])))
(defmacro caller () 'x)
"#,
        )
        .unwrap();
        let value = run_on(face, &root.ctx, "consumer", source)
            .unwrap_or_else(|e| panic!("{}: {e}", face.name()));
        assert_eq!(value.to_string(), expected, "{}", face.name());
    }
}

#[test]
fn template_import_keeps_local_binders_and_caller_syntax_separate() {
    run_imported_template(
        "bindings",
        "(require [pkg/mac :refer [pair caller]]) (let ((x 7)) [(pair x) (caller)])",
        "[[1 40 7] 7]",
    );
}

#[test]
fn template_import_uses_the_defining_modules_prelude() {
    run_imported_template(
        "prelude",
        "(require [pkg/mac :refer [calc]]) (flet ((+ (a b) 999)) (calc 2))",
        "42",
    );
    run_imported_template(
        "masked",
        "(module pkg/client (prelude :none) (require [pkg/mac :refer [calc]]))\n(calc 2)",
        "42",
    );
}

#[test]
fn template_resolves_local_references_only_in_code() {
    let source = r#"
(defsyntax probe () ((_) (let ((x 42)) ['x (quasiquote (x (unquote x)))])))
(probe)"#;
    for face in [Face::Ast, Face::Meta, Face::Vm] {
        assert_eq!(
            run(face, source).to_string(),
            "[x (x 42)]",
            "{}",
            face.name()
        );
    }
}

#[test]
fn template_import_can_use_a_local_replacement_for_a_hidden_name() {
    for face in [Face::Ast, Face::Vm] {
        let root = Root::new("replacement");
        fs::write(
            root.dir.join("pkg/masked.zio"),
            r#"
(module pkg/masked (prelude :exclude [count]) (export [size]))
(defun count (e) 42)
(defsyntax size () ((_ e) (let ((x e)) (count x))))
"#,
        )
        .unwrap();
        let result = run_on(
            face,
            &root.ctx,
            "consumer",
            "(require [pkg/masked :refer [size]]) (flet ((count (a) 999)) (size [1 2]))",
        );
        assert_eq!(result.unwrap(), int(42), "{}", face.name());
    }
}

#[test]
fn imported_template_cannot_borrow_unknown_names_from_the_caller() {
    for face in [Face::Ast, Face::Vm] {
        let root = Root::new("unresolved");
        fs::write(
            root.dir.join("pkg/unresolved.zio"),
            r#"
(module pkg/unresolved (export [probe]))
(defsyntax probe ()
  ((_) unknown-value)
  ((_ a) (unknown-function a))
  ((_ a b) (let* ((x a) (y (+ x b)))
             (if true [(call (fn (n &rest r) n) y) 'unknown-value] nil))))
"#,
        )
        .unwrap();
        let import = "(require [pkg/unresolved :refer [probe]])";
        let ok = run_on(face, &root.ctx, "known", &format!("{import} (probe 40 2)"));
        assert_eq!(
            ok.unwrap().to_string(),
            "[42 unknown-value]",
            "{}",
            face.name()
        );
        for (name, body) in [
            ("unknown-value", "(let ((unknown-value 91)) (probe))"),
            (
                "unknown-function",
                "(flet ((unknown-function (x) 91)) (probe 1))",
            ),
        ] {
            let err = run_on(face, &root.ctx, name, body).expect_err("caller captured a free name");
            assert!(err.to_string().contains(name), "{}: {err}", face.name());
        }
    }
}

#[test]
fn template_import_respects_the_defining_modules_exclusions() {
    for (mask, name) in [
        (":exclude [count]", "count"),
        (":none", "count"),
        (":exclude [/]", "/"),
    ] {
        for face in [Face::Ast, Face::Vm] {
            let root = Root::new("excluded");
            fs::write(
                root.dir.join("pkg/masked.zio"),
                r#"
(module pkg/masked (prelude MASK) (export [size]))
(defsyntax size () ((_ e) (count e)))
"#
                .replace("MASK", mask)
                .replace("count", name),
            )
            .unwrap();
            let err = run_on(
                face,
                &root.ctx,
                "consumer",
                &format!(
                    "(require [pkg/masked :refer [size]]) (flet (({name} (a) 999)) (size [1 2]))"
                ),
            )
            .expect_err("the caller cannot supply a masked prelude binding");
            assert!(err.to_string().contains(name), "{}: {err}", face.name());
        }
    }
}

// ── 5. quote/quasiquote depth (一致 with quasi in data.rs) ──────────

/// A template's free reference inside a DEPTH-1 unquote is CODE — the
/// caller's evaluation of the expansion runs the unquoted form — so it
/// resolves at the definition site like any other template reference.
/// The discriminating shape: a caller flet spelled with the plain name
/// would capture the call-site reading (4000); the defsite reference
/// beats it (40), exactly like head-position references.
#[test]
fn defsite_reference_inside_depth1_unquote_beats_a_consumer_binding() {
    let source = "\
(defun times10-helper (x) (* x 10))
(defsyntax times10q () ((_ e) (quasiquote (tag (unquote (times10-helper e))))))
(flet ((times10-helper (x) (* x 1000))) (car (cdr (times10q 4))))";
    for face in [Face::Ast, Face::Meta, Face::Vm] {
        let value = run(face, source);
        assert_eq!(
            value,
            int(40),
            "{} face: the depth-1 unquote is code — the defsite helper must answer",
            face.name()
        );
    }
}

/// A deeper unquote under a nested backquote is INACTIVE data, rebuilt
/// literally: the reference stays the plain spelling as a datum symbol,
/// the caller's flet never enters, and the produced data matches the
/// shape quasi in data.rs builds for the same nesting.
#[test]
fn nested_backquote_inactive_unquote_stays_frozen_data() {
    let source = "\
(defun times10-helper (x) (* x 10))
(defsyntax frozen () ((_ e) (quasiquote (outer (quasiquote (inner (unquote (times10-helper e))))))))
(flet ((times10-helper (x) (* x 1000)))
  (if (= (frozen 4)
              (quote (outer (quasiquote (inner (unquote (times10-helper 4)))))))
    1 0))";
    for face in [Face::Ast, Face::Meta, Face::Vm] {
        let value = run(face, source);
        assert_eq!(
            value,
            int(1),
            "{} face: the inactive unquote must stay literal data",
            face.name()
        );
    }
}

// ── 6. the privacy seam (the lane key is display data, never a route) ─

/// The published expansion is honest display data: `macroexpand-1` of a
/// GENUINELY imported macro (`:refer [times10]`) publishes the opaque
/// lane key as the expansion's head. The caller can print it — and that
/// is all. It is not a public name: normal eval refuses the marker
/// spelling with the typed capture-conflict, and no ordinary read
/// route re-enters the lane.
#[test]
fn published_lane_key_is_display_data_not_a_route() {
    let root = Root::new("route");
    let script = "(require [pkg/defsite :refer [times10]])\n\
                  (def expansion (macroexpand-1 '(times10 4)))\n\
                  (def opname (car expansion))\n\
                  (if (= opname 'hidden)
                    'unexpected-expansion
                    (eval opname))";
    // The same existing case on both faces the import reaches: the bare
    // marker eval takes the shared typed capture-conflict wherever the
    // compiled frontend is the executor too.
    for (face, error) in [
        ("ast", root.run_ast("script", script)),
        ("vm", root.run_vm("script", script)),
    ] {
        let error = error.expect_err("the published lane key must not eval as a public name");
        assert!(
            error.to_string().contains("definition-site lane key"),
            "{face} face: typed capture-conflict expected, got: {error}"
        );
    }
}

/// Binding the published key is refused, not a silent shadow: a flet
/// assembled over the printed key gets the typed capture-conflict
/// before any body runs, and the macro's private call itself stays
/// stable end to end — the scoped route answers 40 through the lane no
/// matter what the caller binds, and a caller same-name binding of the
/// plain `hidden` spelling captures nothing either.
#[test]
fn binding_the_published_lane_key_is_refused_not_a_capture() {
    let root = Root::new("capture");
    let bind = "(require [pkg/defsite :refer [times10]])\n\
                (def opname (car (macroexpand-1 '(times10 4))))\n\
                (eval (list 'flet (list (list opname '[x] '(* x 1000))) '(times10 4)))";
    let error = root
        .run_ast("bind", bind)
        .expect_err("binding the lane key must be a typed refusal");
    assert!(
        error
            .to_string()
            .contains("cannot be read, bound or exported"),
        "typed capture-conflict expected, got: {error}"
    );
    // The refusal never executes past its own binder: with the same
    // import, a caller same-name flet of the plain spelling still
    // answers 40 through the scoped route, on both faces the import
    // reaches.
    let stable = "(require [pkg/defsite :refer [times10]])\n\
                  (flet ((hidden (x) (* x 1000))) (times10 4))";
    for (face, value) in [
        ("vm", root.run_vm("stable", stable)),
        ("ast", root.run_ast("stable", stable)),
    ] {
        let value = value.unwrap_or_else(|e| panic!("{face} face failed: {e}"));
        assert_eq!(
            value,
            int(40),
            "{face} face: the caller's same-name binding must not capture \
             the imported macro's private call"
        );
    }
}

// ── 7. the lane is not user-reachable through interpreter/env ───────

/// The verified leak, closed: the lane ops exist ONLY as the private
/// `zio--env` binding in the compiler bundle's env and the
/// meta-interpreter's implementation env. The public `interpreter/env`
/// refuses them by op NAME — no env handle, span or provenance flag
/// decides anything (procedural macro callbacks run inside expansion,
/// so no such flag could distinguish a user caller) — so a published
/// lane key fed to the native gets the typed refusal, never the
/// private fn. The macro's own scoped route is untouched and still
/// answers through the lane.
#[test]
fn interpreter_env_cannot_reach_the_lane() {
    let root = Root::new("reach");
    let leak = "(require [pkg/defsite :refer [times10]])\n\
                (def opname (car (macroexpand-1 '(times10 4))))\n\
                (interpreter/env :defsite-fn 0 opname)";
    for face in ["vm", "ast"] {
        let result = match face {
            "vm" => root.run_vm("leak", leak),
            _ => root.run_ast("leak", leak),
        };
        let error =
            result.expect_err("the lane must not answer through the public interpreter/env");
        // The native's own op gate is the pinned seam here: the marker
        // flows as DATA (the variable's value — the bare marker symbol
        // is never re-read as a name), so the public `interpreter/env`
        // refuses the lane op by name on both faces.
        assert!(
            error
                .to_string()
                .contains("definition-site lane is private"),
            "{face} face: typed lane refusal expected, got: {error}"
        );
    }
    let error = root
        .run_ast("bind", "(interpreter/env :defsite-bind 0 \"hidden\")")
        .expect_err("a caller must not register definition-site bindings");
    assert!(
        error
            .to_string()
            .contains("definition-site lane is private"),
        "{error}"
    );
    // The identity mint is equally unreachable — a forged
    // `name,ds-<identity>` key cannot be assembled from user code.
    let error = root
        .run_ast("identity", "(interpreter/env :identity 0)")
        .expect_err("the durable identity must not answer through the public surface");
    assert!(
        error
            .to_string()
            .contains("definition-site lane is private"),
        "typed lane refusal expected, got: {error}"
    );
    // The private routes are untouched: the macro call still answers
    // through the lane on both faces the import reaches.
    let stable = "(require [pkg/defsite :refer [times10]]) (times10 4)";
    for (face, value) in [
        ("vm", root.run_vm("stable", stable)),
        ("ast", root.run_ast("stable", stable)),
    ] {
        let value = value.unwrap_or_else(|e| panic!("{face} face failed: {e}"));
        assert_eq!(value, int(40), "{face} face");
    }
}
