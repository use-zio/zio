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

static SET_SLOT_META: NativeMetadata = NativeMetadata {
    params: &["instance", "slot", "value"],
    rest: None,
    doc: "(set-slot! instance slot value) — 写入实例 instance 中槽 slot 的值为 value。
slot 用 keyword 或符号命名；实例槽写入该实例，:scope :class 共享槽写入
类版本共享存储（跨实例可见）。槽不存在报 slot not found；:readonly true
的槽在初始绑定后拒绝写入，报类型化 read-only 错误。

  (set-slot! obj :count 3)
  ;; => 3",
    category: "zos-access",
};

static SLOT_VALUE_META: NativeMetadata = NativeMetadata {
    params: &["instance", "slot"],
    rest: None,
    doc: "(slot-value instance slot) — 返回实例 instance 中槽 slot 的值。
slot 用 keyword 或符号命名；instance 必须是 ZOS 实例对象，
槽不存在时报错 slot not found，存在但未绑定时报错 UninitializedBinding。
写入用 set-slot!。

  (slot-value obj :name)
  ;; => 槽 :name 的值",
    category: "zos-access",
};

static MAKE_INSTANCE_META: NativeMetadata = NativeMetadata {
    params: &["class"],
    rest: Some("initarg val ..."),
    doc:
        "(make-instance class initarg val ...) — 创建 class 的实例并按 initarg 对与 :init 初始化槽。
class 可以是类对象或绑定了类对象的符号（按当前环境查找）；
initarg 默认自动推断为 :<槽名>（:arg 显式指定，:arg nil 禁止传参）；
initarg 优先于 :init，显式传入匹配 initarg 时该槽 :init 完全不求值，
重复 initarg 后者覆盖，未知 initarg 报错，:required true 的槽必须显式传参，
未提供 initarg 且有 :init 的槽在此时求值，既无 initarg 也无 :init 的槽保持未绑定；
:scope :class 共享槽的 :init 在类完成时已求值一次，构造不再重跑。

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
    doc: "(class-of obj) — 返回 obj 对应的类对象（Value::Object，R-ZOS-04）。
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
/// ADR-093 L1: is this value a kernel-internal ZOS object (a type
/// descriptor or a protocol record)? Their slot layout is private.
fn is_kernel_private_object(value: &Value) -> bool {
    crate::builtins::types::is_descriptor(value)
        || crate::builtins::protocols::is_protocol_object(value)
}

/// Maximum nested AMOP meta-protocol recursion depth across distinct `(gf, class)`
/// pairs (ADR-011 D6: zero-alloc fixed-capacity stack + bounded depth fuel).
const AMOP_MAX_REENTRY_DEPTH: usize = 16;

struct AmopReentryStack {
    entries: [(usize, usize); AMOP_MAX_REENTRY_DEPTH],
    len: usize,
}

impl AmopReentryStack {
    const fn new() -> Self {
        Self {
            entries: [(0, 0); AMOP_MAX_REENTRY_DEPTH],
            len: 0,
        }
    }
}

thread_local! {
    /// Zero-allocation fixed-capacity re-entrancy stack keyed by `(gf_id, class_id)`
    /// (ADR-011 D6). Same-pair re-entry falls back to the kernel default so a custom
    /// metaclass delegating via `(slot-value)`/`(call-next-method)` terminates cleanly,
    /// while distinct classes (e.g. `MetaA` accessing a `MetaB` instance's slot) compose
    /// orthogonally up to `AMOP_MAX_REENTRY_DEPTH`.
    static AMOP_REENTRY: std::cell::RefCell<AmopReentryStack> =
        const { std::cell::RefCell::new(AmopReentryStack::new()) };
}

pub(crate) struct AmopReentryGuard;

pub(crate) fn amop_reentry_contains(key: (usize, usize)) -> bool {
    AMOP_REENTRY.with(|stack| {
        let stack = stack.borrow();
        stack.entries[..stack.len].contains(&key)
    })
}

pub(crate) fn amop_reentry_enter(key: (usize, usize)) -> Result<AmopReentryGuard, EvalError> {
    AmopReentryGuard::try_enter(key.0, key.1)?
        .ok_or_else(|| EvalError::custom("amop metacircular recursion detected"))
}

impl AmopReentryGuard {
    fn try_enter(gf_id: usize, class_id: usize) -> Result<Option<Self>, EvalError> {
        AMOP_REENTRY.with(|stack| {
            let mut stack = stack.borrow_mut();
            let key = (gf_id, class_id);
            if stack.entries[..stack.len].contains(&key) {
                return Ok(None);
            }
            if stack.len >= AMOP_MAX_REENTRY_DEPTH {
                return Err(EvalError::custom(format!(
                    "amop metacircular recursion depth limit ({AMOP_MAX_REENTRY_DEPTH}) exceeded"
                )));
            }
            let idx = stack.len;
            stack.entries[idx] = key;
            stack.len = idx + 1;
            Ok(Some(Self))
        })
    }
}

impl Drop for AmopReentryGuard {
    fn drop(&mut self) {
        AMOP_REENTRY.with(|stack| {
            let mut stack = stack.borrow_mut();
            if stack.len > 0 {
                stack.len -= 1;
            }
        });
    }
}

#[inline]
pub(crate) fn class_reentry_key(class: &crate::zos::object::ClassRef) -> usize {
    class
        .version
        .as_ref()
        .map(|v| v.identity.cell_id())
        .unwrap_or_else(|| class.cell_id())
}

fn slot_name_arg(val: &Value) -> Result<crate::intern::Sym, EvalError> {
    match val {
        Value::Keyword(k) => Ok(*k),
        Value::Symbol(s) => Ok(*s),
        other => Err(EvalError::type_error(
            "keyword or symbol",
            other.value_type(),
        )),
    }
}

fn is_builtin_value_class(class: &crate::zos::object::ClassRef) -> bool {
    class.version.is_none()
        && matches!(
            class.name.as_str(),
            "TObject"
                | "Nil"
                | "Boolean"
                | "Integer"
                | "Float"
                | "Rational"
                | "Complex"
                | "String"
                | "Symbol"
                | "Keyword"
                | "List"
                | "Vector"
                | "Map"
                | "Set"
                | "Function"
                | "NativeFunction"
                | "Macro"
                | "Character"
                | "Buffer"
                | "Bytes"
                | "ByteView"
                | "ByteBuilder"
                | "Future"
                | "Continuation"
                | "Channel"
                | "OpaqueHandle"
                | "Condition"
                | "Package"
        )
}

pub(crate) fn try_call_amop_gf(
    name: &str,
    class_key: usize,
    args: Vec<Value>,
    engine: &dyn EvalEngine,
) -> Result<Option<Value>, EvalError> {
    let gf = engine.env().get_fn(name).ok_or_else(|| {
        EvalError::custom(format!("AMOP protocol generic function not found: {name}"))
    })?;
    let gf_id = match &gf {
        Value::Object(o) => o.cell_id(),
        _ => name.as_ptr() as usize,
    };
    let Some(_guard) = AmopReentryGuard::try_enter(gf_id, class_key)? else {
        return Ok(None);
    };
    crate::bytecode::call_value(gf, args, engine).map(Some)
}

/// Fast zero-barrier slot read when the instance is already at its class's
/// current revision (no migration `:initform` can run) AND no custom AMOP
/// slot-read hook (`slot-value-using-class`, `slot-unbound`, `slot-missing`)
/// is registered in this session (ADR-011 / R-ZOS-10).
#[inline]
pub(crate) fn try_fast_slot_value(
    args: &[Value],
    env: &Gc<Env>,
) -> Option<Result<Value, EvalError>> {
    if args.len() != 2 {
        return None;
    }
    let Value::Object(instance) = &args[0] else {
        return None;
    };
    let slot_name = match &args[1] {
        Value::Keyword(k) | Value::Symbol(k) => k.as_str(),
        _ => return None,
    };
    let inst = instance
        .as_any()
        .downcast_ref::<crate::value::ZosInstance>()?;
    if is_kernel_private_object(&args[0]) {
        return None;
    }
    // ADR-011 D5/D6: `:sealed` closed-layout classes are hard-anchored to the
    // kernel layout fast path even when open-class AMOP hooks are active.
    if inst.header.class.is_layout_closed() {
        return Some(crate::zos::class::read_instance_slot(inst, slot_name));
    }
    if (env.amop_flags_bits() & crate::zos::gf::AMOP_SLOT_READ_MASK) != 0 {
        return None;
    }
    if !crate::zos::class::is_up_to_date(inst) {
        return None;
    }
    Some(crate::zos::class::read_instance_slot(inst, slot_name))
}

/// Resolve a kernel AMOP default protocol native function by its canonical
/// internal name during image restoration without exposing it in user envs.
pub(crate) fn resolve_amop_default_native(name: &str) -> Option<NativeFn> {
    match name {
        "amop--default-slot-value-using-class" => Some(NativeFn::new(
            "amop--default-slot-value-using-class",
            amop_default_slot_value_using_class,
        )),
        "amop--default-set-slot-value-using-class!" => Some(NativeFn::new(
            "amop--default-set-slot-value-using-class!",
            amop_default_set_slot_value_using_class,
        )),
        "amop--default-slot-bound?-using-class" => Some(NativeFn::new(
            "amop--default-slot-bound?-using-class",
            amop_default_slot_bound_using_class,
        )),
        "amop--default-slot-unbound" => Some(NativeFn::new(
            "amop--default-slot-unbound",
            amop_default_slot_unbound,
        )),
        "amop--default-slot-missing" => Some(NativeFn::new(
            "amop--default-slot-missing",
            amop_default_slot_missing,
        )),
        "amop--default-allocate-instance" => Some(NativeFn::new(
            "amop--default-allocate-instance",
            amop_default_allocate_instance,
        )),
        "amop--default-initialize-instance" => Some(NativeFn::new(
            "amop--default-initialize-instance",
            amop_default_initialize_instance,
        )),
        "amop--default-shared-initialize" => Some(NativeFn::new(
            "amop--default-shared-initialize",
            amop_default_shared_initialize,
        )),
        "amop--default-compute-class-precedence-list" => Some(NativeFn::new(
            "amop--default-compute-class-precedence-list",
            amop_default_compute_cpl,
        )),
        "amop--default-compute-slots" => Some(NativeFn::new(
            "amop--default-compute-slots",
            amop_default_compute_slots,
        )),
        "amop--default-finalize-inheritance" => Some(NativeFn::new(
            "amop--default-finalize-inheritance",
            amop_default_finalize_inheritance,
        )),
        "amop--default-compute-applicable-methods" => Some(NativeFn::new(
            "amop--default-compute-applicable-methods",
            amop_default_compute_applicable_methods,
        )),
        "amop--default-compute-applicable-methods-using-classes" => Some(NativeFn::new(
            "amop--default-compute-applicable-methods-using-classes",
            amop_default_compute_applicable_methods_using_classes,
        )),
        "amop--default-compute-effective-method" => Some(NativeFn::new(
            "amop--default-compute-effective-method",
            amop_default_compute_effective_method,
        )),
        "amop--default-update-instance-for-redefined-class" => Some(NativeFn::new(
            "amop--default-update-instance-for-redefined-class",
            amop_default_update_instance_redefined,
        )),
        "amop--default-update-instance-for-different-class" => Some(NativeFn::new(
            "amop--default-update-instance-for-different-class",
            amop_default_update_instance_different,
        )),
        _ => None,
    }
}

/// Lookup the AMOP fast-path bitmap bit for a protocol generic function name.
pub(crate) fn amop_protocol_bit_for_name(name: &str) -> Option<u32> {
    use crate::zos::gf::*;
    match name {
        "slot-value-using-class" => Some(AMOP_SLOT_VALUE_USING_CLASS),
        "set-slot-value-using-class!" => Some(AMOP_SET_SLOT_VALUE_USING_CLASS),
        "slot-bound?-using-class" => Some(AMOP_SLOT_BOUND_USING_CLASS),
        "slot-unbound" => Some(AMOP_SLOT_UNBOUND),
        "slot-missing" => Some(AMOP_SLOT_MISSING),
        "allocate-instance" => Some(AMOP_ALLOCATE_INSTANCE),
        "initialize-instance" => Some(AMOP_INITIALIZE_INSTANCE),
        "shared-initialize" => Some(AMOP_SHARED_INITIALIZE),
        "compute-class-precedence-list" => Some(AMOP_COMPUTE_CPL),
        "compute-slots" => Some(AMOP_COMPUTE_SLOTS),
        "finalize-inheritance" => Some(AMOP_FINALIZE_INHERITANCE),
        "compute-applicable-methods" => Some(AMOP_COMPUTE_APPLICABLE_METHODS),
        "compute-applicable-methods-using-classes" => {
            Some(AMOP_COMPUTE_APPLICABLE_METHODS_USING_CLASSES)
        }
        "compute-effective-method" => Some(AMOP_COMPUTE_EFFECTIVE_METHOD),
        "update-instance-for-redefined-class" => Some(AMOP_UPDATE_INSTANCE_REDEFINED),
        "update-instance-for-different-class" => Some(AMOP_UPDATE_INSTANCE_DIFFERENT),
        _ => None,
    }
}

/// Kernel default primary for `(slot-value-using-class class instance slot)`.
pub(crate) fn amop_default_slot_value_using_class(
    args: &[Value],
    engine: &dyn EvalEngine,
) -> Result<Value, EvalError> {
    if args.len() != 3 {
        return Err(EvalError::wrong_arg_count(3, args.len()));
    }
    let instance_val = &args[1];
    let slot_name = slot_name_arg(&args[2])?;
    let Value::Object(o) = instance_val else {
        return Err(EvalError::type_error("object", instance_val.value_type()));
    };
    let Some(inst) = o.as_any().downcast_ref::<crate::value::ZosInstance>() else {
        return Err(EvalError::type_error("ZosInstance", "non-instance object"));
    };
    crate::zos::class::ensure_migrated_value(instance_val, inst, engine)?;
    if is_kernel_private_object(instance_val) {
        return Err(EvalError::type_check_error(
            "a plain ZOS instance",
            "a kernel type/protocol object (its layout is private)",
        ));
    }
    let eff_class = crate::zos::class::instance_view_class(inst);
    match crate::zos::class::read_instance_slot(inst, &slot_name) {
        Ok(v) => Ok(v),
        Err(err @ EvalError::UninitializedBinding { .. }) => {
            if !eff_class.sealed
                && (engine.env().amop_flags_bits() & crate::zos::gf::AMOP_SLOT_UNBOUND) != 0
            {
                if let Some(res) = try_call_amop_gf(
                    "slot-unbound",
                    class_reentry_key(&eff_class),
                    vec![args[0].clone(), instance_val.clone(), args[2].clone()],
                    engine,
                )? {
                    return Ok(res);
                }
            }
            Err(err)
        }
        Err(err) => {
            if !eff_class.sealed
                && (engine.env().amop_flags_bits() & crate::zos::gf::AMOP_SLOT_MISSING) != 0
                && err.to_string().contains("slot not found:")
            {
                if let Some(res) = try_call_amop_gf(
                    "slot-missing",
                    class_reentry_key(&eff_class),
                    vec![
                        args[0].clone(),
                        instance_val.clone(),
                        args[2].clone(),
                        Value::Keyword("read".into()),
                    ],
                    engine,
                )? {
                    return Ok(res);
                }
            }
            Err(err)
        }
    }
}

/// Kernel default primary for `(set-slot-value-using-class! value class instance slot)`.
pub(crate) fn amop_default_set_slot_value_using_class(
    args: &[Value],
    engine: &dyn EvalEngine,
) -> Result<Value, EvalError> {
    if args.len() != 4 {
        return Err(EvalError::wrong_arg_count(4, args.len()));
    }
    let new_val = args[0].clone();
    let instance_val = &args[2];
    let slot_name = slot_name_arg(&args[3])?;
    let Value::Object(o) = instance_val else {
        return Err(EvalError::type_error("object", instance_val.value_type()));
    };
    let Some(inst) = o.as_any().downcast_ref::<crate::value::ZosInstance>() else {
        return Err(EvalError::type_error("ZosInstance", "non-instance object"));
    };
    crate::zos::class::ensure_migrated_value(instance_val, inst, engine)?;
    if is_kernel_private_object(instance_val) {
        return Err(EvalError::type_check_error(
            "a plain ZOS instance",
            "a kernel type/protocol object (its layout is private)",
        ));
    }
    let eff_class = crate::zos::class::instance_view_class(inst);
    match crate::zos::class::write_instance_slot(inst, &slot_name, new_val, engine) {
        Ok(()) => Ok(instance_val.clone()),
        Err(err) => {
            if !eff_class.sealed
                && (engine.env().amop_flags_bits() & crate::zos::gf::AMOP_SLOT_MISSING) != 0
                && err.to_string().contains("slot not found:")
            {
                if let Some(res) = try_call_amop_gf(
                    "slot-missing",
                    class_reentry_key(&eff_class),
                    vec![
                        args[1].clone(),
                        instance_val.clone(),
                        args[3].clone(),
                        Value::Keyword("write".into()),
                    ],
                    engine,
                )? {
                    return Ok(res);
                }
            }
            Err(err)
        }
    }
}

/// Kernel default primary for `(slot-bound?-using-class class instance slot)`.
pub(crate) fn amop_default_slot_bound_using_class(
    args: &[Value],
    engine: &dyn EvalEngine,
) -> Result<Value, EvalError> {
    if args.len() != 3 {
        return Err(EvalError::wrong_arg_count(3, args.len()));
    }
    let instance_val = &args[1];
    let slot_name = slot_name_arg(&args[2])?;
    let Value::Object(o) = instance_val else {
        return Err(EvalError::type_error("object", instance_val.value_type()));
    };
    let Some(inst) = o.as_any().downcast_ref::<crate::value::ZosInstance>() else {
        return Err(EvalError::type_error("ZosInstance", "non-instance object"));
    };
    crate::zos::class::ensure_migrated_value(instance_val, inst, engine)?;
    if is_kernel_private_object(instance_val) {
        return Err(EvalError::type_check_error(
            "a plain ZOS instance",
            "a kernel type/protocol object (its layout is private)",
        ));
    }
    let eff_class = crate::zos::class::instance_view_class(inst);
    match crate::zos::class::is_slot_bound(inst, &slot_name) {
        Ok(bound) => Ok(Value::Boolean(bound)),
        Err(err) => {
            if !eff_class.sealed
                && (engine.env().amop_flags_bits() & crate::zos::gf::AMOP_SLOT_MISSING) != 0
                && err.to_string().contains("slot not found:")
            {
                if let Some(res) = try_call_amop_gf(
                    "slot-missing",
                    class_reentry_key(&eff_class),
                    vec![
                        args[0].clone(),
                        instance_val.clone(),
                        args[2].clone(),
                        Value::Keyword("bound?".into()),
                    ],
                    engine,
                )? {
                    return Ok(res);
                }
            }
            Err(err)
        }
    }
}

/// Kernel default primary for `(slot-unbound class instance slot)`.
pub(crate) fn amop_default_slot_unbound(
    args: &[Value],
    _engine: &dyn EvalEngine,
) -> Result<Value, EvalError> {
    if args.len() != 3 {
        return Err(EvalError::wrong_arg_count(3, args.len()));
    }
    let slot_name = slot_name_arg(&args[2])?;
    Err(EvalError::uninitialized_binding(slot_name, None))
}

/// Kernel default primary for `(slot-missing class instance slot operation)`.
pub(crate) fn amop_default_slot_missing(
    args: &[Value],
    _engine: &dyn EvalEngine,
) -> Result<Value, EvalError> {
    if args.len() != 4 {
        return Err(EvalError::wrong_arg_count(4, args.len()));
    }
    let slot_name = slot_name_arg(&args[2])?;
    Err(EvalError::custom(format!("slot not found: {slot_name}")))
}

/// Kernel default primary for `(allocate-instance class)`.
pub(crate) fn amop_default_allocate_instance(
    args: &[Value],
    engine: &dyn EvalEngine,
) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    let class_ref = value_to_class_ref(&args[0], engine)?;
    let class_ref = match class_ref.version.as_ref() {
        Some(version) => version.identity.current(),
        None => class_ref,
    };
    if crate::gc::ptr_eq(&class_ref, &crate::builtins::types::type_class())
        || crate::gc::ptr_eq(&class_ref, &crate::builtins::protocols::protocol_class())
    {
        return Err(EvalError::type_check_error(
            "a user class",
            format!("the kernel class {}", class_ref.name),
        ));
    }
    if is_builtin_value_class(&class_ref) {
        return Err(EvalError::type_check_error(
            "an instantiable ZOS class",
            format!(
                "built-in value class {} has a locked physical layout",
                class_ref.name
            ),
        ));
    }
    Ok(Value::object(Box::new(crate::value::ZosInstance::new(
        class_ref,
    ))))
}

