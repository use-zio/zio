//! First-class symbol package operations (WP-07 slice 2, ADR-024 细则 2).
//!
//! Packages manage symbol-visibility identity — intern, export, use —
//! and are identity values. Declaration goes through the `defpackage`
//! special form; these natives cover lookup and programmatic
//! composition.

use crate::context::EvalEngine;
use crate::error::EvalError;
use crate::gc::Gc;
use crate::value::{NativeMetadata, Value};
use im::Vector;

use crate::zos::package::{Package, SymbolStatus};

fn expect_package(_name: &str, value: &Value) -> Result<Gc<Package>, EvalError> {
    match value {
        Value::Package(pkg) => Ok(pkg.clone()),
        other => Err(EvalError::type_error("package", other.value_type())),
    }
}

/// Accept a symbol or keyword as a symbol name; keywords contribute
/// their name without the colon, matching `defpackage` parsing.
fn expect_symbol_name(arg: &Value) -> Result<String, EvalError> {
    match arg {
        Value::Symbol(s) => Ok((s.clone()).to_string()),
        Value::Keyword(k) => Ok((k.clone()).to_string()),
        other => Err(EvalError::type_error("symbol", other.value_type())),
    }
}

// ── Registration metadata (L7 第二批) ───────────────────────────────
// doc 首行 `(name args) — 中文摘要`，缩进行为说明与 `;; => 结果` 示例，
// 约定见 docs/libdoc-convention.md。声明走 defpackage 特殊形式；
// 这批 native 覆盖查找与程序化组合（WP-07 slice 2，ADR-024 细则 2）。

static MAKE_PACKAGE_META: NativeMetadata = NativeMetadata {
    doc: "(make-package name &key :use [...] :export [...]) — 创建或更新一等符号包并返回包值。",
    params: &["name"],
    rest: Some("options"),
    category: "packages",
};

fn make_package_fn(args: &[Value], engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.is_empty() {
        return Err(EvalError::invalid_form("make-package requires a name"));
    }
    let pkg_name = expect_symbol_name(&args[0])?;
    let mut uses: Vec<String> = Vec::new();
    let mut exports: Vec<String> = Vec::new();
    let mut i = 1;
    while i < args.len() {
        let option = match &args[i] {
            Value::Keyword(k) | Value::Symbol(k) if k == "use" || k == ":use" => "use",
            Value::Keyword(k) | Value::Symbol(k) if k == "export" || k == ":export" => "export",
            other => {
                return Err(EvalError::invalid_form(format!(
                    "make-package: unexpected argument {}, expected :use or :export",
                    other.value_type()
                )));
            }
        };
        i += 1;
        if i >= args.len() {
            return Err(EvalError::invalid_form(
                "make-package :use/:export expects a list or vector of names",
            ));
        }
        let items: Vec<Value> = match &args[i] {
            Value::List(lp) => lp.items.iter().cloned().collect(),
            Value::Vector(l) => l.iter().cloned().collect(),
            Value::Nil => Vec::new(),
            other => {
                return Err(EvalError::invalid_form(format!(
                    "make-package :{option} expects a list or vector, got {}",
                    other.value_type()
                )));
            }
        };
        for item in &items {
            match item {
                Value::Symbol(sym) | Value::Keyword(sym) => {
                    if option == "use" {
                        uses.push((sym.clone()).to_string());
                    } else {
                        exports.push((sym.clone()).to_string());
                    }
                }
                other => {
                    return Err(EvalError::invalid_form(format!(
                        "make-package :{option} names must be symbols or keywords, got {}",
                        other.value_type()
                    )));
                }
            }
        }
        i += 1;
    }
    let pkg = match engine.find_package(&pkg_name) {
        Some(existing) => {
            let carried = existing.interned();
            let fresh = Gc::new(Package::new(pkg_name.clone()));
            for name in carried {
                fresh.intern(&name);
            }
            fresh
        }
        None => Gc::new(Package::new(pkg_name.clone())),
    };
    let mut used = Vec::with_capacity(uses.len());
    for use_name in &uses {
        let target = engine.find_package(use_name).ok_or_else(|| {
            EvalError::custom(format!(
                "make-package :{pkg_name} uses :{use_name}, but no package with that name is registered"
            ))
        })?;
        used.push(target);
    }
    for target in &used {
        Package::add_use(&pkg, target).map_err(EvalError::custom)?;
    }
    for sym_name in &exports {
        pkg.intern(sym_name);
        pkg.export(sym_name).map_err(EvalError::custom)?;
    }
    engine.register_package(pkg.clone());
    Ok(Value::Package(pkg))
}

static FIND_PACKAGE_META: NativeMetadata = NativeMetadata {
    params: &["name"],
    rest: None,
    doc: "(find-package name) — 返回已注册的名为 name 的包，未注册时返回 nil。
name 接受符号或 keyword（keyword 去掉冒号作为名字）；参数个数恰好一个。

  (find-package :zlisp)
  ;; => 包值或 nil",
    category: "package",
};

