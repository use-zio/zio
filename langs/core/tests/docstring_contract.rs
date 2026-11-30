//! ADR-080 docstring contracts: comment attachment, the def-family
//! lifting table, the documentation accessor and its setter, the
//! artifact round trip, and the `--strip-doc` release switch.
//!
//! The contract is *comment attachment*: a `;;` block written
//! immediately above a definition is that definition's documentation.
//! No new surface syntax, no repository migration — the same comments
//! the repository already carries.

use zio_core::bootstrap::{ModuleRoots, eval_source, language_context};
use zio_core::context::{EvalContext, EvalRuntime};
use zio_core::image::{self, ImageLimits};
use zio_core::value::Value;

fn context() -> EvalContext {
    language_context(ModuleRoots::empty()).expect("bootstrap")
}

/// Evaluate `source` and return the last value.
fn run(ctx: &EvalContext, name: &str, source: &str) -> Value {
    eval_source(ctx, name, source).expect("eval")
}

/// The documentation a name carries, read through the accessor.
fn doc_of(ctx: &EvalContext, name: &str) -> Option<String> {
    match run(ctx, "doc-read.zio", &format!("(documentation '{name})")) {
        Value::String(text) => Some(text),
        Value::Nil => None,
        other => panic!("expected a doc string or nil, got {other:?}"),
    }
}

/// One field of a described value.
fn field<'a>(value: &'a Value, key: &str) -> &'a Value {
    let Value::Map(map) = value else {
        panic!("expected map, got {value:?}")
    };
    map.get(&Value::Keyword(key.into()))
        .unwrap_or_else(|| panic!("missing {key}"))
}

// ── Attachment and the lifting table ─────────────────────────────

#[test]
fn defn_defun_defmacro_and_defvar_lift_their_attached_doc() {
    let ctx = context();
    run(
        &ctx,
        "doc-lift.zio",
        r#"
(def seed 0)
;; Adds one to x.
;; The second line belongs to the body.
(defn add-one [x] (+ x 1))
;; Subtracts one from x.
(defun sub-one [x] (- x 1))
;; Expands to its argument.
(defmacro twice [x] x)
;; The seed counter.
(defvar counter 0)
"#,
    );
    assert_eq!(
        doc_of(&ctx, "add-one").as_deref(),
        Some("Adds one to x.\nThe second line belongs to the body.")
    );
    assert_eq!(
        doc_of(&ctx, "sub-one").as_deref(),
        Some("Subtracts one from x.")
    );
    assert_eq!(
        doc_of(&ctx, "twice").as_deref(),
        Some("Expands to its argument.")
    );
    assert_eq!(
        doc_of(&ctx, "counter").as_deref(),
        Some("The seed counter.")
    );
    // A definition without a block carries no doc.
    assert_eq!(doc_of(&ctx, "seed"), None);
}

#[test]
fn defclass_carries_the_class_doc_and_the_slot_docs() {
    let ctx = context();
    run(
        &ctx,
        "doc-class.zio",
        r#"
(def seed 0)
;; A point in the plane.
(defclass point nil
  (
   ;; The horizontal coordinate.
   (x :initarg :x :accessor point-x)
   ;; The vertical coordinate.
   (y :initarg :y :accessor point-y)))
"#,
    );
    let description = run(&ctx, "doc-describe.zio", "(describe-symbol 'point)");
    assert_eq!(
        field(&description, "documentation"),
        &Value::Keyword("available".into())
    );
    assert_eq!(
        field(&description, "doc"),
        &Value::String("A point in the plane.".into())
    );
    let Value::Vector(slots) = field(&description, "slots") else {
        panic!("slots must be a vector")
    };
    assert_eq!(slots.len(), 2);
    let Value::Map(first) = &slots[0] else {
        panic!("slot entry must be a map")
    };
    assert_eq!(
        first.get(&Value::Keyword("doc".into())),
        Some(&Value::String("The horizontal coordinate.".into()))
    );
    let Value::Map(second) = &slots[1] else {
        panic!("slot entry must be a map")
    };
    assert_eq!(
        second.get(&Value::Keyword("doc".into())),
        Some(&Value::String("The vertical coordinate.".into()))
    );
}

