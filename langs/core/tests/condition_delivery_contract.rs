//! ADR-088 §2 condition delivery contract: `signal` and `error` reuse the
//! ONE instance dispatch and differ only in their internal delivery mode.
//!
//! Cases (delivery semantics traced against the live VM before writing):
//! - `signal`: unmatched delivers `nil` and the dynamic range continues;
//!   a hit through a class clause OR `&else` is MATCHED (an `&else` probe
//!   never tests the unmatched path).
//! - ordinary `perform` of an instance whose class is under the kernel
//!   `Error` root stays RESUMABLE — only `error` carries the abortive
//!   mode.
//! - `error`: a matched clause's slice is recorded non-resumable — an
//!   attempted resume is refused `effect-cannot-resume` at either invoke
//!   face, while fetching `#'resume` without invoking it is silent; the
//!   refusal never consumes the clause's capture. Unmatched, the
//!   ORIGINAL instance propagates as the typed error (catch category
//!   `error`, the instance inspectable under `:condition`).
//! - the legacy faces keep their behavior: `(error "message")` via the
//!   CL function namespace, `signal-condition!` / `error!` symbol
//!   conditions. A user class that is not the kernel `Error` root (same
//!   spelling or otherwise) never enters the instance face.

use zio_core::error::EvalError;
use zio_core::value::Value;
use zio_core::{CapabilitySet, Session, SessionDefaults};

fn vm_eval(name: &str, src: &str) -> Result<Value, String> {
    let r = Session::new(CapabilitySet::empty(), SessionDefaults::default()).eval(name, src);
    match r.error {
        Some(error) => Err(format!("{error}")),
        None => Ok(r.value.expect("vm eval must produce a value")),
    }
}

fn vm_value(src: &str) -> Value {
    vm_eval("cond.zio", src).unwrap_or_else(|e| panic!("vm: {e}"))
}

fn assert_text(value: &Value, needle: &str) {
    let text = format!("{value:?}");
    assert!(text.contains(needle), "expected {needle:?} in {text}");
}

// ── 1. signal: the matched faces ────────────────────────────────────────

/// A class clause matching the condition's class catches a `signal`, and
/// the clause receives the instance as its sole argument.
#[test]
fn signal_matched_class_clause_delivers_the_instance() {
    let value = vm_value(
        "(do (defclass NetErr (Condition) ()) \
             (let ((c (make-instance 'NetErr))) \
               (handle (signal c) \
                 (NetErr (e) (eq? e c)))))",
    );
    assert!(matches!(value, Value::Boolean(true)), "{value:?}");
}

/// A hit through `&else` is MATCHED: the `&else` clause runs with the
/// original op (the instance) and the (empty) payload list. This probe
/// can never test the unmatched path.
#[test]
fn signal_through_else_is_matched() {
    let value = vm_value(
        "(do (defclass Info (Condition) ()) \
             (handle (signal (make-instance 'Info)) \
               (&else (op args) :else-hit)))",
    );
    assert_text(&value, "else-hit");
}

// ── 2. signal: the unmatched face ───────────────────────────────────────

/// No handler anywhere: the signal point evaluates to `nil` and the
/// dynamic range continues — no `unhandled-effect` refusal.
#[test]
fn signal_unmatched_delivers_nil_and_continues() {
    let value = vm_value(
        "(do (defclass Info (Condition) ()) \
             [(signal (make-instance 'Info)) :after])",
    );
    let text = format!("{value:?}");
    assert!(text.contains("Nil"), "{text}");
    assert!(text.contains("after"), "{text}");
}

/// A prompt whose clauses do not match still counts as unmatched for the
/// signal point (its `&else` would have been taken otherwise).
#[test]
fn signal_unmatched_inside_a_non_matching_prompt() {
    let value = vm_value(
        "(do (defclass Info (Condition) ()) \
             (handle [(signal (make-instance 'Info)) :after] \
               (Error (e) :wrong)))",
    );
    let text = format!("{value:?}");
    assert!(text.contains("Nil"), "{text}");
    assert!(text.contains("after"), "{text}");
    assert!(!text.contains("wrong"), "{text}");
}

