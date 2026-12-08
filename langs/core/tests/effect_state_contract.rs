//! ADR-088 §1.1 `&state` contract (RED — acceptance-first, isolated file).
//!
//! Per-activation state slots for effect handlers. The semantics pin on the
//! compiled VM face (handle/handler are VM-only per ADR-043 S1 / ADR-021).
//! Every test here is red until ADR-088 §1.1 lands:
//!
//! - `&state` bindings are per-install, parallel, left-to-right initforms
//!   evaluated in the construction lexical env and the install point's outer
//!   dynamic env; body and op-exprs cannot see them; clause bodies, their
//!   params (incl. `&optional`/`&key` initforms), `&result`/`&else` can.
//! - Clause `set!` updates the current activation's slots; each direct
//!   `(resume …)` forks independent branch slots from the current slots at
//!   the CALL point; an extracted `#'resume` handle freezes an independent
//!   seed at the EXTRACTION point and every funcall forks from that seed.
//! - Closures locate state by lexical binding + context identity: inside a
//!   branch derived from their source they map to the branch's slots
//!   (including closures created before the resume and their descendants);
//!   sibling-derived contexts never match and they fall back to their own
//!   original slot, which lives with the closure. Reinstalls of the same
//!   handler value mint new identities and cannot hijack.
//! - Normal mutable outer lexicals keep shared `Shared` semantics — never
//!   rolled back across resumes.
//!
//! Expected values below are traced from the adopted ADR-088 §1.1 rules
//! (docs/design/drafts/adr-088-effect-kernel-v2.org §1.1, §3.1 example 1).

use zio_core::bootstrap::{self, ModuleRoots};
use zio_core::error::EvalError;
use zio_core::value::Value;
use zio_core::{CapabilitySet, Session, SessionDefaults};

fn bootstrap_eval(name: &str, src: &str) -> Result<Value, EvalError> {
    let ctx = bootstrap::language_context(ModuleRoots::empty()).expect("language context");
    bootstrap::eval_source(&ctx, name, src)
}

fn vm_eval(name: &str, src: &str) -> Result<Value, String> {
    let r = Session::new(CapabilitySet::empty(), SessionDefaults::default()).eval(name, src);
    match r.error {
        Some(error) => Err(format!("{error}")),
        None => Ok(r.value.expect("vm eval must produce a value")),
    }
}

fn vm_value(src: &str) -> Value {
    vm_eval("state-c", src).unwrap_or_else(|e| panic!("vm: {e}"))
}

fn assert_text(value: &Value, needle: &str) {
    // The Zio printer's form, not Rust's Debug shape — expectations are
    // written as the language prints them ("(70 7)", "(:booted)").
    let text = format!("{value}");
    assert!(text.contains(needle), "expected {needle:?} in {text}");
}

// 1. Two installs of one first-class handler each start from 0
//    (ADR-088 §3.1 example 1, verbatim).
#[test]
fn two_installs_start_from_zero() {
    let v = vm_value(
        "(let ((op (make-effect :count)))
           (let ((h (handler
                      (&state ((acc 0)))
                      (op () (set! acc (+ acc 1)) (resume acc))
                      (&result (v) (list v)))))
             (list (with-handler h (fn () (perform op)))
                   (with-handler h (fn () (perform op))))))",
    );
    assert_text(&v, "(1)");
    assert_text(&v, "((1) (1))");
}

// 2. Initforms re-evaluate per install, left to right (side-effect log).
#[test]
fn initforms_reevaluate_per_install_left_to_right() {
    let v = vm_value(
        "(let* ((log nil) (note (fn (x) (set! log (cons x log)))))
           (let ((h (handler
                      (&state ((a (funcall note 1)) (b (funcall note 2))))
                      (:tick () (resume nil)))))
             (with-handler h (fn () (perform :tick)))
             (with-handler h (fn () (perform :tick)))
             log))",
    );
    // install 1: note 1, note 2; install 2: note 1, note 2 — cons prepends.
    assert_text(&v, "(2 1 2 1)");
}

