//! ADR-089 §2.3 contracts: `defassembly` / `with-assembly` on the
//! production VM entry — `bytecode::run_source`, the same entry the
//! CLI's `run_script` takes (the Assembly unit is a compile-face
//! construct; the AST face refuses both heads under the stage-0 rule).
//!
//! The rules this file pins, each as a minimal program:
//!
//! 1. **组合面** — one `defassembly` unit assembles its three lanes for
//!    exactly the `with-assembly` body: the `:syntax` tag lane expands
//!    raw blocks at compile time through the production syntax-frame
//!    seam, the `:layers` lane activates the layer identities captured
//!    at definition time, and the `:handlers` lane installs the
//!    first-class handler closures for the body's dynamic extent.
//! 2. **定义处解析** — the tag handlers resolve in the DEFINING unit at
//!    `defassembly` time; `with-assembly` installs the captured
//!    function VALUES, never names re-spliced into caller source, so a
//!    caller-side redefinition of the same name cannot re-bind an
//!    exported assembly.
//! 3. **装配序即优先序** — with several assemblies, a later assembly's
//!    tag shadows an earlier one's, its layer increment sits inside the
//!    earlier one's (its entries win), and its handlers install closer
//!    to the body; each form restores every lane on exit.
//! 4. **源跨度** — the tag lane receives the block's own data and the
//!    transferable provenance map (`:block`/`:body` spans), exactly as
//!    the production `with-syntax` seam wires it.
//! 5. **类型化拒绝** — an unknown assembly, a non-assembly value, a
//!    malformed or duplicated clause, an unbound tag handler, and a
//!    non-top-level `defassembly` are typed compile-time refusals; a
//!    raw block outside every assembly stays refused after one ran.
//! 6. **展开恢复** — an error unwinding through a `with-assembly` body
//!    pops the layer increment and the handler installs: base dispatch
//!    and the unhandled effect are back exactly.
use zio_core::bootstrap::{self, ModuleRoots};
use zio_core::error::EvalError;
use zio_core::value::Value;

fn ctx() -> zio_core::context::EvalContext {
    bootstrap::language_context(ModuleRoots::empty()).expect("bootstrap")
}

fn run(ctx: &zio_core::context::EvalContext, name: &str, source: &str) -> Result<Value, EvalError> {
    zio_core::bytecode::run_source(ctx, name, source)
}

fn run_ok(source: &str) -> Value {
    run(&ctx(), "assembly", source).expect("assembly program must compile and run")
}

fn run_setup(source: &str) -> zio_core::context::EvalContext {
    // Top-level defs land in the ambient environment, so the context a
    // unit defined into stays usable for later forms.
    let context = ctx();
    run(&context, "setup", source).expect("setup must run");
    context
}

fn run_err(source: &str) -> String {
    match run(&ctx(), "refusal", source) {
        Err(e) => format!("{e}"),
        Ok(v) => panic!("expected a typed refusal, got {v:?}\n{source}"),
    }
}

fn assert_unhandled_effect(err: &EvalError) {
    let text = err.to_string().to_lowercase();
    assert!(
        text.contains("unhandled") || text.contains("no handle"),
        "the unhandled effect must be the typed refusal, got: {err}"
    );
}

/// The shared compile-time tag-handler fixture: an ordinary function
/// that counts its assembly-time invocations and assembles a runtime
/// body echoing the block's own data.
const HANDLER: &str = r#"
(defvar zjs-runs 0)
(defun zjs-handler (tag params body spans)
  (do (set! zjs-runs (+ zjs-runs 1))
      (list 'fn params (list 'quote (list :assembled tag body)))))
"#;