/// Shared raw initialization kernel used by `make-instance`,
/// `initialize-instance`, and `shared-initialize`.
fn raw_shared_initialize_instance(
    instance_val: &Value,
    initargs: &[Value],
    engine: &dyn EvalEngine,
) -> Result<Value, EvalError> {
    if !initargs.len().is_multiple_of(2) {
        return Err(EvalError::wrong_arg_count_min(1, initargs.len()));
    }
    let Value::Object(o) = instance_val else {
        return Err(EvalError::type_error(
            "ZosInstance",
            instance_val.value_type(),
        ));
    };
    let Some(instance) = o.as_any().downcast_ref::<crate::value::ZosInstance>() else {
        return Err(EvalError::type_error("ZosInstance", "non-instance object"));
    };
    if is_kernel_private_object(instance_val) {
        return Err(EvalError::type_check_error(
            "a plain ZOS instance",
            "a kernel type/protocol object (its layout is private)",
        ));
    }
    let class_ref = crate::zos::class::committed_class(&instance.header.class);
    let effective = crate::zos::class::effective_slots(&class_ref);

    let mut supplied: std::collections::HashMap<String, Value> = std::collections::HashMap::new();
    let mut i = 0;
    while i < initargs.len() {
        let key = slot_name_arg(&initargs[i])?;
        let target_slot = effective
            .iter()
            .find(|slot| slot.initargs.iter().any(|arg| arg == &key))
            .ok_or_else(|| {
                EvalError::custom(format!(
                    "unknown initarg :{key} for class {}",
                    class_ref.name
                ))
            })?;
        supplied.insert(target_slot.name.clone(), initargs[i + 1].clone());
        i += 2;
    }

    for slot in &effective {
        if slot.scope == crate::zos::object::SlotScope::Class {
            continue;
        }
        if let Some(val) = supplied.remove(&slot.name) {
            crate::zos::slot_type::check_slot(slot, &class_ref.name, &val, engine)?;
            instance.set_slot_raw(&slot.name, val);
        } else if slot.required {
            return Err(EvalError::type_error(
                "required constructor argument",
                format!(
                    "missing required slot '{}' for class {}",
                    slot.name, class_ref.name
                ),
            ));
        } else if slot.initform.is_some() {
            let val = crate::zos::class::evaluate_initform(slot, engine)?;
            crate::zos::slot_type::check_slot(slot, &class_ref.name, &val, engine)?;
            instance.set_slot_raw(&slot.name, val);
        }
    }

    let mut shared_writes: Vec<(crate::zos::object::ClassRef, String, Value)> = Vec::new();
    for slot in &effective {
        if slot.scope != crate::zos::object::SlotScope::Class {
            continue;
        }
        if let Some(val) = supplied.remove(&slot.name) {
            crate::zos::slot_type::check_slot(slot, &class_ref.name, &val, engine)?;
            let (_, owner) = crate::zos::class::find_effective_slot(&class_ref, &slot.name)
                .expect("effective slot has an owner");
            let storage = crate::zos::class::committed_class(&owner);
            if slot.readonly && storage.shared.borrow().contains_key(&slot.name) {
                return Err(crate::zos::class::readonly_slot_error(
                    &slot.name,
                    &storage.name,
                ));
            }
            shared_writes.push((storage, slot.name.clone(), val));
        } else if slot.required {
            let (_, owner) = crate::zos::class::find_effective_slot(&class_ref, &slot.name)
                .expect("effective slot has an owner");
            let storage = crate::zos::class::committed_class(&owner);
            if !storage.shared.borrow().contains_key(&slot.name) {
                return Err(EvalError::type_error(
                    "required constructor argument",
                    format!(
                        "missing required slot '{}' for class {}",
                        slot.name, class_ref.name
                    ),
                ));
            }
        }
    }
    for (storage, name, value) in shared_writes {
        storage.shared.borrow_mut().insert(name, value);
    }

    Ok(instance_val.clone())
}

