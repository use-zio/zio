//! ADR-088 §5.1 / ADR-091 §2.3 contract: `%with-extent` — the VM's extent
//! primitive with `:cleanup` / `:reentry` policy, its shared release token,
//! and the typed refusals.
//!
//! Each test pins one observable from the four-cell table: `:once` ×
//! `:allow` discharges the exit hook at most once across re-entry,
//! `:each-exit` × `:allow` replays the entry hook (the dynamic-wind cell),
//! `:once` × `:deny` refuses re-entry after release with
//! `continuation-reentered-released-resource` before any hook or resource
//! side effect, and `:each-exit` × `:deny` is refused before install with
//! `invalid-extent-option-combination`.

use std::sync::Arc;

use zio_core::error::EvalError;
use zio_core::value::Value;
use zio_core::{CapabilitySet, Session, SessionDefaults};

fn session() -> Session {
    Session::new(CapabilitySet::empty(), SessionDefaults::default())
}

fn eval(s: &Session, name: &str, src: &str) -> Value {
    let r = s.eval(name, src);
    assert!(r.error.is_none(), "{name} failed: {:?}", r.error);
    r.value.unwrap()
}

fn items(out: &Value) -> im::Vector<Value> {
    match out {
        Value::Vector(v) => (**v).clone(),
        other => panic!("expected vector, got {other}"),
    }
}

const PRELUDE: &str = r#"(def trace [])
   (def note (fn [x] (set! trace (conj trace x)) nil))"#;

/// `:once` × `:allow` — the unwind-protect cell: the exit hook discharges
/// at most once per shared release token. The escape released nothing (the
/// first exit was the normal one); the re-entry reinstates the extent with
/// the token already discharged, so the resumed exit runs no hook again.
#[test]
fn once_extent_discharges_after_exactly_once_across_reentry() {
    let s = session();
    let out = eval(
        &s,
        "once-allow",
        &format!(
            r#"(do {PRELUDE}
             (def k nil)
             (def stage 0)
             (def r (%with-extent {{:cleanup :once :reentry :allow
                                    :after (fn [] (funcall note :exit))}}
                    (do (call-cc (fn [c] (set! k c))) (funcall note :body-end) :first)))
             (set! stage (+ stage 1))
             (if (= stage 1) (funcall k :reentry) nil)
             [trace r])"#
        ),
    );
    let v = items(&out);
    assert_eq!(
        v[0],
        Value::Vector(Arc::new(zio_core::im::vector![
            Value::Keyword("body-end".into()),
            Value::Keyword("exit".into()),
            Value::Keyword("body-end".into()),
        ])),
        "the exit hook runs once across escape and re-entry: {out}"
    );
    assert_eq!(v[1], Value::Keyword("first".into()));
}

/// `:each-exit` × `:allow` — the dynamic-wind cell through `%with-extent`:
/// a true re-entry replays the entry hook, every real exit runs the exit
/// hook, and suspend/resume paths run neither.
#[test]
fn each_exit_extent_replays_entry_hook_on_reentry() {
    let s = session();
    let out = eval(
        &s,
        "each-exit-allow",
        &format!(
            r#"(do {PRELUDE}
             (def saved nil)
             (def r (%with-extent {{:cleanup :each-exit :reentry :allow
                                    :before (fn [] (funcall note :enter))
                                    :after (fn [] (funcall note :exit))}}
                    (call-cc (fn [c] (do (set! saved c) :body)))))
             (if (= r :body) (funcall saved :resumed) nil)
             trace)"#
        ),
    );
    assert_eq!(
        out,
        Value::Vector(Arc::new(zio_core::im::vector![
            Value::Keyword("enter".into()),
            Value::Keyword("exit".into()),
            Value::Keyword("enter".into()),
            Value::Keyword("exit".into()),
        ])),
        "escape runs exit, re-entry replays entry, resumed exit runs exit: {out}"
    );
}

