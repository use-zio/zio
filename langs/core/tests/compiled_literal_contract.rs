//! Compiled literal contract (ADR-033): character literals survive the
//! self-hosted pipeline zi-read → zio--compile → VM execution exactly as
//! the AST path preserves them. This is the wire contract the CLI build
//! path depends on — every check is a value the compiled program must
//! return, never source text.
//!
//! `str` on a character keeps its readable form ("#\a"); the compiler's
//! machine encoding must go through `char->string` (single-character
//! string) to satisfy the VM's `:char` constant decoding, which takes the
//! first scalar of the string.

use std::sync::Arc;
use zio_core::bootstrap::{ModuleRoots, language_context};
use zio_core::bytecode;
use zio_core::error::EvalError;
use zio_core::value::Value;

/// Compile-and-execute one unit on the VM path — the discipline the CLI
/// script loader runs under (ADR-021).
fn run_compiled(src: &str) -> Result<Value, EvalError> {
    let ctx = language_context(ModuleRoots::empty()).expect("bootstrap");
    let module = bytecode::compile_source(&ctx, "char-contract", src)?;
    bytecode::execute_module(&ctx, &module)
}

// ── ASCII and named characters through the compile path ─────────────

#[test]
fn compiled_char_literals_keep_their_scalar() {
    for (src, expected) in [
        ("(char->integer #\\a)", 97i64),
        ("(char->integer #\\space)", 32),
        ("(char->integer #\\newline)", 10),
        ("(char->integer #\\tab)", 9),
    ] {
        let value = run_compiled(src).unwrap_or_else(|e| panic!("{src} failed: {e}"));
        assert_eq!(value, Value::Integer(expected), "{src} produced {value}");
    }
}

#[test]
fn compiled_bare_char_literals_evaluate_to_the_char() {
    for (src, expected) in [
        ("#\\a", Value::Char('a')),
        ("#\\space", Value::Char(' ')),
        ("#\\newline", Value::Char('\n')),
    ] {
        let value = run_compiled(src).unwrap_or_else(|e| panic!("{src} failed: {e}"));
        assert_eq!(value, expected, "{src} produced {value}");
    }
}

// ── characters inside container constants ───────────────────────────

#[test]
fn compiled_container_constants_preserve_chars() {
    let value = run_compiled(
        "[(char->integer (first [#\\a #\\b]))\
          (char->integer (get {:k #\\newline} :k))]",
    )
    .unwrap_or_else(|e| panic!("container constants failed: {e}"));
    assert_eq!(
        value,
        Value::Vector(Arc::new(im::vector![
            Value::Integer(97),
            Value::Integer(10)
        ])),
        "vector/map-held chars corrupted: {value}"
    );
}

// ── characters through quote ────────────────────────────────────────

#[test]
fn compiled_quote_preserves_chars() {
    let value = run_compiled("(quote #\\a)").unwrap_or_else(|e| panic!("quote failed: {e}"));
    assert_eq!(value, Value::Char('a'), "(quote #\\a) produced {value}");
    let list =
        run_compiled("'(#\\a #\\space)").unwrap_or_else(|e| panic!("quoted list failed: {e}"));
    assert_eq!(
        list,
        Value::from_spine(Arc::new(im::vector![Value::Char('a'), Value::Char(' ')])),
        "quoted list corrupted: {list}"
    );
}

// ── multibyte character literals ────────────────────────────────────
// Both readers accept a multibyte scalar after `#\` (probed: the CLI
// path reads #\中 as the scalar U+4E2D); the compile path must preserve
// it like any other character. If a future reader change withdraws
// that support, this test is the canary.

#[test]
fn compiled_multibyte_char_literal_keeps_its_scalar() {
    let value =
        run_compiled("(char->integer #\\中)").unwrap_or_else(|e| panic!("multibyte failed: {e}"));
    assert_eq!(value, Value::Integer(0x4E2D), "#\\中 produced {value}");
}

// ── char->string / string->char natives (ADR-033) ───────────────────

#[test]
fn char_string_conversion_round_trips() {
    for (src, expected) in [
        ("(char->string #\\a)", Value::String("a".into())),
        ("(char->string #\\space)", Value::String(" ".into())),
        ("(string->char \"a\")", Value::Char('a')),
        ("(char->integer (string->char \"\\n\"))", Value::Integer(10)),
    ] {
        let value = run_compiled(src).unwrap_or_else(|e| panic!("{src} failed: {e}"));
        assert_eq!(value, expected, "{src} produced {value}");
    }
}

#[test]
fn char_string_conversion_rejects_off_contract_arguments() {
    for src in ["(char->string \"ab\")", "(char->string 5)"] {
        let err = run_compiled(src).expect_err("non-char must be refused");
        assert!(
            err.to_string().contains("type error"),
            "{src} must be a typed rejection, got: {err}"
        );
    }
    for src in ["(string->char \"\")", "(string->char \"ab\")"] {
        let err = run_compiled(src).expect_err("non-1-scalar string must be refused");
        assert!(
            err.to_string().contains("type error"),
            "{src} must be a typed rejection, got: {err}"
        );
    }
}