fn unpack_initargs_seq(val: &Value) -> Result<Vec<Value>, EvalError> {
    match val {
        Value::Vector(v) => Ok(v.iter().cloned().collect()),
        Value::List(lp) => Ok(lp.items.iter().cloned().collect()),
        Value::Nil => Ok(Vec::new()),
        other => Err(EvalError::type_error(
            "vector, list, or nil",
            other.value_type(),
        )),
    }
}

/// Kernel default primary for `(initialize-instance instance initargs)`.
pub(crate) fn amop_default_initialize_instance(
    args: &[Value],
    engine: &dyn EvalEngine,
) -> Result<Value, EvalError> {
    if args.len() != 2 {
        return Err(EvalError::wrong_arg_count(2, args.len()));
    }
    if (engine.env().amop_flags_bits() & crate::zos::gf::AMOP_SHARED_INITIALIZE) != 0
        && let Value::Object(o) = &args[0]
    {
        let cls = crate::zos::class::committed_class(&o.header().class);
        if !cls.sealed {
            if let Some(res) = try_call_amop_gf(
                "shared-initialize",
                class_reentry_key(&cls),
                vec![args[0].clone(), Value::Boolean(true), args[1].clone()],
                engine,
            )? {
                return Ok(res);
            }
        }
    }
    let initargs = unpack_initargs_seq(&args[1])?;
    raw_shared_initialize_instance(&args[0], &initargs, engine)
}

/// Kernel default primary for `(shared-initialize instance slot-names initargs)`.
pub(crate) fn amop_default_shared_initialize(
    args: &[Value],
    engine: &dyn EvalEngine,
) -> Result<Value, EvalError> {
    if args.len() != 3 {
        return Err(EvalError::wrong_arg_count(3, args.len()));
    }
    let initargs = unpack_initargs_seq(&args[2])?;
    raw_shared_initialize_instance(&args[0], &initargs, engine)
}

/// (slot-value instance slot-name) → value
pub fn slot_value_fn(args: &[Value], engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 2 {
        return Err(EvalError::wrong_arg_count(2, args.len()));
    }
    let instance = match &args[0] {
        Value::Object(o) => o,
        other => return Err(EvalError::type_error("object", other.value_type())),
    };
    let slot_name = slot_name_arg(&args[1])?;
    if let Some(inst) = instance
        .as_any()
        .downcast_ref::<crate::value::ZosInstance>()
    {
        crate::zos::class::ensure_migrated_value(&args[0], inst, engine)?;
        if is_kernel_private_object(&args[0]) {
            return Err(EvalError::type_check_error(
                "a plain ZOS instance",
                "a kernel type/protocol object (its layout is private)",
            ));
        }
        let flags = engine.env().amop_flags_bits();
        let eff_class = crate::zos::class::committed_class(&inst.header.class);
        let cls_obj = crate::zos::class::new_class_object(&eff_class);
        if !eff_class.sealed && (flags & crate::zos::gf::AMOP_SLOT_VALUE_USING_CLASS) != 0 {
            if let Some(res) = try_call_amop_gf(
                "slot-value-using-class",
                class_reentry_key(&eff_class),
                vec![cls_obj.clone(), args[0].clone(), Value::Keyword(slot_name)],
                engine,
            )? {
                return Ok(res);
            }
        }
        amop_default_slot_value_using_class(
            &[cls_obj, args[0].clone(), Value::Keyword(slot_name)],
            engine,
        )
    } else {
        Err(EvalError::type_error("ZosInstance", "non-instance object"))
    }
}

