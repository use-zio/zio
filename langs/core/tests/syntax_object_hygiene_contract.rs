//! ADR-061 phase 2/3 contract: the syntax object hygiene layer.
//!
//! `defsyntax` pattern macros are hygienic by default: a temp name the
//! template introduces is a binding in the MACRO's world, never a new
//! lexical binding at the call site, and caller data substituted through
//! a pattern variable is opaque — never renamed, even when its spelling
//! collides with a template binder. `defmacro` stays the explicit
//! unhygienic exit with its frozen L0 contract (macro_hygiene_contract.rs
//! pins it untouched); the control-group cases here exist only to show
//! the two contracts side by side.
//!
//! Representative cases are pinned on all three faces (AST bootstrap,
//! meta interpreter, bytecode VM) — one expander per face family
//! (hygiene.rs for AST, expand.zio shared by meta and zc) must agree.

use std::sync::Arc;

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

fn fresh_ctx() -> EvalContext {
    bootstrap::language_context(ModuleRoots::empty()).expect("language context")
}

fn run(face: Face, source: &str) -> Value {
    run_on(face, &fresh_ctx(), "hygiene.zio", source)
        .unwrap_or_else(|e| panic!("{} face run failed: {e}\n{source}", face.name()))
}

fn run_err(face: Face, source: &str) -> String {
    run_on(face, &fresh_ctx(), "hygiene.zio", source)
        .expect_err(source)
        .to_string()
}

fn vector(items: &[i64]) -> Value {
    Value::Vector(Arc::new(items.iter().map(|i| Value::Integer(*i)).collect()))
}

const TWICE_HYG: &str = "(defsyntax twice-hyg () ((_ e) (let ((tmp e)) (+ tmp tmp))))";
const TWICE_FIXED: &str = "(defmacro twice-fixed (expr) `(let ((tmp ,expr)) (+ tmp tmp)))";

// ── 1. the capture counterexample, per face ────────────────────────

#[test]
fn hygienic_temp_is_not_captured_at_the_call_site() {
    // The macro's `tmp` and the call site's `tmp` are different
    // bindings: the expansion reads its own temp, the call-site binding
    // keeps its value, and a template reference that is NOT the binder
    // (here the spliced caller data) still resolves at the call site.
    for face in [Face::Ast, Face::Meta, Face::Vm] {
        let value = run(
            face,
            &format!(
                "{TWICE_HYG}\n\
                 (def tmp 100)\n\
                 (def first-check [(twice-hyg (+ 1 2)) tmp])\n\
                 (def outer-seed 10)\n\
                 (defsyntax reads-outer () ((_ e) (let ((t e)) (+ t outer-seed))))\n\
                 [first-check (reads-outer 5)]"
            ),
        );
        assert_eq!(
            value,
            Value::Vector(Arc::new(
                im::vector![vector(&[6, 100]), Value::Integer(15),]
            )),
            "{}: hygienic temp never captures; expansion reads call-site bindings",
            face.name()
        );
    }
}

#[test]
fn defmacro_control_group_keeps_the_frozen_shadowing_contract() {
    // The same shape through the unhygienic exit: the expansion's `let`
    // is a fresh lexical scope at the call site (shadowing, not
    // clobbering), and the expansion can READ call-site bindings —
    // exactly what macro_hygiene_contract.rs already pins. This test
    // exists so the two contracts sit side by side.
    for face in [Face::Ast, Face::Meta, Face::Vm] {
        let value = run(
            face,
            &format!(
                "{TWICE_FIXED}\n\
                 (def tmp 100)\n\
                 (def first-check [(twice-fixed (+ 1 2)) tmp])\n\
                 (def outer-seed 10)\n\
                 (defmacro reads-outer (e) `(let ((t ,e)) (+ t outer-seed)))\n\
                 [first-check (reads-outer 5)]"
            ),
        );
        assert_eq!(
            value,
            Value::Vector(Arc::new(
                im::vector![vector(&[6, 100]), Value::Integer(15),]
            )),
            "{}: defmacro shadowing contract unchanged",
            face.name()
        );
    }
}

#[test]
fn caller_data_colliding_with_the_template_binder_is_not_renamed() {
    // The ponytail case: caller syntax spelled exactly like the
    // template's own binder rides a pattern variable into the expansion.
    // Opacity means the substituted reference resolves to the CALLER's
    // binding while the template's binder/use pair renames together.
    for face in [Face::Ast, Face::Meta, Face::Vm] {
        let value = run(
            face,
            "(def tmp 100)\n\
             (defsyntax wrap-in-let () ((_ arg) (let ((tmp 1)) (+ tmp arg))))\n\
             (wrap-in-let tmp)",
        );
        assert_eq!(
            value,
            Value::Integer(101),
            "{}: substituted caller `tmp` resolves at the call site",
            face.name()
        );
    }
}

