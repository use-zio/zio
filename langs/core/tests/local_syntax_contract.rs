//! ADR-089 轨道A（词法静态装配）的 LOCAL 语法通道合同：局部宏与局部
//! 别名在一个词法块内装配，只对该块可见。
//!
//! The production VM entry — `bytecode::run_source`, the same entry the
//! CLI's `run_script` takes. The local lane rides the SAME `(tag handler)`
//! spec list the shipped tag lane uses, so every tag name keeps working.
//!
//! The spec face (one list of specs, one block):
//!
//! * `(tag handler)` — the legacy tag spec. The tag may be a symbol OR a
//!   keyword, so `(:macro handler)` and `(:alias handler)` are TAG specs
//!   for the tags `:macro` / `:alias` — the tag names are never taken
//!   away by the new kinds, and the raw blocks `#macro<…>#` /
//!   `#alias<…>#` keep assembling through their handlers.
//! * A SYMBOL-headed spec keeps the legacy reading exactly: a malformed
//!   one is still refused with the legacy text.
//! * `(:macro name target)` — a shadowable local lexical binding for an
//!   EXISTING macro (a plain `defmacro` or a hygienic `defsyntax`),
//!   whose target is resolved at the ASSEMBLY point.
//! * `(:macro (defmacro …))` / `(:macro (defsyntax …))` — an explicit
//!   LOCAL definition. The second item being a LIST is what separates
//!   it from the two-element `(:macro handler-symbol)` tag spec.
//! * `(:alias name target)` — a shadowable local lexical alias whose
//!   target is resolved at the ASSEMBLY point, in the scope the block
//!   sits in — never at the use site.
//!
//! The rules this file pins, each as a minimal program:
//!
//! 1. **局部定义** — a local macro expands inside its block and is gone
//!    after it; a local macro expands inside a function compiled in the
//!    block (the expansion is baked into the compiled code).
//! 2. **嵌套与还原** — nested blocks shadow outward-in, and the outer
//!    block's lane is restored when the inner block ends; within ONE
//!    block the later-assembled spec of a kind wins.
//! 3. **既有宏** — the local binding works for a plain procedural macro
//!    and for a hygienic one, and the hygienic macro keeps its
//!    definition-site hygiene under the local name.
//! 4. **别名** — the alias target is the assembly-point binding (a
//!    use-site binding of the TARGET name never captures it), the alias
//!    NAME is shadowed by a use-site binding, and the alias resolves in
//!    the slot its target lives in.
//! 5. **不外泄** — an already compiled function keeps the macro it was
//!    compiled with, an imported (external) macro keeps its definition
//!    site, and a compile error inside the block leaks nothing.
//! 6. **Assembly 定义处** — `defassembly`'s `:syntax` clause carries the
//!    same spec face and captures its lanes at the DEFINING unit;
//!    `:tags` carries tags only.
//! 7. **tag 名保留** — the tags `:macro` and `:alias` keep working, and
//!    the legacy refusal texts stay.
//! 8. **类型化拒绝** — every malformed local spec is a compile-time
//!    diagnostic that NAMES THE KIND (`macro` / `alias`) or the
//!    offending NAME, never a silent swallow, never a runtime failure:
//!    the block's body never runs.
use std::fs;
use std::path::PathBuf;

use zio_core::bootstrap::{self, ModuleRoots};
use zio_core::context::EvalContext;
use zio_core::error::EvalError;
use zio_core::value::Value;

fn ctx() -> EvalContext {
    bootstrap::language_context(ModuleRoots::empty()).expect("bootstrap")
}

fn run(ctx: &EvalContext, name: &str, source: &str) -> Result<Value, EvalError> {
    zio_core::bytecode::run_source(ctx, name, source)
}

fn run_ok(source: &str) -> Value {
    run(&ctx(), "local-syntax", source).expect("the local syntax program must compile and run")
}

/// A malformed spec is refused while the form COMPILES: the block's
/// body never runs. The body bumps a counter, so the refusal is proven
/// compile-time by the counter still reading 0 afterwards.
fn assert_spec_refused(spec: &str, expected: &[&str]) {
    let context = ctx();
    let source = format!("(defvar ran 0)\n(with-syntax [{spec}] (set! ran (+ ran 1)))\n");
    let error = run(&context, "refusal", &source)
        .expect_err("a malformed local spec must be refused at compile time");
    let message = error.to_string();
    assert!(
        expected.iter().any(|needle| message.contains(needle)),
        "the diagnostic must name one of {expected:?}: {message}"
    );
    let counter = run(&context, "after", "(list ran)").expect("the counter must be readable");
    assert_eq!(
        format!("{counter}"),
        "(0)",
        "the refusal must happen while the form compiles — the body never runs: {message}"
    );
}