#[test]
fn defgeneric_doc_is_the_general_contract_and_defmethod_doc_is_a_method_restriction() {
    let ctx = context();
    run(
        &ctx,
        "doc-gf.zio",
        r#"
(def seed 0)
;; Prints anything at all.
(defgeneric describe-it (thing))
;; Prints a number.
(defmethod describe-it ((n Integer))
  (str n))
"#,
    );
    // The generic function's own doc is the general contract.
    assert_eq!(
        doc_of(&ctx, "describe-it").as_deref(),
        Some("Prints anything at all.")
    );
    let description = run(
        &ctx,
        "doc-describe-gf.zio",
        "(describe-symbol 'describe-it)",
    );
    assert_eq!(
        field(&description, "documentation"),
        &Value::Keyword("available".into())
    );
    // The method doc stays with the method: it never merges into the
    // generic function's contract.
    let Value::Vector(methods) = field(&description, "methods") else {
        panic!("methods must be a vector")
    };
    assert_eq!(methods.len(), 1);
    let Value::Map(method) = &methods[0] else {
        panic!("method entry must be a map")
    };
    assert_eq!(
        method.get(&Value::Keyword("doc".into())),
        Some(&Value::String("Prints a number.".into()))
    );
}

#[test]
fn module_doc_is_the_file_header_block() {
    let ctx = context();
    run(
        &ctx,
        "doc-module.zio",
        r#"
;; The demo module.
;; It exists to be documented.
(module :demo-module
  (def demo-value 1))
"#,
    );
    assert_eq!(
        doc_of(&ctx, "demo-module").as_deref(),
        Some("The demo module.\nIt exists to be documented.")
    );
}

// ── The reader's attachment rules ────────────────────────────────

#[test]
fn a_blank_line_breaks_the_attachment_and_a_file_header_never_attaches_to_a_definition() {
    let ctx = context();
    // The source starts at byte zero: the header block really begins the
    // file, which is what makes it the module's block.
    run(
        &ctx,
        "doc-rules.zio",
        ";; The file header block.\n(def header-target 1)\n\n(def separated-target 2)\n;; An adjacent block.\n(def adjacent-target 3)\n",
    );
    // The file header block is the module's documentation, never the
    // first definition's.
    assert_eq!(doc_of(&ctx, "header-target"), None);
    // A blank source line breaks the attachment.
    assert_eq!(doc_of(&ctx, "separated-target"), None);
    assert_eq!(
        doc_of(&ctx, "adjacent-target").as_deref(),
        Some("An adjacent block.")
    );
}

#[test]
fn only_double_semicolon_lines_attach_and_a_section_separator_resets_the_block() {
    let ctx = context();
    run(
        &ctx,
        "doc-spelling.zio",
        r#"
(def seed 0)
; A single semicolon is not documentation.
(def single 1)
;; ──────────────
;; The text below the separator.
(def after-separator 2)
"#,
    );
    assert_eq!(doc_of(&ctx, "single"), None);
    assert_eq!(
        doc_of(&ctx, "after-separator").as_deref(),
        Some("The text below the separator.")
    );
}

// ── The accessor and its setter ──────────────────────────────────

