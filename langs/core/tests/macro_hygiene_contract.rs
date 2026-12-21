//! Macro chapter contract: whose name does an expansion bind, and
//! where do its errors point (language-design chapter「宏与模块」).
//!
//! The plan's acceptance asks for the call site and the macro body
//! sharing a temporary name, a macro moved to another module, and the
//! recorded expansion / actual binding / error source. All on the
//! ADR-021 authority face.
//!
//! Zio's `defmacro` is a procedural macro whose expansion re-enters
//! the CALL SITE's lexical world: a fixed temp inside the expansion is
//! a fresh lexical binding there (shadowing, not clobbering), a
//! `gensym` temp avoids the shadow entirely, and every error — the
//! macro body failing at expansion time, or the expanded code failing
//! at run time — carries the call site's span (chapter 7's debug map
//! at work). Module macros travel: an exported macro expands at its
//! import site with the same rules.

use std::sync::Arc;

use zio_core::bootstrap::{ModuleRoots, language_context};
use zio_core::bytecode;
use zio_core::value::Value;

fn run(source: &str) -> Value {
    let ctx = language_context(ModuleRoots::empty()).expect("bootstrap");
    bytecode::run_source(&ctx, "macro.zio", source)
        .unwrap_or_else(|e| panic!("run failed: {e}\n{source}"))
}

fn run_err(source: &str) -> String {
    let ctx = language_context(ModuleRoots::empty()).expect("bootstrap");
    bytecode::run_source(&ctx, "macro.zio", source)
        .expect_err(source)
        .to_string()
}

// ── 1. the call site and the macro body share a temp name ───────

#[test]
fn a_fixed_temp_in_the_expansion_shadows_without_colliding() {
    // The macro expands `(let ((tmp expr)) (+ tmp tmp))` at a call site
    // that itself defines `tmp`. The expansion's `let` is a fresh
    // lexical scope at the call site: it shadows, never clobbers —
    // the call-site binding keeps its value, and the expansion reads
    // its own temp. The body is a template (backquote + comma): bare
    // names inside a macro body evaluate in the DEFINITION
    // environment, so anything meant for the expansion is quoted.
    let value = run(
        "(defmacro twice-fixed (expr) `(let ((tmp ,expr)) (+ tmp tmp)))\n\
         (def tmp 100)\n\
         [(twice-fixed (+ 1 2)) tmp]",
    );
    assert_eq!(
        value,
        Value::Vector(Arc::new(im::vector![
            Value::Integer(6),
            Value::Integer(100),
        ])),
        "the expansion's temp binds locally; the call-site tmp survives"
    );

    // And a call-site name INSIDE the expansion's body resolves at the
    // call site — the names live in one lexical world.
    let value = run("(def outer-seed 10)\n\
         (defmacro reads-outer (expr) `(let ((tmp ,expr)) (+ tmp outer-seed)))\n\
         (reads-outer 5)");
    assert_eq!(
        value,
        Value::Integer(15),
        "expansion reads call-site bindings"
    );
}

#[test]
fn gensym_temps_avoid_the_shadow_entirely() {
    // gensym produces a name the call site cannot have written, so
    // even a call-site `t` cannot collide with the expansion's temp.
    let value = run(
        "(defmacro twice-safe (expr) (let ((g (gensym \"t\"))) `(let ((,g ,expr)) (+ ,g ,g))))\n\
         (def t 7)\n\
         [(twice-safe (* t 2)) t]",
    );
    assert_eq!(
        value,
        Value::Vector(Arc::new(
            im::vector![Value::Integer(28), Value::Integer(7),]
        )),
        "gensym temp never collides with a call-site binding"
    );
}

// ── 2. expansion is observable, and inputs evaluate once ────────

#[test]
fn macroexpand_shows_the_expansion_and_the_trap_is_real() {
    // macroexpand records what the macro produced — the fact about
    // this call, not the program text.
    let value = run("(defmacro inc-macro (x) `(+ ,x 1))\n(macroexpand '(inc-macro 41))");
    assert_eq!(
        value,
        Value::from_spine(Arc::new(im::vector![
            Value::Symbol("+".into()),
            Value::Integer(41),
            Value::Integer(1),
        ]))
    );

    // The classic trap, counted: an expansion that splices its input
    // twice runs the input twice — the reason once-only macros bind a
    // temp first.
    let value = run("(defmacro bad-twice (e) `(+ ,e ,e))\n\
         (def calls 0)\n\
         (defmacro counted (e) `(do (set! calls (+ calls 1)) ,e))\n\
         (bad-twice (counted 5))\n\
         calls");
    assert_eq!(value, Value::Integer(2), "the spliced input ran twice");
}

// ── 3. errors point at the call site ────────────────────────────

#[test]
fn expansion_and_runtime_errors_carry_the_call_site_span() {
    // The macro BODY failing at expansion time reports at the call
    // site — the form being expanded, not the macro's own file.
    let error = run_err("(defmacro broken-m (x) (undefined-in-macro x))\n(broken-m 1)");
    assert!(
        error.contains("symbol not found: undefined-in-macro")
            && error.contains("at line 2, col 1"),
        "expansion error names the call site: {error}"
    );

    // The EXPANDED code failing at run time also reports at the call
    // site: the compiler stamps the expansion with its call's spans.
    let error = run_err("(defmacro div-m (a b) `(/ ,a ,b))\n(div-m 1 0)");
    assert!(
        error.contains("division by zero") && error.contains("at line 2, col 1"),
        "runtime error in expanded code names the call site: {error}"
    );
}

// ── 4. a macro travels between modules ──────────────────────────

#[test]
fn an_exported_macro_expands_at_its_import_site() {
    // ADR-098: the file's first form is the unique module header; the
    // definitions follow as sibling top-level forms. The macro is
    // compiled once with its module; expansion happens at the import
    // site, where the expanded names (here `*`) resolve against the
    // importer's environment.
    let dir = std::env::temp_dir().join(format!("macro-module-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp root");
    std::fs::write(
        dir.join("mhelp.zio"),
        ";; Module helpers.\n\
         (module mhelp (export [double-m base]))\n\
         (defmacro double-m (x) `(* 2 ,x))\n\
         (defun base (x) (+ x 1))\n",
    )
    .expect("write module");

    let ctx =
        language_context(ModuleRoots::new(vec![dir.clone()]).expect("roots")).expect("bootstrap");
    let value = bytecode::run_source(
        &ctx,
        "use.zio",
        "(require [mhelp])\n[(mhelp/double-m 21) (mhelp/base 41)]",
    )
    .expect("run");

    assert_eq!(
        value,
        Value::Vector(Arc::new(im::vector![
            Value::Integer(42),
            Value::Integer(42),
        ])),
        "the exported macro expands at the import site"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
