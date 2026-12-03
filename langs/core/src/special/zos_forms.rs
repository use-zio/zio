use crate::context::EvalEngine;
use crate::env::Env;
use crate::error::EvalError;
use crate::gc::Gc;
use crate::sexp::Sexp;
use crate::special::{FormDoc, TailResult, eval_last_body};
use crate::value::Function;
use crate::value::Value;
use crate::zos::gf::{GFObject, GenericFunction, Method, MethodQualifier, Specializer};
use crate::zos::object::SlotDefinition;

/// (defclass name superclass slots)
/// superclass: a symbol or nil (for root classes)
/// slots: ((slot-name :initarg :key :accessor fn-name) ...)
pub fn do_defclass(
    args: &[Sexp],
    doc: &FormDoc,
    env: &Gc<Env>,
    engine: &dyn EvalEngine,
) -> Result<TailResult, EvalError> {
    do_defclass_at(args, doc, args.first().and_then(Sexp::span), env, engine)
}

pub fn do_defclass_at(
    args: &[Sexp],
    doc: &FormDoc,
    fallback_span: Option<crate::span::Span>,
    env: &Gc<Env>,
    engine: &dyn EvalEngine,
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

    // (defclass name super slots) or (defclass name (super1 super2) slots)
    let (super_names, slots_idx) = split_class_operands(&args[1..])?;

    // Resolve superclass names to ClassRefs (an unbound name gets a
    // placeholder so the definition can continue).
    let resolved_supers = crate::zos::class::resolve_super_names(env, &super_names);

    // Parse slot definitions
    let slots_idx = slots_idx + 1;
    if slots_idx >= args.len() {
        return Err(EvalError::wrong_arg_count_min(3, args.len()));
    }
    let slots = parse_slot_definitions(&args[slots_idx], fallback_span, env, engine)?;

    // The class identity, the revision chain and the transaction live in
    // the ZOS layer (ADR-068): `defclass` on a name that already denotes
    // a class is a redefinition — a new revision of the same identity,
    // committed as one transaction.
    let class =
        crate::zos::class::define_class(env, &class_name, resolved_supers, slots, doc.clone())?;

    Ok(TailResult::Value(Value::object(Box::new(
        crate::value::ZosInstance::new(class),
    ))))
}

/// (update-class name supers slots migrations)
///
/// The transactional redefinition (ADR-068 决定 1). The diff against the
/// committed revision decides whether the transaction may commit; every
/// incompatible change needs a migration function.
pub fn do_update_class(
    args: &[Sexp],
    doc: &FormDoc,
    env: &Gc<Env>,
    engine: &dyn EvalEngine,
) -> Result<TailResult, EvalError> {
    if args.len() < 4 {
        return Err(EvalError::wrong_arg_count_min(4, args.len()));
    }
    let migrations = eval_migration_map(&args[3], env, engine)?;
    do_update_class_with_migrations(args, migrations, doc, env, engine)
}

/// The transaction with the migration map already evaluated — the
/// instruction face compiles the map and hands the value over.
pub fn do_update_class_with_migrations(
    args: &[Sexp],
    migrations: Vec<(String, Value)>,
    doc: &FormDoc,
    env: &Gc<Env>,
    engine: &dyn EvalEngine,
) -> Result<TailResult, EvalError> {
    do_update_class_with_migrations_at(
        args,
        migrations,
        doc,
        args.first().and_then(Sexp::span),
        env,
        engine,
    )
}

pub fn do_update_class_with_migrations_at(
    args: &[Sexp],
    migrations: Vec<(String, Value)>,
    doc: &FormDoc,
    fallback_span: Option<crate::span::Span>,
    env: &Gc<Env>,
    engine: &dyn EvalEngine,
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
    let (super_names, _) = split_class_operands(&args[1..])?;
    let resolved_supers = crate::zos::class::resolve_super_names(env, &super_names);
    let slots = parse_slot_definitions(&args[2], fallback_span, env, engine)?;

    let class = crate::zos::class::update_class(
        env,
        &class_name,
        resolved_supers,
        slots,
        migrations,
        doc.clone(),
    )?;

    Ok(TailResult::Value(Value::object(Box::new(
        crate::value::ZosInstance::new(class),
    ))))
}

