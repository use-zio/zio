//! VM chapter contract: how a call lands in a frame (language-design
//! chapter 7,「一次加法经过哪些帧？」).
//!
//! The chapter plan accepts frame depth only where real frames or
//! events are observable — and here both observation ports watch the
//! ADR-021 authority face:
//!
//! 1. **The wire shows the tail-position decision.** The same function
//!    name, two bodies: the accumulator recursion ends in
//!    `[:tail-call 2]`; the non-tail recursion recurses through
//!    `[:call 1]` while its outer consumer `+` still compiles as a
//!    tail call — tail position follows the consumer, not the
//!    recursion. The wire round-trips through the loader.
//! 2. **The teaching port shows real frames.** `TeachingCall.depth` is
//!    the live frame count at the call: a tail recursion keeps it flat
//!    (the frame transfers), a non-tail recursion climbs one per
//!    level, and returns unwind it in the opposite order. Every event
//!    carries the source line/col of its site.
//! 3. **Script and REPL are one compiled path.** ADR-021: the REPL
//!    compiles each input through the same `run_source` a script uses
//!    into the ambient context — the same definitions yield the same
//!    values on both faces.
//!
//! A capture closes the set: the wire records what a closure captures
//! and where the body reads it (`capture 0` before the call).

use std::sync::{Arc, Mutex};

use zio_core::bootstrap::{ModuleRoots, language_context};
use zio_core::bytecode;
use zio_core::observer::TeachingObserver;
use zio_core::value::Value;
use zio_core::im::vector;

// ── helpers ─────────────────────────────────────────────────────

const SUM_TAIL: &str = "(defn sum [n acc]\n  (if (= n 0)\n      acc\n      (sum (- n 1) (+ acc n))))\n";
const SUM_PLAIN: &str = "(defn sum [n]\n  (if (= n 0)\n      0\n      (+ n (sum (- n 1)))))\n";

fn context() -> zio_core::context::EvalContext {
    language_context(ModuleRoots::empty()).expect("bootstrap")
}

/// The op keyword of a wire instruction (`[:tail-call 2]` →
/// "tail-call").
fn op(instruction: &Value) -> String {
    let Value::Vector(items) = instruction else {
        panic!("instruction is not a vector: {instruction}");
    };
    match items.iter().next() {
        Some(Value::Keyword(k)) => k.clone(),
        other => panic!("instruction head is not a keyword: {other:?}"),
    }
}

fn op_arg(instruction: &Value) -> Option<Value> {
    let Value::Vector(items) = instruction else {
        panic!("instruction is not a vector: {instruction}");
    };
    items.iter().nth(1).cloned()
}

/// The function record named `name` in a compiled module value; the
/// compiler leaves inner `fn` bodies nameless, so `None` matches the
/// record whose name field is absent.
fn function_named(module: &Value, name: Option<&str>) -> Value {
    let Value::Map(map) = module else {
        panic!("module is not a map");
    };
    let Value::Vector(functions) = map
        .get(&Value::Keyword("functions".into()))
        .unwrap_or_else(|| panic!("module has no functions"))
    else {
        panic!("functions is not a vector");
    };
    functions
        .iter()
        .find(|f| {
            let Value::Map(record) = f else { return false };
            let name_field = record.get(&Value::Keyword("name".into()));
            match (name, name_field) {
                (Some(want), Some(Value::String(have))) => have == want,
                (None, None | Some(Value::Nil)) => true,
                _ => false,
            }
        })
        .unwrap_or_else(|| panic!("no function matching name {name:?} in the module"))
        .clone()
}

fn code_of(function: &Value) -> Vec<Value> {
    let Value::Map(record) = function else {
        panic!("function record is not a map");
    };
    let Value::Vector(code) = record
        .get(&Value::Keyword("code".into()))
        .unwrap_or_else(|| panic!("function record has no code"))
    else {
        panic!("code is not a vector");
    };
    code.iter().cloned().collect()
}

fn count_ops(code: &[Value], name: &str, arg: Option<&Value>) -> usize {
    code.iter()
        .filter(|instruction| {
            op(instruction) == name
                && match arg {
                    None => true,
                    Some(expected) => op_arg(instruction).as_ref() == Some(expected),
                }
        })
        .count()
}

