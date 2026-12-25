//! Stack, binding, condition, and module/metadata bytecode instruction executors.

use super::*;

/// Operand-stack, binding and control-flow ops: constants, locals,
/// globals, jumps, closure materialization, collection builders. Never
/// switches frames: every arm falls through to `Outcome::Continue`.
pub(super) fn exec_stack_ops<'a>(
    state: &mut RunState<'a>,
    instr: &Instruction,
    engine: &dyn EvalEngine,
) -> Result<Outcome<'a>, EvalError> {
    match instr {
        Instruction::Const(i) => {
            let val = match state.module.constants.get(*i) {
                Some(Constant::Integer(n)) => Value::Integer(*n),
                Some(Constant::Boolean(b)) => Value::Boolean(*b),
                Some(Constant::Nil) => Value::Nil,
                Some(Constant::FloatBits(bits)) => Value::Float(f64::from_bits(*bits)),
                Some(Constant::Char(c)) => Value::Char(*c),
                _ => indexed_constant(&state.module.constants, *i, Some(&state.env))?,
            };
            state.stack.push(val);
        }
        Instruction::Pop => {
            pop_stack(&mut state.stack)?;
        }
        Instruction::Dup => state.stack.push(
            state
                .stack
                .last()
                .cloned()
                .ok_or_else(|| EvalError::custom("dup on empty stack"))?,
        ),
        Instruction::Local(i) | Instruction::Capture(i) => {
            state.stack.push(
                state
                    .locals
                    .get(*i)
                    .ok_or_else(|| EvalError::custom("local index out of range"))?
                    .read(engine)?,
            );
        }
        Instruction::Store(i) => {
            let value = state
                .stack
                .last()
                .cloned()
                .ok_or_else(|| EvalError::custom("store on empty stack"))?;
            state
                .locals
                .get_mut(*i)
                .ok_or_else(|| EvalError::custom("local index out of range"))?
                .write(value);
        }
        Instruction::StoreCapture(i) | Instruction::SetLocal(i) => {
            let value = state
                .stack
                .last()
                .cloned()
                .ok_or_else(|| EvalError::custom("store on empty stack"))?;
            state
                .locals
                .get_mut(*i)
                .ok_or_else(|| EvalError::custom("local index out of range"))?
                .assign_capture(value, engine)?;
        }
        Instruction::Bind(i) => {
            let value = pop_stack(&mut state.stack)?;
            *state
                .locals
                .get_mut(*i)
                .ok_or_else(|| EvalError::custom("local index out of range"))? =
                LocalSlot::Inline(BindingCell::Bound(value));
        }
        // ADR-087 定义处卫生: a marker spelling is never a bindable
        // public name — an extracted expansion fed through user eval
        // must hit the typed capture-conflict refusal, never a silent
        // shadow of a private binding.
        Instruction::Declare(boxed) if crate::hygiene::is_defsite_spelling(&boxed.1) => {
            let (i, name, fallback) = &**boxed;
            let _ = (i, fallback);
            return Err(crate::hygiene::defsite_capture_conflict(name));
        }
        Instruction::SetGlobal(name) if crate::hygiene::is_defsite_spelling(name) => {
            return Err(crate::hygiene::defsite_capture_conflict(name));
        }
        Instruction::Define(name) if crate::hygiene::is_defsite_spelling(name) => {
            return Err(crate::hygiene::defsite_capture_conflict(name));
        }
        Instruction::DefineFn(name) if crate::hygiene::is_defsite_spelling(name) => {
            return Err(crate::hygiene::defsite_capture_conflict(name));
        }
        Instruction::Declare(boxed) => {
            let (i, name, fallback) = &**boxed;
            let definition_site = if fallback.is_none() {
                instruction_source_span(
                    &state.module,
                    state.fn_index,
                    state.fault_pc,
                    state.source_id,
                )
            } else {
                None
            };
            let fallback = match fallback {
                Some(BindingSource::Local(index) | BindingSource::Capture(index)) => {
                    if index == i {
                        return Err(EvalError::invalid_form(
                            "declaration cannot fall back to itself",
                        ));
                    }
                    Some(BindingFallback::Cell(
                        state
                            .locals
                            .get_mut(*index)
                            .ok_or_else(|| {
                                EvalError::invalid_form("declaration fallback index out of range")
                            })?
                            .capture(),
                    ))
                }
                Some(BindingSource::Global(name)) => {
                    Some(BindingFallback::Global(name.clone(), state.env.clone()))
                }
                None => None,
            };
            *state
                .locals
                .get_mut(*i)
                .ok_or_else(|| EvalError::invalid_form("declaration index out of range"))? =
                LocalSlot::Inline(BindingCell::Unbound {
                    name: name.clone(),
                    fallback,
                    definition_site,
                });
        }
        Instruction::Global(slot_index) => {
            let slot = state
                .module
                .slots
                .get(*slot_index as usize)
                .ok_or_else(|| EvalError::custom("global slot index out of range"))?;
            state.stack.push(slot.resolve(&state.env, engine)?);
        }
        Instruction::SetGlobal(name) => {
            let value = state
                .stack
                .last()
                .cloned()
                .ok_or_else(|| EvalError::custom("set-global on empty stack"))?;
            set_global(engine, name, value, &state.env)?;
        }
        Instruction::DefineBegin(name) => {
            let definition_site = instruction_source_span(
                &state.module,
                state.fn_index,
                state.fault_pc,
                state.source_id,
            );
            state
                .env
                .begin_definition((**name).clone(), definition_site)?;
        }
        Instruction::DefineBeginLocal(boxed) => {
            let (index, name) = &**boxed;
            let definition_site = instruction_source_span(
                &state.module,
                state.fn_index,
                state.fault_pc,
                state.source_id,
            );
            state
                .locals
                .get_mut(*index)
                .ok_or_else(|| EvalError::invalid_form("local definition index out of range"))?
                .begin_definition(name.clone(), definition_site);
        }
        Instruction::DefineIfUnboundBegin(boxed) => {
            let (name, target) = &**boxed;
            let current = match state.env.get_checked(name)? {
                Some(value) => Some(value),
                None if !state.env.in_module_scope() => engine.env().get_checked(name)?,
                None => None,
            };
            if let Some(value) = current {
                state.stack.push(value);
                state.pc = *target;
            } else {
                let definition_site = instruction_source_span(
                    &state.module,
                    state.fn_index,
                    state.fault_pc,
                    state.source_id,
                );
                state.env.begin_definition(name.clone(), definition_site)?;
            }
        }
        Instruction::Define(name) => {
            let value = state
                .stack
                .last()
                .cloned()
                .ok_or_else(|| EvalError::custom("define on empty stack"))?;
            // R-MOD-13 遮蔽登记: the unified user-definition gate —
            // defparameter/defconstant reach the VM without a
            // define-begin, so the check rides the Define instruction
            // itself, before the install.
            state.env.check_definition_shadow(name)?;
            state.env.set((**name).clone(), value);
            state.env.set_doc(name, None);
        }
        Instruction::DefineFn(name) => {
            let value = state
                .stack
                .last()
                .cloned()
                .ok_or_else(|| EvalError::custom("define-fn on empty stack"))?;
            if !value.is_callable() {
                return Err(EvalError::type_error("callable", value.value_type()));
            }
            // R-MOD-13 遮蔽登记: the unified user-definition gate — a
            // module top-level defun / (def #'f ...) over an unshadowed import is
            // refused before the function slot installs.
            state.env.check_definition_shadow(name)?;
            state.env.set_fn((**name).clone(), value);
        }
        Instruction::DefineIfUnbound(name) => {
            let value = pop_stack(&mut state.stack)?;
            if state.env.is_pending_owned(&name) {
                state.env.set((**name).clone(), value.clone());
                state.stack.push(value);
            } else {
                let current = match state.env.get_checked(&name)? {
                    Some(value) => Some(value),
                    None if !state.env.in_module_scope() => engine.env().get_checked(&name)?,
                    None => None,
                };
                match current {
                    Some(existing) => state.stack.push(existing),
                    None => {
                        state.env.set((**name).clone(), value.clone());
                        state.stack.push(value);
                    }
                }
            }
        }
        Instruction::DefineConstant(boxed) => {
            let (name, doc) = &**boxed;
            // R-EVAL-10: the compiled face's defconstant — an unbound
            // name binds (and only then attaches its doc), a same-value
            // redefinition is idempotent (the current value stays and is
            // pushed — the doc is NOT overwritten), and a different
            // value is the same typed invalid-form rejection as the AST
            // face. The initializer has already evaluated.
            let value = pop_stack(&mut state.stack)?;
            let existing = match state.env.get_checked(name)? {
                Some(value) => Some(value),
                None if !state.env.in_module_scope() => engine.env().get_checked(name)?,
                None => None,
            };
            match existing {
                Some(current) => {
                    if current != value {
                        return Err(EvalError::invalid_form(format!(
                            "defconstant {name} already bound to a different value"
                        )));
                    }
                    state.stack.push(current);
                }
                None => {
                    state.env.set(name.clone(), value.clone());
                    if let Some(index) = doc {
                        let doc = state.module.docs[*index].clone();
                        state.env.set_doc(name, Some(doc));
                    }
                    state.stack.push(value);
                }
            }
        }
        Instruction::DefineConstantLocal(boxed) => {
            let (slot, name) = &**boxed;
            // R-EVAL-10 in a lexical scope: the slot was reserved with a
            // fallback to the outer binding, so an unbound cell's
            // fallback IS the chain-wide existing value. Equal keeps the
            // current binding (the slot is NOT overwritten, preserving
            // outer identity), different is the typed rejection, unbound
            // binds into the slot.
            let value = pop_stack(&mut state.stack)?;
            let local = state
                .locals
                .get_mut(*slot)
                .ok_or_else(|| EvalError::invalid_form("local definition index out of range"))?;
            let existing = match local {
                LocalSlot::Inline(cell) => constant_existing(cell, name, engine)?,
                LocalSlot::Shared(cell) => constant_existing(&cell.borrow(), name, engine)?,
            };
            match existing {
                Some(current) => {
                    if current != value {
                        return Err(EvalError::invalid_form(format!(
                            "defconstant {name} already bound to a different value"
                        )));
                    }
                    state.stack.push(current);
                }
                None => {
                    match local {
                        LocalSlot::Inline(cell) => *cell = BindingCell::Bound(value.clone()),
                        LocalSlot::Shared(cell) => {
                            *cell.borrow_mut() = BindingCell::Bound(value.clone())
                        }
                    }
                    state.stack.push(value);
                }
            }
        }
        Instruction::HeadNotCallable => {
            // ADR-087 D1: the compound call head is refused at its own
            // position — before the head expression and any argument
            // evaluate — matching the AST and meta faces, including on
            // unreachable branches and inside try.
            return Err(EvalError::invalid_form(crate::eval::COMPOUND_HEAD_MSG));
        }
        Instruction::GlobalFn(slot_index) => {
            let slot = state
                .module
                .slots
                .get(*slot_index as usize)
                .ok_or_else(|| EvalError::custom("global slot index out of range"))?;
            state.stack.push(slot.resolve(&state.env, engine)?);
        }
        Instruction::GlobalCall(slot_index) => {
            // ADR-072 strict call head: same slot mechanism as GlobalFn;
            // the slot's Call namespace resolves strictly (see
            // resolve_slot_target).
            let slot = state
                .module
                .slots
                .get(*slot_index as usize)
                .ok_or_else(|| EvalError::custom("global slot index out of range"))?;
            state.stack.push(slot.resolve(&state.env, engine)?);
        }
        Instruction::HeadNotFunction(name) => {
            // Legacy strict-head artifact: preserve its typed rejection.
            return Err(EvalError::head_value_hint((**name).clone()));
        }
        Instruction::HeadNotFunctionBinding(boxed) => {
            let (source, name) = &**boxed;
            // The lexical slot may be pending (ADR-062) before it becomes a
            // non-callable value (ADR-072). Read it first so all faces report
            // UninitializedBinding during that interval.
            match source {
                BindingSource::Local(index) | BindingSource::Capture(index) => {
                    state
                        .locals
                        .get(*index)
                        .ok_or_else(|| EvalError::invalid_form("head binding index out of range"))?
                        .read(engine)?;
                }
                BindingSource::Global(name) => {
                    lookup_global(engine, name, &state.env)?;
                }
            }
            return Err(EvalError::head_value_hint(name.clone()));
        }
        Instruction::Jump(target) => state.pc = *target,
        Instruction::JumpFalse(target) => {
            crate::mvalues::clear();
            if !crate::value::is_truthy(&pop_stack(&mut state.stack)?) {
                state.pc = *target;
            }
        }
        Instruction::JumpTrue(target) => {
            crate::mvalues::clear();
            if crate::value::is_truthy(&pop_stack(&mut state.stack)?) {
                state.pc = *target;
            }
        }
        Instruction::Closure(index) => {
            let value = make_function_value(&state.module, *index, &mut state.locals, &state.env)?;
            state.stack.push(value);
        }
        Instruction::VectorN(n) => {
            let start = state
                .stack
                .len()
                .checked_sub(*n)
                .ok_or_else(|| EvalError::custom("vector stack underflow"))?;
            let items = state.stack.drain(start..).collect();
            state.stack.push(Value::Vector(Arc::new(items)));
        }
        Instruction::SetN(n) => {
            let start = state
                .stack
                .len()
                .checked_sub(*n)
                .ok_or_else(|| EvalError::custom("set stack underflow"))?;
            let items: Vec<Value> = state.stack.drain(start..).collect();
            state.stack.push(Value::set(items));
        }
        Instruction::MapN(n) => {
            let start = state
                .stack
                .len()
                .checked_sub(2 * *n)
                .ok_or_else(|| EvalError::custom("map stack underflow"))?;
            let mut items = state.stack.drain(start..);
            let mut map = ImHashMap::new();
            while let Some(key) = items.next() {
                map.insert(
                    key,
                    items
                        .next()
                        .ok_or_else(|| EvalError::custom("map stack underflow"))?,
                );
            }
            drop(items);
            state.stack.push(Value::Map(std::sync::Arc::new(map)));
        }
        Instruction::QuasiConj(splice) => {
            let item = pop_stack(&mut state.stack)?;
            let Value::Vector(mut items) = pop_stack(&mut state.stack)? else {
                return Err(EvalError::custom("quasiquote accumulator must be vector"));
            };
            if *splice {
                match item {
                    // ADR-040: the accumulator is the boxed handle;
                    // make_mut clones the shared root (O(1)) when
                    // another value still references it.
                    seq if seq.seq_items().is_some() => {
                        let values = seq.seq_items().unwrap();
                        Arc::make_mut(&mut items).extend(values.iter().cloned())
                    }
                    other => {
                        return Err(EvalError::type_error("sequential", other.value_type()));
                    }
                }
            } else {
                Arc::make_mut(&mut items).push_back(item);
            }
            state.stack.push(Value::Vector(items));
        }
        Instruction::QuasiList => {
            let Value::Vector(items) = pop_stack(&mut state.stack)? else {
                return Err(EvalError::custom("quasiquote accumulator must be vector"));
            };
            state.stack.push(Value::from_spine(items));
        }
        Instruction::QuasiSet => {
            let Value::Vector(items) = pop_stack(&mut state.stack)? else {
                return Err(EvalError::custom("quasiquote accumulator must be vector"));
            };
            state.stack.push(Value::set(items.iter().cloned()));
        }
        // The controller routes by family; this arm only keeps the match
        // exhaustive and turns a routing bug into a loud panic, never into
        // a silently swallowed instruction.
        _ => unreachable!("instruction routed to the wrong family"),
    }
    Ok(Outcome::Continue)
}

