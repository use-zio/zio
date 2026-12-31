//! ZOS object application protocol.
//!
//! The eval loop never inspects ZOS heap object types directly: "is this
//! object callable, and what does calling it mean?" is delegated here, so
//! GF dispatch, AMOP Family 3/4 protocols, custom method combinations, and
//! CLHS `call-next-method` semantics stay inside the ZOS layer.

use crate::context::EvalEngine;
use crate::env::Env;
use crate::error::EvalError;
use crate::gc::Gc;
use crate::special::TailResult;
use crate::value::{NativeFn, Value};
use crate::zos::gf::{
    AMOP_COMPUTE_APPLICABLE_METHODS, AMOP_COMPUTE_APPLICABLE_METHODS_USING_CLASSES,
    AMOP_COMPUTE_EFFECTIVE_METHOD, AMOP_DISPATCH_PROTOCOL_MASK, DispatchResult, GFObject,
    GenericFunction, Method, MethodCombination, MethodCombinationKind, MethodCombinationObject,
    MethodObject, MethodQualifier,
};
use crate::zos::layer::ActiveLayers;
use crate::zos::object::{ClassRef, ZosObject};
use std::rc::Rc;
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
) -> Result<
    (
        Rc<DispatchResult>,
        Vec<ClassRef>,
        Option<std::rc::Rc<ActiveLayers>>,
    ),
    EvalError,
