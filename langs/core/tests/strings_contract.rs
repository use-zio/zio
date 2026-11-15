//! String library contract (0.3 L2): the seven char-aware string natives
//! — `str-upper`, `str-lower`, `str-capitalize`, `str-replace`,
//! `str-index-of`, `subs`, `str-reverse` — on all three semantic faces
//! (Rust natives, the self-hosted meta evaluator, the compiled frontend
//! and VM; the native bodies are shared Rust code, the faces prove the
//! bindings are reachable and error-identical everywhere).
//!
//! Pinned semantics:
//! - all indexing and iteration is by Unicode scalar value (char), never
//!   by byte: multi-byte text ("héllo", "你好") keeps its shape and
//!   indexes count characters;
//! - `str-capitalize` uppercases only the first char; the tail is left
//!   exactly as given (no lowercasing);
//! - `str-replace` replaces every (left-to-right, non-overlapping)
//!   occurrence; an empty search string is a typed rejection; an empty
//!   replacement deletes;
//! - `str-index-of` returns the char index of the first occurrence, -1
//!   when absent; an empty needle matches at index 0;
//! - `subs` takes char indexes, end exclusive, `end` defaulting to the
//!   char length; start == length yields ""; a bound beyond the length
//!   is the typed index-out-of-bounds error carrying the length;
//!   negative and end-before-start bounds are rejected;
//! - `str-reverse` reverses per char (scalar value); combining marks are
//!   not grapheme-clustered (documented boundary);
//! - `(slice "hello" 1 3)` still reports `expected sequential` — slice
//!   remains collection-only in 0.3 (recorded as an optional post-L7
//!   unification item in plan notes).

use std::path::PathBuf;
use std::sync::Arc;

use zio_core::bootstrap::{self, ModuleRoots};
use zio_core::bytecode;
use zio_core::context::EvalContext;
use zio_core::error::EvalError;
use zio_core::interpreter;
use zio_core::io::BufferIoHost;
use zio_core::value::Value;

fn context() -> (EvalContext, Arc<BufferIoHost>) {
    let io = Arc::new(BufferIoHost::new());
    let roots = ModuleRoots::new_with_io(vec![PathBuf::from("/contracts")], io.as_ref())
        .expect("virtual module root");
    let ctx = bootstrap::language_context_with_io(roots, io.clone()).expect("language context");
    (ctx, io)
}

fn eval_on_faces(ctx: &EvalContext, src: &str) -> Vec<Result<Value, EvalError>> {
    vec![
        bootstrap::eval_source(ctx, "probe", src),
        interpreter::eval_source(ctx, "probe", src),
        bytecode::run_source(ctx, "probe", src),
    ]
}

fn assert_faces_value(src: &str, expected: &str) {
    let (ctx, _io) = context();
    for (face, result) in eval_on_faces(&ctx, src).into_iter().enumerate() {
        let value = result.unwrap_or_else(|e| panic!("face {face}: {src} failed: {e}"));
        assert_eq!(value.to_string(), expected, "face {face}: {src}");
    }
}

fn assert_faces_error(src: &str, needle: &str) {
    let (ctx, _io) = context();
    for (face, result) in eval_on_faces(&ctx, src).into_iter().enumerate() {
        let error = result.expect_err(&format!("face {face}: {src} should fail"));
        assert!(
            error.to_string().contains(needle),
            "face {face}: {src} -> {error} (missing \"{needle}\")"
        );
    }
}

// ── str-upper ────────────────────────────────────────────────────────

#[test]
fn str_upper_ascii_and_empty() {
    assert_faces_value("(str-upper \"hello\")", "\"HELLO\"");
    assert_faces_value("(str-upper \"\")", "\"\"");
}

#[test]
fn str_upper_is_char_aware() {
    assert_faces_value("(str-upper \"héllo\")", "\"HÉLLO\"");
    assert_faces_value("(str-upper \"你好\")", "\"你好\"");
}

#[test]
fn str_upper_rejects_non_strings() {
    assert_faces_error("(str-upper 42)", "type error: expected string");
}

// ── str-lower ────────────────────────────────────────────────────────

#[test]
fn str_lower_ascii_and_empty() {
    assert_faces_value("(str-lower \"HELLO\")", "\"hello\"");
    assert_faces_value("(str-lower \"\")", "\"\"");
}

#[test]
fn str_lower_is_char_aware() {
    assert_faces_value("(str-lower \"HÉLLO\")", "\"héllo\"");
    assert_faces_value("(str-lower \"ÄÖÜ\")", "\"äöü\"");
}

