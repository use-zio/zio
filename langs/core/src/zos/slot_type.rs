//! ADR-093 L1: the `defclass :type` slot hook.
//!
//! The declared slot type is resolved ONCE, at the definition site
//! (lexical resolve, ADR-093 §2):
//!
//! * a leaf keeps its NAME symbol — judgment resolves leaf names through
//!   the environment at check time, so a `deftype` or a user class
//!   defined after the class, and a redefined class, still judge
//!   correctly by their committed revision;
//! * every `Where` predicate position of a combinator form is evaluated
//!   ONCE, in the definition environment, into a callable. That is the
//!   definition-site capture: a module-private alias the predicate reads
//!   must not be re-bound at the write site.
//!
//! At check time the stored spec's leaves are re-resolved through the
//! slot's definition environment (`effective_spec`): a leaf the
//! definition site bound (a module-private `deftype` descriptor or
//! class) judges as THAT binding, so a same-name re-binding at the write
//! site cannot replace it.
//!
//! The resolved spec is judged by the shared `type_matches` kernel
//! (`builtins::types`) on construction, class-shared seeding and every
//! slot write. A refusal is the `type-error` family (ADR-093 决定 7,
//! the same family as `check-type`), never a silent acceptance.

use std::collections::VecDeque;

use crate::gc::Gc;
use crate::value::Value;
use crate::zos::object::ObjectFlags;

use crate::error::EvalError;

/// Same nesting ceiling the judgment kernel enforces.
const MAX_DEPTH: u32 = 64;

/// Resolve a declared `:type` value — a leaf name (symbol/keyword) or a
/// combinator form — into the judgment spec stored on the slot. The
/// `Where` predicate positions are evaluated here, in the definition
/// environment (definition-site capture).
pub fn resolve(
    form: &Value,
    env: &Gc<crate::env::Env>,
    engine: &dyn crate::context::EvalEngine,
) -> Result<Value, EvalError> {
    walk(form, env, engine, Walk::Capture, 0, &mut VecDeque::new())
}

/// The two entry points share ONE traversal: both walk the same type
/// positions of the same type-form shape.
#[derive(Clone, Copy, PartialEq)]
enum Walk {
    /// Definition-site capture: evaluate `Where` predicate positions
    /// into callables; keep every leaf name.
    Capture,
    /// Check-time leaf resolution: bind definition-site leaves; the
    /// `Where` predicates are already captured callables.
    Resolve,
    /// The VM-face capture: each `Where` predicate position consumes
    /// the next COMPILED zero-arg factory (in walk order — the same
    /// order [`extract_predicates`] collected the forms) and calls it
    /// once to materialize the predicate callable. A `let`-local a
    /// predicate reads is a compiled register, not an `Env` binding, so
    /// the raw form cannot be re-evaluated at the handler. The factory
    /// call only closes the predicate; the predicate itself never runs.
    Materialize,
}

fn walk(
    form: &Value,
    env: &Gc<crate::env::Env>,
    engine: &dyn crate::context::EvalEngine,
    mode: Walk,
    depth: u32,
    factories: &mut VecDeque<Value>,
) -> Result<Value, EvalError> {
    if depth > MAX_DEPTH {
        return Err(EvalError::type_check_error(
            "a type form within the nesting ceiling",
            format!("type nesting deeper than {MAX_DEPTH}"),
        ));
    }
    match form {
        // A first-class descriptor (or sub-descriptor object) judges as
        // itself.
        Value::Object(_) => Ok(form.clone()),
        Value::Symbol(_) => walk_leaf(form, env, mode),
        Value::Keyword(_) => match mode {
            // `:type :Name` — normalize the keyword leaf to its name.
            Walk::Capture | Walk::Materialize => Ok(Value::Symbol(
                match form {
                    Value::Keyword(k) => k.trim_start_matches(':').to_string(),
                    _ => unreachable!("matched above"),
                }
                .into(),
            )),
            Walk::Resolve => walk_leaf(
                &Value::Symbol(
                    match form {
                        Value::Keyword(k) => k.trim_start_matches(':').to_string(),
                        _ => unreachable!("matched above"),
                    }
                    .into(),
                ),
                env,
                mode,
            ),
        },
        Value::List(lp) if lp.tail.is_none() => {
            let items = &lp.items;
            let Some(Value::Symbol(head)) = items.front() else {
                return match mode {
                    Walk::Capture | Walk::Materialize => Err(EvalError::type_check_error(
                        "a type form headed by a combinator name",
                        format!("{form}"),
                    )),
                    Walk::Resolve => Ok(form.clone()),
                };
            };
            let mut walked = Vec::with_capacity(items.len());
            for (index, item) in items.iter().enumerate() {
                // The head names the combinator — never a type.
                if index == 0 {
                    walked.push(item.clone());
                    continue;
                }
                // The `Where` predicate position: captured ONCE here —
                // evaluated in the definition environment (AST/meta) or
                // materialized from its compiled zero-arg factory (VM);
                // at check time it is already a callable and passes
                // through.
                if head == "Where" && index == 2 && mode != Walk::Resolve {
                    walked.push(capture_predicate(item, env, engine, mode, factories)?);
                    continue;
                }
                // Literal positions pass through untouched in both
                // modes: a literal that shares a name with a bound type
                // is never swapped for it.
                if !is_type_position((head).as_str(), index) {
                    walked.push(item.clone());
                    continue;
                }
                // `Fn`'s argument-type list carries a `&key` section
                // whose doublets are (literal key, type).
                if head == "Fn" && index == 1 {
                    walked.push(walk_fn_args(item, env, engine, mode, depth, factories)?);
                    continue;
                }
                walked.push(walk(item, env, engine, mode, depth + 1, factories)?);
            }
            Ok(Value::list(walked))
        }
        // A `MapShape` shape map: its KEYS are literals, its VALUES the
        // declared member types.
        Value::Map(entries) => {
            let mut walked = im::HashMap::new();
            for (key, value) in sorted_map_entries(entries) {
                walked.insert(key, walk(&value, env, engine, mode, depth + 1, factories)?);
            }
            Ok(Value::Map(std::sync::Arc::new(walked)))
        }
        other => match mode {
            Walk::Capture | Walk::Materialize => Err(EvalError::type_check_error(
                "a type name or type form",
                format!("{other}"),
            )),
            Walk::Resolve => Ok(other.clone()),
        },
    }
}