/// `:once` × `:deny` — the exclusive-resource cell. After the release, a
/// re-entry of the captured full continuation is refused at the invoke
/// point with the typed category, BEFORE any hook or resource side
/// effect: the release hook does not run a second time and the body never
/// restarts.
#[test]
fn deny_extent_refuses_reentry_after_release() {
    let s = session();
    let out = eval(
        &s,
        "once-deny",
        &format!(
            r#"(do {PRELUDE}
             (def k nil)
             (def r (%with-extent {{:cleanup :once :reentry :deny
                                    :after (fn [] (funcall note :release))}}
                    (do (call-cc (fn [c] (set! k c))) (funcall note :body-end))))
             (def outcome
               (try (do (funcall k :reentry) :resumed)
                 (catch continuation-reentered-released-resource e (get e :type))))
             [trace outcome])"#
        ),
    );
    let v = items(&out);
    assert_eq!(
        v[0],
        Value::Vector(Arc::new(zio_core::im::vector![
            Value::Keyword("body-end".into()),
            Value::Keyword("release".into()),
        ])),
        "the refusal runs no hook and no body: {out}"
    );
    assert_eq!(
        v[1],
        Value::String("continuation-reentered-released-resource".into()),
        "the refusal carries its typed catch category: {out}"
    );
}

/// `:once` × `:deny` — the same UNRELEASED activation may continue within
/// its owner: a common-prefix invocation (the extent is live at the invoke
/// site) neither refuses nor runs any hook, and the later real exit still
/// releases exactly once.
#[test]
fn deny_extent_lets_the_owner_continue_while_unreleased() {
    let s = session();
    let out = eval(
        &s,
        "once-deny-owner",
        &format!(
            r#"(do {PRELUDE}
             (def k nil)
             (def stage 0)
             (def r (%with-extent {{:cleanup :once :reentry :deny
                                    :after (fn [] (funcall note :release))}}
                    (do (call-cc (fn [c] (do (set! k c) :captured)))
                        (set! stage (+ stage 1))
                        (if (= stage 1) (funcall k :reentry) nil)
                        (funcall note :body-end)
                        :done)))
             [trace r stage])"#
        ),
    );
    let v = items(&out);
    assert_eq!(
        v[0],
        Value::Vector(Arc::new(zio_core::im::vector![
            Value::Keyword("body-end".into()),
            Value::Keyword("release".into()),
        ])),
        "the owner's continue runs no hook; the real exit releases once: {out}"
    );
    assert_eq!(v[1], Value::Keyword("done".into()));
    assert_eq!(v[2], Value::Integer(2));
}

/// `:each-exit` × `:deny` is not a legal extent: refused before install —
/// before the body and before any hook — with its own typed category.
#[test]
fn invalid_extent_option_combination_is_refused_before_install() {
    let s = session();
    let out = eval(
        &s,
        "each-exit-deny",
        &format!(
            r#"(do {PRELUDE}
             (def outcome
               (try (%with-extent {{:cleanup :each-exit :reentry :deny
                                    :after (fn [] (funcall note :exit))}}
                      (funcall note :body))
                 (catch invalid-extent-option-combination e (get e :type))))
             [trace outcome])"#
        ),
    );
    let v = items(&out);
    assert_eq!(
        v[0],
        Value::Vector(Arc::new(zio_core::im::vector![])),
        "nothing but the rejection handler ran: {out}"
    );
    assert_eq!(
        v[1],
        Value::String("invalid-extent-option-combination".into()),
        "the refusal carries its typed catch category: {out}"
    );
}

/// The AST evaluator is stage-0 mechanism only: `%with-extent` there is a
/// typed rejection, not a second semantic surface.
#[test]
fn ast_surface_rejects_with_extent() {
    let ctx = zio_core::bootstrap::language_context(zio_core::bootstrap::ModuleRoots::empty())
        .expect("bootstrap");
    let r = zio_core::interpreter::eval_source(
        &ctx,
        "ast.zio",
        "(%with-extent {:cleanup :once :after (fn [] nil)} :body)",
    );
    assert!(
        r.is_err(),
        "the meta-circular/AST surface must reject %with-extent instead of faking it: {:?}",
        r.ok()
    );
}