#[test]
fn str_lower_rejects_non_strings() {
    assert_faces_error("(str-lower :kw)", "type error: expected string");
}

// ── str-capitalize ───────────────────────────────────────────────────

#[test]
fn str_capitalize_uppercases_only_the_first_char() {
    assert_faces_value("(str-capitalize \"hello world\")", "\"Hello world\"");
    assert_faces_value("(str-capitalize \"eXpanded\")", "\"EXpanded\"");
    assert_faces_value("(str-capitalize \"ALREADY\")", "\"ALREADY\"");
}

#[test]
fn str_capitalize_is_char_aware() {
    assert_faces_value("(str-capitalize \"héllo\")", "\"Héllo\"");
    assert_faces_value("(str-capitalize \"你好\")", "\"你好\"");
}

#[test]
fn str_capitalize_empty_and_scalar_expansion() {
    assert_faces_value("(str-capitalize \"\")", "\"\"");
    // Unicode decision point: 'ß' uppercases to the two-scalar "SS".
    assert_faces_value("(str-capitalize \"ßeta\")", "\"SSeta\"");
}

#[test]
fn str_capitalize_rejects_non_strings() {
    assert_faces_error("(str-capitalize [1 2])", "type error: expected string");
}

// ── str-replace ──────────────────────────────────────────────────────

#[test]
fn str_replace_replaces_every_occurrence() {
    assert_faces_value(
        "(str-replace \"hello world\" \"o\" \"0\")",
        "\"hell0 w0rld\"",
    );
    assert_faces_value("(str-replace \"aaa\" \"aa\" \"b\")", "\"ba\"");
    assert_faces_value("(str-replace \"aaa\" \"a\" \"\")", "\"\"");
}

#[test]
fn str_replace_is_char_aware() {
    assert_faces_value("(str-replace \"你好世界\" \"世界\" \"zio\")", "\"你好zio\"");
    assert_faces_value(
        "(str-replace \"héllo héllo\" \"é\" \"e\")",
        "\"hello hello\"",
    );
}

#[test]
fn str_replace_absent_needle_returns_s_unchanged() {
    assert_faces_value("(str-replace \"abc\" \"z\" \"x\")", "\"abc\"");
    assert_faces_value("(str-replace \"\" \"a\" \"x\")", "\"\"");
}

#[test]
fn str_replace_empty_search_string_is_a_typed_rejection() {
    assert_faces_error("(str-replace \"a\" \"\" \"x\")", "non-empty string");
}

#[test]
fn str_replace_rejects_non_strings() {
    assert_faces_error("(str-replace \"a\" 1 \"x\")", "type error: expected string");
}

// ── str-index-of ─────────────────────────────────────────────────────

#[test]
fn str_index_of_returns_the_first_char_index() {
    assert_faces_value("(str-index-of \"hello\" \"l\")", "2");
    assert_faces_value("(str-index-of \"hello\" \"lo\")", "3");
    assert_faces_value("(str-index-of \"hello\" \"hello\")", "0");
}

#[test]
fn str_index_of_counts_chars_not_bytes() {
    // '世' sits at char index 2, byte offset 6 — a byte-based answer
    // would be 6. The first 'l' of "héllo" is at char index 2, byte
    // offset 3 — a byte-based answer would be 3.
    assert_faces_value("(str-index-of \"你好世界\" \"世\")", "2");
    assert_faces_value("(str-index-of \"héllo\" \"l\")", "2");
}

#[test]
fn str_index_of_not_found_is_minus_one_and_empty_needle_is_zero() {
    assert_faces_value("(str-index-of \"abc\" \"z\")", "-1");
    assert_faces_value("(str-index-of \"\" \"a\")", "-1");
    assert_faces_value("(str-index-of \"abc\" \"\")", "0");
}

#[test]
fn str_index_of_rejects_non_strings() {
    assert_faces_error("(str-index-of \"abc\" 5)", "type error: expected string");
}

// ── subs ─────────────────────────────────────────────────────────────

#[test]
fn subs_two_and_three_argument_forms() {
    assert_faces_value("(subs \"hello\" 1 3)", "\"el\"");
    assert_faces_value("(subs \"hello\" 2)", "\"llo\"");
    assert_faces_value("(subs \"hello\" 0 0)", "\"\"");
}

