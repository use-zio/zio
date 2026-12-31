//! Native `compiler/*` hooks and compiled-frontend installation.

use std::sync::Arc;

use im::{HashMap as ImHashMap, Vector, vector};

use crate::context::{EvalContext, EvalEngine, EvalRuntime};
use crate::env::Env;
use crate::error::EvalError;
use crate::macros;
use crate::value::{Function, Macro, Value};

use super::*;
use crate::gc::Gc;

// ─── Native compiler/* host functions ───────────────────────────────────

pub(crate) fn compiler_name(args: &[Value]) -> Result<String, EvalError> {
    let one = args
        .first()
        .ok_or_else(|| EvalError::wrong_arg_count(1, 0))?;
    Ok(match one {
        Value::Keyword(k) | Value::Symbol(k) => (k.clone()).to_string(),
        other => format!("{other}"),
    })
}

pub(crate) fn compiler_argument(args: &[Value]) -> Result<&Value, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::wrong_arg_count(1, args.len()));
    }
    Ok(&args[0])
}

pub(crate) fn compiler_form(value: &Value) -> Result<Value, EvalError> {
    use crate::syntax::{NodeKind, SyntaxNode};
    let Some(node) = SyntaxNode::from_value(value) else {
        return Ok(value.clone());
    };
    Ok(match node.kind {
        NodeKind::List => Value::from_spine(Arc::new(
            node.children.iter().map(SyntaxNode::to_value).collect(),
        )),
        NodeKind::Vector => Value::Vector(Arc::new(
            node.children.iter().map(SyntaxNode::to_value).collect(),
        )),
        NodeKind::Set => Value::set(node.children.iter().map(SyntaxNode::to_value)),
        NodeKind::Map => {
            let mut map = ImHashMap::new();
            let mut children = node.children.iter();
            while let Some(key) = children.next() {
                map.insert(
                    key.to_value(),
                    children.next().expect("validated syntax map").to_value(),
                );
            }
            Value::Map(std::sync::Arc::new(map))
        }
        // ADR-087 定义处卫生 scoped route: a dsref node lowers to its
        // marker spelling as a plain symbol, so the compiler's ordinary
        // load/head path carries the lane key — and the VM's slot
        // resolution routes a defsite spelling to the private lane (a
        // plain symbol read of that spelling is refused, so no user
        // route re-enters it).
        NodeKind::DsRef => Value::Symbol(match node.value.as_deref() {
            Some(key) => (key.to_string()).into(),
            None => {
                return Err(crate::error::EvalError::invalid_form(
                    "malformed definition-site reference node",
                ));
            }
        }),
        _ => Value::from(node.to_sexp()?),
    })
}

pub(crate) fn compiler_datum(value: &Value) -> Result<Value, EvalError> {
    if let Some(node) = crate::syntax::SyntaxNode::from_value(value) {
        return Ok(Value::from(node.to_sexp()?));
    }
    Ok(match value {
        Value::List(lp) => Value::from_spine(Arc::new(
            lp.items
                .iter()
                .map(compiler_datum)
                .collect::<Result<_, _>>()?,
        )),
        Value::Vector(items) => Value::Vector(Arc::new(
            items.iter().map(compiler_datum).collect::<Result<_, _>>()?,
        )),
        Value::Set(set) => Value::set(
            set.items()
                .iter()
                .map(compiler_datum)
                .collect::<Result<Vec<_>, _>>()?,
        ),
        Value::Map(items) => Value::Map(Arc::new(
            items
                .iter()
                .map(|(k, v)| Ok((compiler_datum(k)?, compiler_datum(v)?)))
                .collect::<Result<_, EvalError>>()?,
        )),
        _ => value.clone(),
    })
}

pub(crate) fn compiler_position(args: &[Value]) -> Result<Value, EvalError> {
    let span =
        crate::syntax::SyntaxNode::from_value(compiler_argument(&args)?).and_then(|node| node.span);
    Ok(span.map_or(Value::Nil, |span| {
        Value::Vector(Arc::new(vector![
            Value::Integer(span.line as i64),
            Value::Integer(span.col as i64),
        ]))
    }))
}