> {
    let arg_classes: Vec<ClassRef> = args
        .iter()
        .map(|value| value_class_ref(value, engine))
        .collect::<Result<Vec<_>, _>>()?;
    let layers = engine.active_layers();
    let dispatch = {
        let gf = &*gf_obj.gf;
        gf.dispatch_with_context(
            &arg_classes,
            Some(args),
            Some(engine.env()),
            layers.as_deref(),
        )?
    };
    if dispatch.primary.is_empty() && gf_obj.gf.method_combination().is_none() {
        let gf_name = &gf_obj.gf.name;
        let arg_names = arg_classes.iter().map(|c| &c.name).collect::<Vec<_>>();
        if dispatch.around.is_empty() {
            return Err(EvalError::custom(format!(
                "no applicable method for {gf_name} with args {arg_names:?}"
            )));
        }
        return Err(EvalError::custom(format!(
            "no primary method for {gf_name} with args {arg_names:?}: only around/before/after methods apply"
        )));
    }
    Ok((dispatch, arg_classes, layers))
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

fn is_terminal_next(next: &Value) -> bool {
    matches!(next, Value::NativeFunction(nf) if nf.name() == "__no_next_method__")
}

fn base_env_of(engine: &dyn EvalEngine) -> Gc<Env> {
    let root = engine.env();
    match root.parent_handle() {
        Some(parent) => parent.clone(),
        None => root.clone(),
    }
}

/// Bind `*next-method*` and `*has-next-method*` for one method body.
fn bind_next(method: &crate::value::Function, next: Value) -> Value {
    let has_next = !is_terminal_next(&next);
    let mut body = method.clone();
    body.env = Gc::new(Env::new(Some(method.env.clone())));
    body.env.set("*next-method*".into(), next);
    body.env
        .set("*has-next-method*".into(), Value::Boolean(has_next));
    Value::Function(Gc::new(body))
}

/// Check CLHS invariance for `(call-next-method new-args...)`:
/// the ordered applicable methods for `new_args` MUST be identical to the
/// original dispatch's applicable methods.
fn verify_clhs_cnm_invariance(
    gf: &Gc<GenericFunction>,
    original: &DispatchResult,
    new_args: &[Value],
    layers: Option<&ActiveLayers>,
    engine: &dyn EvalEngine,
) -> Result<(), EvalError> {
    let new_classes: Vec<ClassRef> = new_args
        .iter()
        .map(|v| value_class_ref(v, engine))
        .collect::<Result<Vec<_>, _>>()?;
    let new_plan =
        gf.dispatch_with_context(&new_classes, Some(new_args), Some(engine.env()), layers)?;
    let same_group = |a: &[Gc<Method>], b: &[Gc<Method>]| {
        a.len() == b.len() && a.iter().zip(b.iter()).all(|(x, y)| crate::gc::ptr_eq(x, y))
    };
    if !same_group(&original.around, &new_plan.around)
        || !same_group(&original.before, &new_plan.before)
        || !same_group(&original.primary, &new_plan.primary)
        || !same_group(&original.after, &new_plan.after)
    {
        return Err(EvalError::invalid_form(format!(
            "call-next-method replacement arguments changed the applicable methods for {}",
            gf.name
        )));
    }
    Ok(())
}

/// Compiled methods enter the caller's VM loop when on the standard fast path.
/// Custom method combinations, customized AMOP Family 3/4 protocols, and
/// replacement-arg `call-next-method` route cleanly through `apply_generic_function`.
pub(crate) fn vm_method(
    obj: &dyn ZosObject,
    args: &mut Vec<Value>,
    engine: &dyn EvalEngine,
) -> Result<Option<(Value, Vec<ClassRef>)>, EvalError> {
    let Some(gf) = obj.as_any().downcast_ref::<GFObject>() else {
        return Ok(None);
    };
    if gf.gf.method_combination().is_some()
        || (engine.env().amop_flags_bits() & AMOP_DISPATCH_PROTOCOL_MASK) != 0
    {
        return Ok(None);
    }
    let (plan, classes, _layers) = resolve_methods(gf, args, engine)?;
    if plan.uses_cnm_args {
        return Ok(None);
    }
    if plan.before.is_empty() && plan.after.is_empty() && plan.around.is_empty() {
        let body = &plan.primary[0].body;
        if body.compiled.is_some() {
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
    let flags = engine.env().amop_flags_bits();
    let is_protocol_gf = matches!(
        gf_obj.gf.name.as_str(),
        "compute-applicable-methods"
            | "compute-applicable-methods-using-classes"
            | "compute-effective-method"
    );

    // AMOP Family 3 & 4 dispatch protocol hooks (zero overhead when flags == 0).
    if !is_protocol_gf && (flags & AMOP_DISPATCH_PROTOCOL_MASK) != 0 {
        let gf_key = std::ptr::from_ref(&*gf_obj.gf) as usize;
        let pair = (0xA300_0001usize, gf_key);
        if !crate::builtins::zos_access::amop_reentry_contains(pair) {
            let _guard = crate::builtins::zos_access::amop_reentry_enter(pair)?;
            return apply_via_amop_dispatch_protocol(gf_obj, args, flags, engine);
        }
    }

    // Custom method combination (short-form or long-form).
    if let Some(combo) = gf_obj.gf.method_combination() {
        let arg_classes: Vec<ClassRef> = args
            .iter()
            .map(|value| value_class_ref(value, engine))
            .collect::<Result<Vec<_>, _>>()?;
        let _pins = pin_classes(&arg_classes);
        let layers = engine.active_layers();
        let all_methods = gf_obj.gf.all_applicable_methods_with_context(
            &arg_classes,
            Some(&args),
            Some(engine.env()),
            layers.as_deref(),
        )?;
        let result = execute_method_combination(&gf_obj.gf, &combo, &all_methods, &args, engine)?;
        return Ok(TailResult::Value(result));
    }

    let (dispatch, arg_classes, layers) = resolve_methods(gf_obj, &args, engine)?;
    let _pins = pin_classes(&arg_classes);

    let primary_step = build_primary_combination(&gf_obj.gf, &dispatch, &args, layers.clone())?;

    let chain = if dispatch.around.is_empty() {
        primary_step
    } else {
        build_around_wrappers(&gf_obj.gf, &dispatch, &args, layers, primary_step)?
    };

    let result = chain.call(&[], engine)?;
    Ok(TailResult::Value(result))
}

fn pin_classes(arg_classes: &[ClassRef]) -> Vec<crate::zos::class::VersionPin> {
    arg_classes
        .iter()
        .filter_map(|class| {
            class.version.as_ref().map(|version| {
                crate::zos::class::VersionPin::push(&version.identity, version.number)
            })
        })
        .collect()
}

fn extract_method_vec(val: &Value) -> Result<Vec<Gc<Method>>, EvalError> {
    let items: Vec<Value> = match val {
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
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let Value::Object(cell) = &item else {
            return Err(EvalError::type_error("StandardMethod", item.value_type()));
        };
        let Some(m) = crate::zos::gf::method_shared(cell.inner()) else {
            return Err(EvalError::type_error("StandardMethod", item.value_type()));
        };
        out.push(m);
    }
    Ok(out)
}

fn apply_via_amop_dispatch_protocol(
    gf_obj: &GFObject,
    args: Vec<Value>,
    flags: u32,
    engine: &dyn EvalEngine,
) -> Result<TailResult, EvalError> {
    let arg_classes: Vec<ClassRef> = args
        .iter()
        .map(|value| value_class_ref(value, engine))
        .collect::<Result<Vec<_>, _>>()?;
    let _pins = pin_classes(&arg_classes);
    let gf_val = Value::object(Box::new(gf_obj.clone()));

    let applicable: Vec<Gc<Method>> = if (flags
        & (AMOP_COMPUTE_APPLICABLE_METHODS_USING_CLASSES | AMOP_COMPUTE_APPLICABLE_METHODS))
        != 0
    {
        let mut from_classes: Option<Vec<Gc<Method>>> = None;
        if (flags & AMOP_COMPUTE_APPLICABLE_METHODS_USING_CLASSES) != 0 {
            if let Some(camuc) = engine
                .env()
                .get_fn("compute-applicable-methods-using-classes")
            {
                let class_objs: Vec<Value> = arg_classes
                    .iter()
                    .map(|c| crate::zos::class::new_class_object(c))
                    .collect();
                let res = crate::bytecode::call_value(
                    camuc,
                    vec![gf_val.clone(), Value::Vector(Arc::new(class_objs.into()))],
                    engine,
                )?;
                if let Value::Vector(pair) = res {
                    if pair.len() == 2 && matches!(pair.get(1), Some(Value::Boolean(true))) {
                        from_classes = Some(extract_method_vec(&pair[0])?);
                    }
                }
            }
        }
        if let Some(methods) = from_classes {
            methods
        } else if let Some(cam) = engine.env().get_fn("compute-applicable-methods") {
            let res = crate::bytecode::call_value(
                cam,
                vec![
                    gf_val.clone(),
                    Value::Vector(Arc::new(args.iter().cloned().collect())),
                ],
                engine,
            )?;
            extract_method_vec(&res)?
        } else {
            let layers = engine.active_layers();
            gf_obj.gf.all_applicable_methods_with_context(
                &arg_classes,
                Some(&args),
                Some(engine.env()),
                layers.as_deref(),
            )?
        }
    } else {
        let layers = engine.active_layers();
        gf_obj.gf.all_applicable_methods_with_context(
            &arg_classes,
            Some(&args),
            Some(engine.env()),
            layers.as_deref(),
        )?
    };

    let combo = gf_obj
        .gf
        .method_combination()
        .unwrap_or_else(|| Gc::new(MethodCombination::standard()));

    if (flags & AMOP_COMPUTE_EFFECTIVE_METHOD) != 0 {
        if let Some(cem) = engine.env().get_fn("compute-effective-method") {
            let combo_val = Value::object(Box::new(MethodCombinationObject::new((*combo).clone())));
            let method_vals: Vec<Value> = applicable
                .iter()
                .map(|m| Value::object(Box::new(MethodObject::new(m.clone()))))
                .collect();
            let eff = crate::bytecode::call_value(
                cem,
                vec![
                    gf_val,
                    combo_val,
                    Value::Vector(Arc::new(method_vals.into())),
                ],
                engine,
            )?;
            let result = crate::bytecode::call_value(eff, args, engine)?;
            return Ok(TailResult::Value(result));
        }
    }

    let result = execute_method_combination(&gf_obj.gf, &combo, &applicable, &args, engine)?;
    Ok(TailResult::Value(result))
}

/// Execute a method combination (`Standard`, `ShortForm`, or `LongForm`) on an
/// ordered list of applicable methods.
pub(crate) fn execute_method_combination(
    gf: &Gc<GenericFunction>,
    combo: &MethodCombination,
    applicable: &[Gc<Method>],
    args: &[Value],
    engine: &dyn EvalEngine,
) -> Result<Value, EvalError> {
    match &combo.kind {
        MethodCombinationKind::Standard => {
            let mut around = Vec::new();
            let mut before = Vec::new();
            let mut primary = Vec::new();
            let mut after = Vec::new();
            for m in applicable {
                match m.qualifier {
                    MethodQualifier::Around => around.push(m.clone()),
                    MethodQualifier::Before => before.push(m.clone()),
                    MethodQualifier::Primary => primary.push(m.clone()),
                    MethodQualifier::After => after.push(m.clone()),
                    MethodQualifier::Custom(_) => {}
                }
            }
            if primary.is_empty() {
                return Err(EvalError::custom(format!(
                    "no applicable primary method for {}",
                    gf.name
                )));
            }
            let plan = Rc::new(DispatchResult {
                around: around.clone(),
                before,
                primary,
                after,
                primary_uses_next: true,
                uses_cnm_args: true,
            });
            let layers = engine.active_layers();
            let primary_step = build_primary_combination(gf, &plan, args, layers.clone())?;
            let chain = if around.is_empty() {
                primary_step
            } else {
                build_around_wrappers(gf, &plan, args, layers, primary_step)?
            };
            chain.call(&[], engine)
        }
        MethodCombinationKind::ShortForm {
            operator,
            identity_with_one_argument,
            most_specific_last,
        } => {
            let mut around = Vec::new();
            let mut selected = Vec::new();
            for m in applicable {
                match &m.qualifier {
                    MethodQualifier::Around => around.push(m.clone()),
                    MethodQualifier::Primary => selected.push(m.clone()),
                    MethodQualifier::Custom(q) if q == &combo.name || q == operator => {
                        selected.push(m.clone());
                    }
                    _ => {}
                }
            }
            if selected.is_empty() {
                return Err(EvalError::custom(format!(
                    "no applicable method for {} under method combination {}",
                    gf.name, combo.name
                )));
            }
            if *most_specific_last {
                selected.reverse();
            }
            let op_name = operator.clone();
            let id_one = *identity_with_one_argument;
            let args_vec = args.to_vec();
            let inner = NativeFn::new(
                "__short_form_combination__",
                move |override_args: &[Value],
                      engine: &dyn EvalEngine|
                      -> Result<Value, EvalError> {
                    let eff_args = if override_args.is_empty() {
                        args_vec.clone()
                    } else {
                        override_args.to_vec()
                    };
                    if id_one && selected.len() == 1 {
                        return crate::bytecode::call_value(
                            Value::Function(selected[0].body.clone()),
                            eff_args,
                            engine,
                        );
                    }
                    // Short-circuit for `and` and `or`
                    if op_name == "and" {
                        let mut last = Value::Boolean(true);
                        for m in &selected {
                            last = crate::bytecode::call_value(
                                Value::Function(m.body.clone()),
                                eff_args.clone(),
                                engine,
                            )?;
                            if matches!(last, Value::Boolean(false) | Value::Nil) {
                                return Ok(last);
                            }
                        }
                        return Ok(last);
                    }
                    if op_name == "or" {
                        let mut last = Value::Nil;
                        for m in &selected {
                            last = crate::bytecode::call_value(
                                Value::Function(m.body.clone()),
                                eff_args.clone(),
                                engine,
                            )?;
                            if !matches!(last, Value::Boolean(false) | Value::Nil) {
                                return Ok(last);
                            }
                        }
                        return Ok(last);
                    }
                    if op_name == "do" || op_name == "progn" {
                        let mut last = Value::Nil;
                        for m in &selected {
                            last = crate::bytecode::call_value(
                                Value::Function(m.body.clone()),
                                eff_args.clone(),
                                engine,
                            )?;
                        }
                        return Ok(last);
                    }
                    let mut results = Vec::with_capacity(selected.len());
                    for m in &selected {
                        let r = crate::bytecode::call_value(
                            Value::Function(m.body.clone()),
                            eff_args.clone(),
                            engine,
                        )?;
                        results.push(r);
                    }
                    let op_fn = engine
                        .env()
                        .get_fn(&op_name)
                        .or_else(|| engine.env().get(&op_name))
                        .ok_or_else(|| {
                            EvalError::custom(format!(
                                "method combination operator '{op_name}' is not bound"
                            ))
                        })?;
                    crate::bytecode::call_value(op_fn, results, engine)
                },
            );
            if around.is_empty() {
                inner.call(&[], engine)
            } else {
                let dummy_plan = Rc::new(DispatchResult {
                    around: around.clone(),
                    before: Vec::new(),
                    primary: Vec::new(),
                    after: Vec::new(),
                    primary_uses_next: true,
                    uses_cnm_args: true,
                });
                let chain =
                    build_around_wrappers(gf, &dummy_plan, args, engine.active_layers(), inner)?;
                chain.call(&[], engine)
            }
        }
        MethodCombinationKind::LongForm { combiner } => {
            let method_vals: Vec<Value> = applicable
                .iter()
                .map(|m| Value::object(Box::new(MethodObject::new(m.clone()))))
                .collect();
            let args_vec = Value::Vector(Arc::new(args.iter().cloned().collect()));
            crate::bytecode::call_value(
                combiner.clone(),
                vec![Value::Vector(Arc::new(method_vals.into())), args_vec],
                engine,
            )
        }
    }
}

/// Build the primary combination: :before → :primary chain → :after
/// Supports repeatable `(call-next-method)` and CLHS-validated replacement args.
fn build_primary_combination(
    gf: &Gc<GenericFunction>,
    dispatch: &Rc<DispatchResult>,
    args: &[Value],
    layers: Option<std::rc::Rc<ActiveLayers>>,
) -> Result<NativeFn, EvalError> {
    let orig_args = args.to_vec();
    let before = dispatch.before.clone();
    let primary = dispatch.primary.clone();
    let after = dispatch.after.clone();

    let mut chain = terminal(gf.name.clone());
    for m in primary.iter().rev() {
        let prev_chain = chain;
        let default_args = orig_args.clone();
        let method = m.clone();
        let gf_ref = gf.clone();
        let plan_ref = Rc::clone(dispatch);
        let layers_ref = layers.clone();
        chain = NativeFn::new(
            "__primary_method__",
            move |override_args: &[Value], engine: &dyn EvalEngine| -> Result<Value, EvalError> {
                let (effective_args, replaced) = if override_args.is_empty() {
                    (default_args.clone(), false)
                } else {
                    if override_args.len() != default_args.len() {
                        return Err(EvalError::wrong_arg_count(
                            default_args.len(),
                            override_args.len(),
                        ));
                    }
                    verify_clhs_cnm_invariance(
                        &gf_ref,
                        &plan_ref,
                        override_args,
                        layers_ref.as_deref(),
                        engine,
                    )?;
                    (override_args.to_vec(), true)
                };
                let next_for_body = if !replaced
                    || is_terminal_next(&Value::NativeFunction(Arc::new(prev_chain.clone())))
                {
                    Value::NativeFunction(Arc::new(prev_chain.clone()))
                } else {
                    let eff_for_next = effective_args.clone();
                    let next_inner = prev_chain.clone();
                    Value::NativeFunction(Arc::new(NativeFn::new(
                        "__next_method_thunk__",
                        move |sub_args: &[Value],
                              eng: &dyn EvalEngine|
                              -> Result<Value, EvalError> {
                            if sub_args.is_empty() {
                                next_inner.call(&eff_for_next, eng)
                            } else {
                                next_inner.call(sub_args, eng)
                            }
                        },
                    )))
                };
                let body = bind_next(&method.body, next_for_body);
                crate::bytecode::call_value(body, effective_args, engine)
            },
        );
    }
    let primary_entry = chain;

    Ok(NativeFn::new(
        "__primary_combination__",
        move |override_args: &[Value], engine: &dyn EvalEngine| -> Result<Value, EvalError> {
            let eff_args = if override_args.is_empty() {
                orig_args.clone()
            } else {
                override_args.to_vec()
            };
            for m in &before {
                crate::bytecode::call_value(
                    Value::Function(m.body.clone()),
                    eff_args.clone(),
                    engine,
                )?;
            }

            let result = if override_args.is_empty() {
                primary_entry.call(&[], engine)?
            } else {
                primary_entry.call(&eff_args, engine)?
            };

            for m in after.iter().rev() {
                crate::bytecode::call_value(
                    Value::Function(m.body.clone()),
                    eff_args.clone(),
                    engine,
                )?;
            }

            Ok(result)
        },
    ))
}

/// Wrap the primary combination in :around methods (outermost first).
fn build_around_wrappers(
    gf: &Gc<GenericFunction>,
    dispatch: &Rc<DispatchResult>,
    args: &[Value],
    layers: Option<std::rc::Rc<ActiveLayers>>,
    inner: NativeFn,
) -> Result<NativeFn, EvalError> {
    let mut chain: NativeFn = inner;
    let orig_args = args.to_vec();
    for m in dispatch.around.iter().rev() {
        let prev_chain = chain.clone();
        let default_args = orig_args.clone();
        let method = m.clone();
        let gf_ref = gf.clone();
        let plan_ref = Rc::clone(dispatch);
        let layers_ref = layers.clone();

        chain = NativeFn::new(
            "__around_method__",
            move |override_args: &[Value], engine: &dyn EvalEngine| -> Result<Value, EvalError> {
                let (effective_args, replaced) = if override_args.is_empty() {
                    (default_args.clone(), false)
                } else {
                    if override_args.len() != default_args.len() {
                        return Err(EvalError::wrong_arg_count(
                            default_args.len(),
                            override_args.len(),
                        ));
                    }
                    verify_clhs_cnm_invariance(
                        &gf_ref,
                        &plan_ref,
                        override_args,
                        layers_ref.as_deref(),
                        engine,
                    )?;
                    (override_args.to_vec(), true)
                };
                let next_for_body = if !replaced {
                    Value::NativeFunction(Arc::new(prev_chain.clone()))
                } else {
                    let eff_for_next = effective_args.clone();
                    let next_inner = prev_chain.clone();
                    Value::NativeFunction(Arc::new(NativeFn::new(
                        "__next_around_thunk__",
                        move |sub_args: &[Value],
                              eng: &dyn EvalEngine|
                              -> Result<Value, EvalError> {
                            if sub_args.is_empty() {
                                next_inner.call(&eff_for_next, eng)
                            } else {
                                next_inner.call(sub_args, eng)
                            }
                        },
                    )))
                };
                let body = bind_next(&method.body, next_for_body);
                crate::bytecode::call_value(body, effective_args, engine)
            },
        );
    }

    Ok(chain)
}

/// Get the class ref for a Value (used by GF dispatch).
pub fn value_class_ref(v: &Value, engine: &dyn EvalEngine) -> Result<ClassRef, EvalError> {
    crate::zos::class::value_class_ref(v, engine)
}
