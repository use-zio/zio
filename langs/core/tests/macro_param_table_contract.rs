//! Macro-expansion parity for the parameter-table surface (ADR-096 S3 /
//! ADR-097 A1).
//!
//! A macro that generates a function must produce a parameter table the
//! compiler and the evaluator accept, on EVERY face. The parameter table
//! is not a binding section:
//!
//! * a lambda-list marker (`&rest`, `&optional`, `&key`) is a MARKER —
//!   it never renames and never enters a scope;
//! * a `(name initform)` pair binds the name while the initform is code;
//! * the multi-branch form gives each branch its own table scope.
//!
//! The Rust hygiene layer (`hygiene.rs`) reads these rules, and the Zio
//! expander (`assets/interpreter/expand.zio`) is the shared expander of
//! the meta face and the compile face. Before this contract the Zio
//! expander treated a parameter table as a plain binding section, so a
//! macro-generated `defun` renamed its `&rest` marker into
//! `&rest__hyg_1` — a table the compiler refuses with "unknown
//! lambda-list keyword" — and the AST face and the Zio faces disagreed.
//!
//! Every case below runs on all three faces (AST / meta / VM) and
//! asserts the SAME result: the faces must not drift on a macro-generated
//! parameter table.
//!
//! Two rules shape the fixtures:
//!
//! * A generated function VALUE is bound with `def` and called through
//!   `call` — `(def f (mk f)) (call f 1)`. A macro call in statement
//!   position yields a VALUE binding, so `(f 1)` is a head call on a
//!   value and is refused on every face.
//! * A `&rest` tail binds the tail as a LIST, so a table `(x &rest r)`
//!   called with `(1 2 3)` yields `[1 (2 3)]` — the tail is one nested
//!   list, never a flat extension of the vector.

use std::sync::Arc;

use zio_core::bootstrap::{self, ModuleRoots};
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

    fn run(self, ctx: &EvalContext, source: &str) -> Result<Value, EvalError> {
        match self {
            Face::Ast => bootstrap::eval_source(ctx, "params.zio", source),
            Face::Meta => zio_core::interpreter::eval_source(ctx, "params.zio", source),
            Face::Vm => zio_core::bytecode::run_source(ctx, "params.zio", source),
        }
    }
}

const FACES: [Face; 3] = [Face::Ast, Face::Meta, Face::Vm];

fn fresh_ctx() -> EvalContext {
    bootstrap::language_context(ModuleRoots::empty()).expect("language context")
}

/// Run `source` on every face and assert they agree AND match
/// `expected`.
fn all_faces_agree(source: &str, expected: Value) {
    let mut seen: Option<(Face, String)> = None;
    for face in FACES {
        let ctx = fresh_ctx();
        let result = face
            .run(&ctx, source)
            .unwrap_or_else(|e| panic!("{} face failed: {e}\n{source}", face.name()));
        assert_eq!(result, expected, "{} face: {source}", face.name());
        let rendered = format!("{result:?}");
        if let Some((first, first_text)) = &seen {
            assert_eq!(
                &rendered,
                first_text,
                "{} face disagrees with the {} face: {source}",
                face.name(),
                first.name()
            );
        } else {
            seen = Some((face, rendered));
        }
    }
}

/// The diagnostic's REASON — the message without its position suffix.
///
/// The three faces report a refusal at different source positions (the
/// macro expansion's own site on one face, the call site on another),
/// so only the reason is comparable — the position is not part of the
/// contract.
fn reason(error: &EvalError) -> String {
    let text = error.to_string();
    match text.find(" at line ") {
        Some(index) => text[..index].to_string(),
        None => text,
    }
}

/// Run `source` on every face and assert they all raise the same reason.
fn all_faces_reject(source: &str, needle: &str) {
    let mut seen: Option<(Face, String)> = None;
    for face in FACES {
        let ctx = fresh_ctx();
        let error = face.run(&ctx, source).expect_err(source);
        let text = reason(&error);
        assert!(
            text.contains(needle),
            "{} face raised {text:?}, expected it to mention {needle:?}\n{source}",
            face.name()
        );
        if let Some((first, first_text)) = &seen {
            assert_eq!(
                &text,
                first_text,
                "{} face disagrees with the {} face: {source}",
                face.name(),
                first.name()
            );
        } else {
            seen = Some((face, text));
        }
    }
}

fn vector(items: &[i64]) -> Value {
    Value::Vector(Arc::new(items.iter().map(|i| Value::Integer(*i)).collect()))
}

fn list(items: &[i64]) -> Value {
    Value::List(
        Arc::new(im::Vector::from_iter(
            items.iter().map(|i| Value::Integer(*i)),
        )),
        None,
    )
}

