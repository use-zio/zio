//! Module value <-> artifact; instruction <-> Value encoding.

use std::sync::Arc;

use im::{HashMap as ImHashMap, Vector, vector};

use crate::env::Env;
use crate::error::EvalError;
use crate::gc::Gc;
use crate::value::Value;

use super::*;

// ─── Source / compile path ──────────────────────────────────────────────

// ─── Module value <-> artifact ──────────────────────────────────────────

pub(crate) fn value_to_artifact(v: &Value) -> Result<ModuleArtifact, EvalError> {
    let Value::Map(map) = v else {
        return Err(EvalError::custom("expected module value (map)"));
    };
    let get = |k: &str| -> Result<Value, EvalError> {
        map.get(&Value::Keyword(k.into()))
            .or_else(|| map.get(&Value::String(k.into())))
            .cloned()
            .ok_or_else(|| EvalError::custom(format!("module value missing :{k}")))
    };
    let version = match get("version")? {
        Value::Integer(i) => i as u32,
        other => {
            return Err(EvalError::custom(format!(
                "version must be integer, got {other}"
            )));
        }
    };
    if version != MODULE_VERSION {
        return Err(EvalError::custom(if version < MODULE_VERSION {
            format!(
                "module wire format version {version} predates the v0.1 syntax switch \
                 (ADR-096/097/098); this runtime reads version {MODULE_VERSION} only. \
                 Recompile the source with the current compiler — an old artifact is never \
                 reinterpreted"
            )
        } else {
            format!(
                "module wire format version {version} was written by a newer compiler than \
                 this runtime, which reads version {MODULE_VERSION}; upgrade the runtime"
            )
        }));
    }
    let name = match get("name")? {
        Value::String(s) => s,
        other => {
            return Err(EvalError::custom(format!(
                "name must be string, got {other}"
            )));
        }
    };
    let entry = match get("entry")? {
        Value::Integer(i) => i as usize,
        other => {
            return Err(EvalError::custom(format!(
                "entry must be integer, got {other}"
            )));
        }
    };
    let functions = match get("functions")? {
        Value::Vector(v) => v,
        other => {
            return Err(EvalError::custom(format!(
                "functions must be vector, got {other}"
            )));
        }
    };
    let constants = match get("constants")? {
        Value::Vector(v) => v,
        other => {
            return Err(EvalError::custom(format!(
                "constants must be vector, got {other}"
            )));
        }
    };
    let mut slots: Vec<GlobalSlot> = Vec::new();
    // P-2 (PF-5): instructions/constants live in contiguous boxed slices —
    // the RRB-tree index of im::Vector cost a chunk lookup per fetch; the
    // hot path pays pointer arithmetic instead. Artifacts are immutable
    // after decode, so the slice owns them outright.
    let fn_records: Vec<FunctionRecord> = functions
        .iter()
        .map(|v| value_to_record(v, &mut slots))
        .collect::<Result<_, _>>()?;
    let consts: Vec<Constant> = constants
        .iter()
        .map(value_to_constant)
        .collect::<Result<_, _>>()?;
    let docs: Vec<crate::doc::Doc> = match map
        .get(&Value::Keyword("docs".into()))
        .or_else(|| map.get(&Value::String("docs".into())))
    {
        Some(v) if v.seq_items().is_some() => {
            let items = v.seq_items().unwrap();
            items.iter().map(value_to_doc).collect::<Result<_, _>>()?
        }
        Some(Value::Nil) | None => Vec::new(),
        Some(other) => {
            return Err(EvalError::custom(format!(
                "docs must be vector, got {other}"
            )));
        }
    };
    if entry >= fn_records.len() {
        return Err(EvalError::invalid_form(format!(
            "entry function index {entry} out of range"
        )));
    }
    for record in fn_records.iter() {
        validate_function(
            record,
            fn_records.len(),
            consts.len(),
            slots.len(),
            docs.len(),
        )?;
    }
    // Optional: a module that predates the field, or one compiled
    // without an exported entry, still decodes. Callers that need the
    // name decide for themselves whether its absence is fatal.
    let entry_name = match map.get(&Value::Keyword("entry-name".into())) {
        Some(Value::String(n)) => Some(n.clone()),
        _ => None,
    };
    let source = match map
        .get(&Value::Keyword("source".into()))
        .or_else(|| map.get(&Value::String("source".into())))
    {
        Some(Value::String(text)) => {
            Some(Arc::new(SourceProvenance::new((text.clone()).to_string())))
        }
        Some(Value::Nil) | None => None,
        Some(_) => {
            return Err(EvalError::invalid_form(
                "module source must be string or nil",
            ));
        }
    };
    // The wire version was validated above; the artifact records the one
    // format version this runtime reads, never the input's spelling.
    Ok(ModuleArtifact {
        version: MODULE_VERSION,
        name: name.to_string(),
        entry,
        functions: fn_records.into_boxed_slice(),
        constants: consts.into_boxed_slice(),
        docs: docs.into_boxed_slice(),
        entry_name: entry_name.map(String::from),
        source,
        slots,
        #[cfg(all(feature = "jit", target_arch = "x86_64", unix))]
        jit_cache: std::cell::RefCell::new(crate::vm::jit::ModuleJitCache::default()),
    })
}

pub(crate) fn doc_format_from_value(value: &Value) -> Result<crate::doc::DocFormat, EvalError> {
    match value {
        Value::Nil => Ok(crate::doc::DocFormat::Unknown),
        Value::Keyword(k) => crate::doc::DocFormat::parse(k.as_str())
            .ok_or_else(|| EvalError::custom(format!("unknown doc format: {k}"))),
        Value::String(k) => crate::doc::DocFormat::parse(k.as_str())
            .ok_or_else(|| EvalError::custom(format!("unknown doc format: {k}"))),
        other => Err(EvalError::custom(format!(
            "doc format must be keyword/string/nil, got {other}"
        ))),
    }
}

pub(crate) fn value_to_doc(v: &Value) -> Result<crate::doc::Doc, EvalError> {
    let Value::Map(map) = v else {
        return Err(EvalError::custom("doc entry must be a map"));
    };
    let text = match map
        .get(&Value::Keyword("text".into()))
        .or_else(|| map.get(&Value::String("text".into())))
    {
        Some(Value::String(s)) => s.clone(),
        _ => return Err(EvalError::custom("doc entry missing string :text")),
    };
    let format = match map
        .get(&Value::Keyword("format".into()))
        .or_else(|| map.get(&Value::String("format".into())))
    {
        Some(val) => doc_format_from_value(val)?,
        None => crate::doc::DocFormat::Unknown,
    };
    Ok(crate::doc::Doc::new(text, format))
}

pub(crate) fn doc_to_value(doc: &crate::doc::Doc) -> Value {
    let mut map: ImHashMap<Value, Value> = ImHashMap::new();
    map.insert(
        Value::Keyword("text".into()),
        Value::String((doc.text.to_string()).into()),
    );
    if let Some(kw) = doc.format.keyword() {
        map.insert(Value::Keyword("format".into()), Value::Keyword(kw.into()));
    }
    Value::Map(std::sync::Arc::new(map))
}

pub(crate) fn value_to_record(
    v: &Value,
    slots: &mut Vec<GlobalSlot>,
) -> Result<FunctionRecord, EvalError> {
    let Value::Map(map) = v else {
        return Err(EvalError::custom("function record must be a map"));
    };
    let get = |k: &str| -> Result<Value, EvalError> {
        map.get(&Value::Keyword(k.into()))
            .or_else(|| map.get(&Value::String(k.into())))
            .cloned()
            .ok_or_else(|| EvalError::custom(format!("function record missing :{k}")))
    };
    let params_v = match get("params")? {
        Value::Vector(v) => v,
        Value::List(lp) => lp.items.clone(),
        _ => return Err(EvalError::custom("params must be a vector/list")),
    };
    let params: Vector<String> = params_v
        .iter()
        .map(|x| match x {
            Value::String(s) => Ok(s.to_string()),
            other => Err(EvalError::custom(format!(
                "param name must be string, got {other}"
            ))),
        })
        .collect::<Result<_, _>>()?;
    let rest = match get("rest")? {
        Value::String(s) => Some(s.to_string()),
        Value::Nil => None,
        other => {
            return Err(EvalError::custom(format!(
                "rest must be string or nil, got {other}"
            )));
        }
    };
    let locals = match get("locals")? {
        Value::Integer(i) => i as usize,
        other => {
            return Err(EvalError::custom(format!(
                "locals must be integer, got {other}"
            )));
        }
    };
    // ADR-088 §1.1: optional `&state` descriptor locals of a clause
    // function — absent on every artifact the current compiler emits for
    // stateless clauses, so the field defaults to empty.
    let state_locals = match map
        .get(&Value::Keyword("state-locals".into()))
        .or_else(|| map.get(&Value::String("state-locals".into())))
    {
        None | Some(Value::Nil) => Vec::new(),
        Some(seq) if seq.seq_items().is_some() => seq
            .seq_items()
            .unwrap()
            .iter()
            .map(|x| match x {
                Value::Integer(i) if *i >= 0 => Ok(*i as u32),
                other => Err(EvalError::custom(format!(
                    "state-locals entries must be non-negative integers, got {other}"
                ))),
            })
            .collect::<Result<Vec<_>, _>>()?,
        Some(other) => {
            return Err(EvalError::custom(format!(
                "state-locals must be a vector/list, got {other}"
            )));
        }
    };
    // The compiler emits lexical descriptors. Closure creation resolves them
    // to shared cells, including reservations that have not been defined yet.
    let captures: Vector<Value> = match get("captures")? {
        // `v` is the ADR-040 boxed handle; the inner persistent vector
        // clones by shared root (O(1)), so the unpack is cheap.
        Value::Vector(v) => (*v).clone(),
        Value::List(lp) => (*lp.items).clone(),
        Value::Nil => Vector::new(),
        _ => return Err(EvalError::custom("captures must be vector/list")),
    };
    let code_v = match get("code")? {
        Value::Vector(v) => v,
        _ => return Err(EvalError::custom("code must be vector")),
    };
    let code: Vec<Instruction> = code_v
        .iter()
        .map(|x| value_to_instruction(x, slots))
        .collect::<Result<_, _>>()?;
    let debug_v = match get("debug")? {
        Value::Vector(v) => v,
        _ => return Err(EvalError::custom("debug must be vector")),
    };
    let debug: Vector<Option<(usize, usize)>> = debug_v
        .iter()
        .map(|x| match x {
            Value::Nil => Ok(None),
            seq if seq.seq_items().is_some_and(|v| v.len() == 2) => {
                let v = seq.seq_items().unwrap();
                let line = match &v[0] {
                    Value::Integer(i) => *i as usize,
                    _ => return Err(EvalError::custom("debug line must be integer")),
                };
                let col = match &v[1] {
                    Value::Integer(i) => *i as usize,
                    _ => return Err(EvalError::custom("debug col must be integer")),
                };
                Ok(Some((line, col)))
            }
            _ => Err(EvalError::custom("debug entry must be nil or [line col]")),
        })
        .collect::<Result<_, _>>()?;
    let name = match map.get(&Value::Keyword("name".into())) {
        Some(Value::String(n)) => Some(n.to_string()),
        _ => None,
    };
    let doc = match map
        .get(&Value::Keyword("doc".into()))
        .or_else(|| map.get(&Value::String("doc".into())))
    {
        Some(Value::String(s)) => Some(s.to_string()),
        Some(Value::Nil) | None => None,
        Some(other) => {
            return Err(EvalError::custom(format!(
                "function doc must be string or nil, got {other}"
            )));
        }
    };
    let doc_format = match map
        .get(&Value::Keyword("doc-format".into()))
        .or_else(|| map.get(&Value::String("doc-format".into())))
    {
        Some(Value::Nil) | None => None,
        Some(other) => Some(doc_format_from_value(other)?),
    };
    let record = FunctionRecord {
        name: name.map(String::from),
        params,
        rest,
        locals,
        state_locals,
        captures,
        code: code.into_boxed_slice(),
        debug,
        doc,
        doc_format,
    };
    validate_declarations(&record)?;
    Ok(record)
}