/// Split the `(supers slots)` tail of a class form into the superclass
/// names and the index of the slot list.
fn split_class_operands(tail: &[Sexp]) -> Result<(Vec<String>, usize), EvalError> {
    let mut super_names: Vec<String> = Vec::new();
    let mut slots_idx = 1;
    if let Some(first) = tail.first() {
        match first {
            Sexp::Nil => {}
            Sexp::List(items, _) => {
                for item in items {
                    if let Sexp::Symbol(name, _) = item {
                        super_names.push(name.clone());
                    }
                }
            }
            Sexp::Symbol(name, _) => {
                if tail.len() >= 2 {
                    super_names.push(name.clone());
                } else {
                    // (defclass name slots) — the second operand is the
                    // slot list, not a superclass.
                    slots_idx = 0;
                }
            }
            _ => {
                slots_idx = 0;
            }
        }
    }
    Ok((super_names, slots_idx))
}

/// Parse a slot definition list into slot definitions.
///
/// ADR-085: `:initform <expr>` is stored unevaluated (never evaluated at
/// `defclass` definition time); it is evaluated at `make-instance` time.
fn parse_slot_definitions(
    slots_sexp: &Sexp,
    fallback_span: Option<crate::span::Span>,
    env: &Gc<Env>,
    engine: &dyn EvalEngine,
) -> Result<Vec<SlotDefinition>, EvalError> {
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
        let mut initform = None;
        let mut initform_sexp = None;
        let mut accessor = None;
        let mut type_name = None;
        let mut i = 1;
        while i < slot_items.len() {
            match &slot_items[i] {
                Sexp::Keyword(k, _) | Sexp::Symbol(k, _) if k == "initarg" || k == ":initarg" => {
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
                Sexp::Keyword(k, _) | Sexp::Symbol(k, _) if k == "initform" || k == ":initform" => {
                    i += 1;
                    if i >= slot_items.len() {
                        return Err(EvalError::invalid_form(format!(
                            "slot '{slot_name}' :initform requires an expression"
                        )));
                    }
                    let expr = slot_items[i].clone();
                    initform = Some(Value::from(expr.clone()));
                    initform_sexp = Some(expr);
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
                // ADR-068: the declared slot type. It is advisory (Zio has
                // no static types) but it is part of the class contract:
                // a redefinition that changes it is an incompatible change.
                Sexp::Keyword(k, _) | Sexp::Symbol(k, _) if k == "type" || k == ":type" => {
                    i += 1;
                    if i < slot_items.len() {
                        match &slot_items[i] {
                            Sexp::Symbol(s, _) => type_name = Some(s.clone()),
                            Sexp::Keyword(k, _) => type_name = Some(k.clone()),
                            other => {
                                return Err(EvalError::type_error(
                                    "symbol",
                                    format!("slot type: {}", other.kind()),
                                ));
                            }
                        }
                    }
                    i += 1;
                }
                _ => i += 1,
            }
        }

        let definition_site = slot_sexp.span().or(fallback_span);
        let initform_env = initform.as_ref().map(|_| env.clone());
        // ADR-080: the `;;` block written immediately above a slot form
        // is that slot's documentation.
        let slot_doc = crate::reader::doc::attached(engine, slot_sexp.span());
        slots.push(SlotDefinition {
            name: slot_name,
            initargs,
            initform,
            initform_sexp,
            initform_env,
            definition_site,
            accessor,
            type_name,
            doc: std::cell::RefCell::new(slot_doc),
        });
    }
    Ok(slots)
}

/// Evaluate the migration map of an `update-class` form: slot name →
/// migration function. The function takes the instance's old slot map
/// (keyword keys) and returns the slot's new value.
fn eval_migration_map(
    form: &Sexp,
    env: &Gc<Env>,
    engine: &dyn EvalEngine,
) -> Result<Vec<(String, Value)>, EvalError> {
    let value = engine.eval_expr(form, env, false)?.into_value();
    crate::mvalues::clear();
    match value {
        Value::Nil => Ok(Vec::new()),
        Value::Map(map) => {
            let mut migrations: Vec<(String, Value)> = Vec::new();
            for (key, function) in map {
                let name = match key {
                    Value::Keyword(name) => name,
                    Value::String(name) => name,
                    other => {
                        return Err(EvalError::type_error(
                            "keyword or string",
                            other.value_type(),
                        ));
                    }
                };
                migrations.push((name.clone(), function.clone()));
            }
            migrations.sort_by(|left, right| left.0.cmp(&right.0));
            Ok(migrations)
        }
        other => Err(EvalError::type_error("map", other.value_type())),
    }
}

/// The migration map as the VM face carries it: the compiled map value
/// that the compiler pushed before the class instruction.
pub(crate) fn migration_map_from_value(value: &Value) -> Result<Vec<(String, Value)>, EvalError> {
    match value {
        Value::Nil => Ok(Vec::new()),
        Value::Map(map) => {
            let mut migrations: Vec<(String, Value)> = Vec::new();
            for (key, function) in map {
                let name = match key {
                    Value::Keyword(name) => name,
                    Value::String(name) => name,
                    other => {
                        return Err(EvalError::type_error(
                            "keyword or string",
                            other.value_type(),
                        ));
                    }
                };
                migrations.push((name.clone(), function.clone()));
            }
            migrations.sort_by(|left, right| left.0.cmp(&right.0));
            Ok(migrations)
        }
        other => Err(EvalError::type_error("map", other.value_type())),
    }
}
/// (defgeneric name (params...))
/// Declare a generic function.
pub fn do_defgeneric(
    args: &[Sexp],
    doc: &FormDoc,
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
    // ADR-080: the attached doc is the generic function's *general
    // contract* — the convention that holds for all of its methods.
    *gf.doc.borrow_mut() = doc.clone();
    // A generic function is a callable function-space binding.
    env.set_fn(name, Value::object(Box::new(GFObject::new(gf))));
    Ok(TailResult::Value(Value::Nil))
}

/// (defmethod name (specializer ...) body)
/// (defmethod name :qualifier (specializer ...) body)
/// Add a method to a generic function.
pub fn do_defmethod(
    args: &[Sexp],
    doc: &FormDoc,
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

    // Parse body. A method body with several forms is a SEQUENCE, not a
    // call: the AST face evaluates a body list as a call, so the forms
    // are composed into a `do` form (the compiler face compiles the same
    // sequence).
    let body_exprs = &args[arg_idx..];
    let body = crate::special::patterns::compose_body(&None, body_exprs.to_vec())?;

    // Create a function value for the method body
    let function = Gc::new(Function {
        params: param_names.into_iter().collect(),
        rest_param: None,
        body,
        env: env.clone(),
        compiled: None,
        doc: Default::default(),
    });

    let method = Gc::new(Method {
        specializers,
        qualifier,
        body: function,
        // ADR-080: a method doc is a *method restriction* — it documents
        // this method only and never merges into the generic function's
        // own (general contract) documentation.
        doc: std::cell::RefCell::new(doc.clone()),
    });

    // ADR-081 决定 7: the target resolution has two typed failures —
    // the name is not bound at all, or it is bound to something that is
    // not a generic function (the message then points at `defgeneric`).
    let gf = crate::zos::gf::resolve_method_target(env, &gf_name)?;
    gf.add_method(method);
    Ok(TailResult::Value(Value::Nil))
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
pub(crate) const CATCH_CONDITION_TYPES: [&str; 7] = [
    "any",
    "error",
    "symbol-not-found",
    "uninitialized-binding",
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

    // Separate body from catch clauses
    let mut body_end = args.len();
    let mut catch_clauses: Vec<ParsedCatch> = Vec::new();

    for i in (0..args.len()).rev() {
        if let Sexp::List(list, _) = &args[i] {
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
    let result = eval_last_body(&args[..body_end], env, false, engine);
    match result {
        Ok(r) => Ok(r),
        // Restart transfers must reach their binding scope, not legacy catches.
        Err(e @ EvalError::RestartRequested { .. }) => Err(e),
        Err(e) => {
            let error_type = extract_error_type(&e);
            for (catch_type, binding, handler) in catch_clauses.iter().rev() {
                if catch_type == "any" || catch_type == error_type {
                    let catch_env = Gc::new(Env::new(Some(env.clone())));
                    catch_env.mark_frame();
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
        Value::String(error_object_type(e).to_string()),
    );
    object.insert(
        Value::Keyword("message".into()),
        Value::String(e.to_string()),
    );
    // ADR-067: the typed self-deref deadlock names the future it is
    // about (`{:type :deadlock :future <id>}`).
    if let EvalError::FutureDeadlock { future, .. } = e {
        object.insert(
            Value::Keyword("future".into()),
            Value::Integer(*future as i64),
        );
    }
    Value::Map(object)
}

/// The `:type` the error object carries.
///
/// It is the catch *category* for every error but one: ADR-067's typed
/// self-deref deadlock is inspectable as `{:type :deadlock …}` while its
/// catch category stays `error` — R-ERR-05's seven named categories do not
/// include deadlock, so `(catch deadlock …)` remains an unknown category.
fn error_object_type(e: &EvalError) -> &'static str {
    match e {
        EvalError::FutureDeadlock { .. } => "deadlock",
        other => extract_error_type(other),
    }
}

/// Extract a simplified error type name from an EvalError.
pub(crate) fn extract_error_type(e: &EvalError) -> &'static str {
    match e {
        EvalError::SymbolNotFound(..)
        | EvalError::GenericFunctionNotFound(..)
        | EvalError::UndefinedFunction(..)
        | EvalError::FunctionHint(..)
        | EvalError::HeadValueHint(..)
        | EvalError::SpecialFormHint(..) => "symbol-not-found",
        EvalError::UninitializedBinding { .. } => "uninitialized-binding",
        EvalError::TypeError { .. } | EvalError::NotAGenericFunction { .. } => "type-error",
        EvalError::WrongArgCount { .. }
        | EvalError::WrongArgCountMin { .. }
        | EvalError::WrongArgCountRange { .. }
        | EvalError::MissingRequiredArg { .. } => "wrong-arg-count",
        EvalError::DivisionByZero { .. } => "division-by-zero",
        EvalError::UnhandledEffect(..) => "unhandled-effect",
        // P0-5 ②: the two Gate-3 ownership diagnostics are their own
        // catch categories (independent of the escape exception).
        EvalError::EffectContinuationWrongRun { .. } => "effect-continuation-wrong-run",
        EvalError::EffectContinuationWrongFiber { .. } => "effect-continuation-wrong-fiber",
        // P1-7: compile-time diagnostics reach a runtime catch table only
        // through a misuse path; the envelope keeps the specific category
        // on the error text itself.
        EvalError::CompilerDiagnostic { category, .. } => category.as_str(),
        EvalError::PerformRequest(_) => "error",
        // ADR-067: the typed self-deref deadlock. Its *catch category* is
        // `error` (the seven named R-ERR-05 categories do not include
        // deadlock); the deadlock's own type rides the error object (see
        // `error_object_type`).
        EvalError::FutureDeadlock { .. } => "error",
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
