//! ADR-089 决定 2（轨道 B）：the dynamic Layer surface.
//!
//! `(deflayer Name (SuperLayers...))` declares a first-class layer,
//! `(defmethod gf … :in L …)` hangs a specialized method into L's own
//! table, `(with-layers [L1 L2] body...)` / `(without-layers …)` bracket
//! the dynamic extent of a body with one activation increment each. The
//! read-only observability face (`active-layers` /
//! `explain-dispatch`) is an ordinary builtin pair, not a special
//! form (see `builtins::layer`).
//!
//! The AST face implements the extent here (push/pop through the
//! engine, popped on every exit path by an RAII guard). The compiled
//! face lowers the same increments through the VM dynamic-frame slot;
//! the dispatch read side (`zos::apply` → `GenericFunction::dispatch`)
//! is face-agnostic and sees whichever engine carries the chain.

use crate::context::EvalEngine;
use crate::env::Env;
use crate::error::EvalError;
use crate::gc::Gc;
use crate::sexp::Sexp;
use crate::special::{TailResult, eval_last_body};
use crate::value::Value;
use crate::zos::layer::{LayerFrame, LayerObject};

/// RAII guard popping the innermost layer frame on every exit path —
/// normal return, error propagation, restart transfer alike. The layer
/// extent is exactly the body's dynamic extent.
struct PopLayer<'e>(&'e dyn EvalEngine);

impl Drop for PopLayer<'_> {
    fn drop(&mut self) {
        self.0.pop_layer_frame();
    }
}

/// Drain tail calls inside the protected extent, like the condition
/// forms do: a body whose value is a tail call is executed here, inside
/// the layer scope, before the guard drops.
fn finish_protected(result: TailResult, engine: &dyn EvalEngine) -> Result<TailResult, EvalError> {
    let mut result = result;
    while let TailResult::TailCall(function, args) = result {
        result = crate::eval::apply(function, args, engine)?;
        if matches!(result, TailResult::Recur(_)) {
            return Err(EvalError::custom("unexpected recur"));
        }
    }
    Ok(result)
}

/// `(deflayer Name (SuperLayers...))` — declare a first-class layer and
/// bind it in the value namespace (layers are referenced by name in
/// `with-layers` / `:in`, they are not callable). Super layers resolve
/// at declaration time; a redefinition of the same name mints a fresh
/// layer identity (methods hang on identities, never on names).
pub fn do_deflayer(
    args: &[Sexp],
    _doc: &crate::special::FormDoc,
    env: &Gc<Env>,
    _engine: &dyn EvalEngine,
) -> Result<TailResult, EvalError> {
    if args.is_empty() {
        return Err(EvalError::invalid_form(
            "deflayer requires a name: (deflayer Name (SuperLayers...))",
        ));
    }
    let name = match &args[0] {
        Sexp::Symbol(s, _) => s.clone(),
        other => {
            return Err(EvalError::type_error(
                "symbol",
                format!("layer name: {}", other.kind()),
            ));
        }
    };
    let mut supers = Vec::new();
    if let Some(Sexp::List(items, _) | Sexp::Vector(items, _)) = args.get(1) {
        for item in items {
            let Sexp::Symbol(super_name, _) = item else {
                return Err(EvalError::invalid_form(
                    "deflayer superlayers must be layer names",
                ));
            };
            let value = env
                .get_checked(super_name)?
                .ok_or_else(|| {
                    EvalError::custom(format!("deflayer: no layer named {super_name}"))
                })?;
            supers.push(LayerObject::layer_id(&value)?);
        }
    }
    let id = crate::zos::layer::define_layer(name.clone(), supers);
    let layer = Value::object(Box::new(LayerObject::new(id, name.clone())));
    env.set(name, layer.clone());
    Ok(TailResult::Value(layer))
}

/// Evaluate a `[L1 L2 …]` layer list: every element must evaluate to a
/// layer value. Returns the layer ids in source order (later entries
/// win, 同构于嵌套).
fn eval_layer_list(
    expr: &Sexp,
    env: &Gc<Env>,
    engine: &dyn EvalEngine,
) -> Result<Vec<u32>, EvalError> {
    let value = engine.eval_expr(expr, env, false)?.into_value();
    let items: Vec<Value> = match value {
        Value::Vector(vector) => vector.iter().cloned().collect(),
        Value::Nil => Vec::new(),
        other => {
            return Err(EvalError::type_error("vector", other.value_type()));
        }
    };
    items.iter().map(LayerObject::layer_id).collect()
}

fn eval_in_scope(
    frame: LayerFrame,
    args: &[Sexp],
    env: &Gc<Env>,
    tail: bool,
    engine: &dyn EvalEngine,
) -> Result<TailResult, EvalError> {
    if args.is_empty() {
        return Err(EvalError::invalid_form("layer scope requires a body"));
    }
    engine.push_layer_frame(frame);
    let guard = PopLayer(engine);
    let result = eval_last_body(&args[1..], env, tail, engine)
        .and_then(|result| finish_protected(result, engine));
    drop(guard);
    result
}

/// `(with-layers [L1 L2 …] body...)` — activate the layer set for the
/// dynamic extent of the body. Later entries win (同构于嵌套).
pub fn do_with_layers(
    args: &[Sexp],
    _doc: &crate::special::FormDoc,
    env: &Gc<Env>,
    tail: bool,
    engine: &dyn EvalEngine,
) -> Result<TailResult, EvalError> {
    if args.is_empty() {
        return Err(EvalError::invalid_form(
            "with-layers requires a layer list and a body",
        ));
    }
    let ids = eval_layer_list(&args[0], env, engine)?;
    eval_in_scope(LayerFrame::Activate { ids }, args, env, tail, engine)
}

/// `(without-layers [L1 …] body...)` — mask the named layers out of the
/// inherited chain for the body's extent, or
/// `(without-layers :all body...)` — the barrier frame that masks every
/// layer inherited from outside (layers activated inside still stack on
/// the cleared base).
pub fn do_without_layers(
    args: &[Sexp],
    _doc: &crate::special::FormDoc,
    env: &Gc<Env>,
    tail: bool,
    engine: &dyn EvalEngine,
) -> Result<TailResult, EvalError> {
    if args.is_empty() {
        return Err(EvalError::invalid_form(
            "without-layers requires :all or a layer list, and a body",
        ));
    }
    let frame = match &args[0] {
        Sexp::Keyword(k, _) if k == "all" || k == ":all" => LayerFrame::MaskAll,
        expr => LayerFrame::Mask {
            ids: eval_layer_list(expr, env, engine)?,
        },
    };
    eval_in_scope(frame, args, env, tail, engine)
}