pub(crate) fn validate_declarations(record: &FunctionRecord) -> Result<(), EvalError> {
    let bound = record
        .captures
        .len()
        .checked_add(record.params.len())
        .and_then(|count| count.checked_add(usize::from(record.rest.is_some())))
        .ok_or_else(|| EvalError::invalid_form("local count overflow"))?;
    let size = record.locals.max(bound);
    // ADR-088 §1.1: the `&state` descriptor locals are run-frame private
    // metadata the dispatcher fills before the clause body runs. They must
    // name real locals, strictly increasing in slot order (one descriptor
    // per slot, no duplicate), and must never overlap the parameter /
    // capture / rest binding range they would shadow.
    if record.state_locals.len() > 1usize << 16 {
        return Err(EvalError::invalid_form("state-locals list too large"));
    }
    for (slot, index) in record.state_locals.iter().enumerate() {
        let index = *index as usize;
        if index >= size {
            return Err(EvalError::invalid_form(format!(
                "state local index {index} out of range"
            )));
        }
        if index < bound {
            return Err(EvalError::invalid_form(format!(
                "state local index {index} overlaps a binding slot"
            )));
        }
        if slot > 0 && index <= record.state_locals[slot - 1] as usize {
            return Err(EvalError::invalid_form(
                "state local slots must be strictly increasing and unique",
            ));
        }
    }
    for instruction in &record.code {
        if let Instruction::Declare(boxed) = instruction {
            let (index, _, fallback) = &**boxed;
            if *index < bound || *index >= size {
                return Err(EvalError::invalid_form(
                    "declaration index outside reserved locals",
                ));
            }
            match fallback {
                Some(BindingSource::Local(outer) | BindingSource::Capture(outer))
                    if *outer >= size || outer == index =>
                {
                    return Err(EvalError::invalid_form(
                        "invalid declaration fallback index",
                    ));
                }
                _ => {}
            }
        }
        if let Instruction::SetLocal(index) = instruction {
            if *index >= size {
                return Err(EvalError::invalid_form("set-local index out of range"));
            }
        }
    }
    Ok(())
}

/// Fail-closed cross-reference validation for a decoded function: jump
/// targets, restart targets, legacy catch targets, function indices,
/// constant indices and count operands must all stay inside bounded,
/// meaningful ranges so a malformed artifact can never drive an invalid
/// jump, an out-of-range index, or a size overflow at run time.
pub(crate) fn validate_function(
    record: &FunctionRecord,
    function_count: usize,
    constant_count: usize,
    slot_count: usize,
    doc_count: usize,
) -> Result<(), EvalError> {
    // Structured operands (clause tables, cleanup lists) and per-step
    // value counts are bounded far below usize::MAX so every `2 * n`,
    // `n + 1` and capacity computation in the runtime is overflow-safe.
    const MAX_STRUCTURED: usize = 1 << 16;
    const MAX_ARG_COUNT: usize = 1 << 20;
    let bound = record
        .captures
        .len()
        .checked_add(record.params.len())
        .and_then(|count| count.checked_add(usize::from(record.rest.is_some())))
        .ok_or_else(|| EvalError::invalid_form("local count overflow"))?;
    let local_size = record.locals.max(bound);
    let code_len = record.code.len();
    for instruction in &record.code {
        let index_err = |what: &str, index: usize| -> EvalError {
            EvalError::invalid_form(format!("{what} index {index} out of range"))
        };
        match instruction {
            Instruction::Const(index) => {
                if *index >= constant_count {
                    return Err(index_err("constant", *index));
                }
            }
            Instruction::Local(index)
            | Instruction::Store(index)
            | Instruction::Bind(index)
            | Instruction::SetLocal(index)
            | Instruction::StoreCapture(index) => {
                if *index >= local_size {
                    return Err(index_err("local", *index));
                }
            }
            Instruction::Capture(index) => {
                if *index >= record.captures.len() {
                    return Err(index_err("capture", *index));
                }
            }
            Instruction::Jump(target)
            | Instruction::JumpFalse(target)
            | Instruction::JumpTrue(target) => {
                if *target >= code_len {
                    return Err(index_err("jump target", *target));
                }
            }
            Instruction::Closure(index) => {
                if *index >= function_count {
                    return Err(index_err("closure function", *index));
                }
            }
            Instruction::Global(index) | Instruction::GlobalFn(index) => {
                let index = *index as usize;
                if index >= slot_count {
                    return Err(index_err("global slot", index));
                }
            }
            Instruction::Call(n)
            | Instruction::TailCall(n)
            | Instruction::VectorN(n)
            | Instruction::SetN(n) => {
                if *n > MAX_ARG_COUNT {
                    return Err(EvalError::invalid_form(format!(
                        "call/vector count {n} exceeds ceiling"
                    )));
                }
            }
            Instruction::MapN(n) => {
                if *n > MAX_ARG_COUNT {
                    return Err(EvalError::invalid_form(format!(
                        "map count {n} exceeds ceiling"
                    )));
                }
            }
            Instruction::Handler(table) => {
                if table.len() > MAX_STRUCTURED {
                    return Err(EvalError::invalid_form("handler table too large"));
                }
                for (_, target, _) in table.iter() {
                    if *target >= code_len {
                        return Err(index_err("handler target", *target));
                    }
                }
            }
            Instruction::WithHandlers(n) => {
                if *n > MAX_STRUCTURED {
                    return Err(EvalError::invalid_form(format!(
                        "with-handlers clause count {n} exceeds ceiling"
                    )));
                }
            }
            Instruction::RestartCase(table) => {
                if table.len() > MAX_STRUCTURED {
                    return Err(EvalError::invalid_form("restart table too large"));
                }
                for (_, arity, target) in table.iter() {
                    if *target >= code_len {
                        return Err(index_err("restart target", *target));
                    }
                    if *arity > MAX_ARG_COUNT {
                        return Err(EvalError::invalid_form(format!(
                            "restart arity {arity} exceeds ceiling"
                        )));
                    }
                }
            }
            Instruction::UnwindProtect(fns) => {
                if fns.len() > MAX_STRUCTURED {
                    return Err(EvalError::invalid_form("cleanup list too large"));
                }
                for index in fns.iter() {
                    if *index >= function_count {
                        return Err(index_err("cleanup function", *index));
                    }
                }
            }
            Instruction::Signal(n) | Instruction::InvokeRestart(n) => {
                if *n > MAX_ARG_COUNT {
                    return Err(EvalError::invalid_form(format!(
                        "signal count {n} exceeds ceiling"
                    )));
                }
            }
            Instruction::AttachBindingDoc(boxed) | Instruction::AttachNameDoc(boxed) => {
                if boxed.1 >= doc_count {
                    return Err(index_err("doc", boxed.1));
                }
            }
            Instruction::AttachValueDoc(idx)
            | Instruction::MethodDoc(idx)
            | Instruction::ModuleDoc(idx) => {
                if *idx >= doc_count {
                    return Err(index_err("doc", *idx));
                }
            }
            // R-EVAL-10 defconstant carries an optional doc index the
            // engine reads on the fresh-bind path — an out-of-range
            // index must be refused here, not panic at run time.
            Instruction::DefineConstant(boxed) if boxed.1.is_some() => {
                let idx = boxed.1.as_ref().unwrap();
                if *idx >= doc_count {
                    return Err(index_err("doc", *idx));
                }
            }
            // The lexical defconstant writes into a reserved local slot.
            Instruction::DefineConstantLocal(boxed) => {
                let slot = &boxed.0;
                if *slot >= local_size {
                    return Err(index_err("local", *slot));
                }
            }
            Instruction::AttachClassDoc(boxed) => {
                let (class_doc, slot_docs) = &**boxed;
                if let Some(idx) = class_doc
                    && *idx >= doc_count
                {
                    return Err(index_err("doc", *idx));
                }
                if slot_docs.len() > MAX_STRUCTURED {
                    return Err(EvalError::invalid_form("class doc slot list too large"));
                }
                for slot_doc in slot_docs {
                    if let Some(idx) = slot_doc
                        && *idx >= doc_count
                    {
                        return Err(index_err("doc", *idx));
                    }
                }
            }
            Instruction::StateLoad(index) | Instruction::StateStore(index) => {
                if *index >= local_size {
                    return Err(index_err("state local", *index));
                }
            }
            Instruction::ExtractResume(boxed) => {
                let (cont, states) = &**boxed;
                if *cont >= local_size {
                    return Err(index_err("local", *cont));
                }
                if states.len() > MAX_STRUCTURED {
                    return Err(EvalError::invalid_form(
                        "extract-resume state list too large",
                    ));
                }
                for (slot, local) in states {
                    if *local as usize >= local_size {
                        return Err(index_err("state local", *local as usize));
                    }
                    if *slot >= MAX_STRUCTURED as u32 {
                        return Err(EvalError::invalid_form(format!(
                            "state slot {} exceeds ceiling",
                            *slot
                        )));
                    }
                }
                if states.windows(2).any(|pair| pair[0].0 >= pair[1].0) {
                    return Err(EvalError::invalid_form(
                        "extract-resume state slots must be strictly increasing and unique",
                    ));
                }
            }
            _ => {}
        }
    }
    // ADR-088 §1.1: the ATOMIC stateful install carries its own counts —
    // bounded far below usize::MAX so the arm's `2 * clauses + states`
    // stack accounting is overflow-safe.
    for instruction in &record.code {
        if let Instruction::EffectHandlerWithStates(boxed) = instruction {
            let (clauses, states) = &**boxed;
            if *clauses > 1usize << 16 || *states > 1usize << 16 {
                return Err(EvalError::invalid_form(
                    "effect-handler-with-states counts exceed ceiling",
                ));
            }
        }
    }
    Ok(())
}