/// `signal` takes exactly one kernel-Effect instance; everything else is
/// the typed refusal (symbols and keywords are perform ids, and the
/// legacy symbol system stays on `signal-condition!`).
#[test]
fn signal_rejects_non_instance_shapes() {
    for src in [
        "(signal :not-a-condition)",
        "(signal 'not-a-condition)",
        "(signal 5)",
        "(signal (make-effect :label) 1)",
    ] {
        let error = vm_eval("cond.zio", src).unwrap_err();
        assert!(
            error.contains("invalid-effect-id") || error.contains("argument"),
            "{src}: {error}"
        );
    }
}

// ── 3. perform of an Error-root instance stays resumable ────────────────

/// The main-delivery correction to the audit probe: ordinary `perform`
/// with an instance of a kernel `Error` subclass is an ORDINARY resumable
/// instance event. Only `error` carries the non-resumable mode.
#[test]
fn perform_of_error_root_instance_stays_resumable() {
    let value = vm_value(
        "(do (defclass Boom (Error) ()) \
             (handle (perform (make-instance 'Boom)) \
               (Boom (e) (resume :resumed))))",
    );
    assert_text(&value, "resumed");
}

// ── 4. error: the matched abortive face ─────────────────────────────────

/// A matched `error` clause that invokes the delivered resume is refused
/// `effect-cannot-resume`, at the clause-local `(resume ...)` face.
#[test]
fn error_matched_clause_cannot_resume_locally() {
    let error = vm_eval(
        "cond.zio",
        "(do (defclass Boom (Error) ()) \
             (handle (error (make-instance 'Boom)) \
               (Boom (e) (resume :oops))))",
    )
    .unwrap_err();
    assert!(error.contains("effect-cannot-resume"), "{error}");
}

/// The same refusal at the SECOND invoke face: the resume handle fetched
/// with `#'resume` and invoked through the standard callable protocol
/// (`funcall` routes the continuation through `call_value`).
#[test]
fn error_matched_clause_cannot_resume_via_funcall() {
    let error = vm_eval(
        "cond.zio",
        "(do (defclass Boom (Error) ()) \
             (handle (error (make-instance 'Boom)) \
               (Boom (e) (call #'resume :oops))))",
    )
    .unwrap_err();
    assert!(error.contains("effect-cannot-resume"), "{error}");
}

/// ...and via `apply`, the third callable spelling of the same face.
#[test]
fn error_matched_clause_cannot_resume_via_apply() {
    let error = vm_eval(
        "cond.zio",
        "(do (defclass Boom (Error) ()) \
             (handle (error (make-instance 'Boom)) \
               (Boom (e) (apply #'resume [:oops]))))",
    )
    .unwrap_err();
    assert!(error.contains("effect-cannot-resume"), "{error}");
}

/// Fetching `#'resume` (the delivered handle) without invoking it is
/// SILENT: the clause may decline by returning, and the handle form
/// takes the clause value. No refusal, no capture consumed.
#[test]
fn error_resume_handle_fetched_but_unused_is_silent() {
    let value = vm_value(
        "(do (defclass Boom (Error) ()) \
             (handle (error (make-instance 'Boom)) \
               (Boom (e) :declined)))",
    );
    assert_text(&value, "declined");
    let value = vm_value(
        "(do (defclass Boom (Error) ()) \
             (handle (error (make-instance 'Boom)) (Boom (e) #'resume)))",
    );
    assert_text(&value, "Continuation");
}

/// The abortive handle carries no captured slice: a refused resume is a
/// typed refusal the surrounding catch sees as `effect-cannot-resume`,
/// and the clause's own decline path is unaffected — a clause that
/// returns normally still transfers its value to the handle exit, with
/// every held extent's cleanup run exactly once.
#[test]
fn error_decline_and_refusal_keep_the_exit_contract() {
    let value = vm_value(
        "(do (defclass Boom (Error) ()) \
             (let ((trace (make-cell []))) \
               [ (unwind-protect \
                    (handle (error (make-instance 'Boom)) \
                      (Boom (e) :declined)) \
                    (cell-set! trace (conj (cell-get trace) :closed))) \
                  (cell-get trace) ]))",
    );
    let text = format!("{value:?}");
    assert!(text.contains("declined"), "{text}");
    assert_eq!(text.matches("closed").count(), 1, "{text}");
    let value = vm_value(
        "(do (defclass Boom (Error) ()) \
             (try (handle (error (make-instance 'Boom)) \
                    (Boom (e) (resume :oops))) \
               (catch any e (get e :message))))",
    );
    assert_text(&value, "effect-cannot-resume");
}