/// Condition surface: signalling, restart lookup and invocation, and the
/// `condition?` predicate. Signals and restart requests travel as typed
/// errors; the unwind loop in `run_loop` performs the actual dispatch and
/// transfer against the dynamic chain this family only reads.
pub(super) fn exec_condition<'a>(
    state: &mut RunState<'a>,
    instr: &Instruction,
    _engine: &dyn EvalEngine,
) -> Result<Outcome<'a>, EvalError> {
    match instr {
        Instruction::Signal(n) => {
            if state.stack.len() < *n + 1 {
                return Err(EvalError::custom("signal stack underflow"));
            }
            let start = state.stack.len() - (*n + 1);
            let mut values = state.stack.drain(start..);
            let name_value = values
                .next()
                .ok_or_else(|| EvalError::custom("signal missing name"))?;
            let payload: Vector<Value> = values.collect();
            let name = symbol_operand(&name_value)?;
            let span = span_at(&state.module, state.fn_index, state.pc - 1, state.source_id);
            let condition = Value::Condition(Gc::new(Condition::new(name, payload, span)));
            return Err(EvalError::condition(condition));
        }
        Instruction::InvokeRestart(n) => {
            if state.stack.len() < *n + 1 {
                return Err(EvalError::custom("invoke-restart stack underflow"));
            }
            let start = state.stack.len() - (*n + 1);
            let mut values = state.stack.drain(start..);
            let name_value = values
                .next()
                .ok_or_else(|| EvalError::custom("invoke-restart missing name"))?;
            let args: Vector<Value> = values.collect();
            let name = symbol_operand(&name_value)?;
            let found = state.dyn_frames.frames.borrow().iter().any(|frame| {
                matches!(
                    frame,
                    DynFrame::RestartCase { clauses, .. }
                        if clauses.iter().any(|(n, _, _)| n == &name)
                )
            });
            if !found {
                return Err(EvalError::custom(format!("no restart named '{name}'")));
            }
            return Err(EvalError::restart_requested(name, args));
        }
        Instruction::FindRestart => {
            let name_value = pop_stack(&mut state.stack)?;
            let name = symbol_operand(&name_value)?;
            let found = state.dyn_frames.frames.borrow().iter().any(|frame| {
                matches!(
                    frame,
                    DynFrame::RestartCase { clauses, .. }
                        if clauses.iter().any(|(n, _, _)| n == &name)
                )
            });
            if !found {
                state.stack.push(Value::Nil);
            } else {
                let captured = name;
                // `chain`, not `state`: the loop state is `RunState`
                // now, and the Weak must not shadow it.
                let chain = Rc::downgrade(&state.dyn_frames);
                state
                    .stack
                    .push(Value::NativeFunction(Arc::new(NativeFn::new(
                        format!("restart:{captured}"),
                        move |args, engine| {
                            let active = chain.upgrade().filter(|chain| {
                                VM_DYN_FRAMES.with(|slot| {
                                    slot.borrow().as_ref().is_some_and(|(identity, current)| {
                                        *identity == engine_identity(engine)
                                            && Rc::ptr_eq(current, chain)
                                    })
                                })
                            });
                            let found = active.as_ref().is_some_and(|chain| {
                                chain.frames.borrow().iter().any(|frame| {
                                    matches!(frame, DynFrame::RestartCase { clauses, .. }
                                if clauses.iter().any(|(name, _, _)| name == &captured))
                                })
                            });
                            if !found {
                                return Err(EvalError::custom(format!(
                                    "no restart named '{captured}'"
                                )));
                            }
                            Err(EvalError::restart_requested(
                                &captured,
                                args.iter().cloned().collect(),
                            ))
                        },
                    ))));
            }
        }
        Instruction::ConditionQ => {
            let value = pop_stack(&mut state.stack)?;
            state
                .stack
                .push(Value::Boolean(matches!(value, Value::Condition(_))));
        }
        // See exec_stack_ops: the controller routes by family.
        _ => unreachable!("instruction routed to the wrong family"),
    }
    Ok(Outcome::Continue)
}