fn syntax_span_from_value(value: &Value) -> Option<crate::span::Span> {
    let Value::Map(node_map) = value else {
        return None;
    };
    let Value::Map(fields) = node_map.get(&Value::Keyword("span".into()))? else {
        return None;
    };
    let int_field = |name: &str| -> Option<usize> {
        match fields.get(&Value::Keyword(name.into()))? {
            Value::Integer(n) => usize::try_from(*n).ok(),
            _ => None,
        }
    };
    let start = int_field("start")?;
    let end = int_field("end")?;
    let line = int_field("line")?;
    let col = int_field("col")?;
    if start > end || line == 0 || col == 0 {
        return None;
    }
    Some(crate::span::Span::new(
        crate::span::SourceId(int_field("source")?),
        crate::span::BytePos(start),
        crate::span::BytePos(end),
        line,
        col,
    ))
}

pub(crate) fn compiler_attached_doc(
    args: &[Value],
    engine: &dyn EvalEngine,
) -> Result<Value, EvalError> {
    if args.len() != 2 {
        return Err(EvalError::wrong_arg_count(2, args.len()));
    }
    let is_module = match &args[1] {
        Value::Boolean(b) => *b,
        other => return Err(EvalError::type_error("boolean", other.value_type())),
    };
    let span = syntax_span_from_value(&args[0]);
    let doc = if is_module {
        crate::reader::doc::attached_module(engine, span)
    } else {
        crate::reader::doc::attached(engine, span)
    };
    Ok(doc.as_ref().map_or(Value::Nil, doc_to_value))
}

pub(crate) fn compiler_order_keys(args: &[Value]) -> Result<Value, EvalError> {
    let one = args
        .first()
        .ok_or_else(|| EvalError::wrong_arg_count(1, 0))?;
    let Value::Map(m) = one else {
        return Err(EvalError::type_error("map", one.value_type()));
    };
    // Syntax keys carry unordered metadata maps. Order their datum instead,
    // with explicit type tags and recursively canonical map entries.
    let mut keys = m
        .keys()
        .map(|key| {
            let node = crate::syntax::SyntaxNode::from_value(key);
            let position = node
                .as_ref()
                .and_then(|node| node.span)
                .map(|span| (span.start, span.end, span.line, span.col));
            let datum = match node {
                Some(node) => Value::from(node.to_sexp()?),
                None => compiler_datum(key)?,
            };
            Ok(((canonical_key(&datum)?, position), key.clone()))
        })
        .collect::<Result<Vec<_>, EvalError>>()?;
    keys.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(Value::Vector(Arc::new(
        keys.into_iter().map(|(_, key)| key).collect(),
    )))
}

pub(crate) fn canonical_key(value: &Value) -> Result<String, EvalError> {
    use crate::builtins::io::quote_json_string;
    use std::fmt::Write;

    let mut out = String::with_capacity(32);
    out.push('[');
    out.push_str(&quote_json_string(value.value_type()));
    out.push(',');
    match value {
        seq if seq.seq_items().is_some() => {
            let items = seq.seq_items().unwrap();
            out.push('[');
            for (idx, item) in items.iter().enumerate() {
                if idx > 0 {
                    out.push(',');
                }
                let k = canonical_key(item)?;
                out.push_str(&quote_json_string(&k));
            }
            out.push(']');
        }
        Value::Map(items) => {
            let mut pairs = items
                .iter()
                .map(|(key, val)| Ok((canonical_key(key)?, canonical_key(val)?)))
                .collect::<Result<Vec<_>, EvalError>>()?;
            pairs.sort();
            out.push('[');
            for (idx, (k, v)) in pairs.iter().enumerate() {
                if idx > 0 {
                    out.push(',');
                }
                out.push('[');
                out.push_str(&quote_json_string(k));
                out.push(',');
                out.push_str(&quote_json_string(v));
                out.push(']');
            }
            out.push(']');
        }
        // The signed zeros are one value under `=` (R-VAL-11), so
        // they key alike — the same fold the value-layer Hash does.
        Value::Float(number) => {
            let bits = if *number == 0.0 {
                0.0f64.to_bits()
            } else {
                number.to_bits()
            };
            let _ = write!(out, "{bits}");
        }
        Value::Nil
        | Value::Boolean(_)
        | Value::Integer(_)
        | Value::String(_)
        | Value::Symbol(_)
        | Value::Keyword(_)
        | Value::Char(_)
        | Value::BigInt(_)
        | Value::Rational(_) => {
            out.push_str(&quote_json_string(&value.to_string()));
        }
        Value::Complex(c) => {
            let r = canonical_key(&c.0)?;
            let i = canonical_key(&c.1)?;
            out.push('[');
            out.push_str(&quote_json_string(&r));
            out.push(',');
            out.push_str(&quote_json_string(&i));
            out.push(']');
        }
        other => {
            return Err(EvalError::type_error(
                "portable map key",
                other.value_type(),
            ));
        }
    }
    out.push(']');
    Ok(out)
}

