use std::collections::VecDeque;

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
use std::cell::RefCell;
use std::collections::HashMap;

/// Scoped documentation + span metadata captured from a macro call site
/// (`defclass`, `update-class`, `defgeneric`, `defmethod`) on the AST face
/// before macro expansion erases source spans into quoted data values.
#[derive(Clone, Default)]
pub struct PendingZosDocs {
    pub form_doc: FormDoc,
    pub slot_docs: HashMap<String, crate::doc::Doc>,
    pub fallback_span: Option<crate::span::Span>,
}

thread_local! {
    static PENDING_ZOS_DOCS: RefCell<Option<PendingZosDocs>> = const { RefCell::new(None) };
}

pub struct PendingZosDocGuard {
    previous: Option<PendingZosDocs>,
}

impl Drop for PendingZosDocGuard {
    fn drop(&mut self) {
        PENDING_ZOS_DOCS.with(|cell| {
            *cell.borrow_mut() = self.previous.take();
        });
    }
}

pub fn take_pending_zos_docs() -> Option<PendingZosDocs> {
    PENDING_ZOS_DOCS.with(|cell| cell.borrow_mut().take())
}

pub fn push_pending_zos_docs(
    first: &Sexp,
    args: &[Sexp],
    call_span: Option<crate::span::Span>,
    engine: &dyn EvalEngine,
) -> Option<PendingZosDocGuard> {
    let Sexp::Symbol(head, _) = first else {
        return None;
    };
    if !matches!(
        head.as_str(),
        "defclass" | "update-class" | "defgeneric" | "defmethod"
    ) {
        return None;
    }
    let form_doc = if head == "update-class" {
        None
    } else {
        crate::reader::doc::attached(engine, call_span)
    };
    let mut slot_docs = HashMap::new();
    if matches!(head.as_str(), "defclass" | "update-class") {
        if let Some(slots_sexp) = args.get(2) {
            let slot_items: Vec<&Sexp> = match slots_sexp {
                Sexp::List(l, _) | Sexp::Vector(l, _) => l.iter().collect(),
                _ => Vec::new(),
            };
            for slot_sexp in slot_items {
                let slot_name = match slot_sexp {
                    Sexp::Symbol(name, _) => Some(name.clone()),
                    Sexp::List(l, _) => match l.front() {
                        Some(Sexp::Symbol(name, _)) => Some(name.clone()),
                        _ => None,
                    },
                    _ => None,
                };
                if let (Some(name), Some(doc)) = (
                    slot_name,
                    crate::reader::doc::attached(engine, slot_sexp.span()),
                ) {
                    slot_docs.insert(name, doc);
                }
            }
        }
    }
    let pending = PendingZosDocs {
        form_doc,
        slot_docs,
        fallback_span: call_span.or_else(|| args.first().and_then(Sexp::span)),
    };
    let previous = PENDING_ZOS_DOCS.with(|cell| cell.borrow_mut().replace(pending));
    Some(PendingZosDocGuard { previous })
}

/// (defclass name superclass slots)
/// superclass: a symbol or nil (for root classes)
/// slots: ((slot-name :initarg :key :accessor fn-name) ...)
#[allow(dead_code)]
pub fn do_defclass(
    args: &[Sexp],
    doc: &FormDoc,
    env: &Gc<Env>,
    engine: &dyn EvalEngine,
) -> Result<TailResult, EvalError> {
    do_defclass_at(
        args,
        doc,
        args.first().and_then(Sexp::span),
        env,
        engine,
        None,
    )
}

pub fn do_defclass_at(
    args: &[Sexp],
    doc: &FormDoc,
    fallback_span: Option<crate::span::Span>,
    env: &Gc<Env>,
    engine: &dyn EvalEngine,
    predicates: Option<&mut VecDeque<Value>>,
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
    // R-MOD-13 遮蔽登记: the unified user-definition gate — a top-level
    // class definition over an unshadowed import is refused before the
    // class identity commits.
    env.check_definition_shadow(&class_name)?;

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
    let slots = parse_slot_definitions(&args[slots_idx], fallback_span, env, engine, predicates)?;

    // The class identity, the revision chain and the transaction live in
    // the ZOS layer (ADR-068): `defclass` on a name that already denotes
    // a class is a redefinition — a new revision of the same identity,
    // committed as one transaction.
    let options = parse_class_options(args, slots_idx + 1, env)?;
    let class = crate::zos::class::define_class(
        env,
        &class_name,
        resolved_supers,
        slots,
        doc.clone(),
        options.metaclass,
        options.sealed,
        engine,
    )?;

    Ok(TailResult::Value(Value::object(Box::new(
        crate::value::ZosInstance::new(class),
    ))))
}

/// (update-class name supers slots migrations)
///
/// The transactional redefinition (ADR-068 决定 1). The diff against the
/// committed revision decides whether the transaction may commit; every
/// incompatible change needs a migration function.
#[allow(dead_code)]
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
    do_update_class_with_migrations_at(
        args,
        migrations,
        doc,
        args.first().and_then(Sexp::span),
        env,
        engine,
        None,
    )
}

/// The transaction with the migration map already evaluated — the
/// instruction face compiles the map and hands the value over.
pub fn do_update_class_with_migrations_at(
    args: &[Sexp],
    migrations: Vec<(String, Value)>,
    doc: &FormDoc,
    fallback_span: Option<crate::span::Span>,
    env: &Gc<Env>,
    engine: &dyn EvalEngine,
    predicates: Option<&mut VecDeque<Value>>,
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
    // R-MOD-13 遮蔽登记: the unified user-definition gate.
    env.check_definition_shadow(&class_name)?;
    let (super_names, _) = split_class_operands(&args[1..])?;
    let resolved_supers = crate::zos::class::resolve_super_names(env, &super_names);
    let slots = parse_slot_definitions(&args[2], fallback_span, env, engine, predicates)?;

    let class = crate::zos::class::update_class(
        env,
        &class_name,
        resolved_supers,
        slots,
        migrations,
        doc.clone(),
        None,
        engine,
    )?;

    Ok(TailResult::Value(Value::object(Box::new(
        crate::value::ZosInstance::new(class),
    ))))
}