// ── 2. the gensym escape, under the hygiene layer ──────────────────

#[test]
fn gensym_escape_keeps_its_semantics_under_hygienic_macros() {
    // The defmacro escape hatch mints a gensym temp and passes it as
    // data to a hygienic pattern macro: the gensym symbol rides the
    // pattern variable verbatim, binds uniquely, and no call-site
    // spelling can reach it. Two expansions bind independent temps.
    for face in [Face::Ast, Face::Meta, Face::Vm] {
        let value = run(
            face,
            "(defsyntax bind-once () ((_ name expr body) (let ((name expr)) body)))\n\
             (defmacro gs-bind (expr body) (let ((g (gensym \"q\"))) (list 'bind-once g expr body)))\n\
             (def q 7)\n\
             (def calls 0)\n\
             [(gs-bind (* q 2) 99) (gs-bind (+ q 1) 33) q calls]",
        );
        // Each expansion binds its own fresh gensym; the call site's q
        // is untouched throughout.
        assert_eq!(
            value,
            vector(&[99, 33, 7, 0]),
            "{}: gensym temps through hygienic macros bind independently",
            face.name()
        );
    }
}

// ── 3. interop, both directions ────────────────────────────────────

#[test]
fn hygienic_and_legacy_macros_interoperate() {
    // defmacro → defsyntax: the legacy expansion's head call expands
    // hygienically. defsyntax → defmacro: the hygienic template's head
    // call expands under the frozen contract. And a hygienic expansion
    // can chain into another hygienic macro.
    for face in [Face::Ast, Face::Meta, Face::Vm] {
        let value = run(
            face,
            "(defmacro legacy-double (x) `(* 2 ,x))\n\
             (defsyntax uses-legacy () ((_ a) (legacy-double a)))\n\
             (defsyntax hyg-add () ((_ a b) (let ((s a)) (+ s b))))\n\
             (defmacro wraps-hyg (x) `(hyg-add ,x 1))\n\
             (def s 1000)\n\
             [(uses-legacy 21) (wraps-hyg 41) (uses-legacy (wraps-hyg 10)) s]",
        );
        // `(uses-legacy (wraps-hyg 10))` → (legacy-double (hyg-add 10 1))
        // → (legacy-double 11) → 22; the hyg-add temp `s` never touches
        // the call site's own `s`.
        assert_eq!(
            value,
            vector(&[42, 42, 22, 1000]),
            "{}: both interop directions work",
            face.name()
        );
    }
}

#[test]
fn nested_expansions_never_share_an_operational_name() {
    // A hygienic expansion whose template calls ANOTHER hygienic macro
    // that introduces a temp of the same spelling: the two temps are
    // different bindings (the inner one does not capture the outer
    // one, and the outer one does not see the inner's reference). The
    // legacy syntax-rules renamer shares the same operational-name
    // serial, so a nested legacy expansion cannot collide either.
    for face in [Face::Ast, Face::Meta, Face::Vm] {
        let value = run(
            face,
            "(defsyntax inner () ((_ x) (let ((tmp x)) (* tmp 2))))\n\
             (defsyntax outer () ((_ x) (let ((tmp x)) (+ (inner tmp) tmp))))\n\
             (outer 5)",
        );
        assert_eq!(
            value,
            Value::Integer(15),
            "{}: nested hygienic temps are distinct bindings",
            face.name()
        );
    }
}

// ── 4. span attribution ────────────────────────────────────────────

#[test]
fn defsyntax_expansion_errors_point_at_the_call_site() {
    // R-MACR-08/09: expansion-time failure primary span points at the
    // CALL site (line 2, col 1) while retaining definition context (line 1, col 12).
    for face in [Face::Ast, Face::Meta, Face::Vm] {
        let error = run_err(
            face,
            "(defsyntax list-pair () ((_ (a b)) (list a b)))\n(list-pair 5)",
        );
        assert!(
            error.contains("no matching defsyntax clause")
                && error.contains("at line 2, col 1")
                && error.contains("defined at line 1, col 12"),
            "{}: expansion error points at call site with def context: {error}",
            face.name()
        );
    }
}

