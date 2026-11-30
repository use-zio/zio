//! ADR-072 strict Lisp-2 head-position contract.
//!
//! The head of a compound expression resolves in the FUNCTION namespace
//! only: function slots across the lexical chain, then the engine root's
//! function slot, then — strictly tiered — the value namespaces. A lexical
//! (frame) value binding of the head name never feeds a head call; the
//! global value tier keeps serving callable values (defn names, builtins,
//! require imports) until ADR-059 决定 1 moves defn into the function
//! namespace (separate acceptance). Every other value hit — and every
//! frame hit — is the typed `HeadValueHint` rejection carrying the funcall
//! hint, catchable as `symbol-not-found`. A name that is neither function
//! nor value keeps the WP-07 `symbol not found` miss. `#'x` keeps the
//! ADR-059 order (value fallback included) — only call heads are strict.
//!
//! Pinned on BOTH authoritative faces: the Rust special-form evaluator
//! (`bootstrap::eval_source`) and the VM (`Session::eval`, the ADR-021
//! script authority) — the VM face through the self-hosted compiler's
//! `[:global-call]` / `[:head-not-function]` emissions.

use zio_core::bootstrap::{self, ModuleRoots};
use zio_core::value::Value;
use zio_core::{CapabilitySet, Session, SessionDefaults};

fn bootstrap_eval(name: &str, src: &str) -> Result<Value, String> {
    let ctx = bootstrap::language_context(ModuleRoots::empty()).expect("language context");
    bootstrap::eval_source(&ctx, name, src).map_err(|error| format!("{error}"))
}

fn session() -> Session {
    Session::new(CapabilitySet::empty(), SessionDefaults::default())
}

fn vm_eval(name: &str, src: &str) -> Result<Value, String> {
    let r = session().eval(name, src);
    match r.error {
        Some(error) => Err(format!("{error}")),
        None => Ok(r.value.expect("vm eval must produce a value")),
    }
}

// ── 1. head-position functions: defun / defn (global tier) ──────────────

#[test]
fn defun_head_direct_call_ok_on_both_faces() {
    let src = "(defun add2 [x] (+ x 2))\n(add2 5)";
    for (face, result) in [
        ("bootstrap", bootstrap_eval("s1-defun", src)),
        ("vm", vm_eval("s1-defun", src)),
    ] {
        let value = result.unwrap_or_else(|e| panic!("{face}: {e}"));
        assert!(format!("{value:?}").contains("7"), "{face}: {value:?}");
    }
}

#[test]
fn defn_head_direct_call_ok_on_both_faces() {
    // ADR-072 keeps the global value tier callable while defn still binds
    // the value slot (ADR-059 决定 1 is a separate acceptance): a
    // top-level defn name calls in head position exactly as before.
    let src = "(defn add3 [x] (+ x 3))\n(add3 4)";
    for (face, result) in [
        ("bootstrap", bootstrap_eval("s1-defn", src)),
        ("vm", vm_eval("s1-defn", src)),
    ] {
        let value = result.unwrap_or_else(|e| panic!("{face}: {e}"));
        assert!(format!("{value:?}").contains("7"), "{face}: {value:?}");
    }
}

#[test]
fn defun_head_survives_lexical_value_shadowing() {
    // The Lisp-2 property: a function-slot binding outranks any lexical
    // value binding of the same name (pinned since ADR-044, unchanged).
    let src = "(defun f [x] (+ x 1))\n(let [f 42] (f 1))";
    for (face, result) in [
        ("bootstrap", bootstrap_eval("s1-shadow", src)),
        ("vm", vm_eval("s1-shadow", src)),
    ] {
        let value = result.unwrap_or_else(|e| panic!("{face}: {e}"));
        assert!(format!("{value:?}").contains("2"), "{face}: {value:?}");
    }
}

#[test]
fn builtin_and_qualified_heads_still_call() {
    // Builtins live in the global value tier; qualified module heads
    // resolve through the module registry. Both keep calling. (`inc` is a
    // defun, so its VALUE read needs #' — pinned since ADR-044.)
    let src = "(list (inc 1) (map #'inc [1 2]))";
    for (face, result) in [
        ("bootstrap", bootstrap_eval("s1-builtin", src)),
        ("vm", vm_eval("s1-builtin", src)),
    ] {
        let value = result.unwrap_or_else(|e| panic!("{face}: {e}"));
        let text = format!("{value:?}");
        assert!(text.contains("2") && text.contains("3"), "{face}: {text}");
    }
}

// ── 2. head-position value slots × funcall ──────────────────────────────

#[test]
fn head_value_slot_funcall_ok_on_both_faces() {
    // The strict rule's positive side: a function value in a value slot is
    // called explicitly through funcall — let bindings, params, locals.
    let src = "
(defn twice [f x] (funcall f (funcall f x)))
(let [add (fn [x] (+ x 1))]
  (twice add 10))";
    for (face, result) in [
        ("bootstrap", bootstrap_eval("s2-funcall", src)),
        ("vm", vm_eval("s2-funcall", src)),
    ] {
        let value = result.unwrap_or_else(|e| panic!("{face}: {e}"));
        assert!(format!("{value:?}").contains("12"), "{face}: {value:?}");
    }
}