/// The instructions survive the wire: a compiled module with extents
/// round-trips through the portable format and still runs its policy.
#[test]
fn wire_roundtrip_preserves_extents() {
    use zio_core::{bootstrap, bytecode};

    let src = r#"(def trace [])
                  (def note (fn [x] (set! trace (conj trace x)) nil))
                  (def r (%with-extent {:cleanup :once :reentry :deny
                                        :after (fn [] (funcall note :release))}
                           (do (funcall note :body) :body)))
                  [trace r]"#;
    let io = std::sync::Arc::new(zio_core::io::BufferIoHost::default());
    let ctx = bootstrap::language_context_with_io(bootstrap::ModuleRoots::empty(), io)
        .expect("bootstrap");
    let compiled = bytecode::compile_source(&ctx, "extent.zio", src).expect("compile");
    let wire = bytecode::serialize_module(&compiled).expect("serialize");
    let module = bytecode::deserialize_module(&wire).expect("deserialize");
    let out = bytecode::execute_module(&ctx, &module).expect("execute");
    let v = match &out {
        Value::Vector(v) => v.clone(),
        other => panic!("expected vector, got {other}"),
    };
    assert_eq!(
        v[0],
        Value::Vector(Arc::new(zio_core::im::vector![
            Value::Keyword("body".into()),
            Value::Keyword("release".into()),
        ])),
    );
    assert_eq!(v[1], Value::Keyword("body".into()));
}

/// The wire-loaded refusal stays typed: a deserialized module whose
/// `:once` × `:deny` extent is re-entered after release refuses with the
/// same category as the freshly compiled one.
#[test]
fn wire_loaded_extent_keeps_the_deny_refusal() {
    use zio_core::{bootstrap, bytecode};

    let src = r#"(def k nil)
                  (def outcome nil)
                  (def first-pass
                    (%with-extent {:cleanup :once :reentry :deny
                                   :after (fn [] (set! outcome :released))}
                      (do (call-cc (fn [c] (set! k c))) :body)))
                  (def refused
                    (try (do (funcall k :reentry) :resumed)
                      (catch continuation-reentered-released-resource e :refused)))
                  [first-pass outcome refused]"#;
    let io = std::sync::Arc::new(zio_core::io::BufferIoHost::default());
    let ctx = bootstrap::language_context_with_io(bootstrap::ModuleRoots::empty(), io)
        .expect("bootstrap");
    let compiled = bytecode::compile_source(&ctx, "extent-deny.zio", src).expect("compile");
    let wire = bytecode::serialize_module(&compiled).expect("serialize");
    let module = bytecode::deserialize_module(&wire).expect("deserialize");
    let out = bytecode::execute_module(&ctx, &module).expect("execute");
    let v = match &out {
        Value::Vector(v) => v.clone(),
        other => panic!("expected vector, got {other}"),
    };
    assert_eq!(v[0], Value::Keyword("body".into()));
    assert_eq!(v[1], Value::Keyword("released".into()));
    assert_eq!(v[2], Value::Keyword("refused".into()));
}

/// The typed refusal surfaces as `EvalError::ReleasedResourceReentered`
/// when no catch clause handles it.
#[test]
fn uncaught_deny_refusal_surfaces_typed() {
    let s = session();
    let r = s.eval(
        "once-deny-uncaught",
        r#"(do
             (def k nil)
             (def r (%with-extent {:cleanup :once :reentry :deny
                                   :after (fn [] nil)}
                    (do (call-cc (fn [c] (set! k c))) :body)))
             (funcall k :reentry))"#,
    );
    let error = r.error.expect("re-entry after release must be refused");
    assert!(
        matches!(error, EvalError::ReleasedResourceReentered { .. }),
        "expected the typed refusal, got {error:?}"
    );
}

// ── Extents across fibers, suspension and effects (ADR-088 §5.1 × ADR-067)

