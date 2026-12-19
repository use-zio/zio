//! Consumer contracts: AST, explicitly compiled VM, and Zio metacircular evaluation.
//! Each engine owns a fresh language context and a separate buffered host.

use std::path::PathBuf;
use std::sync::Arc;

use zio_core::bootstrap::{self, ModuleRoots};
use zio_core::bytecode;
use zio_core::context::{EvalContext, EvalRuntime};
use zio_core::error::{EvalError, ReaderError};
use zio_core::io::BufferIoHost;
use zio_core::num::{BigInt, Ratio};
use zio_core::span::Span;
use zio_core::value::Value;

/// ADR-021 contract convergence: this file is now the VM semantic
/// contract (layer ② of two). The AST evaluator holds no semantic
/// authority — it is the stage-0 mechanism that installs the compiler,
/// verified by `self_hosting.rs` (layer ①) — and the meta-interpreter
/// left cross-engine parity when it became a teaching/observation tool
/// (its own behavior stays covered by `meta_interpreter_contract.rs`).
#[derive(Clone, Copy, Debug)]
enum Engine {
    Vm,
}

const ENGINES: [Engine; 1] = [Engine::Vm];
const SOURCE: &str = "toolchain-contract.zio";

fn context(files: &[(&str, &str)]) -> (EvalContext, Arc<BufferIoHost>) {
    let io = Arc::new(BufferIoHost::with_files(
        files
            .iter()
            .map(|(path, body)| ((*path).into(), (*body).into()))
            .collect(),
    ));
    let roots = ModuleRoots::new_with_io(vec![PathBuf::from("/contracts")], io.as_ref())
        .expect("virtual module root");
    let ctx = bootstrap::language_context_with_io(roots, io.clone()).expect("language context");
    io.clear_output();
    (ctx, io)
}

fn execute(engine: Engine, ctx: &EvalContext, source: &str) -> Result<Value, EvalError> {
    match engine {
        Engine::Vm => bytecode::run_source(ctx, SOURCE, source),
    }
}

fn contract(source: &str, expected: Value, output: &str) {
    contract_with_files(source, expected, output, &[]);
}

fn contract_with_files(source: &str, expected: Value, output: &str, files: &[(&str, &str)]) {
    for engine in ENGINES {
        let (ctx, io) = context(files);
        let actual = execute(engine, &ctx, source)
            .unwrap_or_else(|error| panic!("{engine:?}: {source}\n{error:?}"));
        assert_eq!(actual, expected, "{engine:?}: {source}");
        assert_eq!(io.get_output(), output, "{engine:?} output: {source}");
    }
}

fn vector(values: impl IntoIterator<Item = Value>) -> Value {
    Value::Vector(Arc::new(values.into_iter().collect()))
}

fn integers(values: &[i64]) -> Value {
    vector(values.iter().copied().map(Value::Integer))
}

#[test]
fn lexical_bindings_and_captured_mutation() {
    // ADR-051: parallel let evaluates `b`'s init in the outer scope (b =
    // 41); let* sees the earlier sibling (b = 2). `set! a 3` mutates the
    // inner binding either way; the outer `a` stays 40.
    contract(
        "(let ((a 40)) [(let ((a 1) (b (+ a 1))) (set! a 3) [a b]) a])",
        vector([integers(&[3, 41]), Value::Integer(40)]),
        "",
    );
    contract(
        "(let ((a 40)) [(let* ((a 1) (b (+ a 1))) (set! a 3) [a b]) a])",
        vector([integers(&[3, 2]), Value::Integer(40)]),
        "",
    );
    contract(
        "(let* ((n 0) (bump (fn () (set! n (+ n 1)))) (read (fn () n)))\n\
         (call bump) (call bump) [(call read) n])",
        integers(&[2, 2]),
        "",
    );
}

#[test]
fn call_arguments_are_left_to_right() {
    contract(
        "(defun mark (x) (println x) x)\n\
         (defun pack (a b c) [a b c])\n\
         (pack (mark 1) (mark 2) (mark 3))",
        integers(&[1, 2, 3]),
        "1\n2\n3\n",
    );
}

#[test]
fn truthiness_and_short_circuit() {
    contract(
        "[(if nil 1 2) (if false 1 2) (if 0 1 2) (if \"\" 1 2)\n\
         (if [] 1 2) (if '() 1 2) (if {} 1 2)]",
        // ADR-053: nil IS the empty list, so `()` is false — the old
        // "an empty list is true" reading is retired with the empty
        // list's separate identity.
        integers(&[2, 2, 1, 1, 1, 2, 1]),
        "",
    );
    contract(
        "[(and) (or) (and 1 7) (or nil false 9)\n\
         (and false (println \"skipped\")) (or 0 (println \"skipped\"))\n\
         (and (do (println \"and\") true) 8)\n\
         (or (do (println \"or\") nil) 6)]",
        vector([
            Value::Boolean(true),
            Value::Nil,
            Value::Integer(7),
            Value::Integer(9),
            Value::Boolean(false),
            Value::Integer(0),
            Value::Integer(8),
            Value::Integer(6),
        ]),
        "and\nor\n",
    );
}

