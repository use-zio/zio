use crate::context::EvalEngine;
use crate::env::Env;
use crate::error::EvalError;
use crate::gc::Gc;
use crate::sexp::Sexp;
use crate::special::{TailResult, eval_last_body};
use crate::value::Function;
use crate::value::Value;
use crate::zos::gf::{GFObject, GenericFunction, Method, MethodQualifier, Specializer};
use crate::zos::object::{Class, ClassRef, ObjectFlags, SlotDefinition};

/// (defclass name superclass slots)
/// superclass: a symbol or nil (for root classes)
/// slots: ((slot-name :initarg :key :accessor fn-name) ...)
pub fn do_defclass(
    args: &[Sexp],
    env: &Gc<Env>,
    _engine: &dyn EvalEngine,
) -> Result<TailResult, EvalError> {
    if args.len() < 3 {
        return Err(EvalError::wrong_arg_count_min(3, args.len()));
    }

    let class_name = match &args[0] {
        Sexp::Symbol(s, _) => s.clone(),
        other => {
            return Err(EvalError::type_error(
                "symbol",
                format!("class name: {}", other.kind()),
            ));
        }
    };

    // Parse superclass(es)
    // (defclass name super slots) or (defclass name (super1 super2) slots)
    let mut super_names: Vec<String> = Vec::new();
    let mut slots_idx = 2; // default: args[2] is slots

    if args.len() > 1 {
        match &args[1] {
            Sexp::Nil => {
                slots_idx = 2;
            }
            Sexp::List(l, _) => {
                for item in l {
                    if let Sexp::Symbol(s, _) = item {
                        super_names.push(s.clone());
                    }
                }
                slots_idx = 2;
            }
            Sexp::Symbol(s, _) => {
                // Could be superclass name or slots — check args[2]
                if args.len() >= 3 {
                    // args[2] exists, so args[1] is superclass
                    super_names.push(s.clone());
                    slots_idx = 2;
                } else {
                    // args[1] might be slots (defclass name slots)
                    slots_idx = 1;
                }
            }
            _ => {
                slots_idx = 1;
            }
        }
    }

    // Resolve superclass names to ClassRefs
    let mut resolved_supers: Vec<ClassRef> = Vec::new();
    for s_name in &super_names {
        if let Some(val) = env.get(s_name) {
            match &val {
                Value::Object(o) => {
                    let cr = o.header().class.clone();
                    if cr.name == *s_name {
                        resolved_supers.push(cr);
                    }
                }
                _ => {}
            }
        }
        // If not found, create a placeholder ClassRef with the name
        if !resolved_supers.iter().any(|c| c.name == *s_name) {
            resolved_supers.push(Gc::new(Class {
                name: s_name.clone(),
                superclasses: Vec::new(),
                slots: Vec::new(),
                cpl: vec![s_name.clone()],
            }));
        }
    }

    // Compute C3 linearization — an inconsistent hierarchy is a definition
    // error, not something to order by traversal luck (zos-spec 类、继承与槽).
    let cpl = if resolved_supers.is_empty() {
        vec![class_name.clone()]
    } else {
        crate::zos::class::c3_linearize(&class_name, &resolved_supers).map_err(EvalError::custom)?
    };

    // Parse slot definitions
    if slots_idx >= args.len() {
        return Err(EvalError::wrong_arg_count_min(3, args.len()));
    }
    let slots_sexp = &args[slots_idx];
    let slot_list: Vec<Sexp> = match slots_sexp {
        Sexp::List(l, _) | Sexp::Vector(l, _) => l.iter().cloned().collect(),
        // ADR-053: the empty slot list IS nil — a class with no slots
        // passes nil.
        Sexp::Nil => Vec::new(),
        other => {
            return Err(EvalError::type_error(
                "list or vector",
                format!("slots: {}", other.kind()),
            ));
        }
    };

    let mut slots = Vec::new();
    for slot_sexp in &slot_list {
        let slot_items = match slot_sexp {
            Sexp::List(l, _) => l,
            other => {
                return Err(EvalError::invalid_form(format!(
                    "each slot definition must be a list, got {}",
                    other.kind()
                )));
            }
        };
        if slot_items.is_empty() {
            return Err(EvalError::invalid_form("slot definition cannot be empty"));
        }

        let slot_name = match &slot_items[0] {
            Sexp::Symbol(s, _) => s.clone(),
            other => {
                return Err(EvalError::type_error(
                    "symbol",
                    format!("slot name: {}", other.kind()),
                ));
            }
        };

        let mut initargs = Vec::new();
        let mut accessor = None;
        let mut i = 1;
        while i < slot_items.len() {
            match &slot_items[i] {
                Sexp::Keyword(k, _) if k == "initarg" || k == ":initarg" => {
                    i += 1;
                    if i < slot_items.len() {
                        if let Sexp::Keyword(k, _) = &slot_items[i] {
                            initargs.push(k.clone());
                        } else if let Sexp::Symbol(s, _) = &slot_items[i] {
                            initargs.push(s.clone());
                        }
                    }
                    i += 1;
                }
                Sexp::Keyword(k, _) | Sexp::Symbol(k, _) if k == "accessor" || k == ":accessor" => {
                    i += 1;
                    if i < slot_items.len() {
                        if let Sexp::Symbol(s, _) = &slot_items[i] {
                            accessor = Some(s.clone());
                        }
                    }
                    i += 1;
                }
                _ => i += 1,
            }
        }

        slots.push(SlotDefinition {
            name: slot_name,
            initargs,
            initform: None,
            accessor,
        });
    }

    // Create the class with CPL
    let class = Gc::new(Class {
        name: class_name.clone(),
        superclasses: resolved_supers,
        slots,
        cpl,
    });

    // Store class in env
    let mut instance = crate::value::ZosInstance::new(class.clone());
    instance.header.flags = ObjectFlags::MUTABLE;
    instance
        .slots
        .insert("__class_name__".into(), Value::Symbol(class_name.clone()));

    env.set(class_name, Value::object(Box::new(instance)));

    Ok(TailResult::Value(Value::object(Box::new(
        crate::value::ZosInstance::new(class),
    ))))
}
/// (defgeneric name (params...))
/// Declare a generic function.
pub fn do_defgeneric(
    args: &[Sexp],
    env: &Gc<Env>,
    _engine: &dyn EvalEngine,
) -> Result<TailResult, EvalError> {
    if args.len() < 2 {
        return Err(EvalError::wrong_arg_count_min(2, args.len()));
    }

    let name = match &args[0] {
        Sexp::Symbol(s, _) => s.clone(),
        other => {
            return Err(EvalError::type_error(
                "symbol",
                format!("gf name: {}", other.kind()),
            ));
        }
    };

    // Parse lambda list: (shape) or (a b c)
    let lambda_list = match &args[1] {
        Sexp::List(l, _) | Sexp::Vector(l, _) => l
            .iter()
            .map(|item| match item {
                Sexp::Symbol(s, _) => s.clone(),
                _ => "<param>".into(),
            })
            .collect(),
        other => {
            return Err(EvalError::type_error(
                "list",
                format!("lambda list: {}", other.kind()),
            ));
        }
    };

    let gf = GenericFunction::new(name.clone(), lambda_list);
    // B2 keeps generics in the value namespace: the head-position value
    // fallback calls them, and defmethod's internal lookup reads the
    // value slot. Moving ZOS to the function slot (with its lookup chain)
    // is a B3+ decision.
    env.set(name, Value::object(Box::new(GFObject::new(gf))));
    Ok(TailResult::Value(Value::Nil))
}