/// A two-element list: `head` and the `tail` list as one element.
fn list_of(head: i64, tail: &[i64]) -> Value {
    Value::List(
        Arc::new(im::Vector::from_iter([
            Value::Integer(head),
            Value::List(
                Arc::new(im::Vector::from_iter(
                    tail.iter().map(|i| Value::Integer(*i)),
                )),
                None,
            ),
        ])),
        None,
    )
}

/// A vector holding the two given values.
fn vector_of(left: Value, right: Value) -> Value {
    Value::Vector(Arc::new(im::Vector::from_iter([left, right])))
}

// ── 1. the legacy `syntax-rules` expander ────────────────────────────

/// A macro-generated `&rest` parameter: the marker must survive the
/// expansion verbatim, and the rest name must bind to the tail.
#[test]
fn a_generated_rest_parameter_survives_the_expansion() {
    all_faces_agree(
        "(defmacro mk (syntax-rules () ((_ n) (defun n (&rest r) r))))\n\
         (mk f) (f 1 2 3)",
        list(&[1, 2, 3]),
    );
}

/// A generated `&optional` pair: the marker stays a marker, the pair's
/// name binds and the initform stays lazy code.
#[test]
fn a_generated_optional_parameter_survives_the_expansion() {
    all_faces_agree(
        "(defmacro mk (syntax-rules () ((_ n) (defun n (x &optional (y 5)) [x y]))))\n\
         (mk f) (f 1)",
        vector(&[1, 5]),
    );
}

/// A generated `&key` pair.
#[test]
fn a_generated_key_parameter_survives_the_expansion() {
    all_faces_agree(
        "(defmacro mk (syntax-rules () ((_ n) (defun n (x &key (y 5)) [x y]))))\n\
         (mk f) (f 1)",
        vector(&[1, 5]),
    );
}

/// The `&optional` and `&rest` sections combine in one generated table:
/// the optional takes its initform when the argument is missing, and the
/// rest tail is the list of what is left.
#[test]
fn a_generated_optional_and_rest_sections_combine() {
    all_faces_agree(
        "(defmacro mk (syntax-rules () ((_ n) (defun n (x &optional (y 5) &rest r) [x y r]))))\n\
         (mk f) [(f 1) (f 1 2 3)]",
        vector_of(
            Value::Vector(Arc::new(im::Vector::from_iter([
                Value::Integer(1),
                Value::Integer(5),
                Value::Nil,
            ]))),
            Value::Vector(Arc::new(im::Vector::from_iter([
                Value::Integer(1),
                Value::Integer(2),
                list(&[3]),
            ]))),
        ),
    );
}

/// A generated multi-branch `defun`: each branch keeps its own table
/// scope, so the same parameter name in two branches is two binders.
#[test]
fn a_generated_multi_branch_form_survives_the_expansion() {
    all_faces_agree(
        "(defmacro mk (syntax-rules () ((_ n) (defun n ((x) x) ((x y) [x y])))))\n\
         (mk f) [(f 1) (f 1 2)]",
        vector_of(Value::Integer(1), vector(&[1, 2])),
    );
}

/// A generated multi-branch `fn`. The generated function is a VALUE, so
/// it is bound with `def` and called through `call`.
#[test]
fn a_generated_multi_branch_fn_survives_the_expansion() {
    all_faces_agree(
        "(defmacro mk (syntax-rules () ((_ n) (fn ((x) x) ((x y) [x y])))))\n\
         (def f (mk f)) [(call f 1) (call f 1 2)]",
        vector_of(Value::Integer(1), vector(&[1, 2])),
    );
}

/// A generated `flet` whose spec carries a `&rest` table: the spec's own
/// table is scoped to its body, and the marker survives the expansion.
#[test]
fn a_generated_flet_spec_keeps_its_rest_marker() {
    all_faces_agree(
        "(defmacro mk (syntax-rules () ((_ n) (def n (flet ((g (x &rest r) (list x r))) #'g)))))\n\
         (mk f) (call f 1 2 3)",
        list_of(1, &[2, 3]),
    );
}

// ── 2. the hygienic `defsyntax` expander ─────────────────────────────

/// The same shapes through the ADR-061 hygiene layer: the marker is
/// never a template binder, so it never becomes a stamped identifier.
#[test]
fn a_hygienic_generated_rest_parameter_survives_the_expansion() {
    all_faces_agree(
        "(defsyntax mk () ((_ n) (defun n (&rest r) r)))\n\
         (mk f) (f 1 2 3)",
        list(&[1, 2, 3]),
    );
}

#[test]
fn a_hygienic_generated_optional_parameter_survives_the_expansion() {
    all_faces_agree(
        "(defsyntax mk () ((_ n) (defun n (x &optional (y 5)) [x y])))\n\
         (mk f) (f 1)",
        vector(&[1, 5]),
    );
}