static PACKAGE_NAME_META: NativeMetadata = NativeMetadata {
    params: &["pkg"],
    rest: None,
    doc: "(package-name pkg) — 返回包 pkg 的名字，形式为 keyword。
第一个参数必须是包对象。

  (package-name (find-package :zlisp))
  ;; => :zlisp",
    category: "package",
};

static PACKAGE_EXPORTS_META: NativeMetadata = NativeMetadata {
    params: &["pkg"],
    rest: None,
    doc: "(package-exports pkg) — 返回包 pkg 拥有且已导出的符号，按名称排序的向量。
第一个参数必须是包对象。

  (package-exports pkg)
  ;; => 按名称排序的符号向量",
    category: "package",
};

static PACKAGE_USES_META: NativeMetadata = NativeMetadata {
    params: &["pkg"],
    rest: None,
    doc: "(package-uses pkg) — 返回包 pkg 直接使用的包，按声明顺序排列的向量。
只含直接 use 列表，不含传递使用；第一个参数必须是包对象。

  (package-uses pkg)
  ;; => 使用的包组成的向量",
    category: "package",
};

static PACKAGE_LOOKUP_META: NativeMetadata = NativeMetadata {
    params: &["pkg", "sym"],
    rest: None,
    doc: "(package-lookup pkg sym) — 返回名字 sym 在包 pkg 中的可见性状态。
结果为 :external、:internal、:inherited 之一；不可见时返回 nil；
继承名歧义是指出各来源的类型化错误。sym 接受符号或 keyword。

  (package-lookup pkg 'car)
  ;; => :external 或 :internal 或 :inherited 或 nil",
    category: "package",
};

static INTERN_META: NativeMetadata = NativeMetadata {
    params: &["pkg-or-sym", "sym?"],
    rest: None,
    doc: "(intern pkg sym) / (intern sym) — 把名字 sym 作为自有符号 intern 进包，返回该符号名。
两参形式 intern 到 pkg；单参形式 intern 到当前包（细则 3），
没有当前包时是指向 in-package 的类型化错误。intern 幂等；
sym 接受符号或 keyword。

  (intern pkg 'mysym)
  ;; => mysym",
    category: "package",
};

static PACKAGE_EXPORT_META: NativeMetadata = NativeMetadata {
    params: &["pkg", "sym"],
    rest: None,
    doc: "(package-export pkg sym) — 把包 pkg 的自有符号 sym 标记为导出，返回 nil。
导出未在本包 intern 的名字是类型化错误；sym 接受符号或 keyword。

  (package-export pkg 'mysym)
  ;; => nil",
    category: "package",
};

static PACKAGE_USE_META: NativeMetadata = NativeMetadata {
    params: &["pkg", "used"],
    rest: None,
    doc: "(package-use pkg used) — 把包 used 加进包 pkg 的 use 列表，返回 nil。
幂等；自用（pkg 与 used 相同）是类型化错误。两个参数都必须是包对象。

  (package-use pkg other)
  ;; => nil",
    category: "package",
};

static IN_PACKAGE_META: NativeMetadata = NativeMetadata {
    params: &["name"],
    rest: None,
    doc: "(in-package name) — 把当前包动态上下文切换到已注册的包 name，返回该包值。
name 接受符号或 keyword；未注册的名字报错（细则 3）。

  (in-package :zlisp)
  ;; => :zlisp 对应的包",
    category: "package",
};

static CURRENT_PACKAGE_META: NativeMetadata = NativeMetadata {
    params: &[],
    rest: None,
    doc: "(current-package) — 返回当前包，未设置时返回 nil。
不支持参数（细则 3）。

  (current-package)
  ;; => 包值或 nil",
    category: "package",
};

static PACKAGE_P_META: NativeMetadata = NativeMetadata {
    params: &["v"],
    rest: None,
    doc: "(package? v) — 返回 v 是否为包对象。
恰好一个参数；任何其他类型返回 false。

  (package? (find-package :zlisp))
  ;; => true",
    category: "package",
};

/// (find-package :name) — the registered package or nil.
fn find_package_fn(args: &[Value], engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    let name = expect_symbol_name(&args[0])?;
    Ok(match engine.find_package(&name) {
        Some(pkg) => Value::Package(pkg),
        None => Value::Nil,
    })
}

/// (package-name pkg) — the name as a keyword.
fn package_name_fn(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    let pkg = expect_package("package", &args[0])?;
    Ok(Value::Keyword((pkg.name.clone()).into()))
}

/// (package-exports pkg) — owned-and-exported names as a sorted vector
/// of symbols.
fn package_exports_fn(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    let pkg = expect_package("package", &args[0])?;
    let names: Vector<Value> = pkg
        .exports()
        .into_iter()
        .map(|s| Value::Symbol(s.into()))
        .collect();
    Ok(Value::Vector(Arc::new(names)))
}

/// (package-uses pkg) — directly used packages, declaration order.
fn package_uses_fn(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    let pkg = expect_package("package", &args[0])?;
    let used: Vector<Value> = pkg.uses().into_iter().map(Value::Package).collect();
    Ok(Value::Vector(Arc::new(used)))
}

/// (package-lookup pkg 'sym) — :external / :internal / :inherited, or
/// nil; an ambiguous inherited name is a typed error naming sources.
fn package_lookup_fn(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 2 {
        return Err(EvalError::wrong_arg_count(2, args.len()));
    }
    let pkg = expect_package("package", &args[0])?;
    let name = expect_symbol_name(&args[1])?;
    match Package::lookup(&pkg, &name).map_err(EvalError::custom)? {
        None => Ok(Value::Nil),
        Some(status) => Ok(Value::Keyword(
            (match status {
                SymbolStatus::External => "external",
                SymbolStatus::Internal => "internal",
                SymbolStatus::Inherited => "inherited",
            }
            .to_string())
            .into(),
        )),
    }
}

/// (intern pkg 'sym) — intern as owned, idempotently; returns the
/// symbol. (intern 'sym) — one-argument form: intern into the current
/// package (细则 3); without one, a typed error points at `in-package`.
fn intern_fn(args: &[Value], engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    match args.len() {
        2 => {
            let pkg = expect_package("package", &args[0])?;
            let name = expect_symbol_name(&args[1])?;
            pkg.intern(&name);
            Ok(Value::Symbol((name).into()))
        }
        1 => {
            let name = expect_symbol_name(&args[0])?;
            let pkg = engine.current_package().ok_or_else(|| {
                EvalError::custom(
                    "intern: no current package; use (in-package :name) or pass the package explicitly",
                )
            })?;
            pkg.intern(&name);
            Ok(Value::Symbol((name).into()))
        }
        n => Err(EvalError::wrong_arg_count_min(1, n)),
    }
}

/// (package-export pkg 'sym) — export an owned symbol; exporting a name
/// that is not interned here is a typed error.
fn package_export_fn(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 2 {
        return Err(EvalError::wrong_arg_count(2, args.len()));
    }
    let pkg = expect_package("package", &args[0])?;
    let name = expect_symbol_name(&args[1])?;
    pkg.export(&name).map_err(EvalError::custom)?;
    Ok(Value::Nil)
}

/// (package-use pkg used) — add to the use list; idempotent, self-use is
/// a typed error.
fn package_use_fn(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 2 {
        return Err(EvalError::wrong_arg_count(2, args.len()));
    }
    let pkg = expect_package("package", &args[0])?;
    let used = expect_package("package", &args[1])?;
    Package::add_use(&pkg, &used).map_err(EvalError::custom)?;
    Ok(Value::Nil)
}

/// (in-package :name) — switch the current-package dynamic context to a
/// registered package; returns the package value (细则 3).
fn in_package_fn(args: &[Value], engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    let name = expect_symbol_name(&args[0])?;
    let pkg = engine.find_package(&name).ok_or_else(|| {
        EvalError::custom(format!("in-package: no package named {name} is registered"))
    })?;
    engine.set_current_package(Some(pkg.clone()));
    Ok(Value::Package(pkg))
}

/// (current-package) — the current package or nil (细则 3).
fn current_package_fn(args: &[Value], engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if !args.is_empty() {
        return Err(EvalError::wrong_arg_count(0, args.len()));
    }
    Ok(match engine.current_package() {
        Some(pkg) => Value::Package(pkg),
        None => Value::Nil,
    })
}

/// (package? v) — whether v is a package object.
fn package_p_fn(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    Ok(Value::Boolean(matches!(args[0], Value::Package(_))))
}

pub fn register(env: &Gc<Env>) {
    use crate::value::NativeFn;
    let bind = |name: &str,
                f: fn(&[Value], &dyn EvalEngine) -> Result<Value, EvalError>,
                meta: &'static NativeMetadata| {
        env.set_fn(
            name.to_string(),
            Value::NativeFunction(Arc::new(NativeFn::new(name, f).with_metadata(meta))),
        );
    };
    bind("make-package", make_package_fn, &MAKE_PACKAGE_META);
    bind("find-package", find_package_fn, &FIND_PACKAGE_META);
    bind("package-name", package_name_fn, &PACKAGE_NAME_META);
    bind("package-exports", package_exports_fn, &PACKAGE_EXPORTS_META);
    bind("package-uses", package_uses_fn, &PACKAGE_USES_META);
    bind("package-lookup", package_lookup_fn, &PACKAGE_LOOKUP_META);
    bind("intern", intern_fn, &INTERN_META);
    bind("package-export", package_export_fn, &PACKAGE_EXPORT_META);
    bind("package-use", package_use_fn, &PACKAGE_USE_META);
    bind("in-package", in_package_fn, &IN_PACKAGE_META);
    bind("current-package", current_package_fn, &CURRENT_PACKAGE_META);
    bind("package?", package_p_fn, &PACKAGE_P_META);
}

use crate::env::Env;
use std::sync::Arc;