/// (defmethod name (specializer ...) body)
/// (defmethod name :qualifier (specializer ...) body)
/// Add a method to a generic function.
pub fn do_defmethod(
    args: &[Sexp],
    env: &Gc<Env>,
    _engine: &dyn EvalEngine,
) -> Result<TailResult, EvalError> {
    if args.len() < 3 {
        return Err(EvalError::wrong_arg_count_min(3, args.len()));
    }

    let gf_name = match &args[0] {
        Sexp::Symbol(s, _) => s.clone(),
        other => {
            return Err(EvalError::type_error(
                "symbol",
                format!("gf name: {}", other.kind()),
            ));
        }
    };

    // Check for qualifier after gf name
    let mut arg_idx = 1;
    let qualifier = match &args[arg_idx] {
        Sexp::Keyword(k, _) if k == "before" || k == ":before" => {
            arg_idx = 2;
            MethodQualifier::Before
        }
        Sexp::Keyword(k, _) if k == "after" || k == ":after" => {
            arg_idx = 2;
            MethodQualifier::After
        }
        Sexp::Keyword(k, _) if k == "around" || k == ":around" => {
            arg_idx = 2;
            MethodQualifier::Around
        }
        _ => MethodQualifier::Primary,
    };

    // Parse specializers: (shape) or ((name type) ...)
    let specializers_sexp = &args[arg_idx];
    arg_idx += 1;
    let specializer_list = match specializers_sexp {
        Sexp::List(l, _) | Sexp::Vector(l, _) => l,
        other => {
            return Err(EvalError::type_error(
                "list",
                format!("specializers: {}", other.kind()),
            ));
        }
    };

    let mut specializers = Vec::new();
    let mut param_names = Vec::new();
    for item in specializer_list {
        match item {
            Sexp::Symbol(s, _) => {
                // Bare symbol: (name) — accepts any type (T specializer)
                specializers.push(Specializer::T);
                param_names.push(s.clone());
            }
            Sexp::List(inner, _) if inner.len() == 2 => {
                // ((name TypeName))
                if let Sexp::Symbol(name_s, _) = &inner[0] {
                    if let Sexp::Symbol(type_s, _) = &inner[1] {
                        specializers.push(Specializer::Exact(type_s.clone()));
                        param_names.push(name_s.clone());
                    }
                }
            }
            _ => {
                return Err(EvalError::invalid_form(format!(
                    "invalid specializer: {item}"
                )));
            }
        }
    }

    // Parse body
    let body_exprs = &args[arg_idx..];
    let body = if body_exprs.len() == 1 {
        body_exprs[0].clone()
    } else {
        Sexp::List(body_exprs.iter().cloned().collect(), None)
    };

    // Create a function value for the method body
    let function = Gc::new(Function {
        params: param_names.into_iter().collect(),
        rest_param: None,
        body,
        env: env.clone(),
        compiled: None,
    });

    let method = Gc::new(Method {
        specializers,
        qualifier,
        body: function,
    });

    // Look up the GF and add the method
    let gf_val = env
        .get(&gf_name)
        .ok_or_else(|| EvalError::custom(format!("generic function not found: {gf_name}")))?;

    match &gf_val {
        Value::Object(o) => {
            if let Some(gf) = crate::zos::gf::gf_shared(o.inner()) {
                gf.add_method(method);
                Ok(TailResult::Value(Value::Nil))
            } else {
                Err(EvalError::type_error("GenericFunction", "non-GF object"))
            }
        }
        _ => Err(EvalError::type_error(
            "GenericFunction",
            gf_val.value_type(),
        )),
    }
}
/// (call-next-method) → value
/// Calls the next method in the method combination chain.
/// Must be called from within a method body bound to a GF dispatch.
pub fn do_call_next_method(
    _args: &[Sexp],
    env: &Gc<Env>,
    engine: &dyn EvalEngine,
) -> Result<TailResult, EvalError> {
    match env.get("*next-method*") {
        Some(Value::NativeFunction(nf)) => {
            let result = nf.call(&[], engine)?;
            Ok(TailResult::Value(result))
        }
        Some(_) => Err(EvalError::custom("*next-method* is not a function")),
        None => Err(EvalError::custom(
            "no next method available (call-next-method outside method)",
        )),
    }
}
/// (defpackage :name :use [:pkg1 :pkg2] :export [sym1 sym2])
/// Declare a first-class symbol package (WP-07 slice 2, ADR-024 细则 2):
/// create or update by name in the context package table and return the
/// package value. Keyword-option surface; the old CL-style list-clause
/// stub is not kept.
pub fn do_defpackage(
    args: &[Sexp],
    _env: &Gc<Env>,
    engine: &dyn EvalEngine,
) -> Result<TailResult, EvalError> {
    if args.is_empty() {
        return Err(EvalError::invalid_form("defpackage requires a name"));
    }

    let pkg_name = match &args[0] {
        Sexp::Keyword(s, _) | Sexp::Symbol(s, _) => s.clone(),
        other => return Err(EvalError::type_error("keyword or symbol", other.kind())),
    };

    let mut uses: Vec<String> = Vec::new();
    let mut exports: Vec<String> = Vec::new();

    let mut i = 1;
    while i < args.len() {
        let option = match &args[i] {
            Sexp::Keyword(k, _) | Sexp::Symbol(k, _) if k == "use" || k == ":use" => "use",
            Sexp::Keyword(k, _) | Sexp::Symbol(k, _) if k == "export" || k == ":export" => "export",
            other => {
                return Err(EvalError::invalid_form(format!(
                    "defpackage: unexpected argument {}, expected :use or :export",
                    other.kind()
                )));
            }
        };
        i += 1;
        if i >= args.len() {
            return Err(EvalError::invalid_form(
                "defpackage :use/:export expects a list or vector of names",
            ));
        }
        let names = match &args[i] {
            Sexp::List(list, _) | Sexp::Vector(list, _) => list,
            other => {
                return Err(EvalError::invalid_form(format!(
                    "defpackage :{option} expects a list or vector, got {}",
                    other.kind()
                )));
            }
        };
        for name in names {
            match name {
                Sexp::Symbol(s, _) => {
                    if option == "use" {
                        uses.push(s.clone())
                    } else {
                        exports.push(s.clone())
                    }
                }
                Sexp::Keyword(k, _) => {
                    if option == "use" {
                        uses.push(k.clone())
                    } else {
                        exports.push(k.clone())
                    }
                }
                other => {
                    return Err(EvalError::invalid_form(format!(
                        "defpackage :{option} names must be symbols or keywords, got {}",
                        other.kind()
                    )));
                }
            }
        }
        i += 1;
    }

    // Real first-class package (WP-07 slice 2, ADR-024 细则 2): create or
    // update by name in the context package table. Re-declaration
    // replaces the use/export sets and keeps the interned symbols.
    // Re-declaration mints a NEW identity carrying the old interned set
    // over (ADR-024 细则 2): the previous object survives as a value but
    // is no longer the registered name — same discipline as module
    // re-registration.
    let pkg = match engine.find_package(&pkg_name) {
        Some(existing) => {
            let carried = existing.interned();
            let fresh = Gc::new(crate::zos::package::Package::new(pkg_name.clone()));
            for name in carried {
                fresh.intern(&name);
            }
            fresh
        }
        None => Gc::new(crate::zos::package::Package::new(pkg_name.clone())),
    };

    // :use targets must already be registered — a typed error, not a
    // dangling reference.
    let mut used = Vec::with_capacity(uses.len());
    for use_name in &uses {
        let target = engine.find_package(use_name).ok_or_else(|| {
            EvalError::custom(format!(
                "defpackage :{pkg_name} uses :{use_name}, but no package with that name is registered"
            ))
        })?;
        used.push(target);
    }
    for target in &used {
        crate::zos::package::Package::add_use(&pkg, target).map_err(EvalError::custom)?;
    }

    // Exported names are interned here first (declare-then-export).
    for sym_name in &exports {
        pkg.intern(sym_name);
        pkg.export(sym_name).map_err(EvalError::custom)?;
    }

    engine.register_package(pkg.clone());
    Ok(TailResult::Value(Value::Package(pkg)))
}