#[test]
fn subs_counts_chars_not_bytes() {
    assert_faces_value("(subs \"你好世界\" 1 3)", "\"好世\"");
    assert_faces_value("(subs \"你好\" 1)", "\"好\"");
    assert_faces_value("(subs \"héllo\" 1 2)", "\"é\"");
}

#[test]
fn subs_start_at_length_is_empty() {
    assert_faces_value("(subs \"abc\" 3)", "\"\"");
    assert_faces_value("(subs \"\" 0)", "\"\"");
}

#[test]
fn subs_out_of_bounds_is_the_typed_error_with_the_length() {
    assert_faces_error(
        "(subs \"abc\" 5)",
        "index out of bounds: index 5 but length is 3",
    );
    assert_faces_error(
        "(subs \"abc\" 1 5)",
        "index out of bounds: index 5 but length is 3",
    );
    assert_faces_error(
        "(subs \"你好\" 3)",
        "index out of bounds: index 3 but length is 2",
    );
}

#[test]
fn subs_negative_and_crossed_bounds_are_rejected() {
    assert_faces_error("(subs \"abc\" -1)", "start index -1 is negative");
    assert_faces_error("(subs \"abc\" 2 1)", "end index 1 is before start index 2");
}

#[test]
fn subs_rejects_non_string_and_non_integer_arguments() {
    assert_faces_error("(subs 42 0)", "type error: expected string");
    assert_faces_error("(subs \"abc\" \"x\")", "type error: expected integer start");
    assert_faces_error("(subs \"abc\" 0 :end)", "type error: expected integer end");
}

// ── str-reverse ──────────────────────────────────────────────────────

#[test]
fn str_reverse_reverses_by_char() {
    assert_faces_value("(str-reverse \"hello\")", "\"olleh\"");
    assert_faces_value("(str-reverse \"ab\")", "\"ba\"");
    assert_faces_value("(str-reverse \"\")", "\"\"");
}

#[test]
fn str_reverse_is_char_aware() {
    assert_faces_value("(str-reverse \"你好\")", "\"好你\"");
    assert_faces_value("(str-reverse \"héllo\")", "\"olléh\"");
}

#[test]
fn str_reverse_rejects_non_strings() {
    assert_faces_error("(str-reverse '(1 2))", "type error: expected string");
}

// ── composition with the existing string predicates ──────────────────

#[test]
fn composes_with_existing_string_predicates() {
    assert_faces_value(
        "(str-contains? (str-upper \"hello world\") \"WORLD\")",
        "true",
    );
    assert_faces_value("(str-contains? (str-reverse \"hello\") \"lle\")", "true");
    assert_faces_value(
        "(str-index-of (str-replace \"banana\" \"a\" \"o\") \"n\")",
        "2",
    );
    assert_faces_value(
        "(str-starts-with? (str-capitalize \"hello\") \"He\")",
        "true",
    );
}

// ── slice contrast (unchanged by this slice) ─────────────────────────

#[test]
fn slice_still_refuses_strings_with_the_sequential_error() {
    // Recorded as an optional post-L7 unification item: `slice` takes
    // collections only; strings go through `subs`.
    assert_faces_error("(slice \"hello\" 1 3)", "expected sequential");
}

// ── metadata registration surface ────────────────────────────────────

#[test]
fn new_natives_carry_registration_metadata() {
    let (ctx, _io) = context();
    for name in [
        "str-upper",
        "str-lower",
        "str-capitalize",
        "str-replace",
        "str-index-of",
        "subs",
        "str-reverse",
    ] {
        let status = bootstrap::eval_source(
            &ctx,
            "probe",
            &format!("(get (describe-symbol '{name}) :documentation)"),
        )
        .unwrap_or_else(|e| panic!("describe-symbol '{name} failed: {e}"));
        assert_eq!(status.to_string(), ":available", "{name} documentation");
        let doc = bootstrap::eval_source(
            &ctx,
            "probe",
            &format!("(get (describe-symbol '{name}) :doc)"),
        )
        .unwrap_or_else(|e| panic!("describe-symbol '{name} failed: {e}"));
        let doc_text = doc.to_string();
        assert!(
            doc_text.starts_with(&format!("\"({name} ")),
            "{name} doc should open with its signature, got {doc_text}"
        );
        let params = bootstrap::eval_source(
            &ctx,
            "probe",
            &format!("(count (get (describe-symbol '{name}) :params))"),
        )
        .unwrap_or_else(|e| panic!("describe-symbol '{name} failed: {e}"));
        assert_ne!(params.to_string(), "0", "{name} params should be listed");
    }
}