/// (slot-bound? instance slot-name) → boolean
pub fn slot_bound_q_fn(args: &[Value], engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 2 {
        return Err(EvalError::wrong_arg_count(2, args.len()));
    }
    let instance = match &args[0] {
        Value::Object(o) => o,
        other => return Err(EvalError::type_error("object", other.value_type())),
    };
    let slot_name = slot_name_arg(&args[1])?;
    if let Some(inst) = instance
        .as_any()
        .downcast_ref::<crate::value::ZosInstance>()
    {
        crate::zos::class::ensure_migrated_value(&args[0], inst, engine)?;
        if is_kernel_private_object(&args[0]) {
            return Err(EvalError::type_check_error(
                "a plain ZOS instance",
                "a kernel type/protocol object (its layout is private)",
            ));
        }
        let eff_class = crate::zos::class::committed_class(&inst.header.class);
        let cls_obj = crate::zos::class::new_class_object(&eff_class);
        if !eff_class.sealed
            && (engine.env().amop_flags_bits() & crate::zos::gf::AMOP_SLOT_BOUND_USING_CLASS) != 0
        {
            if let Some(res) = try_call_amop_gf(
                "slot-bound?-using-class",
                class_reentry_key(&eff_class),
                vec![cls_obj.clone(), args[0].clone(), Value::Keyword(slot_name)],
                engine,
            )? {
                return Ok(res);
            }
        }
        amop_default_slot_bound_using_class(
            &[cls_obj, args[0].clone(), Value::Keyword(slot_name)],
            engine,
        )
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
    // ADR-093 L1: the kernel `Type`/`Protocol` classes are judgment
    // internals; `make-instance` cannot mint look-alike objects.
    if crate::gc::ptr_eq(&class_ref, &crate::builtins::types::type_class())
        || crate::gc::ptr_eq(&class_ref, &crate::builtins::protocols::protocol_class())
    {
        return Err(EvalError::type_check_error(
            "a user class",
            format!("the kernel class {}", class_ref.name),
        ));
    }
    if is_builtin_value_class(&class_ref) {
        return Err(EvalError::type_check_error(
            "an instantiable ZOS class",
            format!(
                "built-in value class {} has a locked physical layout",
                class_ref.name
            ),
        ));
    }
    let amop_flags = engine.env().amop_flags_bits();
    if !class_ref.sealed && (amop_flags & crate::zos::gf::AMOP_INSTANCE_INIT_MASK) != 0 {
        let cls_key = class_reentry_key(&class_ref);
        let cls_obj = crate::zos::class::new_class_object(&class_ref);
        let allocated = if (amop_flags & crate::zos::gf::AMOP_ALLOCATE_INSTANCE) != 0 {
            if let Some(res) =
                try_call_amop_gf("allocate-instance", cls_key, vec![cls_obj], engine)?
            {
                res
            } else {
                Value::object(Box::new(crate::value::ZosInstance::new(class_ref.clone())))
            }
        } else {
            Value::object(Box::new(crate::value::ZosInstance::new(class_ref.clone())))
        };
        let initargs_vec = Value::Vector(Arc::new(args[1..].iter().cloned().collect()));
        if (amop_flags & crate::zos::gf::AMOP_INITIALIZE_INSTANCE) != 0 {
            if let Some(res) = try_call_amop_gf(
                "initialize-instance",
                cls_key,
                vec![allocated.clone(), initargs_vec.clone()],
                engine,
            )? {
                return Ok(res);
            }
        }
        if (amop_flags & crate::zos::gf::AMOP_SHARED_INITIALIZE) != 0 {
            if let Some(res) = try_call_amop_gf(
                "shared-initialize",
                cls_key,
                vec![allocated.clone(), Value::Boolean(true), initargs_vec],
                engine,
            )? {
                return Ok(res);
            }
        }
        return raw_shared_initialize_instance(&allocated, &args[1..], engine);
    }
    let effective = crate::zos::class::effective_slots(&class_ref);

    // 1. Resolve every explicit initarg BEFORE anything runs (ADR-089
    // 决定 3.1). Matching is strict: only slots that declare the initarg
    // (auto-inferred `:<slot-name>` by default, barred entirely by
    // `:arg nil`). Repeated initargs are deterministic, last-wins.
    let mut supplied: std::collections::HashMap<String, Value> = std::collections::HashMap::new();
    let mut i = 1;
    while i < args.len() {
        let key = match &args[i] {
            Value::Keyword(k) => *k,
            Value::Symbol(s) => *s,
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
            .ok_or_else(|| {
                EvalError::custom(format!(
                    "unknown initarg :{key} for class {}",
                    class_ref.name
                ))
            })?;
        supplied.insert(target_slot.name.clone(), args[i + 1].clone());
        i += 2;
    }

    let instance = crate::value::ZosInstance::new(class_ref.clone());

    // 2. Instance slots, in effective declaration order: an explicit
    // argument wins and its `:init` is SKIPPED entirely (it never runs);
    // `:required` must be supplied explicitly (`:init` does not satisfy
    // it); otherwise the `:init` is evaluated now — a failure aborts
    // construction atomically; neither → the slot stays UNBOUND.
    for slot in &effective {
        if slot.scope == crate::zos::object::SlotScope::Class {
            continue;
        }
        if let Some(val) = supplied.remove(&slot.name) {
            // ADR-093 L1: an explicit constructor value is judged by the
            // slot's declared type BEFORE it lands.
            crate::zos::slot_type::check_slot(slot, &class_ref.name, &val, engine)?;
            instance.set_slot_raw(&slot.name, val);
        } else if slot.required {
            return Err(EvalError::type_error(
                "required constructor argument",
                format!(
                    "missing required slot '{}' for class {}",
                    slot.name, class_ref.name
                ),
            ));
        } else if slot.initform.is_some() {
            let val = crate::zos::class::evaluate_initform(slot, engine)?;
            // ADR-093 L1: the evaluated `:init` default is judged too —
            // a refusal aborts construction atomically.
            crate::zos::slot_type::check_slot(slot, &class_ref.name, &val, engine)?;
            instance.set_slot_raw(&slot.name, val);
        }
    }

    // 3. Class-shared slots (ADR-089 决定 3.2): the `:init` already ran
    // once at class completion, so make-instance never re-evaluates it.
    // An explicit argument writes the SHARED storage — gated by
    // `:readonly` (an already-bound readonly shared slot refuses), and
    // applied only after the whole instance above initialized cleanly.
    let mut shared_writes: Vec<(crate::zos::object::ClassRef, String, Value)> = Vec::new();
    for slot in &effective {
        if slot.scope != crate::zos::object::SlotScope::Class {
            continue;
        }
        if let Some(val) = supplied.remove(&slot.name) {
            // ADR-093 L1: an explicit value for a class-shared slot is
            // judged BEFORE the shared write is queued — a refusal here
            // leaves the instance constructor with NOTHING written into
            // any shared storage (失败不留共享写).
            crate::zos::slot_type::check_slot(slot, &class_ref.name, &val, engine)?;
            let (_, owner) = crate::zos::class::find_effective_slot(&class_ref, &slot.name)
                .expect("effective slot has an owner");
            let storage = crate::zos::class::committed_class(&owner);
            if slot.readonly && storage.shared.borrow().contains_key(&slot.name) {
                return Err(crate::zos::class::readonly_slot_error(
                    &slot.name,
                    &storage.name,
                ));
            }
            shared_writes.push((storage, slot.name.clone(), val));
        } else if slot.required {
            let (_, owner) = crate::zos::class::find_effective_slot(&class_ref, &slot.name)
                .expect("effective slot has an owner");
            let storage = crate::zos::class::committed_class(&owner);
            if !storage.shared.borrow().contains_key(&slot.name) {
                return Err(EvalError::type_error(
                    "required constructor argument",
                    format!(
                        "missing required slot '{}' for class {}",
                        slot.name, class_ref.name
                    ),
                ));
            }
        }
    }
    for (storage, name, value) in shared_writes {
        storage.shared.borrow_mut().insert(name, value);
    }

    Ok(Value::object(Box::new(instance)))
}

/// (set-slot! instance slot value) → value
///
/// ADR-089 R-ZOS-05: the public slot write primitive. Instance slots are
/// written per instance; `:scope :class` slots write the shared storage
/// owned by the presenting revision's ClassVersion. A `:readonly` slot
/// refuses every write after its initial binding with a typed error.
pub fn set_slot_fn(args: &[Value], engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 3 {
        return Err(EvalError::wrong_arg_count(3, args.len()));
    }
    let instance = match &args[0] {
        Value::Object(o) => o,
        other => return Err(EvalError::type_error("object", other.value_type())),
    };
    let slot_name = match &args[1] {
        Value::Keyword(k) => *k,
        Value::Symbol(s) => *s,
        other => {
            return Err(EvalError::type_error(
                "keyword or symbol",
                other.value_type(),
            ));
        }
    };
    let Some(inst) = instance
        .as_any()
        .downcast_ref::<crate::value::ZosInstance>()
    else {
        return Err(EvalError::type_error("ZosInstance", "non-instance object"));
    };
    // ADR-093 L1: a descriptor's private kind/parts (and a protocol's
    // method table) are immutable through the slot protocol — the
    // judgment kernel is the only writer.
    if is_kernel_private_object(&args[0]) {
        return Err(EvalError::type_check_error(
            "a mutable ZOS instance",
            "a kernel type/protocol object (its layout is private)",
        ));
    }
    let eff_class = crate::zos::class::committed_class(&inst.header.class);
    let cls_obj = crate::zos::class::new_class_object(&eff_class);
    if !eff_class.sealed
        && (engine.env().amop_flags_bits() & crate::zos::gf::AMOP_SET_SLOT_VALUE_USING_CLASS) != 0
    {
        if let Some(res) = try_call_amop_gf(
            "set-slot-value-using-class!",
            class_reentry_key(&eff_class),
            vec![
                args[2].clone(),
                cls_obj.clone(),
                args[0].clone(),
                Value::Keyword(slot_name),
            ],
            engine,
        )? {
            return Ok(res);
        }
    }
    amop_default_set_slot_value_using_class(
        &[
            args[2].clone(),
            cls_obj,
            args[0].clone(),
            Value::Keyword(slot_name),
        ],
        engine,
    )
}

/// (is-a value class-or-name) → boolean
///
/// ADR-093 决定 2: `is-a` judges NOMINAL class membership only. A
/// protocol object is not a class target — the refusal is typed
/// (`type-error`), never a silent `false`; protocol membership is
/// `satisfies?`'s role, and `satisfies?` refuses class targets in turn.
pub fn is_a_fn(args: &[Value], engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 2 {
        return Err(EvalError::wrong_arg_count(2, args.len()));
    }
    if crate::builtins::protocols::is_protocol_object(&args[1]) {
        return Err(EvalError::type_check_error(
            "a class object or class name symbol",
            "a protocol object (protocol membership is satisfies?)",
        ));
    }
    Ok(Value::Boolean(crate::zos::class::is_a(
        &args[0], &args[1], engine,
    )?))
}

// ── ZOS Reflection API ─────────────────────────────────────────

/// `(class-of obj)` — the class obj is an instance of (ADR-089
/// 元对象闭环).
///
/// A CLASS OBJECT is an instance of its metaclass: the reflection
/// returns the metaclass OBJECT its name is bound to, so
/// `(eq? (class-of StandardClass) StandardClass)` and
/// `(eq? (class-of Foo) MC)` hold — that object is what a `defmethod`
/// on the metaclass dispatches through. Any other value keeps the
/// legacy surface: the class NAME as a symbol (the type observation
/// `(class-of "hi")` stays `String`).
pub fn class_of_fn(args: &[Value], engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    // 1. Class object -> its metaclass object (ADR-011 / R-ZOS-04).
    if let Some(class_ref) = crate::zos::class::class_object_ref(&args[0]) {
        return crate::zos::class::metaclass_object(&class_ref, engine.env());
    }
    // 2. ZOS object (instance, GF, Protocol, Type, etc.) -> its class object.
    if let Value::Object(o) = &args[0] {
        let class_ref = if let Some(inst) = o
            .inner()
            .as_any()
            .downcast_ref::<crate::value::ZosInstance>()
        {
            crate::zos::class::ensure_migrated_value(&args[0], inst, engine)?;
            crate::zos::class::instance_view_class(inst)
        } else {
            crate::zos::class::committed_class(&o.header().class)
        };
        if let Some(bound) = engine.env().get(&class_ref.name)
            && let Some(denoted) = crate::zos::class::class_object_ref(&bound)
            && crate::zos::class::same_class_identity(&denoted, &class_ref)
        {
            return Ok(bound);
        }
        if class_ref.version.is_none() {
            return Ok(engine
                .env()
                .get_or_insert_builtin_class(&class_ref.name, || {
                    crate::zos::class::new_class_object(&class_ref)
                }));
        }
        return Ok(crate::zos::class::new_class_object(&class_ref));
    }
    // 3. Built-in immediate / value types -> session-cached singleton class object.
    let name = crate::zos::class::value_class_name(&args[0]);
    Ok(engine.env().get_or_insert_builtin_class(&name, || {
        crate::zos::class::new_class_object(&crate::zos::class::builtin_class_ref(&name))
    }))
}

static SEALED_CLASS_Q_META: NativeMetadata = NativeMetadata {
    params: &["class"],
    rest: None,
    category: "zos",
    doc: "(sealed-class? class) — 返回类对象 class 是否声明为 (:sealed true)（ADR-011 D5）。",
};

/// (sealed-class? class) → boolean
pub fn sealed_class_q_fn(args: &[Value], engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    let class_ref = value_to_class_ref(&args[0], engine)?;
    Ok(Value::Boolean(class_ref.is_sealed()))
}

/// (class-name class) → symbol
pub fn class_name_fn(args: &[Value], engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    let class_ref = value_to_class_ref(&args[0], engine)?;
    Ok(Value::Symbol((class_ref.name.clone()).into()))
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
        .map(|c| Value::Symbol((c.name.clone()).into()))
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
        .map(|name| Value::Symbol((name.clone()).into()))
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
        .map(|s| Value::Symbol((s.name.clone()).into()))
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
                Ok(Value::Symbol((gf.name.clone()).into()))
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
                    let specializers: im::Vector<Value> =
                        m.specializers.iter().map(|s| s.to_value()).collect();
                    let qual = m.qualifier.to_keyword_value();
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
                crate::zos::class::ensure_migrated_value(v, instance, engine)?;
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
        "set-slot!".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("set-slot!", set_slot_fn).with_metadata(&SET_SLOT_META),
        )),
    );
    env.set_fn(
        "slot-bound?".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("slot-bound?", slot_bound_q_fn).with_metadata(&SLOT_BOUND_Q_META),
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
        "sealed-class?".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("sealed-class?", sealed_class_q_fn).with_metadata(&SEALED_CLASS_Q_META),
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
    env.set_fn(
        "make-generic".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("make-generic", make_generic_fn).with_metadata(&MAKE_GENERIC_META),
        )),
    );
    env.set_fn(
        "add-method!".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("add-method!", add_method_fn).with_metadata(&ADD_METHOD_META),
        )),
    );
    env.set_fn(
        "remove-method!".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("remove-method!", remove_method_fn).with_metadata(&REMOVE_METHOD_META),
        )),
    );
    env.set_fn(
        "make-class".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("make-class", make_class_fn).with_metadata(&MAKE_CLASS_META),
        )),
    );
    env.set_fn(
        "update-class!".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("update-class!", update_class_fn).with_metadata(&UPDATE_CLASS_META),
        )),
    );
    env.set_fn(
        "define-method-combination!".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("define-method-combination!", define_method_combination_fn)
                .with_metadata(&DEFINE_METHOD_COMBINATION_META),
        )),
    );
    env.set_fn(
        "set-generic-function-method-combination!".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new(
                "set-generic-function-method-combination!",
                set_gf_method_combination_fn,
            )
            .with_metadata(&SET_GF_METHOD_COMBINATION_META),
        )),
    );
    env.set_fn(
        "generic-function-method-combination".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new(
                "generic-function-method-combination",
                gf_method_combination_fn,
            )
            .with_metadata(&GF_METHOD_COMBINATION_META),
        )),
    );
    env.set_fn(
        "method-qualifiers".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("method-qualifiers", method_qualifiers_fn)
                .with_metadata(&METHOD_QUALIFIERS_META),
        )),
    );
    env.set_fn(
        "method-specializers".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("method-specializers", method_specializers_fn)
                .with_metadata(&METHOD_SPECIALIZERS_META),
        )),
    );
    env.set_fn(
        "method-function".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("method-function", method_function_fn)
                .with_metadata(&METHOD_FUNCTION_META),
        )),
    );
    env.set_fn(
        "call-method".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("call-method", call_method_fn).with_metadata(&CALL_METHOD_META),
        )),
    );
    env.set_fn(
        "make-method".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("make-method", make_method_fn).with_metadata(&MAKE_METHOD_META),
        )),
    );
    env.set_fn(
        "change-class".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("change-class", change_class_fn).with_metadata(&CHANGE_CLASS_META),
        )),
    );
    // Default lexical sentinel for `(next-method?)` outside a method body.
    env.set("*has-next-method*".into(), Value::Boolean(false));
}

