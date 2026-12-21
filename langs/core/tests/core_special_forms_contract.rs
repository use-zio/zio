//! R-EVAL-16 (ADR-087 D7 × ADR-088) core special-form surface contract.
//!
//! Three narrow, behavior-derived guarantees — no self-asserted 18-name
//! checkout table, no duplicated retirement policy:
//!
//! 1. The public help table (`SPECIAL_FORMS`) and the AST dispatch
//!    (`special_form_handler`) share one name set: every help entry
//!    dispatches, and every dispatch arm is either in the help table or
//!    on an explicit, reason-carrying whitelist. A new dispatch arm
//!    without a help entry (or a rename on either side) fails here —
//!    the hand-maintained double column cannot drift silently again.
//!    The whitelist is currently EMPTY: all 63 arms carry a help row,
//!    and the gap list is pinned empty so a gap cannot reappear
//!    silently.
//! 2. The adopted v1 core names (R-EVAL-16; `handle` swapped for
//!    `handler` by ADR-088 D1 with `handle` kept as the inline
//!    equivalent) are all reserved heads TODAY. `is_special_form_name`
//!    is the reservation the macro layer and the module import gate
//!    rely on; convergence to exactly 18 is Phase 5 and is NOT pinned
//!    here — this contract pins the reservation, not the count.
//! 3. `with-handler` is an ordinary function (ADR-088 §1): not a
//!    reserved head, resolvable through the function namespace
//!    (`#'with-handler`, `funcall`), working under module imports on
//!    both the AST and VM faces. The VM-only mechanism heads
//!    (`handler`, `call-cc`, `dynamic-wind`, `%with-extent`) reject on
//!    the AST face with typed refusals naming their ADR (the ADR-021
//!    stage-0 rule; `handle`/`perform` refusals pin in
//!    effect_contract.rs and are not duplicated here).

use zio_core::bootstrap::{self, ModuleRoots};
use zio_core::builtins::query::SPECIAL_FORMS;
use zio_core::bytecode;
use zio_core::special::is_special_form_name;
use zio_core::value::Value;
use zio_core::{CapabilitySet, Session, SessionDefaults};

fn bootstrap_eval(name: &str, src: &str) -> Result<Value, String> {
    let ctx = bootstrap::language_context(ModuleRoots::empty()).expect("language context");
    match bootstrap::eval_source(&ctx, name, src) {
        Ok(v) => Ok(v),
        Err(e) => Err(format!("{e}")),
    }
}

fn session() -> Session {
    Session::new(CapabilitySet::empty(), SessionDefaults::default())
}

/// 一个模块源单元后接一个消费脚本，同一上下文内执行（ADR-098）：
/// 首形是模块头的单元注册模块，脚本以显式 require 取用。
fn run_two(face: &str, module_src: &str, script: &str) -> Result<Value, String> {
    let ctx = bootstrap::language_context(ModuleRoots::empty()).expect("language context");
    match face {
        "ast" => {
            bootstrap::eval_source(&ctx, "mods-unit", module_src).map_err(|e| format!("{e}"))?;
            bootstrap::eval_source(&ctx, "mods-consumer", script).map_err(|e| format!("{e}"))
        }
        _ => {
            bytecode::run_source(&ctx, "mods-unit", module_src).map_err(|e| format!("{e}"))?;
            bytecode::run_source(&ctx, "mods-consumer", script).map_err(|e| format!("{e}"))
        }
    }
}

fn vm_eval(name: &str, src: &str) -> Result<Value, String> {
    let r = session().eval(name, src);
    match r.error {
        Some(error) => Err(format!("{error}")),
        None => Ok(r.value.expect("vm eval must produce a value")),
    }
}

// ── 1. one name set between the help table and the dispatch ─────────

/// Every dispatch arm of `special_form_handler`, extracted from
/// special/mod.rs. Reverse enumeration is necessarily a literal list:
/// its job is to FAIL the build when an arm is added without a public
/// help entry (or dropped without removing its help row).
const DISPATCH_ARMS: &[&str] = &[
    "quote",
    "set!",
    "def",
    "flet",
    "labels",
    "function",
    "if",
    "do",
    "fn",
    "let",
    "loop",
    "recur",
    "defmacro",
    "defsyntax",
    "module",
    "require",
    "export",
    "handler",
];