#[test]
fn rest_higher_order_and_closures() {
    contract(
        "(defun total (first &rest rest) (+ first (reduce #'+ 0 rest)))\n\
         (defun adder (n) (fn (x) (+ n x)))\n\
         [(total 1 2 3) (total 4) (apply #'total [4 5 6])\n\
          (reduce #'+ 0 (map (adder 10) [1 2 3])) (call (adder 20) 2)]",
        integers(&[6, 4, 15, 36, 22]),
        "",
    );
}

#[test]
fn loop_recur_and_tail_calls() {
    contract(
        "(loop ((n 0) (acc 0)) (if (< n 1000) (recur (+ n 1) (+ acc n)) acc))",
        Value::Integer(499500),
        "",
    );
    // Loop initializers currently see the outer scope, unlike sequential let.
    contract(
        "(let ((a 10)) (loop ((a 1) (b a)) [a b]))",
        integers(&[1, 10]),
        "",
    );
    contract(
        "(defun sum-tail (n acc) (if (= n 0) acc (sum-tail (- n 1) (+ acc n))))\n\
         (sum-tail 1000 0)",
        Value::Integer(500500),
        "",
    );
}

#[test]
fn loop_body_is_a_single_expression_on_the_compiled_path() {
    // D-2 (2026-11-10 triple audit): the language contract pins loop
    // bodies to one expression (`do` for multiple) on the AST faces; the
    // compiled path used to accept multi-form bodies, so the same source
    // ran differently per entry. All faces now reject with the same
    // typed message.
    error_contract(
        "(loop ((i 0)) (println i) i)",
        ErrorPayload::InvalidForm,
        "",
        None,
        &[],
    );
    // Single-expression bodies, the documented form, keep compiling.
    contract(
        "(loop ((i 0)) (if (< i 3) (recur (+ i 1)) i))",
        Value::Integer(3),
        "",
    );
    contract(
        "(loop ((i 0)) (do (println \"side\") (+ i 1)))",
        Value::Integer(1),
        "side\n",
    );
}

#[test]
fn quote_and_nested_quasiquote() {
    contract(
        "'(+ 1 2)",
        Value::from_spine(Arc::new(im::vector![
            Value::Symbol("+".into()),
            Value::Integer(1),
            Value::Integer(2),
        ])),
        "",
    );
    contract(
        "(let ((x 5) (xs [6 7])) `(a ,x ,@xs `(b ,unbound)))",
        Value::from_spine(Arc::new(im::vector![
            Value::Symbol("a".into()),
            Value::Integer(5),
            Value::Integer(6),
            Value::Integer(7),
            Value::from_spine(Arc::new(im::vector![
                Value::Symbol("quasiquote".into()),
                Value::from_spine(Arc::new(im::vector![
                    Value::Symbol("b".into()),
                    Value::from_spine(Arc::new(im::vector![
                        Value::Symbol("unquote".into()),
                        Value::Symbol("unbound".into())
                    ])),
                ])),
            ])),
        ])),
        "",
    );
    contract("`[0 ,@(list 1 2) ,(+ 1 2)]", integers(&[0, 1, 2, 3]), "");
    contract("(get `{:k ,(+ 2 2)} :k)", Value::Integer(4), "");
}

#[test]
fn procedural_macros_expand_once() {
    // No pre-expansion in the harness: macro expansion itself is observable.
    contract(
        "(defmacro once [expr] (println \"expand\") `(do ,expr ,expr))\n\
         (once (do (println \"execute\") 7))",
        Value::Integer(7),
        "expand\nexecute\nexecute\n",
    );
}

#[test]
fn syntax_rules_supported_subset() {
    contract(
        "(defmacro choose (syntax-rules (else)\n\
           ((_ else x) x) ((_ test x) (if test x nil))))\n\
         (defmacro collect (syntax-rules () ((_ head rest ...) (list head rest ...))))\n\
         [(choose else 9) (choose true 8) (choose false 7) (collect 1 2 3)]",
        vector([
            Value::Integer(9),
            Value::Integer(8),
            Value::Nil,
            Value::from_spine(Arc::new(im::vector![
                Value::Integer(1),
                Value::Integer(2),
                Value::Integer(3)
            ])),
        ]),
        "",
    );
}

#[test]
fn syntax_rules_substituted_boolean_keys_are_merged() {
    contract(
        "(defmacro clash (syntax-rules () ((_ x) {x 1 true 2}))) (count (clash true))",
        Value::Integer(1),
        "",
    );
}