#[test]
fn defsyntax_arity_failures_raise_the_typed_binding_errors() {
    // A call outside every clause's arity window is an ARITY refusal —
    // the same typed error the defmacro param binding raises, not a
    // clause-match failure: fixed-only clauses refuse WrongArgCount, a
    // root ellipsis refuses MissingRequiredArg.
    for face in [Face::Ast, Face::Meta, Face::Vm] {
        let error = run_err(face, "(defsyntax two-fixed () ((_ a b) a))\n(two-fixed 1)");
        assert!(
            error.contains("wrong argument count"),
            "{}: fixed-arity shortfall is WrongArgCount: {error}",
            face.name()
        );
        // R-MACR-08/09: primary span points at the call site (line 2, col 1).
        assert!(
            error.contains("at line 2, col 1"),
            "{}: hygienic arity failure points at call site: {error}",
            face.name()
        );
        let error = run_err(
            face,
            "(defsyntax one-rest () ((_ a rest ...) a))\n(one-rest)",
        );
        assert!(
            error.contains("missing-required-arg: expected at least 1, got 0"),
            "{}: variadic shortfall is MissingRequiredArg: {error}",
            face.name()
        );
    }
}

#[test]
fn runtime_errors_in_hygienic_expansions_carry_the_call_site() {
    // Errors in the EXPANDED code at run time attribute to the call —
    // the same rule the frozen defmacro contract pins (L0 baseline).
    for face in [Face::Ast, Face::Meta, Face::Vm] {
        let error = run_err(
            face,
            "(defsyntax div-m () ((_ a b) (let ((t b)) (/ a t))))\n(div-m 1 0)",
        );
        assert!(
            error.contains("division by zero") && error.contains("at line 2, col 1"),
            "{}: runtime error in hygienic expansion names the call site: {error}",
            face.name()
        );
    }
}

// ── 5. free references and surface ─────────────────────────────────

#[test]
fn defsyntax_free_references_resolve_at_the_call_site() {
    // Template identifiers that are neither binders nor references to
    // them stay verbatim: builtins and call-site bindings resolve in
    // the caller's environment, one lexical world like defmacro.
    for face in [Face::Ast, Face::Meta, Face::Vm] {
        let value = run(
            face,
            "(defun helper (v) (* v 2))\n\
             (defsyntax pair-with () ((_ x) (list (helper x) x)))\n\
             (pair-with 21)",
        );
        assert_eq!(
            value,
            Value::from_spine(Arc::new(im::vector![
                Value::Integer(42),
                Value::Integer(21)
            ])),
            "{}: free references resolve at the call site",
            face.name()
        );
    }
}

#[test]
fn defsyntax_is_a_reserved_head_and_reports_its_shape() {
    // defsyntax joins the special-form dispatcher: a macro cannot shadow
    // it, and a malformed definition is a typed refusal.
    for face in [Face::Ast, Face::Meta, Face::Vm] {
        let error = run_err(face, "(defsyntax broken ())");
        assert!(
            error.contains("defsyntax requires"),
            "{}: malformed defsyntax refused: {error}",
            face.name()
        );
        // A defmacro of the same name is handled EXACTLY like a defmacro
        // of the sibling reserved form `defmacro` — same outcome on the
        // same face. (The AST and meta faces dispatch the special form
        // first, so the macro never shadows it; the VM face lets a macro
        // shadow `defmacro` and `defn` too — a pre-existing three-face
        // divergence this pair pins rather than changes.)
        let shadowed = run_on(
            face,
            &fresh_ctx(),
            "hygiene.zio",
            "(defmacro defsyntax (x) x)\n(defsyntax 1)",
        );
        let sibling = run_on(
            face,
            &fresh_ctx(),
            "hygiene.zio",
            "(defmacro defmacro (x) x)\n(defmacro 1)",
        );
        assert_eq!(
            shadowed.is_ok(),
            sibling.is_ok(),
            "{}: defsyntax must behave like the sibling reserved form",
            face.name()
        );
    }
}

#[test]
fn read_syntax_stamps_identifier_contexts() {
    // The reader's syntax objects carry an identifier context: source
    // role, generation 0. Round-trip through the wire map keeps it.
    use zio_core::context::EvalRuntime;
    let ctx = fresh_ctx();
    let nodes =
        zio_core::syntax::inspect_source(ctx.source_map(), "idents.zio", "(let ((x 1)) (+ x 2))")
            .expect("read syntax");
    let value = nodes[0].to_value();
    // The node map: {:kind :list :value :children :span :origin}.
    let Value::Map(node_map) = &value else {
        panic!("expected node map");
    };
    let Value::Vector(children) = node_map.get(&Value::Keyword("children".into())).unwrap() else {
        panic!("expected children vector");
    };
    let Value::Map(head) = &children[0] else {
        panic!("expected symbol node map");
    };
    let ident = head
        .get(&Value::Keyword("ident".into()))
        .expect("symbol nodes carry ident context");
    let Value::Map(ident_map) = ident else {
        panic!("expected ident map");
    };
    assert_eq!(
        ident_map.get(&Value::Keyword("role".into())),
        Some(&Value::Keyword("read".into()))
    );
    assert_eq!(
        ident_map.get(&Value::Keyword("generation".into())),
        Some(&Value::Integer(0))
    );
    // Non-symbol nodes stay five-key (no :ident).
    let Value::Map(inner) = &children[1] else {
        panic!("expected vector node map");
    };
    assert!(
        inner.get(&Value::Keyword("ident".into())).is_none(),
        "container nodes carry no ident context"
    );
}