thread_local! {
    static PENDING_SLOT_DOCS: RefCell<HashMap<String, crate::doc::Doc>> = RefCell::new(HashMap::new());
}

pub fn do_defclass_with_docs(
    args: &[Sexp],
    pending: Option<PendingZosDocs>,
    env: &Gc<Env>,
    engine: &dyn EvalEngine,
) -> Result<Value, EvalError> {
    let (doc, fallback_span, slot_docs) = match pending {
        Some(p) => (p.form_doc, p.fallback_span, p.slot_docs),
        None => (None, args.first().and_then(Sexp::span), HashMap::new()),
    };
    let prev = PENDING_SLOT_DOCS.with(|cell| std::mem::replace(&mut *cell.borrow_mut(), slot_docs));
    let res = do_defclass_at(args, &doc, fallback_span, env, engine, None);
    PENDING_SLOT_DOCS.with(|cell| *cell.borrow_mut() = prev);
    Ok(res?.into_value())
}

pub fn do_update_class_with_docs(
    args: &[Sexp],
    migrations: Vec<(String, Value)>,
    pending: Option<PendingZosDocs>,
    env: &Gc<Env>,
    engine: &dyn EvalEngine,
) -> Result<Value, EvalError> {
    let (doc, fallback_span, slot_docs) = match pending {
        Some(p) => (p.form_doc, p.fallback_span, p.slot_docs),
        None => (None, args.first().and_then(Sexp::span), HashMap::new()),
    };
    let prev = PENDING_SLOT_DOCS.with(|cell| std::mem::replace(&mut *cell.borrow_mut(), slot_docs));
    let res = do_update_class_with_migrations_at(
        args,
        migrations,
        &doc,
        fallback_span,
        env,
        engine,
        None,
    );
    PENDING_SLOT_DOCS.with(|cell| *cell.borrow_mut() = prev);
    Ok(res?.into_value())
}

/// `(make-class name supers slots &opt options)` — the AST face's
/// dispatch for the R-NOTA-16 public constructor.
///
/// The arguments arrive UNEVALUATED (the special-form contract) and are
/// evaluated here, in the caller's lexical environment: the class
/// definition's environment IS the definition site, so a slot `:type`
/// predicate may capture a `let`/`flet` local and ADR-093 L1 resolves
/// that capture at the definition site. A native builtin could not do
/// this — it only ever sees the engine root env.
///
/// The doc and the per-slot docs come from the pending table the macro
/// layer captured at the call site.
pub fn do_make_class(
    args: &[Sexp],
    env: &Gc<Env>,
    engine: &dyn EvalEngine,
) -> Result<TailResult, EvalError> {
    if args.len() < 3 || args.len() > 4 {
        return Err(EvalError::wrong_arg_count_range(3, 4, args.len()));
    }
    // The class name is a symbol, not an evaluated value: the public
    // primitive's contract keeps it as data.
    let mut sexps = Vec::with_capacity(4);
    sexps.push(eval_data_arg(&args[0], env, engine)?);
    sexps.push(eval_data_arg(&args[1], env, engine)?);
    sexps.push(eval_data_arg(&args[2], env, engine)?);
    if let Some(opts) = args.get(3) {
        match eval_data_arg(opts, env, engine)? {
            Sexp::Nil => {}
            Sexp::List(items, _) | Sexp::Vector(items, _) => {
                for item in items.iter() {
                    sexps.push(item.clone());
                }
            }
            other => {
                return Err(EvalError::type_error(
                    "list or vector",
                    format!("class options: {}", other.kind()),
                ));
            }
        }
    }
    let pending = take_pending_zos_docs();
    let (doc, fallback_span, slot_docs) = match pending {
        Some(p) => (p.form_doc, p.fallback_span, p.slot_docs),
        None => (None, None, HashMap::new()),
    };
    let prev = PENDING_SLOT_DOCS.with(|cell| std::mem::replace(&mut *cell.borrow_mut(), slot_docs));
    let res = do_defclass_at(&sexps, &doc, fallback_span, env, engine, None);
    PENDING_SLOT_DOCS.with(|cell| *cell.borrow_mut() = prev);
    res
}

/// `(update-class! name supers slots migrations)` — the AST face's
/// dispatch for the R-NOTA-17 public transactional redefinition.
pub fn do_update_class_bang(
    args: &[Sexp],
    env: &Gc<Env>,
    engine: &dyn EvalEngine,
) -> Result<TailResult, EvalError> {
    if args.len() != 4 {
        return Err(EvalError::wrong_arg_count(4, args.len()));
    }
    let sexps = vec![
        eval_data_arg(&args[0], env, engine)?,
        eval_data_arg(&args[1], env, engine)?,
        eval_data_arg(&args[2], env, engine)?,
    ];
    let migrations = eval_migration_map(&args[3], env, engine)?;
    let pending = take_pending_zos_docs();
    let (doc, fallback_span, slot_docs) = match pending {
        Some(p) => (p.form_doc, p.fallback_span, p.slot_docs),
        None => (None, None, HashMap::new()),
    };
    let prev = PENDING_SLOT_DOCS.with(|cell| std::mem::replace(&mut *cell.borrow_mut(), slot_docs));
    let res = do_update_class_with_migrations_at(
        &sexps,
        migrations,
        &doc,
        fallback_span,
        env,
        engine,
        None,
    );
    PENDING_SLOT_DOCS.with(|cell| *cell.borrow_mut() = prev);
    res
}

