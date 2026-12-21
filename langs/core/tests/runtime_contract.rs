//! T00 runtime contract: the shared assembly and numeric semantics that
//! Zio itself and every embedder depend on.
//!
//! Every check here is a consumer-visible failure: a value the program
//! must print, or an error it must refuse. Nothing compares source text.

use std::path::PathBuf;
use std::sync::Arc;

use zio_core::bootstrap::{ModuleRoots, eval_source, language_context};
use zio_core::context::EvalRuntime;
use zio_core::error::EvalError;
use zio_core::value::Value;
use zio_core::{CapabilitySet, Session, SessionDefaults};

// ── numeric comparison ────────────────────────────────────────────

fn run(src: &str) -> Result<Value, EvalError> {
    let ctx = language_context(ModuleRoots::empty()).expect("bootstrap");
    eval_source(&ctx, "probe", src)
}

/// The VM face — the compiler path the CLI runs. The threading macros
/// expand on both faces, and the two expanders are separate code.
fn vm_run(src: &str) -> Result<Value, EvalError> {
    let session = Session::new(CapabilitySet::empty(), SessionDefaults::default());
    let result = session.eval("probe", src);
    match result.error {
        Some(error) => Err(error),
        None => Ok(result.value.expect("VM evaluation must produce a value")),
    }
}

#[test]
fn mixed_number_comparison_keeps_integers_exact() {
    // The three fixed results. `9007199254740993 > 9007199254740992.0`
    // fails when every i64 is widened to f64 first: both sides then read
    // as 9007199254740992.0.
    for (src, expected) in [
        ("(< 1.5 2.0)", "true"),
        ("(> 9007199254740993 9007199254740992.0)", "true"),
        ("(= (+ 1 2) 3)", "true"),
    ] {
        let value = run(src).unwrap_or_else(|e| panic!("{src} failed: {e}"));
        assert_eq!(value.to_string(), expected, "{src} produced {value}");
    }
}

#[test]
fn integer_comparison_stays_integral() {
    for (src, expected) in [
        ("(< 9007199254740993 9007199254740994)", "true"),
        ("(>= -1 0)", "false"),
        ("(<= 2.5 2.5)", "true"),
        ("(< 1 1.0)", "false"),
        ("(> 9007199254740993 9007199254740993.0)", "true"),
        ("(< -9007199254740993 -9007199254740992.0)", "true"),
    ] {
        let value = run(src).unwrap_or_else(|e| panic!("{src} failed: {e}"));
        assert_eq!(value.to_string(), expected, "{src} produced {value}");
    }
}

#[test]
fn mixed_ordering_respects_operand_direction_and_integer_boundaries() {
    use std::cmp::Ordering::{Equal, Greater, Less};

    for (float, integer, order) in [
        ("0.95", "0", Greater),
        ("-1.5", "-1", Less),
        ("-1.5", "-2", Greater),
        ("2.0", "2", Equal),
        ("9007199254740992.0", "9007199254740993", Less),
        ("9223372036854775808.0", "9223372036854775807", Greater),
        ("-9223372036854775808.0", "-9223372036854775808", Equal),
        ("-9223372036854777856.0", "-9223372036854775808", Less),
    ] {
        for (op, expected, reverse_expected) in [
            ("<", order == Less, order == Greater),
            (">", order == Greater, order == Less),
            ("<=", order != Greater, order != Less),
            (">=", order != Less, order != Greater),
        ] {
            for (left, right, expected) in [
                (float, integer, expected),
                (integer, float, reverse_expected),
            ] {
                let source = format!("({op} {left} {right})");
                assert_eq!(run(&source).unwrap(), Value::Boolean(expected), "{source}");
            }
        }
    }
}

#[test]
fn float_ordering_rejects_non_finite_operands() {
    // `(/ 0.0)` is unary float division, so this is a real infinity.
    let err = run("(< (/ 0.0) 1.0)").expect_err("infinity must not order");
    assert!(
        err.to_string().contains("finite number"),
        "unexpected error: {err}"
    );
}

#[test]
fn non_numeric_ordering_is_a_type_error() {
    let err = run("(< \"a\" \"b\")").expect_err("strings are not ordered");
    assert!(
        err.to_string().contains("type error"),
        "unexpected error: {err}"
    );
}

#[test]
fn integer_division_contract_is_exact() {
    // ADR-053: division is EXACT — 7/2 stays the rational 7/2, and an
    // exact quotient falls back to the integer.
    assert_eq!(run("(/ 7 2)").unwrap().to_string(), "7/2");
    assert_eq!(run("(/ 6 3)").unwrap().to_string(), "2");
    assert_eq!(run("(/ 1)").unwrap().to_string(), "1");
    let err = run("(/ 1 0)").expect_err("integer division by zero");
    assert!(
        err.to_string().contains("division by zero"),
        "unexpected: {err}"
    );
}

// ── scalar sqrt ───────────────────────────────────────────────────