// 3. Parallel bindings: an initform cannot see a sibling state name.
//    Constructing the first-class handler succeeds (initforms are
//    per-install); the REAL install evaluates them — a sibling
//    reference is an unbound variable there and the body never runs.
//    With an OUTER `a` in scope, `b`'s initform reads the outer `a`
//    (construction lexical scope), proving siblings are not visible
//    while the lexical chain is.
#[test]
fn initforms_are_parallel_sibling_reference_refused() {
    let source = "(let ((a 41))
                    (let ((h (handler
                               (&state ((a 1) (b (+ a 1))))
                               (:tick () (resume b)))))
                      (with-handler h (fn () (perform :tick)))))";
    let v = vm_value(source);
    // The install's b = outer a + 1 = 42 — the construction lexical
    // chain, never the sibling slot (that would be 2) and never the
    // install's own a = 1.
    assert_text(&v, "42");

    // No outer `a`: the install refuses with the unbound sibling.
    let err = vm_eval(
        "state-c",
        "(let ((h (handler
                    (&state ((a 1) (b (+ a 1))))
                    (:tick () (resume nil)))))
           (with-handler h (fn () (perform :tick))))",
    )
    .unwrap_err();
    assert!(err.contains("a"), "unexpected error: {err}");
}

// 4. The body and op-exprs cannot see the state (compile-time blindness).
#[test]
fn body_and_op_expr_cannot_see_state() {
    assert!(
        vm_eval(
            "state-c",
            "(handle acc (&state ((acc 0))) (:tick () (resume nil)))",
        )
        .is_err()
    );
    assert!(
        vm_eval(
            "state-c",
            "(handle (perform acc) (&state ((acc 0))) (acc () (resume nil)))",
        )
        .is_err()
    );
}

// 5. Duplicate simple names in one declaration are refused.
#[test]
fn duplicate_state_names_refused() {
    let err = vm_eval(
        "state-c",
        "(handle (perform :tick) (&state ((acc 0) (acc 1))) (:tick () (resume nil)))",
    )
    .unwrap_err();
    assert!(err.contains("duplicate"), "unexpected error: {err}");
}

// 6. Each direct resume forks an independent branch from the CURRENT
//    activation slots at the call point; branch slots never flow back.
#[test]
fn two_direct_resumes_fork_independent_branches() {
    let v = vm_value(
        "(handle (perform :step)
           (&state ((acc 0)))
           (:step ()
             (set! acc (+ acc 1))
             (let ((v1 (resume acc)))
               (set! acc (* acc 100))
               (let ((v2 (resume acc)))
                 (list v1 v2)))))",
    );
    assert_text(&v, "(1 100)");
}

// 7. Re-perform inside a branch resolves the clause to the branch's slots;
//    the branch chain accumulates 1, 2, 3.
#[test]
fn branch_chain_accumulates() {
    let v = vm_value(
        "(handle (do (perform :step) (perform :step) (perform :step))
           (&state ((acc 0)))
           (:step () (set! acc (+ acc 1)) (resume acc)))",
    );
    assert_text(&v, "3");
}

// 8. Vector binding form and free meta-clause position (prescan).
#[test]
fn vector_state_form_and_late_meta_clause() {
    assert_text(
        &vm_value(
            "(handle (perform :step) (&state [acc 0]) (:step () (set! acc (+ acc 1)) (resume acc)))",
        ),
        "1",
    );
    assert_text(
        &vm_value(
            "(handle (perform :step) (:step () (set! acc (+ acc 1)) (resume acc)) (&state ((acc 0))))",
        ),
        "1",
    );
}

// 9. CORRECTION-1 PIN — extraction-time seed vs live call-point fork.
//    `#'resume` is extracted while acc = 1; then acc = 9. The direct
//    `(resume acc)` forks the CURRENT slots (9 → branch counts 9,10);
//    the escaped alias forks its extraction seed (1 → branch counts 1,2).
#[test]
fn extracted_resume_seed_vs_direct_live_fork() {
    let v = vm_value(
        "(let ((alias nil))
           (let ((r (handle (do (perform :step) (perform :step))
                      (&state ((acc 0)))
                      (:step ()
                        (set! acc (+ acc 1))
                        (if (= acc 1)
                          (do (set! alias #'resume)
                              (set! acc 9)
                              (resume acc))
                          (resume acc))))))
             (list r (funcall alias nil))))",
    );
    assert_text(&v, "(10 2)");
}