pub(crate) fn value_to_instruction(
    v: &Value,
    slots: &mut Vec<GlobalSlot>,
) -> Result<Instruction, EvalError> {
    let items = match v {
        Value::Vector(v) => v.clone(),
        Value::List(lp) => lp.items.clone(),
        _ => return Err(EvalError::custom("instruction must be vector/list")),
    };
    let op = match items.front() {
        Some(Value::Keyword(k)) => *k,
        Some(Value::Symbol(s)) => *s,
        Some(other) => {
            return Err(EvalError::custom(format!(
                "instruction op must be keyword/symbol, got {other}"
            )));
        }
        None => return Err(EvalError::custom("empty instruction")),
    };
    let arg = |i: usize| -> Result<Value, EvalError> {
        items
            .get(i)
            .cloned()
            .ok_or_else(|| EvalError::custom(format!("instruction {op} missing arg {i}")))
    };
    let int_arg = |i: usize| -> Result<usize, EvalError> {
        match arg(i)? {
            Value::Integer(n) => Ok(n as usize),
            other => Err(EvalError::custom(format!("expected int arg, got {other}"))),
        }
    };
    let str_arg = |i: usize| -> Result<String, EvalError> {
        match arg(i)? {
            Value::String(s) => Ok((s).to_string()),
            other => Err(EvalError::custom(format!(
                "expected string arg, got {other}"
            ))),
        }
    };
    let list_arg = |i: usize| -> Result<Vector<Value>, EvalError> {
        match arg(i)? {
            Value::List(lp) => Ok((*lp.items).clone()),
            Value::Vector(v) => Ok((*v).clone()),
            // ADR-053: nil IS the empty list — an empty argument list is
            // nil, not a type error.
            Value::Nil => Ok(Vector::new()),
            other => Err(EvalError::custom(format!("expected list arg, got {other}"))),
        }
    };
    // ADR-087 决定 2: a table entry is either the legacy category shape
    // `["name" target binding?]` (byte-identical with every older
    // artifact) or a class selector `[:class target binding?]` — the
    // selector VALUE itself was pushed by the compiler before the
    // `handler` instruction and is popped by the install, never carried
    // here.
    let table_arg = |i: usize| -> Result<Vec<(CatchSelector, usize, Option<String>)>, EvalError> {
        let v = list_arg(i)?;
        let mut out = Vec::with_capacity(v.len());
        for entry in v.iter() {
            let pair = match entry {
                Value::List(lp) => lp.items.clone(),
                Value::Vector(p) => p.clone(),
                _ => return Err(EvalError::custom("handler entry must be [name target]")),
            };
            if pair.len() < 2 || pair.len() > 3 {
                return Err(EvalError::custom(
                    "handler entry must be [name target binding?]",
                ));
            }
            let target = match &pair[1] {
                Value::Integer(i) => *i as usize,
                other => {
                    return Err(EvalError::custom(format!(
                        "handler target must be int, got {other}"
                    )));
                }
            };
            // Optional third field: the three-element catch binding name.
            // Absent = two-element shape (only *error* is bound).
            let binding = match pair.get(2) {
                None => None,
                Some(Value::String(s)) => Some(s.clone()),
                Some(Value::Nil) => None,
                Some(other) => {
                    return Err(EvalError::custom(format!(
                        "handler binding must be string or nil, got {other}"
                    )));
                }
            };
            let selector = match &pair[0] {
                Value::String(s) => CatchSelector::Category((s.clone()).to_string()),
                Value::Keyword(k) if k == "class" => CatchSelector::Class,
                other => {
                    return Err(EvalError::custom(format!(
                        "handler name must be string, got {other}"
                    )));
                }
            };
            out.push((selector, target, binding.map(String::from)));
        }
        Ok(out)
    };
    let ints_arg = |i: usize| -> Result<Vec<usize>, EvalError> {
        let v = list_arg(i)?;
        let mut out = Vec::with_capacity(v.len());
        for item in v.iter() {
            match item {
                Value::Integer(n) if *n >= 0 => out.push(*n as usize),
                other => {
                    return Err(EvalError::custom(format!(
                        "expected non-negative int list, got {other}"
                    )));
                }
            }
        }
        Ok(out)
    };
    let restart_arg = |i: usize| -> Result<Vec<(String, usize, usize)>, EvalError> {
        let v = list_arg(i)?;
        let mut out = Vec::with_capacity(v.len());
        for entry in v.iter() {
            let triple = match entry {
                Value::List(lp) => lp.items.clone(),
                Value::Vector(p) => p.clone(),
                _ => {
                    return Err(EvalError::custom(
                        "restart entry must be [name arity target]",
                    ));
                }
            };
            if triple.len() != 3 {
                return Err(EvalError::custom(
                    "restart entry must be [name arity target]",
                ));
            }
            let name = match &triple[0] {
                Value::String(s) => s.clone(),
                other => {
                    return Err(EvalError::custom(format!(
                        "restart name must be string, got {other}"
                    )));
                }
            };
            let arity = match &triple[1] {
                Value::Integer(i) if *i >= 0 => *i as usize,
                other => {
                    return Err(EvalError::custom(format!(
                        "restart arity must be non-negative int, got {other}"
                    )));
                }
            };
            let target = match &triple[2] {
                Value::Integer(i) => *i as usize,
                other => {
                    return Err(EvalError::custom(format!(
                        "restart target must be int, got {other}"
                    )));
                }
            };
            out.push((name.to_string(), arity, target));
        }
        Ok(out)
    };
    Ok(match op.as_str() {
        "const" => Instruction::Const(int_arg(1)?),
        "pop" => Instruction::Pop,
        "dup" => Instruction::Dup,
        "local" => Instruction::Local(int_arg(1)?),
        "capture" => Instruction::Capture(int_arg(1)?),
        "store" => Instruction::Store(int_arg(1)?),
        "store-capture" => Instruction::StoreCapture(int_arg(1)?),
        "set-local" => match (items.len(), arg(1)?) {
            (2, Value::Integer(index)) => Instruction::SetLocal(
                usize::try_from(index)
                    .map_err(|_| EvalError::invalid_form("negative set-local index"))?,
            ),
            _ => {
                return Err(EvalError::invalid_form(
                    "set-local requires one integer index",
                ));
            }
        },
        "bind" => Instruction::Bind(int_arg(1)?),
        "declare" => {
            if items.len() != 4 {
                return Err(EvalError::invalid_form(
                    "declare requires index, name and fallback",
                ));
            }
            let index = match arg(1)? {
                Value::Integer(index) => usize::try_from(index)
                    .map_err(|_| EvalError::invalid_form("negative declaration index"))?,
                _ => return Err(EvalError::invalid_form("declaration index must be integer")),
            };
            Instruction::Declare(Box::new((
                index,
                str_arg(2)?,
                value_to_binding_source(&arg(3)?)?,
            )))
        }
        "global" => {
            let name = str_arg(1)?;
            Instruction::Global(alloc_global_slot(slots, &name, SlotNs::Value)?)
        }
        "global-fn" => {
            let name = str_arg(1)?;
            Instruction::GlobalFn(alloc_global_slot(slots, &name, SlotNs::Fn)?)
        }
        "global-call" => {
            let name = str_arg(1)?;
            Instruction::GlobalCall(alloc_global_slot(slots, &name, SlotNs::Call)?)
        }
        "head-not-function" => Instruction::HeadNotFunction(Box::new(str_arg(1)?)),
        "head-not-function-binding" => Instruction::HeadNotFunctionBinding(Box::new((
            value_to_binding_source(&arg(1)?)?.ok_or_else(|| {
                EvalError::invalid_form("head-not-function-binding needs a slot source")
            })?,
            str_arg(2)?,
        ))),
        "set-global" => Instruction::SetGlobal(Box::new(str_arg(1)?)),
        "define-begin" => Instruction::DefineBegin(Box::new(str_arg(1)?)),
        "define-begin-local" => Instruction::DefineBeginLocal(Box::new((int_arg(1)?, str_arg(2)?))),
        "define-if-unbound-begin" => {
            Instruction::DefineIfUnboundBegin(Box::new((str_arg(1)?, int_arg(2)?)))
        }
        "define" => Instruction::Define(Box::new(str_arg(1)?)),
        "define-fn" => Instruction::DefineFn(Box::new(str_arg(1)?)),
        "define-if-unbound" => Instruction::DefineIfUnbound(Box::new(str_arg(1)?)),
        "define-constant" => {
            if items.len() != 3 {
                return Err(EvalError::invalid_form(
                    "define-constant requires name and optional doc index",
                ));
            }
            let doc = match arg(2)? {
                Value::Nil => None,
                Value::Integer(index) => Some(
                    usize::try_from(index)
                        .map_err(|_| EvalError::invalid_form("negative doc index"))?,
                ),
                other => {
                    return Err(EvalError::custom(format!(
                        "define-constant doc index must be int, got {other}"
                    )));
                }
            };
            Instruction::DefineConstant(Box::new((str_arg(1)?, doc)))
        }
        "define-constant-local" => {
            Instruction::DefineConstantLocal(Box::new((int_arg(1)?, str_arg(2)?)))
        }
        "head-not-callable" => Instruction::HeadNotCallable,
        "jump" => Instruction::Jump(int_arg(1)?),
        "jump-false" => Instruction::JumpFalse(int_arg(1)?),
        "jump-true" => Instruction::JumpTrue(int_arg(1)?),
        "closure" => Instruction::Closure(int_arg(1)?),
        "call" => Instruction::Call(int_arg(1)?),
        "tail-call" => Instruction::TailCall(int_arg(1)?),
        "return" => Instruction::Return,
        "call-cc" => Instruction::CallCC(int_arg(1)?),
        "vector" => Instruction::VectorN(int_arg(1)?),
        "set" => Instruction::SetN(int_arg(1)?),
        "map" => Instruction::MapN(int_arg(1)?),
        "quasi-conj" => match (items.len(), arg(1)?) {
            (2, Value::Boolean(splice)) => Instruction::QuasiConj(splice),
            _ => return Err(EvalError::invalid_form("quasi-conj requires one boolean")),
        },
        "quasi-list" if items.len() == 1 => Instruction::QuasiList,
        "quasi-set" if items.len() == 1 => Instruction::QuasiSet,
        "handler" => Instruction::Handler(Box::new(table_arg(1)?)),
        "unhandler" => Instruction::Unhandler,
        "clear-error" => Instruction::ClearError,
        "with-handlers" => match (items.len(), arg(1)?) {
            (2, Value::Integer(n)) if n >= 0 => Instruction::WithHandlers(n as usize),
            _ => {
                return Err(EvalError::invalid_form(
                    "with-handlers requires one non-negative count",
                ));
            }
        },
        "end-with-handlers" if items.len() == 1 => Instruction::EndWithHandlers,
        "restart-case" => Instruction::RestartCase(Box::new(restart_arg(1)?)),
        "end-restart-case" if items.len() == 1 => Instruction::EndRestartCase,
        "unwind-protect" => Instruction::UnwindProtect(Box::new(ints_arg(1)?)),
        "end-unwind-protect" if items.len() == 1 => Instruction::EndUnwindProtect,
        "dynamic-wind" if items.len() == 1 => Instruction::DynamicWind,
        "end-dynamic-wind" if items.len() == 1 => Instruction::EndDynamicWind,
        "with-extent" => match (items.len(), arg(1)?, arg(2)?) {
            (3, Value::Keyword(cleanup), Value::Keyword(reentry)) => {
                let cleanup = match cleanup.as_str() {
                    "each" => crate::vm::types::ExtentCleanup::EachExit,
                    "once" => crate::vm::types::ExtentCleanup::Once,
                    other => {
                        return Err(EvalError::invalid_form(format!(
                            "with-extent cleanup must be :each or :once, got :{other}"
                        )));
                    }
                };
                let reentry = match reentry.as_str() {
                    "allow" => crate::vm::types::ExtentReentry::Allow,
                    "deny" => crate::vm::types::ExtentReentry::Deny,
                    other => {
                        return Err(EvalError::invalid_form(format!(
                            "with-extent reentry must be :allow or :deny, got :{other}"
                        )));
                    }
                };
                Instruction::WithExtent(cleanup, reentry)
            }
            _ => {
                return Err(EvalError::invalid_form(
                    "with-extent requires one cleanup and one reentry keyword",
                ));
            }
        },
        "layer-begin" => match (items.len(), arg(1)?) {
            (2, Value::Keyword(kind)) => {
                let op = match crate::vm::types::LayerOp::from_keyword(kind.as_str()) {
                    Some(op) => op,
                    None => {
                        return Err(EvalError::invalid_form(format!(
                            "layer-begin op must be :activate, :mask or :mask-all, got :{}",
                            kind.as_str()
                        )));
                    }
                };
                Instruction::LayerBegin(op)
            }
            _ => {
                return Err(EvalError::invalid_form(
                    "layer-begin requires one op keyword",
                ));
            }
        },
        "layer-end" if items.len() == 1 => Instruction::LayerEnd,
        "effect-handler" => match (items.len(), arg(1)?) {
            (2, Value::Integer(n)) if n >= 0 => Instruction::EffectHandler(n as usize),
            _ => {
                return Err(EvalError::invalid_form(
                    "effect-handler requires one non-negative clause count",
                ));
            }
        },
        "perform" => match (items.len(), arg(1)?) {
            (2, Value::Integer(n)) if n >= 0 => Instruction::Perform(n as usize),
            _ => {
                return Err(EvalError::invalid_form(
                    "perform requires one non-negative arg count",
                ));
            }
        },
        "set-effect-handler-return" if items.len() == 1 => Instruction::SetEffectHandlerReturn,
        "set-effect-handler-else" if items.len() == 1 => Instruction::SetEffectHandlerElse,
        "set-effect-handler-once" => match (items.len(), arg(1)?) {
            (2, Value::Integer(n)) if n >= 0 => Instruction::SetEffectHandlerOnce(n as usize),
            _ => {
                return Err(EvalError::invalid_form(
                    "set-effect-handler-once requires one non-negative clause index",
                ));
            }
        },
        "set-effect-handler-shallow" if items.len() == 1 => Instruction::SetEffectHandlerShallow,
        "run-effect-handler-return" if items.len() == 1 => Instruction::RunEffectHandlerReturn,
        "end-effect-handler-return" if items.len() == 1 => Instruction::EndEffectHandlerReturn,
        "end-effect-handler" if items.len() == 1 => Instruction::EndEffectHandler,
        "deliver-pending" if items.len() == 1 => Instruction::DeliverPending,
        "effect-handler-with-states" => match (items.len(), arg(1)?, arg(2)?) {
            (3, Value::Integer(c), Value::Integer(s)) if c >= 0 && s >= 0 => {
                Instruction::EffectHandlerWithStates(Box::new((c as usize, s as usize)))
            }
            _ => {
                return Err(EvalError::invalid_form(
                    "effect-handler-with-states requires a clause count and a state count",
                ));
            }
        },
        "state-load" => match (items.len(), arg(1)?) {
            (2, Value::Integer(n)) if n >= 0 => Instruction::StateLoad(n as usize),
            _ => {
                return Err(EvalError::invalid_form(
                    "state-load requires one non-negative local index",
                ));
            }
        },
        "state-store" => match (items.len(), arg(1)?) {
            (2, Value::Integer(n)) if n >= 0 => Instruction::StateStore(n as usize),
            _ => {
                return Err(EvalError::invalid_form(
                    "state-store requires one non-negative local index",
                ));
            }
        },
        "extract-resume" => match (items.len(), arg(1)?, arg(2)?) {
            (3, Value::Integer(cont), states_val)
                if cont >= 0 && states_val.seq_items().is_some() =>
            {
                let states = states_val.seq_items().unwrap();
                let mut pairs: Vec<(u32, usize)> = Vec::with_capacity(states.len());
                for pair in states.iter() {
                    let Some(entry) = pair.seq_items() else {
                        return Err(EvalError::invalid_form(
                            "extract-resume state entries must be [slot local] pairs",
                        ));
                    };
                    if entry.len() != 2 {
                        return Err(EvalError::invalid_form(
                            "extract-resume state entries must be [slot local] pairs",
                        ));
                    }
                    let slot = match &entry[0] {
                        Value::Integer(n) if *n >= 0 => *n as u32,
                        other => {
                            return Err(EvalError::invalid_form(format!(
                                "extract-resume state slot must be a non-negative integer, got {other}"
                            )));
                        }
                    };
                    let local = match &entry[1] {
                        Value::Integer(n) if *n >= 0 => *n as usize,
                        other => {
                            return Err(EvalError::invalid_form(format!(
                                "extract-resume state local must be a non-negative integer, got {other}"
                            )));
                        }
                    };
                    pairs.push((slot, local));
                }
                Instruction::ExtractResume(Box::new((cont as usize, pairs)))
            }
            _ => {
                return Err(EvalError::invalid_form(
                    "extract-resume requires a cont local and a state-pair list",
                ));
            }
        },
        "values" => match (items.len(), arg(1)?) {
            (2, Value::Integer(n)) if n >= 0 => Instruction::Values(n as u32),
            _ => {
                return Err(EvalError::invalid_form(
                    "values requires one non-negative count",
                ));
            }
        },
        "mv-bind" => match (items.len(), arg(1)?) {
            (2, Value::Vector(pair)) if pair.len() == 2 => {
                let first = match &pair[0] {
                    Value::Integer(n) if *n >= 0 => *n as u32,
                    _ => {
                        return Err(EvalError::invalid_form(
                            "mv-bind requires non-negative slots",
                        ));
                    }
                };
                let count = match &pair[1] {
                    Value::Integer(n) if *n >= 0 => *n as u32,
                    _ => {
                        return Err(EvalError::invalid_form(
                            "mv-bind requires non-negative slots",
                        ));
                    }
                };
                Instruction::MvBind(first, count)
            }
            _ => {
                return Err(EvalError::invalid_form(
                    "mv-bind requires a [first-slot count] pair",
                ));
            }
        },
        "mv-list" if items.len() == 1 => Instruction::MvList,
        "nth-value" if items.len() == 1 => Instruction::NthValue,
        "mv-collect" => match (items.len(), arg(1)?) {
            (2, Value::Integer(n)) if n >= 0 => Instruction::MvCollect(n as usize),
            _ => {
                return Err(EvalError::invalid_form(
                    "mv-collect requires one non-negative slot",
                ));
            }
        },
        "mv-call" if items.len() == 1 => Instruction::MvCall,
        "mv-seal" if items.len() == 1 => Instruction::MvSeal,
        "signal" => match (items.len(), arg(1)?) {
            (2, Value::Integer(n)) if n >= 0 => Instruction::Signal(n as usize),
            _ => {
                return Err(EvalError::invalid_form(
                    "signal requires one non-negative count",
                ));
            }
        },
        "invoke-restart" => match (items.len(), arg(1)?) {
            (2, Value::Integer(n)) if n >= 0 => Instruction::InvokeRestart(n as usize),
            _ => {
                return Err(EvalError::invalid_form(
                    "invoke-restart requires one non-negative count",
                ));
            }
        },
        "find-restart" if items.len() == 1 => Instruction::FindRestart,
        "condition?" if items.len() == 1 => Instruction::ConditionQ,
        "metadata" => Instruction::Metadata(Box::new(str_arg(1)?)),
        "macro" => Instruction::Macro(Box::new(str_arg(1)?)),
        "macro-rules" => Instruction::MacroRules(Box::new(str_arg(1)?)),
        "module" => Instruction::Module,
        "method" => Instruction::Method,
        "class" => Instruction::Class(int_arg(1)?),
        "documentation-name" => Instruction::DocumentationName(Box::new(str_arg(1)?)),
        "documentation-value" if items.len() == 1 => Instruction::DocumentationValue,
        "set-documentation-name" => Instruction::SetDocumentationName(Box::new(str_arg(1)?)),
        "set-documentation-value" if items.len() == 1 => Instruction::SetDocumentationValue,
        "attach-binding-doc" => Instruction::AttachBindingDoc(Box::new((str_arg(1)?, int_arg(2)?))),
        "attach-value-doc" => Instruction::AttachValueDoc(int_arg(1)?),
        "attach-name-doc" => Instruction::AttachNameDoc(Box::new((str_arg(1)?, int_arg(2)?))),
        "attach-class-doc" => {
            let opt_idx = |v: &Value| -> Result<Option<usize>, EvalError> {
                match v {
                    Value::Nil => Ok(None),
                    Value::Integer(n) if *n >= 0 => Ok(Some(*n as usize)),
                    other => Err(EvalError::custom(format!(
                        "expected doc index or nil, got {other}"
                    ))),
                }
            };
            let class_doc = opt_idx(&arg(1)?)?;
            let slot_docs = list_arg(2)?
                .iter()
                .map(opt_idx)
                .collect::<Result<Vec<_>, _>>()?;
            Instruction::AttachClassDoc(Box::new((class_doc, slot_docs)))
        }
        "method-doc" => Instruction::MethodDoc(int_arg(1)?),
        "module-doc" => Instruction::ModuleDoc(int_arg(1)?),
        other => return Err(EvalError::custom(format!("unknown opcode: {other}"))),
    })
}