/// Registered arms parsed from `special_form_handler` itself, so a new
/// arm cannot be added without updating `DISPATCH_ARMS` and the help
/// table (the literal list above alone cannot notice an unlisted arm).
fn registry_arm_names() -> Vec<&'static str> {
    let source = include_str!("../src/special/mod.rs");
    let start = source
        .find("pub fn special_form_handler")
        .expect("special_form_handler must exist");
    let tail = source[start..]
        .find("_ => return None,")
        .expect("special_form_handler must end its match");
    let body = &source[start..start + tail];
    let mut names = Vec::new();
    for line in body.lines() {
        let trimmed = line.trim_start();
        if !trimmed.starts_with('"') {
            continue;
        }
        let rest = &trimmed[1..];
        let end = rest.find('"').expect("arm name must be closed");
        if rest[end + 1..].trim_start().starts_with("=>") {
            names.push(&rest[..end] as &'static str);
        }
    }
    names
}

#[test]
fn registry_dispatch_arms_match_mirror_and_help_table() {
    let registry = registry_arm_names();
    let mut unique = registry.clone();
    unique.sort_unstable();
    unique.dedup();
    assert_eq!(
        unique.len(),
        registry.len(),
        "special_form_handler has duplicate arm names"
    );

    let mut mirrored = DISPATCH_ARMS.to_vec();
    mirrored.sort_unstable();
    assert_eq!(
        mirrored, unique,
        "DISPATCH_ARMS must list exactly the arms registered in special_form_handler"
    );

    let mut help = SPECIAL_FORMS
        .iter()
        .map(|info| info.name)
        .collect::<Vec<_>>();
    help.sort_unstable();
    assert_eq!(
        help, unique,
        "SPECIAL_FORMS must carry exactly one row per registered dispatch arm"
    );

    for name in &registry {
        assert!(
            is_special_form_name(name),
            "registered arm {name:?} must dispatch"
        );
    }
}

/// Dispatch arms deliberately absent from the public help table, each
/// with the surface that owes the entry.
///
/// The list is EMPTY: every dispatch arm now carries a help row, so
/// the help table and the dispatcher share one name set with no gap.
/// A future arm that has no row must be added here with its reason —
/// but a row is cheaper than a gap, and a gap is a user-visible hole
/// in `(help 'name)`.
const HELP_TABLE_WHITELIST: &[(&str, &str)] = &[];

#[test]
fn help_table_and_dispatch_share_one_name_set() {
    // Forward: a help row that does not dispatch would be a dead entry
    // users can query but never use.
    for info in SPECIAL_FORMS {
        assert!(
            is_special_form_name(info.name),
            "help table row {:?} does not dispatch as a special form",
            info.name
        );
    }
    // Reverse: a dispatch arm without a help row is user-observable
    // only through the whitelist's named gap.
    for name in DISPATCH_ARMS {
        let on_whitelist = HELP_TABLE_WHITELIST.iter().any(|(n, _)| *n == *name);
        assert!(
            SPECIAL_FORMS.iter().any(|info| info.name == *name) || on_whitelist,
            "dispatch arm {name:?} is in neither the help table nor the whitelist"
        );
    }
    // The whitelist itself must name real dispatch arms — a stale
    // whitelist entry is drift in the other direction.
    for (name, _) in HELP_TABLE_WHITELIST {
        assert!(
            DISPATCH_ARMS.contains(name),
            "whitelist entry {name:?} is not a dispatch arm"
        );
    }
}

/// The gap list is empty: the eight previously whitelisted mechanism
/// arms (`documentation`, `set-documentation`, `update-class`,
/// `deflayer`, `with-layers`, `without-layers`, `defassembly`,
/// `zio--assembly-frame`) now carry help rows of their own. A new gap
/// must be justified here — the list is a register of debt, not a
/// parking space.
#[test]
fn the_help_table_gap_list_is_empty() {
    assert!(
        HELP_TABLE_WHITELIST.is_empty(),
        "help-table gaps reopened: {:?}",
        HELP_TABLE_WHITELIST
    );
    assert_eq!(
        DISPATCH_ARMS.len(),
        18,
        "special_form_handler locked at 18 reserved heads (ADR-002 D5)"
    );
    for name in ADOPTED_RESERVED {
        assert!(
            SPECIAL_FORMS.iter().any(|info| info.name == *name),
            "{name:?} must carry a help row"
        );
    }
}