/// Which positions of a `(Head …)` form are TYPE positions. Literal
/// positions — every `OneOf` member, `Fn`'s trailing effects clause,
/// `Where`'s (already captured) predicate — are excluded; `Fn`'s
/// argument list is walked by [`walk_fn_args`].
fn is_type_position(head: &str, index: usize) -> bool {
    match head {
        // (OneOf lit …): every member is a literal VALUE.
        "OneOf" => false,
        // (Fn (ArgTypes…) RetType :effects (E…)): the two signature
        // positions are types; the effects clause is constants.
        "Fn" => matches!(index, 1 | 2),
        // (Where base pred): the base is the only type position; the
        // predicate is handled by the capture arm above.
        "Where" => index == 1,
        _ => true,
    }
}

fn is_key_marker(value: &Value) -> bool {
    match value {
        Value::Symbol(s) => s == "&key",
        Value::Keyword(k) => k == "&key" || k == "key",
        _ => false,
    }
}

/// Walk `Fn`'s argument-type list: positional items are types; a `&key`
/// section's members are `(literal key, type)` doublets — only the
/// second item of each doublet is a type.
fn walk_fn_args(
    item: &Value,
    env: &Gc<crate::env::Env>,
    engine: &dyn crate::context::EvalEngine,
    mode: Walk,
    depth: u32,
    factories: &mut VecDeque<Value>,
) -> Result<Value, EvalError> {
    let Value::List(args_lp) = item else {
        return walk(item, env, engine, mode, depth + 1, factories);
    };
    let args = &args_lp.items;
    let mut walked = Vec::with_capacity(args.len());
    for arg in args.iter() {
        match arg {
            Value::List(sec_lp)
                if sec_lp.tail.is_none() && sec_lp.items.front().is_some_and(is_key_marker) =>
            {
                let section = &sec_lp.items;
                let mut walked_section = Vec::with_capacity(section.len());
                for (index, entry) in section.iter().enumerate() {
                    if index == 0 {
                        // The `&key` marker itself.
                        walked_section.push(entry.clone());
                    } else if let Value::List(dbl_lp) = entry
                        && dbl_lp.items.len() == 2
                    {
                        let doublet = &dbl_lp.items;
                        // (literal key, type): only the second is a type.
                        let walked_type =
                            walk(&doublet[1], env, engine, mode, depth + 1, factories)?;
                        walked_section.push(Value::list(vec![doublet[0].clone(), walked_type]));
                    } else {
                        walked_section.push(entry.clone());
                    }
                }
                walked.push(Value::list(walked_section));
            }
            other => walked.push(walk(other, env, engine, mode, depth + 1, factories)?),
        }
    }
    Ok(Value::list(walked))
}

