//! ADR-093 Stage 1 (L1) contract: behavior protocols as first-class ZOS
//! objects — the `defprotocol` / `extend-protocol` macro surface in
//! `core.zio` over the `protocol-make` / `protocol-extend!` /
//! `protocol-dispatch` / `satisfies?` natives.
//!
//! Pinned semantics (ADR-085 决定 2/9 as revised by ADR-093 §2.2):
//! * A protocol is NOT a set of ZOS generic functions — methods are
//!   invoked by explicit `protocol-dispatch`, never by a global name.
//! * The declared method set is the capability contract: extending an
//!   undeclared method is a typed refusal.
//! * Extensions pin the class identity resolved at extension time:
//!   revisions of the same class keep the implementation (ADR-068), an
//!   unrelated same-name class does not inherit it; builtin leaf classes
//!   match by name.
//! * Dispatch walks the CPL, most specific first; no applicable
//!   implementation is a catchable `type-error`, never a silent fallback.
//! * `satisfies?` and `is-a` stay separate judgments and refuse to
//!   double for each other.

use zio_core::bootstrap::{self, ModuleRoots};
use zio_core::bytecode;
use zio_core::context::EvalContext;
use zio_core::error::EvalError;
use zio_core::interpreter;
use zio_core::value::Value;

use crate::face_support;

#[derive(Debug, Clone, Copy)]
enum Face {
    Ast,
    Meta,
    Vm,
}

const FACES: [Face; 3] = [Face::Ast, Face::Meta, Face::Vm];

fn context() -> EvalContext {
    bootstrap::language_context(ModuleRoots::empty()).expect("language context")
}

fn run(face: Face, ctx: &EvalContext, source: &str) -> Result<Value, EvalError> {
    match face {
        Face::Ast => bootstrap::eval_source(ctx, "protocol_contract.zio", source),
        Face::Meta => interpreter::eval_source(ctx, "protocol_contract.zio", source),
        Face::Vm => bytecode::run_source(ctx, "protocol_contract.zio", source),
    }
}

fn value(source: &str) -> Value {
    let mut result: Option<Value> = None;
    for face in FACES {
        let ctx = context();
        let val = run(face, &ctx, source)
            .unwrap_or_else(|error| panic!("{face:?}: {source} failed: {error}"));
        match &result {
            None => result = Some(val),
            Some(first) => {
                face_support::assert_same_observation(first, &val, &format!("{face:?}: {source}"))
            }
        }
    }
    result.expect("at least one face")
}

fn error(source: &str) -> String {
    let mut message = String::new();
    for (index, face) in FACES.iter().enumerate() {
        let ctx = context();
        let err = run(*face, &ctx, source)
            .err()
            .unwrap_or_else(|| panic!("{face:?}: {source} unexpectedly succeeded"));
        if index == 0 {
            message = err.to_string();
        }
    }
    message
}

fn booleans(items: &[bool]) -> Value {
    Value::Vector(std::sync::Arc::new(
        items.iter().map(|b| Value::Boolean(*b)).collect(),
    ))
}

const SPEAK_DEF: &str = "(defprotocol Speak (say [this]) (greet [this other]))\
    \n(defclass dog nil ())\
    \n(defclass cat nil ())\
    \n(extend-protocol Speak dog\
    \n  (say [this] \"woof\")\
    \n  (greet [this other] (str \"dog meets \" other)))\
    \n(extend-protocol Speak cat (say [this] \"meow\"))\n";

// ── 1. 协议是一等对象，不是泛型函数集合 ──────────────────────────────

#[test]
fn defprotocol_binds_a_first_class_protocol_object() {
    let v = value(&format!(
        "{SPEAK_DEF}(vector (class-name (class-of Speak)) (fn? Speak) (protocol-dispatch Speak 'say (make-instance dog)))"
    ));
    let Value::Vector(parts) = &v else {
        panic!("expected a vector, got {v:?}");
    };
    assert_eq!(parts[0], Value::Symbol("Protocol".into()));
    assert_eq!(parts[1], Value::Boolean(false));
    assert_eq!(parts[2], Value::String("woof".into()));
}

fn vector_of(items: impl IntoIterator<Item = Value>) -> Value {
    Value::Vector(std::sync::Arc::new(items.into_iter().collect()))
}

#[test]
fn methods_are_not_global_function_names() {
    // The method name `say` is not a function-slot binding: the protocol
    // entry is orthogonal to ZOS generic functions.
    let message = error(&format!("{SPEAK_DEF}(say (make-instance dog))"));
    assert!(
        message.to_lowercase().contains("say"),
        "message should name the missing binding: {message}"
    );
}

// ── 2. 分派：CPL 最具体优先，无可实现报 type-error ───────────────────

#[test]
fn dispatch_selects_by_receiver_class() {
    let v = value(&format!(
        "{SPEAK_DEF}(vector (protocol-dispatch Speak 'say (make-instance dog))\
        \n                      (protocol-dispatch Speak 'say (make-instance cat))\
        \n                      (protocol-dispatch Speak 'greet (make-instance dog) \"cat\"))"
    ));
    assert_eq!(
        v,
        vector_of([
            Value::String("woof".into()),
            Value::String("meow".into()),
            Value::String("dog meets cat".into()),
        ])
    );
}