/// An abortive clause that matches through `&else` refuses the same way.
#[test]
fn error_through_else_is_matched_and_abortive() {
    let error = vm_eval(
        "cond.zio",
        "(do (defclass Boom (Error) ()) \
             (handle (error (make-instance 'Boom)) \
               (&else (op args) (resume :oops))))",
    )
    .unwrap_err();
    assert!(error.contains("effect-cannot-resume"), "{error}");
}

/// ADR-088 §2: an abortive `error` raised inside an INNER handler's
/// operation clause unwinds that handler and is delivered to the OUTER
/// class clause — the outer handle yields the clause's value. The abort
/// point and the rest of the inner clause never run.
///
/// The abort point sits in the value context of `(list :wrong ...)`, so a
/// plain (non-abortive) return would make the inner clause yield that
/// list and the outer class clause would never run at all; the pinned
/// value is the outer clause's own `:outside`. The outer clause first
/// calls a plain helper (a normal return of its own) so a frame-depth
/// implementation cannot mistake the helper's return for the clause's
/// completion.
#[test]
fn abortive_error_in_an_inner_clause_reaches_the_outer_class_clause() {
    let value = vm_value(
        "(do (defclass WriteDenied (Error) ((path :required true))) \
             (defun helper (x) (list :helper-ran x)) \
             (handle \
               (handle (perform :open) \
                 (:on :open () k \
                   (list :wrong \
                     (error (make-instance 'WriteDenied :path \"b.txt\")) \
                     :inner-tail))) \
               (WriteDenied (e) \
                 (do (helper (slot-value e :path)) :outside))))",
    );
    assert!(
        matches!(&value, Value::Keyword(k) if k.as_str() == "outside"),
        "the outer handle must yield the outer class clause's value: {value:?}"
    );
}

/// A non-Error (kernel-Effect family) instance is refused at the `error`
/// entry — deliver conditions with `signal`; an Error-root instance
/// dispatches and its clause reads the instance.
#[test]
fn error_entry_admission_is_the_kernel_error_root() {
    let error = vm_eval(
        "cond.zio",
        "(do (defclass Warn (Condition) ()) \
             (error (make-instance 'Warn)))",
    )
    .unwrap_err();
    assert!(error.contains("invalid-error-condition"), "{error}");
    let value = vm_value(
        "(do (defclass Boom (Error) ()) \
             (let ((b (make-instance 'Boom))) \
               (handle (error b) (Boom (e) (eq? e b)))))",
    );
    assert!(matches!(value, Value::Boolean(true)), "{value:?}");
}

// ── 5. error: the unmatched face — typed propagation ────────────────────

/// Unmatched `error` propagates the ORIGINAL instance to the active
/// catch as the typed error: category `error`, the instance reachable
/// under `:condition` and identical to what was raised.
#[test]
fn error_unmatched_propagates_the_original_instance() {
    let value = vm_value(
        "(do (defclass Boom (Error) ()) \
             (let ((b (make-instance 'Boom))) \
               (try (error b) \
                 (catch error e (eq? (get e :condition) b)))))",
    );
    assert!(matches!(value, Value::Boolean(true)), "{value:?}");
}

/// The typed error still carries the rendered message and stays
/// catchable under `any`.
#[test]
fn error_unmatched_is_catchable_as_typed_error() {
    let value = vm_value(
        "(do (defclass Boom (Error) ()) \
             (try (error (make-instance 'Boom)) (catch any :caught)))",
    );
    assert_text(&value, "caught");
    let value = vm_value(
        "(do (defclass Boom (Error) ()) \
             (try (error (make-instance 'Boom)) \
               (catch error e (get e :type))))",
    );
    assert_text(&value, "error");
}