fn walk_leaf(spec: &Value, env: &Gc<crate::env::Env>, mode: Walk) -> Result<Value, EvalError> {
    match mode {
        // Capture keeps the leaf NAME: judgment resolves leaf names
        // through the environment at check time, so a `deftype` or user
        // class defined after the class still judges correctly.
        Walk::Capture | Walk::Materialize => Ok(spec.clone()),
        // Check time: a leaf the DEFINITION site bound (module-private
        // `deftype` descriptor or class object) judges as THAT binding,
        // so a same-name re-binding at the write site cannot replace
        // it. An unbound leaf keeps its name — a forward reference or
        // builtin leaf — and `type_matches` resolves it through the
        // engine environment.
        Walk::Resolve => {
            let Value::Symbol(name) = spec else {
                return Ok(spec.clone());
            };
            match env.get(name) {
                Some(bound) if is_judgment_binding(&bound) => Ok(bound),
                _ => Ok(spec.clone()),
            }
        }
    }
}

/// The VM-face resolve: the `Where` predicate forms were compiled by
/// the class compiler into zero-arg factories under the DEFINING scope
/// (a `let`-local a predicate reads is a compiled register, not an
/// `Env` binding, so the raw form cannot be re-evaluated at the class
/// handler). Each `Where` predicate position consumes the next factory
/// IN WALK ORDER — the same position-aware order
/// [`extract_predicates`] collected the forms in — and CALLS it once to
/// materialize the predicate callable. The factory call only closes
/// the predicate; the predicate itself never runs here.
pub fn resolve_with_predicates(
    form: &Value,
    env: &Gc<crate::env::Env>,
    engine: &dyn crate::context::EvalEngine,
    factories: &mut VecDeque<Value>,
) -> Result<Value, EvalError> {
    walk(form, env, engine, Walk::Materialize, 0, factories)
}

/// The compiler-side seam of the same traversal: walk a
/// slot-definition datum and return every `Where` predicate FORM in
/// walk order — the order [`resolve_with_predicates`] consumes them.
/// The compiler wraps each returned form into a zero-arg factory
/// compiled under the defining scope.
pub fn extract_predicates(slots: &Value) -> Vec<Value> {
    let mut out = Vec::new();
    let slot_list = match slots {
        Value::List(lp) => lp.items.iter().cloned().collect::<Vec<_>>(),
        Value::Vector(l) => l.iter().cloned().collect::<Vec<_>>(),
        _ => return out,
    };
    for slot in slot_list {
        let items = match &slot {
            Value::List(lp) => lp.items.iter().cloned().collect::<Vec<_>>(),
            Value::Vector(l) => l.iter().cloned().collect::<Vec<_>>(),
            _ => continue,
        };
        // The same option scan `parse_slot_definitions` runs: `:type`
        // consumes its value, every other item steps one.
        let mut i = 1;
        while i < items.len() {
            let option = match &items[i] {
                Value::Keyword(k) | Value::Symbol(k) => Some(k.trim_start_matches(':')),
                _ => None,
            };
            match option {
                Some("type") if i + 1 < items.len() => {
                    collect_predicates(&items[i + 1], &mut out);
                    i += 2;
                }
                _ => i += 1,
            }
        }
    }
    out
}

/// Collect the `Where` predicate FORMS of one type form, in walk order:
/// only the predicate position of a `Where`, reached through the same
/// type positions [`walk`] recurses into — never an `OneOf` literal, a
/// `Fn` effects clause, or a `&key` literal key.
fn collect_predicates(form: &Value, out: &mut Vec<Value>) {
    match form {
        Value::List(lp) if lp.tail.is_none() => {
            let items = &lp.items;
            let Some(Value::Symbol(head)) = items.front() else {
                return;
            };
            for (index, item) in items.iter().enumerate() {
                if index == 0 {
                    continue;
                }
                if head == "Where" && index == 2 {
                    if matches!(item, Value::List(lp) if lp.tail.is_none()) {
                        out.push(item.clone());
                    }
                    continue;
                }
                if !is_type_position((head).as_str(), index) {
                    continue;
                }
                if head == "Fn" && index == 1 {
                    collect_fn_args(item, out);
                    continue;
                }
                collect_predicates(item, out);
            }
        }
        Value::Map(entries) => {
            for (_, value) in sorted_map_entries(entries) {
                collect_predicates(&value, out);
            }
        }
        _ => {}
    }
}

fn collect_fn_args(item: &Value, out: &mut Vec<Value>) {
    let Value::List(args_lp) = item else {
        return collect_predicates(item, out);
    };
    let args = &args_lp.items;
    for arg in args.iter() {
        match arg {
            Value::List(sec_lp)
                if sec_lp.tail.is_none() && sec_lp.items.front().is_some_and(is_key_marker) =>
            {
                let section = &sec_lp.items;
                for entry in section.iter().skip(1) {
                    if let Value::List(dbl_lp) = entry
                        && dbl_lp.items.len() == 2
                    {
                        let doublet = &dbl_lp.items;
                        collect_predicates(&doublet[1], out);
                    }
                }
            }
            other => collect_predicates(other, out),
        }
    }
}