/// Park → wake runs neither hook: the frozen activation (ADR-032 shape)
/// keeps the extent live but untouched, the wake resumes the perform
/// point INSIDE the extent, and the real exit still discharges exactly
/// once.
#[test]
fn park_wake_runs_no_extent_hook_and_the_real_exit_still_releases_once() {
    let s = session();
    let out = eval(
        &s,
        "park-wake-extent",
        &format!(
            r#"(do {PRELUDE}
             (def sched (scheduler-new))
             (def r nil)
             (scheduler-spawn! sched (fn []
               (set! r (%with-extent {{:cleanup :once :reentry :allow
                                       :after (fn [] (funcall note :exit))}}
                        (do (perform 'sleep 1) (funcall note :resumed) :done)))))
             (scheduler-run! sched)
             [trace r])"#
        ),
    );
    let v = items(&out);
    assert_eq!(
        v[0],
        Value::Vector(Arc::new(zio_core::im::vector![
            Value::Keyword("resumed".into()),
            Value::Keyword("exit".into()),
        ])),
        "the park→wake cycle runs no hook; the real exit releases once: {out}"
    );
    assert_eq!(v[1], Value::Keyword("done".into()));
}

/// A scope cancellation that harvests a fiber parked inside an extent
/// releases it exactly once on the cancellation unwind — the fiber never
/// runs again, so no second discharge is even possible.
#[test]
fn cancellation_releases_the_extent_exactly_once() {
    let s = session();
    let out = eval(
        &s,
        "cancel-extent",
        &format!(
            r#"(do {PRELUDE}
             (def sched (scheduler-new))
             (def scope (scope-new sched 0))
             (scheduler-spawn! sched (fn []
               (scope-enter! sched scope)
               (%with-extent {{:cleanup :once :reentry :allow
                               :after (fn [] (funcall note :exit))}}
                  (do (funcall note :body) (perform 'yield) (funcall note :never)))))
             (scheduler-spawn! sched (fn []
               (scope-cancel! sched scope)
               (funcall note :canceler)))
             (scheduler-run! sched)
             trace)"#
        ),
    );
    assert_eq!(
        out,
        Value::Vector(Arc::new(zio_core::im::vector![
            Value::Keyword("body".into()),
            Value::Keyword("canceler".into()),
            Value::Keyword("exit".into()),
        ])),
        "the harvested fiber's extent discharges once, its body never resumes: {out}"
    );
}

/// A body exception unwinds through the extent: the real exit consumes
/// the token and runs the hook once, then the error surfaces normally.
#[test]
fn body_exception_still_releases_the_extent_once() {
    let s = session();
    let out = eval(
        &s,
        "body-error-extent",
        &format!(
            r#"(do {PRELUDE}
             (def outcome
               (try (%with-extent {{:cleanup :once :reentry :allow
                                    :after (fn [] (funcall note :exit))}}
                      (do (funcall note :body) (error "boom")))
                 (catch any e :caught)))
             [trace outcome])"#
        ),
    );
    let v = items(&out);
    assert_eq!(
        v[0],
        Value::Vector(Arc::new(zio_core::im::vector![
            Value::Keyword("body".into()),
            Value::Keyword("exit".into()),
        ])),
        "the body error takes the real exit exactly once: {out}"
    );
    assert_eq!(v[1], Value::Keyword("caught".into()));
}

/// A failing exit hook surfaces its own error AFTER the token was
/// consumed, so the extent stays released: a later re-entry of a
/// continuation captured inside is refused with the typed category.
#[test]
fn failing_after_hook_leaves_the_extent_released() {
    let s = session();
    let out = eval(
        &s,
        "hook-error-extent",
        &format!(
            r#"(do {PRELUDE}
             (def k nil)
             (def outcome
               (try (%with-extent {{:cleanup :once :reentry :deny
                                    :after (fn [] (error "hook-failed"))}}
                      (do (call-cc (fn [c] (set! k c))) (funcall note :body) :body-value))
                 (catch any e :caught)))
             (def reentry
               (try (do (funcall k :again) :resumed)
                 (catch continuation-reentered-released-resource e :refused)))
             [trace outcome reentry])"#
        ),
    );
    let v = items(&out);
    assert_eq!(
        v[0],
        Value::Vector(Arc::new(zio_core::im::vector![Value::Keyword(
            "body".into()
        )])),
        "the hook error surfaces after the token was consumed: {out}"
    );
    assert_eq!(v[1], Value::Keyword("caught".into()));
    assert_eq!(
        v[2],
        Value::Keyword("refused".into()),
        "the consumed token refuses the re-entry despite the hook failure: {out}"
    );
}

/// A clause that declines (never resumes k) still settles the extents
/// its slice jumped over: DeliverPending's transfer into the handle exit
/// unwinds the abandoned slice and runs the exit hook exactly once.
#[test]
fn declined_effect_clause_still_settles_the_slice_extent() {
    let s = session();
    let out = eval(
        &s,
        "decline-extent",
        &format!(
            r#"(do {PRELUDE}
             (def r (handle (%with-extent {{:cleanup :once :reentry :allow
                                            :after (fn [] (funcall note :exit))}}
                             (perform 'boom))
                       ('boom () :declined)))
             [trace r])"#
        ),
    );
    let v = items(&out);
    assert_eq!(
        v[0],
        Value::Vector(Arc::new(zio_core::im::vector![Value::Keyword(
            "exit".into()
        )])),
        "the declined slice's extent is abandoned, not leaked: {out}"
    );
    assert_eq!(v[1], Value::Keyword("declined".into()));
}

/// The first synchronous resume completes the slice — its real exit
/// consumes a `:deny` extent's token — and the SECOND resume of the same
/// effect continuation is refused with the typed category.
#[test]
fn second_effect_resume_of_a_released_deny_extent_is_refused() {
    let s = session();
    let out = eval(
        &s,
        "double-resume-extent",
        &format!(
            r#"(do {PRELUDE}
             (def r (handle (%with-extent {{:cleanup :once :reentry :deny
                                            :after (fn [] (funcall note :exit))}}
                             (do (funcall note :body) (perform 'op) :slice-done))
                       ('op ()
                         (do (resume :first)
                           (try (resume :second)
                             (catch continuation-reentered-released-resource e
                               :refused-2nd))))))
             [trace r])"#
        ),
    );
    let v = items(&out);
    assert_eq!(
        v[0],
        Value::Vector(Arc::new(zio_core::im::vector![
            Value::Keyword("body".into()),
            Value::Keyword("exit".into()),
        ])),
        "the first resume takes the real exit; nothing runs on the second: {out}"
    );
    assert_eq!(
        v[1],
        Value::Keyword("refused-2nd".into()),
        "the second resume is refused at the invoke point: {out}"
    );
}

/// A live `:deny` extent never crosses fibers: while its owner fiber is
/// parked inside the extent, another fiber's invocation of the captured
/// continuation is refused at the invoke point — before any transfer —
/// and the owner later exits normally, releasing exactly once.
#[test]
fn cross_fiber_remount_of_a_live_deny_extent_is_refused() {
    let s = session();
    let out = eval(
        &s,
        "cross-fiber-extent",
        &format!(
            r#"(do {PRELUDE}
             (def sched (scheduler-new))
             (def k nil)
             (def hijack nil)
             (def out nil)
             (scheduler-spawn! sched (fn []
               (set! out (%with-extent {{:cleanup :once :reentry :deny
                                         :after (fn [] (funcall note :exit))}}
                          (do (call-cc (fn [c] (set! k c)))
                              (perform 'sleep 1)
                              :a-done)))))
             (scheduler-spawn! sched (fn []
               (set! hijack
                 (try (funcall k :hijack)
                   (catch continuation-reentered-released-resource e :refused-foreign)))))
             (scheduler-run! sched)
             [trace out hijack])"#
        ),
    );
    let v = items(&out);
    assert_eq!(
        v[0],
        Value::Vector(Arc::new(zio_core::im::vector![Value::Keyword(
            "exit".into()
        )])),
        "the refused remount runs no hook; the owner's real exit releases once: {out}"
    );
    assert_eq!(v[1], Value::Keyword("a-done".into()));
    assert_eq!(
        v[2],
        Value::Keyword("refused-foreign".into()),
        "another fiber cannot re-mount the live exclusive activation: {out}"
    );
}

/// An extent that declares no `:after` exits cleanly — the absent exit
/// hook is `nil` and runs nothing — while the legacy `dynamic-wind`
/// keeps its established parameter error for a `nil` thunk.
#[test]
fn nil_after_extent_exits_cleanly_but_legacy_dynamic_wind_keeps_its_error() {
    let s = session();
    let out = eval(
        &s,
        "nil-after-extent",
        &format!(
            r#"(do {PRELUDE}
             (def r (%with-extent {{:cleanup :once :reentry :allow}}
                      (do (funcall note :body) :value)))
             (def legacy
               (try (dynamic-wind nil (fn [] :inner) nil)
                 (catch any e :nil-thunk-refused)))
             [trace r legacy])"#
        ),
    );
    let v = items(&out);
    assert_eq!(
        v[0],
        Value::Vector(Arc::new(zio_core::im::vector![Value::Keyword(
            "body".into()
        )])),
        "the absent exit hook runs nothing: {out}"
    );
    assert_eq!(v[1], Value::Keyword("value".into()));
    assert_eq!(
        v[2],
        Value::Keyword("nil-thunk-refused".into()),
        "the legacy dynamic-wind keeps its nil-parameter error: {out}"
    );
}

// ── invalid-option diagnostics (compile face) ────────────────────────
//
// ADR-088 §5.1 pins the option vocabulary to `:cleanup` × `:reentry` ×
// `:before` × `:after`. Anything else must be a typed compile-time
// refusal carrying the form's span — never a host panic. The historical
// defect: the diagnostic was raised from tail position of the parse
// `loop` inside the bootstrap compiler's own `zc-with-extent`, so the
// AST loop machinery deferred it as a tail call and the process died
// with exit 101 ("cannot convert TailCall … to Value") before any
// diagnostic surfaced.

fn compile_refusal(src: &str) -> EvalError {
    let io = std::sync::Arc::new(zio_core::io::BufferIoHost::default());
    let ctx = zio_core::bootstrap::language_context_with_io(
        zio_core::bootstrap::ModuleRoots::empty(),
        io,
    )
    .expect("bootstrap");
    zio_core::bytecode::compile_source(&ctx, "extent-option.zio", src)
        .expect_err("the invalid option must be refused at compile time")
}

/// The task's reproduction, verbatim: an unsupported `:on-exit` key is a
/// stable typed diagnostic naming the key and the known vocabulary, with
/// a span that locates the form — not a fresh-process panic.
#[test]
fn unknown_option_is_a_located_refusal_not_a_panic() {
    let error = compile_refusal("(%with-extent {:on-exit (fn [] nil)} :body)");
    let message = error.to_string();
    assert!(
        message.contains("unknown %with-extent option :on-exit"),
        "diagnostic must name the offending key: {message}"
    );
    assert!(
        message.contains(":cleanup :reentry :before :after"),
        "diagnostic must list the known options: {message}"
    );
    let span = error
        .span_context()
        .span
        .unwrap_or_else(|| panic!("refusal must carry a span: {message}"));
    assert_eq!(
        (span.line, span.col),
        (1, 1),
        "span must locate the %with-extent form: {message}"
    );
}

/// A non-keyword option key is refused before the vocabulary check.
#[test]
fn non_keyword_option_key_is_refused() {
    let error = compile_refusal("(%with-extent {\"on-exit\" (fn [] nil)} :body)");
    let message = error.to_string();
    assert!(
        message.contains("option keys must be keywords"),
        "{message}"
    );
}

/// Out-of-vocabulary `:cleanup` and `:reentry` values each get their own
/// axis-specific refusal.
#[test]
fn out_of_vocabulary_policy_values_are_refused_per_axis() {
    for (src, fragment) in [
        (
            "(%with-extent {:cleanup :sometimes} :body)",
            ":cleanup must be :each-exit or :once",
        ),
        (
            "(%with-extent {:reentry :maybe} :body)",
            ":reentry must be :allow or :deny",
        ),
    ] {
        let error = compile_refusal(src);
        let message = error.to_string();
        assert!(
            message.contains(fragment),
            "{src}: expected {fragment:?}, got {message}"
        );
    }
}

/// The full legal combination — both policy axes and both hooks —
/// compiles and runs on the instruction face.
#[test]
fn full_legal_combination_compiles_and_runs() {
    let io = std::sync::Arc::new(zio_core::io::BufferIoHost::default());
    let ctx = zio_core::bootstrap::language_context_with_io(
        zio_core::bootstrap::ModuleRoots::empty(),
        io.clone(),
    )
    .expect("bootstrap");
    let value = zio_core::bytecode::run_source(
        &ctx,
        "extent-legal.zio",
        "(%with-extent {:cleanup :each-exit :reentry :allow
                        :before (fn [] nil) :after (fn [] nil)}
           :ran)",
    )
    .expect("the full legal combination must compile and run");
    assert_eq!(value, Value::Keyword("ran".into()));
}
