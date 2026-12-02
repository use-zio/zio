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
use crate::value::{NativeMetadata, Value};
use crate::vm::scheduler::{Fiber, SchedulerState, run_quiescent};

// ── Registration metadata (L7 第二批) ───────────────────────────────
// doc 首行 `(name args) — 中文摘要`，缩进行为说明与 `;; => 结果` 示例，
// 约定见 docs/libdoc-convention.md。调度器状态存于线程局部注册表，
// 以整数句柄为键（同线程纪律，ADR-014）；协作式 run! 到静止，
// 无抢占。

static SCHEDULER_NEW_META: NativeMetadata = NativeMetadata {
    params: &[],
    rest: None,
    doc: "(scheduler-new) — 创建一个新调度器，返回其整数句柄。
不支持参数；句柄只在本线程的注册表内有效（ADR-014），不存在的
句柄在后续调用中报错。

  (scheduler-new)
  ;; => 1（第一个调度器）",
    category: "scheduler",
};

static SCHEDULER_SPAWN_META: NativeMetadata = NativeMetadata {
    params: &["sched", "f"],
    rest: None,
    doc: "(scheduler-spawn! sched f) — 把函数 f 作为新纤程挂到调度器 sched 的就绪队列。
返回该纤程的整数 token；f 必须是函数或 continuation。
f 在 run! 驱动时才会执行。

  (scheduler-spawn! sched (fn [] ...))
  ;; => token",
    category: "scheduler",
};

static SCHEDULER_RUN_META: NativeMetadata = NativeMetadata {
    params: &["sched"],
    rest: None,
    doc: "(scheduler-run! sched) — 驱动调度器 sched 运行到静止（协作式，无抢占），
返回完成的纤程激活次数。
参数必须是有效句柄。

  (scheduler-run! sched)
  ;; => 完成次数（整数）",
    category: "scheduler",
};

static SCHEDULER_TOKEN_META: NativeMetadata = NativeMetadata {
    params: &["sched"],
    rest: None,
    doc: "(scheduler-token sched) — 在调度器 sched 上申领一个新的取消 token，返回该 token。
token 与 spawn 返回的纤程 token 共用同一计数空间。

  (scheduler-token sched)
  ;; => token（整数）",
    category: "scheduler",
};

static SCHEDULER_CANCEL_META: NativeMetadata = NativeMetadata {
    params: &["sched", "token"],
    rest: None,
    doc: "(scheduler-cancel! sched token) — 把 token 标记为已取消，返回 nil。
token 必须是整数；只做标记，不中断正在运行的纤程。

  (scheduler-cancel! sched 1)
  ;; => nil",
    category: "scheduler",
};

static SCHEDULER_CANCELLED_META: NativeMetadata = NativeMetadata {
    params: &["sched", "token"],
    rest: None,
    doc: "(scheduler-cancelled? sched token) — 返回 token 是否已被 scheduler-cancel! 标记取消。
两个参数分别是有效句柄与整数 token。

  (scheduler-cancelled? sched 1)
  ;; => true 或 false",
    category: "scheduler",
};

static SCOPE_NEW_META: NativeMetadata = NativeMetadata {
    params: &["sched", "parent"],
    rest: None,
    doc: "(scope-new sched parent) — 在调度器 sched 上以 parent 为父作用域新建作用域，
返回新作用域的整数 id。
parent 是已有作用域 id。

  (scope-new sched 1)
  ;; => 作用域 id（整数）",
    category: "scheduler",
};

static SCOPE_CANCEL_META: NativeMetadata = NativeMetadata {
    params: &["sched", "id"],
    rest: None,
    doc: "(scope-cancel! sched id) — 取消作用域 id 及其整个子树，返回 nil。
挂在子树内的纤程与定时器一并清除；父作用域不受影响。

  (scope-cancel! sched 1)
  ;; => nil",
    category: "scheduler",
};

static SCOPE_CANCELLED_META: NativeMetadata = NativeMetadata {
    params: &["sched", "id"],
    rest: None,
    doc: "(scope-cancelled? sched id) — 返回作用域 id 是否已被取消。
两个参数分别是有效句柄与整数作用域 id。

  (scope-cancelled? sched 1)
  ;; => true 或 false",
    category: "scheduler",
};

static SCOPE_ENTER_META: NativeMetadata = NativeMetadata {
    params: &["sched", "id"],
    rest: None,
    doc: "(scope-enter! sched id) — 把当前线程的当前作用域切到 id，返回 nil。
之后在本线程执行的效果解析按该作用域进行；与 scope-exit! 配对使用。

  (scope-enter! sched 1)
  ;; => nil",
    category: "scheduler",
};

static SCOPE_EXIT_META: NativeMetadata = NativeMetadata {
    params: &["sched", "id"],
    rest: None,
    doc: "(scope-exit! sched id) — 把作用域 id 及其子树从作用域树上摘除并清除当前作用域，
返回 nil。
摘除后的作用域读作独立单元；与 scope-enter! 配对使用。

  (scope-exit! sched 1)
  ;; => nil",
    category: "scheduler",
};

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
    let identity = state.new_fiber_identity();
    state.fibers.insert(
        id,
        Fiber {
            snapshot: None,
            entry: Some(args[1].clone()),
            scope: None,
            future: None,
            identity,
            waiting: None,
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
        meta: &'static NativeMetadata,
    ) {
        env.set_fn(
            name.into(),
            Value::NativeFunction(std::sync::Arc::new(
                crate::value::NativeFn::new(name, f).with_metadata(meta),
            )),
        );
    }
    install(env, "scheduler-new", scheduler_new, &SCHEDULER_NEW_META);
    install(
        env,
        "scheduler-spawn!",
        scheduler_spawn,
        &SCHEDULER_SPAWN_META,
    );
    install(env, "scheduler-run!", scheduler_run, &SCHEDULER_RUN_META);
    install(
        env,
        "scheduler-token",
        scheduler_token,
        &SCHEDULER_TOKEN_META,
    );
    install(
        env,
        "scheduler-cancel!",
        scheduler_cancel,
        &SCHEDULER_CANCEL_META,
    );
    install(
        env,
        "scheduler-cancelled?",
        scheduler_cancelled,
        &SCHEDULER_CANCELLED_META,
    );
    install(env, "scope-new", scope_new, &SCOPE_NEW_META);
    install(env, "scope-cancel!", scope_cancel, &SCOPE_CANCEL_META);
    install(
        env,
        "scope-cancelled?",
        scope_cancelled,
        &SCOPE_CANCELLED_META,
    );
    install(env, "scope-enter!", scope_enter, &SCOPE_ENTER_META);
    install(env, "scope-exit!", scope_exit, &SCOPE_EXIT_META);
}

use crate::env::Env;
use crate::gc::Gc;
