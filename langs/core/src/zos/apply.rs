//! ZOS object application protocol.
//!
//! The eval loop never inspects ZOS heap object types directly: "is this
//! object callable, and what does calling it mean?" is delegated here, so
//! GF dispatch and method-combination semantics stay inside the ZOS layer.

use crate::context::EvalEngine;
use crate::env::Env;
use crate::error::EvalError;
use crate::gc::Gc;
use crate::special::TailResult;
use crate::value::{NativeFn, Value};
use crate::zos::gf::{DispatchResult, GFObject, Method};
use crate::zos::object::{Class, ClassRef, ZosObject};
use std::sync::Arc;

/// Apply a ZOS heap object to already-evaluated arguments.
/// Returns `None` when the object is not callable; the eval loop then
/// reports "not a function" itself.
pub fn try_apply(
    obj: &dyn ZosObject,
    args: Vec<Value>,
    engine: &dyn EvalEngine,
) -> Option<Result<TailResult, EvalError>> {
    let gf_obj = obj.as_any().downcast_ref::<GFObject>()?;
    Some(apply_generic_function(gf_obj, args, engine))
}

fn apply_generic_function(
    gf_obj: &GFObject,
    args: Vec<Value>,
    engine: &dyn EvalEngine,
) -> Result<TailResult, EvalError> {
    let arg_classes: Vec<ClassRef> = args
        .iter()
        .map(|value| value_class_ref(value, engine))
        .collect::<Result<Vec<_>, _>>()?;
    // ADR-068 决定 2: the resolved revisions are pinned for the whole
    // call — a commit during the call does not change what the in-flight
    // call sees.
    let _pins: Vec<crate::zos::class::VersionPin> = arg_classes
        .iter()
        .filter_map(|class| {
            class.version.as_ref().map(|version| {
                crate::zos::class::VersionPin::push(&version.identity, version.number)
            })
        })
        .collect();
    let dispatch = {
        let gf = &*gf_obj.gf;
        gf.dispatch(&arg_classes)?
    };
    let gf_name = gf_obj.gf.name.clone();

    let arg_names = arg_classes.iter().map(|c| &c.name).collect::<Vec<_>>();

    if dispatch.primary.is_empty() {
        if dispatch.around.is_empty() {
            // No applicable methods?
            return Err(EvalError::custom(format!(
                "no applicable method for {gf_name} with args {arg_names:?}"
            )));
        }
        // Around/before/after methods alone cannot produce a result
        // (zos-spec: 无 primary 应产生可定位的结构化诊断，不是静默 nil).
        return Err(EvalError::custom(format!(
            "no primary method for {gf_name} with args {arg_names:?}: only around/before/after methods apply"
        )));
    }

    // Build the method combination chain from innermost to outermost.
    // The innermost step: execute :before → :primary chain → :after
    let primary_step = build_primary_combination(&dispatch, &args, &gf_name)?;

    // Wrap in :around methods (outermost → innermost)
    let chain = if dispatch.around.is_empty() {
        primary_step
    } else {
        build_around_wrappers(&dispatch.around, &args, primary_step)?
    };

    // chain is a NativeFn. Call it with empty args (args captured in closures)
    let result = chain.call(&[], engine)?;
    Ok(TailResult::Value(result))
}