#[test]
fn a_hygienic_generated_key_parameter_survives_the_expansion() {
    all_faces_agree(
        "(defsyntax mk () ((_ n) (defun n (x &key (y 5)) [x y])))\n\
         (mk f) (f 1)",
        vector(&[1, 5]),
    );
}

#[test]
fn a_hygienic_generated_optional_and_rest_sections_combine() {
    all_faces_agree(
        "(defsyntax mk () ((_ n) (defun n (x &optional (y 5) &rest r) [x y r])))\n\
         (mk f) [(f 1) (f 1 2 3)]",
        vector_of(
            Value::Vector(Arc::new(im::Vector::from_iter([
                Value::Integer(1),
                Value::Integer(5),
                Value::Nil,
            ]))),
            Value::Vector(Arc::new(im::Vector::from_iter([
                Value::Integer(1),
                Value::Integer(2),
                list(&[3]),
            ]))),
        ),
    );
}

#[test]
fn a_hygienic_generated_multi_branch_form_survives_the_expansion() {
    all_faces_agree(
        "(defsyntax mk () ((_ n) (defun n ((x) x) ((x y) [x y]))))\n\
         (mk f) [(f 1) (f 1 2)]",
        vector_of(Value::Integer(1), vector(&[1, 2])),
    );
}

#[test]
fn a_hygienic_generated_multi_branch_fn_survives_the_expansion() {
    all_faces_agree(
        "(defsyntax mk () ((_ n) (fn ((x) x) ((x y) [x y]))))\n\
         (def f (mk f)) [(call f 1) (call f 1 2)]",
        vector_of(Value::Integer(1), vector(&[1, 2])),
    );
}

#[test]
fn a_hygienic_generated_flet_spec_keeps_its_rest_marker() {
    all_faces_agree(
        "(defsyntax mk () ((_ n) (def n (flet ((g (x &rest r) (list x r))) #'g))))\n\
         (mk f) (call f 1 2 3)",
        list_of(1, &[2, 3]),
    );
}

// ── 3. the marker is still a marker where it must be ─────────────────

/// A `&rest` marker in ordinary (non-macro) source keeps its ordinary
/// meaning: the generated table must not have changed the plain path.
/// The tail binds as a LIST — `[x r]` is `[1 (2 3)]`, never `[1 2 3]`.
#[test]
fn a_plain_rest_parameter_is_unaffected() {
    all_faces_agree(
        "(defun f (x &rest r) [x r]) (f 1 2 3)",
        Value::Vector(Arc::new(im::Vector::from_iter([
            Value::Integer(1),
            list(&[2, 3]),
        ]))),
    );
}

/// A plain `&optional`/`&rest` combination is unchanged too.
#[test]
fn a_plain_optional_and_rest_sections_combine() {
    all_faces_agree(
        "(defun f (x &optional (y 5) &rest r) [x y r]) [(f 1) (f 1 2 3)]",
        vector_of(
            Value::Vector(Arc::new(im::Vector::from_iter([
                Value::Integer(1),
                Value::Integer(5),
                Value::Nil,
            ]))),
            Value::Vector(Arc::new(im::Vector::from_iter([
                Value::Integer(1),
                Value::Integer(2),
                list(&[3]),
            ]))),
        ),
    );
}

/// The compiler still refuses an unknown lambda-list keyword — the
/// marker rule does not turn every `&`-prefixed symbol into a legal
/// marker.
#[test]
fn an_unknown_lambda_list_keyword_is_still_refused() {
    all_faces_reject("(defun f (x &bogus y) x)", "unknown lambda-list keyword");
}

/// The refusal survives the macro layer: an unknown marker in a
/// GENERATED table is refused the same way, with the same reason.
#[test]
fn a_generated_unknown_lambda_list_keyword_is_still_refused() {
    all_faces_reject(
        "(defmacro mk (syntax-rules () ((_ n) (defun n (x &bogus y) x)))) (mk f)",
        "unknown lambda-list keyword",
    );
}

#[test]
fn a_hygienic_generated_unknown_lambda_list_keyword_is_still_refused() {
    all_faces_reject(
        "(defsyntax mk () ((_ n) (defun n (x &bogus y) x))) (mk f)",
        "unknown lambda-list keyword",
    );
}

/// The multi-branch form rejects `&optional`/`&key` in a branch table
/// (ADR-097 A5): the marker rule does not make them legal there.
#[test]
fn a_multi_branch_table_rejects_the_optional_marker() {
    all_faces_reject(
        "(defun f ((x &optional (y 5)) x))",
        "do not accept &optional",
    );
}

#[test]
fn a_multi_branch_table_rejects_the_key_marker() {
    all_faces_reject("(defun f ((x &key (y 5)) x))", "do not accept &key");
}