/// `(make-generic name lambda-list)` — R-NOTA-16 public constructor for a
/// ZOS generic function object (`GFObject`).
pub fn make_generic_fn(args: &[Value], engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() < 2 || args.len() > 3 {
        return Err(EvalError::wrong_arg_count_range(2, 3, args.len()));
    }
    let name = match &args[0] {
        Value::Symbol(s) => s.to_string(),
        other => {
            return Err(EvalError::type_error(
                "symbol",
                format!("gf name: {}", other.value_type()),
            ));
        }
    };
    let params_sexp = crate::macros::value_to_sexp(&args[1])?;
    let items = crate::special::parameter_table(&params_sexp)?;
    crate::special::patterns::parse_param_items(&items, false)?;
    let lambda_list = items
        .iter()
        .map(|item| match item {
            crate::sexp::Sexp::Symbol(s, _) => s.clone(),
            _ => "<param>".into(),
        })
        .collect();
    let gf = crate::zos::gf::GenericFunction::new(name, lambda_list);
    if let Some(opts) = args.get(2) {
        let opt_list: Vec<Value> = match opts {
            Value::Nil => Vec::new(),
            Value::List(lp) => lp.items.iter().cloned().collect(),
            Value::Vector(v) => v.iter().cloned().collect(),
            other => {
                return Err(EvalError::type_error(
                    "list or vector",
                    format!("defgeneric options: {}", other.value_type()),
                ));
            }
        };
        for opt in opt_list {
            let pair: Vec<Value> = match opt {
                Value::List(lp) => lp.items.iter().cloned().collect(),
                Value::Vector(v) => v.iter().cloned().collect(),
                other => {
                    return Err(EvalError::invalid_form(format!(
                        "invalid defgeneric option: {other}"
                    )));
                }
            };
            if pair.len() >= 2
                && matches!(&pair[0], Value::Keyword(k) if k.as_str() == "method-combination")
            {
                let combo = resolve_method_combination(&pair[1], engine.env())?;
                gf.set_method_combination(combo);
            } else {
                return Err(EvalError::invalid_form(format!(
                    "unknown defgeneric option: {:?}",
                    pair.first()
                )));
            }
        }
    }
    if let Some(pending) = crate::special::zos_forms::take_pending_zos_docs() {
        *gf.doc.borrow_mut() = pending.form_doc;
    }
    Ok(Value::object(Box::new(crate::zos::gf::GFObject::new(gf))))
}

