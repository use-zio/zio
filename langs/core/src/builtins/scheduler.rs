//! 0.4 T2-S2 (ADR-043 decision 7): the scheduler's native surface.
//!
//! `scheduler-new` / `scheduler-spawn!` / `scheduler-run!` /
//! `scheduler-token` / `scheduler-cancel!` / `scheduler-cancelled?` —
//! the minimal contract. Scheduler state lives in a thread-local
//! registry keyed by an integer handle (same-thread discipline,
//! ADR-014); zio types never leak to a host executor and there is no
//! preemption (cooperative `run!` to quiescence).

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use crate::error::EvalError;
use crate::value::Value;
use crate::vm::scheduler::{Fiber, SchedulerState, run_quiescent};

thread_local! {
    static REGISTRY: RefCell<HashMap<u64, Rc<RefCell<SchedulerState>>>> =
        RefCell::new(HashMap::new());
    static NEXT_ID: RefCell<u64> = const { RefCell::new(1) };
}

fn scheduler_handle(value: &Value) -> Result<Rc<RefCell<SchedulerState>>, EvalError> {
    let id = match value {
        Value::Integer(n) if *n > 0 => *n as u64,
        other => {
            return Err(EvalError::type_error(
                "scheduler handle",
                other.value_type(),
            ));
        }
    };
    REGISTRY.with(|reg| {
        reg.borrow()
            .get(&id)
            .cloned()
            .ok_or_else(|| EvalError::custom(format!("scheduler {id} does not exist")))
    })
}

fn scheduler_new(
    _args: &[Value],
    _engine: &dyn crate::context::EvalEngine,
) -> Result<Value, EvalError> {
    let id = NEXT_ID.with(|n| {
        let mut next = n.borrow_mut();
        let id = *next;
        *next += 1;
        id
    });
    REGISTRY.with(|reg| {
        reg.borrow_mut()
            .insert(id, Rc::new(RefCell::new(SchedulerState::new())));
    });
    Ok(Value::Integer(id as i64))
}

fn scheduler_spawn(
    args: &[Value],
    _engine: &dyn crate::context::EvalEngine,
) -> Result<Value, EvalError> {
    if args.len() != 2 {
        return Err(EvalError::wrong_arg_count(2, args.len()));
    }
    let sched = scheduler_handle(&args[0])?;
    if !matches!(args[1], Value::Function(_) | Value::Continuation(_)) {
        return Err(EvalError::type_error("function", args[1].value_type()));
    }
    let mut state = sched.borrow_mut();
    let id = {
        state.next_token += 1;
        state.next_token
    };
    state.fibers.insert(
        id,
        Fiber {
            snapshot: None,
            entry: Some(args[1].clone()),
            op: String::new(),
            scope: None,
        },
    );
    state.ready.push_back(id);
    Ok(Value::Integer(id as i64))
}

fn scheduler_run(
    args: &[Value],
    engine: &dyn crate::context::EvalEngine,
) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    let sched = scheduler_handle(&args[0])?;
    let completed = run_quiescent(engine, &sched)?;
    Ok(Value::Integer(completed as i64))
}

fn scheduler_token(
    args: &[Value],
    _engine: &dyn crate::context::EvalEngine,
) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    let sched = scheduler_handle(&args[0])?;
    let token = sched.borrow_mut().new_token();
    Ok(Value::Integer(token as i64))
}

fn scheduler_cancel(
    args: &[Value],
    _engine: &dyn crate::context::EvalEngine,
) -> Result<Value, EvalError> {
    if args.len() != 2 {
        return Err(EvalError::wrong_arg_count(2, args.len()));
    }
    let sched = scheduler_handle(&args[0])?;
    let token = match &args[1] {
        Value::Integer(n) => *n as u64,
        other => return Err(EvalError::type_error("integer token", other.value_type())),
    };
    sched.borrow_mut().cancelled.insert(token);
    Ok(Value::Nil)
}