pub(crate) fn value_to_binding_source(value: &Value) -> Result<Option<BindingSource>, EvalError> {
    if matches!(value, Value::Nil) {
        return Ok(None);
    }
    let Value::Vector(parts) = value else {
        return Err(EvalError::invalid_form(
            "declaration fallback must be vector or nil",
        ));
    };
    if parts.len() != 2 {
        return Err(EvalError::invalid_form("invalid declaration fallback"));
    }
    match (&parts[0], &parts[1]) {
        (Value::Keyword(kind), Value::Integer(index)) if kind == "local" || kind == "capture" => {
            let index = usize::try_from(*index)
                .map_err(|_| EvalError::invalid_form("negative declaration fallback index"))?;
            Ok(Some(if kind == "local" {
                BindingSource::Local(index)
            } else {
                BindingSource::Capture(index)
            }))
        }
        (Value::Keyword(kind), Value::String(name)) if kind == "global" => {
            Ok(Some(BindingSource::Global((name.clone()).to_string())))
        }
        _ => Err(EvalError::invalid_form("invalid declaration fallback")),
    }
}

pub(crate) fn binding_source_to_value(source: &Option<BindingSource>) -> Value {
    match source {
        Some(BindingSource::Local(index)) => Value::Vector(Arc::new(vector![
            Value::Keyword("local".into()),
            Value::Integer(*index as i64)
        ])),
        Some(BindingSource::Capture(index)) => Value::Vector(Arc::new(vector![
            Value::Keyword("capture".into()),
            Value::Integer(*index as i64)
        ])),
        Some(BindingSource::Global(name)) => Value::Vector(Arc::new(vector![
            Value::Keyword("global".into()),
            Value::String((name.clone()).into())
        ])),
        None => Value::Nil,
    }
}

