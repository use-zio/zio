//! ADR-080 docstring contracts: comment attachment, the def-family
//! lifting table, the documentation accessor and its setter, the
//! artifact round trip, and the `--strip-doc` release switch across
//! ALL THREE execution faces (AST, Meta interpreter, and Bytecode VM).
//!
//! The contract is *comment attachment*: a `;;` block written
//! immediately above a definition is that definition's documentation.
//! No new surface syntax, no repository migration — the same comments
//! the repository already carries.

use zio_core::bootstrap::{ModuleRoots, eval_source, language_context};
use zio_core::bytecode;
use zio_core::context::{EvalContext, EvalRuntime};
use zio_core::error::EvalError;
use zio_core::image::{self, ImageLimits};
use zio_core::interpreter;
use zio_core::value::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Face {
    Ast,
    Meta,
    Vm,
}

const FACES: [Face; 3] = [Face::Ast, Face::Meta, Face::Vm];

fn context() -> EvalContext {
    language_context(ModuleRoots::empty()).expect("bootstrap")
}

/// Evaluate `source` on `face` and return the last value.
fn run_on(face: Face, ctx: &EvalContext, name: &str, source: &str) -> Value {
    try_run_on(face, ctx, name, source)
        .unwrap_or_else(|error| panic!("{face:?} eval of {name} failed: {error}"))
}

fn try_run_on(face: Face, ctx: &EvalContext, name: &str, source: &str) -> Result<Value, EvalError> {
    match face {
        Face::Ast => eval_source(ctx, name, source),
        Face::Meta => interpreter::eval_source(ctx, name, source),
        Face::Vm => bytecode::run_source(ctx, name, source),
    }
}

/// The documentation a name carries, read through `(documentation 'name)` on `face`.
fn doc_of(face: Face, ctx: &EvalContext, name: &str) -> Option<String> {
    match run_on(
        face,
        ctx,
        "doc-read.zio",
        &format!("(documentation '{name})"),
    ) {
        Value::String(text) => Some((text).to_string()),
        Value::Nil => None,
        other => panic!("{face:?}: expected a doc string or nil, got {other:?}"),
    }
}