fn scheduler_cancelled(
    args: &[Value],
    _engine: &dyn crate::context::EvalEngine,
) -> Result<Value, EvalError> {
    if args.len() != 2 {
        return Err(EvalError::wrong_arg_count(2, args.len()));
    }
    let sched = scheduler_handle(&args[0])?;
    let token = match &args[1] {
        Value::Integer(n) => *n as u64,
        other => return Err(EvalError::type_error("integer token", other.value_type())),
    };
    Ok(Value::Boolean(sched.borrow().cancelled.contains(&token)))
}

fn scope_new(args: &[Value], _engine: &dyn crate::context::EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 2 {
        return Err(EvalError::wrong_arg_count(2, args.len()));
    }
    let sched = scheduler_handle(&args[0])?;
    let parent = match &args[1] {
        Value::Integer(n) => *n as u64,
        other => return Err(EvalError::type_error("scope id", other.value_type())),
    };
    Ok(Value::Integer(sched.borrow_mut().scope_new(parent) as i64))
}

fn scope_cancel(
    args: &[Value],
    _engine: &dyn crate::context::EvalEngine,
) -> Result<Value, EvalError> {
    if args.len() != 2 {
        return Err(EvalError::wrong_arg_count(2, args.len()));
    }
    let sched = scheduler_handle(&args[0])?;
    let id = match &args[1] {
        Value::Integer(n) => *n as u64,
        other => return Err(EvalError::type_error("scope id", other.value_type())),
    };
    sched.borrow_mut().scope_cancel(id);
    Ok(Value::Nil)
}

fn scope_cancelled(
    args: &[Value],
    _engine: &dyn crate::context::EvalEngine,
) -> Result<Value, EvalError> {
    if args.len() != 2 {
        return Err(EvalError::wrong_arg_count(2, args.len()));
    }
    let sched = scheduler_handle(&args[0])?;
    let id = match &args[1] {
        Value::Integer(n) => *n as u64,
        other => return Err(EvalError::type_error("scope id", other.value_type())),
    };
    Ok(Value::Boolean(sched.borrow().scope_cancelled(id)))
}

fn scope_enter(
    args: &[Value],
    _engine: &dyn crate::context::EvalEngine,
) -> Result<Value, EvalError> {
    if args.len() != 2 {
        return Err(EvalError::wrong_arg_count(2, args.len()));
    }
    scheduler_handle(&args[0])?;
    let id = match &args[1] {
        Value::Integer(n) => *n as u64,
        other => return Err(EvalError::type_error("scope id", other.value_type())),
    };
    crate::vm::scheduler::scope_enter(id);
    Ok(Value::Nil)
}

fn scope_exit(
    args: &[Value],
    _engine: &dyn crate::context::EvalEngine,
) -> Result<Value, EvalError> {
    if args.len() != 2 {
        return Err(EvalError::wrong_arg_count(2, args.len()));
    }
    let sched = scheduler_handle(&args[0])?;
    let id = match &args[1] {
        Value::Integer(n) => *n as u64,
        other => return Err(EvalError::type_error("scope id", other.value_type())),
    };
    sched.borrow_mut().scope_exit(id);
    crate::vm::scheduler::scope_exit_current();
    Ok(Value::Nil)
}

pub fn register(env: &Gc<Env>) {
    fn install(
        env: &Gc<Env>,
        name: &str,
        f: impl Fn(&[Value], &dyn crate::context::EvalEngine) -> Result<Value, EvalError> + 'static,
    ) {
        env.set(
            name.into(),
            Value::NativeFunction(std::sync::Arc::new(crate::value::NativeFn::new(name, f))),
        );
    }
    install(env, "scheduler-new", scheduler_new);
    install(env, "scheduler-spawn!", scheduler_spawn);
    install(env, "scheduler-run!", scheduler_run);
    install(env, "scheduler-token", scheduler_token);
    install(env, "scheduler-cancel!", scheduler_cancel);
    install(env, "scheduler-cancelled?", scheduler_cancelled);
    install(env, "scope-new", scope_new);
    install(env, "scope-cancel!", scope_cancel);
    install(env, "scope-cancelled?", scope_cancelled);
    install(env, "scope-enter!", scope_enter);
    install(env, "scope-exit!", scope_exit);
}

use crate::env::Env;
use crate::gc::Gc;