/// Condition types the legacy `catch` can match. `extract_error_type`
/// produces exactly these names, so a clause naming anything else was a
/// handler that could never fire — a silent dead clause until 0.3 L5,
/// which rejects it at parse time instead.
pub(crate) const CATCH_CONDITION_TYPES: [&str; 6] = [
    "any",
    "error",
    "symbol-not-found",
    "type-error",
    "wrong-arg-count",
    "division-by-zero",
];

fn is_known_condition_type(name: &str) -> bool {
    CATCH_CONDITION_TYPES.contains(&name)
}

/// One parsed catch clause: `(type, binding, handler)`.
/// - `(catch type body...)` — two-element shape; `*error*` carries the
///   message string (historical, kept for compatibility).
/// - `(catch type e body...)` — three-element shape (0.3 L5): `e` binds
///   the error object — a map with `:type` and `:message` — and `*error*`
///   still carries the message string. The three-element parse requires
///   the first position to name a condition type and the second to be a
///   plain symbol, so `(catch any (log v) retry)` — a two-element clause
///   whose handler happens to start with a call — keeps its meaning.
type ParsedCatch = (String, Option<String>, Vec<Sexp>);

fn parse_catch_clause(list: &im::Vector<Sexp>) -> Result<ParsedCatch, EvalError> {
    if list.len() <= 1 {
        // (catch) — matches anything, empty handler: the historical shape.
        return Ok(("any".into(), None, Vec::new()));
    }
    let type_name = match &list[1] {
        Sexp::Symbol(s, _) => s.clone(),
        Sexp::Keyword(k, _) => k.clone(),
        other => {
            return Err(EvalError::invalid_form(format!(
                "catch condition type must be a symbol or keyword, got {}",
                other.kind()
            )));
        }
    };
    if !is_known_condition_type(&type_name) {
        // The `(catch e body...)` trap: a binding name in the type
        // position can never match (extract_error_type never produces
        // it), so the handler was dead code and the error propagated
        // uncaught. Say so instead of failing silently.
        return Err(EvalError::invalid_form(format!(
            "unknown condition type `{type_name}` in catch — known types: {}; \
             to bind the error object write (catch <type> <binding> body...)",
            CATCH_CONDITION_TYPES.join(", ")
        )));
    }
    // Three-element shape: a known type, a plain symbol in the binding
    // position, and at least one body form after it.
    if list.len() >= 4 {
        if let Sexp::Symbol(binding, _) = &list[2] {
            let handler: Vec<Sexp> = list.iter().skip(3).cloned().collect();
            return Ok((type_name, Some(binding.clone()), handler));
        }
    }
    let handler: Vec<Sexp> = list.iter().skip(2).cloned().collect();
    Ok((type_name, None, handler))
}