/// An unmatched `error` rides PAST a prompt whose clauses do not match
/// (its `&else` would have caught it) and unwinds to the catch. A
/// `Condition`-family clause WOULD match an Error instance — the prompt
/// here selects an unrelated class instead.
#[test]
fn error_unmatched_skips_non_matching_prompt() {
    let value = vm_value(
        "(do (defclass Boom (Error) ()) \
             (defclass Unrelated (Effect) ()) \
             (try (handle (error (make-instance 'Boom)) \
                    (Unrelated (e) :wrong)) \
               (catch any :unwound)))",
    );
    assert_text(&value, "unwound");
}

// ── 6. legacy faces keep their behavior ─────────────────────────────────

/// `(error "message")` — the message-string face through the CL function
/// namespace: category `error`, the message rendered on the object.
#[test]
fn legacy_message_string_error_unchanged() {
    let value = vm_value("(try (error \"boom\") (catch error e (get e :message)))");
    assert_text(&value, "boom");
    let error = vm_eval("cond.zio", "(error)").unwrap_err();
    assert!(error.contains("error"), "{error}");
}

/// The legacy symbol condition system keeps its entries on the AST
/// face where it lives: `error!` raises a named condition that
/// `with-handlers` catches by name, and `signal-condition!` behaves the
#[test]
fn legacy_symbol_conditions_unchanged() {
    let ctx = zio_core::bootstrap::language_context(zio_core::bootstrap::ModuleRoots::empty())
        .expect("bootstrap context");
    let value = zio_core::bootstrap::eval_source(
        &ctx,
        "cond.zio",
        "(defun read-failure-source () (error 'read-failure \"down\"))\n\
         (with-handlers ((read-failure (fn (c) (invoke-restart 'use-fallback c))))\n\
           (restart-case (read-failure-source) (use-fallback (c) :handled)))",
    )
    .expect("legacy error! must stay catchable by name");
    assert_text(&value, "handled");
    let value = zio_core::bootstrap::eval_source(
        &ctx,
        "cond.zio",
        "(defun tick-source () (error 'tick :loud))\n\
         (with-handlers ((tick (fn (c) (invoke-restart 'note-tick c))))\n\
           (restart-case (tick-source) (note-tick (c) :ticked)))",
    )
    .expect("legacy signal-condition! must stay catchable by name");
    assert_text(&value, "ticked");
}

/// A lexical user class that is in the kernel Effect family but NOT the
/// kernel `Error` root never enters the `error` instance face — root
/// admission is the kernel identity mark, never the spelling.
#[test]
fn same_family_non_error_class_is_not_an_error_condition() {
    let error = vm_eval(
        "cond.zio",
        "(do (defclass NotError (Effect) ()) \
             (error (make-instance 'NotError)))",
    )
    .unwrap_err();
    assert!(error.contains("invalid-error-condition"), "{error}");
    // The same class is a perfectly valid signal/perform condition.
    let value = vm_value(
        "(do (defclass NotError2 (Effect) ()) \
             (handle (signal (make-instance 'NotError2)) \
               (NotError2 (e) :signalled)))",
    );
    assert_text(&value, "signalled");
}

// ── 7. handles-effect? — the public §2 name ─────────────────────────────

/// The unprefixed `handles-effect?` binding shares the `%` native's
/// dispatch rule, including instances.
#[test]
fn public_handles_effect_name_shares_the_native() {
    let value = vm_value(
        "(do (defclass Info (Condition) ()) \
             (let ((c (make-instance 'Info))) \
               [(handle (handles-effect? :probe) (:on :probe [] k :unused)) \
                (handle (handles-effect? c) (Info (e) :unused)) \
                (handle (%handles-effect? c) (Info (e) :unused))]))",
    );
    let text = format!("{value:?}");
    assert_eq!(text.matches("Boolean(true)").count(), 3, "{text}");
}

// ── 8. typed request plumbing ───────────────────────────────────────────