#[test]
fn dispatch_walks_the_cpl_most_specific_first() {
    let v = value(
        "(defprotocol Speak (say [this]))\
        \n(defclass animal nil ())\
        \n(defclass dog animal ())\
        \n(extend-protocol Speak animal (say [this] \"generic\"))\
        \n(extend-protocol Speak dog (say [this] \"woof\"))\
        \n(vector (protocol-dispatch Speak 'say (make-instance dog))\
        \n        (protocol-dispatch Speak 'say (make-instance animal)))",
    );
    assert_eq!(
        v,
        vector_of([
            Value::String("woof".into()),
            Value::String("generic".into()),
        ])
    );

    // Without a dog-specific extension the animal implementation applies.
    let v = value(
        "(defprotocol Speak (say [this]))\
        \n(defclass animal nil ())\
        \n(defclass dog animal ())\
        \n(extend-protocol Speak animal (say [this] \"generic\"))\
        \n(protocol-dispatch Speak 'say (make-instance dog))",
    );
    assert_eq!(v, Value::String("generic".into()));
}
#[test]
fn dispatch_without_an_implementation_is_a_catchable_type_error() {
    let caught = value(&format!(
        "{SPEAK_DEF}(try (protocol-dispatch Speak 'say 42) (catch type-error e (get e :type)))"
    ));
    assert_eq!(caught, Value::String("type-error".into()));
}

// ── 3. 能力契约：未声明方法拒绝，扩展钉住类身份 ──────────────────────

#[test]
fn extending_an_undeclared_method_is_a_typed_refusal() {
    let message = error(&format!(
        "{SPEAK_DEF}(extend-protocol Speak dog (fly [this] :up))"
    ));
    assert!(message.contains("fly"), "message: {message}");
}

#[test]
fn builtin_leaf_classes_extend_and_dispatch_by_name() {
    let v = value(
        "(defprotocol Show (show [this]))\
        \n(extend-protocol Show Integer (show [this] \"int\"))\
        \n(vector (protocol-dispatch Show 'show 42) (satisfies? 42 Show))",
    );
    assert_eq!(
        v,
        vector_of([Value::String("int".into()), Value::Boolean(true),])
    );
}

#[test]
fn re_extension_last_wins_deterministically() {
    let v = value(
        "(defprotocol Speak (say [this]))\
        \n(defclass dog nil ())\
        \n(extend-protocol Speak dog (say [this] \"first\"))\
        \n(extend-protocol Speak dog (say [this] \"second\"))\
        \n(protocol-dispatch Speak 'say (make-instance dog))",
    );
    assert_eq!(v, Value::String("second".into()));
}

// ── 4. satisfies? 与 is-a 分离 ───────────────────────────────────────

#[test]
fn satisfies_q_requires_every_declared_method() {
    let v = value(&format!(
        "{SPEAK_DEF}(defclass bird nil ())\
        \n(vector (satisfies? (make-instance dog) Speak)\
        \n        (satisfies? (make-instance cat) Speak)\
        \n        (satisfies? (make-instance bird) Speak))"
    ));
    // cat declares only `say` — greet is unimplemented, so the protocol
    // is not satisfied even though dispatch of say works.
    assert_eq!(v, booleans(&[true, false, false]));
}

#[test]
fn satisfies_q_and_is_a_refuse_to_double_for_each_other() {
    // satisfies? is not a class predicate…
    let message = error("(satisfies? 5 'Integer)");
    assert!(message.contains("Integer"), "message: {message}");
    // …and is-a is not a protocol predicate.
    let caught = value(&format!(
        "{SPEAK_DEF}(try (is-a (make-instance dog) Speak) (catch type-error e (get e :type)))"
    ));
    assert_eq!(caught, Value::String("type-error".into()));
}

// ── 5. 内核协议对象的私有性 ──────────────────────────────────────────

#[test]
fn kernel_protocol_records_refuse_instantiation() {
    let message = error(&format!("{SPEAK_DEF}(make-instance Speak)"));
    assert!(
        message.contains("private") || message.contains("Protocol"),
        "message: {message}"
    );
}

// ── 6. 方法声明的合法性与重复拒绝 ────────────────────────────────────

#[test]
fn duplicate_method_declarations_are_refused() {
    let message = error("(defprotocol P (m [this]) (m [that]))");
    assert!(message.contains("m"), "message: {message}");
    let caught =
        value("(try (defprotocol P (m [this]) (m [that])) (catch type-error e (get e :type)))");
    assert_eq!(caught, Value::String("type-error".into()));
}

#[test]
fn an_illegal_method_specification_is_refused() {
    // A method declaration must be a name symbol or a (name …) form.
    let message = error("(defprotocol Q (42))");
    assert!(message.contains("method"), "message: {message}");
    let caught = value("(try (defprotocol Q (42)) (catch type-error e (get e :type)))");
    assert_eq!(caught, Value::String("type-error".into()));
}