#[test]
fn the_accessor_reads_and_the_setter_writes() {
    let ctx = context();
    run(
        &ctx,
        "doc-accessor.zio",
        r#"
(def seed 0)
;; The original text.
(defn documented [x] x)
"#,
    );
    assert_eq!(
        doc_of(&ctx, "documented").as_deref(),
        Some("The original text.")
    );
    // The setter writes the documentation of a value.
    run(
        &ctx,
        "doc-setter.zio",
        r#"
(set-documentation documented "A rewritten text.")
"#,
    );
    assert_eq!(
        doc_of(&ctx, "documented").as_deref(),
        Some("A rewritten text.")
    );
    // The doc belongs to the value: an alias shares it.
    run(&ctx, "doc-alias.zio", "(def alias documented)");
    assert_eq!(doc_of(&ctx, "alias").as_deref(), Some("A rewritten text."));
    // A redefinition replaces the doc.
    run(
        &ctx,
        "doc-redefine.zio",
        r#"
;; The fresh text.
(defn documented [x] x)
"#,
    );
    assert_eq!(
        doc_of(&ctx, "documented").as_deref(),
        Some("The fresh text.")
    );
}

#[test]
fn the_setter_writes_the_binding_doc_of_a_value_without_a_doc_slot() {
    let ctx = context();
    run(&ctx, "doc-binding.zio", "(def counter 1)");
    assert_eq!(doc_of(&ctx, "counter"), None);
    run(
        &ctx,
        "doc-binding-set.zio",
        r#"(set-documentation counter "A counter.")"#,
    );
    assert_eq!(doc_of(&ctx, "counter").as_deref(), Some("A counter."));
}

// ── The summary convention ───────────────────────────────────────

#[test]
fn the_first_line_is_the_summary() {
    let ctx = context();
    run(
        &ctx,
        "doc-summary.zio",
        r#"
(def seed 0)
;; The summary line.
;; The body continues here.
(defn summarized [x] x)
"#,
    );
    let description = run(
        &ctx,
        "doc-summary-read.zio",
        "(describe-symbol 'summarized)",
    );
    assert_eq!(
        field(&description, "summary"),
        &Value::String("The summary line.".into())
    );
}

// ── Non-def forms stay in the syntax layer ───────────────────────

#[test]
fn a_non_def_form_keeps_its_doc_in_the_syntax_layer_and_never_lifts_it() {
    let ctx = context();
    run(
        &ctx,
        "doc-nondef.zio",
        r#"
(def seed 0)
(def made
  ;; An anonymous function's documentation.
  (fn [x] x))
"#,
    );
    // The value carries no doc: a non-def form never lifts one.
    assert_eq!(doc_of(&ctx, "made"), None);
    // The syntax object keeps it: the reader layer can still be asked.
    let nodes = zio_core::syntax::inspect_source(
        ctx.source_map(),
        "doc-nondef-syntax.zio",
        "(def seed 0)\n;; An anonymous function's documentation.\n(fn [x] x)\n",
    )
    .expect("read syntax");
    let node_value = nodes[1].to_value();
    assert_eq!(
        field(&node_value, "doc"),
        &Value::String("An anonymous function's documentation.".into()),
        "the syntax object carries the attached documentation"
    );
}

// ── Natives ──────────────────────────────────────────────────────

#[test]
fn a_native_carries_its_registration_doc() {
    let ctx = context();
    let doc = doc_of(&ctx, "map");
    assert!(
        doc.is_some_and(|text| text.contains("map")),
        "a native's registration doc is readable through the same accessor"
    );
    // The native's body format stays explicitly unknown.
    let description = run(&ctx, "doc-native-describe.zio", "(describe-symbol 'map)");
    assert_eq!(field(&description, "doc-format"), &Value::Nil);
}

// ── Printing ─────────────────────────────────────────────────────

#[test]
fn the_printed_value_carries_no_doc_and_the_formatted_source_keeps_its_attachment() {
    let ctx = context();
    let source = r#"
(def seed 0)
;; The documented function.
(defn documented [x] x)
"#;
    run(&ctx, "doc-print.zio", source);
    let value = ctx.env.get("documented").expect("bound");
    let printed = value.to_string();
    assert!(
        !printed.contains("The documented function."),
        "a printed value carries no documentation: {printed}"
    );
    // The formatter keeps the comment, so the attachment survives it.
    let formatted = zio_core::fmt::format_source(source).expect("format");
    assert!(
        formatted.contains("The documented function."),
        "the formatter keeps the comment block: {formatted}"
    );
    let other = context();
    run(&other, "doc-print-formatted.zio", &formatted);
    assert_eq!(
        doc_of(&other, "documented").as_deref(),
        Some("The documented function.")
    );
}