/// (try body (catch type handler-body))
/// Simple condition handling: evaluate body, catch type signals.
pub fn do_try(
    args: &[Sexp],
    env: &Gc<Env>,
    tail: bool,
    engine: &dyn EvalEngine,
) -> Result<TailResult, EvalError> {
    if args.is_empty() {
        return Err(EvalError::invalid_form("try requires a body"));
    }

    // Parse: (try body (catch type handler-body) ...)
    let body_exprs: Vec<Sexp> = args.iter().cloned().collect();

    // Separate body from catch clauses
    let mut body_end = body_exprs.len();
    let mut catch_clauses: Vec<ParsedCatch> = Vec::new();

    for i in (0..body_exprs.len()).rev() {
        if let Sexp::List(list, _) = &body_exprs[i] {
            if !list.is_empty() {
                if let Sexp::Symbol(s, _) = &list[0] {
                    if s == "catch" {
                        body_end = i;
                        catch_clauses.push(parse_catch_clause(list)?);
                        continue;
                    }
                }
            }
        }
        break;
    }

    // Evaluate body
    let body_slice = &body_exprs[..body_end];
    let result = eval_last_body(body_slice, env, false, engine);
    match result {
        Ok(r) => Ok(r),
        // Restart transfers must reach their binding scope, not legacy catches.
        Err(e @ EvalError::RestartRequested { .. }) => Err(e),
        Err(e) => {
            let error_type = extract_error_type(&e);
            for (catch_type, binding, handler) in &catch_clauses {
                if catch_type == "any" || catch_type == error_type {
                    let catch_env = Gc::new(Env::new(Some(env.clone())));
                    catch_env.set("*error*".into(), Value::String(e.to_string()));
                    if let Some(name) = binding {
                        catch_env.set(name.clone(), error_object(&e));
                    }
                    // The handler runs in the CALLER's tail position, not in
                    // one of its own. Hardcoding `true` made a handler whose
                    // last form is a call return a `TailCall` the caller then
                    // tried to unwrap as a value — a panic instead of a caught
                    // error.
                    return eval_last_body(handler, &catch_env, tail, engine);
                }
            }
            Err(e)
        }
    }
}