pub(crate) fn compiler_float_bits(args: &[Value]) -> Result<i64, EvalError> {
    let one = args
        .first()
        .ok_or_else(|| EvalError::wrong_arg_count(1, 0))?;
    let bits = match one {
        Value::Float(f) => f.to_bits() as i64,
        Value::Integer(i) => (*i as f64).to_bits() as i64,
        other => return Err(EvalError::type_error("number", other.value_type())),
    };
    Ok(bits)
}

pub(crate) fn compiler_fail(
    args: &[Value],
    engine: &dyn EvalEngine,
) -> Result<EvalError, EvalError> {
    // P1-7: 4-arg legacy shape (name position kind message) and the 5-arg
    // fine-grained shape (name position kind message associated-position).
    // The five handle/effect categories surface as their own typed
    // category (EvalError::CompilerDiagnostic) with an optional
    // associated span (the conflict/first-occurrence site).
    if args.len() != 4 && args.len() != 5 {
        return Err(EvalError::wrong_arg_count_range(4, 5, args.len()));
    }
    let Value::String(name) = &args[0] else {
        return Err(EvalError::type_error("string", args[0].value_type()));
    };
    let Value::Keyword(kind) = &args[2] else {
        return Err(EvalError::type_error("keyword", args[2].value_type()));
    };
    let Value::String(message) = &args[3] else {
        return Err(EvalError::type_error("string", args[3].value_type()));
    };
    let fine_category = match kind.as_str() {
        "invalid-handle-clause" => Some(crate::error::CompilerDiagnosticKind::InvalidHandleClause),
        "duplicate-effect-clause" => {
            Some(crate::error::CompilerDiagnosticKind::DuplicateEffectClause)
        }
        "invalid-handle-option" => Some(crate::error::CompilerDiagnosticKind::InvalidHandleOption),
        "unsupported-handle-option" => {
            Some(crate::error::CompilerDiagnosticKind::UnsupportedHandleOption)
        }
        "invalid-effect-parameters" => {
            Some(crate::error::CompilerDiagnosticKind::InvalidEffectParameters)
        }
        "invalid-declare-clause" => {
            Some(crate::error::CompilerDiagnosticKind::InvalidDeclareClause)
        }
        "declare-conflict" => Some(crate::error::CompilerDiagnosticKind::DeclareConflict),
        "open-effect-call" => Some(crate::error::CompilerDiagnosticKind::OpenEffectCall),
        "undeclared-export" => Some(crate::error::CompilerDiagnosticKind::UndeclaredExport),
        "type-mismatch" => Some(crate::error::CompilerDiagnosticKind::TypeMismatch),
        _ => None,
    };
    let error = match kind.as_str() {
        "recur-not-tail" => EvalError::recur_not_tail(),
        "recur-without-loop" => EvalError::recur_without_loop(),
        "invalid-form" => EvalError::invalid_form(message),
        _ if fine_category.is_some() => EvalError::CompilerDiagnostic {
            category: fine_category.expect("checked above"),
            message: (message.clone()).to_string(),
            associated: None,
            span: crate::error::SpanContext::DUMMY,
        },
        _ => return Err(EvalError::invalid_form("unknown compiler error kind")),
    };
    let span = match &args[1] {
        Value::Vector(position) if position.len() == 2 => match (&position[0], &position[1]) {
            (Value::Integer(line), Value::Integer(col)) if *line > 0 && *col > 0 => {
                if let Some(source) = compilation_provenance(name, engine) {
                    let source_id = source.bind(name, engine)?;
                    source
                        .spans
                        .get()
                        .and_then(|spans| spans.get(&(*line as usize, *col as usize)))
                        .copied()
                        .map(|mut span| {
                            span.source_id = source_id;
                            span
                        })
                } else {
                    None
                }
            }
            _ => None,
        },
        _ => None,
    };
    // The associated span (P1-7: the conflict/first-occurrence site —
    // e.g. duplicate-effect-clause's first op) rides the same provenance
    // path as the main span so refront_expansion_span keeps it faithful.
    let associated = if args.len() == 5 {
        match &args[4] {
            Value::Vector(position) if position.len() == 2 => match (&position[0], &position[1]) {
                (Value::Integer(line), Value::Integer(col)) if *line > 0 && *col > 0 => {
                    if let Some(source) = compilation_provenance(name, engine) {
                        let source_id = source.bind(name, engine)?;
                        source
                            .spans
                            .get()
                            .and_then(|spans| spans.get(&(*line as usize, *col as usize)))
                            .copied()
                            .map(|mut span| {
                                span.source_id = source_id;
                                span
                            })
                    } else {
                        None
                    }
                }
                _ => None,
            },
            Value::Nil => None,
            _ => None,
        }
    } else {
        None
    };
    Ok(error.with_opt_span_and_associated(span, associated))
}