// 10. Escaped alias after an aborting clause: the seed was frozen at
//     extraction (acc = 41 already applied); each funcall re-enters
//     independently and multi-shot.
#[test]
fn escaped_alias_after_abort_is_multi_shot_from_seed() {
    let v = vm_value(
        "(let ((alias nil))
           (let ((r (handle (perform :step)
                      (&state ((acc 0)))
                      (:step ()
                        (set! acc 41)
                        (set! alias #'resume)
                        :aborted))))
             (list r (funcall alias :reentered) (funcall alias :again))))",
    );
    assert_text(&v, "(:aborted :reentered :again)");
}

// 11. CONSTRAINT ② PIN — derived mapping folds EVERY effective ancestor
//     key onto the new cells. g1 is created in the activation context
//     (identity A); g2 in branch 1 (identity B1). Inside branch 3
//     (derived from branch 2, derived from branch 1) BOTH map through
//     the derived chain to branch 3's current cell (3, mutated by the
//     third invocation) — a lost or immediate-parent-only mapping would
//     fall back to origins (1 / 2) in-branch. After the extent both
//     fall back to their own origins (g1 → activation 1, g2 → branch-1
//     slot 2, untouched by branches 2/3).
#[test]
fn derived_mapping_maps_ancestor_closures_to_grandchild() {
    let v = vm_value(
        "(let ((g1 nil) (g2 nil) (out nil) (f1 false))
           (let ((r (handle (do (perform :step)
                                (perform :step)
                                (perform :step)
                                (set! out (list (funcall g1) (funcall g2))))
                      (&state ((acc 0)))
                      (:step ()
                        (set! acc (+ acc 1))
                        (if f1 :y (do (set! g1 (fn () acc)) (set! f1 true)))
                        (if (= acc 2) (set! g2 (fn () acc)) :n)
                        (resume acc)))))
             (list r out (funcall g1) (funcall g2))))",
    );
    // in-branch: both walk the derived chain to branch-3's cell (3).
    // after extent: origins — g1 → activation 1, g2 → branch-1 slot 2.
    assert_text(&v, "((3 3) (3 3) 1 2)");
}

// 11b. SIBLING PIN — two branches forked from the SAME activation (two
//      direct resumes from one clause invocation) never enter each
//      other's derived mappings: a closure created inside sibling 1
//      (identity B1) falls back to its own origin cell (100, mutated on
//      B1 after creation) when called inside sibling 2's subtree, never
//      sibling 2's own slot (1). The output profile is identical before
//      and after the mapping write-back (sibling keys never enter by
//      design), so this is the isolation guard across fork semantics.
#[test]
fn sibling_branch_closures_fall_back_to_own_origin() {
    let v = vm_value(
        "(let ((g nil) (out nil))
           (let ((r (handle (do (perform :step)
                                (perform :mark)
                                (set! out (cons (funcall g) out))
                                out)
                      (&state ((acc 0)))
                      (:step ()
                        (set! acc (+ acc 1))
                        (let ((v1 (resume acc)))
                          (let ((v2 (resume acc)))
                            (list v1 v2))))
                      (:mark ()
                        (if g :have (do (set! g (fn () acc)) (set! acc 100)))
                        (resume acc)))))
             (list r out (funcall g))))",
    );
    // sibling 1: g created under B1, B1's cell mutated to 100; its
    // subtree reads 100. sibling 2 (forked from the same activation, so
    // B1's key never enters its derived mapping): (funcall g) falls
    // back to g's origin — sibling 1's cell, still 100 — while sibling
    // 2's own slot stays 1. r: sibling 1's body value (100), then
    // sibling 2's (100 100); after the extent the origin read is 100.
    assert_text(&v, "(((100) (100 100)) (100 100) 100)");
}