/// A compile-time refusal whose message must name the offending NAME
/// (the compile-file rule: the target must exist when the block
/// compiles).
fn assert_named_refusal(spec: &str, expected: &str) {
    assert_spec_refused(spec, &[expected]);
}

// ── 1. 局部定义 ────────────────────────────────────────────────────────

/// A local macro definition expands inside its own block and is gone
/// after it: the local lane never enters the unit's own macro table.
#[test]
fn a_local_macro_definition_expands_inside_its_block_and_vanishes_after_it() {
    let context = ctx();
    let source = r#"
(with-syntax [(:macro (defmacro local-m [] (list 'quote 7)))]
  (list (local-m) :inside))
"#;
    let value = run(&context, "inside", source).expect("the local block must compile");
    assert_eq!(
        format!("{value}"),
        "(7 :inside)",
        "the local macro must expand inside its block: {value}"
    );
    // The SAME context, one form later: the name is gone — the local
    // lane never leaked into the unit's own macro table.
    let error =
        run(&context, "after", "(local-m)").expect_err("a local macro must not outlive its block");
    assert!(
        error.to_string().contains("local-m"),
        "the refusal must name the local macro: {error}"
    );
}

/// The expansion is baked into the code compiled inside the block: a
/// function defined in the block keeps working after the block ended.
#[test]
fn a_local_macro_expands_inside_a_function_compiled_in_the_block() {
    let source = r#"
(def probe (with-syntax [(:macro (defmacro m [] (list 'quote 3)))] (fn [] (m))))
(funcall probe)
"#;
    let value = run_ok(source);
    assert_eq!(
        format!("{value}"),
        "3",
        "the local macro must expand while the function compiles: {value}"
    );
}

/// A LOCAL hygienic definition is a local definition like any other:
/// it expands inside its block, it keeps the definition-site hygiene
/// of `defsyntax`, and it is gone after the block.
#[test]
fn a_local_hygienic_definition_expands_and_keeps_its_definition_site() {
    let source = r#"
(defn helper [x] (* x 10))
(with-syntax [(:macro (defsyntax local-times10 () ((_ e) (helper e))))]
  (flet ((helper [x] (* x 1000))) (local-times10 4)))
"#;
    let value = run_ok(source);
    assert_eq!(
        format!("{value}"),
        "40",
        "the local hygienic macro must answer through its definition site: {value}"
    );
}

// ── 2. 嵌套与还原 ──────────────────────────────────────────────────────

/// Nested blocks shadow outward-in, and the outer block's lane is
/// restored when the inner block ends.
#[test]
fn nested_local_macro_blocks_shadow_inward_and_restore_outward() {
    let source = r#"
(with-syntax [(:macro (defmacro m [] (list 'quote 1)))]
  (list (m)
        (with-syntax [(:macro (defmacro m [] (list 'quote 2)))] (m))
        (m)))
"#;
    let value = run_ok(source);
    assert_eq!(
        format!("{value}"),
        "(1 2 1)",
        "the inner block must shadow, and the outer lane must come back: {value}"
    );
}

/// Two specs of the SAME kind in ONE block: the later-assembled one
/// wins — the block's own assembly order is precedence order, exactly
/// as the tag lane's last-spec-wins rule reads.
#[test]
fn two_local_specs_of_one_kind_in_one_block_take_the_later_one() {
    let source = r#"
(defmacro first-m [] (list 'quote 1))
(defmacro second-m [] (list 'quote 2))
(defn helper [x] (* x 10))
(defn helper2 [x] (* x 100))
(with-syntax [(:macro m first-m) (:macro m second-m)
              (:alias h helper) (:alias h helper2)]
  (list (m) (h 1)))
"#;
    let value = run_ok(source);
    assert_eq!(
        format!("{value}"),
        "(2 100)",
        "the later spec of a kind must win inside one block: {value}"
    );
}

// ── 3. 既有宏（普通 / 卫生）────────────────────────────────────────────

/// A local binding for an EXISTING plain procedural macro: the local
/// name expands as that macro.
#[test]
fn a_local_macro_binding_covers_an_existing_plain_macro() {
    let source = r#"
(defmacro twice [x] (list '+ x x))
(with-syntax [(:macro plain-alias twice)]
  (plain-alias 21))
"#;
    let value = run_ok(source);
    assert_eq!(
        format!("{value}"),
        "42",
        "the local name must expand as the existing macro: {value}"
    );
}

/// A local binding for an EXISTING hygienic macro keeps the macro's
/// definition-site hygiene (ADR-087): the template's free reference
/// still resolves at the macro's definition site, never at the use
/// site's `flet`.
#[test]
fn a_local_macro_binding_keeps_the_hygienic_macros_definition_site() {
    let source = r#"
(defn helper [x] (* x 10))
(defsyntax times10 () ((_ e) (helper e)))
(with-syntax [(:macro hygienic-alias times10)]
  (flet ((helper [x] (* x 1000))) (hygienic-alias 4)))
"#;
    let value = run_ok(source);
    assert_eq!(
        format!("{value}"),
        "40",
        "the hygienic macro's definition-site helper must answer: {value}"
    );
}

/// A local BINDING for an existing macro shadows the unit's own macro
/// of the same name inside the block — the local lane wins where it is
/// open — and the unit's own macro answers again after it.
#[test]
fn a_local_macro_binding_shadows_the_units_own_macro_and_gives_it_back() {
    let context = ctx();
    let source = r#"
(defmacro m [] (list 'quote 1))
(defmacro other [] (list 'quote 2))
(list (with-syntax [(:macro m other)] (m)) (m))
"#;
    let value = run(&context, "shadow", source).expect("the local binding must compile");
    assert_eq!(
        format!("{value}"),
        "(2 1)",
        "the local binding must win inside the block, and the unit's macro must come back: {value}"
    );
}

// ── 4. 别名 ────────────────────────────────────────────────────────────

/// The alias target is the ASSEMBLY-POINT binding: a use-site binding
/// of the TARGET name never captures the alias.
#[test]
fn a_local_alias_targets_the_assembly_point_binding_not_the_use_site() {
    let source = r#"
(defn helper [x] (* x 10))
(with-syntax [(:alias my-helper helper)]
  (flet ((helper [x] (* x 1000))) (my-helper 4)))
"#;
    let value = run_ok(source);
    assert_eq!(
        format!("{value}"),
        "40",
        "the alias must keep the target it was assembled with: {value}"
    );
}

/// The alias NAME is an ordinary lexical binding: a real `flet` at the
/// use site shadows it (ADR-087 词法 tier).
#[test]
fn a_local_alias_is_shadowed_by_a_use_site_binding() {
    let source = r#"
(defn helper [x] (* x 10))
(with-syntax [(:alias my-helper helper)]
  (list (my-helper 4)
        (flet ((my-helper [x] (* x 1000))) (my-helper 4))))
"#;
    let value = run_ok(source);
    assert_eq!(
        format!("{value}"),
        "(40 4000)",
        "the use-site binding must shadow the local alias: {value}"
    );
}

/// The value and function slots stay independent: an alias to a value
/// reads in the value slot, an alias to a function calls in the head
/// slot.
#[test]
fn a_local_alias_resolves_in_the_slot_its_target_lives_in() {
    let source = r#"
(def answer 42)
(defn helper [x] (* x 10))
(with-syntax [(:alias my-answer answer) (:alias my-helper helper)]
  (list my-answer (my-helper 4)))
"#;
    let value = run_ok(source);
    assert_eq!(
        format!("{value}"),
        "(42 40)",
        "each alias must resolve in its target's own slot: {value}"
    );
}

// ── 5. 不外泄 ──────────────────────────────────────────────────────────

/// A function compiled BEFORE the block keeps the macro it was compiled
/// with; the local macro reaches only the block's own body, and the
/// unit's own macro is back after the block.
#[test]
fn a_local_macro_does_not_reach_an_already_compiled_function() {
    let source = r#"
(defmacro m [] (list 'quote 1))
(defn before [] (m))
(def inside (with-syntax [(:macro (defmacro m [] (list 'quote 2)))] (m)))
(list (before) inside (m))
"#;
    let value = run_ok(source);
    assert_eq!(
        format!("{value}"),
        "(1 2 1)",
        "the local macro must reach only its own block: {value}"
    );
}

/// A granted module root whose `pkg/ext` module exports a plain
/// procedural macro, a hygienic macro (whose template calls the
/// module's PRIVATE helper) and a function compiled with that macro.
struct Root {
    dir: PathBuf,
    ctx: EvalContext,
}

impl Root {
    fn new(name: &str) -> Self {
        let dir =
            std::env::temp_dir().join(format!("zio-local-syntax-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("pkg")).expect("root dir");
        fs::write(
            dir.join("pkg/ext.zio"),
            "(module pkg/ext (edition 1) (export [twice times10 run])\n\
             (defn hidden [x] (* x 10))\n\
             (defmacro twice [x] (list '+ x x))\n\
             (defsyntax times10 () ((_ e) (hidden e)))\n\
             (defn run [] (times10 4)))\n",
        )
        .expect("write pkg/ext.zio");
        let roots = ModuleRoots::new(vec![dir.clone()]).expect("granted root");
        let ctx = bootstrap::language_context(roots).expect("language context");
        Root { dir, ctx }
    }

    fn run_vm(&self, name: &str, src: &str) -> Result<Value, EvalError> {
        run(&self.ctx, name, src)
    }
}

impl Drop for Root {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

/// The local binding covers an IMPORTED macro: the imported plain
/// procedural macro expands under the local name, and the imported
/// hygienic macro keeps its definition site — the caller's own `flet`
/// on the definition module's private helper name captures nothing.
#[test]
fn a_local_macro_binding_covers_an_imported_macro() {
    let root = Root::new("import");
    root.run_vm("load", "(require [pkg/ext :refer [twice times10 run]])")
        .expect("the require must install the exported macros");
    let value = root
        .run_vm(
            "use",
            "(list (with-syntax [(:macro local-twice twice)] (local-twice 21))\
                    (with-syntax [(:macro local-times10 times10)]\
                      (flet ((hidden [x] (* x 1000))) (local-times10 4))))",
        )
        .expect("the local bindings must compile");
    assert_eq!(
        format!("{value}"),
        "(42 40)",
        "the imported macros must expand under the local names: {value}"
    );
}

/// The local lane reaches neither an imported macro nor a function
/// compiled in ANOTHER module: the external function keeps the macro it
/// was compiled with, whatever the local block defines.
#[test]
fn a_local_lane_does_not_reach_an_external_module() {
    let root = Root::new("external");
    root.run_vm("load", "(require [pkg/ext :refer [twice times10 run]])")
        .expect("the require must install the exported macros and function");
    let value = root
        .run_vm(
            "use",
            "(list (with-syntax [(:macro (defmacro times10 [] (list 'quote 0)))] (times10))\
                    (times10 4) (run))",
        )
        .expect("the local block must compile");
    assert_eq!(
        format!("{value}"),
        "(0 40 40)",
        "the external macro and function must stay untouched: {value}"
    );
}

/// A compile error inside the block leaks nothing: the unit's own macro
/// still answers on the next form.
#[test]
fn a_compile_error_inside_the_block_does_not_leak_the_local_lane() {
    let context = ctx();
    run(&context, "setup", "(defmacro m [] (list 'quote 1))").expect("the setup must compile");
    // The raw block has no assembled tag: the typed refusal happens
    // while the block's body compiles — with the local lane already
    // open.
    let error = run(
        &context,
        "broken",
        "(with-syntax [(:macro (defmacro m [] (list 'quote 2)))] #unknown< x >#)",
    )
    .expect_err("the unassembled raw block must fail compilation");
    assert!(
        error.to_string().contains("tag-not-assembled"),
        "expected the typed unassembled category: {error}"
    );
    let value = run(&context, "after", "(m)").expect("the unit's own macro must still answer");
    assert_eq!(
        format!("{value}"),
        "1",
        "a failed compile must not leave the local lane behind: {value}"
    );
}

// ── 6. Assembly 定义处 ─────────────────────────────────────────────────

/// `defassembly`'s `:syntax` clause carries the same spec face, and
/// captures its lanes at the DEFINING unit: a later redefinition of the
/// macro in that unit cannot re-bind the assembly's captured macro.
#[test]
fn the_assembly_syntax_clause_captures_its_local_lanes_at_the_definition() {
    let setup = r#"
(defmacro m [] (list 'quote 1))
(defn helper [x] (* x 10))
(defassembly A (:syntax [(:macro local-m m) (:alias local-helper helper)]))
(defmacro m [] (list 'quote 2))
"#;
    let context = ctx();
    run(&context, "setup", setup).expect("the assembly must compile");
    let value = run(
        &context,
        "use",
        "(with-assembly [A] (list (local-m) (local-helper 4)))",
    )
    .expect("the assembly's local lane must assemble");
    assert_eq!(
        format!("{value}"),
        "(1 40)",
        "the assembly must keep its definition-time lanes: {value}"
    );
    // The assembly's lane lives exactly as long as the form.
    let error = run(&context, "after", "(local-m)")
        .expect_err("the assembly's local macro must not outlive the form");
    assert!(
        error.to_string().contains("local-m"),
        "the refusal must name the local macro: {error}"
    );
}

/// `:tags` carries tags only — a local spec is refused there.
#[test]
fn the_assembly_tags_clause_carries_tags_only() {
    let error = run(
        &ctx(),
        "refusal",
        "(defmacro m [] (list 'quote 1))\n(defassembly B (:tags [(:macro local-m m)]))",
    )
    .expect_err("a local spec must be refused in the :tags clause");
    let message = error.to_string();
    assert!(
        message.contains(":tags"),
        "the diagnostic must name the :tags clause: {message}"
    );
}

// ── 7. tag 名保留 ──────────────────────────────────────────────────────

/// The tag names `:macro` and `:alias` are ordinary tags: a two-element
/// spec with a symbol handler stays the legacy tag spec, and the raw
/// block of that tag assembles through the named handler.
#[test]
fn the_tags_named_macro_and_alias_are_still_tags() {
    let source = r#"
(defun h [tag params body spans] (list 'quote :ok))
(list (with-syntax [(:macro h)] #macro< x >#)
      (with-syntax [(:alias h)] #alias< y >#))
"#;
    let value = run_ok(source);
    assert_eq!(
        format!("{value}"),
        "(:ok :ok)",
        "the tag names must keep working: {value}"
    );
}

/// A SYMBOL-headed spec keeps the legacy reading: a malformed one is
/// still refused with the legacy text, so the shipped tag lane's
/// refusal never changes.
#[test]
fn a_symbol_headed_malformed_spec_keeps_the_legacy_refusal() {
    let error = run(&ctx(), "legacy", "(with-syntax [(js h extra)] 1)")
        .expect_err("a malformed symbol-headed spec must be refused");
    let message = error.to_string();
    assert!(
        message.contains("spec must be (tag handler)"),
        "the legacy refusal text must stay: {message}"
    );
    let error = run(
        &ctx(),
        "legacy-tags",
        "(defassembly C (:syntax [(js h extra)]))",
    )
    .expect_err("a malformed symbol-headed assembly spec must be refused");
    let message = error.to_string();
    assert!(
        message.contains("spec must be (tag handler)"),
        "the legacy assembly refusal text must stay: {message}"
    );
}

// ── 8. 类型化拒绝 ──────────────────────────────────────────────────────

/// Every malformed local spec is a compile-time diagnostic naming the
/// offending KIND — never a silent swallow, never a runtime failure.
#[test]
fn a_malformed_local_spec_is_a_typed_compile_refusal() {
    // The alias name must be a name.
    assert_spec_refused("(:alias 42 helper)", &["alias"]);
    // A wrong arity for the kind.
    assert_spec_refused("(:alias helper helper extra)", &["alias"]);
    // The alias target must be a name.
    assert_spec_refused("(:alias local-h 42)", &["alias"]);
    // A local definition must be a defmacro / defsyntax form.
    assert_spec_refused("(:macro (defn f [] 1))", &["macro"]);
    // Only :macro carries a local definition: a :alias spec with a
    // list second item is refused, and the diagnostic names a kind —
    // never the legacy "spec must be (tag handler)" text.
    let error = run(
        &ctx(),
        "refusal",
        "(defvar ran 0)\n(with-syntax [(:alias (defmacro f [] 1))] (set! ran (+ ran 1)))\n",
    )
    .expect_err("a local definition under :alias must be refused");
    let message = error.to_string();
    assert!(
        message.contains("alias") || message.contains("macro"),
        "the diagnostic must name the offending kind: {message}"
    );
    assert!(
        !message.contains("spec must be (tag handler)"),
        "a local spec must not degrade into the legacy tag refusal: {message}"
    );
    // A two-element keyword-headed spec is a TAG spec: its handler must
    // be a named function, exactly as before.
    assert_spec_refused("(:macro 42)", &["handler must be a named function"]);
}

/// The compile-file rule: the local target must exist when the block
/// compiles, and the diagnostic must name it.
#[test]
fn an_unresolvable_local_target_is_refused_by_name() {
    assert_named_refusal("(:macro local-x no-such-macro)", "no-such-macro");
    assert_named_refusal("(:alias local-h no-such-target)", "no-such-target");
}