// ── 1. the wire shows the tail-position decision ────────────────

#[test]
fn the_wire_shows_tail_versus_non_tail_recursion() {
    let ctx = context();

    // The program includes its own top-level call so the module executes
    // to a value; the `sum` function record under inspection is the same
    // either way.
    let tail_module = bytecode::compile_source(
        &ctx,
        "sum-tail.zio",
        &format!("{SUM_TAIL}(sum 6 0)"),
    )
    .expect("tail");
    let plain_module = bytecode::compile_source(
        &ctx,
        "sum-plain.zio",
        &format!("{SUM_PLAIN}(sum 6)"),
    )
    .expect("plain");

    // The wire is the portable face: it must round-trip through the
    // loader byte-identically (the same canonical property self-build
    // compares).
    let tail_wire = bytecode::serialize_module(&tail_module).expect("serialize tail");
    let plain_wire = bytecode::serialize_module(&plain_module).expect("serialize plain");
    let tail_round = bytecode::deserialize_module(&tail_wire).expect("tail wire parses back");
    let plain_round = bytecode::deserialize_module(&plain_wire).expect("plain wire parses back");
    assert_eq!(
        tail_wire,
        bytecode::serialize_module(&tail_round).expect("re-serialize tail"),
        "tail wire is canonical"
    );
    assert_eq!(
        plain_wire,
        bytecode::serialize_module(&plain_round).expect("re-serialize plain"),
        "plain wire is canonical"
    );

    // Tail recursion: the recursive call is the body's tail —
    // `[:tail-call 2]`, and no one-argument plain call exists (the
    // only plain calls are the two-argument helpers =, -, +).
    let tail_sum = code_of(&function_named(&tail_module, Some("sum")));
    assert_eq!(
        count_ops(&tail_sum, "tail-call", Some(&Value::Integer(2))),
        1,
        "the recursive call compiles as a tail call: {:?}",
        tail_sum
    );
    assert_eq!(
        count_ops(&tail_sum, "call", Some(&Value::Integer(1))),
        0,
        "no one-argument plain call in the tail variant"
    );

    // Non-tail recursion: the recursive call feeds `+`, so it compiles
    // as a plain one-argument call while the OUTER `+` call — the
    // body's tail — still compiles as a tail call. Tail position
    // follows the consumer, not the recursion.
    let plain_sum = code_of(&function_named(&plain_module, Some("sum")));
    assert_eq!(
        count_ops(&plain_sum, "call", Some(&Value::Integer(1))),
        1,
        "the recursive call compiles as a plain call: {:?}",
        plain_sum
    );
    assert_eq!(
        count_ops(&plain_sum, "tail-call", Some(&Value::Integer(2))),
        1,
        "the outer + consumer is still in tail position"
    );

    // Same answers on both variants.
    assert_eq!(
        bytecode::execute_module(&ctx, &tail_module).expect("run tail"),
        Value::Integer(21),
        "sum 6 0"
    );
    assert_eq!(
        bytecode::execute_module(&ctx, &plain_module).expect("run plain"),
        Value::Integer(21),
        "sum 6"
    );
}

// ── 2. the teaching port shows real frames ──────────────────────

#[derive(Default)]
struct FrameRecording {
    calls: Mutex<Vec<(String, usize, usize, usize, bool)>>, // name, line, col, depth, tail
    returns: Mutex<Vec<(usize, String)>>,                   // depth, value_kind
}

impl TeachingObserver for FrameRecording {
    fn on_teaching_call(
        &self,
        event: &zio_core::observer::TeachingCall,
    ) {
        self.calls.lock().unwrap().push((
            event.name.clone(),
            event.line,
            event.col,
            event.depth,
            event.tail,
        ));
    }

    fn on_teaching_return(&self, event: &zio_core::observer::TeachingReturn) {
        self.returns
            .lock()
            .unwrap()
            .push((event.depth, event.value_kind.clone()));
    }
}