// 12. Same-name reinstall cannot hijack: a closure created under install 1
//     keeps install 1's origin slot (10) while install 2's own clause sees
//     install 2's slot (20).
#[test]
fn reinstall_mints_new_identity_no_hijack() {
    let v = vm_value(
        "(let ((mk nil) (n 0))
           (let ((h (handler
                      (&state ((acc 0)))
                      (:step ()
                        (set! n (+ n 1))
                        (set! acc (* 10 n))
                        (if mk :have (do (set! mk (fn () acc)) :made))
                        (resume acc)))))
             (with-handler h (fn () (perform :step)))
             (with-handler h (fn () (perform :step)))
             (list (funcall mk) (with-handler h (fn () (perform :step))))))",
    );
    // (funcall mk) outside any extent → install-1 origin 10; a third install's
    // clause value is 30 (n = 3) — its own activation, never mk's target.
    assert_text(&v, "(10 30)");
}

// 13. Shadowing: param/let bindings shadow the state name; set! writes the
//     shadow, the slot stays untouched for the unshadowed reference.
#[test]
fn lexical_shadowing_writes_shadow_not_slot() {
    let v = vm_value(
        "(let ((out nil))
           (let ((r (handle (do (perform :step) (perform :step))
                      (&state ((acc 0)))
                      (:step ()
                        (if out :second
                          (let ((acc 100))
                            (set! acc 200)
                            (set! out acc)
                            (resume out)))
                        (resume acc)))))
             (list r out)))",
    );
    // second invocation delivers the untouched slot value 0; the shadowed
    // set! only wrote the let binding (out = 200).
    assert_text(&v, "(0 200)");
}

// 14. Normal mutable outer lexicals are shared across resumes — no rollback.
#[test]
fn normal_mutables_not_rolled_back() {
    let v = vm_value(
        "(let ((n 0))
           (let ((r (handle (do (perform :step)
                                (set! n (+ n 1))
                                (perform :step)
                                (set! n (+ n 1)))
                      (:step () (resume nil)))))
             (list r n)))",
    );
    assert_text(&v, "(2 2)");
}

// 15. Nested prompts with the same state name: the inner clause sees the
//     inner slot; the outer activation is untouched; the outer &result
//     reads the outer state.
#[test]
fn nested_prompts_same_name_isolated() {
    let v = vm_value(
        "(handle
           (handle (perform :inner)
             (&state ((acc 100)))
             (:inner () (set! acc (+ acc 1)) (resume acc)))
           (&state ((acc 0)))
           (&result (v) (list v acc)))",
    );
    assert_text(&v, "(101 0)");
}

// 16. &result sees the state (clause set! is visible at completion).
#[test]
fn result_clause_sees_state() {
    let v = vm_value(
        "(handle (perform :step)
           (&state ((acc 0)))
           (&result (v) (list v acc))
           (:step () (set! acc 7) (resume (* acc 10))))",
    );
    assert_text(&v, "(70 7)");
}

// 17. The AST/bootstrap face keeps refusing handle forms (VM-only rule).
#[test]
fn bootstrap_face_refuses() {
    assert!(
        bootstrap_eval(
            "state-ast",
            "(handle (perform :tick) (&state ((acc 0))) (:tick () (resume nil)))",
        )
        .is_err()
    );
}
// 18. CONSTRAINT ① PIN — the state view is passed from THIS call's
//    matched prompt, never read off the innermost chain: the body's inner
//    prompt (no states, no :step clause) is the innermost EffectHandler
//    frame when the outer clause is invoked, and the outer slot still
//    resolves and mutates correctly.
#[test]
fn state_view_rides_the_matched_prompt_not_the_chain() {
    let v = vm_value(
        "(handle (handle (do (perform :init) (perform :step))
                   (:init () (resume nil)))
           (&state ((acc 0)))
           (:step () (set! acc (+ acc 1)) (resume acc))
           (&result (v) v))",
    );
    assert_text(&v, "1");
}