/// The documentation a bare symbol carries, read through `(documentation name)` on `face`.
fn bare_doc_of(face: Face, ctx: &EvalContext, name: &str) -> Option<String> {
    match run_on(
        face,
        ctx,
        "doc-read-bare.zio",
        &format!("(documentation '{name})"),
    ) {
        Value::String(text) => Some((text).to_string()),
        Value::Nil => None,
        other => panic!("{face:?}: expected a doc string or nil, got {other:?}"),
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
    for face in FACES {
        let ctx = context();
        run_on(
            face,
            &ctx,
            "doc-lift.zio",
            r#"
(def seed 0)
;; Adds one to x.
;; The second line belongs to the body.
(defun add-one (x) (+ x 1))
;; Subtracts one from x.
(defun sub-one (x) (- x 1))
;; Expands to its argument.
(defmacro twice [x] x)
;; Expands via syntax-rules.
(defmacro rule-id (syntax-rules () ((_ x) x)))
;; The seed counter.
(defvar counter 0)
;; A mutable parameter.
(defparameter param-v 1)
;; A constant value.
(defconstant const-v 2)
;; A plain def binding.
(def plain-v 3)
"#,
        );
        for reader in [doc_of, bare_doc_of] {
            assert_eq!(
                reader(face, &ctx, "add-one").as_deref(),
                Some("Adds one to x.\nThe second line belongs to the body."),
                "{face:?}"
            );
            assert_eq!(
                reader(face, &ctx, "sub-one").as_deref(),
                Some("Subtracts one from x."),
                "{face:?}"
            );
            assert_eq!(
                reader(face, &ctx, "twice").as_deref(),
                Some("Expands to its argument."),
                "{face:?}"
            );
            assert_eq!(
                reader(face, &ctx, "rule-id").as_deref(),
                Some("Expands via syntax-rules."),
                "{face:?}"
            );
            assert_eq!(
                reader(face, &ctx, "counter").as_deref(),
                Some("The seed counter."),
                "{face:?}"
            );
            assert_eq!(
                reader(face, &ctx, "param-v").as_deref(),
                Some("A mutable parameter."),
                "{face:?}"
            );
            assert_eq!(
                reader(face, &ctx, "const-v").as_deref(),
                Some("A constant value."),
                "{face:?}"
            );
            assert_eq!(
                reader(face, &ctx, "plain-v").as_deref(),
                Some("A plain def binding."),
                "{face:?}"
            );
            // A definition without a block carries no doc.
            assert_eq!(reader(face, &ctx, "seed"), None, "{face:?}");
        }

        // Redefining an already-bound defvar must NOT overwrite its doc.
        run_on(
            face,
            &ctx,
            "doc-defvar-rebind.zio",
            "(def seed 0)\n;; Should not overwrite.\n(defvar counter 99)",
        );
        assert_eq!(
            doc_of(face, &ctx, "counter").as_deref(),
            Some("The seed counter."),
            "{face:?}: existing defvar doc preserved"
        );
    }
}

#[test]
fn defclass_carries_the_class_doc_and_the_slot_docs() {
    for face in FACES {
        let ctx = context();
        run_on(
            face,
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
        assert_eq!(
            doc_of(face, &ctx, "point").as_deref(),
            Some("A point in the plane."),
            "{face:?}"
        );
        assert_eq!(
            bare_doc_of(face, &ctx, "point").as_deref(),
            Some("A point in the plane."),
            "{face:?}"
        );
        assert_eq!(
            run_on(
                face,
                &ctx,
                "doc-instance.zio",
                "(documentation (make-instance 'point :x 1 :y 2))"
            ),
            Value::String("A point in the plane.".into()),
            "{face:?}: instance reads its class doc"
        );
        let description = run_on(face, &ctx, "doc-describe.zio", "(describe-symbol 'point)");
        assert_eq!(
            field(&description, "documentation"),
            &Value::Keyword("available".into()),
            "{face:?}"
        );
        assert_eq!(
            field(&description, "doc"),
            &Value::String("A point in the plane.".into()),
            "{face:?}"
        );
        let Value::Vector(slots) = field(&description, "slots") else {
            panic!("{face:?}: slots must be a vector")
        };
        assert_eq!(slots.len(), 2, "{face:?}");
        let Value::Map(first) = &slots[0] else {
            panic!("{face:?}: slot entry must be a map")
        };
        assert_eq!(
            first.get(&Value::Keyword("doc".into())),
            Some(&Value::String("The horizontal coordinate.".into())),
            "{face:?}"
        );
        let Value::Map(second) = &slots[1] else {
            panic!("{face:?}: slot entry must be a map")
        };
        assert_eq!(
            second.get(&Value::Keyword("doc".into())),
            Some(&Value::String("The vertical coordinate.".into())),
            "{face:?}"
        );
    }
}

#[test]
fn defgeneric_doc_is_the_general_contract_and_defmethod_doc_is_a_method_restriction() {
    for face in FACES {
        let ctx = context();
        run_on(
            face,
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
            doc_of(face, &ctx, "describe-it").as_deref(),
            Some("Prints anything at all."),
            "{face:?}"
        );
        let description = run_on(
            face,
            &ctx,
            "doc-describe-gf.zio",
            "(describe-symbol 'describe-it)",
        );
        assert_eq!(
            field(&description, "documentation"),
            &Value::Keyword("available".into()),
            "{face:?}"
        );
        // The method doc stays with the method: it never merges into the
        // generic function's contract.
        let Value::Vector(methods) = field(&description, "methods") else {
            panic!("{face:?}: methods must be a vector")
        };
        assert_eq!(methods.len(), 1, "{face:?}");
        let Value::Map(method) = &methods[0] else {
            panic!("{face:?}: method entry must be a map")
        };
        assert_eq!(
            method.get(&Value::Keyword("doc".into())),
            Some(&Value::String("Prints a number.".into())),
            "{face:?}"
        );
    }
}

#[test]
fn module_doc_is_the_file_header_block() {
    for face in FACES {
        let ctx = context();
        run_on(
            face,
            &ctx,
            "doc-module.zio",
            r#"
;; The demo module.
;; It exists to be documented.
(module demo-module)
(def demo-value 1)
"#,
        );
        assert_eq!(
            doc_of(face, &ctx, "demo-module").as_deref(),
            Some("The demo module.\nIt exists to be documented."),
            "{face:?}"
        );

        // File header block at byte 0 also documents the module form when the
        // module form itself carries no adjacent block.
        let ctx2 = context();
        run_on(
            face,
            &ctx2,
            "doc-module-header.zio",
            ";; Header module doc.\n\n(module header-module)\n(def v 1)\n",
        );
        assert_eq!(
            doc_of(face, &ctx2, "header-module").as_deref(),
            Some("Header module doc."),
            "{face:?}"
        );
    }
}

// ── The reader's attachment rules ────────────────────────────────

#[test]
fn a_blank_line_breaks_the_attachment_and_a_file_header_never_attaches_to_a_definition() {
    for face in FACES {
        let ctx = context();
        // The source starts at byte zero: the header block really begins the
        // file, which is what makes it the module's block.
        run_on(
            face,
            &ctx,
            "doc-rules.zio",
            ";; The file header block.\n(def header-target 1)\n\n(def separated-target 2)\n;; An adjacent block.\n(def adjacent-target 3)\n",
        );
        // The file header block is the module's documentation, never the
        // first definition's.
        assert_eq!(doc_of(face, &ctx, "header-target"), None, "{face:?}");
        // A blank source line breaks the attachment.
        assert_eq!(doc_of(face, &ctx, "separated-target"), None, "{face:?}");
        assert_eq!(
            doc_of(face, &ctx, "adjacent-target").as_deref(),
            Some("An adjacent block."),
            "{face:?}"
        );
    }
}

#[test]
fn only_double_semicolon_lines_attach_and_a_section_separator_resets_the_block() {
    for face in FACES {
        let ctx = context();
        run_on(
            face,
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
        assert_eq!(doc_of(face, &ctx, "single"), None, "{face:?}");
        assert_eq!(
            doc_of(face, &ctx, "after-separator").as_deref(),
            Some("The text below the separator."),
            "{face:?}"
        );
    }
}

// ── The accessor and its setter ──────────────────────────────────

#[test]
fn the_accessor_reads_and_the_setter_writes() {
    for face in FACES {
        let ctx = context();
        run_on(
            face,
            &ctx,
            "doc-accessor.zio",
            r#"
(def seed 0)
;; The original text.
(defun documented (x) x)
"#,
        );
        assert_eq!(
            doc_of(face, &ctx, "documented").as_deref(),
            Some("The original text."),
            "{face:?}"
        );
        assert_eq!(
            bare_doc_of(face, &ctx, "documented").as_deref(),
            Some("The original text."),
            "{face:?}"
        );
        // The setter writes the documentation of a function value (`#'`).
        run_on(
            face,
            &ctx,
            "doc-setter.zio",
            r#"
(set-documentation #'documented "A rewritten text.")
"#,
        );
        assert_eq!(
            doc_of(face, &ctx, "documented").as_deref(),
            Some("A rewritten text."),
            "{face:?}"
        );
        // A quoted symbol target works too.
        run_on(
            face,
            &ctx,
            "doc-setter-quoted.zio",
            r#"(set-documentation 'documented "A quoted rewrite.")"#,
        );
        assert_eq!(
            doc_of(face, &ctx, "documented").as_deref(),
            Some("A quoted rewrite."),
            "{face:?}"
        );
        // Arbitrary expression yielding a value with a doc slot works too.
        run_on(
            face,
            &ctx,
            "doc-setter-expr.zio",
            r#"(set-documentation (identity #'documented) "An expr rewrite.")"#,
        );
        assert_eq!(
            doc_of(face, &ctx, "documented").as_deref(),
            Some("An expr rewrite."),
            "{face:?}"
        );
        assert_eq!(
            run_on(
                face,
                &ctx,
                "doc-read-expr.zio",
                "(documentation (identity #'documented))"
            ),
            Value::String("An expr rewrite.".into()),
            "{face:?}"
        );
        // The doc belongs to the value: an alias shares it.
        run_on(face, &ctx, "doc-alias.zio", "(def alias #'documented)");
        assert_eq!(
            doc_of(face, &ctx, "alias").as_deref(),
            Some("An expr rewrite."),
            "{face:?}"
        );
        // A redefinition replaces the doc.
        run_on(
            face,
            &ctx,
            "doc-redefine.zio",
            r#"
;; The fresh text.
(defun documented (x) x)
"#,
        );
        assert_eq!(
            doc_of(face, &ctx, "documented").as_deref(),
            Some("The fresh text."),
            "{face:?}"
        );
        // Macro-generated definitions do not inherit call-site comments and
        // receive docs only via explicit `(set-documentation ...)`.
        run_on(
            face,
            &ctx,
            "doc-macro-gen.zio",
            r#"
(defmacro make-fn [name]
  `(defun ,name (x) x))
;; Call-site comment that must not leak.
(make-fn macro-no-doc)
;; Another call-site comment that must not leak.
(defmacro make-fn-doc [name doc]
  `(do
     (defun ,name (x) x)
     (set-documentation ',name ,doc)))
;; Call-site comment ignored.
(make-fn-doc macro-with-doc "Explicit macro doc.")
"#,
        );
        assert_eq!(doc_of(face, &ctx, "macro-no-doc"), None, "{face:?}");
        assert_eq!(
            doc_of(face, &ctx, "macro-with-doc").as_deref(),
            Some("Explicit macro doc."),
            "{face:?}"
        );
    }
}

#[test]
fn the_setter_writes_the_binding_doc_of_a_value_without_a_doc_slot() {
    for face in FACES {
        let ctx = context();
        run_on(face, &ctx, "doc-binding.zio", "(def counter 1)");
        assert_eq!(doc_of(face, &ctx, "counter"), None, "{face:?}");
        run_on(
            face,
            &ctx,
            "doc-binding-set.zio",
            r#"(set-documentation 'counter "A counter.")"#,
        );
        assert_eq!(
            doc_of(face, &ctx, "counter").as_deref(),
            Some("A counter."),
            "{face:?}"
        );
        // Redefining counter without a doc block clears the binding doc.
        run_on(face, &ctx, "doc-binding-redef.zio", "(def counter 2)");
        assert_eq!(doc_of(face, &ctx, "counter"), None, "{face:?}");
        // Non-slot value expression and non-string doc raise typed errors.
        assert!(
            try_run_on(
                face,
                &ctx,
                "doc-bad-target.zio",
                r#"(set-documentation 42 "bad")"#
            )
            .is_err(),
            "{face:?}: expression with no doc slot must fail"
        );
        assert!(
            try_run_on(
                face,
                &ctx,
                "doc-bad-type.zio",
                "(set-documentation 'counter 123)"
            )
            .is_err(),
            "{face:?}: non-string doc must fail"
        );
    }
}

// ── The summary convention ───────────────────────────────────────

#[test]
fn the_first_line_is_the_summary() {
    for face in FACES {
        let ctx = context();
        run_on(
            face,
            &ctx,
            "doc-summary.zio",
            r#"
(def seed 0)
;; The summary line.
;; The body continues here.
(defun summarized (x) x)
"#,
        );
        let description = run_on(
            face,
            &ctx,
            "doc-summary-read.zio",
            "(describe-symbol 'summarized)",
        );
        assert_eq!(
            field(&description, "summary"),
            &Value::String("The summary line.".into()),
            "{face:?}"
        );
    }
}

// ── Non-def forms stay in the syntax layer ───────────────────────

#[test]
fn a_non_def_form_keeps_its_doc_in_the_syntax_layer_and_never_lifts_it() {
    for face in FACES {
        let ctx = context();
        run_on(
            face,
            &ctx,
            "doc-nondef.zio",
            r#"
(def seed 0)
(def made
  ;; An anonymous function's documentation.
  (fn (x) x))
"#,
        );
        // The value carries no doc: a non-def form never lifts one.
        assert_eq!(doc_of(face, &ctx, "made"), None, "{face:?}");
    }
    // The syntax object keeps it: the reader layer can still be asked.
    let ctx = context();
    let nodes = zio_core::syntax::inspect_source(
        ctx.source_map(),
        "doc-nondef-syntax.zio",
        "(def seed 0)\n;; An anonymous function's documentation.\n(fn (x) x)\n",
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
    for face in FACES {
        let ctx = context();
        let doc = doc_of(face, &ctx, "list");
        assert!(
            doc.is_some_and(|text| text.contains("list")),
            "{face:?}: a native's registration doc is readable through the same accessor"
        );
        // The native's body format stays explicitly unknown.
        let description = run_on(
            face,
            &ctx,
            "doc-native-describe.zio",
            "(describe-symbol 'list)",
        );
        assert_eq!(field(&description, "doc-format"), &Value::Nil, "{face:?}");
    }
}

// ── Printing ─────────────────────────────────────────────────────

#[test]
fn the_printed_value_carries_no_doc_and_the_formatted_source_keeps_its_attachment() {
    let source = r#"
(def seed 0)
;; The documented function.
(defun documented (x) x)
"#;
    let formatted = zio_core::fmt::format_source(source).expect("format");
    assert!(
        formatted.contains("The documented function."),
        "the formatter keeps the comment block: {formatted}"
    );
    for face in FACES {
        let ctx = context();
        run_on(face, &ctx, "doc-print.zio", source);
        let value = ctx.env.get_fn("documented").expect("bound");
        let printed = value.to_string();
        assert!(
            !printed.contains("The documented function."),
            "{face:?}: a printed value carries no documentation: {printed}"
        );
        // The formatter keeps the comment, so the attachment survives it.
        let other = context();
        run_on(face, &other, "doc-print-formatted.zio", &formatted);
        assert_eq!(
            doc_of(face, &other, "documented").as_deref(),
            Some("The documented function."),
            "{face:?}"
        );
    }
}

// ── The artifact round trip and the strip switch ─────────────────

#[test]
fn the_wire_carries_the_doc_of_a_compiled_definition() {
    let ctx = context();
    let source = r#"
(def seed 0)
;; The compiled defn.
(defun compiled-fn (x) x)
;; The compiled defun.
(defun compiled-documented (x) x)
;; The compiled macro.
(defmacro compiled-macro [x] x)
;; The compiled def.
(def compiled-def 10)
;; The compiled defvar.
(defvar compiled-var 20)
;; The compiled class.
(defclass compiled-point nil
  (
   ;; X slot doc.
   (x :initarg :x)))
;; The compiled generic.
(defgeneric compiled-gf (thing))
;; The compiled method.
(defmethod compiled-gf ((n Integer)) n)
"#;
    // ADR-098: a module header is the FIRST form of its source unit, so
    // the module artifact compiles from its own unit.
    let module_source = ";; The compiled module.\n(module compiled-mod)\n(def inner 1)\n";
    let program = bytecode::compile_source(&ctx, "doc-wire.zio", source).expect("compile");
    let module = bytecode::compile_source(&ctx, "doc-wire-module.zio", module_source)
        .expect("module compile");
    let wire = bytecode::serialize_module(&program).expect("serialize");
    assert!(
        wire.contains("The compiled defun."),
        "the wire carries the documentation: {wire}"
    );
    let restored = bytecode::deserialize_module(&wire).expect("deserialize");
    let wire_again = bytecode::serialize_module(&restored).expect("re-serialize");
    assert!(
        wire_again.contains("The compiled defun."),
        "the documentation survives the wire round trip: {wire_again}"
    );

    // Executing the wire-restored module in a fresh context preserves every doc.
    let runtime_ctx = context();
    bytecode::execute_module(&runtime_ctx, &restored).expect("execute restored");
    // Execute the module unit too: its header registers the module with
    // the doc attached to that header block.
    let module_wire = bytecode::serialize_module(&module).expect("module wire");
    assert!(
        module_wire.contains("The compiled module."),
        "the module wire carries the module doc: {module_wire}"
    );
    let module_restored = bytecode::deserialize_module(&module_wire).expect("module restore");
    bytecode::execute_module(&runtime_ctx, &module_restored).expect("execute module restored");
    for (name, expected) in [
        ("compiled-fn", "The compiled defn."),
        ("compiled-documented", "The compiled defun."),
        ("compiled-macro", "The compiled macro."),
        ("compiled-def", "The compiled def."),
        ("compiled-var", "The compiled defvar."),
        ("compiled-point", "The compiled class."),
        ("compiled-gf", "The compiled generic."),
        ("compiled-mod", "The compiled module."),
    ] {
        assert_eq!(
            doc_of(Face::Vm, &runtime_ctx, name).as_deref(),
            Some(expected),
            "wire-restored {name}"
        );
    }

    // `--strip-doc` drops the documentation text while keeping the slots so
    // restored definitions report `:missing`, never `:unknown`.
    let stripped_wire = bytecode::serialize_module_with_strip_doc(&program).expect("strip wire");
    let stripped_restored =
        bytecode::deserialize_module(&stripped_wire).expect("deserialize strip");
    let stripped_ctx = context();
    bytecode::execute_module(&stripped_ctx, &stripped_restored).expect("execute stripped");
    for name in [
        "compiled-fn",
        "compiled-documented",
        "compiled-point",
        "compiled-gf",
    ] {
        assert_eq!(
            doc_of(Face::Vm, &stripped_ctx, name),
            None,
            "stripped {name} accessor returns nil"
        );
        let desc = run_on(
            Face::Vm,
            &stripped_ctx,
            "doc-wire-strip-describe.zio",
            &format!("(describe-symbol '{name})"),
        );
        assert_eq!(
            field(&desc, "documentation"),
            &Value::Keyword("missing".into()),
            "stripped {name} reports :missing, never :unknown"
        );
        assert_eq!(field(&desc, "doc"), &Value::Nil);
    }
}

#[test]
fn the_image_carries_the_doc_and_a_stripped_image_reports_missing() {
    let ctx = context();
    run_on(
        Face::Ast,
        &ctx,
        "doc-image.zio",
        r#"
(def seed 0)
;; The documented function.
(defun documented (x) x)
"#,
    );
    let value = ctx.env.get_fn("documented").expect("bound");
    let image =
        image::save::save_image(&ctx, std::slice::from_ref(&value), &ImageLimits::default())
            .expect("save image");
    // The image walks the whole loaded module table, so the `zio/core`
    // prelude module rides along and its stdlib functions become
    // function nodes too. The tested definition is addressed by its
    // OWN root id — the node the saved root points at — never by
    // "the first function node", which is a stdlib function.
    let node = image
        .nodes
        .iter()
        .find(|node| node.id == image.roots[0])
        .expect("root function node");
    assert_eq!(node.kind, "function");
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
    let description = run_on(
        Face::Ast,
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
        .find(|node| node.id == stripped.roots[0])
        .expect("root function node");
    assert_eq!(node.kind, "function");
    assert_eq!(node.payload["doc"].as_str(), Some(""));
    let stripped_ctx = context();
    let restored = image::restore::restore_image(&stripped_ctx, &stripped, &ImageLimits::default())
        .expect("restore stripped");
    stripped_ctx
        .env
        .set("stripped-doc".into(), restored[0].clone());
    let description = run_on(
        Face::Ast,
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