#[test]
fn the_teaching_port_shows_frame_depth_and_tail_flag() {
    // Tail recursion: one plain call from the entry frame, then every
    // recursive step TRANSFERS that one frame. The observer attaches
    // AFTER compilation so the events are the program's own execution,
    // not the reader/compiler machinery the run also runs.
    let recording = Arc::new(FrameRecording::default());
    let ctx = context();
    let module = bytecode::compile_source(
        &ctx,
        "sum-tail.zio",
        &format!("{SUM_TAIL}(sum 6 0)"),
    )
    .expect("compile");
    ctx.observation.attach_teaching(recording.clone());
    bytecode::execute_module(&ctx, &module).expect("run");

    let calls = recording.calls.lock().unwrap().clone();
    let sum_calls: Vec<_> = calls.iter().filter(|(name, ..)| name == "sum").collect();
    // n + 1 invocations: the entry's call plus one transfer per step.
    assert_eq!(
        sum_calls.len(),
        7,
        "one event per invocation of sum: {calls:?}"
    );
    let (name, _line, _col, depth0, tail0) = sum_calls[0];
    assert_eq!(name, "sum");
    assert!(!tail0, "the entry frame's call is not a tail call");
    let entry_depth = depth0;
    for &(name, line, col, depth, tail) in sum_calls.iter().skip(1) {
        assert_eq!(name, "sum");
        assert!(tail, "every recursive step is a tail call");
        assert_eq!(
            *depth,
            entry_depth + 1,
            "every step reports the one transferred frame: flat ({calls:?})"
        );
        // Source map: the recursive call site, line 4 col 7 of the
        // fixed source above.
        assert_eq!((*line, *col), (4, 7), "the call site is the source map's");
    }

    // Returns: the transferred frame closes exactly ONCE at one below
    // the entry depth — the recursion's steps never stack frames — and
    // nothing ever closes deeper. The entry frame's own return closes
    // at the entry depth itself.
    let returns = recording.returns.lock().unwrap().clone();
    let integer_returns: Vec<usize> = returns
        .iter()
        .filter(|(_, kind)| kind == "number")
        .map(|&(depth, _)| depth)
        .collect();
    assert_eq!(
        integer_returns
            .iter()
            .filter(|&&depth| depth == entry_depth + 1)
            .count(),
        1,
        "one return from the one transferred frame: {returns:?}"
    );
    assert!(
        integer_returns
            .iter()
            .all(|&depth| depth <= entry_depth + 1),
        "a tail recursion never returns from a deeper frame: {returns:?}"
    );
}

#[test]
fn the_teaching_port_shows_non_tail_depth_climb() {
    // Non-tail recursion: every level pushes a frame — the depth
    // climbs one per level. The observer attaches AFTER compilation so
    // the events are the program's own execution.
    let recording = Arc::new(FrameRecording::default());
    let ctx = context();
    let module = bytecode::compile_source(&ctx, "sum-plain.zio", &format!("{SUM_PLAIN}(sum 6)"))
        .expect("compile");
    ctx.observation.attach_teaching(recording.clone());
    bytecode::execute_module(&ctx, &module).expect("run");

    let calls = recording.calls.lock().unwrap().clone();
    let sum_calls: Vec<_> = calls
        .iter()
        .filter(|(name, ..)| name == "sum")
        .map(|&(_, line, col, depth, tail)| (line, col, depth, tail))
        .collect();
    // n + 1 invocations: the entry's call plus one per level.
    assert_eq!(sum_calls.len(), 7, "one event per level: {sum_calls:?}");
    for (index, &(line, col, depth, tail)) in sum_calls.iter().enumerate() {
        assert!(!tail, "every recursive call is a plain call");
        assert_eq!(
            depth,
            sum_calls[0].2 + index,
            "depth climbs exactly one frame per level: {sum_calls:?}"
        );
        // Source map: the recursive call site (line 4 col 12) for
        // every level after the entry call (line 5 col 1).
        let expected = if index == 0 { (5, 1) } else { (4, 12) };
        assert_eq!((line, col), expected, "call site at level {index}");
    }

    // Unwind: the base-case frame closes at the climbed TOP (the
    // deepest depth), the entry frame at the entry depth. The levels
    // between close through the consumer's tail call — the wire's
    // `[:tail-call 2]` transfers the frame to the native `+`, whose
    // direct return never emits a Return event — which is exactly the
    // tail-position decision the wire showed, now observed at run time.
    let returns = recording.returns.lock().unwrap().clone();
    let integer_returns: Vec<usize> = returns
        .iter()
        .filter(|(_, kind)| kind == "number")
        .map(|&(depth, _)| depth)
        .collect();
    let entry_depth = sum_calls[0].2;
    assert_eq!(
        integer_returns,
        vec![entry_depth + 7, entry_depth],
        "base frame returns at the climbed top; entry at the bottom: {returns:?}"
    );
}