/// Module and meta-level installation ops: metadata dispatch, macro and
/// macro-rules installation, module/method/class definition. All run on
/// the frame's lexical env and return their value to the operand stack.
pub(super) fn exec_module_meta<'a>(
    state: &mut RunState<'a>,
    instr: &Instruction,
    engine: &dyn EvalEngine,
) -> Result<Outcome<'a>, EvalError> {
    match instr {
        Instruction::Metadata(op) => {
            let payload = pop_stack(&mut state.stack)?;
            state
                .stack
                .push(handle_metadata(engine, &state.env, op, payload)?);
        }
        Instruction::Macro(name) => {
            let value = pop_stack(&mut state.stack)?;
            state
                .stack
                .push(install_macro_function((**name).clone(), value, &state.env)?);
        }
        Instruction::MacroRules(name) => {
            let rules = pop_stack(&mut state.stack)?;
            install_rules(
                &[Value::Symbol(((**name).clone()).into()), rules],
                state.env.clone(),
            )?;
            state.stack.push(
                state
                    .env
                    .get_fn(name)
                    .ok_or_else(|| EvalError::custom("installed macro missing"))?,
            );
        }
        Instruction::Module => {
            let payload = pop_stack(&mut state.stack)?;
            let name = pop_stack(&mut state.stack)?;
            let body = pop_stack(&mut state.stack)?;
            state
                .stack
                .push(install_module(name, payload, body, engine, None)?);
        }
        Instruction::Method => {
            let metadata = pop_stack(&mut state.stack)?;
            let body = pop_stack(&mut state.stack)?;
            state
                .stack
                .push(install_method(metadata, body, &state.env, None)?);
        }
        Instruction::DocumentationName(name) => {
            state
                .stack
                .push(crate::special::doc_forms::documentation_for_name(
                    name, &state.env, engine,
                ));
        }
        Instruction::DocumentationValue => {
            let target = pop_stack(&mut state.stack)?;
            state
                .stack
                .push(crate::special::doc_forms::documentation_for_value(
                    &target, &state.env, engine,
                ));
        }
        Instruction::SetDocumentationName(name) => {
            let doc_val = pop_stack(&mut state.stack)?;
            let result =
                crate::special::doc_forms::set_by_name(name, &doc_val, &state.env, engine)?;
            state.stack.push(result);
        }
        Instruction::SetDocumentationValue => {
            let doc_val = pop_stack(&mut state.stack)?;
            let target = pop_stack(&mut state.stack)?;
            let result =
                crate::special::doc_forms::set_on_value(&target, &doc_val, &state.env, engine)?;
            state.stack.push(result);
        }
        Instruction::AttachBindingDoc(boxed) => {
            let (name, idx) = &**boxed;
            let doc = state.module.docs[*idx].clone();
            state.env.set_doc(name, Some(doc));
        }
        Instruction::AttachValueDoc(idx) => {
            let doc = state.module.docs[*idx].clone();
            let target = state
                .stack
                .last()
                .ok_or_else(|| EvalError::custom("attach-value-doc on empty stack"))?;
            crate::doc::set_value_documentation(target, Some(doc));
        }
        Instruction::AttachNameDoc(boxed) => {
            let (name, idx) = &**boxed;
            let doc = state.module.docs[*idx].clone();
            if let Some(value) = state
                .env
                .get_fn(name)
                .or_else(|| state.env.get(name))
                .or_else(|| {
                    // ADR-098 决定 3: no engine-root fallback inside a
                    // module scope — the requiring scope's private
                    // bindings stay out.
                    if state.env.in_module_scope() {
                        None
                    } else {
                        engine.env().get_fn(name)
                    }
                })
                .or_else(|| {
                    if state.env.in_module_scope() {
                        None
                    } else {
                        engine.env().get(name)
                    }
                })
            {
                crate::doc::set_value_documentation(&value, Some(doc));
            }
        }
        Instruction::AttachClassDoc(boxed) => {
            let (class_doc, slot_docs) = &**boxed;
            let Some(Value::Object(object)) = state.stack.last() else {
                return Err(EvalError::type_error("class", "non-object"));
            };
            let Some(instance) = object
                .inner()
                .as_any()
                .downcast_ref::<crate::value::ZosInstance>()
            else {
                return Err(EvalError::type_error("class", "object"));
            };
            if let Some(idx) = class_doc {
                *instance.header.class.doc.borrow_mut() = Some(state.module.docs[*idx].clone());
            }
            for (slot_idx, maybe_doc) in slot_docs.iter().enumerate() {
                if let Some(idx) = maybe_doc
                    && let Some(slot) = instance.header.class.slots.get(slot_idx)
                {
                    *slot.doc.borrow_mut() = Some(state.module.docs[*idx].clone());
                }
            }
        }
        Instruction::MethodDoc(idx) => {
            let metadata = pop_stack(&mut state.stack)?;
            let body = pop_stack(&mut state.stack)?;
            let doc = Some(state.module.docs[*idx].clone());
            state
                .stack
                .push(install_method(metadata, body, &state.env, doc)?);
        }
        Instruction::ModuleDoc(idx) => {
            let payload = pop_stack(&mut state.stack)?;
            let name = pop_stack(&mut state.stack)?;
            let body = pop_stack(&mut state.stack)?;
            let doc = Some(state.module.docs[*idx].clone());
            state
                .stack
                .push(install_module(name, payload, body, engine, doc)?);
        }
        Instruction::Class(n) => {
            let forms = metadata_forms(pop_stack(&mut state.stack)?)?;
            let span = instruction_source_span(
                &state.module,
                state.fn_index,
                state.fault_pc,
                state.source_id,
            );
            if *n == 0 {
                state.stack.push(
                    crate::special::zos_forms::do_defclass_at(
                        &forms, &None, span, &state.env, engine, None,
                    )?
                    .into_value(),
                );
            } else if *n == 1 {
                // ADR-068: the transactional redefinition. The compiler
                // pushed the evaluated migration map before the class
                // constant, so the map is under the constant on the stack.
                let migrations_value = pop_stack(&mut state.stack)?;
                let migrations =
                    crate::special::zos_forms::migration_map_from_value(&migrations_value)?;
                state.stack.push(
                    crate::special::zos_forms::do_update_class_with_migrations_at(
                        &forms, migrations, &None, span, &state.env, engine, None,
                    )?
                    .into_value(),
                );
            } else if *n == 2 || *n == 3 {
                // ADR-093 L1, the VM face: the compiler compiled every
                // `Where` predicate form of the slot `:type`s into a
                // zero-arg factory under the DEFINING scope (a
                // `let`-local a predicate reads is a compiled register,
                // not an `Env` binding, so the raw form cannot be
                // re-evaluated here). The factories were pushed BEFORE
                // the constant (before the migration map on the
                // update-class variant): materialize each predicate by
                // calling its factory once — the predicate itself never
                // runs at the capture point.
                let factories_value = pop_stack(&mut state.stack)?;
                let mut factories = predicate_factories(factories_value)?;
                if *n == 2 {
                    state.stack.push(
                        crate::special::zos_forms::do_defclass_at(
                            &forms,
                            &None,
                            span,
                            &state.env,
                            engine,
                            Some(&mut factories),
                        )?
                        .into_value(),
                    );
                } else {
                    let migrations_value = pop_stack(&mut state.stack)?;
                    let migrations =
                        crate::special::zos_forms::migration_map_from_value(&migrations_value)?;
                    state.stack.push(
                        crate::special::zos_forms::do_update_class_with_migrations_at(
                            &forms,
                            migrations,
                            &None,
                            span,
                            &state.env,
                            engine,
                            Some(&mut factories),
                        )?
                        .into_value(),
                    );
                }
            } else {
                return Err(EvalError::invalid_form(
                    "compiled class initializers are not supported",
                ));
            }
        }
        // See exec_stack_ops: the controller routes by family.
        _ => unreachable!("instruction routed to the wrong family"),
    }
    Ok(Outcome::Continue)
}

/// The compiled `Where` predicate factories a class instruction
/// consumes: a vector of zero-arg function values (empty when the
/// declared types carry no predicate form).
pub(super) fn predicate_factories(value: Value) -> Result<VecDeque<Value>, EvalError> {
    match value {
        Value::Vector(items) => Ok(items.iter().cloned().collect()),
        other => Err(EvalError::type_error(
            "vector",
            format!("class predicate factories: {}", other.value_type()),
        )),
    }
}

/// The dispatch loop's fuel block (P-4, PF-2): the per-instruction fuel
/// charge is metered in blocks of this many instructions — one atomic
/// RMW and one `spend` call per block instead of per instruction. The
/// ceiling is still a ceiling: every path charges, refusal still happens
/// (at a block boundary, at most `FUEL_BLOCK - 1` instructions past the
/// per-instruction point), and cancel/deadline are honoured inside the
/// same charge, so their latency is bounded by one block too. The pause
/// poll is NOT block-batched — it stays per-instruction (ADR-032 freeze
/// semantics). Contract revision: docs/plan/history/audit-remediation.md P-4.
pub const FUEL_BLOCK: u64 = 16;
