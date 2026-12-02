//! ZOS object access and reflection builtins.
//!
//! These go through the `zos` layer's public helpers; the only GF
//! downcast lives in `zos::apply`.

use im::vector;

use crate::context::EvalEngine;
use crate::env::Env;
use crate::error::EvalError;
use crate::gc::Gc;
use crate::value::{NativeFn, NativeMetadata, Value};
use std::sync::Arc;

// ── ZOS Object Operations ─────────────────────────────────────────

// ── Registration metadata (L7 第二批) ───────────────────────────────
// doc 首行 `(name args) — 中文摘要`，缩进行为说明与 `;; => 结果` 示例，
// 约定见 docs/libdoc-convention.md。

static SLOT_VALUE_META: NativeMetadata = NativeMetadata {
    params: &["instance", "slot"],
    rest: None,
    doc: "(slot-value instance slot) — 返回实例 instance 中槽 slot 的值。
slot 用 keyword 或符号命名；instance 必须是 ZOS 实例对象，
槽不存在时报错 slot not found，存在但未绑定时报错 UninitializedBinding。

  (slot-value obj :name)
  ;; => 槽 :name 的值",
    category: "zos-access",
};

static MAKE_INSTANCE_META: NativeMetadata = NativeMetadata {
    params: &["class"],
    rest: Some("initarg val ..."),
    doc: "(make-instance class initarg val ...) — 创建 class 的实例并按 initarg 对与 :initform 初始化槽。
class 可以是类对象或绑定了类对象的符号（按当前环境查找）；
initarg 优先于 :initform，重复 initarg 后者覆盖，未知 initarg 报错，
未提供 initarg 且有 :initform 的槽在此时求值，既无 initarg 也无 :initform 的槽保持未绑定。

  (make-instance 'Point :x 1 :y 2)
  ;; => Point 实例",
    category: "zos-access",
};

static IS_A_META: NativeMetadata = NativeMetadata {
    params: &["value", "class"],
    rest: None,
    doc: "(is-a value class) — 判断值 value 是否属于类 class（或其 C3 继承链包含 class）。
class 可以是类对象或类名符号（含内置类名如 Integer、String、TObject）；
对类重定义后的实例按已提交版本判定，返回布尔值 true 或 false。

  (is-a 42 'Integer)
  ;; => true",
    category: "zos-access",
};

static CLASS_OF_META: NativeMetadata = NativeMetadata {
    params: &["obj"],
    rest: None,
    doc: "(class-of obj) — 返回 obj 的类名符号。
对任何值都有定义：对象返回其类名，内置值返回 Integer、String、
List 之类的内置类名；nil 返回 Nil。

  (class-of \"hi\")
  ;; => String",
    category: "zos-access",
};

static CLASS_NAME_META: NativeMetadata = NativeMetadata {
    params: &["class"],
    rest: None,
    doc: "(class-name class) — 返回类对象 class 的名字符号。
class 必须是类对象（实例对象也可以，取其头部类）；其他类型按类型拒绝。

  (class-name (class-of \"hi\"))
  ;; => String",
    category: "zos-access",
};

static CLASS_DIRECT_SUPERCLASSES_META: NativeMetadata = NativeMetadata {
    params: &["class"],
    rest: None,
    doc: "(class-direct-superclasses class) — 返回 class 的直接超类名列表。
class 必须是类对象；返回的是名字符号组成的列表。

  (class-direct-superclasses Point)
  ;; => (Object)（示例）",
    category: "zos-access",
};

static CLASS_PRECEDENCE_LIST_META: NativeMetadata = NativeMetadata {
    params: &["class"],
    rest: None,
    doc: "(class-precedence-list class) — 返回 class 的类优先级列表（CPL）。
class 必须是类对象；按从近到远的顺序返回名字符号组成的列表。

  (class-precedence-list Point)
  ;; => (Point Object)（示例）",
    category: "zos-access",
};

static CLASS_SLOTS_META: NativeMetadata = NativeMetadata {
    params: &["class"],
    rest: None,
    doc: "(class-slots class) — 返回 class 定义的槽名列表。
class 必须是类对象；返回槽名符号组成的列表。

  (class-slots Point)
  ;; => (x y)（示例）",
    category: "zos-access",
};

static SLOT_DEFINITIONS_META: NativeMetadata = NativeMetadata {
    params: &["class"],
    rest: None,
    doc: "(slot-definitions class) — 返回 class 定义的槽名列表。
与 class-slots 相同的反射入口，按槽定义视角命名的别名；
class 必须是类对象。

  (slot-definitions Point)
  ;; => (x y)（示例）",
    category: "zos-access",
};

static GF_NAME_META: NativeMetadata = NativeMetadata {
    params: &["gf"],
    rest: None,
    doc: "(generic-function-name gf) — 返回泛型函数 gf 的名字符号。
gf 必须是泛型函数对象；其他对象与类型按类型拒绝。

  (generic-function-name area)
  ;; => area",
    category: "zos-access",
};

static GF_METHODS_META: NativeMetadata = NativeMetadata {
    params: &["gf"],
    rest: None,
    doc: "(generic-function-methods gf) — 返回泛型函数 gf 的方法描述列表。
每个方法描述为 ((specializer ...) :qualifier) 形式的列表：
specializer 是 T 或类名符号，qualifier 是 :primary、:before、:after、:around 之一。
gf 必须是泛型函数对象。

  (generic-function-methods area)
  ;; => (((Circle) :primary))（示例）",
    category: "zos-access",
};

/// (slot-value instance slot-name) → value
pub fn slot_value_fn(args: &[Value], engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 2 {
        return Err(EvalError::wrong_arg_count(2, args.len()));
    }
    let instance = match &args[0] {
        Value::Object(o) => o,
        other => return Err(EvalError::type_error("object", other.value_type())),
    };
    let slot_name = match &args[1] {
        Value::Keyword(k) => k.clone(),
        Value::Symbol(s) => s.clone(),
        other => {
            return Err(EvalError::type_error(
                "keyword or symbol",
                other.value_type(),
            ));
        }
    };
    if let Some(inst) = instance
        .as_any()
        .downcast_ref::<crate::value::ZosInstance>()
    {
        // ADR-068 决定 3: reading a slot is a touch — the instance is
        // upgraded to its class's current revision first.
        crate::zos::class::ensure_migrated(inst, engine)?;
        // ADR-085 槽协议五态读取（不存在 / 存在未绑定 / nil；只读与被拒在 Tier1 载体未达）
        crate::zos::class::read_instance_slot(inst, &slot_name)
    } else {
        Err(EvalError::type_error("ZosInstance", "non-instance object"))
    }
}

/// (make-instance class-name :slot1 val1 :slot2 val2 ...) → object
pub fn make_instance_fn(args: &[Value], engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.is_empty() || args.len() % 2 != 1 {
        return Err(EvalError::wrong_arg_count_min(1, args.len()));
    }

    // First arg is a class (as Value::Object from defclass, or looked up symbol)
    let class_ref = match &args[0] {
        Value::Object(o) => o.header().class.clone(),
        Value::Symbol(s) => {
            let class_val = engine
                .env()
                .get(s)
                .ok_or_else(|| EvalError::custom(format!("class not found: {s}")))?;
            match &class_val {
                Value::Object(o) => o.header().class.clone(),
                _ => {
                    return Err(EvalError::type_error(
                        "class object",
                        class_val.value_type(),
                    ));
                }
            }
        }
        other => return Err(EvalError::type_error("class object", other.value_type())),
    };
    // ADR-068: a new instance belongs to the class's COMMITTED revision,
    // not to whichever revision the name happened to be bound to.
    let class_ref = match class_ref.version.as_ref() {
        Some(version) => version.identity.current(),
        None => class_ref,
    };
    let effective = crate::zos::class::effective_slots(&class_ref);

    // 1. Validate initargs against effective slots (match by :initarg or
    // slot name); repeated initargs are deterministic with last-wins.
    let mut supplied: std::collections::HashMap<String, Value> = std::collections::HashMap::new();
    let mut i = 1;
    while i < args.len() {
        let key = match &args[i] {
            Value::Keyword(k) => k.clone(),
            Value::Symbol(s) => s.clone(),
            other => {
                return Err(EvalError::type_error(
                    "keyword or symbol",
                    other.value_type(),
                ));
            }
        };
        let target_slot = effective
            .iter()
            .find(|slot| slot.initargs.iter().any(|arg| arg == &key))
            .or_else(|| effective.iter().find(|slot| slot.name == key))
            .ok_or_else(|| {
                EvalError::custom(format!(
                    "unknown initarg :{key} for class {}",
                    class_ref.name
                ))
            })?;
        supplied.insert(target_slot.name.clone(), args[i + 1].clone());
        i += 2;
    }

    let mut instance = crate::value::ZosInstance::new(class_ref);

    // 2. Populate slots: initarg overrides initform; remaining slots with
    // `:initform` evaluate it at make-instance time (failure aborts
    // construction); slots with neither remain UNBOUND.
    for slot in &effective {
        if let Some(val) = supplied.remove(&slot.name) {
            instance.slots.insert(slot.name.clone(), val);
        } else if let Some(sexp) = slot.initform_as_sexp()? {
            let eval_env = slot.initform_env.as_ref().unwrap_or_else(|| engine.env());
            let mut result = engine.eval_expr(&sexp, eval_env, false)?;
            let val = loop {
                match result {
                    crate::special::TailResult::Value(v) => break v,
                    crate::special::TailResult::TailCall(func, call_args) => {
                        result = crate::eval::apply(func, call_args, engine)?;
                    }
                    crate::special::TailResult::Recur(_) => {
                        return Err(EvalError::recur_without_loop());
                    }
                }
            };
            crate::mvalues::clear();
            instance.slots.insert(slot.name.clone(), val);
        }
    }

    Ok(Value::object(Box::new(instance)))
}

/// (is-a value class-or-name) → boolean
pub fn is_a_fn(args: &[Value], engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 2 {
        return Err(EvalError::wrong_arg_count(2, args.len()));
    }
    Ok(Value::Boolean(crate::zos::class::is_a(
        &args[0], &args[1], engine,
    )?))
}

// ── ZOS Reflection API ─────────────────────────────────────────

/// (class-of obj) → symbol
pub fn class_of_fn(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    let class_name = match &args[0] {
        Value::Object(o) => o.header().class.name.clone(),
        Value::Nil => "Nil".into(),
        Value::Integer(_) | Value::BigInt(_) => "Integer".into(),
        Value::Rational(_) => "Rational".into(),
        Value::Float(_) => "Float".into(),
        Value::Complex(_) => "Complex".into(),
        Value::Boolean(_) => "Boolean".into(),
        Value::String(_) => "String".into(),
        Value::Symbol(_) => "Symbol".into(),
        Value::Keyword(_) => "Keyword".into(),
        Value::List(_, _) => "List".into(),
        Value::Vector(_) => "Vector".into(),
        Value::Map(_) => "Map".into(),
        Value::Set(_) => "Set".into(),
        Value::Function(_) => "Function".into(),
        Value::NativeFunction(_) => "NativeFunction".into(),
        Value::Macro(_) => "Macro".into(),
        Value::Char(_) => "Character".into(),
        Value::Condition(_) => "Condition".into(),
        Value::Package(_) => "Package".into(),
        Value::Buffer(_) => "Buffer".into(),
        Value::Future(_) => "Future".into(),
        Value::Continuation(_) => "Continuation".into(),
        Value::Channel(_) => "Channel".into(),
        Value::OpaqueHandle(_) => "OpaqueHandle".into(),
    };
    Ok(Value::Symbol(class_name))
}

/// (class-name class) → symbol
pub fn class_name_fn(args: &[Value], engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    let class_ref = value_to_class_ref(&args[0], engine)?;
    Ok(Value::Symbol(class_ref.name.clone()))
}
/// (class-direct-superclasses class) → list
pub fn class_direct_superclasses_fn(
    args: &[Value],
    engine: &dyn EvalEngine,
) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    let class_ref = value_to_class_ref(&args[0], engine)?;
    let supers: im::Vector<Value> = class_ref
        .superclasses
        .iter()
        .map(|c| Value::Symbol(c.name.clone()))
        .collect();
    Ok(Value::from_spine(Arc::new(supers)))
}

/// (class-precedence-list class) → list of symbols
pub fn class_precedence_list_fn(
    args: &[Value],
    engine: &dyn EvalEngine,
) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    let class_ref = value_to_class_ref(&args[0], engine)?;
    let cpl: im::Vector<Value> = class_ref
        .cpl
        .iter()
        .map(|name| Value::Symbol(name.clone()))
        .collect();
    Ok(Value::from_spine(Arc::new(cpl)))
}

/// (class-slots class) → list of slot name symbols
pub fn class_slots_fn(args: &[Value], engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    let class_ref = value_to_class_ref(&args[0], engine)?;
    let slots: im::Vector<Value> = class_ref
        .slots
        .iter()
        .map(|s| Value::Symbol(s.name.clone()))
        .collect();
    Ok(Value::from_spine(Arc::new(slots)))
}

/// (generic-function-name gf) → symbol
pub fn gf_name_fn(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    match &args[0] {
        Value::Object(o) => {
            if let Some(gf) = crate::zos::gf::gf_shared(o.inner()) {
                Ok(Value::Symbol(gf.name.clone()))
            } else {
                Err(EvalError::type_error("GenericFunction", "non-GF object"))
            }
        }
        other => Err(EvalError::type_error("GenericFunction", other.value_type())),
    }
}

/// (generic-function-methods gf) → list of method descriptions
pub fn gf_methods_fn(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    match &args[0] {
        Value::Object(o) => {
            if let Some(gf) = crate::zos::gf::gf_shared(o.inner()) {
                let mut methods: im::Vector<Value> = im::Vector::new();
                for m in &gf.methods() {
                    let specializers: im::Vector<Value> = m
                        .specializers
                        .iter()
                        .map(|s| match s {
                            crate::zos::gf::Specializer::T => Value::Keyword("t".into()),
                            crate::zos::gf::Specializer::Exact(name) => Value::Symbol(name.clone()),
                        })
                        .collect();
                    let qual = match m.qualifier {
                        crate::zos::gf::MethodQualifier::Primary => {
                            Value::Keyword("primary".into())
                        }
                        crate::zos::gf::MethodQualifier::Before => Value::Keyword("before".into()),
                        crate::zos::gf::MethodQualifier::After => Value::Keyword("after".into()),
                        crate::zos::gf::MethodQualifier::Around => Value::Keyword("around".into()),
                    };
                    let method_desc: im::Vector<Value> =
                        vector![Value::from_spine(Arc::new(specializers)), qual,];
                    methods.push_back(Value::from_spine(Arc::new(method_desc)));
                }
                Ok(Value::from_spine(Arc::new(methods)))
            } else {
                Err(EvalError::type_error("GenericFunction", "non-GF object"))
            }
        }
        other => Err(EvalError::type_error("GenericFunction", other.value_type())),
    }
}

// Helper: extract ClassRef from a Value (class object or instance)
//
// ADR-068: an instance is upgraded to its class's current revision when
// it is observed — the metadata a caller reads is the metadata of the
// revision the instance now presents.
fn value_to_class_ref(
    v: &Value,
    engine: &dyn EvalEngine,
) -> Result<crate::zos::object::ClassRef, EvalError> {
    match v {
        Value::Object(o) => {
            if let Some(instance) = o
                .inner()
                .as_any()
                .downcast_ref::<crate::value::ZosInstance>()
            {
                crate::zos::class::ensure_migrated(instance, engine)?;
                return Ok(crate::zos::class::instance_view_class(instance));
            }
            Ok(o.header().class.clone())
        }
        other => Err(EvalError::type_error("class object", other.value_type())),
    }
}

pub fn register(env: &Gc<Env>) {
    env.set_fn(
        "slot-value".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("slot-value", slot_value_fn).with_metadata(&SLOT_VALUE_META),
        )),
    );
    env.set_fn(
        "make-instance".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("make-instance", make_instance_fn).with_metadata(&MAKE_INSTANCE_META),
        )),
    );
    env.set_fn(
        "is-a".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("is-a", is_a_fn).with_metadata(&IS_A_META),
        )),
    );
    env.set_fn(
        "class-of".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("class-of", class_of_fn).with_metadata(&CLASS_OF_META),
        )),
    );
    env.set_fn(
        "class-name".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("class-name", class_name_fn).with_metadata(&CLASS_NAME_META),
        )),
    );
    env.set_fn(
        "class-direct-superclasses".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("class-direct-superclasses", class_direct_superclasses_fn)
                .with_metadata(&CLASS_DIRECT_SUPERCLASSES_META),
        )),
    );
    env.set_fn(
        "class-precedence-list".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("class-precedence-list", class_precedence_list_fn)
                .with_metadata(&CLASS_PRECEDENCE_LIST_META),
        )),
    );
    env.set_fn(
        "class-slots".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("class-slots", class_slots_fn).with_metadata(&CLASS_SLOTS_META),
        )),
    );
    env.set_fn(
        "slot-definitions".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("slot-definitions", class_slots_fn).with_metadata(&SLOT_DEFINITIONS_META),
        )),
    );
    env.set_fn(
        "generic-function-name".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("generic-function-name", gf_name_fn).with_metadata(&GF_NAME_META),
        )),
    );
    env.set_fn(
        "generic-function-methods".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("generic-function-methods", gf_methods_fn)
                .with_metadata(&GF_METHODS_META),
        )),
    );
}