#[test]
fn head_value_slot_bare_call_is_the_typed_rejection() {
    // A let-bound function value called bare in head position: the typed
    // ADR-072 rejection (catchable as symbol-not-found), the message says
    // a value binding exists and teaches funcall.
    let bootstrap_value = bootstrap_eval(
        "s2-bare",
        "(let [f (fn [x] x)] (try (f 1) (catch symbol-not-found e (get e :message))))",
    )
    .unwrap_or_else(|e| panic!("bootstrap: {e}"));
    let text = format!("{bootstrap_value}");
    assert!(
        text.contains("value binding") && text.contains("funcall"),
        "bootstrap: funcall hint missing: {text}"
    );
    let vm_error = match vm_eval("s2-bare", "(let [f (fn [x] x)] (f 1))") {
        Ok(value) => panic!("vm: bare value head must be rejected, got {value:?}"),
        Err(error) => error,
    };
    assert!(
        vm_error.contains("value binding") && vm_error.contains("funcall"),
        "vm: funcall hint missing: {vm_error}"
    );
}

#[test]
fn head_param_bare_call_is_the_typed_rejection() {
    // Same clause for parameter slots: a function-typed param is invoked
    // with funcall, never by bare head.
    let error = match bootstrap_eval(
        "s2-param",
        "(defn apply1 [f x] (f x))\n(apply1 (fn [x] (+ x 1)) 1)",
    ) {
        Ok(value) => panic!("param head must be rejected, got {value:?}"),
        Err(error) => error,
    };
    assert!(
        error.contains("value binding") && error.contains("funcall"),
        "funcall hint missing: {error}"
    );
}

#[test]
fn global_non_callable_value_head_is_the_typed_rejection() {
    // A global value that is not callable: same hint, same category.
    let src = "(def x 42)\n(try (x 1) (catch symbol-not-found e (get e :message)))";
    let value = bootstrap_eval("s2-global", src).unwrap_or_else(|e| panic!("bootstrap: {e}"));
    let text = format!("{value}");
    assert!(
        text.contains("value binding") && text.contains("funcall"),
        "funcall hint missing: {text}"
    );
}

// ── 3. the shadow barrier: no silent cross-namespace fallback ───────────

#[test]
fn let_shadow_of_defn_head_is_the_typed_rejection() {
    // Strict Lisp-2 does not fall back BECAUSE of shadowing: the head
    // refers to the let binding (a value), so the call is the typed
    // rejection — even though a callable global defn of the same name
    // exists. Catchable as symbol-not-found on the AST face.
    let src = "
(defn f [x] (+ x 1))
(let [f 42]
  (try (f 1) (catch symbol-not-found e (get e :message))))";
    let value = bootstrap_eval("s3-shadow", src).unwrap_or_else(|e| panic!("bootstrap: {e}"));
    let text = format!("{value}");
    assert!(
        text.contains("value binding") && text.contains("funcall"),
        "shadowed head must be the typed rejection: {text}"
    );
    // VM face: the same call is an error (message shape via the compiler's
    // [:head-not-function] emission), not a silent fallback to the defn.
    let vm_error = match vm_eval("s3-shadow", "(defn f [x] (+ x 1))\n(let [f 42] (f 1))") {
        Ok(value) => panic!("vm: shadowed head must be rejected, got {value:?}"),
        Err(error) => error,
    };
    assert!(
        vm_error.contains("funcall"),
        "vm: funcall hint missing: {vm_error}"
    );
}

#[test]
fn head_name_neither_function_nor_value_keeps_the_miss() {
    // A name bound NOWHERE keeps the current WP-07 wording — the strict
    // clause must not widen into a different miss shape. Both faces catch
    // it as symbol-not-found and surface the message.
    let src = "(try (nowhere 1) (catch symbol-not-found e (get e :message)))";
    for (face, result) in [
        ("bootstrap", bootstrap_eval("s3-miss", src)),
        ("vm", vm_eval("s3-miss", src)),
    ] {
        let value = result.unwrap_or_else(|e| panic!("{face}: {e}"));
        let text = format!("{value}");
        assert!(
            text.contains("symbol not found") && text.contains("nowhere"),
            "{face}: {text}"
        );
    }
}

// ── 4. macro expansion: the same clause inside expansion products ────────

#[test]
fn macro_expansion_head_resolves_by_the_same_clause() {
    // The macro's expansion product contains a let + a bare call of the
    // let-bound name: the expansion resolves in the CALLER's lexical
    // world, so the strict clause applies to it — the rejection fires.
    let src = "
(defmacro with-f [] (list 'let (vector 'f (list 'fn '[x] 'x)) (list 'f 1)))
(try (with-f) (catch symbol-not-found e (get e :message)))";
    let value = bootstrap_eval("s4-macro", src).unwrap_or_else(|e| panic!("bootstrap: {e}"));
    let text = format!("{value}");
    assert!(
        text.contains("value binding") && text.contains("funcall"),
        "expansion head must follow the strict clause: {text}"
    );
    let vm_error = match vm_eval(
        "s4-macro",
        "(defmacro with-f [] (list 'let (vector 'f (list 'fn '[x] 'x)) (list 'f 1)))\n(with-f)",
    ) {
        Ok(value) => panic!("vm: expansion head must be rejected, got {value:?}"),
        Err(error) => error,
    };
    assert!(
        vm_error.contains("funcall"),
        "vm: funcall hint missing: {vm_error}"
    );
}