/// Build the primary combination: :before → :primary chain → :after
///
/// The standard combination enters only the most specific primary; less
/// specific primaries are reached through `call-next-method` (zos-spec
/// 标准方法组合: 「primary 的 next 是下一个 primary」). :before/:after run
/// once around the whole chain — a next call does not re-run them, and
/// before/after are not cleanup guarantees (non-local exits skip them).
fn build_primary_combination(
    dispatch: &DispatchResult,
    args: &[Value],
    gf_name: &str,
) -> Result<NativeFn, EvalError> {
    let args = args.to_vec();
    let before = dispatch.before.clone();
    let primary = dispatch.primary.clone();
    let after = dispatch.after.clone();

    // Innermost: the most general primary has no next. Bind an explicit
    // terminal so `call-next-method` there reports exhaustion instead of
    // leaking an outer `*next-method*` through the lexical env chain.
    let mut chain: NativeFn = {
        let gf_name = gf_name.to_string();
        NativeFn::new(
            "__no_next_method__",
            move |_: &[Value], _: &dyn EvalEngine| -> Result<Value, EvalError> {
                Err(EvalError::custom(format!(
                    "no next method available: the most general primary of {gf_name} was already called"
                )))
            },
        )
    };
    // Wrap primaries from the most general to the most specific: each
    // invocation binds `*next-method*` to the rest of the chain.
    for m in primary.iter().rev() {
        let prev_chain = chain;
        let args = args.clone();
        let method = m.clone();
        chain = NativeFn::new(
            "__primary_method__",
            move |_: &[Value], engine: &dyn EvalEngine| -> Result<Value, EvalError> {
                let env = Gc::new(Env::new(Some(method.body.env.clone())));
                env.set(
                    "*next-method*".into(),
                    Value::NativeFunction(Arc::new(prev_chain.clone())),
                );
                let mut body = (*method.body).clone();
                body.env = env;
                crate::bytecode::call_value(Value::Function(Gc::new(body)), args.clone(), engine)
            },
        );
    }
    let primary_entry = chain;

    Ok(NativeFn::new(
        "__primary_combination__",
        move |_: &[Value], engine: &dyn EvalEngine| -> Result<Value, EvalError> {
            // Execute :before methods (most specific first)
            for m in &before {
                crate::bytecode::call_value(Value::Function(m.body.clone()), args.clone(), engine)?;
            }

            // Enter the most specific primary; call-next-method walks the
            // chain through the bound *next-method*.
            let result = primary_entry.call(&[], engine)?;

            // Execute :after methods (least specific first → reverse order),
            // once, after the whole primary chain returns normally.
            for m in after.iter().rev() {
                crate::bytecode::call_value(Value::Function(m.body.clone()), args.clone(), engine)?;
            }

            Ok(result)
        },
    ))
}

/// Wrap the primary combination in :around methods (outermost first).
/// Each :around method can call (call-next-method) to invoke the next in chain.
fn build_around_wrappers(
    around_methods: &[Gc<Method>],
    args: &[Value],
    inner: NativeFn,
) -> Result<NativeFn, EvalError> {
    let mut chain: NativeFn = inner;
    let args = args.to_vec();
    // Build from innermost to outermost
    for m in around_methods.iter().rev() {
        let prev_chain = chain.clone();
        let args = args.clone();
        let method = m.clone();

        chain = NativeFn::new(
            "__around_method__",
            move |_: &[Value], engine: &dyn EvalEngine| -> Result<Value, EvalError> {
                let env = Gc::new(Env::new(Some(method.body.env.clone())));
                env.set(
                    "*next-method*".into(),
                    Value::NativeFunction(Arc::new(prev_chain.clone())),
                );
                let mut body = (*method.body).clone();
                body.env = env;
                crate::bytecode::call_value(Value::Function(Gc::new(body)), args.clone(), engine)
            },
        );
    }

    Ok(chain)
}

/// Get the class ref for a Value (used by GF dispatch).
///
/// Instances keep their full class (resolved superclasses + C3 cpl) in the
/// object header — reuse it so inherited methods and specificity ordering
/// see the real hierarchy instead of a name-only placeholder. ADR-068: an
/// instance is upgraded to its class's current revision first, so the
/// dispatch sees the revision the instance now presents.
pub fn value_class_ref(v: &Value, engine: &dyn EvalEngine) -> Result<ClassRef, EvalError> {
    if let Value::Object(o) = v {
        if let Some(instance) = o
            .inner()
            .as_any()
            .downcast_ref::<crate::value::ZosInstance>()
        {
            // A failing migration function is reported here — the
            // instance stays on its old revision and the call fails.
            crate::zos::class::ensure_migrated(instance, engine)?;
            return Ok(crate::zos::class::instance_view_class(instance));
        }
        return Ok(o.header().class.clone());
    }
    let name = value_class_name(v);
    Ok(Gc::new(Class {
        version: None,
        doc: Default::default(),
        name: name.clone(),
        superclasses: Vec::new(),
        slots: Vec::new(),
        cpl: vec![name],
    }))
}

/// Get the class name string for any Value.
fn value_class_name(v: &Value) -> String {
    match v {
        Value::Nil => "Nil".into(),
        Value::Boolean(_) => "Boolean".into(),
        Value::Integer(_) | Value::BigInt(_) => "Integer".into(),
        Value::Rational(_) => "Rational".into(),
        Value::Float(_) => "Float".into(),
        Value::Complex(_) => "Complex".into(),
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
        Value::Object(o) => o.header().class.name.clone(),
        Value::Buffer(_) => "Buffer".into(),
        Value::Future(_) => "Future".into(),
        Value::Channel(_) => "Channel".into(),
        Value::Continuation(_) => "Continuation".into(),
    }
}