pub(crate) fn capture_from_wire(value: &WireValue) -> Result<Value, EvalError> {
    let value = value.to_value()?;
    let Value::Vector(mut parts) = value else {
        return Err(EvalError::invalid_form("capture descriptor must be vector"));
    };
    if parts.len() != 2 {
        return Err(EvalError::invalid_form("invalid capture descriptor"));
    }
    let kind = match &parts[0] {
        Value::String(kind) if kind == "local" || kind == "capture" || kind == "state-load" => {
            crate::Sym::intern(kind.as_str())
        }
        Value::Keyword(kind) if kind == "local" || kind == "capture" || kind == "state-load" => {
            *kind
        }
        _ => return Err(EvalError::invalid_form("invalid capture kind")),
    };
    if !matches!(parts.get(1), Some(Value::Integer(index)) if *index >= 0) {
        return Err(EvalError::invalid_form("invalid capture index"));
    }
    Arc::make_mut(&mut parts)[0] = Value::Keyword(kind);
    Ok(Value::Vector(parts))
}

pub(crate) fn install_rules(args: &[Value], env: Gc<Env>) -> Result<(), EvalError> {
    let mut iter = args.iter();
    let name_val = iter
        .next()
        .ok_or_else(|| EvalError::wrong_arg_count(2, 0))?;
    let body_val = iter
        .next()
        .ok_or_else(|| EvalError::wrong_arg_count(2, 1))?;
    let doc = match iter.next() {
        Some(Value::Nil) | None => None,
        Some(other) => Some(value_to_doc(other)?),
    };
    let Value::Symbol(name) = name_val else {
        return Err(EvalError::type_error("symbol", name_val.value_type()));
    };
    // R-MOD-13 遮蔽登记: the unified user-definition gate.
    env.check_definition_shadow(&name)?;
    // ADR-061: the defsyntax install path passes the rules as a syntax
    // node so the definition span rides the head symbol into the stored
    // body; plain datum rules (the legacy defmacro path) keep the old
    // conversion.
    let body_sexp = match crate::syntax::SyntaxNode::from_value(body_val) {
        Some(node) => node.to_sexp()?,
        None => macros::value_to_sexp(body_val)?,
    };
    let macro_val = Value::Macro(Gc::new(Macro {
        name: (name.clone()).to_string(),
        params: vector![],
        rest_param: None,
        body: body_sexp,
        env: env.clone(),
        compiled: None,
        doc: std::cell::RefCell::new(doc),
    }));
    env.set_fn((name.clone()).to_string(), macro_val);
    Ok(())
}

pub(crate) fn install_macro(
    args: &[Value],
    env: Gc<Env>,
    engine: &dyn EvalEngine,
) -> Result<(), EvalError> {
    let value = macro_from_artifact(args, engine)?;
    let Value::Symbol(name) = &args[0] else {
        return Err(EvalError::type_error("symbol", args[0].value_type()));
    };
    // R-MOD-13 遮蔽登记: the unified user-definition gate, then the
    // compiled macro occupies the function namespace exclusively — the
    // same two steps install_macro_function applies to a raw Function.
    env.check_definition_shadow(name)?;
    env.set_fn((name.clone()).to_string(), value);
    Ok(())
}