// ── 2. the adopted core names are reserved heads ────────────────────

/// The adopted R-EVAL-16 core list, with `handle` in its ADR-088 D1
/// role (inline-equivalent syntax, still reserved). `handler` replaced
/// it in the adopted 18; both stay reserved heads.
const ADOPTED_RESERVED: &[&str] = &[
    "quote",
    "if",
    "do",
    "let",
    "fn",
    "def",
    "set!",
    "function",
    "flet",
    "labels",
    "loop",
    "recur",
    "defmacro",
    "defsyntax",
    "module",
    "require",
    "export",
    "handler",
];

#[test]
fn adopted_core_names_are_reserved_heads() {
    for name in ADOPTED_RESERVED {
        assert!(
            is_special_form_name(name),
            "adopted core head {name:?} is not reserved"
        );
    }
}

// ── 3. with-handler is an ordinary function ─────────────────────────

#[test]
fn handle_is_a_macro_not_a_reserved_head() {
    assert!(
        !is_special_form_name("handle"),
        "handle must be a standard prelude macro, not a core special form (ADR-002 D5)"
    );
    let value = vm_eval("handle-macro", "(handle (perform :ping) (:ping () :pong))")
        .expect("handle macro must compile and run on VM");
    assert_eq!(value, Value::Keyword("pong".into()));
}

#[test]
fn with_handler_is_not_a_reserved_head() {
    assert!(
        !is_special_form_name("with-handler"),
        "with-handler must stay an ordinary function (ADR-088 D1); \
         reserving it would create a second install surface"
    );
}

type EvalFn = fn(&str, &str) -> Result<Value, String>;

#[test]
fn with_handler_resolves_through_the_function_namespace_on_both_faces() {
    for (face, eval) in [("ast", bootstrap_eval as EvalFn), ("vm", vm_eval as EvalFn)] {
        // The plain head-position call IS the ordinary call path.
        let value = eval("wh", "(with-handler (fn (t) :declined) (fn () :body))")
            .unwrap_or_else(|e| panic!("{face}: {e}"));
        assert!(
            matches!(&value, Value::Keyword(k) if k == "declined"),
            "{face}: with-handler plain call must decline like the installer it delegates to"
        );
        // #' read and funcall route — the first-class function face.
        let value = eval(
            "wh-ref",
            "(call #'with-handler (fn (t) :declined) (fn () :body))",
        )
        .unwrap_or_else(|e| panic!("{face}: {e}"));
        assert!(
            matches!(&value, Value::Keyword(k) if k == "declined"),
            "{face}: #'with-handler must be the same ordinary function value"
        );
        // The installer's typed contracts are user-visible behavior.
        let error = eval("wh-type", "(with-handler 1 (fn () :body))").unwrap_err();
        assert!(
            error.contains("handler value built by the handler form"),
            "{face}: wrong handler type must be a typed refusal, got: {error}"
        );
        let error = eval("wh-thunk", "(with-handler (fn (t) t) 2)").unwrap_err();
        assert!(
            error.contains("zero-arg thunk"),
            "{face}: non-function thunk must be a typed refusal, got: {error}"
        );
    }
}

#[test]
fn with_handler_agrees_under_module_imports_on_both_faces() {
    // The installer is used INSIDE an imported module (its function slot
    // must resolve the core native through the import boundary), and an
    // imported module function is called from the consumer top level.
    // ADR-098: the module is a header-first unit of its own; the consumer
    // requires it in a separate unit over the same context.
    let module_src = "(module mods/fx (export [install]))\n\
        (defun install (thunk) (with-handler (fn (t) (call t)) thunk))";
    let script = "(require [mods/fx :refer [install]])\n(install (fn () :ok))";
    for face in ["ast", "vm"] {
        let value = run_two(face, module_src, script).unwrap_or_else(|e| panic!("{face}: {e}"));
        assert!(
            matches!(&value, Value::Keyword(k) if k == "ok"),
            "{face}: with-handler inside an imported module must behave like the top-level face"
        );
    }
    // VM face, real handler value: the first-class value crosses the
    // module boundary and installs through the imported function slot.
    let module_src = "(module mods/hx (export [run]))\n\
        (defun run (h) (with-handler h (fn () (perform :ping))))";
    let script = "(require [mods/hx :refer [run]])\n(run (handler (:ping () :pong)))";
    let value = run_two("vm", module_src, script).unwrap_or_else(|e| panic!("vm: {e}"));
    assert!(
        matches!(&value, Value::Keyword(k) if k == "pong"),
        "a first-class handler value must install through an imported module function"
    );
}