// 19. CONSTRAINT ② PIN — deriving C from B remaps B's EFFECTIVE ancestor
//     origins: a closure created under the activation (identity A) keeps
//     resolving through B and C to the CURRENT cell (3), never falling
//     back to its origin (1) at grandchild depth. Siblings stay excluded
//     (see derived_mapping_maps_ancestor_closures_to_grandchild and
//     sibling_branch_closures_fall_back_to_own_origin).
#[test]
fn ancestor_remapping_survives_three_derivation_levels() {
    let v = vm_value(
        "(let ((g nil))
           (let ((r (handle (do (perform :step) (perform :step) (perform :step) (funcall g))
                      (&state ((acc 0)))
                      (:step ()
                        (set! acc (+ acc 1))
                        (if (= acc 1) (set! g (fn () acc)) :n)
                        (resume acc)))))
             (list r)))",
    );
    // The body's final `(funcall g)` runs in branch 3 (derived from 2 from 1 from
    // the activation) and must read branch 3's cell (3); an
    // immediate-parent-only mapping would fall back to the origin (1).
    assert_text(&v, "(3)");
}

// 20. CONSTRAINT ③ PIN — initforms run as ordinary calls BEFORE the
//     prompt opens: the initform's perform reaches the OUTER handler at
//     the install point, resumes back into the initform, and the delivered
//     value becomes the state the clause then reads.
#[test]
fn initform_perform_hits_outer_handler_and_value_flows() {
    let v = vm_value(
        "(list
           (handle (handle (perform :enter)
                     (&state ((x (perform :boot))))
                     (:enter () (resume x)))
             (:boot () (resume :booted))))",
    );
    assert_text(&v, "(:booted)");
}

// 21. P6A2 PIN — `#'resume` in VALUE position mints the extracted
//     handle (seed frozen at the EXTRACTION point), while the direct
//     head call keeps forking live at its call point. A nested closure
//     that captures the clause's resume slot extracts through its own
//     capture slot: funcalled after the extent, its seed is the
//     activation cell (9, written by the first invocation) — a raw
//     slot load would fork the live 10 → 11 instead.
#[test]
fn nested_closure_extracted_resume_freezes_activation_seed() {
    let v = vm_value(
        "(let ((mk nil))
           (let ((r (handle (do (perform :step) (perform :step))
                      (&state ((acc 0)))
                      (:step ()
                        (set! acc (+ acc 1))
                        (if (= acc 1)
                          (do (set! mk (fn () #'resume))
                              (set! acc 9)
                              (resume acc))
                          (resume acc))))))
             (list r (funcall (funcall mk) nil))))",
    );
    assert_text(&v, "(10 10)");
}

// 22. P6A2 PIN — extraction INSIDE a branch freezes the branch's
//     currently visible cell (the re-mounted frame's derived mapping),
//     never the activation origin: the alias is taken while branch 1
//     sees acc = 2, so the funcall's fork re-counts from 2 → 3 (an
//     origin read would fork the untouched activation 1 → 2). The
//     captured continuation sits AFTER the second perform, so the
//     fork's third perform is the one that re-dispatches.
#[test]
fn extraction_inside_a_branch_freezes_the_branch_cell() {
    let v = vm_value(
        "(let ((alias nil))
           (let ((r (handle (do (perform :step) (perform :step) (perform :step))
                      (&state ((acc 0)))
                      (:step ()
                        (set! acc (+ acc 1))
                        (if (= acc 2) (set! alias #'resume) :n)
                        (resume acc)))))
             (list r (funcall alias nil))))",
    );
    assert_text(&v, "(3 3)");
}

// 23. P6A2 PIN — a plain flet NAMED `resume` inside the clause body is
//     an ordinary function binding, scoped to its form: `#'resume`
//     inside the flet reads the flet closure (never mints an extracted
//     handle of the clause continuation), and the head call AFTER the
//     flet is back in the clause scope — the raw slot, not the flet.
#[test]
fn flet_named_resume_is_not_misbound_to_the_clause_slot() {
    let v = vm_value(
        "(let ((out nil))
           (let ((r (handle (perform :step)
                      (&state ((acc 0)))
                      (:step ()
                        (flet ((resume (v) (* v 100)))
                          (set! out (funcall #'resume 3)))
                        (set! acc (+ acc 1))
                        (resume acc)))))
             (list r out)))",
    );
    assert_text(&v, "(1 300)");
}

// 24. §1.1 shadowing order: state > captured outer. A clause's captured
//     outer binding of the same name must NOT leak through — the state
//     slot shadows it (the lowering skips the env put only for names the
//     clause frame OWNS, i.e. its own parameters). Both faces.
#[test]
fn state_shadows_captured_outer_both_faces() {
    let v = vm_value(
        "(let ((acc :outer))
           (handle (perform :tick)
             (&state ((acc 0)))
             (:tick () (set! acc (+ acc 1)) (resume acc))))",
    );
    assert_text(&v, "1");
    let v = vm_value(
        "(let ((acc :outer))
           (let ((h (handler
                      (&state ((acc 0)))
                      (:tick () (set! acc (+ acc 1)) (resume acc)))))
             (with-handler h (fn () (perform :tick)))))",
    );
    assert_text(&v, "1");
}

// 25. §1.1 shadowing order: parameters > state. A fixed parameter named
//     like the state shadows it for the whole clause body (the old
//     lowering unconditionally overwrote :env, reverse-shadowing the
//     param), while the state slot itself stays untouched — &result's
//     own frame still reads it. Both faces.
#[test]
fn fixed_parameter_shadows_state_both_faces() {
    let v = vm_value(
        "(handle (perform :tick 5)
           (&state ((acc 0)))
           (:tick (acc) (set! acc (+ acc 1)) (resume acc))
           (&result (v) (list v acc)))",
    );
    // param acc = 5 → 6; the state slot stays 0 for &result.
    assert_text(&v, "(6 0)");
    let v = vm_value(
        "(let ((h (handler
                    (&state ((acc 0)))
                    (:tick (acc) (set! acc (+ acc 1)) (resume acc))
                    (&result (v) (list v acc)))))
           (with-handler h (fn () (perform :tick 5))))",
    );
    assert_text(&v, "(6 0)");
}