/// `(add-method! gf-or-name qualifier specializers body-fn &opt layer)` —
/// R-NOTA-17 public mutator attaching a ZOS method to a generic function
/// (accepts either a `GFObject` such as `#'area` / `(protocol-generic ...)`
/// or a symbol resolved in the function slot).
pub fn add_method_fn(args: &[Value], engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() < 4 || args.len() > 5 {
        return Err(EvalError::wrong_arg_count_range(4, 5, args.len()));
    }
    let body = match &args[3] {
        Value::Function(f) => f.clone(),
        Value::NativeFunction(_) => {
            let wrapper_env = Gc::new(Env::new(Some(engine.env().clone())));
            wrapper_env.set("__zos_method_native".into(), args[3].clone());
            let body_sexp = crate::sexp::Sexp::List(
                im::Vector::from_iter([
                    crate::sexp::Sexp::Symbol("apply".into(), None),
                    crate::sexp::Sexp::Symbol("__zos_method_native".into(), None),
                    crate::sexp::Sexp::Symbol("__zos_method_args".into(), None),
                ]),
                None,
            );
            Gc::new(crate::value::Function {
                params: im::Vector::new(),
                rest_param: Some("__zos_method_args".into()),
                body: body_sexp,
                env: wrapper_env,
                compiled: None,
                doc: Default::default(),
                definition_site: std::cell::RefCell::new(None),
            })
        }
        other => {
            return Err(EvalError::type_error(
                "function",
                format!("method body: {}", other.value_type()),
            ));
        }
    };
    let gf = match &args[0] {
        Value::Symbol(name) => crate::zos::gf::resolve_method_target(&body.env, name)?,
        Value::Object(cell) => {
            if let Some(gf_obj) = cell
                .inner()
                .as_any()
                .downcast_ref::<crate::zos::gf::GFObject>()
            {
                gf_obj.gf.clone()
            } else {
                return Err(EvalError::not_a_generic_function(
                    "<value>",
                    args[0].value_type(),
                ));
            }
        }
        other => {
            return Err(EvalError::not_a_generic_function(
                "<value>",
                other.value_type(),
            ));
        }
    };
    let qualifier = match &args[1] {
        Value::Keyword(k) => crate::zos::gf::MethodQualifier::from_keyword_str(k.as_str()),
        other => {
            return Err(EvalError::type_error(
                "keyword",
                format!("method qualifier: {}", other.value_type()),
            ));
        }
    };
    let spec_items: Vec<Value> = match &args[2] {
        Value::List(lp) => lp.items.iter().cloned().collect(),
        Value::Vector(v) => v.iter().cloned().collect(),
        Value::Nil => Vec::new(),
        other => {
            return Err(EvalError::type_error(
                "list or vector",
                format!("specializers: {}", other.value_type()),
            ));
        }
    };
    let mut specializers = Vec::with_capacity(spec_items.len());
    for spec in spec_items {
        specializers.push(crate::zos::gf::Specializer::from_value(&spec)?);
    }
    let layer = match args.get(4) {
        None | Some(Value::Nil) => None,
        Some(layer_val) => Some(crate::zos::layer::LayerObject::layer_id(layer_val)?),
    };
    let doc = crate::special::zos_forms::take_pending_zos_docs().and_then(|p| p.form_doc);
    let method = Gc::new(crate::zos::gf::Method {
        specializers,
        qualifier,
        body,
        doc: std::cell::RefCell::new(doc),
    });
    crate::zos::gf::register_method(gf, layer, method)?;
    Ok(Value::Nil)
}

static SLOT_BOUND_Q_META: NativeMetadata = NativeMetadata {
    params: &["instance", "slot"],
    rest: None,
    category: "zos-access",
    doc: "(slot-bound? instance slot) — 返回实例槽是否已绑定；若槽协议被定制则经 slot-bound?-using-class 分派。",
};

static REMOVE_METHOD_META: NativeMetadata = NativeMetadata {
    params: &["gf", "qualifier", "specializers"],
    rest: Some("layer"),
    category: "zos-access",
    doc: "(remove-method! gf qualifier specializers [layer]) — 从基础表或指定 Layer 表移除匹配方法，并原子失效分派缓存与快路径位图。",
};

pub fn remove_method_fn(args: &[Value], engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() < 3 || args.len() > 4 {
        return Err(EvalError::wrong_arg_count_range(3, 4, args.len()));
    }
    let gf = match &args[0] {
        Value::Symbol(name) => crate::zos::gf::resolve_method_target(engine.env(), name)?,
        Value::Object(cell) => {
            if let Some(gf_obj) = cell
                .inner()
                .as_any()
                .downcast_ref::<crate::zos::gf::GFObject>()
            {
                gf_obj.gf.clone()
            } else {
                return Err(EvalError::not_a_generic_function(
                    "<value>",
                    args[0].value_type(),
                ));
            }
        }
        other => {
            return Err(EvalError::not_a_generic_function(
                "<value>",
                other.value_type(),
            ));
        }
    };
    let qualifier = match &args[1] {
        Value::Keyword(k) => crate::zos::gf::MethodQualifier::from_keyword_str(k.as_str()),
        other => {
            return Err(EvalError::type_error(
                "keyword",
                format!("method qualifier: {}", other.value_type()),
            ));
        }
    };
    let spec_items: Vec<Value> = match &args[2] {
        Value::List(lp) => lp.items.iter().cloned().collect(),
        Value::Vector(v) => v.iter().cloned().collect(),
        Value::Nil => Vec::new(),
        other => {
            return Err(EvalError::type_error(
                "list or vector",
                format!("specializers: {}", other.value_type()),
            ));
        }
    };
    let mut specializers = Vec::with_capacity(spec_items.len());
    for spec in spec_items {
        specializers.push(crate::zos::gf::Specializer::from_value(&spec)?);
    }
    let layer = match args.get(3) {
        None | Some(Value::Nil) => None,
        Some(layer_val) => Some(crate::zos::layer::LayerObject::layer_id(layer_val)?),
    };
    let removed = gf.remove_method(layer, qualifier, &specializers);
    Ok(Value::Boolean(removed))
}

/// `(make-class name supers slots &opt options)` — R-NOTA-16 public
/// constructor/definer for a ZOS class.
pub fn make_class_fn(args: &[Value], engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() < 3 || args.len() > 4 {
        return Err(EvalError::wrong_arg_count_range(3, 4, args.len()));
    }
    let mut sexps = Vec::with_capacity(4);
    sexps.push(crate::macros::value_to_sexp(&args[0])?);
    sexps.push(crate::macros::value_to_sexp(&args[1])?);
    sexps.push(crate::macros::value_to_sexp(&args[2])?);
    if let Some(opts) = args.get(3) {
        match opts {
            Value::Nil => {}
            Value::List(lp) => {
                for item in lp.items.iter() {
                    sexps.push(crate::macros::value_to_sexp(item)?);
                }
            }
            Value::Vector(v) => {
                for item in v.iter() {
                    sexps.push(crate::macros::value_to_sexp(item)?);
                }
            }
            other => {
                return Err(EvalError::type_error(
                    "list or vector",
                    format!("class options: {}", other.value_type()),
                ));
            }
        }
    }
    let pending = crate::special::zos_forms::take_pending_zos_docs();
    crate::special::zos_forms::do_defclass_with_docs(&sexps, pending, engine.env(), engine)
}

/// `(update-class! name supers slots migrations)` — R-NOTA-17 public
/// transactional class redefinition mutator (ADR-068).
pub fn update_class_fn(args: &[Value], engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 4 {
        return Err(EvalError::wrong_arg_count(4, args.len()));
    }
    let sexps = vec![
        crate::macros::value_to_sexp(&args[0])?,
        crate::macros::value_to_sexp(&args[1])?,
        crate::macros::value_to_sexp(&args[2])?,
    ];
    let migrations = crate::special::zos_forms::migration_map_from_value(&args[3])?;
    let pending = crate::special::zos_forms::take_pending_zos_docs();
    crate::special::zos_forms::do_update_class_with_docs(
        &sexps,
        migrations,
        pending,
        engine.env(),
        engine,
    )
}

static MAKE_GENERIC_META: NativeMetadata = NativeMetadata {
    params: &["name", "lambda-list"],
    rest: None,
    category: "zos",
    doc: "(make-generic name lambda-list) — construct a first-class ZOS generic function object.",
};

static ADD_METHOD_META: NativeMetadata = NativeMetadata {
    params: &["gf", "qualifier", "specializers", "body-fn"],
    rest: Some("layer"),
    category: "zos",
    doc: "(add-method! gf qualifier specializers body-fn &opt layer) — register a method on a ZOS generic function (including protocol generic functions from protocol-generic).",
};

static MAKE_CLASS_META: NativeMetadata = NativeMetadata {
    params: &["name", "supers", "slots"],
    rest: Some("options"),
    category: "zos",
    doc: "(make-class name supers slots &opt options) — define or revise a ZOS class and return its class object.",
};

static UPDATE_CLASS_META: NativeMetadata = NativeMetadata {
    params: &["name", "supers", "slots", "migrations"],
    rest: None,
    category: "zos",
    doc: "(update-class! name supers slots migrations) — atomically evolve a ZOS class with a migration map.",
};

// ── AMOP Family 1, 3, 4, 5 Default Protocol Implementations ─────────

pub(crate) fn amop_default_compute_cpl(
    args: &[Value],
    engine: &dyn EvalEngine,
) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    let class_ref = value_to_class_ref(&args[0], engine)?;
    let items: Vec<Value> = class_ref
        .cpl
        .iter()
        .map(|s| Value::Symbol(s.as_str().into()))
        .collect();
    Ok(Value::Vector(Arc::new(items.into())))
}

pub(crate) fn amop_default_compute_slots(
    args: &[Value],
    engine: &dyn EvalEngine,
) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    let class_ref = value_to_class_ref(&args[0], engine)?;
    let effective = crate::zos::class::effective_slots(&class_ref);
    let items: Vec<Value> = effective
        .iter()
        .map(|s| Value::Symbol(s.name.as_str().into()))
        .collect();
    Ok(Value::Vector(Arc::new(items.into())))
}

pub(crate) fn amop_default_finalize_inheritance(
    args: &[Value],
    _engine: &dyn EvalEngine,
) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    Ok(args[0].clone())
}

fn extract_gf_arg(
    val: &Value,
    env: &Gc<Env>,
) -> Result<Gc<crate::zos::gf::GenericFunction>, EvalError> {
    match val {
        Value::Symbol(name) => crate::zos::gf::resolve_method_target(env, name),
        Value::Object(cell) => crate::zos::gf::gf_shared(cell.inner())
            .ok_or_else(|| EvalError::not_a_generic_function("<value>", val.value_type())),
        other => Err(EvalError::not_a_generic_function(
            "<value>",
            other.value_type(),
        )),
    }
}

pub(crate) fn amop_default_compute_applicable_methods(
    args: &[Value],
    engine: &dyn EvalEngine,
) -> Result<Value, EvalError> {
    if args.len() != 2 {
        return Err(EvalError::wrong_arg_count(2, args.len()));
    }
    let gf = extract_gf_arg(&args[0], engine.env())?;
    let call_args: Vec<Value> = match &args[1] {
        Value::Vector(v) => v.iter().cloned().collect(),
        Value::List(lp) => lp.items.iter().cloned().collect(),
        Value::Nil => Vec::new(),
        other => {
            return Err(EvalError::type_error("vector or list", other.value_type()));
        }
    };
    let arg_classes: Vec<crate::zos::object::ClassRef> = call_args
        .iter()
        .map(|v| crate::zos::class::value_class_ref(v, engine))
        .collect::<Result<Vec<_>, _>>()?;
    let layers = engine.active_layers();
    let methods = gf.all_applicable_methods_with_context(
        &arg_classes,
        Some(&call_args),
        Some(engine.env()),
        layers.as_deref(),
    )?;
    let vals: Vec<Value> = methods
        .into_iter()
        .map(|m| Value::object(Box::new(crate::zos::gf::MethodObject::new(m))))
        .collect();
    Ok(Value::Vector(Arc::new(vals.into())))
}

