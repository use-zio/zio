//! First-class symbol package operations (WP-07 slice 2, ADR-024 细则 2).
//!
//! Packages manage symbol-visibility identity — intern, export, use —
//! and are identity values. Declaration goes through the `defpackage`
//! special form; these natives cover lookup and programmatic
//! composition.

use crate::context::EvalEngine;
use crate::error::EvalError;
use crate::gc::Gc;
use crate::value::Value;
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
        Value::Symbol(s) => Ok(s.clone()),
        Value::Keyword(k) => Ok(k.clone()),
        other => Err(EvalError::type_error("symbol", other.value_type())),
    }
}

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
    Ok(Value::Keyword(pkg.name.clone()))
}

/// (package-exports pkg) — owned-and-exported names as a sorted vector
/// of symbols.
fn package_exports_fn(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    let pkg = expect_package("package", &args[0])?;
    let names: Vector<Value> = pkg.exports().into_iter().map(Value::Symbol).collect();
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
            match status {
                SymbolStatus::External => "external",
                SymbolStatus::Internal => "internal",
                SymbolStatus::Inherited => "inherited",
            }
            .to_string(),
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
            Ok(Value::Symbol(name))
        }
        1 => {
            let name = expect_symbol_name(&args[0])?;
            let pkg = engine.current_package().ok_or_else(|| {
                EvalError::custom(
                    "intern: no current package; use (in-package :name) or pass the package explicitly",
                )
            })?;
            pkg.intern(&name);
            Ok(Value::Symbol(name))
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
    let bind = |name: &str, f: fn(&[Value], &dyn EvalEngine) -> Result<Value, EvalError>| {
        env.set(
            name.to_string(),
            Value::NativeFunction(Arc::new(NativeFn::new(name, f))),
        );
    };
    bind("find-package", find_package_fn);
    bind("package-name", package_name_fn);
    bind("package-exports", package_exports_fn);
    bind("package-uses", package_uses_fn);
    bind("package-lookup", package_lookup_fn);
    bind("intern", intern_fn);
    bind("package-export", package_export_fn);
    bind("package-use", package_use_fn);
    bind("in-package", in_package_fn);
    bind("current-package", current_package_fn);
    bind("package?", package_p_fn);
}

use crate::env::Env;
use std::sync::Arc;