// ── 1. 组合面：tag + layer + handler，退出即还原 ────────────────────
#[test]
fn one_assembly_composes_all_three_lanes_and_restores_them() {
    let source = format!(
        "{HANDLER}\n\
(defgeneric describe (x))\n\
(defmethod describe (x) \"base\")\n\
(deflayer Audit ())\n\
(defmethod describe (x) :in Audit \"audit\")\n\
(def pong-handler (handler (:ping (n) (resume (list :pong n)))))
(defassembly MockNet\n\
  (:syntax [(js zjs-handler)])\n\
  (:layers [Audit])\n\
  (:handlers [pong-handler]))\n\
(def probe\n\
  (with-assembly [MockNet]\n\
    [(describe 1)\n\
     (call #!<js (s n)> hello <!js># 1 2)\n\
     (perform :ping 7)]))\n\
(list probe zjs-runs (describe 1))\n"
    );
    let value = run_ok(&source);
    // Inside the assembly: the layer method wins, the raw block
    // assembled at compile time (zjs-runs == 1) and ran once, and the
    // first-class handler handled the effect. After the form: the base
    // method table is back.
    assert_eq!(
        format!("{value}"),
        r#"(["audit" (:assembled :js " hello ") (:pong 7)] 1 "base")"#,
        "all three lanes must assemble inside and restore outside: {value}"
    );
    // The handler lane restored too: the same effect is unhandled one
    // form later, on the context the unit defined into.
    let context = run_setup(&source);
    let err =
        run(&context, "unhandled", "(perform :ping 7)").expect_err("the handler lane must restore");
    assert_unhandled_effect(&err);
}

#[test]
fn the_tag_lane_restores_after_the_form() {
    let source = format!(
        "{HANDLER}\n\
(defassembly OnlyTag (:syntax [(js zjs-handler)]))\n\
(with-assembly [OnlyTag] (call #!<js (s n)> x <!js># 1 2))\n"
    );
    let context = run_setup(&source);
    let err = run(&context, "after", "#!<js (s n)> y <!js>#")
        .expect_err("a raw block outside every assembly must stay refused");
    assert!(
        err.to_string().contains("tag-not-assembled"),
        "the syntax frame must pop with the form, got: {err}"
    );
}

// ── 2. 定义处解析：捕获函数值，不向调用方拼名字 ──────────────────────

#[test]
fn the_tag_lane_pins_the_handler_value_captured_at_definition() {
    let source = r#"
(defun js-v1 (tag params body spans)
  (list 'fn params (list 'quote :v1)))
(defassembly PinA (:syntax [(js js-v1)]))
;; A caller-side (or later) redefinition of the same name must not
;; re-bind the exported assembly: with-assembly installs the function
;; VALUE captured when the defassembly form ran.
(defun js-v1 (tag params body spans)
  (list 'fn params (list 'quote :v2)))
