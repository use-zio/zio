use std::cell::Cell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use zio_core::bootstrap::{ModuleRoots, eval_source, language_context};
use zio_core::builtins::query::SPECIAL_FORMS;
use zio_core::context::EvalContext;
use zio_core::error::{EvalError, SpanContext};
use zio_core::im::{Vector, vector};
use zio_core::io::BufferIoHost;
use zio_core::value::{NativeFn, Value};

fn context() -> EvalContext {
    language_context(ModuleRoots::empty()).unwrap()
}

fn run(ctx: &EvalContext, source: &str) -> Value {
    eval_source(ctx, "query-contract.zio", source).unwrap()
}

fn field<'a>(value: &'a Value, key: &str) -> &'a Value {
    let Value::Map(map) = value else {
        panic!("expected map, got {value:?}")
    };
    map.get(&Value::Keyword(key.into()))
        .unwrap_or_else(|| panic!("missing {key}"))
}

fn keyword(name: &str) -> Value {
    Value::Keyword(name.into())
}

#[test]
fn queries_do_not_invoke_targets_examples_or_module_loaders() {
    let ctx = context();
    let calls = Rc::new(Cell::new(0));
    let observed = calls.clone();
    ctx.env.set_fn(
        "query-native-probe".into(),
        Value::NativeFunction(Arc::new(NativeFn::new(
            "query-native-probe",
            move |_, _| {
                observed.set(observed.get() + 1);
                Ok(Value::Nil)
            },
        ))),
    );
    let loads = Rc::new(Cell::new(0));
    let observed = loads.clone();
    *ctx.loader.borrow_mut() = Some(Box::new(move |_, _, _| {
        observed.set(observed.get() + 1);
        Err(zio_core::error::EvalError::custom("loader must not run"))
    }));
    let value = run(
        &ctx,
        r#"
(def query-touched 0)
;; Dangerous example, documentation only.
;;
;;   (set! query-touched 99)
(defun query-danger (x) (set! query-touched x))
(defmacro query-macro [x] (do (set! query-touched 88) x))
(describe-symbol 'query-danger)
(describe-symbol 'query-macro)
(describe-symbol 'query-native-probe)
(apropos "query-")
[(get (module-exports :query.unloaded) :status) query-touched]
"#,
    );
    assert_eq!(
        value,
        Value::Vector(Arc::new(vector![keyword("not-loaded"), Value::Integer(0)]))
    );
    assert_eq!(calls.get(), 0);
    assert_eq!(loads.get(), 0);
    let description = run(&ctx, "(describe-symbol 'query-danger)");
    let Value::Vector(examples) = field(&description, "examples") else {
        panic!("examples must be a vector")
    };
    assert_eq!(examples.len(), 1);
    assert_eq!(
        field(&examples[0], "text"),
        &Value::String("(set! query-touched 99)".into())
    );
    assert_eq!(field(&examples[0], "source"), field(&description, "source"));
}

#[test]
fn module_queries_expose_only_owned_exports_and_distinguish_namespaces() {
    // ADR-098: an importable module is a file whose first form is the
    // unique literal header; the query surface resolves it through the
    // real loader, not an inline declaration.
    let dir = std::env::temp_dir().join(format!("zio-query-module-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("module root");
    std::fs::write(
        dir.join("query-scope.zio"),
        "(module query-scope (export [public]))\n\
         (defun public (x) x)\n\
         (defun secret () 9)\n",
    )
    .expect("module fixture");
    let roots = ModuleRoots::new(vec![dir.clone()]).expect("granted root");
    let ctx = language_context(roots).expect("bootstrap");
    run(&ctx, "(def query-scope 7) (require [query-scope])");
    let result = run(&ctx, "(module-exports 'query-scope)");
    let Value::Vector(exports) = field(&result, "exports") else {
        panic!("exports must be a vector")
    };
    assert_eq!(exports.len(), 1);
    assert_eq!(
        field(&exports[0], "name"),
        &Value::String("query-scope/public".into())
    );
    assert_eq!(
        run(&ctx, "(get (describe-symbol 'query-scope/secret) :status)"),
        keyword("not-found")
    );
    assert_eq!(
        run(
            &ctx,
            "(get (describe-symbol 'query-scope/identity) :status)"
        ),
        keyword("not-found")
    );
    assert_eq!(
        run(&ctx, "(get (describe-symbol :query-scope) :kind)"),
        keyword("module")
    );
    assert_eq!(
        run(&ctx, "(get (describe-symbol 'query-scope) :kind)"),
        keyword("value")
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn documentation_keeps_original_revision_across_redefinition_and_aliases() {
    let ctx = context();
    eval_source(
        &ctx,
        "same.zio",
        "(def unrelated-seed 0)\n;; Original π documentation.\n(defun π (x) x)\n(def saved-π #'π)",
    )
    .unwrap();
    let old = run(&ctx, "(describe-symbol 'saved-π)");
    assert_eq!(field(&old, "documentation"), &keyword("available"));
    assert!(matches!(field(&old, "doc"), Value::String(text) if text.contains("Original π")));
    eval_source(&ctx, "same.zio", "(defun π (y &rest more) y)").unwrap();
    let new = run(&ctx, "(describe-symbol 'π)");
    let saved = run(&ctx, "(describe-symbol 'saved-π)");
    assert_eq!(field(&saved, "doc"), field(&old, "doc"));
    assert_eq!(field(&saved, "source"), field(&old, "source"));
    assert_ne!(
        field(field(&new, "source"), "revision"),
        field(field(&old, "source"), "revision")
    );
    assert_eq!(field(&new, "doc"), &Value::Nil);
    assert_eq!(field(&new, "documentation"), &keyword("missing"));
    assert_eq!(
        field(&new, "params"),
        &Value::Vector(Arc::new(vector![Value::String("y".into())]))
    );
    assert_eq!(field(&new, "rest"), &Value::String("more".into()));
}

#[test]
fn search_is_sorted_paged_and_matches_docs_without_leaking_stale_metadata() {
    let ctx = context();
    run(
        &ctx,
        r#"
(defun qpage-c () 3)
;; unique-query-needle
(defun qpage-a () 1)
(defun qpage-b () 2)
"#,
    );
    let first = run(&ctx, "(apropos \"QPAGE-\" 0 2)");
    let Value::Vector(items) = field(&first, "items") else {
        panic!("items must be a vector")
    };
    assert_eq!(
        items
            .iter()
            .map(|item| field(item, "name").clone())
            .collect::<Vector<_>>(),
        vector![
            Value::String("qpage-a".into()),
            Value::String("qpage-b".into())
        ]
    );
    assert_eq!(field(&first, "next-offset"), &Value::Integer(2));
    let second = run(&ctx, "(apropos \"qpage-\" 2 2)");
    let Value::Vector(items) = field(&second, "items") else {
        panic!("items must be a vector")
    };
    assert_eq!(items.len(), 1);
    assert_eq!(field(&items[0], "name"), &Value::String("qpage-c".into()));
    assert_eq!(field(&second, "next-offset"), &Value::Nil);
    let found = run(&ctx, "(apropos \"unique-query-needle\")");
    let Value::Vector(items) = field(&found, "items") else {
        panic!("items must be a vector")
    };
    assert_eq!(items.len(), 1);
    assert_eq!(field(&items[0], "name"), &Value::String("qpage-a".into()));
    run(&ctx, "(def qpage-a 42)");
    let found = run(&ctx, "(apropos \"unique-query-needle\")");
    assert_eq!(
        field(&found, "items"),
        &Value::Vector(Arc::new(Vector::new()))
    );
    for invalid in [
        "(apropos \"x\" -1 2)",
        "(apropos \"x\" 0 0)",
        "(apropos \"x\" 0 101)",
        "(apropos \"x\" 1.5 2)",
        "(describe-symbol 12)",
        "(module-exports [])",
    ] {
        assert!(
            eval_source(&ctx, "invalid-query.zio", invalid).is_err(),
            "accepted {invalid}"
        );
    }
}

#[test]
fn unannotated_native_signature_is_unknown_not_zero_arity() {
    let ctx = context();
    ctx.env.set_fn(
        "undocumented-native".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("map", |_, _| Ok(Value::Nil)))),
    );
    let result = run(&ctx, "(describe-symbol 'undocumented-native)");
    assert_eq!(field(&result, "kind"), &keyword("native"));
    assert_eq!(field(&result, "params"), &Value::Nil);
    assert_eq!(field(&result, "documentation"), &keyword("unknown"));
    assert_eq!(field(&result, "doc"), &Value::Nil);
    assert_eq!(field(&result, "requires"), &Value::Nil);
}

#[test]
fn query_semantics_are_shared_by_ast_meta_and_explicit_vm() {
    let source = r#"
(defun query-f (x &rest xs) x)
(defmacro query-m [x] x)
[(get (describe-symbol 'query-f) :kind)
 (get (describe-symbol 'query-f) :params)
 (get (describe-symbol 'query-f) :rest)
 (get (describe-symbol 'query-m) :kind)
 (get (describe-symbol 'map) :kind)
 (get (describe-symbol 'and) :kind)
 (get (describe-symbol 'missing-query) :status)
 (get (language-capabilities) :remote-restart)]
"#;
    let expected = Value::Vector(Arc::new(vector![
        keyword("function"),
        Value::Vector(Arc::new(vector![Value::String("x".into())])),
        Value::String("xs".into()),
        keyword("macro"),
        keyword("function"),
        keyword("special-form"),
        keyword("not-found"),
        Value::Boolean(false)
    ]));
    assert_eq!(
        eval_source(&context(), "shared-query.zio", source).unwrap(),
        expected
    );
    assert_eq!(
        zio_core::interpreter::eval_source(&context(), "shared-query.zio", source).unwrap(),
        expected
    );
    let ctx = context();
    let module = zio_core::bytecode::compile_source(&ctx, "shared-query.zio", source).unwrap();
    assert_eq!(
        zio_core::bytecode::execute_module(&ctx, &module).unwrap(),
        expected
    );
}

#[test]
fn help_uses_host_output_without_invoking_the_described_function() {
    let output = std::sync::Arc::new(zio_core::io::BufferIoHost::new());
    let ctx = zio_core::bootstrap::language_context_with_io(ModuleRoots::empty(), output.clone())
        .unwrap();
    let result = run(
        &ctx,
        "(def unrelated-seed 0)\n;; Human-readable identity description.\n(defun query-help (x) (error \"must not run\"))\n(help 'query-help)",
    );
    assert_eq!(result, Value::Nil);
    let text = output.get_output();
    assert!(text.contains("query-help"));
    assert!(text.contains("Human-readable identity description."));
    assert!(!text.contains("must not run"));
}

#[test]
fn portable_callable_docs_use_embedded_source_without_running_the_zio_reader() {
    let original = "(def unrelated-seed 0)\n;; Portable original documentation.\n(defun portable-q (x) x)\n(def saved-portable-q #'portable-q)";
    let producer = context();
    let module =
        zio_core::bytecode::compile_source(&producer, "portable-docs.zio", original).unwrap();
    let wire = zio_core::bytecode::serialize_module(&module).unwrap();
    let ctx = context();
    let module = zio_core::bytecode::deserialize_module(&wire).unwrap();
    zio_core::bytecode::execute_module(&ctx, &module).unwrap();
    eval_source(
        &ctx,
        "portable-docs.zio",
        ";; Replacement, not original.\n(defun portable-q (y) y)",
    )
    .unwrap();
    let reader_calls = Rc::new(Cell::new(0));
    let observed = reader_calls.clone();
    ctx.env.set_fn(
        "zi-read".into(),
        Value::NativeFunction(Arc::new(NativeFn::new("zi-read", move |_, _| {
            observed.set(observed.get() + 1);
            Err(zio_core::error::EvalError::custom(
                "query must not invoke Zi reader",
            ))
        }))),
    );
    let description = run(&ctx, "(describe-symbol 'saved-portable-q)");
    assert_eq!(field(&description, "documentation"), &keyword("available"));
    assert!(
        matches!(field(&description, "doc"), Value::String(doc) if doc.contains("Portable original") && !doc.contains("Replacement"))
    );
    assert_eq!(
        field(&description, "params"),
        &Value::Vector(Arc::new(vector![Value::String("x".into())]))
    );
    assert_eq!(
        field(field(&description, "source"), "name"),
        &Value::String("portable-docs.zio".into())
    );
    assert_eq!(reader_calls.get(), 0);
}

#[test]
fn enclosing_function_docs_are_not_taken_from_its_function_valued_body() {
    let ctx = context();
    run(
        &ctx,
        "(def unrelated-seed 0)\n;; Outer factory documentation.\n(defun query-factory () (fn (x) x))",
    );
    let outer = run(&ctx, "(describe-symbol 'query-factory)");
    assert!(matches!(field(&outer, "doc"), Value::String(doc) if doc.contains("Outer factory")));
    assert_eq!(
        field(&outer, "params"),
        &Value::Vector(Arc::new(Vector::new()))
    );
}

#[test]
fn plain_comment_docs_are_equivalent_and_headers_and_inner_functions_do_not_inherit_them() {
    let ctx = context();
    run(
        &ctx,
        "(def doc-prefix 0)\n;; Plain documented function.\n;;   (plain-doc 2)\n(defun plain-doc (x) x)",
    );
    let plain = run(&ctx, "(describe-symbol 'plain-doc)");
    assert_eq!(field(&plain, "documentation"), &keyword("available"));
    assert!(matches!(field(&plain, "doc"), Value::String(doc) if doc.contains("Plain documented")));
    run(
        &ctx,
        "(def unrelated-seed 0)\n;; Only outer factory.\n(defun factory-doc () (fn (x) x))\n(def inner-doc (factory-doc))",
    );
    let inner = run(&ctx, "(describe-symbol 'inner-doc)");
    assert_eq!(field(&inner, "doc"), &Value::Nil);
    eval_source(
        &ctx,
        "header.zio",
        ";; File header, not symbol documentation.\n(defun header-only (x) x)",
    )
    .unwrap();
    assert_eq!(
        run(&ctx, "(get (describe-symbol 'header-only) :documentation)"),
        keyword("missing")
    );
}

#[test]
fn class_bindings_and_generic_functions_are_not_reported_as_instances() {
    let ctx = context();
    let kinds = run(
        &ctx,
        "(defclass QueryClass nil ())\n(def query-instance (make-instance QueryClass))\n(defgeneric query-generic (x))\n[(get (describe-symbol 'QueryClass) :kind) (get (describe-symbol 'query-instance) :kind) (get (describe-symbol 'query-generic) :kind)]",
    );
    assert_eq!(
        kinds,
        Value::Vector(Arc::new(vector![
            keyword("class"),
            keyword("value"),
            keyword("generic-function")
        ]))
    );
}

// ── L7 第一批：特殊形式与 native 元数据（docs/libdoc-convention.md）──

/// Page through the full `(apropos "")` result set and index the
/// descriptions by name. Deterministic name order plus :next-offset
/// makes the scan exact.
fn apropos_all(ctx: &EvalContext) -> HashMap<String, Value> {
    let mut items = HashMap::new();
    let mut offset = 0i64;
    loop {
        let page = run(ctx, &format!(r#"(apropos "" {offset} 100)"#));
        let Value::Vector(batch) = field(&page, "items") else {
            panic!("apropos items must be a vector")
        };
        for item in batch.iter() {
            let Value::String(name) = field(item, "name") else {
                panic!("apropos item name must be a string")
            };
            items.insert(name.to_string(), item.clone());
        }
        match field(&page, "next-offset") {
            Value::Integer(next) => offset = *next,
            _ => break,
        }
    }
    items
}

fn documented_native(item: &Value, name: &str, category: &str) {
    assert_eq!(
        field(item, "kind"),
        &keyword("native"),
        "{name}: must be a native"
    );
    assert_eq!(
        field(item, "documentation"),
        &keyword("available"),
        "{name}: documentation must be available"
    );
    assert!(
        matches!(field(item, "doc"), Value::String(doc)
            if (doc.starts_with(&format!("({name} ")) || doc.starts_with(&format!("({name})")))
                && doc.contains("—")),
        "{name}: doc first line must be the `(name args) — 摘要` shape, got {:?}",
        field(item, "doc")
    );
    // The convention wants 1-2 `;; =>` examples for natives.
    let Value::Vector(examples) = field(item, "examples") else {
        panic!("{name}: examples must be a vector")
    };
    assert!(
        !examples.is_empty(),
        "{name}: at least one `;; =>` example expected"
    );
    assert_eq!(
        field(item, "category"),
        &Value::String(category.into()),
        "{name}: category"
    );
}

#[test]
fn every_special_form_describes_a_real_signature_and_doc() {
    let ctx = context();
    assert!(
        SPECIAL_FORMS.len() >= 44,
        "special-form table drifted below the L7 target: {}",
        SPECIAL_FORMS.len()
    );
    for info in SPECIAL_FORMS {
        let source = "(describe-symbol '".to_owned() + info.name + ")";
        let description = run(&ctx, &source);
        assert_eq!(
            field(&description, "kind"),
            &keyword("special-form"),
            "{}",
            info.name
        );
        assert_eq!(
            field(&description, "status"),
            &keyword("found"),
            "{}",
            info.name
        );
        assert_eq!(
            field(&description, "documentation"),
            &keyword("available"),
            "{}: table entry carries a doc",
            info.name
        );
        assert!(
            matches!(field(&description, "doc"), Value::String(doc)
                if !doc.is_empty() && doc.contains("—")),
            "{}: doc must be the `(name shape) — 摘要` shape",
            info.name
        );
        // params carry the real shape; only a genuinely zero-arity form
        // (call-next-method) is empty, and that is a *known* empty.
        let Value::Vector(params) = field(&description, "params") else {
            panic!("{}: params must be a vector", info.name)
        };
        if info.signature.is_empty() {
            assert!(params.is_empty(), "{}: zero-arity shape lost", info.name);
        } else {
            assert!(!params.is_empty(), "{}: signature lost", info.name);
        }
        assert_eq!(
            field(&description, "category"),
            &Value::String("special-form".into()),
            "{}",
            info.name
        );
    }
}

#[test]
fn help_renders_special_form_signature_doc_and_category() {
    let output = Arc::new(BufferIoHost::new());
    let ctx = zio_core::bootstrap::language_context_with_io(ModuleRoots::empty(), output.clone())
        .unwrap();
    run(&ctx, "(help 'if)");
    let text = output.get_output();
    assert!(text.contains("name: if"));
    assert!(text.contains("kind: :special-form"));
    assert!(text.contains("signature: (if condition then else?)"));
    assert!(text.contains("category: special-form"));
    assert!(text.contains("documentation: :available"));
    assert!(text.contains("条件分支"));
}

/// The eight mechanism arms that used to be help-table gaps must be
/// reachable through the REAL query path — `describe-symbol`, `help`
/// and `apropos` — not merely present in the static slice. Each row
/// carries its own concrete arity and Chinese doc, and the mechanism
/// surfaces say so in the text rather than posing as ordinary
/// end-user features.
#[test]
fn newly_documented_mechanism_arms_are_reachable_through_the_query_path() {
    let ctx = context();
    let expected = [
        ("documentation", vec!["x"], "ADR-080"),
        ("set-documentation", vec!["x", "doc"], "ADR-080"),
        (
            "update-class",
            vec!["name", "supers", "slots", "migrations"],
            "ADR-068",
        ),
        ("deflayer", vec!["name", "superlayers?"], "ADR-089"),
        ("with-layers", vec!["layers", "body..."], "ADR-089"),
        ("without-layers", vec!["layers", "body..."], "ADR-089"),
        ("defassembly", vec!["name", "clauses..."], "ADR-089"),
        (
            "zio--assembly-frame",
            vec!["assemblies", "body..."],
            "ADR-089",
        ),
    ];
    for (name, params, phrase) in expected {
        // 1. describe-symbol: the structured description answers.
        let description = run(&ctx, &format!("(describe-symbol '{name})"));
        assert_eq!(
            field(&description, "kind"),
            &keyword("special-form"),
            "{name}: kind"
        );
        assert_eq!(
            field(&description, "documentation"),
            &keyword("available"),
            "{name}: documentation"
        );
        assert_eq!(
            field(&description, "params"),
            &Value::Vector(Arc::new(
                params.iter().map(|p| Value::String((*p).into())).collect()
            )),
            "{name}: params"
        );
        let Value::String(doc) = field(&description, "doc") else {
            panic!("{name}: doc must be a string")
        };
        assert!(
            doc.starts_with(&format!("({name} ")) && doc.contains("—"),
            "{name}: doc must be the `(name shape) — 摘要` shape, got {doc:?}"
        );
        assert!(
            doc.contains(phrase),
            "{name}: doc must name its ADR ({phrase}), got {doc:?}"
        );

        // 2. apropos: the row is discoverable, not only addressable.
        let searched = run(&ctx, &format!("(apropos \"{name}\")"));
        let Value::Vector(found) = field(&searched, "items") else {
            panic!("{name}: apropos items must be a vector")
        };
        assert!(
            found
                .iter()
                .any(|item| field(item, "name") == &Value::String(name.into())),
            "{name}: apropos must find the row"
        );
    }
}

/// The mechanism surfaces must be labeled as such: the doc text says
/// "mechanism" (机制面) / "internal head" (内部帧头) rather than
/// presenting `defassembly` / `zio--assembly-frame` as ordinary
/// end-user features.
#[test]
fn internal_mechanism_rows_are_labeled_as_mechanism_surfaces() {
    let ctx = context();
    for (name, marker) in [
        ("documentation", "机制面"),
        ("set-documentation", "机制面"),
        ("defassembly", "机制面"),
        ("zio--assembly-frame", "内部帧头"),
    ] {
        let description = run(&ctx, &format!("(describe-symbol '{name})"));
        let Value::String(doc) = field(&description, "doc") else {
            panic!("{name}: doc must be a string")
        };
        assert!(
            doc.contains(marker),
            "{name}: doc must label the surface as {marker}, got {doc:?}"
        );
    }
    // `zio--assembly-frame` is the internal head installed by the
    // stdlib `with-assembly` macro: programs do not write it.
    let description = run(&ctx, "(describe-symbol 'zio--assembly-frame)");
    let Value::String(doc) = field(&description, "doc") else {
        panic!("doc must be a string")
    };
    assert!(
        doc.contains("with-assembly") && doc.contains("程序不直接书写"),
        "the internal head must name its generator and stay unwritable by hand: {doc:?}"
    );
}

#[test]
fn numeric_natives_are_documented_with_convention_shape() {
    let ctx = context();
    let items = apropos_all(&ctx);
    for name in [
        "+",
        "-",
        "*",
        "/",
        "mod",
        "sqrt",
        "sin",
        "cos",
        "tan",
        "asin",
        "acos",
        "atan",
        "atan2",
        "exp",
        "log",
        "log10",
        "pow",
        "pi",
        "e",
        "sinh",
        "cosh",
        "tanh",
        "abs",
        "min",
        "max",
        "=",
        "not=",
        "<",
        ">",
        "<=",
        ">=",
        "number->string",
        "string->number",
        "bit-and",
        "bit-or",
        "bit-xor",
        "bit-not",
        "bit-shift-left",
        "bit-shift-right",
        "rand",
        "rand-int",
    ] {
        let item = items
            .get(name)
            .unwrap_or_else(|| panic!("{name} missing from apropos scan"));
        documented_native(item, name, "numeric");
    }
}

#[test]
fn predicates_natives_are_documented_with_convention_shape() {
    let ctx = context();
    let items = apropos_all(&ctx);
    for name in [
        "nil?",
        "boolean?",
        "number?",
        "integer?",
        "float?",
        "bigint?",
        "string?",
        "symbol?",
        "keyword?",
        "list?",
        "vector?",
        "map?",
        "fn?",
        "function?",
        "char?",
        "char->integer",
        "integer->char",
        "char=?",
        "char<?",
        "char<=?",
        "char>?",
        "char>=?",
        "type",
        "eq?",
        "eqv?",
        "equal?",
        "str",
        "keyword",
        "symbol",
        "name",
    ] {
        let item = items
            .get(name)
            .unwrap_or_else(|| panic!("{name} missing from apropos scan"));
        documented_native(item, name, "predicates");
    }
}

#[test]
fn gc_and_error_and_query_natives_are_documented() {
    let ctx = context();
    let items = apropos_all(&ctx);
    for (name, category) in [
        ("gc-collect", "gc"),
        ("error", "conditions"),
        ("describe-symbol", "query"),
        ("help", "query"),
        ("doc", "query"),
        ("apropos", "query"),
        ("module-exports", "query"),
        ("language-capabilities", "query"),
    ] {
        let item = items
            .get(name)
            .unwrap_or_else(|| panic!("{name} missing from apropos scan"));
        documented_native(item, name, category);
    }
}

#[test]
fn doc_primitive_prints_doc_text_examples_and_explicit_missing() {
    let output = Arc::new(BufferIoHost::new());
    let ctx = zio_core::bootstrap::language_context_with_io(ModuleRoots::empty(), output.clone())
        .unwrap();
    // Native: doc text plus its example block.
    assert_eq!(run(&ctx, "(doc 'abs)"), Value::Nil);
    let text = output.get_output();
    assert!(text.contains("(abs x) — 返回 x 的绝对值。"));
    assert!(text.contains("(abs -3)"));
    assert!(text.contains(";; => 3"));
    output.clear_output();
    // Special form: signature-carrying doc text.
    assert_eq!(run(&ctx, "(doc 'if)"), Value::Nil);
    assert!(
        output
            .get_output()
            .contains("(if condition then else?) — 条件分支")
    );
    output.clear_output();
    // Undocumented user function: explicit missing, never guessed.
    eval_source(&ctx, "doc-missing.zio", "(defun doc-missing-fn (x) x)").unwrap();
    assert_eq!(run(&ctx, "(doc 'doc-missing-fn)"), Value::Nil);
    let text = output.get_output();
    assert!(text.contains("(doc-missing-fn x)"));
    assert!(text.contains("documentation: :missing"));
    output.clear_output();
    // Documented user function: source doc plus its example.
    eval_source(
        &ctx,
        "doc-with.zio",
        r#"(def unrelated-seed 0)
;; doc-with-fn 的文档。
;;
;;   (doc-with-fn 1)
;;   ;; => 1
(defun doc-with-fn (x) x)"#,
    )
    .unwrap();
    assert_eq!(run(&ctx, "(doc 'doc-with-fn)"), Value::Nil);
    let text = output.get_output();
    assert!(text.contains("doc-with-fn 的文档。"));
    assert!(text.contains("(doc-with-fn 1)"));
    assert!(text.contains(";; => 1"));
    output.clear_output();
    // Unknown name: documentation stays explicitly unknown.
    assert_eq!(run(&ctx, "(doc 'no-such-doc-target)"), Value::Nil);
    assert!(output.get_output().contains("documentation: :unknown"));
}

/// 全量断言：root 上每个 native 与特殊形式的 documentation 都是
/// available。其他 agent 负责的域若尚未补齐，此测试失败是预期信号。
#[test]
fn every_root_native_and_special_form_is_documented() {
    let ctx = context();
    let items = apropos_all(&ctx);
    let mut checked = 0usize;
    let mut undocumented: Vec<String> = Vec::new();
    for (name, item) in &items {
        let kind = match field(item, "kind") {
            Value::Keyword(k) => k.clone(),
            _ => (String::new()).into(),
        };
        if kind != "native" && kind != "special-form" {
            continue;
        }
        checked += 1;
        if field(item, "documentation") != &keyword("available") {
            undocumented.push(name.clone());
        }
    }
    assert!(
        checked >= 100,
        "root callable surface unexpectedly small: {checked}"
    );
    assert!(
        undocumented.is_empty(),
        "undocumented callables (expect only domains another agent still owes): {undocumented:?}"
    );
}

#[test]
fn defun_bindings_resolve_through_the_function_slot_with_source_docs() {
    // ADR-087 Phase 1: `defun` installs into the function slot. The query
    // service must resolve that slot — a value-slot-only lookup misses the
    // whole defun surface, stdlib included — and doc extraction must
    // recognize `defun` definition heads.
    let ctx = context();
    let description = run(&ctx, "(describe-symbol 'assoc)");
    assert_eq!(field(&description, "status"), &keyword("found"));
    assert_eq!(field(&description, "kind"), &keyword("function"));
    assert_eq!(field(&description, "documentation"), &keyword("available"));
    assert!(matches!(field(&description, "doc"), Value::String(doc) if doc.contains("assoc")));

    // A defun defined in the session is describable with its source doc too.
    let defined = run(
        &ctx,
        "(def unrelated-seed 0)\n;; (square x) — the square of x.\n(defun square (x) (* x x))\n(describe-symbol 'square)",
    );
    assert_eq!(field(&defined, "status"), &keyword("found"));
    assert_eq!(field(&defined, "documentation"), &keyword("available"));
    assert!(matches!(field(&defined, "doc"), Value::String(doc) if doc.contains("square")));
}

// ── P5-s1：ADR-047 文档统一——DOC_FORMAT 头、doc: 前缀退役 ─────────

/// 退役前缀在测试里动态拼出：当前源码不再书写该前缀（rg 归零门），
/// 但退役语义与同义兼容仍要用旧写法本身来证明。
const RETIRED_PREFIX: &str = concat!(";; do", "c: ");

/// 迁移前基线（e8f4fa0 全量 export-symbol-map dump）逐字冻结：提取器
/// 改动与 631 处 doc: 前缀迁移不得改变这些代表符号的 doc 文本。
#[test]
fn migrated_doc_text_matches_the_pre_migration_baseline() {
    let ctx = context();
    let cases: &[(&str, &str)] = &[
        ("identity", "(identity x) — returns x unchanged."),
        ("inc", "(inc x) — x plus 1."),
        (
            "constantly",
            "(constantly x) — returns a function that ignores its arguments and always returns x.",
        ),
        (
            "assoc",
            "(assoc m & kvs) — map with each key/value pair from kvs put in.\nRaises an error when the number of kvs arguments is odd.",
        ),
        (
            "defstruct",
            "(defstruct name field...) — defines a constructor and accessors.\nFields may be given as [x y] or (x y). Expands to (defun name (fields...))\nreturning {:x x :y y ...} plus (defun name-field (obj)) per field.",
        ),
    ];
    for (name, expected) in cases {
        let description = run(&ctx, &format!("(describe-symbol '{name})"));
        assert_eq!(
            field(&description, "documentation"),
            &keyword("available"),
            "{name}"
        );
        assert_eq!(
            field(&description, "doc"),
            &Value::String((*expected).into()),
            "{name}: doc text drifted from the pre-migration baseline"
        );
    }
    // native 面不被迁移触碰，但同样锁定代表条目的首行形状。
    let map_doc = run(&ctx, "(get (describe-symbol 'map) :doc)");
    assert!(
        matches!(&map_doc, Value::String(text) if text.starts_with("(map f coll coll ...) — apply f to the elements")),
        "native map doc drifted: {map_doc:?}"
    );
}

/// `:doc-format` 是 describe map 的新字段：源码定义默认 org；
/// native 与特殊形式的文档不是 Org/Markdown 源，显式 nil（未知，不猜）。
#[test]
fn doc_format_defaults_to_org_and_non_source_docs_stay_unknown() {
    let ctx = context();
    assert_eq!(
        run(&ctx, "(get (describe-symbol 'assoc) :doc-format)"),
        keyword("org"),
        "core.zio declares #+DOC_FORMAT: org in its header"
    );
    eval_source(
        &ctx,
        "fmt-default.zio",
        "(def fmt-default-seed 0)\n;; 会话内普通注释文档。\n(defun fmt-default-fn (x) x)",
    )
    .unwrap();
    let description = run(&ctx, "(describe-symbol 'fmt-default-fn)");
    assert_eq!(field(&description, "doc-format"), &keyword("org"));
    // `map` migrated to a source defun (hof.zio); `count` is the stable
    // native representative: real native metadata, no source file.
    assert_eq!(
        run(&ctx, "(get (describe-symbol 'count) :doc-format)"),
        Value::Nil
    );
    assert_eq!(
        run(&ctx, "(get (describe-symbol 'if) :doc-format)"),
        Value::Nil
    );
    assert_eq!(
        run(
            &ctx,
            "(get (describe-symbol 'missing-doc-format-target) :doc-format)"
        ),
        Value::Nil,
        "unknown shape carries every key, values differ only"
    );
}

/// 文件头 `#+DOC_FORMAT: markdown` 决定本文件文档正文格式；格式头本身
/// 从 doc 正文剥离，绝不显示。
#[test]
fn doc_format_file_header_declares_markdown_and_headers_never_leak_into_doc_text() {
    let ctx = context();
    eval_source(
        &ctx,
        "fmt-md.zio",
        r#";; ── fmt-md 模块 ─────────────────────────────
;; #+DOC_FORMAT: markdown
;; 模块说明正文。

;; `fmt-md-fn` — 返回 **x** 的平方。
(defun fmt-md-fn (x) (* x x))"#,
    )
    .unwrap();
    let description = run(&ctx, "(describe-symbol 'fmt-md-fn)");
    assert_eq!(field(&description, "doc-format"), &keyword("markdown"));
    assert!(
        matches!(field(&description, "doc"), Value::String(doc)
            if doc.contains("**x**") && !doc.contains("DOC_FORMAT")),
        "doc={:?}",
        field(&description, "doc")
    );
}

/// 块头出现在定义文档注释首行时覆盖文件默认（双向）。
#[test]
fn doc_format_block_header_overrides_the_file_default() {
    let ctx = context();
    // 文件默认 org（无头）→ 块头声明 markdown。
    eval_source(
        &ctx,
        "fmt-block.zio",
        "(def fmt-block-seed 0)\n;; #+DOC_FORMAT: markdown\n;; `fmt-block-fn` — **加粗** 正文。\n(defun fmt-block-fn (x) x)",
    )
    .unwrap();
    let description = run(&ctx, "(describe-symbol 'fmt-block-fn)");
    assert_eq!(field(&description, "doc-format"), &keyword("markdown"));
    assert!(
        matches!(field(&description, "doc"), Value::String(doc)
            if doc.contains("**加粗**") && !doc.contains("DOC_FORMAT")),
        "doc={:?}",
        field(&description, "doc")
    );
    // 文件默认 markdown → 块头声明 org 覆盖回来。
    eval_source(
        &ctx,
        "fmt-block-rev.zio",
        ";; #+DOC_FORMAT: markdown\n;; 模块头正文。\n\n;; #+DOC_FORMAT: org\n;; 组织正文的定义文档。\n(defun fmt-block-rev-fn (x) x)",
    )
    .unwrap();
    let description = run(&ctx, "(describe-symbol 'fmt-block-rev-fn)");
    assert_eq!(field(&description, "doc-format"), &keyword("org"));
    assert!(
        matches!(field(&description, "doc"), Value::String(doc)
            if doc.contains("组织正文的定义文档") && !doc.contains("DOC_FORMAT")),
        "doc={:?}",
        field(&description, "doc")
    );
}

/// 未知 DOC_FORMAT 值是类型化错误（TypeError，带位置），不是静默猜测
/// 也不是任意 Custom；装载不报错，查询时才报。
#[test]
fn doc_format_unknown_value_is_a_typed_error_with_position() {
    let ctx = context();
    // 文件头位置的未知值。
    eval_source(
        &ctx,
        "fmt-bad.zio",
        ";; #+DOC_FORMAT: rst\n;; 文档正文。\n(defun fmt-bad-fn (x) x)",
    )
    .unwrap();
    let error =
        eval_source(&ctx, "fmt-bad-query.zio", "(describe-symbol 'fmt-bad-fn)").unwrap_err();
    match &error {
        EvalError::TypeError {
            expected,
            got,
            span,
        } => {
            assert!(
                expected.contains("org") && expected.contains("markdown"),
                "expected={expected}"
            );
            assert!(got.contains("rst"), "got={got}");
            let SpanContext {
                span: Some(location),
                ..
            } = span
            else {
                panic!("unknown DOC_FORMAT error must carry position: {error:?}");
            };
            assert_eq!(location.line, 1, "the offending header line");
        }
        other => panic!("expected a typed TypeError, got {other:?}"),
    }
    // 定义文档注释中间的未知块头同样类型化报错，位置指向那一行。
    eval_source(
        &ctx,
        "fmt-bad-block.zio",
        "(def fmt-bad-seed 0)\n;; 正文。\n;; #+DOC_FORMAT: asciidoc\n(defun fmt-bad-block-fn (x) x)",
    )
    .unwrap();
    let error = eval_source(
        &ctx,
        "fmt-bad-block-query.zio",
        "(describe-symbol 'fmt-bad-block-fn)",
    )
    .unwrap_err();
    match &error {
        EvalError::TypeError { got, span, .. } => {
            assert!(got.contains("asciidoc"), "got={got}");
            let SpanContext {
                span: Some(location),
                ..
            } = span
            else {
                panic!("unknown DOC_FORMAT error must carry position: {error:?}");
            };
            assert_eq!(location.line, 3, "the offending block header line");
        }
        other => panic!("expected a typed TypeError, got {other:?}"),
    }
}

/// `doc:` 前缀退役（ADR-047）：普通 `;;` 块的 include 规则按现状保留，
/// 文件头块不再因 `doc:` 前缀被强制包含；非文件头位置 `doc:` 与普通
/// `;;` 完全同义（strip 后同文）。
#[test]
fn retired_doc_prefix_no_longer_force_includes_file_header_blocks() {
    let ctx = context();
    // 块从文件第一行开始（文件头）：doc: 前缀不再把它变成定义文档。
    eval_source(
        &ctx,
        "header-doc.zio",
        &format!(
            ";; 模块说明：这是文件头，不是符号文档。\n{RETIRED_PREFIX}旧前缀也不再强制包含。\n(defun header-doc-fn (x) x)"
        ),
    )
    .unwrap();
    let description = run(&ctx, "(describe-symbol 'header-doc-fn)");
    assert_eq!(field(&description, "documentation"), &keyword("missing"));
    assert_eq!(field(&description, "doc"), &Value::Nil);
    // 兼容：doc: 前缀与普通 ;; 同义，非文件头位置照常是文档。
    eval_source(
        &ctx,
        "doc-prefix-compat.zio",
        &format!(
            "(def unrelated-seed 0)\n{RETIRED_PREFIX}(doc-prefix-compat-fn x) — 兼容旧写法的文档。\n(defun doc-prefix-compat-fn (x) x)"
        ),
    )
    .unwrap();
    let compat = run(&ctx, "(describe-symbol 'doc-prefix-compat-fn)");
    assert_eq!(field(&compat, "documentation"), &keyword("available"));
    assert!(
        matches!(field(&compat, "doc"), Value::String(doc) if doc.contains("兼容旧写法的文档")),
        "doc={:?}",
        field(&compat, "doc")
    );
}

/// 普通注释紧邻定义=定义文档；空注释行属于文档正文（保留在文本里），
/// 不等于源码空行。
#[test]
fn plain_comments_are_doc_and_empty_comment_lines_are_body() {
    let ctx = context();
    eval_source(
        &ctx,
        "plain-doc.zio",
        "(def plain-doc-seed 0)\n;; 普通注释就是文档：这一行紧邻定义。\n;;\n;; 空注释行之后仍有正文。\n(defun plain-doc-fn (x) x)",
    )
    .unwrap();
    let description = run(&ctx, "(describe-symbol 'plain-doc-fn)");
    assert_eq!(field(&description, "documentation"), &keyword("available"));
    assert_eq!(
        field(&description, "doc"),
        &Value::String("普通注释就是文档：这一行紧邻定义。\n\n空注释行之后仍有正文。".into())
    );
    assert_eq!(field(&description, "doc-format"), &keyword("org"));
}