pub(crate) fn value_to_constant(v: &Value) -> Result<Constant, EvalError> {
    // The compiler emits two encodings for a constant: a tagged Vector
    // (the canonical portable form `[:kind payload]`) and a tagged Map
    // (the JSON-friendly form `{:kind :keyword :value "x"}`). Both must
    // decode to the same `Constant` so the wire format is round-trip-safe.
    match v {
        Value::Vector(items) => value_to_constant_vector(items),
        Value::List(lp) => value_to_constant_vector(&lp.items),
        Value::Map(map) => value_to_constant_map(map),
        _ => Err(EvalError::custom(format!(
            "constant must be a map or vector, got {v}"
        ))),
    }
}

pub(crate) fn value_to_constant_vector(items: &Vector<Value>) -> Result<Constant, EvalError> {
    let tag = items
        .front()
        .ok_or_else(|| EvalError::custom("constant vector must have at least one element"))?;
    let kind = match tag {
        Value::Keyword(k) => *k,
        Value::Symbol(s) => *s,
        other => {
            return Err(EvalError::custom(format!(
                "constant tag must be keyword/symbol, got {other}"
            )));
        }
    };
    let arg = |i: usize| -> Result<&Value, EvalError> {
        items
            .get(i)
            .ok_or_else(|| EvalError::custom(format!("constant [{kind}] missing arg {i}")))
    };
    let int_arg = |i: usize| -> Result<i64, EvalError> {
        match arg(i)? {
            Value::Integer(n) => Ok(*n),
            other => Err(EvalError::custom(format!(
                "expected integer arg, got {other}"
            ))),
        }
    };
    let str_arg = |i: usize| -> Result<String, EvalError> {
        match arg(i)? {
            Value::String(s) => Ok((s.clone()).to_string()),
            other => Err(EvalError::custom(format!(
                "expected string arg, got {other}"
            ))),
        }
    };
    let vec_arg = |i: usize| -> Result<Vector<usize>, EvalError> {
        match arg(i)? {
            seq if seq.seq_items().is_some() => seq
                .seq_items()
                .unwrap()
                .iter()
                .map(|x| match x {
                    Value::Integer(n) => Ok(*n as usize),
                    other => Err(EvalError::custom(format!(
                        "vector entry must be integer, got {other}"
                    ))),
                })
                .collect(),
            other => Err(EvalError::custom(format!(
                "expected vector arg, got {other}"
            ))),
        }
    };
    let pair_vec = |i: usize| -> Result<Vector<(usize, usize)>, EvalError> {
        match arg(i)? {
            seq if seq.seq_items().is_some() => seq
                .seq_items()
                .unwrap()
                .iter()
                .map(|x| {
                    let pair = match x {
                        Value::Vector(p) => p,
                        Value::List(lp) => &lp.items,
                        _ => return Err(EvalError::custom("map entry must be a vector")),
                    };
                    if pair.len() != 2 {
                        return Err(EvalError::custom("map entry must have exactly two entries"));
                    }
                    let key = match &pair[0] {
                        Value::Integer(n) => *n as usize,
                        _ => return Err(EvalError::custom("map key index must be integer")),
                    };
                    let val = match &pair[1] {
                        Value::Integer(n) => *n as usize,
                        _ => return Err(EvalError::custom("map val index must be integer")),
                    };
                    Ok((key, val))
                })
                .collect(),
            other => Err(EvalError::custom(format!(
                "expected vector arg, got {other}"
            ))),
        }
    };
    let idx_arg = |i: usize, what: &str| -> Result<usize, EvalError> {
        match arg(i)? {
            Value::Integer(n) if *n >= 0 => usize::try_from(*n)
                .map_err(|_| EvalError::custom(format!(":{what} index out of range"))),
            other => Err(EvalError::custom(format!(
                ":{what} index must be a non-negative integer, got {other}"
            ))),
        }
    };
    Ok(match kind.as_str() {
        "nil" => Constant::Nil,
        "boolean" => Constant::Boolean(int_arg(1)? != 0),
        "integer" => Constant::Integer(int_arg(1)?),
        "bigint" => Constant::BigInt(
            str_arg(1)?
                .parse()
                .map_err(|e| EvalError::custom(format!("malformed bigint constant: {e}")))?,
        ),
        "float" => Constant::FloatBits(int_arg(1)? as u64),
        "string" => Constant::String(str_arg(1)?),
        "symbol" => Constant::Symbol(str_arg(1)?),
        "keyword" => Constant::Keyword(str_arg(1)?),
        "char" => {
            let s = str_arg(1)?;
            let c = s
                .chars()
                .next()
                .ok_or_else(|| EvalError::custom("empty char literal"))?;
            Constant::Char(c)
        }
        "list" => Constant::List(vec_arg(1)?),
        "vector" => Constant::Vector(vec_arg(1)?),
        "set" => Constant::Set(vec_arg(1)?),
        "map" => Constant::Map(pair_vec(1)?),
        // ADR-053: [:dotted [spine... tail]] — the LAST index is the
        // improper tail.
        "dotted" => {
            let idxs = vec_arg(1)?;
            if idxs.is_empty() {
                return Err(EvalError::custom(
                    "dotted constant requires spine and tail indices",
                ));
            }
            Constant::Dotted(idxs)
        }
        "rational" => Constant::Rational(exact_ratio_from_text(&str_arg(1)?)?),
        "complex" => {
            if items.len() != 3 {
                return Err(EvalError::custom(
                    "complex constant requires [complex real imag]",
                ));
            }
            Constant::Complex(idx_arg(1, "real")?, idx_arg(2, "imag")?)
        }
        other => return Err(EvalError::custom(format!("unknown constant kind: {other}"))),
    })
}