(def probe (with-assembly [PinA] (call #!<js (s n)> x <!js># 1 2)))
probe
"#;
    let value = run_ok(source);
    assert_eq!(
        format!("{value}"),
        r#":v1"#,
        "the assembly must keep its definition-time handler: {value}"
    );
}

#[test]
fn a_same_named_user_function_cannot_shadow_the_lane_route() {
    // The emitted lane read resolves through the compiler-held
    // defsite-lane route (a marker head no source spelling can carry),
    // never through the user-visible namespace: a user function
    // sharing the mechanism's name — defined even before the
    // with-assembly compiles — must never receive the call, and the
    // real lanes must still assemble.
    let source = r#"
(defun compiler/assembly-lane (name key index) (error 'hijacked))
(def pong-handler (handler (:ping (n) (list :pong n))))
(defassembly Net (:handlers [pong-handler]))
(def probe (with-assembly [Net] (perform :ping 7)))
probe
"#;
    let value = run_ok(source);
    assert_eq!(
        format!("{value}"),
        r#"(:pong 7)"#,
        "the lane route must not resolve through user code: {value}"
    );
}

// ── 3. 装配序即优先序：多装配单元的前后覆盖与还原 ────────────────────

#[test]
fn several_assemblies_precede_in_order_and_restore() {
    let source = r#"
(defgeneric describe (x))
(defmethod describe (x) "base")
(deflayer A ()) (deflayer B ())
(defmethod describe (x) :in A "a")
(defmethod describe (x) :in B "b")
(defun js-a (tag params body spans) (list 'fn params (list 'quote :from-a)))
(defun js-b (tag params body spans) (list 'fn params (list 'quote :from-b)))
(defassembly NetA (:syntax [(js js-a)]) (:layers [A]))
(defassembly NetB (:syntax [(js js-b)]) (:layers [B]))
(def probe
  [(with-assembly [NetA] [(describe 1) (call #!<js (s n)> x <!js># 1 2)])
   (with-assembly [NetA NetB] [(describe 1) (call #!<js (s n)> x <!js># 1 2)])
   (with-assembly [NetB NetA] [(describe 1) (call #!<js (s n)> x <!js># 1 2)])
   (describe 1)])
probe
"#;
    let value = run_ok(source);
    // [NetA] sees A; [NetA NetB] sees the later assembly on every lane
    // (B's increment sits inside A's, js-b shadows js-a); [NetB NetA]
    // flips the winner back; after every form the base is restored.
    assert_eq!(
        format!("{value}"),
        r#"[["a" :from-a] ["b" :from-b] ["a" :from-a] "base"]"#,
        "assembly order must decide every lane's winner and restore: {value}"
    );
}

// ── 4. 源跨度：tag 通道收到块自身数据与可转移 provenance ─────────────

#[test]
fn the_tag_lane_sees_the_blocks_own_span() {
    let source = r#"
(defvar seen nil)
(defun zjs-handler (tag params body spans)
  (let ((datum (list :tag tag
                    :body body
                    :body-width (- (get (get spans :body) :end)
                                   (get (get spans :body) :start))
                    :block (if (get spans :block) :present :absent))))
    (do (set! seen datum)
        (list 'quote datum))))
(defassembly SpanNet (:syntax [(js zjs-handler)]))
(def probe (with-assembly [SpanNet] #!<js (s n)> raw text <!js>#))
seen
"#;
    let value = run_ok(source);
    assert_eq!(
        format!("{value}"),
        r#"(:tag :js :body " raw text " :body-width 10 :block :present)"#,
        "the assembled block must carry its own transferable spans: {value}"
    );
}

// ── 5. 类型化拒绝 ───────────────────────────────────────────────────

#[test]
fn an_unknown_assembly_is_a_typed_compile_refusal() {
    let err = run_err("(with-assembly [Missing] 1)");
    assert!(
        err.contains("assembly Missing is not defined"),
        "got: {err}"
    );
}

#[test]
fn a_non_assembly_value_is_refused() {
    let err = run_err("(def not-assembly 1)\n(with-assembly [not-assembly] 1)");
    assert!(err.contains("is not a defassembly value"), "got: {err}");
}

#[test]
fn an_unknown_clause_is_refused() {
    let err = run_err("(defassembly Bad (:nope []))");
    assert!(
        err.contains("is not one of :syntax :tags :layers :handlers"),
        "got: {err}"
    );
}

#[test]
fn a_duplicated_clause_is_refused() {
    let err = run_err("(defassembly D (:layers []) (:layers []))");
    assert!(err.contains("appears twice"), "got: {err}");
}

#[test]
fn an_unbound_tag_handler_is_refused_at_the_definition() {
    let err = run_err("(defassembly Bad (:syntax [(js absent-handler)]))");
    assert!(err.contains("absent-handler is not bound"), "got: {err}");
}

#[test]
fn a_non_spec_tag_entry_is_refused_not_swallowed() {
    let err = run_err(
        "(defun h (tag params body spans) nil)\n\
         (defassembly Bad (:syntax [(js h extra)]))",
    );
    assert!(
        err.contains("spec must be (tag handler)"),
        "the unsettled sub-tracks must be refused, not swallowed: {err}"
    );
}

#[test]
fn a_nested_defassembly_is_refused() {
    let err = run_err("(defun f () (defassembly Inner (:layers [])))");
    assert!(
        err.contains("top-level definition"),
        "the assembly value must be reachable at with-assembly compile time: {err}"
    );
}

#[test]
fn a_non_name_entry_is_refused() {
    let err = run_err("(with-assembly [42] 1)");
    assert!(err.contains("must be assembly names"), "got: {err}");
}

// ── 6. 展开恢复：错误穿过装配体，各通道精确还原 ──────────────────────

#[test]
fn an_error_unwinding_through_the_body_restores_every_lane() {
    let source = r#"
(defgeneric describe (x))
(defmethod describe (x) "base")
(deflayer Audit ())
(defmethod describe (x) :in Audit "audit")
(def pong-handler (handler (:ping (n) (list :pong n))))
(defassembly Net (:layers [Audit]) (:handlers [pong-handler]))
(def caught
  (try
    (with-assembly [Net]
      (error 'boom))
    (catch any e :caught)))
[(describe 1) caught]
"#;
    let value = run_ok(source);
    assert_eq!(
        format!("{value}"),
        r#"["base" :caught]"#,
        "the unwind must pop the layer increment and the handler install: {value}"
    );
    let context = run_setup(source);
    let err = run(&context, "after-unwind", "(perform :ping 7)")
        .expect_err("the handler lane must restore on the unwind path too");
    assert_unhandled_effect(&err);
}

/// ADR-088 §1 (prompt completion): a `:handlers` clause that returns
/// WITHOUT calling its resume continuation completes the prompt — the
/// `with-assembly` body's value IS the clause result and the body's
/// remaining forms (the suffix) never run. This is the same completion
/// the `handle` prompt and the plain `with-handler` entry give, and it
/// is NOT a decline: the suffix is abandoned, not resumed. All three
/// lanes still unload: the layer increment closes (the base method is
/// back outside) and the handler installs deactivate (the same effect
/// is unhandled one form later).
#[test]
fn an_assembly_abort_completes_with_the_clause_result_and_unloads_every_lane() {
    let source = r#"
(defgeneric describe (x))
(defmethod describe (x) "base")
(deflayer Audit ())
(defmethod describe (x) :in Audit "audit")
(def pong-handler (handler (:ping (n) (list :pong n))))
(defassembly Net (:layers [Audit]) (:handlers [pong-handler]))
(def aborted
  (with-assembly [Net]
    [(describe 1)
     (perform :ping 7)
     (list :suffix-never-runs)]))
aborted
"#;
    let value = run_ok(source);
    assert_eq!(
        format!("{value}"),
        r#"(:pong 7)"#,
        "the abort must complete the prompt with the clause result, suffix abandoned: {value}"
    );
    let context = run_setup(source);
    let outside = run(&context, "outside", "(describe 1)").expect("describe outside");
    assert_eq!(
        format!("{outside}"),
        r#""base""#,
        "the layer lane must unload on the completion path: {outside}"
    );
    let err = run(&context, "after-abort", "(perform :ping 7)")
        .expect_err("the handler lane must restore on the completion path too");
    assert_unhandled_effect(&err);
}

// ── 7. 声明版本一致性：compile→redefine→execute / wire ───────────────
// The settled ADR-089 §2.3 discipline: ONE verified declaration read
// per referenced assembly, ALL before the first dynamic lane opens, and
// every dynamic lane read takes that verified declaration. A
// definition-generation swap after compile therefore can never mix the
// baked tag expansion of one generation with the dynamic lanes of
// another: the frame refuses, before any lane opens, with the typed
// version incompatibility — never a mixed observation, never a later
// symbol-not-found. Filter: `probe_compile`.

const PROBE_COMMON: &str = r#"
(defgeneric describe (x))
(defmethod describe (x) "base")
(deflayer L ())
"#;

const PROBE_DEF_A: &str = r#"
(defun tag-a (tag params body spans)
  (list 'fn params (list 'quote (list :assembled :a tag body))))
(def pong-a (handler (:ping (n) (resume (list :pong :a n)))))
(defmethod describe (x) :in L "a")
(defassembly Net (:syntax [(js tag-a)]) (:layers [L]) (:handlers [pong-a]))
"#;

const PROBE_DEF_B: &str = r#"
(defun tag-b (tag params body spans)
  (list 'fn params (list 'quote (list :assembled :b tag body))))
(def pong-b (handler (:ping (n) (resume (list :pong :b n)))))
(deflayer L2 ())
(defmethod describe (x) :in L2 "b")
(defassembly Net (:syntax [(js tag-b)]) (:layers [L2]) (:handlers [pong-b]))
"#;

const PROBE_CONSUMER: &str = r#"
(def probe
  (with-assembly [Net]
    [(call #!<js (s n)> x <!js># 1 2)
     (describe 1)
     (perform :ping 7)]))
probe
"#;

/// Same context: compile the consumer under generation A, execute,
/// swap the definition generation (new tag handler, new handler
/// value, new layer method, redefined assembly), execute the SAME
/// compiled module again. The re-execution refuses BEFORE any lane
/// opens: the compiled pin names generation A's declaration and the
/// live declaration is generation B — the typed version
/// incompatibility, never a mixed observation, never a later
/// symbol-not-found.
#[test]
fn probe_compile_redefine_execute_same_context_refuses_the_swapped_generation() {
    let context = ctx();
    run(&context, "probe-common-a", PROBE_COMMON).expect("common defs");
    run(&context, "probe-def-a", PROBE_DEF_A).expect("generation A");
    let module = zio_core::bytecode::compile_source(&context, "probe-consumer", PROBE_CONSUMER)
        .expect("the consumer must compile");
    let under_a = zio_core::bytecode::execute_module(&context, &module)
        .expect("the module must execute under generation A");
    assert_eq!(
        format!("{under_a}"),
        r#"[(:assembled :a :js " x ") "a" (:pong :a 7)]"#,
        "generation A must assemble end to end: {under_a}"
    );
    run(&context, "probe-def-b", PROBE_DEF_B).expect("generation B");
    let err = zio_core::bytecode::execute_module(&context, &module)
        .expect_err("the re-execution must refuse the swapped declaration version");
    let text = err.to_string().to_lowercase();
    assert!(
        text.contains("incompatible assembly version"),
        "the refusal must be the typed version incompatibility, got: {err}"
    );
}

/// The same swap across a wire boundary: compiled under generation A,
/// serialized, then executed in a FRESH context whose assembly is
/// generation B. The trusted-head lane native re-registers at
/// mechanism initialization, so the fresh execute resolves the marker
/// head with NO new wire mechanism — reusing the existing
/// serialize/deserialize module path — but the declaration pin was
/// minted against a process-local declaration (a script env has no
/// digest-backed durable identity): the fresh execute refuses with the
/// typed identity incompatibility BEFORE any lane opens, never a
/// later symbol-not-found and never a mixed generation.
#[test]
fn probe_wire_fresh_context_refuses_the_process_local_declaration_pin() {
    let context = ctx();
    run(&context, "probe-common-a", PROBE_COMMON).expect("common defs");
    run(&context, "probe-def-a", PROBE_DEF_A).expect("generation A");
    let module = zio_core::bytecode::compile_source(&context, "probe-consumer", PROBE_CONSUMER)
        .expect("the consumer must compile");
    let wire = zio_core::bytecode::serialize_module(&module).expect("the module must serialize");
    let fresh = ctx();
    run(&fresh, "probe-common-b", PROBE_COMMON).expect("fresh common defs");
    run(&fresh, "probe-def-b", PROBE_DEF_B).expect("fresh generation B");
    let restored = zio_core::bytecode::deserialize_module(&wire).expect("the wire must restore");
    let err = zio_core::bytecode::execute_module(&fresh, &restored)
        .expect_err("the wire module must refuse its process-local declaration pin");
    let text = err.to_string().to_lowercase();
    assert!(
        text.contains("incompatible assembly version"),
        "the refusal must be the typed version incompatibility, got: {err}"
    );
    assert!(
        text.contains("not portable"),
        "a process-local declaration identity must be the stated refusal, got: {err}"
    );
}

/// 同次执行重绑定：INSIDE the open frame the binding is swapped for a
/// user-constructed map wearing a defassembly's field names. The frame
/// must not notice: the tag lane was baked at compile time and the
/// dynamic lanes were read from the ONE verified declaration the
/// pre-check returned, so the raw block, the layer dispatch, and the
/// effect all still behave per the compiled generation — no mixing of
/// the expanded lexical/tag behavior with a later substitution.
#[test]
fn a_mid_frame_rebind_cannot_mix_into_the_open_frame() {
    let context = ctx();
    run(&context, "probe-common-a", PROBE_COMMON).expect("common defs");
    run(&context, "probe-def-a", PROBE_DEF_A).expect("generation A");
    let module = zio_core::bytecode::compile_source(
        &context,
        "mid-frame-rebind",
        r#"
(def probe
  (with-assembly [Net]
    [(do (set! Net {:zio--assembly true :name 'Net
                    :syntax [] :tags [] :layers [] :handlers []})
         :rebound)
     (call #!<js (s n)> x <!js># 1 2)
     (describe 1)
     (perform :ping 7)]))
probe
"#,
    )
    .expect("the consumer must compile");
    let value = zio_core::bytecode::execute_module(&context, &module)
        .expect("the open frame must stay on its verified declaration");
    assert_eq!(
        format!("{value}"),
        r#"[:rebound (:assembled :a :js " x ") "a" (:pong :a 7)]"#,
        "a mid-frame rebind must not mix into the open frame: {value}"
    );
}

/// The NEXT reference after that rebind refuses the forged map: the
/// pre-check resolves the live binding, which is no longer a
/// declaration object at all — a typed refusal, never a field match,
/// never a silent pass.
#[test]
fn the_next_reference_after_a_rebind_refuses_the_forged_map() {
    let context = ctx();
    run(&context, "probe-common-a", PROBE_COMMON).expect("common defs");
    run(&context, "probe-def-a", PROBE_DEF_A).expect("generation A");
    let module = zio_core::bytecode::compile_source(
        &context,
        "rebind-then-reference",
        r#"
(def first-frame
  (with-assembly [Net]
    (set! Net {:zio--assembly true :name 'Net
               :syntax [] :tags [] :layers [] :handlers []})))
(def second-frame
  (with-assembly [Net] (perform :ping 7)))
second-frame
"#,
    )
    .expect("the consumer must compile (both frames pin generation A)");
    let err = zio_core::bytecode::execute_module(&context, &module)
        .expect_err("the next reference must refuse the rebound map");
    let text = err.to_string().to_lowercase();
    assert!(
        text.contains("is not a defassembly value"),
        "the forged map must be refused by type, not by fields: {err}"
    );
}

/// 相同名新声明：after the generation swap, the NEW declaration is the
/// legitimate one — a freshly compiled consumer (pinned at compile time
/// against generation B) assembles end to end with B on every lane.
/// Only stale pins refuse; same-name redefinition keeps working for new
/// references.
#[test]
fn a_freshly_compiled_reference_binds_the_new_declaration() {
    let context = ctx();
    run(&context, "probe-common-a", PROBE_COMMON).expect("common defs");
    run(&context, "probe-def-a", PROBE_DEF_A).expect("generation A");
    run(&context, "probe-def-b", PROBE_DEF_B).expect("generation B");
    let module = zio_core::bytecode::compile_source(&context, "probe-consumer-b", PROBE_CONSUMER)
        .expect("the consumer must compile against generation B");
    let value = zio_core::bytecode::execute_module(&context, &module)
        .expect("the new declaration must serve new references");
    assert_eq!(
        format!("{value}"),
        r#"[(:assembled :b :js " x ") "b" (:pong :b 7)]"#,
        "a freshly compiled reference must assemble generation B end to end: {value}"
    );
}

/// 既有合法路径：a TRUE copy of the binding is the SAME declaration
/// object (a `Value::Object` clone shares the cell), so rebinding the
/// name through a copy keeps the registration valid — the identity
/// check accepts what IS the declaration and refuses only what is not.
#[test]
fn a_true_copy_of_the_binding_stays_the_registered_declaration() {
    let value = run_ok(
        r#"
(def pong-handler (handler (:ping (n) (resume (list :pong n)))))
(defassembly Net (:handlers [pong-handler]))
(def Net-copy Net)
(def Net Net-copy)
(def probe (with-assembly [Net] (perform :ping 7)))
probe
"#,
    );
    assert_eq!(
        format!("{value}"),
        r#"(:pong 7)"#,
        "a copy of the declaration must keep its registration: {value}"
    );
}