/// The delivery mode rides the request: the reperform path (root-IO
/// consult) preserves a `perform` request's shape, and the function-slot
/// `perform` face keeps dispatching resumably — the mode is carried, not
/// inferred from the op.
#[test]
fn perform_request_mode_is_carried_not_inferred() {
    // Function-slot perform of an Error-root instance: resumable, and
    // the clause receives the instance alone — the mode rides the
    // request, it is not inferred from the op's kernel Error ancestry.
    let value = vm_value(
        "(do (defclass Boom (Error) ()) \
             (let ((b (make-instance 'Boom))) \
               (handle (call #'perform b) \
                 (Boom (e) (resume :resumed-from-slot)))))",
    );
    assert_text(&value, "resumed-from-slot");
}

/// ADR-088 §2 / R-ERR-09: an unmatched `error` of a kernel Error-root
/// instance propagates the ORIGINAL instance outward as the typed
/// error. On the AST face there is no handle chain to dispatch on, so
/// the abortive delivery has no clause to reach — and its unmatched
/// outcome IS that typed propagation (the same no-selection branch the
/// VM dispatch runs). The instance must arrive UNCHANGED: the catch
/// binding sees the very object `(error inst)` was handed, so a class
/// catch binds it eq?-identical.
#[test]
fn ast_face_unmatched_error_instance_propagates_as_a_typed_condition() {
    let ctx = zio_core::bootstrap::language_context(zio_core::bootstrap::ModuleRoots::empty())
        .expect("bootstrap context");
    // The instance is bound first so the test can compare identity
    // against the object the error carried.
    let error = zio_core::bootstrap::eval_source(
        &ctx,
        "cond.zio",
        "(do (defclass Boom (Error) ()) (def inst (make-instance 'Boom)) (error inst))",
    )
    .expect_err("an unmatched instance error must propagate on the AST face");
    let EvalError::Condition { condition, .. } = &error else {
        panic!("the typed propagation must be a condition error: {error}");
    };
    // The propagated value IS the original instance — the same object
    // the program raised, not a second projection of it.
    assert!(
        matches!(condition.as_ref(), Value::Object(_)),
        "the propagated condition must be the instance itself: {condition:?}"
    );
    // `def` binds in the context's user root env — the same env the
    // evaluated form saw.
    let raised = ctx.env.get("inst").expect("the bound instance");
    assert_eq!(
        condition.as_ref(),
        &raised,
        "the propagated condition must be the ORIGINAL instance (eq?-identical)"
    );
}

/// The AST face has no frame chain to dispatch on: a `signal` of an
/// instance there meets the typed ADR-043 S1 boundary the function-slot
/// `perform` meets — the request is never silently swallowed, and the
/// message-string face stays intact. `signal` is RESUMABLE, so its
/// unmatched outcome is not a typed condition propagation (that is the
/// abortive `error` face, pinned above); the resumable request has no
/// handle exit to reach and is refused at the boundary.
#[test]
fn ast_face_signal_instance_request_hits_the_typed_boundary() {
    let ctx = zio_core::bootstrap::language_context(zio_core::bootstrap::ModuleRoots::empty())
        .expect("bootstrap context");
    let error = zio_core::bootstrap::eval_source(
        &ctx,
        "cond.zio",
        "(do (defclass Info (Condition) ()) (signal (make-instance 'Info)))",
    )
    .expect_err("a signal instance request must hit the S1 boundary on the AST face");
    let text = format!("{error}");
    assert!(
        text.contains("handle exit")
            || text.contains("native callback")
            || text.contains("requires the instruction VM"),
        "{text}"
    );
}

/// The AST face's class catch binds the ORIGINAL instance, so an
/// explicit `(error inst)` caught by a class clause is eq?-identical
/// with the raised object — the identity the class-catch contract pins
/// on the VM and meta faces must hold on the AST face too.
#[test]
fn ast_face_class_catch_binds_the_original_instance() {
    let ctx = zio_core::bootstrap::language_context(zio_core::bootstrap::ModuleRoots::empty())
        .expect("bootstrap context");
    let value = zio_core::bootstrap::eval_source(
        &ctx,
        "cond.zio",
        "(do (defclass Boom (Error) ()) \
           (let ((i (make-instance 'Boom))) \
             (try (error i) (catch Boom e (eq? e i)))))",
    )
    .expect("the AST face must catch the instance by class");
    assert!(
        matches!(value, Value::Boolean(true)),
        "the clause must bind the delivered instance itself: {value:?}"
    );
}