// ── 3. script and REPL are one compiled path ────────────────────

#[test]
fn script_and_repl_faces_agree_on_the_same_definitions() {
    let definition =
        "(defn sum [n acc] (if (= n 0) acc (sum (- n 1) (+ acc n))))";

    // Script face: one program, definitions then calls.
    let script_ctx = context();
    let script = bytecode::run_source(
        &script_ctx,
        "report.zio",
        &format!("{definition}\n[(sum 1000 0) (sum 10 0)]"),
    )
    .expect("script run");
    assert_eq!(
        script,
        Value::Vector(Arc::new(vector![
            Value::Integer(500_500),
            Value::Integer(55)
        ])),
        "the script face computes both totals"
    );

    // REPL face: the SAME definitions, one input at a time, into the
    // ambient context (named repl:N like the CLI does). Defs persist
    // across inputs because the context persists, not because the
    // source is re-read.
    let repl_ctx = context();
    bytecode::run_source(&repl_ctx, "repl:1", definition).expect("repl def");
    let first = bytecode::run_source(&repl_ctx, "repl:2", "(sum 1000 0)").expect("repl call 1");
    let second = bytecode::run_source(&repl_ctx, "repl:3", "(sum 10 0)").expect("repl call 2");
    assert_eq!((first, second), (Value::Integer(500_500), Value::Integer(55)));
}

// ── capture: the wire records what a closure reads ──────────────

#[test]
fn the_wire_records_what_a_closure_captures() {
    let source = "(defn make-adder [n]\n  (fn [x] (+ x n)))\n(def add5 (make-adder 5))\n(add5 37)\n";
    let ctx = context();
    let compiled = bytecode::compile_source(&ctx, "adder.zio", source).expect("compile");
    // Inspect the ARTIFACT shape: round-trip through the loader first
    // (the compiler's raw map carries captures as lists, not vectors).
    let module = bytecode::deserialize_module(&bytecode::serialize_module(&compiled).unwrap())
        .expect("wire parses back");

    // make-adder's body is a bare closure allocation in tail position.
    let maker = code_of(&function_named(&module, Some("make-adder")));
    assert_eq!(
        maker.iter().map(op).collect::<Vec<_>>(),
        vec!["closure".to_string(), "return".to_string()],
        "the maker allocates the closure and returns it: {maker:?}"
    );

    // The inner body captures the maker's first local (n) and reads it
    // with `capture 0` right before its (tail) call.
    let inner = function_named(&module, None);
    let Value::Map(record) = &inner else {
        panic!("function record is not a map");
    };
    let Value::Vector(captures) = record
        .get(&Value::Keyword("captures".into()))
        .unwrap_or_else(|| panic!("record has no captures"))
    else {
        panic!("captures is not a vector");
    };
    assert_eq!(
        captures.iter().count(),
        1,
        "the closure captures exactly one slot: {inner}"
    );
    let inner_code = code_of(&inner);
    assert_eq!(
        count_ops(&inner_code, "capture", Some(&Value::Integer(0))),
        1,
        "the body reads capture slot 0: {inner_code:?}"
    );
    assert_eq!(
        count_ops(&inner_code, "tail-call", Some(&Value::Integer(2))),
        1,
        "(+ x n) is the body's tail"
    );

    // And the capture works at call time, after the maker's frame is
    // long gone.
    assert_eq!(
        bytecode::execute_module(&ctx, &module).expect("run"),
        Value::Integer(42)
    );
}