pub(crate) fn amop_default_compute_applicable_methods_using_classes(
    args: &[Value],
    engine: &dyn EvalEngine,
) -> Result<Value, EvalError> {
    if args.len() != 2 {
        return Err(EvalError::wrong_arg_count(2, args.len()));
    }
    let gf = extract_gf_arg(&args[0], engine.env())?;
    if gf.has_value_specializers() {
        return Ok(Value::Vector(Arc::new(
            vec![
                Value::Vector(Arc::new(im::Vector::new())),
                Value::Boolean(false),
            ]
            .into(),
        )));
    }
    let class_vals: Vec<Value> = match &args[1] {
        Value::Vector(v) => v.iter().cloned().collect(),
        Value::List(lp) => lp.items.iter().cloned().collect(),
        Value::Nil => Vec::new(),
        other => {
            return Err(EvalError::type_error(
                "vector or list of classes",
                other.value_type(),
            ));
        }
    };
    let arg_classes: Vec<crate::zos::object::ClassRef> = class_vals
        .iter()
        .map(|v| value_to_class_ref(v, engine))
        .collect::<Result<Vec<_>, _>>()?;
    let layers = engine.active_layers();
    let methods = gf.all_applicable_methods_with_context(
        &arg_classes,
        None,
        Some(engine.env()),
        layers.as_deref(),
    )?;
    let vals: Vec<Value> = methods
        .into_iter()
        .map(|m| Value::object(Box::new(crate::zos::gf::MethodObject::new(m))))
        .collect();
    Ok(Value::Vector(Arc::new(
        vec![Value::Vector(Arc::new(vals.into())), Value::Boolean(true)].into(),
    )))
}

pub(crate) fn amop_default_compute_effective_method(
    args: &[Value],
    engine: &dyn EvalEngine,
) -> Result<Value, EvalError> {
    if args.len() != 3 {
        return Err(EvalError::wrong_arg_count(3, args.len()));
    }
    let gf = extract_gf_arg(&args[0], engine.env())?;
    let combo = resolve_method_combination(&args[1], engine.env())?
        .unwrap_or_else(|| Gc::new(crate::zos::gf::MethodCombination::standard()));
    let method_vals: Vec<Value> = match &args[2] {
        Value::Vector(v) => v.iter().cloned().collect(),
        Value::List(lp) => lp.items.iter().cloned().collect(),
        Value::Nil => Vec::new(),
        other => {
            return Err(EvalError::type_error(
                "vector or list of methods",
                other.value_type(),
            ));
        }
    };
    let mut methods = Vec::with_capacity(method_vals.len());
    for mv in method_vals {
        let Value::Object(cell) = &mv else {
            return Err(EvalError::type_error("StandardMethod", mv.value_type()));
        };
        let m = crate::zos::gf::method_shared(cell.inner())
            .ok_or_else(|| EvalError::type_error("StandardMethod", mv.value_type()))?;
        methods.push(m);
    }
    Ok(Value::NativeFunction(Arc::new(NativeFn::new(
        "__effective_method__",
        move |call_args: &[Value], eng: &dyn EvalEngine| {
            crate::zos::apply::execute_method_combination(&gf, &combo, &methods, call_args, eng)
        },
    ))))
}

pub(crate) fn amop_default_update_instance_redefined(
    args: &[Value],
    _engine: &dyn EvalEngine,
) -> Result<Value, EvalError> {
    if args.len() != 4 {
        return Err(EvalError::wrong_arg_count(4, args.len()));
    }
    Ok(args[0].clone())
}

pub(crate) fn amop_default_update_instance_different(
    args: &[Value],
    _engine: &dyn EvalEngine,
) -> Result<Value, EvalError> {
    if args.len() != 3 {
        return Err(EvalError::wrong_arg_count(3, args.len()));
    }
    Ok(args[1].clone())
}

// ── AMOP Family 4 & 5 Public Builtins ────────────────────────────────

fn resolve_method_combination(
    val: &Value,
    env: &Gc<Env>,
) -> Result<Option<Gc<crate::zos::gf::MethodCombination>>, EvalError> {
    match val {
        Value::Nil => Ok(None),
        Value::Symbol(s) | Value::Keyword(s) => {
            let name = s.as_str().strip_prefix(':').unwrap_or(s.as_str());
            if name == "standard" {
                return Ok(None);
            }
            if let Some(Value::Object(cell)) = env.get_method_combination(name) {
                if let Some(c) = crate::zos::gf::method_combination_shared(cell.inner()) {
                    return Ok(Some(c));
                }
            }
            if let Some(builtin) = crate::zos::gf::MethodCombination::builtin_short(name) {
                return Ok(Some(Gc::new(builtin)));
            }
            Err(EvalError::invalid_form(format!(
                "unknown method combination: {name}"
            )))
        }
        Value::Object(cell) => {
            let c = crate::zos::gf::method_combination_shared(cell.inner())
                .ok_or_else(|| EvalError::type_error("MethodCombination", val.value_type()))?;
            if matches!(c.kind, crate::zos::gf::MethodCombinationKind::Standard) {
                Ok(None)
            } else {
                Ok(Some(c))
            }
        }
        other => Err(EvalError::type_error(
            "method combination name or object",
            other.value_type(),
        )),
    }
}

pub fn define_method_combination_fn(
    args: &[Value],
    engine: &dyn EvalEngine,
) -> Result<Value, EvalError> {
    if args.is_empty() {
        return Err(EvalError::wrong_arg_count_min(1, 0));
    }
    let name = match &args[0] {
        Value::Symbol(s) => s.to_string(),
        Value::Keyword(k) => k
            .as_str()
            .strip_prefix(':')
            .unwrap_or(k.as_str())
            .to_string(),
        other => {
            return Err(EvalError::type_error(
                "symbol",
                format!("method combination name: {}", other.value_type()),
            ));
        }
    };
    if args.len() == 2 && matches!(&args[1], Value::Function(_) | Value::NativeFunction(_)) {
        let combo = crate::zos::gf::MethodCombination {
            name: name.clone(),
            kind: crate::zos::gf::MethodCombinationKind::LongForm {
                combiner: args[1].clone(),
            },
        };
        let obj = Value::object(Box::new(crate::zos::gf::MethodCombinationObject::new(
            combo,
        )));
        engine.env().register_method_combination(&name, obj.clone());
        return Ok(obj);
    }
    if (args.len() - 1) % 2 != 0 {
        return Err(EvalError::invalid_form(
            "define-method-combination! expects keyword-value option pairs or a combiner function",
        ));
    }
    let mut operator = name.clone();
    let mut identity_with_one_argument = false;
    let mut most_specific_last = false;
    for pair in args[1..].chunks_exact(2) {
        let Value::Keyword(k) = &pair[0] else {
            return Err(EvalError::type_error("keyword", pair[0].value_type()));
        };
        match k.as_str() {
            "operator" => {
                operator = match &pair[1] {
                    Value::Symbol(s) => s.to_string(),
                    Value::String(s) => s.to_string(),
                    other => {
                        return Err(EvalError::type_error("symbol", other.value_type()));
                    }
                };
            }
            "identity-with-one-argument" => {
                identity_with_one_argument = matches!(&pair[1], Value::Boolean(true));
            }
            "order" => match &pair[1] {
                Value::Keyword(o) if o.as_str() == "most-specific-last" => {
                    most_specific_last = true;
                }
                Value::Keyword(o) if o.as_str() == "most-specific-first" => {
                    most_specific_last = false;
                }
                other => {
                    return Err(EvalError::invalid_form(format!(
                        "invalid :order value: {other} (expected :most-specific-first or :most-specific-last)"
                    )));
                }
            },
            other => {
                return Err(EvalError::invalid_form(format!(
                    "unknown define-method-combination! option: :{other}"
                )));
            }
        }
    }
    let combo = crate::zos::gf::MethodCombination {
        name: name.clone(),
        kind: crate::zos::gf::MethodCombinationKind::ShortForm {
            operator,
            identity_with_one_argument,
            most_specific_last,
        },
    };
    let obj = Value::object(Box::new(crate::zos::gf::MethodCombinationObject::new(
        combo,
    )));
    engine.env().register_method_combination(&name, obj.clone());
    Ok(obj)
}

pub fn set_gf_method_combination_fn(
    args: &[Value],
    engine: &dyn EvalEngine,
) -> Result<Value, EvalError> {
    if args.len() != 2 {
        return Err(EvalError::wrong_arg_count(2, args.len()));
    }
    let gf = extract_gf_arg(&args[0], engine.env())?;
    let combo = resolve_method_combination(&args[1], engine.env())?;
    gf.set_method_combination(combo);
    Ok(args[0].clone())
}

pub fn gf_method_combination_fn(
    args: &[Value],
    engine: &dyn EvalEngine,
) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    let gf = extract_gf_arg(&args[0], engine.env())?;
    let combo = gf
        .method_combination()
        .map(|c| (*c).clone())
        .unwrap_or_else(crate::zos::gf::MethodCombination::standard);
    Ok(Value::object(Box::new(
        crate::zos::gf::MethodCombinationObject::new(combo),
    )))
}

pub fn method_qualifiers_fn(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    let Value::Object(cell) = &args[0] else {
        return Err(EvalError::type_error(
            "StandardMethod",
            args[0].value_type(),
        ));
    };
    let m = crate::zos::gf::method_shared(cell.inner())
        .ok_or_else(|| EvalError::type_error("StandardMethod", args[0].value_type()))?;
    Ok(Value::Vector(Arc::new(
        vec![m.qualifier.to_keyword_value()].into(),
    )))
}