#[test]
fn satisfies_q_follows_the_cpl_through_inheritance() {
    // The implementation installed for `animal` serves `dog`: a protocol
    // implementation covers the class and its descendants, exactly the
    // CPL walk dispatch performs.
    let v = value(
        "(defprotocol Speak (say [this]))\
        \n(defclass animal nil ())\
        \n(defclass dog animal ())\
        \n(extend-protocol Speak animal (say [this] \"generic\"))\
        \n(vector (satisfies? (make-instance dog) Speak)\
        \n        (satisfies? (make-instance animal) Speak))",
    );
    assert_eq!(v, booleans(&[true, true]));
}

// ── 7. image 往返：继承扩展、捕获闭包与负判定 ─────────────────────────

#[test]
fn registered_protocol_extensions_survive_a_real_image_roundtrip() {
    // The extension is registered on the PARENT class and its closures
    // capture a `let` binding at the extension site. After a real image
    // roundtrip the restored protocol must keep the kernel `Protocol`
    // class (the PROTOCOL_OBJECT rebind), the pinned class identity must
    // still match the restored descendant, the captured binding must
    // still be in scope, and the negative judgments stay negative.
    let ctx1 = context();
    let root = bootstrap::eval_source(
        &ctx1,
        "protocol_image.zio",
        "(defprotocol Named (label [this]) (tag [this]))\
        \n(defclass animal nil ())\
        \n(defclass dog animal ())\
        \n(defclass rock nil ())\
        \n{:proto (let ((mark \"species: \"))\
        \n          (do (extend-protocol Named animal\
        \n                (label [this] (str mark \"animal\"))\
        \n                (tag [this] (str mark \"tag\")))\
        \n              Named))\
        \n :animal animal :dog dog :rock rock}",
    )
    .expect("build protocol extensions");

    let image =
        zio_core::image::save::save_image(&ctx1, &[root], &zio_core::image::ImageLimits::default())
            .expect("save image");

    let ctx2 = context();
    let restored = zio_core::image::restore::restore_image(
        &ctx2,
        &image,
        &zio_core::image::ImageLimits::default(),
    )
    .expect("restore image");
    let Value::Map(entries) = &restored[0] else {
        panic!("expected the root map");
    };
    for (name, key) in [
        ("Named", "proto"),
        ("animal", "animal"),
        ("dog", "dog"),
        ("rock", "rock"),
    ] {
        let value = entries
            .get(&Value::Keyword(key.into()))
            .cloned()
            .unwrap_or_else(|| panic!("missing root :{key}"));
        ctx2.env.set(name.into(), value);
    }

    let v = bootstrap::eval_source(
        &ctx2,
        "after_protocol_image.zio",
        "(vector (class-name (class-of Named))\
        \n        (satisfies? (make-instance dog) Named)\
        \n        (protocol-dispatch Named 'label (make-instance dog))\
        \n        (protocol-dispatch Named 'tag (make-instance dog))\
        \n        (satisfies? (make-instance rock) Named)\
        \n        (try (protocol-dispatch Named 'label (make-instance rock))\
        \n             (catch type-error e (get e :type))))",
    )
    .expect("post-restore protocol judgment");
    let Value::Vector(parts) = &v else {
        panic!("expected a vector, got {v:?}");
    };
    assert_eq!(parts[0], Value::Symbol("Protocol".into()));
    assert_eq!(parts[1], Value::Boolean(true));
    assert_eq!(parts[2], Value::String("species: animal".into()));
    assert_eq!(parts[3], Value::String("species: tag".into()));
    assert_eq!(parts[4], Value::Boolean(false));
    assert_eq!(parts[5], Value::String("type-error".into()));
}

// ── 8. Issue #103: protocol methods are backed by real ZOS GFObjects ────

#[test]
fn protocol_generic_interoperates_with_zos_explain_dispatch_and_add_method_around() {
    // Each declared protocol method is backed by a real ZOS GFObject accessible
    // via `protocol-generic` (without polluting the global function namespace).
    // Installing an `:around` method via `add-method!` on `(protocol-generic Speak 'say)`
    // composes with `protocol-dispatch` through the unified ZOS dispatch engine,
    // and `explain-dispatch` inspects the backing GF directly.
    let v = value(&format!(
        "{SPEAK_DEF}\
        \n(def say-gf (protocol-generic Speak 'say))\
        \n(add-method! say-gf :around '(dog) (fn (this) (str \"[\" (call-next-method this) \"]\")))\
        \n(vector (protocol-dispatch Speak 'say (make-instance dog))\
        \n        (protocol-dispatch Speak 'say (make-instance cat))\
        \n        (generic-function-name say-gf)\
        \n        (map? (explain-dispatch say-gf (make-instance dog))))"
    ));
    assert_eq!(
        v,
        vector_of([
            Value::String("[woof]".into()),
            Value::String("meow".into()),
            Value::Symbol("Speak/say".into()),
            Value::Boolean(true),
        ])
    );
}