// 26. §1.1: &optional/&key initforms compile under the state bind and
//     AFTER the preceding parameters — a default sees the state and the
//     parameters before it — while `resume` (bound only inside the body
//     marker) stays invisible to them. Both faces.
#[test]
fn param_defaults_see_state_and_preceding_params_never_resume() {
    let v = vm_value(
        "(handle (perform :calc 3)
           (&state ((acc 7)))
           (:calc (a &optional (b (+ a acc)) (c (+ b acc)))
             (resume (list a b c))))",
    );
    assert_text(&v, "(3 10 17)");
    let v = vm_value(
        "(handle (perform :calc 3)
           (&state ((acc 7)))
           (:calc (a &key (scale (+ acc a)))
             (resume (list a scale))))",
    );
    assert_text(&v, "(3 10)");
    let v = vm_value(
        "(let ((h (handler
                    (&state ((acc 7)))
                    (:calc (a &optional (b (+ a acc)))
                      (resume (list a b))))))
           (with-handler h (fn () (perform :calc 3))))",
    );
    assert_text(&v, "(3 10)");
    // The default's `resume` reference is unbound there (compile-time).
    assert!(
        vm_eval(
            "state-c",
            "(handle (perform :tick)
           (&state ((acc 0)))
           (:tick (&optional (v (resume acc))) (resume acc)))",
        )
        .is_err()
    );
}

// 27. §1.1: &result reuses the SAME CL lambda-list desugar as the op
//     clauses — an &optional default sees the state and the preceding
//     parameters — and the state bind wraps the extraction (both faces).
#[test]
fn result_clause_cl_params_defaults_see_state_both_faces() {
    let v = vm_value(
        "(handle (perform :step)
           (&state ((acc 0)))
           (&result (v &optional (w (+ v acc))) (list v w))
           (:step () (set! acc 7) (resume (* acc 10))))",
    );
    assert_text(&v, "(70 77)");
    let v = vm_value(
        "(let ((h (handler
                    (&state ((acc 0)))
                    (&result (v &optional (w (+ v acc))) (list v w))
                    (:step () (set! acc 7) (resume (* acc 10))))))
           (with-handler h (fn () (perform :step))))",
    );
    assert_text(&v, "(70 77)");
}