/// The shared Function→Macro conversion (compiled macros occupy the
/// function namespace exclusively): one ABI for install_macro,
/// `install_macro_function` and the compile-time macro table.
pub(crate) fn macro_of_function(name: &str, function: &Function) -> Value {
    Value::Macro(Gc::new(Macro {
        name: name.to_string(),
        params: function.params.clone(),
        rest_param: function.rest_param.clone(),
        body: function.body.clone(),
        env: function.env.clone(),
        compiled: function.compiled.clone(),
        doc: std::cell::RefCell::new(function.doc.borrow().clone()),
    }))
}

/// Build the compiled macro's Macro value from its artifact WITHOUT
/// installing it anywhere (ADR-087 §3 compile-time seam): the module
/// body compilation puts this value into the compile-state macro table
/// so later forms of the same body expand it, while the runtime
/// `[:macro]` instruction installs it into the module env.
pub(crate) fn macro_from_artifact(
    args: &[Value],
    engine: &dyn EvalEngine,
) -> Result<Value, EvalError> {
    if args.len() != 2 {
        return Err(EvalError::wrong_arg_count(2, args.len()));
    }
    let Value::Symbol(name) = &args[0] else {
        return Err(EvalError::type_error("symbol", args[0].value_type()));
    };
    let mut artifact = value_to_artifact(&args[1])?;
    if artifact.source.is_none() {
        artifact.source = compilation_provenance(&artifact.name, engine);
    }
    let module = Arc::new(artifact);
    let entry = module.entry;
    let record = module
        .functions
        .get(entry)
        .ok_or_else(|| EvalError::custom("entry function missing"))?;
    let function_value = bind_call(
        module.clone(),
        entry,
        Vector::new(),
        record,
        Vec::new(),
        engine.env(),
        engine,
    )?;
    // bind_call yields a Value; only a compiled function macro can be
    // wrapped here — the same shape install_macro_function accepts.
    let Value::Function(function) = function_value else {
        return Err(EvalError::type_error(
            "function",
            function_value.value_type(),
        ));
    };
    Ok(macro_of_function(name, &function))
}

/// Build a defsyntax macro value from its rules form WITHOUT installing
/// it (ADR-087 §3 compile-time seam): the module body compilation puts
/// this value into the compile-state macro table; the runtime
/// `[:macro-rules]` instruction installs the module-env copy.
pub(crate) fn rules_value(args: &[Value], engine: &dyn EvalEngine) -> Result<Value, EvalError> {
    let mut iter = args.iter();
    let name_val = iter
        .next()
        .ok_or_else(|| EvalError::wrong_arg_count(2, 0))?;
    let body_val = iter
        .next()
        .ok_or_else(|| EvalError::wrong_arg_count(2, 1))?;
    let Value::Symbol(name) = name_val else {
        return Err(EvalError::type_error("symbol", name_val.value_type()));
    };
    let body_sexp = match crate::syntax::SyntaxNode::from_value(body_val) {
        Some(node) => node.to_sexp()?,
        None => macros::value_to_sexp(body_val)?,
    };
    Ok(Value::Macro(Gc::new(Macro {
        name: (name.clone()).to_string(),
        params: vector![],
        rest_param: None,
        body: body_sexp,
        env: engine.env().clone(),
        compiled: None,
        doc: std::cell::RefCell::new(None),
    })))
}

/// Install a compiled frontend bundle from `module` into `ctx`.
///
/// Ordering is load-bearing. First the artifact's provenance is bound
/// with the *bootstrap* (interpreted) Zi reader — the compiled reader's
/// own bodies cannot exist before their declarations execute — and the
/// resulting registration is recorded as a trusted implementation
/// source. Then every name the artifact declares is removed from the
/// context's root scope, so a stale interpreted helper cannot mask a
/// missing compiled definition. Only then does the artifact's entry
/// execute, defining the compiled frontend. Finally the four contract
/// entries (`zi-read`, `zi-expand`, `zi-apply`, `zio--compile`) are
/// verified to be compiled functions; anything less fails closed.
pub fn install_compiled_compiler(ctx: &EvalContext, module: &Value) -> Result<(), EvalError> {
    let artifact = value_to_artifact(module)?;
    install_compiled_compiler_artifact(ctx, artifact)
}