pub(crate) fn value_to_constant_map(
    map: &im::HashMap<Value, Value>,
) -> Result<Constant, EvalError> {
    let kind = match map.get(&Value::Keyword("kind".into())) {
        Some(Value::Keyword(k)) => *k,
        Some(other) => {
            return Err(EvalError::custom(format!(
                "constant kind must be keyword, got {other}"
            )));
        }
        None => return Err(EvalError::custom("constant missing :kind")),
    };
    let int_val = |k: &str| -> Result<i64, EvalError> {
        match map.get(&Value::Keyword(k.into())) {
            Some(Value::Integer(i)) => Ok(*i),
            Some(other) => Err(EvalError::custom(format!(
                ":{k} must be integer, got {other}"
            ))),
            None => Err(EvalError::custom(format!("constant missing :{k}"))),
        }
    };
    let bool_val = |k: &str| -> Result<bool, EvalError> {
        match map.get(&Value::Keyword(k.into())) {
            Some(Value::Boolean(b)) => Ok(*b),
            Some(other) => Err(EvalError::custom(format!(
                ":{k} must be boolean, got {other}"
            ))),
            None => Err(EvalError::custom(format!("constant missing :{k}"))),
        }
    };
    let str_val = |k: &str| -> Result<String, EvalError> {
        match map.get(&Value::Keyword(k.into())) {
            Some(Value::String(s)) => Ok((s.clone()).to_string()),
            Some(other) => Err(EvalError::custom(format!(
                ":{k} must be string, got {other}"
            ))),
            None => Err(EvalError::custom(format!("constant missing :{k}"))),
        }
    };
    let idx_vec = |k: &str| -> Result<Vector<usize>, EvalError> {
        match map.get(&Value::Keyword(k.into())) {
            Some(seq) if seq.seq_items().is_some() => seq
                .seq_items()
                .unwrap()
                .iter()
                .map(|x| match x {
                    Value::Integer(i) => Ok(*i as usize),
                    other => Err(EvalError::custom(format!(
                        ":{k} entries must be int, got {other}"
                    ))),
                })
                .collect(),
            Some(other) => Err(EvalError::custom(format!(
                ":{k} must be vector, got {other}"
            ))),
            None => Err(EvalError::custom(format!("constant missing :{k}"))),
        }
    };
    let pair_vec = |k: &str| -> Result<Vector<(usize, usize)>, EvalError> {
        match map.get(&Value::Keyword(k.into())) {
            Some(seq) if seq.seq_items().is_some() => seq
                .seq_items()
                .unwrap()
                .iter()
                .map(|x| {
                    let pair = match x {
                        Value::Vector(p) => p.clone(),
                        Value::List(lp) => lp.items.clone(),
                        _ => return Err(EvalError::custom("map entry must be [key val]")),
                    };
                    if pair.len() != 2 {
                        return Err(EvalError::custom("map entry must be [key val]"));
                    }
                    let key = match &pair[0] {
                        Value::Integer(i) => *i as usize,
                        _ => return Err(EvalError::custom("map key index must be int")),
                    };
                    let val = match &pair[1] {
                        Value::Integer(i) => *i as usize,
                        _ => return Err(EvalError::custom("map val index must be int")),
                    };
                    Ok((key, val))
                })
                .collect(),
            Some(other) => Err(EvalError::custom(format!(
                ":{k} must be vector, got {other}"
            ))),
            None => Err(EvalError::custom(format!("constant missing :{k}"))),
        }
    };
    let idx_val = |k: &str| -> Result<usize, EvalError> {
        match map.get(&Value::Keyword(k.into())) {
            Some(Value::Integer(i)) if *i >= 0 => usize::try_from(*i)
                .map_err(|_| EvalError::custom(format!(":{k} index out of range"))),
            Some(other) => Err(EvalError::custom(format!(
                ":{k} must be a non-negative integer, got {other}"
            ))),
            None => Err(EvalError::custom(format!("constant missing :{k}"))),
        }
    };
    Ok(match kind.as_str() {
        "nil" => Constant::Nil,
        "boolean" => Constant::Boolean(bool_val("value")?),
        "integer" => Constant::Integer(int_val("value")?),
        "bigint" => Constant::BigInt(
            str_val("value")?
                .parse()
                .map_err(|e| EvalError::custom(format!("malformed bigint constant: {e}")))?,
        ),
        "float" => Constant::FloatBits(int_val("value")? as u64),
        "string" => Constant::String(str_val("value")?),
        "symbol" => Constant::Symbol(str_val("value")?),
        "keyword" => Constant::Keyword(str_val("value")?),
        "char" => {
            let s = str_val("value")?;
            let c = s
                .chars()
                .next()
                .ok_or_else(|| EvalError::custom("empty char literal"))?;
            Constant::Char(c)
        }
        "list" => Constant::List(idx_vec("value")?),
        "vector" => Constant::Vector(idx_vec("value")?),
        "set" => Constant::Set(idx_vec("value")?),
        "map" => Constant::Map(pair_vec("value")?),
        // ADR-053: {:kind :dotted :value [spine... tail]} — the LAST index
        // is the improper tail.
        "dotted" => {
            let idxs = idx_vec("value")?;
            if idxs.is_empty() {
                return Err(EvalError::custom(
                    "dotted constant requires spine and tail indices",
                ));
            }
            Constant::Dotted(idxs)
        }
        "rational" => Constant::Rational(exact_ratio_from_text(&str_val("value")?)?),
        "complex" => Constant::Complex(idx_val("real")?, idx_val("imag")?),
        other => return Err(EvalError::custom(format!("unknown constant kind: {other}"))),
    })
}

/// ADR-087 §4.3 (R-MOD-13): namespace keywords (`::foo` / `::alias/foo`,
/// whose keyword text keeps the leading colon) resolve at VALUE
/// PRODUCTION under the defining module's lexical scope — the same seam
/// the AST face uses — so a quoted datum or composite constant carries
/// the expansion too. The raw text rides the wire/image unchanged; the
/// env-free callers (image inspection, metadata) pass `None` and keep
/// the raw spelling. Plain `:foo` never enters the expansion.
pub(crate) fn constant_to_value(
    _all: &[Constant],
    c: &Constant,
    env: Option<&Gc<Env>>,
) -> Result<Value, EvalError> {
    Ok(match c {
        Constant::Nil => Value::Nil,
        Constant::Boolean(b) => Value::Boolean(*b),
        Constant::Integer(i) => Value::Integer(*i),
        Constant::BigInt(b) => Value::BigInt(std::sync::Arc::new(b.clone())),
        Constant::FloatBits(b) => Value::Float(f64::from_bits(*b)),
        Constant::String(s) => Value::String((s.clone()).into()),
        Constant::Symbol(s) => Value::Symbol((s.clone()).into()),
        Constant::Keyword(s) => {
            if s.starts_with(':') {
                match env {
                    Some(env) => Value::Keyword(
                        (crate::special::module_forms::expand_ns_keyword_in_env(s, env)?).into(),
                    ),
                    None => Value::Keyword((s.clone()).into()),
                }
            } else {
                Value::Keyword((s.clone()).into())
            }
        }
        Constant::Char(c) => Value::Char(*c),
        Constant::List(idxs) | Constant::Vector(idxs) => {
            let kind_matches = matches!(c, Constant::Vector(_));
            let mut out: Vector<Value> = Vector::new();
            for i in idxs.iter() {
                out.push_back(indexed_constant(_all, *i, env)?);
            }
            if kind_matches {
                Value::Vector(Arc::new(out))
            } else {
                Value::from_spine(Arc::new(out))
            }
        }
        Constant::Set(idxs) => {
            let mut out = Vec::with_capacity(idxs.len());
            for i in idxs.iter() {
                out.push(indexed_constant(_all, *i, env)?);
            }
            Value::set(out)
        }
        Constant::Map(entries) => {
            let mut map: ImHashMap<Value, Value> = ImHashMap::new();
            for (k, v) in entries.iter() {
                map.insert(
                    indexed_constant(_all, *k, env)?,
                    indexed_constant(_all, *v, env)?,
                );
            }
            Value::Map(std::sync::Arc::new(map))
        }
        // ADR-053: the improper tail is the LAST index; the spine is
        // everything before it. `Value::dotted` applies the
        // normalization invariants (Nil tail strips, List tail
        // flattens, empty spine collapses).
        Constant::Dotted(idxs) => {
            let last = idxs
                .len()
                .checked_sub(1)
                .ok_or_else(|| EvalError::custom("dotted constant needs a tail"))?;
            let mut spine_values: Vector<Value> = Vector::new();
            for i in idxs.iter().take(last) {
                spine_values.push_back(indexed_constant(_all, *i, env)?);
            }
            let tail = indexed_constant(_all, idxs[last], env)?;
            Value::dotted(spine_values, tail)
        }
        Constant::Rational(r) => {
            if r.is_integer() {
                // The tower keeps integers out of the Rational layer.
                let exact = r.to_integer();
                match num_traits::ToPrimitive::to_i64(&exact) {
                    Some(i) => Value::Integer(i),
                    None => Value::BigInt(Arc::new(exact)),
                }
            } else {
                Value::Rational(Arc::new(r.clone()))
            }
        }
        Constant::Complex(real, imag) => Value::Complex(Arc::new((
            indexed_constant(_all, *real, env)?,
            indexed_constant(_all, *imag, env)?,
        ))),
    })
}

/// Parse the exact decimal text of a rational constant ("3/2"). The wire
/// carries the text, never a float — a rational that lost precision on
/// the way here would be a different number. A text that is not a
/// reduced rational is a typed refusal, not a silent zero.
fn exact_ratio_from_text(text: &str) -> Result<num_rational::Ratio<num_bigint::BigInt>, EvalError> {
    let (numer, denom) = text
        .split_once('/')
        .ok_or_else(|| EvalError::custom(format!("rational constant text is not n/d: {text}")))?;
    let n = num_bigint::BigInt::parse_bytes(numer.as_bytes(), 10).ok_or_else(|| {
        EvalError::custom(format!("rational numerator is not an integer: {numer}"))
    })?;
    let d = num_bigint::BigInt::parse_bytes(denom.as_bytes(), 10).ok_or_else(|| {
        EvalError::custom(format!("rational denominator is not an integer: {denom}"))
    })?;
    if d == num_bigint::BigInt::from(0u8) {
        return Err(EvalError::custom(
            "rational constant has a zero denominator",
        ));
    }
    Ok(num_rational::Ratio::new(n, d))
}

pub(crate) fn indexed_constant(
    all: &[Constant],
    i: usize,
    env: Option<&Gc<Env>>,
) -> Result<Value, EvalError> {
    let c = all
        .get(i)
        .ok_or_else(|| EvalError::custom(format!("constant index {i} out of range")))?;
    constant_to_value(all, c, env)
}

pub(crate) fn artifact_to_value(a: &ModuleArtifact) -> Value {
    let mut map: ImHashMap<Value, Value> = ImHashMap::new();
    map.insert(
        Value::Keyword("version".into()),
        Value::Integer(a.version as i64),
    );
    map.insert(
        Value::Keyword("name".into()),
        Value::String((a.name.clone()).into()),
    );
    map.insert(
        Value::Keyword("entry".into()),
        Value::Integer(a.entry as i64),
    );
    map.insert(
        Value::Keyword("functions".into()),
        Value::Vector(Arc::new(
            a.functions
                .iter()
                .map(|r| record_to_value(r, &a.slots))
                .collect(),
        )),
    );
    map.insert(
        Value::Keyword("constants".into()),
        Value::Vector(Arc::new(
            a.constants.iter().map(constant_to_value_marker).collect(),
        )),
    );
    if !a.docs.is_empty() {
        map.insert(
            Value::Keyword("docs".into()),
            Value::Vector(Arc::new(a.docs.iter().map(doc_to_value).collect())),
        );
    }
    if let Some(source) = &a.source {
        map.insert(
            Value::Keyword("source".into()),
            Value::String((source.text.clone()).into()),
        );
    }
    if let Some(name) = &a.entry_name {
        map.insert(
            Value::Keyword("entry-name".into()),
            Value::String((name.clone()).into()),
        );
    }
    Value::Map(std::sync::Arc::new(map))
}