// ── 4. VM-only mechanism heads refuse on the AST face ───────────────

#[test]
fn ast_face_rejects_vm_only_mechanism_heads_by_adr() {
    for (src, adr) in [
        // handler/perform/handle are ADR-088/ADR-043 mechanism; the
        // handle/perform pair pins in effect_contract.rs §13.
        ("(handler (:ping () :pong))", "(ADR-088"),
        ("(call-cc (fn (k) k))", "(ADR-021"),
        (
            "(dynamic-wind (fn () nil) (fn () 1) (fn () nil))",
            "(ADR-021",
        ),
        // %with-extent is the VM extent primitive (ADR-088 §5.1).
        ("(%with-extent {} 1)", "(ADR-088"),
    ] {
        let error = bootstrap_eval("vm-only", src).unwrap_err();
        assert!(
            error.contains("requires the instruction VM") && error.contains(adr),
            "{src}: expected a typed stage-0 refusal naming {adr}, got: {error}"
        );
    }
}

#[test]
fn condition_q_promoted_to_builtin_agrees_across_faces() {
    // TASK-8 (62 -> 61): condition? is now an ordinary builtin predicate
    // in the function slot, callable directly, via #'condition?, call,
    // and apply across AST and VM faces.
    let direct = "(restart-case         (with-handlers ((oops (fn (c) (invoke-restart 'ok (list (condition? c) (condition? 42) (call #'condition? c) (apply #'condition? (list c)))))))           (error 'oops))         (ok [v] v))";
    for (face, eval) in [("ast", bootstrap_eval as EvalFn), ("vm", vm_eval as EvalFn)] {
        let value = eval("cond-q", direct).unwrap_or_else(|e| panic!("{face}: {e}"));
        assert_eq!(
            format!("{value}"),
            "(true false true true)",
            "{face}: condition? direct / #' / call / apply must agree"
        );
        let arity_err = eval("cond-q-arity", "(condition?)").unwrap_err();
        assert!(
            arity_err.contains("expected 1") || arity_err.contains("wrong"),
            "{face}: (condition?) arity error expected, got: {arity_err}"
        );
        let doc = eval("cond-q-doc", "(documentation #'condition?)")
            .unwrap_or_else(|e| panic!("{face}: doc lookup failed: {e}"));
        assert!(
            matches!(&doc, Value::String(s) if s.contains("condition?")),
            "{face}: #'condition? must carry its documentation, got: {doc}"
        );
    }
}

#[test]
fn cut29_retired_legacy_forms_and_body_reexport_refusal() {
    let names = registry_arm_names();
    assert_eq!(
        names.len(),
        18,
        "ADR-002 D5 leaves 18 core special form arms"
    );
    for retired in ["error!", "signal-condition!", "defpackage", "reexport"] {
        assert!(
            !names.contains(&retired),
            "{retired} must not be in special_form_handler"
        );
    }
    let ast_err = bootstrap_eval("reexport.zio", "(reexport [a/b])").unwrap_err();
    assert!(
        ast_err.contains("module header"),
        "AST reexport refusal: {ast_err}"
    );
    let vm_err = vm_eval("reexport.zio", "(reexport [a/b])").unwrap_err();
    assert!(
        vm_err.contains("module header"),
        "VM reexport refusal: {vm_err}"
    );

    let prog = "(with-handlers ((boom (fn (c) (invoke-restart 'ok 99))))
                  (restart-case (error 'boom 99) (ok [v] v)))";
    let ast_val = bootstrap_eval("err.zio", prog).expect("AST error symbol condition");
    let vm_val = vm_eval("err.zio", prog).expect("VM error symbol condition");
    assert_eq!(ast_val.to_string(), "99");
    assert_eq!(vm_val.to_string(), "99");

    for retired_form in [
        "(error! 'boom 1)",
        "(signal-condition! 'boom 1)",
        "(defpackage :legacy)",
    ] {
        assert!(
            bootstrap_eval("retired.zio", retired_form).is_err(),
            "AST must refuse retired form: {retired_form}"
        );
        assert!(
            vm_eval("retired.zio", retired_form).is_err(),
            "VM must refuse retired form: {retired_form}"
        );
    }
}