/// Evaluate one class-form operand and lower it back to a data form.
///
/// The operands are quoted by the `defclass` / `update-class` macros, so
/// the evaluation yields the DATA the class contract is written in
/// (class names, superclass names, slot shapes) — and the value is
/// lowered back to a form so the class definition reads it exactly as
/// the retired `%defclass` read its own arguments.
fn eval_data_arg(arg: &Sexp, env: &Gc<Env>, engine: &dyn EvalEngine) -> Result<Sexp, EvalError> {
    let value = engine.eval_expr(arg, env, false)?.into_value();
    crate::macros::value_to_sexp(&value)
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

struct ClassOptions {
    metaclass: Option<crate::zos::object::ClassRef>,
    sealed: bool,
}

/// The class-option tail of a `defclass` form: `(keyword value…)` forms
/// after the slot list. Supports `(:metaclass MC)` (ADR-011) and
/// `(:sealed true|false)` (ADR-011 D5); unknown options are rejected.
fn parse_class_options(
    args: &[Sexp],
    from: usize,
    env: &Gc<Env>,
) -> Result<ClassOptions, EvalError> {
    let mut metaclass = None;
    let mut sealed: Option<bool> = None;
    for option in &args[from.min(args.len())..] {
        let Sexp::List(items, _) = option else {
            return Err(EvalError::invalid_form(format!(
                "class option must be a (keyword value…) form: {}",
                option.kind()
            )));
        };
        match items.iter().next() {
            Some(Sexp::Keyword(keyword, _)) if keyword == "metaclass" => {
                let Some(Sexp::Symbol(name, _)) = items.get(1) else {
                    return Err(EvalError::invalid_form("(:metaclass MC) names a class"));
                };
                if metaclass.is_some() {
                    return Err(EvalError::invalid_form(
                        ":metaclass given twice in one defclass",
                    ));
                }
                metaclass = Some(crate::zos::class::resolve_metaclass(env, name)?);
            }
            Some(Sexp::Keyword(keyword, _)) if keyword == "sealed" => {
                if items.len() != 2 {
                    return Err(EvalError::invalid_form(
                        "(:sealed bool) requires true or false",
                    ));
                }
                let Some(Sexp::Boolean(flag)) = items.get(1) else {
                    return Err(EvalError::invalid_form(
                        "(:sealed bool) requires true or false",
                    ));
                };
                if sealed.is_some() {
                    return Err(EvalError::invalid_form(
                        ":sealed given twice in one defclass",
                    ));
                }
                sealed = Some(*flag);
            }
            _ => {
                return Err(EvalError::invalid_form(format!(
                    "unknown class option: {}",
                    option.kind()
                )));
            }
        }
    }
    Ok(ClassOptions {
        metaclass,
        sealed: sealed.unwrap_or(false),
    })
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
    mut predicates: Option<&mut VecDeque<Value>>,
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
        // ADR-089: a bare symbol slot `x` is exactly `(x)`.
        let owned_items: Vec<Sexp>;
        let slot_items: &[Sexp] = match slot_sexp {
            Sexp::List(l, _) => {
                owned_items = l.iter().cloned().collect();
                &owned_items
            }
            Sexp::Symbol(_, _) => {
                owned_items = vec![slot_sexp.clone()];
                &owned_items
            }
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

        let mut initargs: Vec<String> = Vec::new();
        let mut arg_given = false;
        // ADR-089: `:arg nil` bars the constructor argument outright.
        let mut arg_banned = false;
        let mut initform = None;
        let mut initform_sexp = None;
        let mut accessor = None;
        let mut reader = None;
        let mut writer = None;
        let mut scope = crate::zos::object::SlotScope::Instance;
        let mut required = false;
        let mut readonly = false;
        let mut type_name = None;
        let mut type_form: Option<Value> = None;
        // A keyword/symbol option name; keyword values carry the option
        // text either with or without the leading colon.
        fn name_of(sexp: &Sexp) -> Option<&str> {
            match sexp {
                Sexp::Keyword(k, _) | Sexp::Symbol(k, _) => Some(k.trim_start_matches(':')),
                _ => None,
            }
        }
        let mut i = 1;
        while i < slot_items.len() {
            let Some(option) = name_of(&slot_items[i]) else {
                i += 1;
                continue;
            };
            match option {
                // Legacy spelling (ADR-089 兼容别名): `:initarg`.
                "initarg" => {
                    arg_given = true;
                    i += 1;
                    if i < slot_items.len() {
                        if let Some(arg) = name_of(&slot_items[i]) {
                            initargs.push(arg.to_string());
                        }
                    }
                    i += 1;
                }
                // ADR-089: `:arg :k` / `:arg [:k1 :k2]` / `:arg nil`.
                "arg" => {
                    arg_given = true;
                    i += 1;
                    if i < slot_items.len() {
                        match &slot_items[i] {
                            Sexp::Nil => arg_banned = true,
                            Sexp::Keyword(_, _) | Sexp::Symbol(_, _) => {
                                initargs.push(
                                    name_of(&slot_items[i]).expect("checked above").to_string(),
                                );
                            }
                            Sexp::List(items, _) | Sexp::Vector(items, _) => {
                                for item in items {
                                    if let Some(arg) = name_of(item) {
                                        initargs.push(arg.to_string());
                                    } else {
                                        return Err(EvalError::type_error(
                                            "keyword or symbol",
                                            format!(
                                                "slot '{slot_name}' :arg list item: {}",
                                                item.kind()
                                            ),
                                        ));
                                    }
                                }
                            }
                            other => {
                                return Err(EvalError::type_error(
                                    "keyword, symbol, list or nil",
                                    format!("slot '{slot_name}' :arg: {}", other.kind()),
                                ));
                            }
                        }
                    }
                    i += 1;
                }
                // ADR-089 alias: `:init` (classical `:initform`).
                "init" | "initform" => {
                    i += 1;
                    if i >= slot_items.len() {
                        return Err(EvalError::invalid_form(format!(
                            "slot '{slot_name}' :init requires an expression"
                        )));
                    }
                    let expr = slot_items[i].clone();
                    initform = Some(Value::from(expr.clone()));
                    initform_sexp = Some(expr);
                    i += 1;
                }
                // ADR-089: `:scope :instance` (default) / `:scope :class`;
                // classical `:allocation` is the compat alias.
                "scope" | "allocation" => {
                    i += 1;
                    if i < slot_items.len() {
                        match name_of(&slot_items[i]) {
                            Some("instance") => scope = crate::zos::object::SlotScope::Instance,
                            Some("class") => scope = crate::zos::object::SlotScope::Class,
                            other => {
                                return Err(EvalError::invalid_form(format!(
                                    "slot '{slot_name}' :scope expects :instance or :class, got {other:?}"
                                )));
                            }
                        }
                    }
                    i += 1;
                }
                // ADR-089: `:required true` / `:readonly true`.
                "required" | "readonly" => {
                    i += 1;
                    if i < slot_items.len() {
                        let flag = match &slot_items[i] {
                            Sexp::Boolean(b) => *b,
                            other => match name_of(other) {
                                Some("true") => true,
                                Some("false") => false,
                                _ => {
                                    return Err(EvalError::type_error(
                                        "boolean",
                                        format!("slot '{slot_name}' :{option}: {}", other.kind()),
                                    ));
                                }
                            },
                        };
                        if option == "required" {
                            required = flag;
                        } else {
                            readonly = flag;
                        }
                    }
                    i += 1;
                }
                // ADR-089: classic accessor naming, retained on the
                // definition (the default surface stays slot-value /
                // set-slot! — no extra named function is generated).
                "accessor" | "reader" | "writer" => {
                    i += 1;
                    if i < slot_items.len() {
                        if let Sexp::Symbol(s, _) = &slot_items[i] {
                            match option {
                                "accessor" => accessor = Some(s.clone()),
                                "reader" => reader = Some(s.clone()),
                                _ => writer = Some(s.clone()),
                            }
                        }
                    }
                    i += 1;
                }
                // ADR-093 L1: the declared slot type — a leaf name (kept
                // as a symbol for judgment-time resolution) or a
                // combinator form (`(Where Integer (fn (n) …))` …),
                // resolved once at the definition site below. The
                // declaration stays part of the class contract: a
                // redefinition that changes it is an incompatible change
                // (ADR-068 决定 1).
                "type" => {
                    i += 1;
                    if i < slot_items.len() {
                        match &slot_items[i] {
                            Sexp::Symbol(name, _) => {
                                type_name = Some(name.clone());
                                type_form = Some(Value::Symbol((name.clone()).into()));
                            }
                            Sexp::Keyword(name, _) => {
                                let name = name.trim_start_matches(':').to_string();
                                type_name = Some(name.clone());
                                type_form = Some(Value::Symbol((name).into()));
                            }
                            Sexp::List(..) => {
                                let form = Value::from(slot_items[i].clone());
                                type_name = Some(crate::builtins::types::render_descriptor(&form));
                                type_form = Some(form);
                            }
                            other => {
                                return Err(EvalError::type_error(
                                    "symbol or type form",
                                    format!("slot '{slot_name}' :type: {}", other.kind()),
                                ));
                            }
                        }
                    }
                    i += 1;
                }
                _ => i += 1,
            }
        }

        // ADR-089: an explicit `:arg` (or `:initarg`) spec is the whole
        // constructor surface of the slot; without one the initarg is
        // auto-inferred as `:<slot-name>`.
        if !arg_given {
            initargs.push(slot_name.clone());
        }

        // ADR-093 L1: resolve the declared type ONCE, at the definition
        // site — leaves keep their name, `Where` predicate positions are
        // captured into callables over this environment. The VM face
        // materializes each predicate from its compiled zero-arg
        // factory instead: a `let`-local a predicate reads is a
        // compiled register, not an `Env` binding, so the raw form
        // cannot be re-evaluated at the class handler.
        let type_spec = match (&type_form, predicates.as_deref_mut()) {
            (Some(form), Some(factories)) => Some(crate::zos::slot_type::resolve_with_predicates(
                form, env, engine, factories,
            )?),
            (Some(form), None) => Some(crate::zos::slot_type::resolve(form, env, engine)?),
            (None, _) => None,
        };
        let type_env = type_form.as_ref().map(|_| env.clone());
        let initform_env = initform.as_ref().map(|_| env.clone());
        let definition_site = slot_sexp.span().or(fallback_span);
        // ADR-080: the `;;` block written immediately above a slot form
        // is that slot's documentation.
        let slot_doc = crate::reader::doc::attached(engine, slot_sexp.span())
            .or_else(|| PENDING_SLOT_DOCS.with(|cell| cell.borrow().get(&slot_name).cloned()));
        slots.push(SlotDefinition {
            name: slot_name,
            initargs,
            initform,
            initform_sexp,
            initform_env,
            definition_site,
            accessor,
            reader,
            writer,
            arg_banned,
            arg_given,
            scope,
            required,
            readonly,
            type_name,
            type_env,
            type_spec,
            doc: std::cell::RefCell::new(slot_doc),
        });
    }
    Ok(slots)
}

/// Evaluate the migration map of an `update-class` form: slot name →
/// migration function. The function takes the instance's old slot map
/// (keyword keys) and returns the slot's new value.
#[allow(dead_code)]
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
            for (key, function) in map.iter() {
                let name = match key {
                    Value::Keyword(name) => name.to_string(),
                    Value::String(name) => name.to_string(),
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
            for (key, function) in map.iter() {
                let name = match key {
                    Value::Keyword(name) => name.to_string(),
                    Value::String(name) => name.to_string(),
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
    // R-MOD-13 遮蔽登记: the unified user-definition gate — a generic
    // function definition over an unshadowed import is refused before
    // the function-space binding installs.
    env.check_definition_shadow(&name)?;

    // Validate before publishing the generic. Introspection keeps source
    // names, never the fresh temporaries introduced by destructuring.
    let items = super::parameter_table(&args[1])?;
    super::patterns::parse_param_items(&items, false)?;
    let lambda_list = items
        .iter()
        .map(|item| match item {
            Sexp::Symbol(s, _) => s.clone(),
            _ => "<param>".into(),
        })
        .collect();

    let gf = GenericFunction::new(name.clone(), lambda_list);
    for opt in &args[2..] {
        if let Sexp::List(items, _) = opt
            && items.len() >= 2
            && matches!(&items[0], Sexp::Keyword(k, _) if k == "method-combination" || k == ":method-combination")
        {
            let combo_name = match &items[1] {
                Sexp::Symbol(s, _) => s.as_str(),
                Sexp::Keyword(k, _) => k.strip_prefix(':').unwrap_or(k.as_str()),
                other => {
                    return Err(EvalError::type_error(
                        "method combination name",
                        other.kind(),
                    ));
                }
            };
            let combo = if combo_name == "standard" {
                None
            } else if let Some(Value::Object(cell)) = env.get_method_combination(combo_name)
                && let Some(c) = crate::zos::gf::method_combination_shared(cell.inner())
            {
                Some(c)
            } else if let Some(builtin) =
                crate::zos::gf::MethodCombination::builtin_short(combo_name)
            {
                Some(Gc::new(builtin))
            } else {
                return Err(EvalError::invalid_form(format!(
                    "unknown method combination: {combo_name}"
                )));
            };
            gf.set_method_combination(combo);
        }
    }
    // ADR-080: the attached doc is the generic function's *general
    // contract* — the convention that holds for all of its methods.
    *gf.doc.borrow_mut() = doc.clone();
    // A generic function is a callable function-space binding.
    env.set_fn(name, Value::object(Box::new(GFObject::new(gf))));
    Ok(TailResult::Value(Value::Nil))
}

/// The AST needs both the binding name and the dispatch specializer. The
/// VM already has compiled parameters but must validate the same shape.
pub(crate) fn method_parameter(spec: &Sexp) -> Result<(&str, Specializer), EvalError> {
    match spec {
        Sexp::Symbol(name, _) => return Ok((name, Specializer::T)),
        Sexp::List(pair, _) if pair.len() == 2 => {
            if let Sexp::Symbol(name, _) = &pair[0] {
                let parsed = Specializer::from_sexp(&pair[1])?;
                return Ok((name, parsed));
            }
        }
        _ => {}
    }
    Err(EvalError::invalid_form(format!(
        "invalid specializer: {spec}"
    )))
}

/// (defmethod name (specializer ...) body)
/// (defmethod name :qualifier (specializer ...) body)
/// (defmethod name (specializer ...) :in Layer body)
/// (defmethod name :qualifier (specializer ...) :in Layer body)
/// Add a method to a generic function. ADR-089 决定 2: `:in Layer`
/// (AFTER the specializer list — the official source shape) hangs the
/// method into the LAYER's own table — the generic function's
/// base method table is never modified (基础 GF 隔离).
#[allow(dead_code)]
pub fn do_defmethod(
    args: &[Sexp],
    doc: &FormDoc,
    env: &Gc<Env>,
    engine: &dyn EvalEngine,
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

    // Check for qualifier after gf name. A `:in` in the qualifier
    // position is the pinned misplacement: the official ADR-089 source
    // shape puts `:in Layer` AFTER the specializer list.
    let mut arg_idx = 1;
    if matches!(&args[arg_idx], Sexp::Keyword(k, _) if k == "in" || k == ":in") {
        return Err(EvalError::invalid_form(
            "defmethod :in follows the specializer list: (defmethod gf qualifier? (specs...) :in Layer body...)",
        ));
    }
    let qualifier = match &args[arg_idx] {
        Sexp::Keyword(k, _) => {
            arg_idx = 2;
            MethodQualifier::from_keyword_str(k)
        }
        _ => MethodQualifier::Primary,
    };

    // Parse specializers: (shape) or ((name type) ...)
    let specializers_sexp = &args[arg_idx];
    arg_idx += 1;
    let specializer_list = super::parameter_table(specializers_sexp)?;

    // ADR-089 决定 2: the optional `:in Layer` marker AFTER the
    // specializer list (the official source shape). The layer is named
    // by an expression that must evaluate to a layer value.
    let mut layer: Option<u32> = None;
    if matches!(args.get(arg_idx), Some(Sexp::Keyword(k, _)) if k == "in" || k == ":in") {
        let layer_expr = args
            .get(arg_idx + 1)
            .ok_or_else(|| EvalError::invalid_form("defmethod :in requires a layer name"))?;
        let layer_value = engine.eval_expr(layer_expr, env, false)?.into_value();
        layer = Some(crate::zos::layer::LayerObject::layer_id(&layer_value)?);
        arg_idx += 2;
    }

    let mut specializers = Vec::with_capacity(specializer_list.len());
    let mut param_names = Vec::with_capacity(specializer_list.len());
    for item in &specializer_list {
        let (name, specializer) = method_parameter(item)?;
        param_names.push(name.to_owned());
        specializers.push(specializer);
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
        definition_site: std::cell::RefCell::new(None),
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
    crate::zos::gf::register_method(gf, layer, method)?;
    Ok(TailResult::Value(Value::Nil))
}
/// (call-next-method) → value
/// Calls the next method in the method combination chain.
/// Must be called from within a method body bound to a GF dispatch.
#[allow(dead_code)]
pub fn do_call_next_method(
    args: &[Sexp],
    env: &Gc<Env>,
    engine: &dyn EvalEngine,
) -> Result<TailResult, EvalError> {
    let mut evaled = Vec::with_capacity(args.len());
    for arg in args {
        evaled.push(engine.eval_expr(arg, env, false)?.into_value());
    }
    match env.get("*next-method*") {
        Some(Value::NativeFunction(nf)) => {
            let result = nf.call(&evaled, engine)?;
            Ok(TailResult::Value(result))
        }
        Some(_) => Err(EvalError::custom("*next-method* is not a function")),
        None => Err(EvalError::custom(
            "no next method available (call-next-method outside method)",
        )),
    }
}
/// Condition types the legacy `catch` can match. `extract_error_type`
/// produces exactly these names, so a clause naming anything else was a
/// handler that could never fire — a silent dead clause until 0.3 L5,
/// which rejects it at parse time instead.
pub(crate) const CATCH_CONDITION_TYPES: [&str; 10] = [
    "any",
    "error",
    "symbol-not-found",
    "uninitialized-binding",
    "type-error",
    "wrong-arg-count",
    "division-by-zero",
    // ADR-088 §5.1: the cleanup's suspension refusal during a
    // cancellation unwind is its own typed category — the cleanup may
    // handle it, and the unwind keeps closing the remaining extents.
    "cleanup-suspension-refused",
    // ADR-088 §5.1 / ADR-091 §2.3: the exclusive-resource extent's
    // release token refuses a post-release continuation re-entry at the
    // boundary, and an illegal `:cleanup` × `:reentry` combination is
    // refused at install — each its own typed category.
    "continuation-reentered-released-resource",
    "invalid-extent-option-combination",
];
fn is_known_condition_type(name: &str) -> bool {
    CATCH_CONDITION_TYPES.contains(&name)
}

/// One parsed catch clause: the selector, the optional binding, the handler.
/// - `(catch type body...)` — two-element shape; `*error*` carries the
///   message string (historical, kept for compatibility).
/// - `(catch type e body...)` — three-element shape (0.3 L5): `e` binds
///   the error object — a map with `:type` and `:message` — and `*error*`
///   still carries the message string. The three-element parse requires
///   the first position to name a condition type and the second to be a
///   plain symbol, so `(catch any (log v) retry)` — a two-element clause
///   whose handler happens to start with a call — keeps its meaning.
///   ADR-087 决定 2: the first position may also be a CLASS selector — any
///   name outside the frozen R-ERR-05 category list. It resolves as an
///   ordinary value (a lexical class value keeps value resolution; never a
///   compile-time eval) ONCE per try evaluation, before the protected body.
enum CatchSelector {
    Category(String),
    Class(Sexp),
}

type ParsedCatch = (CatchSelector, Option<String>, Vec<Sexp>);

fn parse_catch_clause(list: &im::Vector<Sexp>) -> Result<ParsedCatch, EvalError> {
    if list.len() <= 1 {
        // (catch) — matches anything, empty handler: the historical shape.
        return Ok((CatchSelector::Category("any".into()), None, Vec::new()));
    }
    let selector = match &list[1] {
        Sexp::Symbol(s, _) => {
            if is_known_condition_type(s) {
                CatchSelector::Category(s.clone())
            } else {
                // ADR-087 决定 2: an unknown name is a CLASS selector, not
                // a dead category clause. A class the Error root does not
                // back is refused when the selector resolves (before the
                // protected body), so a typo'd category still fails loudly
                // — at install, with the selector's own resolution error.
                CatchSelector::Class(list[1].clone())
            }
        }
        Sexp::Keyword(k, _) => {
            if is_known_condition_type(k) {
                CatchSelector::Category(k.clone())
            } else {
                // A keyword never resolves to a class object; the install
                // rejects it with the typed selector error.
                CatchSelector::Class(list[1].clone())
            }
        }
        other => {
            return Err(EvalError::invalid_form(format!(
                "catch condition type must be a symbol or keyword, got {}",
                other.kind()
            )));
        }
    };
    // Three-element shape: a known type, a plain symbol in the binding
    // position, and at least one body form after it.
    if list.len() >= 4 {
        if let Sexp::Symbol(binding, _) = &list[2] {
            let handler: Vec<Sexp> = list.iter().skip(3).cloned().collect();
            return Ok((selector, Some(binding.clone()), handler));
        }
    }
    let handler: Vec<Sexp> = list.iter().skip(2).cloned().collect();
    Ok((selector, None, handler))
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

    // Separate body from the trailing catch clauses and the optional
    // trailing `finally` clause (ADR-087 决定 2): `finally` is the one
    // cleanup clause of `try` and must be last — a non-trailing
    // `(finally ...)` stays an ordinary expression of the body.
    let mut body_end = args.len();
    let mut catch_clauses: Vec<ParsedCatch> = Vec::new();
    let mut finally_forms: Option<Vec<Sexp>> = None;

    for i in (0..args.len()).rev() {
        if let Sexp::List(list, _) = &args[i] {
            if !list.is_empty() {
                if let Sexp::Symbol(s, _) = &list[0] {
                    if s == "catch" {
                        body_end = i;
                        catch_clauses.push(parse_catch_clause(list)?);
                        continue;
                    }
                    if s == "finally" {
                        if finally_forms.is_some() {
                            return Err(EvalError::invalid_form(
                                "a try form has at most one finally clause",
                            ));
                        }
                        if !catch_clauses.is_empty() {
                            // A catch collected earlier in this backward
                            // scan sits AFTER the finally in source order.
                            return Err(EvalError::invalid_form(
                                "finally must be the last clause of a try",
                            ));
                        }
                        if list.len() < 2 {
                            return Err(EvalError::invalid_form(
                                "finally requires at least one body form",
                            ));
                        }
                        body_end = i;
                        finally_forms = Some(list.iter().skip(1).cloned().collect());
                        continue;
                    }
                }
            }
        }
        break;
    }

    // A clause form that is not in the trailing clause run would be
    // evaluated as an ordinary body expression — silently dropping the
    // handler the author wrote. Refuse the shape instead: a `catch` or
    // `finally` after another body form is a misspelling, not data.
    for arg in &args[..body_end] {
        if let Sexp::List(list, _) = arg
            && let Some(Sexp::Symbol(head, _)) = list.front()
            && head == "catch"
        {
            return Err(EvalError::invalid_form(
                "try clauses must come after the body: a catch clause cannot precede another body form",
            ));
        }
    }

    // The backward scan collected the clauses in reverse source order;
    // ONE flip puts the clause list in source order, so the selector
    // resolution below and the match pass both walk written order —
    // the FIRST matching clause in source order wins, the same order
    // the VM's handler table and the meta dispatch use.
    catch_clauses.reverse();

    // ADR-087 决定 2: class selectors resolve ONCE, here — before the
    // protected body, in source order, as ordinary value resolution (a
    // lexical class value keeps value resolution; never a compile-time
    // eval). A selector that is not a class object under the kernel Error
    // root is the typed rejection, exactly like the VM install face.
    // Category-only tries evaluate nothing.
    let mut selectors: Vec<Option<Value>> = Vec::with_capacity(catch_clauses.len());
    for clause in catch_clauses.iter() {
        match &clause.0 {
            CatchSelector::Category(_) => selectors.push(None),
            CatchSelector::Class(form) => {
                let value = engine.eval_expr(form, env, false)?.into_value();
                crate::mvalues::clear();
                if crate::zos::class::class_object_ref(&value)
                    .is_none_or(|class| !crate::zos::class::is_error_class(&class))
                {
                    return Err(catch_class_selector_error(&value));
                }
                selectors.push(Some(value));
            }
        }
    }

    // Evaluate body
    let result = eval_last_body(&args[..body_end], env, false, engine);
    // The protected outcome: the body's value, the matched handler's
    // value, or the error to propagate. No early return — the finally
    // below must run on every exit.
    let protected: Result<TailResult, EvalError> = match result {
        Ok(r) => Ok(r),
        // Restart transfers must reach their binding scope, not legacy catches.
        Err(e @ EvalError::RestartRequested { .. }) => Err(e),
        Err(e) => {
            let error_type = extract_error_type(&e);
            let mut handled: Option<Result<TailResult, EvalError>> = None;
            // ADR-087 决定 2: ONE pass in source order — first match wins.
            // A category clause matches its name; a class clause matches
            // the projected kernel condition instance by is_subclass_of
            // (the same judgment the ONE effect selection uses). The
            // projection is lazy and computed at most once per episode —
            // only a class clause consults it — and the binding receives
            // the instance the match actually tested, never a second
            // projection of the same error. First match wins; an
            // unmatched error propagates.
            let mut projected: Option<Option<Value>> = None;
            for (index, (selector, binding, handler)) in catch_clauses.iter().enumerate() {
                let matched = match (&selectors[index], selector) {
                    (Some(class_value), CatchSelector::Class(_)) => {
                        if projected.is_none() {
                            projected = Some(catch_class_condition(&e, env));
                        }
                        match projected.as_ref().unwrap() {
                            Some(instance) => {
                                match crate::zos::class::effect_instance_class(instance) {
                                    Some(instance_class) => {
                                        crate::zos::class::class_object_ref(class_value)
                                            .is_some_and(|selector_class| {
                                                crate::zos::class::is_subclass_of(
                                                    &instance_class,
                                                    &selector_class,
                                                )
                                            })
                                    }
                                    None => false,
                                }
                            }
                            None => false,
                        }
                    }
                    (None, CatchSelector::Category(name)) => *name == "any" || *name == error_type,
                    _ => false,
                };
                if matched {
                    let catch_env = Gc::new(Env::new(Some(env.clone())));
                    catch_env.mark_frame();
                    catch_env.set("*error*".into(), Value::String((e.to_string()).into()));
                    if let Some(name) = binding {
                        // A class clause binds the INSTANCE the match
                        // tested (eq?-identical with an explicit
                        // `(error inst)`); a category clause keeps the
                        // error-object map (FIX-CATCH-BIND).
                        let bound = match (
                            &selectors[index],
                            projected.as_ref().and_then(|p| p.as_ref()),
                        ) {
                            (Some(_), Some(instance)) => instance.clone(),
                            (Some(_), None) | (None, _) => error_object(&e),
                        };
                        catch_env.set(name.clone(), bound);
                    }
                    // The handler runs in the CALLER's tail position, not in
                    // one of its own. Hardcoding `true` made a handler whose
                    // last form is a call return a `TailCall` the caller then
                    // tried to unwrap as a value — a panic instead of a caught
                    // error. With a finally clause the caller's position is
                    // the cleanup, so the handler runs non-tail: a TailCall
                    // would transfer control past the cleanup.
                    let handler_tail = if finally_forms.is_some() { false } else { tail };
                    handled = Some(eval_last_body(handler, &catch_env, handler_tail, engine));
                    break;
                }
            }
            match handled {
                Some(r) => r,
                None => Err(e),
            }
        }
    };
    let Some(finally_forms) = finally_forms else {
        return protected;
    };
    // The finally clause reuses the ONE cleanup discipline
    // (special/condition.rs run_cleanup_forms — the same helper
    // `unwind-protect` uses): every cleanup form runs non-tail in the
    // try's own scope on every exit, the cleanup's value is discarded,
    // and a failing cleanup folds with the original exit cause —
    // original first (WithCleanupError).
    crate::special::condition::run_cleanup_forms(protected, &finally_forms, env, engine)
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
        Value::String((error_object_type(e).to_string()).into()),
    );
    object.insert(
        Value::Keyword("message".into()),
        Value::String((e.to_string()).into()),
    );
    // ADR-093 决定 7: a type error is inspectable — the declared type
    // description and the offending value's class ride the object.
    let fields = match e {
        EvalError::TypeCheck { expected, got, .. } => Some((expected.clone(), got.clone())),
        EvalError::TypeError { expected, got, .. } => Some(((*expected).to_string(), got.clone())),
        _ => None,
    };
    if let Some((expected, got)) = fields {
        object.insert(
            Value::Keyword("expected".into()),
            Value::String((expected).into()),
        );
        object.insert(Value::Keyword("got".into()), Value::String((got).into()));
    }
    // ADR-067: the typed self-deref deadlock names the future it is
    // about (`{:type :deadlock :future <id>}`).
    if let EvalError::FutureDeadlock { future, .. } = e {
        object.insert(
            Value::Keyword("future".into()),
            Value::Integer(*future as i64),
        );
    }
    // ADR-088 §2: an unmatched `error` of a kernel Error-root instance
    // propagates the ORIGINAL instance — the catch binding inspects it
    // under `:condition` (legacy `Value::Condition` payloads keep their
    // name/payload rendering only).
    if let EvalError::Condition { condition, .. } = e {
        if !matches!(**condition, Value::Condition(_)) {
            object.insert(
                Value::Keyword("condition".into()),
                condition.as_ref().clone(),
            );
        }
    }
    Value::Map(std::sync::Arc::new(object))
}

/// ADR-087 决定 2 / R-ERR-09: the ONE class-catch projection — the
/// condition instance a `(catch <Class> ...)` selector matches against
/// and binds. Every face (VM table dispatch, AST `do_try`, meta
/// evaluator) shares this helper so a class catch never disagrees on
/// which errors are class-catchable:
///
/// - a cleanup-failure wrapper (`WithCleanupError`) is NEVER a condition
///   — class catch must not let a failing-cleanup unwind continue;
/// - a legacy `Value::Condition` payload keeps its name/payload face
///   (R-ERR-05 categories only) and never class-matches;
/// - everything else follows `project_error_condition`: non-catchable
///   control transfers / terminations / pauses project to `None` (the
///   original error propagates), a real kernel instance projects as
///   ITSELF (eq? identity with the `(error inst)` argument), and native
///   errors materialize the stable class identity — the installed
///   `DivisionByZero` for standard division by zero, the kernel `Error`
///   root for the rest.
///
/// `None` means "no class entry can match": the caller keeps the
/// original `EvalError` for the remaining category entries.
pub(crate) fn catch_class_condition(e: &EvalError, env: &Gc<crate::env::Env>) -> Option<Value> {
    match e {
        EvalError::WithCleanupError { .. } => None,
        EvalError::Condition { condition, .. } if matches!(**condition, Value::Condition(_)) => {
            None
        }
        other => crate::zos::class::project_error_condition(other, env),
    }
}

/// The typed rejection for a class selector that is not a class object
/// under the kernel Error root (ADR-087 决定 2: refused BEFORE the
/// protected body, on every face).
pub(crate) fn catch_class_selector_error(value: &Value) -> EvalError {
    match crate::zos::class::class_object_ref(value) {
        None => EvalError::invalid_form(format!(
            "catch class selector must be a class under the kernel Error root, got {}",
            crate::zos::object::value_short(value)
        )),
        Some(class) if !crate::zos::class::is_error_class(&class) => {
            EvalError::invalid_form(format!(
                "catch class selector {} is not under the kernel Error root — only Error-family conditions are catchable by class",
                crate::zos::object::value_short(value)
            ))
        }
        Some(_) => {
            EvalError::invalid_form("internal: catch class selector validation passed unexpectedly")
        }
    }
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
        EvalError::TypeError { .. }
        | EvalError::TypeCheck { .. }
        | EvalError::NotAGenericFunction { .. } => "type-error",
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
        // ADR-088 §5.1: a cleanup's suspension during a cancellation
        // unwind is its own typed category — the refusal is a program
        // error the cleanup may handle, not a generic failure.
        EvalError::CleanupSuspensionRefused { .. } => "cleanup-suspension-refused",
        EvalError::ReleasedResourceReentered { .. } => "continuation-reentered-released-resource",
        EvalError::InvalidExtentOptionCombination { .. } => "invalid-extent-option-combination",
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

/// `(error message)` / `(error condition-instance)` — the error entry.
///
/// ADR-088 §2: an instance of the kernel `Error` root reuses the ONE
/// instance dispatch with the abortive delivery mode. Unmatched, the
/// original instance propagates outward as the typed uncaught-condition
/// error (the catch binding sees it on the error object); matched, the
/// request rides the error channel to the nearest VM call site, whose
/// dispatch records the slice non-resumable. A kernel-Effect instance
/// that is NOT under the `Error` root is refused here — deliver it with
/// `signal` or `perform`. Every other first argument keeps the legacy
/// message-string face byte for byte, callable through the CL function
/// namespace; a lexical user class that merely spells `Error` carries no
/// kernel mark and never enters the instance face.
pub fn do_error_fn(args: &[Value], _engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    if let Some(class) = args
        .first()
        .and_then(crate::zos::class::effect_instance_class)
    {
        if !crate::zos::class::is_error_class(&class) {
            return Err(EvalError::invalid_form(format!(
                "invalid-error-condition: {} is an instance of the kernel Effect family but not of the Error root — deliver non-error conditions with signal",
                crate::zos::object::value_short(&args[0])
            )));
        }
        if args.len() != 1 {
            return Err(EvalError::wrong_arg_count(1, args.len()));
        }
        // ADR-088 §2: the native only MINTS the request — the single
        // selection walk runs in the VM dispatch that owns the dynamic
        // chain, which reads the abortive mode off the request. Matched,
        // the clause runs with the slice recorded non-resumable;
        // unmatched, the dispatch propagates the ORIGINAL instance as
        // the typed error (catch category `error`; the legacy
        // with-handlers name dispatch deliberately does not see it — an
        // instance has no condition name). No native-side handler probe
        // pre-empts that walk, and the request never touches the
        // scheduler or root-IO consult fallbacks.
        return Err(EvalError::PerformRequest(Box::new(
            crate::error::PerformRequest {
                op: args[0].clone(),
                args: Vec::new(),
                span: crate::error::SpanContext::DUMMY,
                mode: crate::error::DeliveryMode::Error,
                root_consult: false,
            },
        )));
    }
    if let Some(Value::Symbol(name)) = args.first() {
        let mut payload = im::Vector::new();
        for arg in &args[1..] {
            payload.push_back(arg.clone());
        }
        _engine.signal_condition(crate::value::Condition::new(*name, payload, None))?;
        return Ok(Value::Nil);
    }
    let msg = if args.is_empty() {
        "error".to_string()
    } else {
        format!("{}", args[0])
    };
    Err(EvalError::custom(msg))
}