#[test]
fn try_catch_and_finally() {
    contract(
        "(try (do (println \"body\") 7) (catch any (println \"not reached\") 0))",
        Value::Integer(7),
        "body\n",
    );
    contract(
        "(try (println \"body\") (/ 1 0)\n\
         (catch division-by-zero (println \"caught\") 42))",
        Value::Integer(42),
        "body\ncaught\n",
    );
    error_contract(
        "(try (println \"body\") (/ 1 0) (catch type-error 42))",
        ErrorPayload::DivisionByZero,
        "body\n",
        None,
        &[],
    );
    error_contract(
        "(try (println \"body\") (/ 1 0)\n\
         (catch any (println \"handler\") handler-missing))",
        ErrorPayload::Symbol("handler-missing".into()),
        "body\nhandler\n",
        None,
        &[],
    );
    // Finally (ADR-087 决定 2): the one trailing cleanup clause, reusing
    // the unwind-protect contract — it runs exactly once on every exit,
    // after a matched catch, before an unmatched error propagates.
    contract(
        "(try (println \"body\") 7 (finally (println \"cleanup\")))",
        Value::Integer(7),
        "body\ncleanup\n",
    );
    contract(
        "(try (println \"body\") (/ 1 0)\n\
         (catch division-by-zero (println \"caught\") 42)\n\
         (finally (println \"cleanup\")))",
        Value::Integer(42),
        "body\ncaught\ncleanup\n",
    );
    // Unmatched: the cleanup still runs, then the ORIGINAL error
    // propagates — finally never replaces the failed catch search.
    error_contract(
        "(try (println \"body\") (/ 1 0)\n\
         (catch type-error 42)\n\
         (finally (println \"cleanup\")))",
        ErrorPayload::DivisionByZero,
        "body\ncleanup\n",
        None,
        &[],
    );
    // A failing cleanup folds WithCleanupError: the original exit cause
    // stays first, the cleanup's failure rides second. The assertion is
    // on the error VARIANT and its two payloads, not on Display wording.
    for engine in ENGINES {
        let (ctx, io) = context(&[]);
        let error = execute(
            engine,
            &ctx,
            "(try (println \"body\") (/ 1 0)\n\
             (catch type-error 42)\n\
             (finally (error \"cleanup-failed\")))",
        )
        .expect_err("cleanup failure must surface");
        match error {
            EvalError::WithCleanupError { cause, cleanup, .. } => {
                assert!(
                    matches!(*cause, EvalError::DivisionByZero { .. }),
                    "{engine:?}: cause must stay the original error: {cause:?}"
                );
                // The `error` builtin renders its message argument with
                // the value's own Display, so a string argument keeps
                // its quotes — the payload is the cleanup's own error,
                // not a re-worded one.
                assert!(
                    matches!(*cleanup, EvalError::Custom(ref msg, _) if msg.contains("cleanup-failed")),
                    "{engine:?}: cleanup payload must be the cleanup's own error: {cleanup:?}"
                );
            }
            other => panic!("{engine:?}: expected WithCleanupError, got {other:?}"),
        }
        assert_eq!(io.get_output(), "body\n", "{engine:?}");
    }
    // The cleanup runs exactly once: the trace shows body, the caught
    // handler, then exactly one cleanup entry. Lisp-2: `defun` writes the
    // FUNCTION slot, so the helper is referenced through `#'note` and
    // invoked with `call` — a bare `note` would be a VALUE-slot read
    // and would fail with the function hint.
    contract(
        "(do (def log [])\n\
         (defun note (x) (set! log (conj log x)) nil)\n\
         (try (do (call #'note \"body\") (/ 1 0))\n\
           (catch division-by-zero (call #'note \"caught\") :ok)\n\
           (finally (call #'note \"cleanup\")))\n\
         log)",
        vector([
            Value::String("body".into()),
            Value::String("caught".into()),
            Value::String("cleanup".into()),
        ]),
        "",
    );
    // The cleanup's OWN delivery must not overwrite the body's: the
    // cleanup calls a function that delivers a different values vector,
    // and the protected form still returns the body's values.
    contract(
        "(do (defun noise () (values :cleanup-a :cleanup-b)) \
         (multiple-value-list (try (values 1 2) (finally (noise)))))",
        Value::from_spine(Arc::new(im::vector![Value::Integer(1), Value::Integer(2)])),
        "",
    );
    // The catch clauses keep their SOURCE order with a trailing finally
    // present: the first matching clause in source order wins, exactly
    // as without a finally (contract control_macros_contract.rs
    // catch_clauses_select_the_first_match_in_source_order).
    contract(
        "[(try (/ 1 0) (catch type-error :wrong-type) (catch any :first-match) (finally :cleanup))\n\
         (try (/ 1 0) (catch division-by-zero :first-match) (catch any :later-match) (finally :cleanup))]",
        vector([
            Value::Keyword("first-match".into()),
            Value::Keyword("first-match".into()),
        ]),
        "",
    );
    // Validation: at most one finally, and it must be trailing — a catch
    // after the finally is refused at compile time.
    error_contract(
        "(try 1 (finally :a) (catch any :b))",
        ErrorPayload::InvalidForm,
        "",
        None,
        &[],
    );
    // A non-trailing finally is not a clause: it stays an ordinary
    // expression of the body (and never runs as cleanup).
    error_contract(
        "(try (finally (println \"must not run as cleanup\")) 7)",
        ErrorPayload::Symbol("finally".into()),
        "",
        None,
        &[],
    );
}