#[test]
fn macro_expansion_head_of_global_function_still_calls() {
    // The other side: an expansion product whose head names a global
    // function keeps calling — expansion does not narrow the head tier.
    let src = "
(defn g [x] (+ x 100))
(defmacro call-g [v] (list 'g v))
(call-g 5)";
    for (face, result) in [
        ("bootstrap", bootstrap_eval("s4-global", src)),
        ("vm", vm_eval("s4-global", src)),
    ] {
        let value = result.unwrap_or_else(|e| panic!("{face}: {e}"));
        assert!(format!("{value:?}").contains("105"), "{face}: {value:?}");
    }
}

// ── 5. #' keeps the ADR-059 order (value fallback included) ─────────────

#[test]
fn function_form_keeps_value_fallback_for_defn_names() {
    // #'x / (function x) is NOT strict: the ADR-059 resolution order
    // (function slots, then the value fallback that keeps defn names
    // referable) is unchanged by ADR-072.
    let src = "
(defun d [x] (* x 10))
(defn n [x] (+ x 1))
(list (map #'d [1 2]) (map (function n) [1 2]))";
    for (face, result) in [
        ("bootstrap", bootstrap_eval("s5-fnref", src)),
        ("vm", vm_eval("s5-fnref", src)),
    ] {
        let value = result.unwrap_or_else(|e| panic!("{face}: {e}"));
        let text = format!("{value:?}");
        assert!(text.contains("10") && text.contains("2"), "{face}: {text}");
    }
}

#[test]
fn function_form_keeps_reading_let_bound_values() {
    // ADR-059 order: the lexical value tier stays referable through #'
    // even under strict head resolution.
    let src = "(let [f (fn [x] (* x 3))] (funcall #'f 4))";
    for (face, result) in [
        ("bootstrap", bootstrap_eval("s5-letref", src)),
        ("vm", vm_eval("s5-letref", src)),
    ] {
        let value = result.unwrap_or_else(|e| panic!("{face}: {e}"));
        assert!(format!("{value:?}").contains("12"), "{face}: {value:?}");
    }
}

// ── 6. local function namespaces keep working (flet / labels) ───────────

#[test]
fn flet_head_still_calls_through_the_function_slot() {
    // flet/labels bind the FUNCTION slot in a lexical scope: strict head
    // resolution finds them across the chain, value shadowing notwithstanding.
    let src = "
(flet ((double [x] (* x 2)))
  (let [double 42]
    (double 21)))";
    for (face, result) in [
        ("bootstrap", bootstrap_eval("s6-flet", src)),
        ("vm", vm_eval("s6-flet", src)),
    ] {
        let value = result.unwrap_or_else(|e| panic!("{face}: {e}"));
        assert!(format!("{value:?}").contains("42"), "{face}: {value:?}");
    }
}

// ── 6b. letfn binds the FUNCTION namespace (ADR-086) ─────────────────────

#[test]
fn letfn_binds_functions_so_head_calls_resolve() {
    // ADR-086: letfn is CL's letfn — it binds FUNCTIONS, so the names it
    // binds live in the function namespace and are head-callable on every
    // face (the rule flet/labels follow). Mutual recursion resolves
    // through the same slot (CL letfn semantics).
    let src = "
(letfn [(double [x] (* x 2))
        (quad [x] (double (double x)))]
  (quad 21))";
    for (face, result) in [
        ("bootstrap", bootstrap_eval("s6b-letfn", src)),
        ("vm", vm_eval("s6b-letfn", src)),
    ] {
        let value = result.unwrap_or_else(|e| panic!("{face}: {e}"));
        assert!(format!("{value:?}").contains("84"), "{face}: {value:?}");
    }
}

// ── 7. the defn × defun head precedence is unchanged ────────────────────

#[test]
fn defun_still_beats_defn_in_head_position() {
    let src = "
(defn f [x] :defn)
(defun f [x] :defun)
(list (f 0) #'f)";
    for (face, result) in [
        ("bootstrap", bootstrap_eval("s7-beats", src)),
        ("vm", vm_eval("s7-beats", src)),
    ] {
        let value = result.unwrap_or_else(|e| panic!("{face}: {e}"));
        let text = format!("{value:?}");
        assert!(text.contains("defun"), "{face}: {text}");
    }
}

// ── 8. VM-face head-namespace writes: defun across forms ────────────────

#[test]
fn vm_cross_form_defun_head_still_resolves() {
    let r = session().eval("s8-cross", "(defun add9 [x] (+ x 9))\n(add9 1)");
    assert!(r.error.is_none(), "cross-form: {:?}", r.error);
    let value = r.value.expect("value");
    assert!(format!("{value:?}").contains("10"), "{value:?}");
}