#[test]
fn sqrt_is_a_scalar_primitive() {
    assert_eq!(run("(sqrt 4.0)").unwrap().to_string(), "2.0");
    assert_eq!(run("(sqrt 9)").unwrap().to_string(), "3.0");
    assert_eq!(run("(sqrt 0)").unwrap().to_string(), "0.0");

    // ADR-053: a negative real is a COMPLEX result now — the old
    // non-negative refusal is retired. A non-real argument and an
    // infinite one stay refused.
    assert_eq!(run("(sqrt -1)").unwrap().to_string(), "#c(0 1)");
    assert_eq!(run("(sqrt -1.0)").unwrap().to_string(), "#c(0.0 1.0)");
    for src in ["(sqrt (/ 0.0))", "(sqrt \"4\")"] {
        let err = run(src).expect_err(&format!("{src} must be rejected"));
        assert!(
            !err.to_string().is_empty(),
            "{src} rejected with an empty error"
        );
    }
    let err = run("(sqrt 1 2)").expect_err("sqrt takes one argument");
    assert!(
        err.to_string().contains("argument count"),
        "unexpected: {err}"
    );
}

fn float_part(value: &Value) -> f64 {
    match value {
        Value::Float(f) => *f,
        other => panic!("expected a float part, got {other}"),
    }
}

#[test]
fn complex_sqrt_keeps_the_non_negative_real_part() {
    // Smith's algorithm on the x < 0 branch divides |y| by 2w: using y
    // there returns the root of the conjugate whenever the imaginary part
    // is negative, and Re(sqrt z) >= 0 is a C99/cmath invariant the spec
    // pins (R-NUM-11).
    let value = run("(sqrt #c(-1 -2))").expect("complex sqrt");
    let Value::Complex(parts) = &value else {
        panic!("expected a complex result, got {value}");
    };
    let re = float_part(&parts.0);
    let im = float_part(&parts.1);
    assert!((re - 0.786_151_377_757_423_3).abs() < 1e-12, "re = {re}");
    assert!((im + 1.272_019_649_514_069).abs() < 1e-12, "im = {im}");
    assert!(re > 0.0, "Re(sqrt(-1-2i)) must stay positive, got {re}");

    // The conjugate argument mirrors only the imaginary sign.
    let value = run("(sqrt #c(-1 2))").expect("conjugate complex sqrt");
    let Value::Complex(parts) = &value else {
        panic!("expected a complex result, got {value}");
    };
    assert!((float_part(&parts.0) - 0.786_151_377_757_423_3).abs() < 1e-12);
    assert!((float_part(&parts.1) - 1.272_019_649_514_069).abs() < 1e-12);

    // Exact tower cases keep their exactness and still pick Re >= 0.
    assert_eq!(run("(sqrt -1)").unwrap().to_string(), "#c(0 1)");
}

// ── assembly ──────────────────────────────────────────────────────

#[test]
fn bootstrap_installs_the_core_standard_library() {
    let ctx = language_context(ModuleRoots::empty()).expect("bootstrap");
    assert_eq!(
        eval_source(&ctx, "probe", "(inc 41)").unwrap().to_string(),
        "42"
    );
    assert_eq!(
        eval_source(&ctx, "probe", "(count (take 2 [1 2 3]))")
            .unwrap()
            .to_string(),
        "2"
    );
}

#[test]
fn stdlib_assembly_failure_is_an_error_not_a_warning() {
    let ctx = language_context(ModuleRoots::empty()).expect("bootstrap");
    let err = zio_core::bootstrap::bootstrap_source(&ctx, "broken.zio", "(defun")
        .expect_err("a half-parsed stdlib must fail the bootstrap");
    assert!(
        err.to_string().contains("broken.zio"),
        "error must name the source: {err}"
    );
}

#[test]
fn eval_source_reports_the_failing_line() {
    let ctx = language_context(ModuleRoots::empty()).expect("bootstrap");
    let err = eval_source(&ctx, "lines.zio", "(println \"ok\")\n(undefined-name)")
        .expect_err("undefined symbol must fail");
    let span = expect_span(&err);
    assert_eq!(span.line, 2, "unexpected location in {err}");
}

struct Fixture {
    dir: PathBuf,
}