#[test]
fn modules_export_qualified_refer_and_isolation() {
    let files = [(
        "/contracts/math.zio",
        "(module math (export [add exposed]))\n\
         (println \"loaded\")\n(def hidden 40)\n(defun add (x) (+ hidden x))\n(def exposed 7)",
    )];
    contract_with_files(
        "(def hidden 100)\n(require [math :refer [add]])\n\
         (require [math :refer []])\n[(add 2) (math/add 3) math/exposed hidden]",
        integers(&[42, 43, 7, 100]),
        "loaded\n",
        &files,
    );
    for (source, symbol) in [
        ("(require [math :refer [add]])\nexposed", "exposed"),
        ("(require [math :refer []])\nmath/hidden", "math/hidden"),
        ("(require [math :refer []])\nhidden", "hidden"),
    ] {
        error_contract(
            source,
            ErrorPayload::Symbol(symbol.into()),
            "loaded\n",
            None,
            &files,
        );
    }
}

#[test]
fn zos_dispatch_and_next_method() {
    contract(
        "(defclass shape nil ((x :initarg :x)))\n\
         (defclass point shape ())\n(defgeneric identify (obj))\n\
         (defmethod identify ((obj shape)) 10)\n\
         (defmethod identify ((obj point)) (slot-value obj :x))\n\
         (defmethod identify :around ((obj point))\n\
           (do (println \"around\") (+ 1 (call-next-method))))\n\
         [(identify (make-instance shape :x 3)) (identify (make-instance point :x 41))]",
        integers(&[10, 42]),
        "around\n",
    );
}

#[test]
fn integer_precision_and_division() {
    contract(
        "[(+ 9007199254740992 1) (- 9007199254740993 9007199254740992)\n\
         (/ 7 2) (/ -7 2) (/ 6 3) (/ 1)]",
        vector([
            Value::Integer(9007199254740993),
            Value::Integer(1),
            // ADR-053: division is EXACT — 7/2 is a rational, and the
            // truncating integer division (3) is retired. An exact
            // quotient stays an integer, and `(/ 1)` is the integer 1
            // (the old float reciprocal is retired with it).
            Value::Rational(Arc::new(Ratio::new(BigInt::from(7), BigInt::from(2)))),
            Value::Rational(Arc::new(Ratio::new(BigInt::from(-7), BigInt::from(2)))),
            Value::Integer(2),
            Value::Integer(1),
        ]),
        "",
    );
    contract(
        "[(> 9007199254740993 9007199254740992.0)\n\
         (< 9007199254740992.0 9007199254740993)]",
        vector([Value::Boolean(true), Value::Boolean(true)]),
        "",
    );
}