// ── 6. the three assets still behave (phase 3 spot checks) ─────────

#[test]
fn stdlib_macros_keep_working_through_the_hygiene_layer() {
    // After the phase 3 migration, stdlib flow macros expand through the
    // hygiene layer on every face. These are the migrator's own smoke
    // pins; the full stdlib surface stays covered by its contract suite.
    for face in [Face::Ast, Face::Meta, Face::Vm] {
        let value = run(
            face,
            "(def acc [])\n\
             (dotimes [i 3] (set! acc (conj acc i)))\n\
             [(when true :yes) (unless true :no) (when false :x) (unless false :else) acc]",
        );
        assert_eq!(
            value,
            Value::Vector(Arc::new(im::vector![
                Value::Keyword("yes".into()),
                Value::Nil,
                Value::Nil,
                Value::Keyword("else".into()),
                vector(&[0, 1, 2]),
            ])),
            "{}: migrated stdlib macros still work",
            face.name()
        );
    }
}

#[test]
fn self_referential_macro_hits_expansion_limit_consistently() {
    // Immediate self-referential macro must deterministically hit the
    // expansion limit on BOTH evaluation and macroexpand paths.
    for face in [Face::Ast, Face::Vm] {
        let eval_err = run_err(face, "(defmacro self-ref () '(self-ref))\n(self-ref)");
        assert!(
            eval_err.contains("macro expansion limit exceeded"),
            "{}: eval path must hit expansion limit: {eval_err}",
            face.name()
        );
        let expand_err = run_err(
            face,
            "(defmacro self-ref () '(self-ref))\n(macroexpand '(self-ref))",
        );
        assert!(
            expand_err.contains("macro expansion limit exceeded"),
            "{}: macroexpand path must hit expansion limit: {expand_err}",
            face.name()
        );
    }
}

#[test]
fn recursive_defsyntax_scales_linearly_without_quadratic_blowup() {
    // 250-step recursive defsyntax wrapping caller subtrees must complete
    // cleanly without O(n^2) re-walking of caller subtrees.
    let mut expr = String::from("0");
    for _ in 0..250 {
        expr = format!("(inc-wrap {expr})");
    }
    let src = format!(
        "(defsyntax inc-wrap () ((_ x) (+ 1 x)))\n\
         (defsyntax chain ()\n\
           ((_ a) a)\n\
           ((_ a b rest ...) (chain (+ a b) rest ...)))\n\
         (chain 0 {})",
        "1 ".repeat(250)
    );
    let value = run(Face::Vm, &src);
    assert_eq!(value, Value::Integer(250));
}

#[test]
fn first_class_set_literal_and_ordered_map_literal_semantics() {
    for face in [Face::Ast, Face::Vm] {
        // 1. #(1 2) is first-class Sexp::Set: read-string returns Value::Set,
        //    local flet shadowing `set` does not hijack #(1 2 3), and
        //    quasiquoted `#(1 ,x ,@xs)` builds a real set.
        let value = run(
            face,
            "(let ((x 2) (xs [3 4]))\n\
               [(set? (read-string \"#(1 2)\"))\n\
                (flet ((set (&rest _) :hijacked)) (set? #(1 2 3)))\n\
                (count (flet ((set (&rest _) :hijacked)) #(1 2 3)))\n\
                (count `#(1 ,x ,@xs))])",
        );
        assert_eq!(
            value,
            Value::Vector(Arc::new(im::vector![
                Value::Boolean(true),
                Value::Boolean(true),
                Value::Integer(3),
                Value::Integer(4),
            ])),
            "{}: first-class set literal contract",
            face.name()
        );
        // 2. Ordered Sexp::Map: duplicate key expressions BOTH evaluate
        //    left-to-right and are NOT deduplicated at read time!
        let map_val = run(
            face,
            "(let ((n (make-cell 0)))\n\
               (defun next-id () (let ((v (+ (cell-get n) 1))) (cell-set! n v) v))\n\
               (def m {(next-id) :a (next-id) :b})\n\
               [(cell-get n) (get m 1) (get m 2)])",
        );
        assert_eq!(
            map_val,
            Value::Vector(Arc::new(im::vector![
                Value::Integer(2),
                Value::Keyword("a".into()),
                Value::Keyword("b".into()),
            ])),
            "{}: map literal preserves source order and evaluates duplicate key expressions",
            face.name()
        );
    }
}