pub fn method_specializers_fn(
    args: &[Value],
    _engine: &dyn EvalEngine,
) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    let Value::Object(cell) = &args[0] else {
        return Err(EvalError::type_error(
            "StandardMethod",
            args[0].value_type(),
        ));
    };
    let m = crate::zos::gf::method_shared(cell.inner())
        .ok_or_else(|| EvalError::type_error("StandardMethod", args[0].value_type()))?;
    let vals: Vec<Value> = m.specializers.iter().map(|s| s.to_value()).collect();
    Ok(Value::Vector(Arc::new(vals.into())))
}

pub fn method_function_fn(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    let Value::Object(cell) = &args[0] else {
        return Err(EvalError::type_error(
            "StandardMethod",
            args[0].value_type(),
        ));
    };
    let m = crate::zos::gf::method_shared(cell.inner())
        .ok_or_else(|| EvalError::type_error("StandardMethod", args[0].value_type()))?;
    Ok(Value::Function(m.body.clone()))
}

pub fn call_method_fn(args: &[Value], engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 2 {
        return Err(EvalError::wrong_arg_count(2, args.len()));
    }
    let Value::Object(cell) = &args[0] else {
        return Err(EvalError::type_error(
            "StandardMethod",
            args[0].value_type(),
        ));
    };
    let m = crate::zos::gf::method_shared(cell.inner())
        .ok_or_else(|| EvalError::type_error("StandardMethod", args[0].value_type()))?;
    let call_args: Vec<Value> = match &args[1] {
        Value::Vector(v) => v.iter().cloned().collect(),
        Value::List(lp) => lp.items.iter().cloned().collect(),
        Value::Nil => Vec::new(),
        other => {
            return Err(EvalError::type_error("vector or list", other.value_type()));
        }
    };
    crate::bytecode::call_value(Value::Function(m.body.clone()), call_args, engine)
}

pub fn make_method_fn(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    let Value::Function(body) = &args[0] else {
        return Err(EvalError::type_error("function", args[0].value_type()));
    };
    let m = Gc::new(crate::zos::gf::Method {
        specializers: Vec::new(),
        qualifier: crate::zos::gf::MethodQualifier::Primary,
        body: body.clone(),
        doc: std::cell::RefCell::new(None),
    });
    Ok(Value::object(Box::new(crate::zos::gf::MethodObject::new(
        m,
    ))))
}

/// `(change-class instance new-class &rest initargs)` — AMOP Family 5:
/// Mutate an open (non-`:sealed`, non-builtin) instance's class in-place
/// preserving `eq?` object identity, copying matching-name slots, initializing
/// new slots, and invoking `update-instance-for-different-class`.
pub fn change_class_fn(args: &[Value], engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() < 2 || (args.len() - 2) % 2 != 0 {
        return Err(EvalError::wrong_arg_count_min(2, args.len()));
    }
    let Value::Object(inst_cell) = &args[0] else {
        return Err(EvalError::type_error("ZosInstance", args[0].value_type()));
    };
    let Some(inst) = inst_cell
        .inner()
        .as_any()
        .downcast_ref::<crate::value::ZosInstance>()
    else {
        return Err(EvalError::type_error("ZosInstance", "non-instance object"));
    };
    if inst
        .header
        .flags
        .contains(crate::zos::object::ObjectFlags::CLASS_OBJECT)
    {
        return Err(EvalError::type_error("ZosInstance", "class object"));
    }
    crate::zos::class::ensure_migrated_value(&args[0], inst, engine)?;
    let old_class = crate::zos::class::instance_view_class(inst);
    if old_class.sealed || is_builtin_value_class(&old_class) {
        return Err(EvalError::type_check_error(
            "an open ZOS class instance",
            format!(
                "cannot change-class from sealed or built-in class {}",
                old_class.name
            ),
        ));
    }

    let new_class = match &args[1] {
        Value::Object(o) => crate::zos::class::committed_class(&o.header().class),
        Value::Symbol(s) => {
            let class_val = engine
                .env()
                .get(s)
                .ok_or_else(|| EvalError::custom(format!("class not found: {s}")))?;
            match &class_val {
                Value::Object(o) => crate::zos::class::committed_class(&o.header().class),
                other => return Err(EvalError::type_error("class object", other.value_type())),
            }
        }
        other => return Err(EvalError::type_error("class object", other.value_type())),
    };
    if new_class.sealed || is_builtin_value_class(&new_class) {
        return Err(EvalError::type_check_error(
            "an open ZOS class",
            format!(
                "cannot change-class to sealed or built-in class {}",
                new_class.name
            ),
        ));
    }

    let old_slots = match &*inst.migrated.borrow() {
        Some(view) => view.slots.clone(),
        None => inst.to_slot_map(),
    };
    let prev_inst = crate::value::ZosInstance::new(old_class.clone());
    *prev_inst.slots.borrow_mut() = old_slots.clone();
    let prev_val = Value::object(Box::new(prev_inst));

    let effective = crate::zos::class::effective_slots(&new_class);
    let mut supplied: std::collections::HashMap<String, Value> = std::collections::HashMap::new();
    for pair in args[2..].chunks_exact(2) {
        let key_name = match &pair[0] {
            Value::Keyword(k) => k.to_string(),
            Value::Symbol(s) => s.to_string(),
            other => return Err(EvalError::type_error("keyword", other.value_type())),
        };
        let target_slot = effective
            .iter()
            .find(|s| s.initargs.iter().any(|a| a == &key_name) || s.name == key_name)
            .ok_or_else(|| {
                EvalError::type_error(
                    "known initarg",
                    format!("unknown initarg :{key_name} for class {}", new_class.name),
                )
            })?;
        supplied.insert(target_slot.name.clone(), pair[1].clone());
    }

    let mut new_slots = std::collections::HashMap::new();
    for slot in &effective {
        if slot.scope != crate::zos::object::SlotScope::Instance {
            continue;
        }
        if let Some(val) = supplied.remove(&slot.name) {
            crate::zos::slot_type::check_slot(slot, &new_class.name, &val, engine)?;
            new_slots.insert(slot.name.clone(), val);
        } else if let Some(existing) = old_slots.get(&slot.name) {
            crate::zos::slot_type::check_slot(slot, &new_class.name, existing, engine)?;
            new_slots.insert(slot.name.clone(), existing.clone());
        } else if slot.initform.is_some() {
            let val = crate::zos::class::evaluate_initform(slot, engine)?;
            crate::zos::slot_type::check_slot(slot, &new_class.name, &val, engine)?;
            new_slots.insert(slot.name.clone(), val);
        }
    }

    let new_num = new_class.version.as_ref().map_or(0, |v| v.number);
    *inst.migrated.borrow_mut() = Some(crate::zos::object::InstanceView {
        class: new_class.clone(),
        number: new_num,
        slots: new_slots,
    });

    if (engine.env().amop_flags_bits() & crate::zos::gf::AMOP_UPDATE_INSTANCE_DIFFERENT) != 0 {
        let initargs_vec = Value::Vector(Arc::new(args[2..].iter().cloned().collect()));
        if let Some(res) = try_call_amop_gf(
            "update-instance-for-different-class",
            class_reentry_key(&new_class),
            vec![prev_val, args[0].clone(), initargs_vec],
            engine,
        )? {
            let _ = res;
        }
    }

    crate::builtins::types::bump_type_witness_epoch();
    Ok(args[0].clone())
}

static DEFINE_METHOD_COMBINATION_META: NativeMetadata = NativeMetadata {
    params: &["name"],
    rest: Some("options-or-combiner"),
    category: "zos-amop",
    doc: "(define-method-combination! name &rest options-or-combiner) — register a short-form or long-form AMOP method combination in the current session.",
};

static SET_GF_METHOD_COMBINATION_META: NativeMetadata = NativeMetadata {
    params: &["gf", "combination"],
    rest: None,
    category: "zos-amop",
    doc: "(set-generic-function-method-combination! gf combination) — bind a method combination to gf and atomically invalidate its dispatch cache.",
};

static GF_METHOD_COMBINATION_META: NativeMetadata = NativeMetadata {
    params: &["gf"],
    rest: None,
    category: "zos-amop",
    doc: "(generic-function-method-combination gf) — return the MethodCombination object bound to gf.",
};

static METHOD_QUALIFIERS_META: NativeMetadata = NativeMetadata {
    params: &["method"],
    rest: None,
    category: "zos-amop",
    doc: "(method-qualifiers method) — return a vector containing the method's qualifier keyword.",
};

static METHOD_SPECIALIZERS_META: NativeMetadata = NativeMetadata {
    params: &["method"],
    rest: None,
    category: "zos-amop",
    doc: "(method-specializers method) — return a vector of the method's specializers.",
};

static METHOD_FUNCTION_META: NativeMetadata = NativeMetadata {
    params: &["method"],
    rest: None,
    category: "zos-amop",
    doc: "(method-function method) — return the underlying callable function of a StandardMethod object.",
};

static CALL_METHOD_META: NativeMetadata = NativeMetadata {
    params: &["method", "args"],
    rest: None,
    category: "zos-amop",
    doc: "(call-method method args) — invoke a StandardMethod object with the given argument sequence.",
};

static MAKE_METHOD_META: NativeMetadata = NativeMetadata {
    params: &["fn"],
    rest: None,
    category: "zos-amop",
    doc: "(make-method fn) — wrap a function into a synthetic StandardMethod object for custom method combinations.",
};

static CHANGE_CLASS_META: NativeMetadata = NativeMetadata {
    params: &["instance", "new-class"],
    rest: Some("initargs"),
    category: "zos-amop",
    doc: "(change-class instance new-class &rest initargs) — migrate an open ZOS instance in-place to new-class, preserving object identity and running update-instance-for-different-class.",
};