/// MapShape members in ONE deterministic order: the walker consumes
/// predicate positions in this order on every face, so a shape map
/// with several `Where` members keeps its factories aligned. `im`'s
/// iteration order is neither stable across instances nor across
/// faces.
fn sorted_map_entries(entries: &im::HashMap<Value, Value>) -> Vec<(Value, Value)> {
    let mut pairs: Vec<(Value, Value)> = entries
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    pairs.sort_by_cached_key(|(key, _)| {
        crate::vm::frontend::canonical_key(key)
            .unwrap_or_else(|_| format!("unorderable:{}", key.value_type()))
    });
    pairs
}

/// The spec a judgment actually uses: leaves resolved through the
/// definition environment (see [`walk_leaf`]).
fn effective_spec(
    slot: &crate::zos::object::SlotDefinition,
    engine: &dyn crate::context::EvalEngine,
) -> Result<Value, EvalError> {
    let Some(spec) = slot.type_spec.as_ref() else {
        return Ok(Value::Nil);
    };
    let Some(env) = slot.type_env.as_ref() else {
        return Ok(spec.clone());
    };
    walk(spec, env, engine, Walk::Resolve, 0, &mut VecDeque::new())
}

/// The definition-site capture of a `Where` predicate: a callable passes
/// through; a predicate FORM is either evaluated exactly once, HERE, in
/// the definition environment (AST/meta), or materialized by calling
/// its compiled zero-arg factory (VM — see [`resolve_with_predicates`]).
fn capture_predicate(
    item: &Value,
    env: &Gc<crate::env::Env>,
    engine: &dyn crate::context::EvalEngine,
    mode: Walk,
    factories: &mut VecDeque<Value>,
) -> Result<Value, EvalError> {
    match item {
        Value::Function(_) | Value::NativeFunction(_) => Ok(item.clone()),
        Value::List(lp) if lp.tail.is_none() => match mode {
            Walk::Capture => {
                let sexp = crate::macros::value_to_sexp(item)?;
                let result = engine.eval_expr(&sexp, env, false)?;
                crate::mvalues::clear();
                drive_tail(result, engine)
            }
            Walk::Materialize => {
                // Strict Lisp-2: only a callable VALUE (`#'p`) or a
                // predicate FORM is a predicate — a bare symbol `p` is
                // refused exactly as the evaluated faces refuse it.
                let factory = factories.pop_front().ok_or_else(|| {
                    EvalError::invalid_form(
                        "a compiled Where predicate factory is missing for a predicate form",
                    )
                })?;
                drive_tail(crate::eval::apply(factory, Vec::new(), engine)?, engine)
            }
            // Unreachable from [`walk`]; a resolved spec's predicate is
            // already a captured callable.
            Walk::Resolve => Ok(item.clone()),
        },
        other => Err(EvalError::type_check_error(
            "a callable Where predicate or predicate form",
            format!("{other}"),
        )),
    }
}

/// Drive an application to its value — the tail loop the capture
/// evaluation and the factory materialization share.
fn drive_tail(
    mut result: crate::special::TailResult,
    engine: &dyn crate::context::EvalEngine,
) -> Result<Value, EvalError> {
    loop {
        match result {
            crate::special::TailResult::Value(value) => return Ok(value),
            crate::special::TailResult::TailCall(function, args) => {
                result = crate::eval::apply(function, args, engine)?;
                crate::mvalues::clear();
            }
            crate::special::TailResult::Recur(_) => {
                return Err(EvalError::recur_without_loop());
            }
        }
    }
}

fn is_judgment_binding(value: &Value) -> bool {
    if crate::builtins::types::is_descriptor(value) {
        return true;
    }
    matches!(
        value,
        Value::Object(cell) if cell
            .inner()
            .header()
            .flags
            .contains(ObjectFlags::CLASS_OBJECT)
    )
}

/// Judge a slot write (construction, class-shared seeding or
/// `set-slot!`/named writer) against the slot's resolved declared type.
///
/// The `Where` predicate runs Zio code, so callers must hold NO RefCell
/// storage borrow across this call — a predicate may re-enter the slot
/// protocol on the same instance or class.
pub fn check_slot(
    slot: &crate::zos::object::SlotDefinition,
    class: &str,
    value: &Value,
    engine: &dyn crate::context::EvalEngine,
) -> Result<(), EvalError> {
    if slot.type_spec.is_none() {
        return Ok(());
    }
    let spec = effective_spec(slot, engine)?;
    if crate::builtins::types::type_matches(&spec, value, engine)? {
        return Ok(());
    }
    Err(EvalError::type_check_error(
        format!(
            "a value of declared type {} for slot '{}' of class {}",
            crate::builtins::types::render_descriptor(&spec),
            slot.name,
            class
        ),
        crate::zos::class::value_class_name(value),
    ))
}