pub(crate) fn record_to_value(r: &FunctionRecord, slots: &[GlobalSlot]) -> Value {
    let mut map: ImHashMap<Value, Value> = ImHashMap::new();
    if let Some(name) = &r.name {
        map.insert(
            Value::Keyword("name".into()),
            Value::String((name.clone()).into()),
        );
    }
    map.insert(
        Value::Keyword("params".into()),
        Value::Vector(Arc::new(
            r.params
                .iter()
                .map(|s| Value::String((s.clone()).into()))
                .collect(),
        )),
    );
    map.insert(
        Value::Keyword("rest".into()),
        match &r.rest {
            Some(s) => Value::String((s.clone()).into()),
            None => Value::Nil,
        },
    );
    map.insert(
        Value::Keyword("locals".into()),
        Value::Integer(r.locals as i64),
    );

    if !r.state_locals.is_empty() {
        map.insert(
            Value::Keyword("state-locals".into()),
            Value::Vector(Arc::new(
                r.state_locals
                    .iter()
                    .map(|s| Value::Integer(*s as i64))
                    .collect(),
            )),
        );
    }
    map.insert(
        Value::Keyword("captures".into()),
        Value::Vector(Arc::new(r.captures.clone())),
    );
    map.insert(
        Value::Keyword("code".into()),
        Value::Vector(Arc::new(
            r.code
                .iter()
                .map(|i| instruction_to_value(i, slots))
                .collect(),
        )),
    );
    map.insert(
        Value::Keyword("debug".into()),
        Value::Vector(Arc::new(
            r.debug
                .iter()
                .map(|d| match d {
                    Some((line, col)) => Value::Vector(Arc::new(vector![
                        Value::Integer(*line as i64),
                        Value::Integer(*col as i64)
                    ])),
                    None => Value::Nil,
                })
                .collect(),
        )),
    );
    if let Some(doc) = &r.doc {
        map.insert(
            Value::Keyword("doc".into()),
            Value::String((doc.clone()).into()),
        );
    }
    if let Some(fmt) = r.doc_format
        && let Some(kw) = fmt.keyword()
    {
        map.insert(
            Value::Keyword("doc-format".into()),
            Value::Keyword(kw.into()),
        );
    }
    Value::Map(std::sync::Arc::new(map))
}

pub(crate) fn instruction_to_value(i: &Instruction, slots: &[GlobalSlot]) -> Value {
    let v = |x: Value| Value::Vector(Arc::new(vector![x]));
    let vv = |a: Value, b: Value| Value::Vector(Arc::new(vector![a, b]));
    let vvv = |a: Value, b: Value, c: Value| Value::Vector(Arc::new(vector![a, b, c]));
    // Slot operands render back to the wire-visible payload: the global
    // slot table is internal structure, so a Global(slot) instruction
    // round-trips as the compiler's original `[:global "name"]`.
    let slot_name = |index: u32| -> String {
        slots
            .get(index as usize)
            .map(|slot| slot.name.clone())
            .unwrap_or_default()
    };
    match i {
        Instruction::Const(n) => vv(Value::Keyword("const".into()), Value::Integer(*n as i64)),
        Instruction::Pop => v(Value::Keyword("pop".into())),
        Instruction::Dup => v(Value::Keyword("dup".into())),
        Instruction::Local(n) => vv(Value::Keyword("local".into()), Value::Integer(*n as i64)),
        Instruction::Capture(n) => vv(Value::Keyword("capture".into()), Value::Integer(*n as i64)),
        Instruction::Store(n) => vv(Value::Keyword("store".into()), Value::Integer(*n as i64)),
        Instruction::StoreCapture(n) => vv(
            Value::Keyword("store-capture".into()),
            Value::Integer(*n as i64),
        ),
        Instruction::SetLocal(n) => vv(
            Value::Keyword("set-local".into()),
            Value::Integer(*n as i64),
        ),
        Instruction::Bind(n) => vv(Value::Keyword("bind".into()), Value::Integer(*n as i64)),
        Instruction::Declare(boxed) => {
            let (index, name, fallback) = &**boxed;
            Value::Vector(Arc::new(vector![
                Value::Keyword("declare".into()),
                Value::Integer(*index as i64),
                Value::String((name.clone()).into()),
                binding_source_to_value(fallback),
            ]))
        }
        Instruction::Global(index) => vv(
            Value::Keyword("global".into()),
            Value::String((slot_name(*index)).into()),
        ),
        Instruction::GlobalFn(index) => vv(
            Value::Keyword("global-fn".into()),
            Value::String((slot_name(*index)).into()),
        ),
        Instruction::GlobalCall(index) => vv(
            Value::Keyword("global-call".into()),
            Value::String((slot_name(*index)).into()),
        ),
        Instruction::HeadNotFunction(name) => vv(
            Value::Keyword("head-not-function".into()),
            Value::String(((**name).clone()).into()),
        ),
        Instruction::HeadNotFunctionBinding(boxed) => {
            let (source, name) = &**boxed;
            Value::Vector(Arc::new(vector![
                Value::Keyword("head-not-function-binding".into()),
                binding_source_to_value(&Some(source.clone())),
                Value::String((name.clone()).into()),
            ]))
        }
        Instruction::SetGlobal(s) => vv(
            Value::Keyword("set-global".into()),
            Value::String(((**s).clone()).into()),
        ),
        Instruction::DefineBegin(s) => vv(
            Value::Keyword("define-begin".into()),
            Value::String(((**s).clone()).into()),
        ),
        Instruction::DefineBeginLocal(boxed) => {
            let (slot, name) = &**boxed;
            Value::Vector(Arc::new(vector![
                Value::Keyword("define-begin-local".into()),
                Value::Integer(*slot as i64),
                Value::String((name.clone()).into()),
            ]))
        }
        Instruction::DefineIfUnboundBegin(boxed) => {
            let (name, target) = &**boxed;
            Value::Vector(Arc::new(vector![
                Value::Keyword("define-if-unbound-begin".into()),
                Value::String((name.clone()).into()),
                Value::Integer(*target as i64),
            ]))
        }
        Instruction::Define(s) => vv(
            Value::Keyword("define".into()),
            Value::String(((**s).clone()).into()),
        ),
        Instruction::DefineFn(s) => vv(
            Value::Keyword("define-fn".into()),
            Value::String(((**s).clone()).into()),
        ),
        Instruction::DefineIfUnbound(s) => vv(
            Value::Keyword("define-if-unbound".into()),
            Value::String(((**s).clone()).into()),
        ),
        Instruction::DefineConstant(boxed) => {
            let (name, doc) = &**boxed;
            vvv(
                Value::Keyword("define-constant".into()),
                Value::String((name.clone()).into()),
                doc.map_or(Value::Nil, |index| Value::Integer(index as i64)),
            )
        }
        Instruction::DefineConstantLocal(boxed) => {
            let (slot, name) = &**boxed;
            vvv(
                Value::Keyword("define-constant-local".into()),
                Value::Integer(*slot as i64),
                Value::String((name.clone()).into()),
            )
        }
        Instruction::HeadNotCallable => v(Value::Keyword("head-not-callable".into())),
        Instruction::Jump(n) => vv(Value::Keyword("jump".into()), Value::Integer(*n as i64)),
        Instruction::JumpFalse(n) => vv(
            Value::Keyword("jump-false".into()),
            Value::Integer(*n as i64),
        ),
        Instruction::JumpTrue(n) => vv(
            Value::Keyword("jump-true".into()),
            Value::Integer(*n as i64),
        ),
        Instruction::Closure(n) => vv(Value::Keyword("closure".into()), Value::Integer(*n as i64)),
        Instruction::Call(n) => vv(Value::Keyword("call".into()), Value::Integer(*n as i64)),
        Instruction::TailCall(n) => vv(
            Value::Keyword("tail-call".into()),
            Value::Integer(*n as i64),
        ),
        Instruction::Return => v(Value::Keyword("return".into())),
        Instruction::CallCC(resume) => vv(
            Value::Keyword("call-cc".into()),
            Value::Integer(*resume as i64),
        ),
        Instruction::VectorN(n) => vv(Value::Keyword("vector".into()), Value::Integer(*n as i64)),
        Instruction::SetN(n) => vv(Value::Keyword("set".into()), Value::Integer(*n as i64)),
        Instruction::MapN(n) => vv(Value::Keyword("map".into()), Value::Integer(*n as i64)),
        Instruction::QuasiConj(splice) => {
            vv(Value::Keyword("quasi-conj".into()), Value::Boolean(*splice))
        }
        Instruction::QuasiList => v(Value::Keyword("quasi-list".into())),
        Instruction::QuasiSet => v(Value::Keyword("quasi-set".into())),
        Instruction::Handler(table) => vv(
            Value::Keyword("handler".into()),
            Value::Vector(Arc::new(
                table
                    .iter()
                    .map(|(selector, target, binding)| {
                        let head = match selector {
                            // Legacy category entry — the historical
                            // three-vector, byte-identical.
                            CatchSelector::Category(name) => Value::String((name.clone()).into()),
                            // ADR-087 决定 2: a class selector entry. The
                            // selector VALUE rode the operand stack before
                            // this instruction; only the target and binding
                            // are recorded.
                            CatchSelector::Class => Value::Keyword("class".into()),
                        };
                        Value::Vector(Arc::new(vector![
                            head,
                            Value::Integer(*target as i64),
                            // Three-element catch binding name, or nil for
                            // the two-element shape.
                            binding
                                .clone()
                                .map(|s| Value::String(s.into()))
                                .unwrap_or(Value::Nil),
                        ]))
                    })
                    .collect(),
            )),
        ),
        Instruction::Unhandler => v(Value::Keyword("unhandler".into())),
        Instruction::ClearError => v(Value::Keyword("clear-error".into())),
        Instruction::WithHandlers(n) => vv(
            Value::Keyword("with-handlers".into()),
            Value::Integer(*n as i64),
        ),
        Instruction::EndWithHandlers => v(Value::Keyword("end-with-handlers".into())),
        Instruction::RestartCase(table) => vv(
            Value::Keyword("restart-case".into()),
            Value::Vector(Arc::new(
                table
                    .iter()
                    .map(|(name, arity, target)| {
                        Value::Vector(Arc::new(vector![
                            Value::String((name.clone()).into()),
                            Value::Integer(*arity as i64),
                            Value::Integer(*target as i64),
                        ]))
                    })
                    .collect(),
            )),
        ),
        Instruction::EndRestartCase => v(Value::Keyword("end-restart-case".into())),
        Instruction::UnwindProtect(fns) => vv(
            Value::Keyword("unwind-protect".into()),
            Value::Vector(Arc::new(
                fns.iter().map(|i| Value::Integer(*i as i64)).collect(),
            )),
        ),
        Instruction::EndUnwindProtect => v(Value::Keyword("end-unwind-protect".into())),
        Instruction::DynamicWind => v(Value::Keyword("dynamic-wind".into())),
        Instruction::EndDynamicWind => v(Value::Keyword("end-dynamic-wind".into())),
        Instruction::WithExtent(cleanup, reentry) => Value::Vector(Arc::new(vector![
            Value::Keyword("with-extent".into()),
            Value::Keyword(cleanup.keyword().into()),
            Value::Keyword(reentry.keyword().into()),
        ])),
        Instruction::LayerBegin(op) => vv(
            Value::Keyword("layer-begin".into()),
            Value::Keyword(op.keyword().into()),
        ),
        Instruction::LayerEnd => v(Value::Keyword("layer-end".into())),
        Instruction::EffectHandler(n) => vv(
            Value::Keyword("effect-handler".into()),
            Value::Integer(*n as i64),
        ),
        Instruction::Perform(n) => vv(Value::Keyword("perform".into()), Value::Integer(*n as i64)),
        Instruction::SetEffectHandlerReturn => {
            v(Value::Keyword("set-effect-handler-return".into()))
        }
        Instruction::SetEffectHandlerElse => v(Value::Keyword("set-effect-handler-else".into())),
        Instruction::SetEffectHandlerOnce(n) => vv(
            Value::Keyword("set-effect-handler-once".into()),
            Value::Integer(*n as i64),
        ),
        Instruction::SetEffectHandlerShallow => {
            v(Value::Keyword("set-effect-handler-shallow".into()))
        }
        Instruction::RunEffectHandlerReturn => {
            v(Value::Keyword("run-effect-handler-return".into()))
        }
        Instruction::EndEffectHandlerReturn => {
            v(Value::Keyword("end-effect-handler-return".into()))
        }
        Instruction::EndEffectHandler => v(Value::Keyword("end-effect-handler".into())),
        Instruction::DeliverPending => v(Value::Keyword("deliver-pending".into())),
        Instruction::EffectHandlerWithStates(boxed) => {
            let (clauses, states) = &**boxed;
            Value::Vector(Arc::new(vector![
                Value::Keyword("effect-handler-with-states".into()),
                Value::Integer(*clauses as i64),
                Value::Integer(*states as i64),
            ]))
        }
        Instruction::StateLoad(n) => vv(
            Value::Keyword("state-load".into()),
            Value::Integer(*n as i64),
        ),
        Instruction::StateStore(n) => vv(
            Value::Keyword("state-store".into()),
            Value::Integer(*n as i64),
        ),
        Instruction::ExtractResume(boxed) => {
            let (cont, states) = &**boxed;
            Value::Vector(Arc::new(vector![
                Value::Keyword("extract-resume".into()),
                Value::Integer(*cont as i64),
                Value::Vector(Arc::new(
                    states
                        .iter()
                        .map(|(slot, local)| {
                            Value::Vector(Arc::new(vector![
                                Value::Integer(*slot as i64),
                                Value::Integer(*local as i64),
                            ]))
                        })
                        .collect(),
                )),
            ]))
        }
        Instruction::Values(n) => vv(Value::Keyword("values".into()), Value::Integer(*n as i64)),
        Instruction::MvBind(first, count) => vv(
            Value::Keyword("mv-bind".into()),
            Value::Vector(Arc::new(vector![
                Value::Integer(*first as i64),
                Value::Integer(*count as i64),
            ])),
        ),
        Instruction::MvList => v(Value::Keyword("mv-list".into())),
        Instruction::NthValue => v(Value::Keyword("nth-value".into())),
        Instruction::MvCollect(slot) => vv(
            Value::Keyword("mv-collect".into()),
            Value::Integer(*slot as i64),
        ),
        Instruction::MvCall => v(Value::Keyword("mv-call".into())),
        Instruction::MvSeal => v(Value::Keyword("mv-seal".into())),
        Instruction::Signal(n) => vv(Value::Keyword("signal".into()), Value::Integer(*n as i64)),
        Instruction::InvokeRestart(n) => vv(
            Value::Keyword("invoke-restart".into()),
            Value::Integer(*n as i64),
        ),
        Instruction::FindRestart => v(Value::Keyword("find-restart".into())),
        Instruction::ConditionQ => v(Value::Keyword("condition?".into())),
        Instruction::Metadata(s) => vv(
            Value::Keyword("metadata".into()),
            Value::String(((**s).clone()).into()),
        ),
        Instruction::Macro(s) => vv(
            Value::Keyword("macro".into()),
            Value::String(((**s).clone()).into()),
        ),
        Instruction::MacroRules(s) => vv(
            Value::Keyword("macro-rules".into()),
            Value::String(((**s).clone()).into()),
        ),
        Instruction::Module => v(Value::Keyword("module".into())),
        Instruction::Method => v(Value::Keyword("method".into())),
        Instruction::Class(n) => vv(Value::Keyword("class".into()), Value::Integer(*n as i64)),
        Instruction::DocumentationName(s) => vv(
            Value::Keyword("documentation-name".into()),
            Value::String(((**s).clone()).into()),
        ),
        Instruction::DocumentationValue => v(Value::Keyword("documentation-value".into())),
        Instruction::SetDocumentationName(s) => vv(
            Value::Keyword("set-documentation-name".into()),
            Value::String(((**s).clone()).into()),
        ),
        Instruction::SetDocumentationValue => v(Value::Keyword("set-documentation-value".into())),
        Instruction::AttachBindingDoc(boxed) => {
            let (name, idx) = &**boxed;
            Value::Vector(Arc::new(vector![
                Value::Keyword("attach-binding-doc".into()),
                Value::String((name.clone()).into()),
                Value::Integer(*idx as i64),
            ]))
        }
        Instruction::AttachValueDoc(idx) => vv(
            Value::Keyword("attach-value-doc".into()),
            Value::Integer(*idx as i64),
        ),
        Instruction::AttachNameDoc(boxed) => {
            let (name, idx) = &**boxed;
            Value::Vector(Arc::new(vector![
                Value::Keyword("attach-name-doc".into()),
                Value::String((name.clone()).into()),
                Value::Integer(*idx as i64),
            ]))
        }
        Instruction::AttachClassDoc(boxed) => {
            let (class_doc, slot_docs) = &**boxed;
            Value::Vector(Arc::new(vector![
                Value::Keyword("attach-class-doc".into()),
                class_doc
                    .map(|i| Value::Integer(i as i64))
                    .unwrap_or(Value::Nil),
                Value::Vector(Arc::new(
                    slot_docs
                        .iter()
                        .map(|d| d.map(|i| Value::Integer(i as i64)).unwrap_or(Value::Nil))
                        .collect(),
                )),
            ]))
        }
        Instruction::MethodDoc(idx) => vv(
            Value::Keyword("method-doc".into()),
            Value::Integer(*idx as i64),
        ),
        Instruction::ModuleDoc(idx) => vv(
            Value::Keyword("module-doc".into()),
            Value::Integer(*idx as i64),
        ),
    }
}

