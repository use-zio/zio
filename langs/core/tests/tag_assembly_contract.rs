//! ADR-089 轨道A / ADR-090 §2.1 contracts: lexical `with-syntax` tag
//! assembly on the production VM entry — `bytecode::run_source`, the
//! same entry the CLI's `run_script` takes. Every case is pure Zio DSL:
//! the tag handlers are ordinary Zio functions applied at compile time,
//! and the contracts verify that compiling assembles the generated
//! runtime body without executing it. No fake JS handler, no AST-face
//! shortcut: the real native JS backend plugs into the same seam later.
use zio_core::bootstrap::{self, ModuleRoots};
use zio_core::error::EvalError;
use zio_core::value::Value;

fn ctx() -> zio_core::context::EvalContext {
    bootstrap::language_context(ModuleRoots::empty()).expect("bootstrap")
}

fn run(ctx: &zio_core::context::EvalContext, name: &str, source: &str) -> Result<Value, EvalError> {
    zio_core::bytecode::run_source(ctx, name, source)
}

/// The shared handler fixture: an ordinary function that counts its
/// compile-time invocations and assembles a runtime body that counts its
/// own executions. The expansion's body is `(quote …)` data plus one
/// `set!` — easy to observe both ways. Everything the handler builds is
/// DATA (quoted symbols, a data `(+ …)` call): the handler runs at
/// compile time, so only the assembled form may reference runtime
/// variables. The fourth argument is the transferable provenance map
/// the seam passes to every handler.
const HANDLER: &str = r#"
(defvar zjs-runs 0)
(defvar body-runs 0)
(defun zjs-handler (tag params body spans)
  (do (set! zjs-runs (+ zjs-runs 1))
      (list 'fn params
        (list 'do
          (list 'set! 'body-runs (list '+ 'body-runs 1))
          (list 'quote (list :assembled tag body))))))
"#;

#[test]
fn with_syntax_assembles_at_compile_time_and_never_runs_the_body() {
    let source = format!(
        "{HANDLER}
(def probe
  (with-syntax [(js zjs-handler)]
    (list zjs-runs body-runs (call #!<js (s n)> raw text <!js># \"zio\" 4))))
(list probe body-runs)
"
    );
    let value =
        run(&ctx(), "assemble", &source).expect("with-syntax assembly must compile and run");
    // Inside the assembled body: the handler had already run at compile
    // time (zjs-runs == 1) while the generated runtime body had NOT
    // (body-runs == 0) — compilation assembled it, execution runs it.
    // The funcall then runs the body once: (:assembled :js " raw text ").
    // The trailing read confirms exactly one runtime execution.
    assert_eq!(
        format!("{value}"),
        r#"((1 0 (:assembled :js " raw text ")) 1)"#,
        "compile must assemble, not execute: {value}"
    );
}

#[test]
fn the_handler_sees_the_blocks_own_data_and_provenance() {
    // The provenance argument carries the block's and the body's own
    // spans in the syntax layer's wire shape — transferable, so a
    // backend can map a foreign-body offset back onto the Zio source.
    // The handler records the block's own data at compile time and
    // returns a constant expansion; the trailing read observes the
    // recorded data, not the assembled body.
    let source = r#"
(defvar seen nil)
(defun zjs-handler (tag params body spans)
  (let ((datum (list :tag tag
                    :params params
                    :body body
                    :body-width (- (get (get spans :body) :end)
                                   (get (get spans :body) :start))
                    :block (if (get spans :block) :present :absent))))
    (do (set! seen datum)
        (list 'quote datum))))
(with-syntax [(js zjs-handler)] #!<js (s n)> raw text <!js>#)
seen
"#;
    let value = run(&ctx(), "seen", source).expect("handler must be applied at compile time");
    assert_eq!(
        format!("{value}"),
        r#"(:tag :js :params (s n) :body " raw text " :body-width 10 :block :present)"#,
        "the handler receives the block's own data and transferable spans: {value}"
    );
}

#[test]
fn unassembled_tag_is_a_typed_compile_error_pointing_at_the_block() {
    let source = "#!<js> return x; <!js>#";
    let error = run(&ctx(), "unassembled", source)
        .expect_err("an unassembled raw block must fail at compile time");
    let message = error.to_string();
    assert!(
        message.contains("tag-not-assembled"),
        "expected the typed category in: {message}"
    );
    assert!(
        message.contains(":js") && message.contains("%raw-block"),
        "expected the tag and the raw-block head in: {message}"
    );
    let span = error
        .span_context()
        .span
        .unwrap_or_else(|| panic!("the diagnostic must point at the block's span: {message}"));
    assert_eq!(
        (span.start.0, span.end.0),
        (0, source.len()),
        "the span must cover the whole block"
    );
    assert_eq!((span.line, span.col), (1, 1));
}

#[test]
fn the_assembly_is_lexical_nesting_shadows_and_exit_restores() {
    let source = r#"
(defun outer-handler (tag params body spans) (list 'quote :outer))
(defun inner-handler (tag params body spans) (list 'quote :inner))
(list
  (with-syntax [(js outer-handler)]
    (list
      (with-syntax [(js inner-handler)] #!<js> a <!js>#)
      #!<js> b <!js>#))
  (with-syntax [(js outer-handler)] #!<js> c <!js>#))
"#;
    let value = run(&ctx(), "lexical", source).expect("nested assembly must compile");
    assert_eq!(
        format!("{value}"),
        "((:inner :outer) :outer)",
        "innermost frame wins inside, outer frame returns after: {value}"
    );
}

#[test]
fn a_block_outside_every_frame_is_refused_on_the_same_context() {
    // The previous form's frame must be gone: a context that keeps
    // running after a with-syntax form sees no stale assembly.
    let context = ctx();
    run(
        &context,
        "ok",
        "(defun h (tag params body spans) (list 'quote :ok)) (with-syntax [(js h)] #!<js> a <!js>#)",
    )
    .expect("the assembled form must compile");
    let error = run(&context, "outside", "#!<js> b <!js>#")
        .expect_err("the handler must not outlive its with-syntax form");
    assert!(
        error.to_string().contains("tag-not-assembled"),
        "expected the typed unassembled category: {error}"
    );
}

#[test]
fn a_compile_error_inside_the_frame_does_not_leak_it() {
    let context = ctx();
    run(
        &context,
        "ok",
        "(defun h (tag params body spans) (list 'quote :ok))",
    )
    .expect("the handler must compile");
    // The body's compile error aborts between frame open and close; the
    // guard drops the dead frame so the next form is untouched.
    run(
        &context,
        "broken",
        "(with-syntax [(js h)] (this-is-not-bound #!<js> a <!js>#))",
    )
    .expect_err("the broken body must fail compilation");
    let error = run(&context, "after", "#!<js> b <!js>#")
        .expect_err("a failed compile must not leave its frame behind");
    assert!(
        error.to_string().contains("tag-not-assembled"),
        "expected the typed unassembled category after the failed compile: {error}"
    );
}

#[test]
fn several_tags_assemble_in_one_form() {
    let source = r#"
(defun zjs-handler (tag params body spans) (list 'quote :js-ok))
(defun zpy-handler (tag params body spans) (list 'quote :py-ok))
(with-syntax [(js zjs-handler) (py zpy-handler)]
  (list #!<js> a <!js># #!<py> b <!py>#))
"#;
    let value = run(&ctx(), "tags", source).expect("both tags must assemble");
    assert_eq!(format!("{value}"), "(:js-ok :py-ok)", "{value}");
}

#[test]
fn the_expansion_is_baked_into_compiled_functions() {
    // A raw block inside a fn body expands while the fn compiles; the
    // assembled code runs later with no handler involvement at all.
    let source = r#"
(defun zjs-handler (tag params body spans)
  (list 'fn params (list 'quote (list :made tag))))
(def maker
  (with-syntax [(js zjs-handler)]
    (fn (n) #!<js (x)> uses x <!js>#)))
(call (call maker 1) 1)
"#;
    let value = run(&ctx(), "baked", source).expect("the fn body must compile under the frame");
    assert_eq!(format!("{value}"), "(:made :js)", "{value}");
}

#[test]
fn the_handler_must_already_be_bound_when_the_form_compiles() {
    let source = "(with-syntax [(js no-such-handler)] #!<js> x <!js>#)";
    let error = run(&ctx(), "late", source)
        .expect_err("handlers follow the compile-file rule: bound before use");
    assert!(
        error.to_string().contains("no-such-handler"),
        "the diagnostic must name the missing handler: {error}"
    );
}

#[test]
fn a_hand_written_raw_block_head_with_wrong_arity_is_a_typed_error() {
    // The %raw-block head is compiler-reserved: a literal list headed by
    // it with anything but the reader's (tag params body) shape is a
    // typed diagnostic at the block's span — never an index panic.
    for source in [
        "(%raw-block :js)",
        "(%raw-block)",
        "(%raw-block :js nil \"b\" :extra)",
    ] {
        let error = run(&ctx(), "hand", source)
            .expect_err("a malformed raw-block head must fail compilation");
        let message = error.to_string();
        assert!(
            message.contains("(tag params body)"),
            "expected the typed arity diagnostic for {source}: {message}"
        );
    }
}

#[test]
fn a_hand_written_raw_block_head_with_wrong_kinds_is_a_typed_error() {
    // The reader's raw block is always (%raw-block <keyword>
    // <nil|flat-name-list> <string>): kind is part of the wire shape, so
    // a hand-assembled tail with the right arity but the wrong kinds is
    // refused at the block's span — never mis-read by the datum
    // conversions.
    for (source, expected) in [
        (
            "(%raw-block \"js\" nil \"b\")",
            "raw block tag must be a keyword node, got string",
        ),
        (
            "(%raw-block :js [s n] \"b\")",
            "raw block params must be a nil or flat name list node, got vector",
        ),
        (
            "(%raw-block :js (s) :not-a-string)",
            "raw block body must be a string node, got keyword",
        ),
        (
            "(%raw-block :js (s 1) \"b\")",
            "raw block params must be a flat list of name nodes",
        ),
    ] {
        let error = run(&ctx(), "hand", source)
            .expect_err("a malformed raw-block head must fail compilation");
        let message = error.to_string();
        assert!(
            message.contains(expected),
            "expected the typed kind diagnostic for {source}: {message}"
        );
    }
}

#[test]
fn the_reserved_heads_cannot_be_shadowed_by_user_macros() {
    // zio--syntax-frame and %raw-block are compiler-reserved: a user
    // macro of either name never expands over them.
    let source = r#"
(defmacro zio--syntax-frame (specs &rest body) (list 'quote :hijacked-frame))
(defmacro %raw-block (&rest args) (list 'quote :hijacked-block))
(defun h (tag params body spans) (list 'quote :ok))
(with-syntax [(js h)] :ok)
"#;
    let value = run(&ctx(), "reserved", source).expect("reserved heads stay reserved");
    assert_eq!(
        format!("{value}"),
        ":ok",
        "the frame compiled the body; the hijacking macros never ran: {value}"
    );
}