/// Direct `ModuleArtifact` entry point for `install_compiled_compiler` (used
/// by the zero-copy `compiler.zbw1` fast boot path when present).
pub(crate) fn install_compiled_compiler_artifact(
    ctx: &EvalContext,
    artifact: ModuleArtifact,
) -> Result<(), EvalError> {
    let named = |name: &str| {
        artifact
            .functions
            .iter()
            .any(|record| record.name.as_deref() == Some(name))
    };
    if !artifact.functions.iter().any(|record| {
        record.name.as_deref() == Some("zio--compile")
            && record.params.len() == 2
            && record.rest.is_none()
    }) {
        return Err(EvalError::custom(
            "compiled compiler module has no named two-argument zio--compile function",
        ));
    }
    for required in ["zi-read", "zi-expand", "zi-apply"] {
        if !named(required) {
            return Err(EvalError::custom(format!(
                "compiled compiler module has no named {required} function"
            )));
        }
    }
    // Remove every previous frontend binding, including helpers omitted
    // by this artifact. Missing declarations must not fall back to Stage 0.
    for name in ctx.installed_bundle_names.borrow().iter() {
        ctx.compiler_env.delete_owned(name);
    }
    ctx.installed_bundle_names.borrow_mut().clear();
    let mut names = Vec::new();
    for record in artifact.functions.iter() {
        for instruction in record.code.iter() {
            let declared = match instruction {
                Instruction::Define(name)
                | Instruction::SetGlobal(name)
                | Instruction::Macro(name)
                | Instruction::MacroRules(name) => Some(name.as_ref()),
                _ => None,
            };
            if let Some(name) = declared {
                ctx.compiler_env.delete_owned(name);
                names.push(name.clone());
            }
        }
    }
    // Execute declarations, installing helpers as well as the entry point.
    // Replacing only zio--compile silently kept Stage 2 on AST helper bodies.
    // The bundle installs into the private compiler env (WP-02): its
    // closures' lexical chain roots there, so user bindings in the root
    // env never shadow what the frontend resolves.
    //
    // The execution clone strips `source`: the VM binds provenance
    // eagerly at entry (engine.rs), and that bind needs an installed
    // reader — which this very artifact is still in the middle of
    // defining. Binding after the run, through the now-compiled reader,
    // removed a ~2s interpreted-reader decode per install (WP-04
    // measurement); the self-hosting fixed point pins that both readers
    // produce identical nodes.
    let mut exec_artifact = artifact.clone();
    exec_artifact.source = None;
    run_artifact_in(ctx, &exec_artifact, &ctx.compiler_env)?;
    *ctx.installed_bundle_names.borrow_mut() = names;
    if let Some(source) = &artifact.source {
        let id = source.bind(&artifact.name, ctx)?;
        record_bundle_source(ctx.source_map(), id);
    }
    for name in ["zi-read", "zi-expand", "zi-apply", "zio--compile"] {
        // B5 (ADR-044): defun lands in the function slot — check it first
        // and keep the value slot as the pre-flip fallback layout.
        let installed = ctx
            .compiler_env
            .get_fn_owned(name)
            .or_else(|| ctx.compiler_env.get_owned(name));
        match installed {
            Some(Value::Function(function)) if function.compiled.is_some() => {}
            _ => {
                return Err(EvalError::custom(format!(
                    "compiler artifact did not install a compiled {name}"
                )));
            }
        }
    }
    Ok(())
}

/// Bind the artifact's entry against an explicit environment: user
/// modules run against the root env, the compiler bundle against the
/// private compiler env (WP-02).
pub(crate) fn run_artifact_in(
    ctx: &EvalContext,
    artifact: &ModuleArtifact,
    env: &Gc<Env>,
) -> Result<Value, EvalError> {
    let module = Arc::new(artifact.clone());
    let entry = artifact.entry;
    let record = artifact
        .functions
        .get(entry)
        .ok_or_else(|| EvalError::custom("entry function missing"))?;
    bind_call(module, entry, Vector::new(), record, Vec::new(), env, ctx)
}