impl Fixture {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("zio_runtime_{}_{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create fixture dir");
        Fixture { dir }
    }

    fn write(&self, rel: &str, body: &str) -> PathBuf {
        let path = self.dir.join(rel);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("create parent dir");
        }
        std::fs::write(&path, body).expect("write fixture file");
        path
    }

    fn roots(&self) -> ModuleRoots {
        ModuleRoots::new(vec![self.dir.clone()]).expect("granted roots")
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[test]
fn nested_require_shares_source_registration() {
    let fx = Fixture::new("nested");
    fx.write(
        "outer.zio",
        "(module outer (require [inner :refer [double]]) (export [twice]))\n(defun twice (x) (double x))\n",
    );
    fx.write(
        "inner.zio",
        "(module inner (export [double]))\n(defun double (x) (* 2 x))\n",
    );

    let ctx = language_context(fx.roots()).expect("bootstrap");
    let value = eval_source(&ctx, "script.zio", "(require [outer])\n(outer/twice 21)")
        .expect("outer must load");
    assert_eq!(value.to_string(), "42");

    // The required module's body lives in the context's own SourceMap:
    // a runtime error inside it names the module file, not the script.
    fx.write(
        "boom.zio",
        "(module boom (export [fail]))\n(defun fail () (undefined-name))\n",
    );
    let err = eval_source(&ctx, "script.zio", "(require [boom])\n(boom/fail)")
        .expect_err("undefined symbol inside module must fail");
    let span = expect_span(&err);
    assert_eq!(span.line, 2, "error must point at the module body");
    // The resolver registers the canonical path (ModuleRoots::new
    // canonicalizes the roots it is given). macOS symlinks /var into
    // /private/var, so the expectation is canonicalized too rather than
    // assumed to be the raw tempdir spelling.
    let canonical_fixture = fx.dir.canonicalize().expect("canonical fixture dir");
    assert_eq!(
        ctx.source_map().source_name(span.source_id),
        canonical_fixture
            .join("boom.zio")
            .to_string_lossy()
            .into_owned(),
        "error must be registered under the module's own source"
    );
}

#[test]
fn required_module_loads_sibling_source() {
    let fx = Fixture::new("sibling_load");
    fx.write(
        "nested/api.zio",
        "(module nested/api (require [nested/helper :refer [double]]) (export [answer]))\n\
         (defun answer () (double 21))\n",
    );
    fx.write(
        "nested/helper.zio",
        "(module nested/helper (export [double]))\n(defun double (x) (* 2 x))\n",
    );

    let ctx = language_context(fx.roots()).expect("bootstrap");
    let value = eval_source(
        &ctx,
        "script.zio",
        "(require [nested/api])\n(nested/api/answer)",
    )
    .expect("required module must be able to load a sibling");
    assert_eq!(value.to_string(), "42");
}

#[test]
fn loaded_source_loads_its_own_sibling_before_cwd() {
    // A loaded file's own `(load "sibling.zio")` resolves against the
    // loaded file's directory first, not the process working directory.
    // This is what makes a loaded numeric.zio's sibling vector.zio work
    // from the repo root (P03 pack layout is the same shape). The CWD
    // stays as the fallback for paths the source directory does not
    // satisfy.
    let fx = Fixture::new("load_sibling");
    fx.write(
        "pkgdir/numeric.zio",
        "(load \"vector.zio\")\n(defun numa-sum (xs) (apply #'+ xs))\n",
    );
    fx.write("pkgdir/vector.zio", "(def vector--tag \"sibling\")\n");

    // A distinct marker in the CWD: if resolution fell back to the CWD
    // first, this vector.zio would win and the tag would read "cwd".
    let cwd_marker = fx.dir.join("cwd_marker.zio");
    std::fs::write(&cwd_marker, "(def vector--tag \"cwd\")\n").expect("write cwd marker");

    let ctx = language_context(fx.roots()).expect("bootstrap");
    let prev = std::env::current_dir().expect("current dir");
    std::env::set_current_dir(&fx.dir).expect("enter fixture cwd");
    let value = eval_source(
        &ctx,
        "script.zio",
        "(load \"pkgdir/numeric.zio\")\nvector--tag",
    );
    let _ = std::env::set_current_dir(prev); // restore even on failure
    let value = value.expect("loaded file must load its own sibling");
    assert_eq!(
        value.to_string(),
        "\"sibling\"",
        "sibling must resolve against the loaded file's dir, not the CWD"
    );
}

fn expect_span(err: &EvalError) -> zio_core::span::Span {
    let ctx = match err {
        EvalError::SymbolNotFound(_, c)
        | EvalError::NotAFunction { span: c, .. }
        | EvalError::TypeError { span: c, .. }
        | EvalError::InvalidForm(_, c)
        | EvalError::MacroError(_, c)
        | EvalError::Custom(_, c) => c,
        other => panic!("expected a located error, got {other}"),
    };
    ctx.span.expect("error must carry a source location")
}

#[cfg(unix)]
#[test]
fn granted_roots_reject_a_module_escaping_them() {
    let fx = Fixture::new("escape");
    fx.write(
        "allowed/ok.zio",
        "(module allowed/ok (export [one]))\n(defun one () 1)\n",
    );
    // The target lives OUTSIDE the granted root: the symlink is the only
    // route to it, so only the canonicalized-roots check can refuse the
    // load. Its header names the module it is loaded as, so the refusal
    // cannot come from the path-identity check instead.
    let outside = std::env::temp_dir().join(format!("zio_runtime_{}_outside", std::process::id()));
    let _ = std::fs::remove_dir_all(&outside);
    std::fs::create_dir_all(&outside).expect("outside dir");
    std::fs::write(
        outside.join("secret.zio"),
        "(module leak (export [leak]))\n(defun leak () :secret)\n",
    )
    .expect("outside module");
    std::os::unix::fs::symlink(outside.join("secret.zio"), fx.dir.join("leak.zio"))
        .expect("symlink escape fixture");

    let ctx = language_context(fx.roots()).expect("bootstrap");
    let err = eval_source(&ctx, "script.zio", "(require [leak])")
        .expect_err("a symlink out of the granted roots must be refused");
    assert!(
        err.to_string().contains("granted roots"),
        "unexpected error: {err}"
    );
    let _ = std::fs::remove_dir_all(&outside);
}

#[test]
fn ungranted_module_is_not_found() {
    let fx = Fixture::new("ungranted");
    fx.write(
        "allowed/kept.zio",
        "(module allowed/kept (export [one]))\n(defun one () 1)\n",
    );
    let empty = Fixture::new("empty_roots");

    let ctx = language_context(empty.roots()).expect("bootstrap");
    let err = eval_source(&ctx, "script.zio", "(require [kept])")
        .expect_err("a module outside every granted root must be refused");
    assert!(
        err.to_string().contains("module not found"),
        "unexpected error: {err}"
    );
    let _ = fx;
}

// ── source-preserving syntax bridge ───────────────────────────────

#[test]
fn syntax_bridge_round_trips_spans_and_origins() {
    use zio_core::sexp::Sexp;
    use zio_core::syntax::{Origin, SyntaxNode};

    let sm = Arc::new(zio_core::span::SourceMap::new());
    let id = sm.register("prog.zio".into(), "(defun f (x) (g x))".into());
    let span = zio_core::span::Span::new(
        id,
        zio_core::span::BytePos(0),
        zio_core::span::BytePos(17),
        1,
        1,
    );
    let form = Sexp::List(
        im::Vector::from(vec![
            Sexp::Symbol("defun".into(), Some(span)),
            Sexp::Symbol("f".into(), Some(span)),
            Sexp::List(
                im::Vector::from(vec![Sexp::Symbol("x".into(), Some(span))]),
                Some(span),
            ),
            Sexp::List(
                im::Vector::from(vec![
                    Sexp::Symbol("g".into(), Some(span)),
                    Sexp::Symbol("x".into(), Some(span)),
                ]),
                Some(span),
            ),
        ]),
        Some(span),
    );

    let node = SyntaxNode::from_sexp(&form);
    let tagged = node.to_value();
    let back = SyntaxNode::from_value(&tagged).expect("tagged map must convert back");
    assert_eq!(
        back.to_sexp().unwrap(),
        form,
        "spans must survive the round trip"
    );
    assert_eq!(back.origin, Origin::Source);
    assert_eq!(back.to_value(), tagged, "tagging must be stable");

    // Quoted data, generated nodes, and macro expansions stay apart.
    let quoted = SyntaxNode::from_sexp(&form).with_origin(Origin::Quoted);
    assert!(quoted.to_value().to_string().contains("quoted"));
    let generated = SyntaxNode::from_sexp(&form).with_origin(Origin::Generated {
        by: "expand".into(),
    });
    assert!(generated.to_value().to_string().contains("expand"));
    let expanded = SyntaxNode::from_sexp(&form).with_origin(Origin::MacroCall {
        macro_name: "unless".into(),
        call_site: Some(span),
    });
    let restored = SyntaxNode::from_value(&expanded.to_value()).expect("macro origin survives");
    assert_eq!(restored.origin, expanded.origin);
}

#[test]
fn syntax_bridge_refuses_values_it_cannot_prove_are_syntax() {
    use zio_core::syntax::SyntaxNode;
    use zio_core::value::Value;

    let ctx = language_context(ModuleRoots::empty()).expect("bootstrap");
    // An ordinary list is data, not a tagged syntax node.
    let plain = eval_source(&ctx, "probe", "(list 1 2 3)").unwrap();
    assert!(SyntaxNode::from_value(&plain).is_none());

    // A map that claims to be syntax but lies about its shape is refused
    // rather than silently treated as a node.
    let lying = eval_source(&ctx, "probe", "(assoc {} :kind :list :value 42)").unwrap();
    assert!(SyntaxNode::from_value(&lying).is_none());
    let wrong_children = eval_source(
        &ctx,
        "probe",
        "(assoc (assoc {} :kind :list :value nil :children nil :span nil :origin nil) :children 7)",
    )
    .unwrap();
    assert!(SyntaxNode::from_value(&wrong_children).is_none());

    let not_a_map = Value::Integer(7);
    assert!(SyntaxNode::from_value(&not_a_map).is_none());
}

#[test]
fn json_codec_refuses_lossy_boundaries_and_preserves_json_values() {
    use zio_core::builtins::json::{from_json, to_json};
    assert_eq!(
        run("(nil? (json-parse \"null\"))").unwrap(),
        Value::Boolean(true)
    );
    for text in ["42 43", "(+ 1 2)", "nil", "NaN", "1e999", "{\"x\":}"] {
        let source = format!("(json-parse {})", serde_json::to_string(text).unwrap());
        assert!(run(&source).is_err(), "{text}");
    }
    let text = "\0\u{0001}\n\"\\😀";
    let encoded = to_json(&Value::String(text.into())).unwrap();
    assert_eq!(from_json(encoded).unwrap(), Value::String(text.into()));
    assert!(to_json(&Value::Float(f64::INFINITY)).is_err());
    // A keyword in MAP-VALUE position is tagged, because nothing else
    // in that position distinguishes it from a string. In ARRAY position
    // it is unambiguous, so it encodes as its plain string — which is
    // what every existing consumer of `json-stringify` already reads,
    // and tagging it would break `[:teacher-label]`.
    let mut with_keyword = im::HashMap::new();
    with_keyword.insert(
        Value::String("kind".into()),
        Value::Keyword("teacher-label".into()),
    );
    let encoded = to_json(&Value::Map(std::sync::Arc::new(with_keyword))).expect("should encode");
    assert_eq!(
        encoded
            .get("kind")
            .and_then(|v| v.get("$keyword"))
            .and_then(|v| v.as_str()),
        Some("teacher-label"),
        "a keyword in value position must be tagged: {encoded}"
    );
    assert_eq!(
        to_json(&Value::Vector(Arc::new(im::vector![Value::Keyword(
            "a".into()
        )])))
        .unwrap(),
        serde_json::json!(["a"]),
        "a keyword in array position is unambiguous and stays a string"
    );
    // A key using the reserved tag prefix is refused: it would decode
    // back as a tagged value rather than as a map.
    let mut reserved = im::HashMap::new();
    reserved.insert(
        Value::String("$keyword".into()),
        Value::String("sneaky".into()),
    );
    assert!(to_json(&Value::Map(std::sync::Arc::new(reserved))).is_err());
    assert!(from_json(serde_json::json!(u64::MAX)).is_err());
    let mut map = im::HashMap::new();
    map.insert(Value::Keyword("x".into()), Value::Integer(1));
    map.insert(Value::String("x".into()), Value::Integer(2));
    assert!(to_json(&Value::Map(std::sync::Arc::new(map))).is_err());
}

#[test]
fn pure_inspection_locates_malformed_input_without_executing() {
    use zio_core::span::SourceMap;
    use zio_core::syntax::inspect_source;
    let map = SourceMap::new();
    for (source, start, end) in [
        ("\"unterminated", 0, 13),
        ("' ;nothing", 0, 1),
        ("[1)", 2, 3),
        ("#\\unknown", 0, 9),
        ("{:x}", 0, 4),
    ] {
        let err = inspect_source(&map, "malformed.zio", source).unwrap_err();
        let span = err.span().expect("located reader error");
        assert_eq!((span.start.0, span.end.0), (start, end), "{source}");
        assert_eq!(map.source_name(span.source_id), "malformed.zio");
    }
    let nodes = inspect_source(&map, "safe.zio", "(spit \"never\" \"written\") #\\界").unwrap();
    assert_eq!(
        nodes[1].to_sexp().unwrap(),
        zio_core::sexp::Sexp::Char('界', nodes[1].span)
    );
    let ctx = language_context(ModuleRoots::empty()).unwrap();
    eval_source(
        &ctx,
        "inspect.zio",
        "(read-syntax \"(def executed 1)\" \"document.zio\")",
    )
    .unwrap();
    assert!(ctx.env.get("executed").is_none());
}

#[test]
fn forged_syntax_never_defaults_or_truncates() {
    use zio_core::syntax::{NodeKind, Origin, SyntaxNode};
    let node = SyntaxNode {
        kind: NodeKind::Integer,
        value: Some("bad".into()),
        children: Vec::new(),
        span: None,
        origin: Origin::Source,
        ident: None,
        doc: None,
    };
    assert!(node.to_sexp().is_err());
    assert!(SyntaxNode::from_value(&node.to_value()).is_none());
    let mut map_node = node.clone();
    map_node.kind = NodeKind::Map;
    map_node.value = None;
    map_node.children.push(SyntaxNode {
        kind: NodeKind::Integer,
        value: Some("1".into()),
        ..node
    });
    assert!(map_node.to_sexp().is_err());
    let valid = zio_core::syntax::inspect_source(&zio_core::span::SourceMap::new(), "x", "42")
        .unwrap()
        .remove(0);
    let Value::Map(mut tagged) = valid.to_value() else {
        unreachable!()
    };
    let Value::Map(mut span) = tagged.get(&Value::Keyword("span".into())).unwrap().clone() else {
        unreachable!()
    };
    std::sync::Arc::make_mut(&mut span).insert(Value::Keyword("start".into()), Value::Integer(-1));
    std::sync::Arc::make_mut(&mut tagged).insert(Value::Keyword("span".into()), Value::Map(span));
    assert!(SyntaxNode::from_value(&Value::Map(tagged)).is_none());
}

#[test]
fn virtual_require_shares_io_cache_cycles_and_cleans_failures() {
    use zio_core::bootstrap::language_context_with_io;
    use zio_core::io::{BufferIoHost, IoHost};
    let io = Arc::new(BufferIoHost::with_files(vec![
        (
            "/modules/inner.zio".into(),
            "(module inner (export [answer]))\n(println \"loaded\") (def answer 42)".into(),
        ),
        (
            "/modules/outer.zio".into(),
            "(module outer (require [inner :refer [answer]]) (export [result]))\n(def result answer)"
                .into(),
        ),
        ("/modules/a.zio".into(), "(module a (require [b]))".into()),
        ("/modules/b.zio".into(), "(module b (require [a]))".into()),
        ("/modules/bad.zio".into(), "(module bad)\n(missing)".into()),
        (
            "/modules/hidden.zio".into(),
            "(module hidden)\n(def secret 7)".into(),
        ),
        (
            "/modules/inherited.zio".into(),
            "(module inherited (export [inc]))".into(),
        ),
    ]));
    let roots = ModuleRoots::new_with_io(vec!["/modules".into()], io.as_ref()).unwrap();
    let ctx = language_context_with_io(roots, io.clone()).unwrap();
    assert_eq!(
        eval_source(
            &ctx,
            "main",
            "(require [outer]) (require [inner]) outer/result"
        )
        .unwrap(),
        Value::Integer(42)
    );
    assert_eq!(io.get_output(), "loaded\n");
    assert!(eval_source(&ctx, "main", "(require [a])").is_err());
    assert!(ctx.modules.borrow().loading_stack.is_empty());
    assert!(eval_source(&ctx, "main", "(require [bad])").is_err());
    assert!(ctx.modules.borrow().loading_stack.is_empty());
    io.write_file(
        "/modules/bad.zio",
        "(module bad (export [fixed]))\n(def fixed 9)",
    )
    .unwrap();
    assert_eq!(
        eval_source(&ctx, "main", "(require [bad]) bad/fixed").unwrap(),
        Value::Integer(9)
    );
    assert!(eval_source(&ctx, "main", "(require [hidden :refer [secret]])").is_err());
    assert!(eval_source(&ctx, "main", "hidden/secret").is_err());
    assert!(eval_source(&ctx, "main", "(require [inherited])").is_err());
    assert!(eval_source(&ctx, "main", "(require [../secret])").is_err());
}

// ── reader literals: sets and quasiquote ──────────────────────────

#[test]
fn set_literal_is_a_set_value_from_the_bootstrap() {
    // ADR-069: the literal used to read as a map-backed set — a map
    // with `true` values — and `get` answered membership on it. The
    // set is a value type of its own now: membership is `contains?`,
    // and the printed form is the reading form.
    for (src, expected) in [
        ("(count #(1 2 3))", "3"),
        ("(count #(1 1 2))", "2"),
        ("(contains? #(:a :b) :a)", "true"),
        ("(contains? #(:a :b) :z)", "false"),
        ("(set? #(:a :b))", "true"),
        ("(type #(:a :b))", ":set"),
        ("(str #())", "\"#()\""),
        ("(str #(1 2))", "\"#(1 2)\""),
        // Set equality is order-insensitive: the same members are the
        // same set, however the literal was written.
        ("(= #(1 2 3) #(3 2 1))", "true"),
        ("(= #(1 2) #(1 2 3))", "false"),
    ] {
        let value = run(src).unwrap_or_else(|e| panic!("{src} failed: {e}"));
        assert_eq!(value.to_string(), expected, "{src} produced {value}");
    }
    // A set holds no associated values: `get` is not a set operation.
    let error = run("(get #(:a :b) :a)").expect_err("get on a set must be refused");
    assert!(
        error.to_string().contains("contains?"),
        "the refusal must point at contains?: {error}"
    );
}

#[test]
fn quasiquote_evaluates_unquote_and_splices() {
    for (src, expected) in [
        ("(str `(a b))", "\"(a b)\""),
        ("(let ((x 5)) (str `(a ,x)))", "\"(a 5)\""),
        ("(str `(,@(list 1 2) 3))", "\"(1 2 3)\""),
        ("(str `[0 ,@(vector :a)])", "\"[0 :a]\""),
        ("(get `{:k ,(+ 2 2)} :k)", "4"),
        ("(defmacro twice (e) `(inc ,e)) (twice 1)", "2"),
        // A nested backquote protects its own unquotes.
        ("(str `(a `(b ,c)))", "\"(a (quasiquote (b (unquote c))))\""),
    ] {
        let value = run(src).unwrap_or_else(|e| panic!("{src} failed: {e}"));
        assert_eq!(value.to_string(), expected, "{src} produced {value}");
    }
}

#[test]
fn misplaced_unquote_and_bad_splice_are_refused() {
    let bare = run("(unquote 1)").unwrap_err().to_string();
    assert!(bare.contains("outside quasiquote"), "{bare}");
    let spliced = run("`(a ,@5)").unwrap_err().to_string();
    assert!(spliced.contains("sequential"), "{spliced}");
    let dangling = run("`(a ,)").unwrap_err().to_string();
    assert!(!dangling.is_empty());
}

// ── threading macros (chaining) ───────────────────────────────────

#[test]
fn threading_threads_first_and_last_arguments() {
    for (src, expected) in [
        ("(-> 5 inc inc)", "7"),
        ("(-> {:a 1} (get :a) inc)", "2"),
        ("(-> [1 2 3] first)", "1"),
        // A bare form is called with the threaded value.
        ("(-> [1 2 3] rest (first))", "2"),
        // ->> threads as the last argument.
        ("(->> [1 2 3] (map #'inc) (reduce #'+ 0))", "9"),
        ("(->> 10 (- 3))", "-7"),
        // Zero forms is identity.
        ("(-> 7)", "7"),
        ("(->> 7)", "7"),
    ] {
        let value = run(src).unwrap_or_else(|e| panic!("{src} failed: {e}"));
        assert_eq!(value.to_string(), expected, "{src} produced {value}");
    }
}

#[test]
fn threading_composes_with_macros_and_zos_calls() {
    // A macro call in the chain expands before threading continues.
    let expanded = run("(defmacro twice (e) `(inc ,e)) (-> 1 twice twice)")
        .unwrap_or_else(|e| panic!("macro chain failed: {e}"));
    assert_eq!(expanded.to_string(), "3");
    // The ZOS convention (gf obj args) threads the object first.
    let zos = run("(defclass pt nil ((x :initarg :x))) \
         (-> (make-instance pt :x 5) (slot-value :x) (+ 5))")
    .unwrap_or_else(|e| panic!("zos chain failed: {e}"));
    assert_eq!(zos.to_string(), "10");
}

#[test]
fn threading_splices_inline_caller_data_verbatim() {
    for (src, expected) in [
        // The red case: an inline (fn …) step AFTER the first step. The
        // pattern variable `x` must not leak into the caller's fn
        // parameter — the corrupted expansion (fn [[1 2 3]] …) used to
        // die in destructuring validation.
        (
            "(->> [1 2 3] (map #'inc) (map (fn (x) (* x x))))",
            "(4 9 16)",
        ),
        // First-step inline fn.
        ("(->> [1 2 3] (map (fn (x) (* x x))))", "(1 4 9)"),
        // -> and call steps with inline fns.
        ("(-> 3 ((fn (x) (* x x))))", "9"),
        ("(-> 3 (call (fn (x y) (* x y)) 5))", "15"),
        ("(->> [1 2 3] (call (fn (xs) (reduce #'+ 0 xs))))", "6"),
        // cond->>/cond-> share the expansion path; their template temp
        // spelling (g) must not corrupt a caller fn parameter named g.
        (
            "(cond->> [1 2 3] true (map #'inc) true (map (fn (g) (* g g))))",
            "(4 9 16)",
        ),
        ("(cond-> [1 2 3] true ((fn (g) (reduce #'+ 0 g))))", "6"),
        // Caller binding names reused inside as->/dotimes bodies keep
        // their spelling: a caller (fn [x] …) shadows the threaded name
        // instead of being rewritten to it.
        ("(as-> [1 2 3] x (map (fn (x) (* x x)) x))", "(1 4 9)"),
        (
            "(do (defvar acc nil) \
             (dotimes [i 3] (set! acc (cons ((fn (i) (* i 10)) i) acc))) \
             acc)",
            "(20 10 0)",
        ),
        // The threaded value is evaluated exactly once.
        (
            "(do (defvar bumps 0) \
             (defun bumped () (set! bumps (+ bumps 1)) [1 2 3]) \
             [(->> (bumped) (map #'inc) (map (fn (x) (* x x)))) bumps])",
            "[(4 9 16) 1]",
        ),
    ] {
        for (face, result) in [("ast", run(src)), ("vm", vm_run(src))] {
            let value = result.unwrap_or_else(|e| panic!("{face}: {src} failed: {e}"));
            assert_eq!(
                value.to_string(),
                expected,
                "{face}: {src} produced {value}"
            );
        }
    }
}

// ── transcendental functions ──────────────────────────────────────

/// Float closeness with a 1e-12 relative tolerance — the trans family
/// is inexact by nature, so exact string equality would pin bit patterns
/// that are free to drift between libm versions.
fn trans_close(src: &str, expected: f64) {
    let value = run(src).unwrap_or_else(|e| panic!("{src} failed: {e}"));
    let got = match value {
        Value::Float(f) => f,
        Value::Integer(i) => i as f64,
        other => panic!("{src} produced {other}, expected a number"),
    };
    assert!(
        (got - expected).abs() <= 1e-12 * f64::max(1.0, expected.abs()),
        "{src} produced {got}, expected {expected}"
    );
}

#[test]
fn pi_and_e_are_zero_arity_natives() {
    trans_close("(pi)", std::f64::consts::PI);
    trans_close("(e)", std::f64::consts::E);
    // The (rand)/(now-ms) zero-argument convention: arguments refused.
    for src in ["(pi 1)", "(e 1)"] {
        let err = run(src).expect_err("{src} must be rejected");
        assert!(
            err.to_string().contains("argument count"),
            "{src} rejected with: {err}"
        );
    }
}

#[test]
fn trig_functions_hit_the_pinned_values() {
    trans_close("(sin (/ (pi) 2))", 1.0);
    trans_close("(cos 0)", 1.0);
    trans_close("(cos (pi))", -1.0);
    trans_close("(sin 0)", 0.0);
    trans_close("(tan 0)", 0.0);
    trans_close("(atan 1)", std::f64::consts::FRAC_PI_4);
    trans_close("(atan2 1 1)", std::f64::consts::FRAC_PI_4);
    trans_close("(atan2 0 -1)", std::f64::consts::PI);
    trans_close("(atan2 0 1)", 0.0);
    trans_close("(atan2 1 0)", std::f64::consts::FRAC_PI_2);
    trans_close(
        "(atan2 -1 -1)",
        -std::f64::consts::PI + std::f64::consts::FRAC_PI_4,
    );
}

#[test]
fn exp_log_log10_round_trip() {
    trans_close("(exp 0)", 1.0);
    trans_close("(exp 1)", std::f64::consts::E);
    trans_close("(log (exp 2))", 2.0);
    trans_close("(log (e))", 1.0);
    trans_close("(log10 1000)", 3.0);
    trans_close("(log10 0.001)", -3.0);
    trans_close("(log 1)", 0.0);
}

#[test]
fn pow_is_exact_on_integer_powers() {
    // The pinned contract: an integer power of an integer base is
    // exactly representable and must not drift through powf.
    trans_close("(pow 2 10)", 1024.0);
    assert_eq!(run("(pow 2 10)").unwrap().to_string(), "1024.0");
    trans_close("(pow 10 20)", 1e20);
    trans_close("(pow 2 -2)", 0.25);
    trans_close("(pow 2 0.5)", std::f64::consts::SQRT_2);
    trans_close("(pow 0 0)", 1.0);
    // Fractional and negative-base powers stay on the float path.
    trans_close("(pow 9 0.5)", 3.0);
    trans_close("(pow -2 3)", -8.0);
}

#[test]
fn hyperbolic_functions_hit_the_pinned_values() {
    trans_close("(sinh 0)", 0.0);
    trans_close("(cosh 0)", 1.0);
    trans_close("(tanh 0)", 0.0);
    trans_close("(sinh 1)", 1.175_201_193_643_801_4);
    trans_close("(cosh 1)", 1.543_080_634_815_243_7);
    trans_close("(tanh 1)", 0.761_594_155_955_764_9);
    // e^x identity ties the family to exp/log: cosh 2 = (e² + e⁻²)/2.
    let a = run("(exp 2)").unwrap();
    let b = run("(exp -2)").unwrap();
    let (Value::Float(a), Value::Float(b)) = (a, b) else {
        panic!("exp must return floats")
    };
    trans_close("(cosh 2)", (a + b) / 2.0);
}

#[test]
fn negative_domains_return_complex_principal_values_like_sqrt() {
    // The sqrt convention: (sqrt -1) is #c(0 1); the restricted-domain
    // trans family follows it instead of erroring or returning NaN.
    assert_eq!(
        run("(log -1)").unwrap().to_string(),
        "#c(0.0 3.141592653589793)"
    );
    // asin(2) = π/2 + i·ln(2+√3).
    let parts = run("(complex-parts (asin 2))").unwrap();
    let Value::Vector(v) = &parts else {
        panic!("complex-parts must return a vector, got {parts}")
    };
    let Value::Float(im) = v[1] else {
        panic!("asin 2 imag half must be a float, got {}", v[1])
    };
    // asin(2) = π/2 + i·ln(2 + √3): the imaginary half is that log.
    let expected_im = (2.0 + (2.0f64 * 2.0f64 - 1.0).sqrt()).ln();
    assert!(
        (im - expected_im).abs() <= 1e-12,
        "asin 2 imaginary half {im}, expected {expected_im}"
    );
    // acos(-2) = π − i·ln(2+√3): real part π.
    let parts = run("(complex-parts (acos -2))").unwrap();
    let Value::Vector(v) = &parts else {
        panic!("complex-parts must return a vector, got {parts}")
    };
    let Value::Float(re) = v[0] else {
        panic!("acos -2 real half must be a float, got {}", v[0])
    };
    assert!(
        (re - std::f64::consts::PI).abs() <= 1e-12,
        "acos -2 real half {re}, expected π"
    );
    // pow with a negative base and fractional exponent: the principal
    // cube root of −8 is 1 + i√3.
    let parts = run("(complex-parts (pow -8 (/ 1 3)))").unwrap();
    let Value::Vector(v) = &parts else {
        panic!("complex-parts must return a vector, got {parts}")
    };
    let (Value::Float(re), Value::Float(im)) = (&v[0], &v[1]) else {
        panic!("pow halves must be floats")
    };
    assert!((re - 1.0).abs() <= 1e-12, "pow -8 1/3 real half {re}");
    assert!(
        (im - 3f64.sqrt()).abs() <= 1e-12,
        "pow -8 1/3 imag half {im}"
    );
}

#[test]
fn real_domain_edges_stay_floats() {
    trans_close("(asin 1)", std::f64::consts::FRAC_PI_2);
    trans_close("(asin -1)", -std::f64::consts::FRAC_PI_2);
    trans_close("(acos 1)", 0.0);
    trans_close("(acos -1)", std::f64::consts::PI);
    // The tower keeps the sqrt convention: sqrt of a negative real is a
    // complex, and so is log of one.
    assert_eq!(run("(sqrt -1)").unwrap().to_string(), "#c(0 1)");
}

#[test]
fn transcendental_refusals_name_the_contract() {
    // Zero has no logarithm.
    for src in ["(log 0)", "(log10 0)"] {
        let err = run(src).expect_err("{src} must be refused");
        assert!(
            err.to_string().contains("no logarithm"),
            "{src} rejected with: {err}"
        );
    }
    // atan2 at the origin has no angle.
    let err = run("(atan2 0 0)").expect_err("atan2 0 0 must be refused");
    assert!(err.to_string().contains("origin"), "{err}");
    // Non-finite inputs are refused like sqrt.
    for src in [
        "(sin (/ 0.0))",
        "(log (/ 0.0))",
        "(pow (/ 0.0) 2)",
        "(atan2 1 (/ 0.0))",
    ] {
        let err = run(src).expect_err("{src} must be refused");
        assert!(
            err.to_string().contains("finite"),
            "{src} rejected with: {err}"
        );
    }
    // atan2 takes reals only — the tower has no complex atan2.
    let err = run("(atan2 #c(1 2) 1)").expect_err("complex atan2 must be refused");
    assert!(err.to_string().contains("real number"), "{err}");
}

#[test]
fn transcendental_arity_errors_match_the_contract() {
    for src in [
        "(sin)",
        "(sin 1 2)",
        "(asin 1 2)",
        "(atan2 1)",
        "(atan2 1 2 3)",
        "(exp)",
        "(log 1 2)",
        "(pow 2)",
        "(pow 2 3 4)",
    ] {
        let err = run(src).expect_err("{src} must be refused");
        assert!(
            err.to_string().contains("argument count"),
            "{src} rejected with: {err}"
        );
    }
    // Type errors keep the shared shape.
    let err = run("(sin \"x\")").expect_err("sin of a string must be refused");
    assert!(err.to_string().contains("number"), "{err}");
    let err = run("(atan2 \"y\" \"x\")").expect_err("atan2 of strings must be refused");
    assert!(err.to_string().contains("number"), "{err}");
}