// ── The artifact round trip and the strip switch ─────────────────

#[test]
fn the_wire_carries_the_doc_of_a_compiled_definition() {
    let ctx = context();
    // The compiled face: the wire carries the documentation, so a
    // restored artifact answers without the source in reach.
    let module = zio_core::bytecode::compile_source(
        &ctx,
        "doc-wire.zio",
        ";; The compiled function.\n(defun compiled-documented [x] x)\n",
    )
    .expect("compile");
    let wire = zio_core::bytecode::serialize_module(&module).expect("serialize");
    assert!(
        wire.contains("The compiled function."),
        "the wire carries the documentation: {wire}"
    );
    let restored = zio_core::bytecode::deserialize_module(&wire).expect("deserialize");
    let wire_again = zio_core::bytecode::serialize_module(&restored).expect("re-serialize");
    assert!(
        wire_again.contains("The compiled function."),
        "the documentation survives the wire round trip: {wire_again}"
    );
}

#[test]
fn the_image_carries_the_doc_and_a_stripped_image_reports_missing() {
    let ctx = context();
    run(
        &ctx,
        "doc-image.zio",
        r#"
(def seed 0)
;; The documented function.
(defn documented [x] x)
"#,
    );
    let value = ctx.env.get("documented").expect("bound");
    let image = image::save::save_image(&ctx, &[value.clone()], &ImageLimits::default())
        .expect("save image");
    let node = image
        .nodes
        .iter()
        .find(|node| node.kind == "function")
        .expect("function node");
    assert_eq!(
        node.payload["doc"].as_str(),
        Some("The documented function.")
    );

    // The doc survives the round trip without any source in reach.
    let restored_ctx = context();
    let restored = image::restore::restore_image(&restored_ctx, &image, &ImageLimits::default())
        .expect("restore");
    let carried = zio_core::doc::value_documentation(&restored[0]).expect("doc");
    assert_eq!(carried.as_str(), "The documented function.");
    restored_ctx
        .env
        .set("restored-doc".into(), restored[0].clone());
    let description = run(
        &restored_ctx,
        "doc-image-describe.zio",
        "(describe-symbol 'restored-doc)",
    );
    assert_eq!(
        field(&description, "documentation"),
        &Value::Keyword("available".into())
    );

    // The stripped artifact keeps the slot but not the text: the
    // restored definition reports `:missing`, which is not `:unknown`.
    let stripped = image::save::save_image_with(&ctx, &[value], &ImageLimits::default(), true)
        .expect("save stripped image");
    let node = stripped
        .nodes
        .iter()
        .find(|node| node.kind == "function")
        .expect("function node");
    assert_eq!(node.payload["doc"].as_str(), Some(""));
    let stripped_ctx = context();
    let restored = image::restore::restore_image(&stripped_ctx, &stripped, &ImageLimits::default())
        .expect("restore stripped");
    stripped_ctx
        .env
        .set("stripped-doc".into(), restored[0].clone());
    let description = run(
        &stripped_ctx,
        "doc-stripped-describe.zio",
        "(describe-symbol 'stripped-doc)",
    );
    assert_eq!(
        field(&description, "documentation"),
        &Value::Keyword("missing".into()),
        "a stripped doc is missing, never unknown"
    );
    assert_ne!(
        field(&description, "documentation"),
        &Value::Keyword("unknown".into())
    );
    assert_eq!(field(&description, "doc"), &Value::Nil);
}