// Compare structured categories and actionable payloads, not Display wording.
#[derive(Debug, PartialEq)]
enum ErrorPayload {
    Symbol(String),
    Uninitialized(String, Option<(usize, usize)>),
    NotFunction(String),
    Arity(usize, usize),
    MinArity(usize, usize),
    RangeArity(usize, usize, usize),
    Index(usize, usize),
    Type(&'static str, String),
    DivisionByZero,
    InvalidForm,
    Macro,
    RecurNotTail,
    RecurWithoutLoop,
    /// ADR-067: the typed self-deref deadlock — it names the future it
    /// is about (`{:type :deadlock :future <id>}`).
    FutureDeadlock(u64),
    Custom,
}

fn error_parts(error: &EvalError) -> (ErrorPayload, Option<Span>) {
    use EvalError::*;
    let (payload, context) = match error {
        SymbolNotFound(name, span) => (ErrorPayload::Symbol(name.clone()), span),
        UninitializedBinding {
            name,
            definition_site,
            span,
        } => (
            ErrorPayload::Uninitialized(
                name.clone(),
                definition_site.map(|site| (site.line, site.col)),
            ),
            span,
        ),
        // ADR-044: all resolution rejections carry a name payload and
        // stay in the symbol-not-found catch family (ADR-072 adds the
        // strict head rejection to the same family).
        UndefinedFunction(name, span)
        | FunctionHint(name, span)
        | HeadValueHint(name, span)
        | SpecialFormHint(name, span)
        // ADR-081: the missing generic function stays in the
        // symbol-not-found family.
        | GenericFunctionNotFound(name, span) => (ErrorPayload::Symbol(name.clone()), span),
        // ADR-081: the target is bound to something else — a type
        // rejection, with the found kind in the payload.
        NotAGenericFunction {
            name: _,
            found,
            span,
        } => (ErrorPayload::Type("GenericFunction", found.clone()), span),
        UnhandledEffect(op, span) => (ErrorPayload::Symbol(op.clone()), span),
        // Never surfaces through an envelope: the scheduler driver
        // converts the park before any error boundary sees it.
        ParkEffect(parked) => (ErrorPayload::Custom, &parked.span),
        NotAFunction { value, span } => (ErrorPayload::NotFunction(value.clone()), span),
        WrongArgCount {
            expected,
            got,
            span,
        } => (ErrorPayload::Arity(*expected, *got), span),
        WrongArgCountMin { min, got, span } => (ErrorPayload::MinArity(*min, *got), span),
        // ADR-044 L1 增补注: the typed under-min rides the same MinArity
        // payload shape (the message carries the missing-required-arg name).
        MissingRequiredArg { min, got, span } => (ErrorPayload::MinArity(*min, *got), span),
        WrongArgCountRange {
            min,
            max,
            got,
            span,
        } => (ErrorPayload::RangeArity(*min, *max, *got), span),
        IndexOutOfBounds {
            index,
            length,
            span,
        } => (ErrorPayload::Index(*index, *length), span),
        TypeError {
            expected,
            got,
            span,
        } => (ErrorPayload::Type(expected, got.clone()), span),
        // ADR-093 L1: a dynamic type-descriptor check is a type
        // rejection whose expected description is rendered at run
        // time; the shape record keeps the found kind.
        TypeCheck {
            expected: _,
            got,
            span,
        } => (ErrorPayload::Type("type-descriptor", got.clone()), span),
        DivisionByZero { span } => (ErrorPayload::DivisionByZero, span),
        InvalidForm(_, span) => (ErrorPayload::InvalidForm, span),
        MacroError(_, span) => (ErrorPayload::Macro, span),
        RecurNotTail { span } => (ErrorPayload::RecurNotTail, span),
        RecurWithoutLoop { span } => (ErrorPayload::RecurWithoutLoop, span),
        Cancelled { span, .. } => (ErrorPayload::Custom, span), // harness-only: no structured variant here
        CapabilityDenied { span, .. } => (ErrorPayload::Custom, span),
        // ADR-065 / ADR-079 §9.3: the barrier refusal is typed, but this
        // contract does not exercise it — it records the payload shape.
        ContinuationBarrier { span, .. } => (ErrorPayload::Custom, span),
        TimedOut { span, .. } => (ErrorPayload::Custom, span),
        LoadError(_, span) => (ErrorPayload::Custom, span),
        Condition { span, .. } => (ErrorPayload::Custom, span),
        RestartRequested { span, .. } => (ErrorPayload::Custom, span),
        ContinuationTransfer { span, .. } => (ErrorPayload::Custom, span),
        Paused { span, .. } => (ErrorPayload::Custom, span),
        WithCleanupError { span, .. } => (ErrorPayload::Custom, span),
        // ADR-046 I/O 模型的类型化信号：这些合同不执行 I/O，命中即按
        // Custom 载荷记录（结构化边界由 vfs_contract 单独钉住）。
        ReadOnlyPath { span, .. } => (ErrorPayload::Custom, span),
        QuotaExceeded { span, .. } => (ErrorPayload::Custom, span),
        EncodingError { span, .. } => (ErrorPayload::Custom, span),
        // ADR-082: the CFFI Tier1 rejection is typed; this contract does
        // not build a C bridge, so it records the payload shape only.
        Cffi { span, .. } => (ErrorPayload::Custom, span),
        // ADR-067: the deref park request never surfaces through an
        // envelope (the VM turns it into a park slice); the typed
        // self-deref deadlock does surface and keeps its future id.
        FuturePark { span, .. } => (ErrorPayload::Custom, span),
        FutureDeadlock { future, span } => (ErrorPayload::FutureDeadlock(*future), span),
        Custom(_, span) => (ErrorPayload::Custom, span),
        // S2 普通函数化 (方案 A #622) + P0-5 ②: the perform request is an
        // internal control channel (converted at the VM call site); the
        // two Gate-3 ownership diagnostics and the P1-7 compile
        // diagnostics surface as Custom payloads in this harness-only
        // shape record (their contracts pin the structured text).
        PerformRequest(p) => (ErrorPayload::Custom, &p.span),
        // ADR-088 §3: the resume-with request is the same internal
        // control channel (converted at the VM call site, before any
        // user-visible surface).
        ResumeWithRequest { span, .. } => (ErrorPayload::Custom, span),
        // ADR-088 §2 / R-ERR-09: the abortive-handle refusal is a typed
        // program error; this contract records the payload shape only.
        EffectCannotResume { span } => (ErrorPayload::Custom, span),
        EffectContinuationWrongRun { span, .. } => (ErrorPayload::Custom, span),
        EffectContinuationWrongFiber { span, .. } => (ErrorPayload::Custom, span),
        CompilerDiagnostic { span, .. } => (ErrorPayload::Custom, span),
        // ADR-088 §5.1: the cancel-unwind error never surfaces through a
        // run envelope (the scheduler consumes it); the harness shape
        // record keeps it in the Custom family for exhaustiveness.
        FiberCancelled { span, .. } => (ErrorPayload::Custom, span),
        // ADR-088 §5.1: the cleanup's suspension refusal is a typed
        // program error (the cleanup may handle it); the harness shape
        // record keeps it in the Custom family for exhaustiveness.
        CleanupSuspensionRefused { span, .. } => (ErrorPayload::Custom, span),
        // ADR-088 §5.1 / ADR-091 §2.3: the extent refusals are typed
        // program errors (their contracts pin the structured text); the
        // harness shape record keeps them in the Custom family.
        ReleasedResourceReentered { span, .. }
        | InvalidExtentOptionCombination { span, .. } => (ErrorPayload::Custom, span),
    };
    (payload, context.span)
}

fn error_contract(
    source: &str,
    expected: ErrorPayload,
    output: &str,
    location: Option<(usize, usize)>,
    files: &[(&str, &str)],
) {
    for engine in ENGINES {
        let (ctx, io) = context(files);
        let error = execute(engine, &ctx, source).expect_err("program must fail");
        let (payload, span) = error_parts(&error);
        assert_eq!(payload, expected, "{engine:?}: {error:?}");
        assert_eq!(io.get_output(), output, "{engine:?} error output");
        if let Some(location) = location {
            let span = span.unwrap_or_else(|| panic!("{engine:?}: missing span: {error:?}"));
            assert_eq!((span.line, span.col), location, "{engine:?}: {error:?}");
            assert_eq!(
                ctx.source_map().source_name(span.source_id),
                SOURCE,
                "{engine:?}"
            );
        }
    }
}

fn uninitialized_contract(source: &str, expected_name: &str) {
    for engine in ENGINES {
        let (ctx, _) = context(&[]);
        let error = execute(engine, &ctx, source).expect_err("pending read must fail");
        match error {
            EvalError::UninitializedBinding {
                name,
                definition_site,
                span,
            } => {
                assert_eq!(name, expected_name, "{engine:?}: {source}");
                assert!(definition_site.is_some(), "{engine:?}: {source}");
                assert!(span.span.is_some(), "{engine:?}: {source}");
            }
            other => panic!("{engine:?}: {source} expected UninitializedBinding, got {other:?}"),
        }
    }
}

#[test]
fn runtime_errors_preserve_payload_and_location() {
    for (expression, expected) in [
        ("missing", ErrorPayload::Symbol("missing".into())),
        ("(/ 1 0)", ErrorPayload::DivisionByZero),
        ("(call 1)", ErrorPayload::NotFunction("integer 1".into())),
        // ADR-087 D1: a compound call head is refused as a typed
        // invalid-form at the head position (before the head even
        // evaluates); NotFunction stays the runtime payload for a
        // value-slot read like (call 1) above.
        ("(1 2)", ErrorPayload::InvalidForm),
        ("((fn (x) x))", ErrorPayload::Arity(1, 0)),
        ("(+ 1 \"x\")", ErrorPayload::Type("number", "string".into())),
    ] {
        error_contract(
            &format!("(println \"before\")\n{expression}"),
            expected,
            "before\n",
            Some((2, 1)),
            &[],
        );
    }
}

#[test]
fn reader_errors_preserve_category_and_location() {
    for (source, expected, location) in [
        ("42\n{:x}", ReaderError::OddMapElements, (2, 1)),
        ("42\n'", ReaderError::MissingQuoteExpr, (2, 1)),
    ] {
        // The public evaluator currently wraps reader failures in Custom.
        // Check the structured reader cause independently, never its message.
        let (ctx, _) = context(&[]);
        let source_id = ctx.source_map().register(SOURCE.into(), source.into());
        let reader_error = zio_core::reader::reader::read_program_with_source(source, source_id)
            .expect_err("malformed input");
        assert_eq!(reader_error.root_cause(), expected);
        let span = reader_error.span().expect("reader span");
        assert_eq!((span.line, span.col), location);
        assert_eq!(ctx.source_map().source_name(span.source_id), SOURCE);
        error_contract(source, ErrorPayload::Custom, "", Some(location), &[]);
    }
}

#[test]
fn conditional_and_local_definition_results() {
    contract(
        "(def n 40)\n\
         [(let ((n 1)) (def n 2) n) n\n\
          (cond ((< 1 0) :negative) ((= 1 0) :zero) (else :positive))\n\
          (cond (false 7))]",
        vector([
            Value::Integer(2),
            Value::Integer(40),
            Value::Keyword("positive".into()),
            Value::Nil,
        ]),
        "",
    );
    let source = format!("(cond {} (true 42) (else 99))", "(false 0) ".repeat(100));
    contract(&source, Value::Integer(42), "");
}

#[test]
fn equal_datum_syntax_keys_compile_deterministically() {
    let source = "(let ((n 0))\n\
                    (def result {(do (set! n (+ n 1)) :k) 10\n\
                                 (do (set! n (+ n 1)) :k) 20})\n\
                    [n (get result :k)])";
    let (first, _) = context(&[]);
    let module = bytecode::compile_source(&first, SOURCE, source).unwrap();
    let wire = bytecode::serialize_module(&module).unwrap();
    assert_eq!(
        bytecode::execute_module(&first, &module).unwrap(),
        integers(&[2, 20])
    );
    let (second, _) = context(&[]);
    let rebuilt = bytecode::compile_source(&second, SOURCE, source).unwrap();
    assert_eq!(bytecode::serialize_module(&rebuilt).unwrap(), wire);
    assert_eq!(
        bytecode::execute_module(&second, &rebuilt).unwrap(),
        integers(&[2, 20])
    );
}

#[test]
fn module_own_path_and_alias_prefixes_preserve_exports() {
    let files = [(
        "/contracts/local.zio",
        "(module local (export [exposed]))\n(def exposed 7)\n(def hidden 9)",
    )];
    for engine in ENGINES {
        let (ctx, io) = context(&files);
        // ADR-098 决定 5: `:as` is a qualified-access prefix — it lands
        // no bare name, so the retired `(get alias :x)` map read has no
        // binding behind it; the alias reads through `alias/name`.
        let source = "(def hidden 40)\n(require [local :as local-api :refer []])\n\
             [local/exposed local-api/exposed hidden]";
        let actual = execute(engine, &ctx, source)
            .unwrap_or_else(|error| panic!("{engine:?}: {source}\n{error:?}"));
        assert_eq!(actual, integers(&[7, 7, 40]), "{engine:?}: {source}");
        assert_eq!(io.get_output(), "", "{engine:?} output: {source}");
    }
}

#[test]
fn errors_inside_functions_keep_definition_locations() {
    error_contract(
        "(defun broken ()\n  (/ 1 0))\n(broken)",
        ErrorPayload::DivisionByZero,
        "",
        Some((2, 3)),
        &[],
    );
}

#[test]
fn nested_handlers_preserve_outer_error_binding() {
    contract(
        "(def *error* :outer)\n\
         [(try (try (/ 1 0) (catch division-by-zero (error \"replacement\")))\n\
            (catch error (string? *error*)))\n\
          *error*\n\
          (try (/ 1 0) (catch any 1) (catch division-by-zero 2))]",
        vector([
            Value::Boolean(true),
            Value::Keyword("outer".into()),
            Value::Integer(1),
        ]),
        "",
    );
}

#[test]
fn macro_effects_obey_entry_phase() {
    // VM-only per ADR-021: expansion effects land at compile time, the
    // expansion *results* at run time. (The AST and meta faces this test
    // used to compare against are no longer semantic authorities.)
    let source = "(println \"before\")\n\
                  (defmacro marker [] (println \"expand\") 7)\n\
                  (println (marker))";
    let (vm, vm_io) = context(&[]);
    let module = bytecode::compile_source(&vm, SOURCE, source).unwrap();
    assert_eq!(vm_io.get_output(), "expand\n", "compile-time effects");
    vm_io.clear_output();
    assert_eq!(bytecode::execute_module(&vm, &module).unwrap(), Value::Nil);
    assert_eq!(vm_io.get_output(), "before\n7\n", "runtime effects");
}

#[test]
fn mutual_tail_calls_and_variadic_rebinding() {
    contract(
        "(defun even-tail (n) (if (= n 0) true (odd-tail (- n 1))))\n\
         (defun odd-tail (n) (if (= n 0) false (even-tail (- n 1))))\n\
         (defun rest-tail (n &rest xs) (if (= n 0) xs (rest-tail (- n 1) 1 2)))\n\
         [(even-tail 1000) (odd-tail 1000) (rest-tail 1000 8)]",
        vector([
            Value::Boolean(true),
            Value::Boolean(false),
            Value::from_spine(Arc::new(im::vector![Value::Integer(1), Value::Integer(2)])),
        ]),
        "",
    );
}

#[test]
fn local_definitions_shadow_outer_bindings() {
    for source in [
        "(let ((x 1)) ((fn () (defun x () 2))) x)",
        "(let ((x 1)) ((fn () (def x 2))) x)",
        "(let ((x 1)) (let () (def x 2)) x)",
    ] {
        contract(source, Value::Integer(1), "");
    }
    contract(
        "(let ((x 1)) (defun x () 2) (call #'x))",
        Value::Integer(2),
        "",
    );
    contract("(defun f (x) (def x 2) x) (f 1)", Value::Integer(2), "");
    uninitialized_contract("(let ((x 1)) (let () (def x (+ x 1)) x))", "x");
    uninitialized_contract(
        "(let ((x 1)) (let () (defun f () x) (def before (call #'f)) (def x 2) [before (call #'f)]))",
        "x",
    );
    uninitialized_contract(
        "(def g 1) (let () (defun f () g) (def before (call #'f)) (def g 2) [before (call #'f)])",
        "g",
    );
    contract(
        "(let ((x 1)) (let () (if false (def x 2) nil) (set! x 3)) x)",
        Value::Integer(1),
        "",
    );
    contract(
        "(let ((x 1)) (let () (if true (def x 2) nil) (set! x 3)) x)",
        Value::Integer(1),
        "",
    );
}

#[test]
fn local_forward_definitions_share_bindings() {
    contract(
        "(let () (defun f () (call #'g)) (defun g () 7) (call #'f))",
        Value::Integer(7),
        "",
    );
    contract(
        "(let () (defun f () g) (def g 7) (call #'f))",
        Value::Integer(7),
        "",
    );
    contract(
        "(let ()\n\
           (defun even-local (n) (if (= n 0) true (call #'odd-local (- n 1))))\n\
           (defun odd-local (n) (if (= n 0) false (call #'even-local (- n 1))))\n\
           (call #'even-local 1000))",
        Value::Boolean(true),
        "",
    );
    for source in [
        "(let () (defun f () g) (if true (def g 7) nil) (call #'f))",
        "(let () (defun f () g) (do (def g 7)) (call #'f))",
        "(let () (defun f () g) `(,(def g 7)) (call #'f))",
        "(let () (defun f () g) `(,@(do (def g 7) [1])) (call #'f))",
        "(let () (defun f () g) `(,`(,(def g 7))) (call #'f))",
    ] {
        contract(source, Value::Integer(7), "");
    }
    contract(
        "(def g 1) (let () (defun f () g) `(`(,(def g 7))) (call #'f))",
        Value::Integer(1),
        "",
    );
}

#[test]
fn vm_non_tail_calls_return_and_unwind_without_rust_recursion() {
    let (ctx, _) = context(&[]);
    let source = "(defun descend (n) (if (= n 0) 0 (+ 1 (descend (- n 1)))))\n\
                  (defun fail-deep (n) (if (= n 0) (/ 1 0) (+ 1 (fail-deep (- n 1)))))\n\
                  [(descend 1000) (try (fail-deep 1000) (catch division-by-zero 42))]";
    assert_eq!(
        execute(Engine::Vm, &ctx, source).unwrap(),
        integers(&[1000, 42])
    );
}

#[test]
fn forward_bindings_are_present_but_uninitialized_until_definition() {
    for source in [
        "(let () g (def g 7))",
        "(let () (defun f () (call #'g)) (call #'f) (defun g () 7))",
    ] {
        uninitialized_contract(source, "g");
    }
}

#[test]
fn compiled_errors_keep_the_source_revision() {
    let source = "(/ 1 0)";
    let (ctx, _) = context(&[]);
    let module = bytecode::compile_source(&ctx, SOURCE, source).unwrap();
    let wire = bytecode::serialize_module(&module).unwrap();
    bytecode::compile_source(&ctx, SOURCE, "42").unwrap();
    for (runtime, artifact) in [(ctx, module), {
        let (restored, _) = context(&[]);
        bootstrap::eval_source(&restored, SOURCE, "42").unwrap();
        (restored, bytecode::deserialize_module(&wire).unwrap())
    }] {
        let error = bytecode::execute_module(&runtime, &artifact).unwrap_err();
        let (payload, span) = error_parts(&error);
        assert_eq!(payload, ErrorPayload::DivisionByZero);
        let span = span.expect("retained revision span");
        assert_eq!(
            (span.line, span.col, span.start.0, span.end.0),
            (1, 1, 0, 7)
        );
        let file = runtime
            .source_map()
            .get(span.source_id)
            .expect("registered revision");
        assert_eq!(file.name, SOURCE);
        assert_eq!(
            file.source, source,
            "must not point at newer same-name source"
        );
    }
}

#[test]
fn legacy_artifact_does_not_guess_error_source() {
    let (compiler, _) = context(&[]);
    let Value::Map(mut legacy) = bytecode::compile_source(&compiler, SOURCE, "(/ 1 0)").unwrap()
    else {
        panic!("compiled module must be a map");
    };
    std::sync::Arc::make_mut(&mut legacy).remove(&Value::Keyword("source".into()));
    let wire = bytecode::serialize_module(&Value::Map(legacy)).unwrap();
    let module = bytecode::deserialize_module(&wire).unwrap();
    let (runtime, _) = context(&[]);
    bootstrap::eval_source(&runtime, SOURCE, "42").unwrap();
    let error = bytecode::execute_module(&runtime, &module).unwrap_err();
    assert_eq!(error_parts(&error), (ErrorPayload::DivisionByZero, None));
}

#[test]
fn compiled_macro_errors_keep_definition_source() {
    let original = "(defmacro broken [] (/ 1 0))";
    let (ctx, _) = context(&[]);
    bytecode::compile_source(&ctx, SOURCE, original).unwrap();
    bootstrap::eval_source(&ctx, SOURCE, "42").unwrap();
    let error = bytecode::compile_source(&ctx, SOURCE, "(broken)").unwrap_err();
    let (payload, span) = error_parts(&error);
    assert_eq!(payload, ErrorPayload::DivisionByZero);
    let span = span.expect("macro definition source");
    assert_eq!((span.line, span.col), (1, 21));
    let file = ctx.source_map().get(span.source_id).unwrap();
    assert_eq!(file.name, SOURCE);
    assert_eq!(file.source, original);
}
