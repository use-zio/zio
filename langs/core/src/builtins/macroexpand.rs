//! Macroexpand and eval builtins — bridge runtime Values back to Sexp code.

use crate::context::EvalEngine;
use crate::env::Env;
use crate::error::EvalError;
use crate::gc::Gc;
use crate::macros;
use crate::sexp::Sexp;
use crate::value::{NativeFn, NativeMetadata, Value};

// ── Registration metadata (L7 第二批) ───────────────────────────────
// doc 首行 `(name args) — 中文摘要`，缩进行为说明与 `;; => 结果` 示例，
// 约定见 docs/libdoc-convention.md。本域把运行时 Value 桥回 Sexp 代码。

static EVAL_META: NativeMetadata = NativeMetadata {
    params: &["form"],
    rest: None,
    doc: "(eval form) — 在全局环境求值代码数据 form，返回其值。
同 Common Lisp 的 eval：调用点的词法绑定不可见，需要的形式内自带
let 绑定；参数个数恰好一个，Value 无法转回 Sexp 时报错。

  (eval '(+ 1 2))
  ;; => 3",
    category: "macroexpand",
};

static MACROEXPAND_1_META: NativeMetadata = NativeMetadata {
    params: &["form"],
    rest: None,
    doc: "(macroexpand-1 form) — 把 form 只展开一层宏调用，返回展开结果。
不是宏调用（或首元素不是已知宏）时原样返回 form；恰好一个参数。

  (macroexpand-1 '(when c a))
  ;; => (if c (do a) nil)（按 when 的实际展开）",
    category: "macroexpand",
};

static MACROEXPAND_META: NativeMetadata = NativeMetadata {
    params: &["form"],
    rest: None,
    doc: "(macroexpand form) — 反复展开 form 的宏调用直到没有宏为止，返回最终形式。
每轮只展开最外层列表的首元素；不可展开时原样返回。恰好一个参数。

  (macroexpand '(when c a))
  ;; => 完全展开后的形式",
    category: "macroexpand",
};
use std::sync::Arc;

/// (eval form) — evaluate code-as-data at runtime.
///
/// This is the homoiconicity primitive: programs are data, and data can
/// become running code. Like Common Lisp's `eval`, the form is evaluated
/// in the global environment — lexical bindings of the call site are not
/// visible; bind what you need inside the form (e.g. via `let`).
pub fn eval_fn(args: &[Value], engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    let sexp = macros::value_to_sexp(&args[0])?;
    // ADR-021: the compiled VM is the sole semantic authority — `eval`
    // re-enters the same compiled path a loaded file runs, never the
    // stage-0 AST evaluator. A compiler-less host refuses typed.
    crate::bytecode::eval_datum(engine, "eval", &sexp)
}

pub fn macroexpand_1_fn(args: &[Value], engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    // Convert the Value argument back to Sexp for macro expansion
    let sexp = macros::value_to_sexp(&args[0])?;

    match &sexp {
        Sexp::List(list, _) if !list.is_empty() => {
            if let Sexp::Symbol(name, _) = &list[0] {
                let macro_args: Vec<Sexp> = list.iter().skip(1).cloned().collect();
                let env = engine.env();
                if let Some(expanded) = macros::try_expand_by_name(name, &macro_args, env, engine)?
                {
                    return Ok(Value::from(expanded));
                }
            }
            Ok(args[0].clone())
        }
        _ => Ok(args[0].clone()),
    }
}

/// Fully expand a form: recursively expand until no more macro calls remain.
pub fn macroexpand_fn(args: &[Value], engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }

    let mut current = macros::value_to_sexp(&args[0])?;
    let env = engine.env();
    let mut steps = 0usize;

    loop {
        if steps >= macros::MAX_MACRO_EXPANSIONS {
            return Err(EvalError::macro_error(format!(
                "macro expansion limit exceeded ({})",
                macros::MAX_MACRO_EXPANSIONS
            )));
        }
        let next = match &current {
            Sexp::List(list, _) if !list.is_empty() => {
                if let Sexp::Symbol(name, _) = &list[0] {
                    let macro_args: Vec<Sexp> = list.iter().skip(1).cloned().collect();
                    macros::try_expand_by_name(name, &macro_args, env, engine)?
                } else {
                    None
                }
            }
            _ => None,
        };
        match next {
            Some(expanded) => {
                steps += 1;
                current = expanded;
            }
            None => break,
        }
    }

    Ok(Value::from(current))
}

pub fn register(env: &Gc<Env>) {
    env.set_fn(
        "eval".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("eval", eval_fn).with_metadata(&EVAL_META),
        )),
    );
    env.set_fn(
        "macroexpand-1".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("macroexpand-1", macroexpand_1_fn).with_metadata(&MACROEXPAND_1_META),
        )),
    );
    env.set_fn(
        "macroexpand".into(),
        Value::NativeFunction(Arc::new(
            NativeFn::new("macroexpand", macroexpand_fn).with_metadata(&MACROEXPAND_META),
        )),
    );
}