/// The error object bound by the three-element catch shape: an inspectable
/// map (`:type` condition category, `:message` rendered error). The message
/// matches what `*error*` carries as a string. `pub(crate)` so the VM's
/// handler dispatch binds the identical object on the compiled face
/// (FIX-CATCH-BIND).
pub(crate) fn error_object(e: &EvalError) -> Value {
    let mut object = im::HashMap::new();
    object.insert(
        Value::Keyword("type".into()),
        Value::String(extract_error_type(e).to_string()),
    );
    object.insert(
        Value::Keyword("message".into()),
        Value::String(e.to_string()),
    );
    Value::Map(object)
}

/// Extract a simplified error type name from an EvalError.
pub(crate) fn extract_error_type(e: &EvalError) -> &'static str {
    match e {
        EvalError::SymbolNotFound(..)
        | EvalError::UndefinedFunction(..)
        | EvalError::FunctionHint(..)
        | EvalError::SpecialFormHint(..) => "symbol-not-found",
        EvalError::TypeError { .. } => "type-error",
        EvalError::WrongArgCount { .. }
        | EvalError::WrongArgCountMin { .. }
        | EvalError::WrongArgCountRange { .. }
        | EvalError::MissingRequiredArg { .. } => "wrong-arg-count",
        EvalError::DivisionByZero { .. } => "division-by-zero",
        EvalError::UnhandledEffect(..) => "unhandled-effect",
        _ => "error",
    }
}

/// (error message) — signal an error condition
pub fn do_error_fn(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    let msg = if args.is_empty() {
        "error".to_string()
    } else {
        format!("{}", args[0])
    };
    // Check if there's a try/catch in the call chain via *in-try* flag
    // For now, just return an error
    Err(EvalError::custom(msg))
}