// 28. Macro hygiene with real macro-generated state bindings: the
//     expansion's `&state` binding `acc` is the macro's own lexical
//     world (the clause counts on the slot, &result reads it), while a
//     caller-injected reference to the CALLER's `acc` keeps resolving
//     to the caller's binding — the clause's set! never writes it.
#[test]
fn macro_generated_state_bindings_hygienic_with_caller_names() {
    let v = vm_value(
        "(defmacro steps-with [tail]
           `(handle (do (perform :step) ,tail)
              (&state ((acc 0)))
              (:step (&optional (v :unused)) (set! acc (+ acc 1)) (resume acc))
              (&result (v) (list v acc))))
         (let ((acc 100))
           (list (steps-with acc) acc))",
    );
    // body tail = caller's acc (100); &result: v = 100, state acc = 1;
    // the caller's acc was never written by the clause's set!.
    assert_text(&v, "((100 1) 100)");

    let v = vm_value(
        "(defmacro run-steps [tail]
           `(handle (do (perform :step) (perform :step) ,tail)
              (&state ((acc 0)))
              (:step (&optional (v :unused)) (set! acc (+ acc 1)) (resume acc))
              (&result (v) (list v acc))))
         (let ((acc 100))
           (list (run-steps acc) acc))",
    );
    // injected `acc` resolves at the call site (caller acc = 100, the
    // body is state-blind); the expansion's own acc accumulates 2 on
    // the state slot and the caller's acc was never written.
    assert_text(&v, "((100 2) 100)");
}

// 29. §1.1 SLOT-IDENTITY capture across a value shadow of the STATE name:
//     a `let` shadowing `acc` between the clause body and the nested
//     closure must not drop the clause-resume marker — the closure's
//     #'resume still mints the extracted handle freezing its seed at the
//     extraction point (acc = 1), so each post-extent funcall re-runs the
//     clause from the frozen seed (2, 2) while the live activation stays
//     9. A dropped marker degrades to the raw slot load, whose live
//     forks read the current activation (10, then 11).
#[test]
fn state_name_shadow_keeps_the_clause_resume_marker() {
    let v = vm_value(
        "(let ((mk nil) (h nil))
           (let ((r (handle (do (perform :step) (perform :step))
                      (&state ((acc 0)))
                      (:step ()
                        (set! acc (+ acc 1))
                        (if (= acc 1)
                          (do (let ((acc 100))
                                (set! mk (fn () #'resume))
                                (set! h (funcall mk)))
                              (set! acc 9)
                              (resume acc))
                          (resume acc))))))
             (list r (funcall h nil) (funcall h nil))))",
    );
    assert_text(&v, "(10 2 2)");
}

// 30. §1.1 SLOT-IDENTITY capture across a value shadow of the FN name:
//     `(let ((resume 99)) …)` shadows only the VALUE namespace. The
//     function position #'resume keeps the clause's fn-slot semantics —
//     the extracted handle forks from the frozen seed (2, 2) — and the
//     value position still reads the shadow (99). A dropped marker made
//     #'resume load the shadow's cell (99) and the funcall raise
//     not-a-function.
#[test]
fn resume_value_shadow_keeps_the_fn_slot_semantics() {
    let v = vm_value(
        "(let ((mk nil) (h nil) (mv nil))
           (let ((r (handle (do (perform :step) (perform :step))
                      (&state ((acc 0)))
                      (:step ()
                        (set! acc (+ acc 1))
                        (if (= acc 1)
                          (do (let ((resume 99))
                                (set! mk (fn () #'resume))
                                (set! h (funcall mk))
                                (set! mv (fn () resume)))
                              (set! acc 9)
                              (resume acc))
                          (resume acc))))))
             (list r (funcall h nil) (funcall h nil) (funcall mv))))",
    );
    assert_text(&v, "(10 2 2 99)");
}
