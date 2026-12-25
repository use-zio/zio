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
use crate::zos::object::{ClassRef, ZosObject};
use std::sync::Arc;

/// Whether a ZOS heap object is callable (currently generic functions).
pub fn is_callable(obj: &dyn ZosObject) -> bool {
    obj.as_any().is::<GFObject>()
}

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

fn resolve_methods(
    gf_obj: &GFObject,
    args: &[Value],
    engine: &dyn EvalEngine,
) -> Result<(std::rc::Rc<DispatchResult>, Vec<ClassRef>), EvalError> {
    let arg_classes: Vec<ClassRef> = args
        .iter()
        .map(|value| value_class_ref(value, engine))
        .collect::<Result<Vec<_>, _>>()?;
    let dispatch = {
        let gf = &*gf_obj.gf;
        // ADR-089 决定 2: the active layer snapshot is read once at
        // dispatch entry and pinned by the plan; a layer activation or
        // a registration inside the call cannot retarget an in-flight
        // dispatch (在途调用钉快照).
        let layers = engine.active_layers();
        gf.dispatch(&arg_classes, layers.as_deref())?
    };
    if dispatch.primary.is_empty() {
        let gf_name = &gf_obj.gf.name;
        let arg_names = arg_classes.iter().map(|c| &c.name).collect::<Vec<_>>();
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
    Ok((dispatch, arg_classes))
}

fn terminal(gf_name: String) -> NativeFn {
    NativeFn::new(
        "__no_next_method__",
        move |_: &[Value], _: &dyn EvalEngine| {
            Err(EvalError::custom(format!(
                "no next method available: the most general primary of {gf_name} was already called"
            )))
        },
    )
}

/// The env that owns the installed method-combination combinator.
///
/// The lookup mirrors the INSTALL site exactly: [`crate::hof::install`]
/// binds `core--combine-methods` through
/// [`crate::bootstrap::base_env`], which is the user root's PARENT. A
/// lookup that walked further out would miss the combinator whenever a
/// host supplies a deeper env chain than the runtime's own, and the
/// dispatch would silently fall back to the native path.
///
/// The base env sits BELOW the user root (WP-02), so a user definition
/// of the same name can never shadow the installed combinator.
fn base_env_of(engine: &dyn EvalEngine) -> Gc<Env> {
    let root = engine.env();
    match root.parent_handle() {
        Some(parent) => parent.clone(),
        // A parentless root IS its own base — the same fallback
        // `bootstrap::base_env` uses.
        None => root.clone(),
    }
}

/// Bind `*next-method*` for one method body.
///
/// The binding rides a FRESH env over the method's own env, so the
/// method body reads its own `*next-method*` and never an outer one
/// (the terminal refusal must not be masked by a lexical chain).
fn bind_next(method: &crate::value::Function, next: Value) -> Value {
    let mut body = method.clone();
    body.env = Gc::new(Env::new(Some(method.env.clone())));
    body.env.set("*next-method*".into(), next);
    Value::Function(Gc::new(body))
}

/// Compiled methods must enter the caller's VM loop. Only the lexical
/// binding of *next-method* needs host access to a closure's environment.
///
/// The returned `Vec<ClassRef>` is the resolved dispatch snapshot: the
/// caller PINS those revisions for the whole call (ADR-068 决定 2), so
/// a commit during the call cannot change what the in-flight call
/// sees. The pin is the caller's because only the caller owns the
/// call's lifetime.
///
/// `Ok(None)` means "this object has no VM-frame method path" — the
/// caller keeps the native dispatch ([`apply_generic_function`]).
pub(crate) fn vm_method(
    obj: &dyn ZosObject,
    args: &mut Vec<Value>,
    engine: &dyn EvalEngine,
) -> Result<Option<(Value, Vec<ClassRef>)>, EvalError> {
    let Some(gf) = obj.as_any().downcast_ref::<GFObject>() else {
        return Ok(None);
    };
    let (plan, classes) = resolve_methods(gf, args, engine)?;
    if plan.before.is_empty() && plan.after.is_empty() && plan.around.is_empty() {
        let body = &plan.primary[0].body;
        if body.compiled.is_some() {
            // Fast path: when the winning primary never references `*next-method*`,
            // invoke it directly without allocating a terminal closure, Env, or
            // running `core--combine-methods` (even when less-specific primaries exist).
            if !plan.primary_uses_next {
                return Ok(Some((Value::Function(body.clone()), classes)));
            }
            if plan.primary.len() == 1 {
                let terminal = Value::NativeFunction(Arc::new(terminal(gf.gf.name.clone())));
                return Ok(Some((bind_next(body, terminal), classes)));
            }
        }
    }
    let terminal = Value::NativeFunction(Arc::new(terminal(gf.gf.name.clone())));
    // The combinator path dispatches the method bodies as Zio closures,
    // so every method in the plan must be a compiled body. A plan with
    // an uncompiled method keeps the native dispatch — the native chain
    // runs an interpreted body through the AST face, where the
    // `call-next-method` special form reads `*next-method*` as the
    // native it was given.
    let all_compiled = plan
        .around
        .iter()
        .chain(plan.before.iter())
        .chain(plan.primary.iter())
        .chain(plan.after.iter())
        .all(|m| m.body.compiled.is_some());
    if !all_compiled {
        return Ok(None);
    }
    let base = base_env_of(engine);
    // `get_fn` mirrors the install verification in `crate::hof::install`
    // (`base.get_fn(name)`) — the same lookup, the same scope.
    let Some(combine) = base.get_fn("core--combine-methods") else {
        return Ok(None);
    };
    let methods = |group: &[Gc<Method>]| {
        Value::Vector(Arc::new(
            group
                .iter()
                .map(|m| Value::Function(m.body.clone()))
                .collect(),
        ))
    };
    let bind = NativeFn::new(
        "__bind_next_method__",
        |values: &[Value], _: &dyn EvalEngine| {
            let [Value::Function(body), next] = values else {
                return Err(EvalError::invalid_form("invalid method chain"));
            };
            Ok(bind_next(body, next.clone()))
        },
    );
    let original = Value::Vector(Arc::new(std::mem::take(args).into_iter().collect()));
    *args = vec![
        methods(&plan.around),
        methods(&plan.before),
        methods(&plan.primary),
        methods(&plan.after),
        original,
        Value::NativeFunction(Arc::new(bind)),
        terminal,
    ];
    Ok(Some((combine, classes)))
}

fn apply_generic_function(
    gf_obj: &GFObject,
    args: Vec<Value>,
    engine: &dyn EvalEngine,
) -> Result<TailResult, EvalError> {
    let (dispatch, arg_classes) = resolve_methods(gf_obj, &args, engine)?;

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
    // Build the method combination chain from innermost to outermost.
    // The innermost step: execute :before → :primary chain → :after
    let primary_step = build_primary_combination(&dispatch, &args, &gf_obj.gf.name)?;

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
    let mut chain = terminal(gf_name.to_string());
    // Wrap primaries from the most general to the most specific: each
    // invocation binds `*next-method*` to the rest of the chain.
    for m in primary.iter().rev() {
        let prev_chain = chain;
        let args = args.clone();
        let method = m.clone();
        chain = NativeFn::new(
            "__primary_method__",
            move |_: &[Value], engine: &dyn EvalEngine| -> Result<Value, EvalError> {
                let body = bind_next(
                    &method.body,
                    Value::NativeFunction(Arc::new(prev_chain.clone())),
                );
                crate::bytecode::call_value(body, args.clone(), engine)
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
                let body = bind_next(
                    &method.body,
                    Value::NativeFunction(Arc::new(prev_chain.clone())),
                );
                crate::bytecode::call_value(body, args.clone(), engine)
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
    crate::zos::class::value_class_ref(v, engine)
}