pub(crate) fn constant_to_value_marker(c: &Constant) -> Value {
    let mut map: ImHashMap<Value, Value> = ImHashMap::new();
    let kind_kw = |s: &str| Value::Keyword(s.into());
    match c {
        Constant::Nil => {
            map.insert(kind_kw("kind"), kind_kw("nil"));
        }
        Constant::Boolean(b) => {
            map.insert(kind_kw("kind"), kind_kw("boolean"));
            map.insert(kind_kw("value"), Value::Boolean(*b));
        }
        Constant::Integer(i) => {
            map.insert(kind_kw("kind"), kind_kw("integer"));
            map.insert(kind_kw("value"), Value::Integer(*i));
        }
        Constant::BigInt(b) => {
            map.insert(kind_kw("kind"), kind_kw("bigint"));
            map.insert(kind_kw("value"), Value::String((b.to_string()).into()));
        }
        Constant::FloatBits(b) => {
            map.insert(kind_kw("kind"), kind_kw("float"));
            // The compiler emits float constants as `{:kind :float
            // :value <bits>}` and the decoder reads `:value` (WP-01
            // wire round-trip); the bits-as-integer encoding survives
            // high-signbit floats through two's-complement wraparound.
            map.insert(kind_kw("value"), Value::Integer(*b as i64));
        }
        Constant::String(s) => {
            map.insert(kind_kw("kind"), kind_kw("string"));
            map.insert(kind_kw("value"), Value::String((s.clone()).into()));
        }
        Constant::Symbol(s) => {
            map.insert(kind_kw("kind"), kind_kw("symbol"));
            map.insert(kind_kw("value"), Value::String((s.clone()).into()));
        }
        Constant::Keyword(s) => {
            map.insert(kind_kw("kind"), kind_kw("keyword"));
            map.insert(kind_kw("value"), Value::String((s.clone()).into()));
        }
        Constant::Char(c) => {
            map.insert(kind_kw("kind"), kind_kw("char"));
            map.insert(kind_kw("value"), Value::String((c.to_string()).into()));
        }
        Constant::List(idxs) => {
            map.insert(kind_kw("kind"), kind_kw("list"));
            map.insert(
                kind_kw("value"),
                Value::Vector(Arc::new(
                    idxs.iter().map(|i| Value::Integer(*i as i64)).collect(),
                )),
            );
        }
        Constant::Vector(idxs) => {
            map.insert(kind_kw("kind"), kind_kw("vector"));
            map.insert(
                kind_kw("value"),
                Value::Vector(Arc::new(
                    idxs.iter().map(|i| Value::Integer(*i as i64)).collect(),
                )),
            );
        }
        Constant::Set(idxs) => {
            map.insert(kind_kw("kind"), kind_kw("set"));
            map.insert(
                kind_kw("value"),
                Value::Vector(Arc::new(
                    idxs.iter().map(|i| Value::Integer(*i as i64)).collect(),
                )),
            );
        }
        Constant::Map(entries) => {
            map.insert(kind_kw("kind"), kind_kw("map"));
            map.insert(
                kind_kw("value"),
                Value::Vector(Arc::new(
                    entries
                        .iter()
                        .map(|(k, v)| {
                            Value::Vector(Arc::new(vector![
                                Value::Integer(*k as i64),
                                Value::Integer(*v as i64),
                            ]))
                        })
                        .collect(),
                )),
            );
        }
        // ADR-053: the marker keeps the same shape the compiler emits, so
        // a dotted/rational/complex constant survives the marker
        // round-trip with its kind intact.
        Constant::Dotted(idxs) => {
            map.insert(kind_kw("kind"), kind_kw("dotted"));
            map.insert(
                kind_kw("value"),
                Value::Vector(Arc::new(
                    idxs.iter().map(|i| Value::Integer(*i as i64)).collect(),
                )),
            );
        }
        Constant::Rational(r) => {
            map.insert(kind_kw("kind"), kind_kw("rational"));
            map.insert(kind_kw("value"), Value::String((r.to_string()).into()));
        }
        Constant::Complex(real, imag) => {
            map.insert(kind_kw("kind"), kind_kw("complex"));
            map.insert(kind_kw("real"), Value::Integer(*real as i64));
            map.insert(kind_kw("imag"), Value::Integer(*imag as i64));
        }
    }
    Value::Map(std::sync::Arc::new(map))
}
