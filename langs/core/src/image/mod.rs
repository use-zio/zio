//! Runtime graph encoding: turn live `Value` roots into an identity-aware
//! wire image. Identity carriers (environments, closures, macros, buffers,
//! binding cells, classes, modules, ZOS instances with an explicit
//! identity) intern to one node per identity; pure data encodes inline and
//! clones per occurrence, matching the language's own clone semantics.
//! This is the M00 format premise — restore lives in M01.

pub mod restore;
pub mod runtime_zioge;
pub mod save;
pub mod wire;
pub mod zbw2;

use std::collections::HashMap;
use std::sync::Arc;

use crate::bytecode::{BindingCell, Closure};
use crate::env::Env;
use crate::error::EvalError;
use crate::gc::Gc;
use crate::value::{Macro, NativeFn, Value};

pub use wire::{Header, Image, ModuleRecord, Node, ResourceRequirement};

/// Bounded-resource budgets for encoding and validation. Defaults are
/// generous for real sessions; contracts use tighter values by construction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImageLimits {
    pub max_nodes: usize,
    pub max_edges: usize,
    pub max_bytes: usize,
    /// Pure-data and payload nesting budget, bounding recursion.
    pub max_depth: usize,
}

impl Default for ImageLimits {
    fn default() -> Self {
        ImageLimits {
            max_nodes: 1 << 20,
            max_edges: 1 << 21,
            max_bytes: 256 << 20,
            // Debug-build encode/drop frames are fat and deeply nested
            // runtime Values already overflow test-thread stacks (the
            // known quoted-list limit). 256 keeps every path safe; raise
            // only together with an iterative encoder.
            max_depth: 256,
        }
    }
}

/// What a value can become in an image. This is the savability table for
/// the runtime variants: pure data clones per occurrence, identity
/// carriers intern, native bindings need restore-time registration, and
/// active resources are refused with the object path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Savability {
    /// Pure data: inline, clones per occurrence.
    Pure,
    /// Identity carrier: one node per interned identity.
    Identity,
    /// Needs restore-time registration (native binding).
    Registered,
    /// Active resource: refused with the object path.
    Refused,
}

/// Savability of a runtime variant. The counter id of a `NativeFn` is a
/// process-lifetime number and is never encoded — only its registered name.
pub fn savability(value: &Value) -> Savability {
    match value {
        Value::Nil
        | Value::Boolean(_)
        | Value::Integer(_)
        | Value::BigInt(_)
        | Value::Float(_)
        | Value::String(_)
        | Value::Symbol(_)
        | Value::DsRef(_)
        | Value::Keyword(_)
        | Value::Char(_)
        | Value::List(_)
        | Value::Rational(_)
        | Value::Complex(_)
        | Value::Vector(_)
        | Value::Map(_)
        // ADR-069: a set is pure data — its members are values, so it
        // encodes and restores like a vector.
        | Value::Set(_) => Savability::Pure,
        Value::Function(_)
        | Value::Macro(_)
        | Value::Buffer(_)
        | Value::Bytes(_)
        | Value::Object(_) => {
            Savability::Identity
        }
        // A package is an identity carrier: intern/export/use sets ride
        // as plain strings on a package node (WP-07 slice 2).
        Value::Package(_) => Savability::Identity,
        Value::NativeFunction(_) => Savability::Registered,
        // In-flight conditions are explicitly out of slice scope (contract
        // §14, ZIO-012); a stored condition value is refused until then.
        Value::Condition(_) => Savability::Refused,
        // ADR-082 decision 4: an opaque C handle is an active external
        // resource (ADR-032); it never enters an image.
        Value::Future(_)
        | Value::Channel(_)
        | Value::Continuation(_)
        | Value::OpaqueHandle(_)
        | Value::ByteView(_)
        | Value::ByteBuilder(_) => {
            Savability::Refused
        }
    }
}

/// Keys that intern identity carriers. Pointers, not names: two envs with
/// equal contents stay distinct nodes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum GraphKey {
    /// Heap cell identity: the cell address is stable for the object's
    /// lifetime, which is exactly the sharing window an image encodes.
    Env(usize),
    Function(usize),
    Macro(usize),
    Buffer(*const u8),
    Cell(usize),
    Class(usize),
    Module(*const u8),
    /// First-class symbol package (WP-07 slice 2).
    Package(usize),
    /// ZOS instance with an explicit identity number.
    Object(u64),
}

struct Encoder {
    nodes: Vec<Node>,
    interned: HashMap<GraphKey, usize>,
    limits: ImageLimits,
    resources: Vec<ResourceRequirement>,
    depth: usize,
    /// Save walks environment parent chains; plain graph encoding (M00
    /// contracts) keeps each env self-contained.
    encode_parents: bool,
    /// ADR-080 `--strip-doc`: the artifact keeps the documentation
    /// *slots* but not their text, so a restored definition reports
    /// `:missing` (stripped) instead of `:unknown` (never had one).
    strip_doc: bool,
}

/// Encode `roots` into a validated wire image.
pub fn encode_graph(roots: &[Value], limits: &ImageLimits) -> Result<Image, EvalError> {
    encode_graph_with(roots, limits, false)
}

/// [`encode_graph`] with the ADR-080 `--strip-doc` switch.
pub fn encode_graph_with(
    roots: &[Value],
    limits: &ImageLimits,
    strip_doc: bool,
) -> Result<Image, EvalError> {
    let mut encoder = Encoder {
        nodes: Vec::new(),
        interned: HashMap::new(),
        limits: *limits,
        resources: Vec::new(),
        depth: 0,
        encode_parents: false,
        strip_doc,
    };
    let mut root_ids = Vec::with_capacity(roots.len());
    for (index, root) in roots.iter().enumerate() {
        let encoded = encoder.value(root, &format!("roots[{index}]"))?;
        root_ids.push(match encoded {
            Encoded::Inline(payload) => encoder.node_from_payload(root, payload, index)?,
            Encoded::Ref(id) => id,
        });
    }
    let image = Image {
        header: Header {
            format: wire::FORMAT.to_string(),
            format_version: wire::FORMAT_VERSION,
            runtime: env!("CARGO_PKG_VERSION").to_string(),
            profile: "graph-v1".to_string(),
        },
        roots: root_ids,
        root_names: Vec::new(),
        nodes: encoder.nodes,
        modules: Vec::new(),
        resources: encoder.resources,
        method_combinations: Vec::new(),
    };
    image.validate(limits)?;
    Ok(image)
}

/// One encoded value: either inline JSON data or a reference to a node.
enum Encoded {
    Inline(serde_json::Value),
    Ref(usize),
}

impl Encoder {
    /// The documentation payload for an artifact slot (ADR-080).
    ///
    /// `None` — the slot stays absent, and a restored value reports
    /// `:unknown`: there was never a doc. `Some(text)` carries the
    /// text; under `--strip-doc` the text is dropped and an empty
    /// string takes its place, so a restored value reports `:missing`:
    /// the doc was removed on purpose.
    fn doc_payload(&self, doc: Option<&crate::doc::Doc>) -> Option<String> {
        let doc = doc?;
        Some(if self.strip_doc {
            String::new()
        } else {
            doc.text.to_string()
        })
    }

    fn node_limit(&self, path: &str) -> Result<(), EvalError> {
        if self.nodes.len() >= self.limits.max_nodes {
            return Err(EvalError::invalid_form(format!(
                "image exceeds node limit {} at {path}",
                self.limits.max_nodes
            )));
        }
        Ok(())
    }

    fn push_node(&mut self, kind: &str, payload: serde_json::Value) -> usize {
        let id = self.nodes.len();
        self.nodes.push(Node {
            id,
            kind: kind.to_string(),
            payload,
        });
        id
    }

    fn node_from_payload(
        &mut self,
        value: &Value,
        payload: serde_json::Value,
        index: usize,
    ) -> Result<usize, EvalError> {
        self.node_limit(&format!("roots[{index}]"))?;
        Ok(self.push_node(root_kind(value), payload))
    }

    fn value(&mut self, value: &Value, path: &str) -> Result<Encoded, EvalError> {
        if self.depth > self.limits.max_depth {
            return Err(EvalError::invalid_form(format!(
                "image exceeds nesting limit {} at {path}",
                self.limits.max_depth
            )));
        }
        self.depth += 1;
        let result = self.value_inner(value, path);
        self.depth -= 1;
        result
    }

    fn value_inner(&mut self, value: &Value, path: &str) -> Result<Encoded, EvalError> {
        match value {
            Value::Nil => Ok(Encoded::Inline(serde_json::json!({ "value": null }))),
            Value::Boolean(inner) => Ok(Encoded::Inline(serde_json::json!({ "value": inner }))),
            Value::Integer(inner) => Ok(Encoded::Inline(serde_json::json!({ "value": inner }))),
            // Exact digits as a string: JSON numbers would route through
            // the receiver's float parser and lose them. The `kind` tag
            // rides the existing inline-coercion channel (ADR-028 细则).
            Value::BigInt(inner) => Ok(Encoded::Inline(serde_json::json!({
                "value": inner.to_string(),
                "kind": "bigint",
            }))),
            // ADR-070: non-finite floats carry their dispatch reading as
            // a tagged text form — JSON numbers cannot hold ±inf/NaN, so
            // the form travels as its canonical name and restores bit
            // exact.
            Value::Float(inner) => {
                if inner.is_nan() {
                    Ok(Encoded::Inline(serde_json::json!({
                        "value": if inner.is_sign_negative() { "-nan" } else { "nan" },
                        "kind": "nonfinite-float",
                    })))
                } else if inner.is_infinite() {
                    Ok(Encoded::Inline(serde_json::json!({
                        "value": if inner.is_sign_negative() { "-inf" } else { "inf" },
                        "kind": "nonfinite-float",
                    })))
                } else {
                    Ok(Encoded::Inline(serde_json::json!({ "value": inner })))
                }
            }
            Value::String(inner) => Ok(Encoded::Inline(serde_json::json!({
                "value": inner.as_str(),
                "kind": "string",
            }))),
            Value::Symbol(inner) => Ok(Encoded::Inline(serde_json::json!({
                "value": inner.as_str(),
                "kind": "symbol",
            }))),
            // ADR-087 定义处卫生: a lane key rides as pure data under its
            // own kind, restoring to the same opaque ref value.
            Value::DsRef(inner) => Ok(Encoded::Inline(serde_json::json!({
                "value": inner.as_str(),
                "kind": "dsref",
            }))),
            Value::Keyword(inner) => Ok(Encoded::Inline(serde_json::json!({
                "value": inner.as_str(),
                "kind": "keyword",
            }))),
            Value::Char(inner) => Ok(Encoded::Inline(
                serde_json::json!({ "value": inner.to_string(), "kind": "char" }),
            )),
            // ADR-053: exact rational digits ride the string+kind channel
            // like bigint; a complex carries its two parts as nested nodes.
            Value::Rational(r) => Ok(Encoded::Inline(
                serde_json::json!({ "value": r.to_string(), "kind": "rational" }),
            )),
            Value::Complex(c) => {
                let mut side =
                    |side: &Value, sub: String| -> Result<serde_json::Value, EvalError> {
                        match self.value_inner(side, &sub)? {
                            Encoded::Inline(payload) => Ok(payload),
                            Encoded::Ref(id) => Ok(serde_json::json!({ "$ref": id })),
                        }
                    };
                Ok(Encoded::Inline(serde_json::json!({
                    "kind": "complex",
                    "real": side(&c.0, format!("{path}.real"))?,
                    "imag": side(&c.1, format!("{path}.imag"))?,
                })))
            }
            Value::List(lp) => {
                let mut spine = self.sequence(lp.items.iter(), "list", path)?;
                if let Some(t) = lp.tail.as_ref() {
                    let Encoded::Inline(payload) = &mut spine else {
                        return Err(EvalError::invalid_form(format!(
                            "improper list spine is not inline at {path}"
                        )));
                    };
                    // The dotted tail rides beside the items: one node,
                    // same shape rules as every other child position.
                    let tail_encoded = match self.value_inner(t, &format!("{path}.tail"))? {
                        Encoded::Inline(payload) => payload,
                        Encoded::Ref(id) => serde_json::json!({ "$ref": id }),
                    };
                    payload["tail"] = tail_encoded;
                }
                Ok(spine)
            }
            Value::Vector(items) => self.sequence(items.iter(), "vector", path),
            // ADR-069: a set encodes as its own sequence kind, with the
            // members in insertion order — the same order the printed
            // form has, so an image round trip keeps the value equal
            // and the print stable.
            Value::Set(set) => self.sequence(set.items().iter(), "set", path),
            Value::Map(entries) => {
                let mut encoded: Vec<(String, serde_json::Value)> = Vec::new();
                for (key, entry) in entries.iter() {
                    let key = self.entry_side(key, &format!("{path}.key"))?;
                    let value = self.entry_side(entry, &format!("{path}.value"))?;
                    let pair = serde_json::json!([key, value]);
                    let order = serde_json::to_string(&pair).expect("json");
                    encoded.push((order, pair));
                }
                encoded.sort_by(|a, b| a.0.cmp(&b.0));
                Ok(Encoded::Inline(serde_json::json!({
                    "entries": encoded.into_iter().map(|(_, entry)| entry).collect::<Vec<_>>()
                })))
            }
            Value::Function(inner) => self.function(inner, path).map(Encoded::Ref),
            Value::Package(inner) => self.package(inner, path).map(Encoded::Ref),
            Value::Macro(inner) => self.macro_(inner, path).map(Encoded::Ref),
            Value::NativeFunction(inner) => self.native(inner, path).map(Encoded::Ref),
            Value::Buffer(bytes) => {
                let key = GraphKey::Buffer(Arc::as_ptr(bytes) as *const u8);
                if let Some(id) = self.interned.get(&key) {
                    return Ok(Encoded::Ref(*id));
                }
                self.node_limit(path)?;
                let payload = serde_json::json!({
                    "bytes": bytes.lock().clone(),
                });
                let id = self.push_node("buffer", payload);
                self.interned.insert(key, id);
                Ok(Encoded::Ref(id))
            }
            Value::Bytes(bytes) => {
                let key = GraphKey::Buffer(Arc::as_ptr(bytes) as *const u8);
                if let Some(id) = self.interned.get(&key) {
                    return Ok(Encoded::Ref(*id));
                }
                self.node_limit(path)?;
                let payload = serde_json::json!({
                    "bytes": bytes.as_slice(),
                });
                let id = self.push_node("buffer", payload);
                self.interned.insert(key, id);
                Ok(Encoded::Ref(id))
            }
            Value::ByteView(_) | Value::ByteBuilder(_) => Err(EvalError::invalid_form(format!(
                "active byte view/builder cannot be encoded at {path}"
            ))),
            Value::Object(object) => self.object(object.inner(), path).map(Encoded::Ref),
            Value::Condition(_) => Err(EvalError::invalid_form(format!(
                "condition cannot be encoded at {path}"
            ))),
            Value::Future(_) | Value::Continuation(_) => Err(EvalError::invalid_form(format!(
                "active resource cannot be encoded: future at {path}"
            ))),
            Value::Channel(_) => Err(EvalError::invalid_form(format!(
                "active resource cannot be encoded: channel at {path}"
            ))),
            Value::OpaqueHandle(_) => Err(EvalError::invalid_form(format!(
                "active resource cannot be encoded: cffi-handle at {path}"
            ))),
        }
    }

    fn sequence<'a>(
        &mut self,
        items: impl Iterator<Item = &'a Value>,
        kind: &str,
        path: &str,
    ) -> Result<Encoded, EvalError> {
        let mut encoded = Vec::new();
        for (index, item) in items.enumerate() {
            match self.value(item, &format!("{path}[{index}]"))? {
                Encoded::Inline(payload) => encoded.push(payload),
                Encoded::Ref(id) => encoded.push(serde_json::json!({ "$ref": id })),
            }
        }
        Ok(Encoded::Inline(
            serde_json::json!({ "seq": kind, "items": encoded }),
        ))
    }

    /// A map key or value: inline when pure, a reference node when it is
    /// an identity carrier appearing as data.
    fn entry_side(&mut self, value: &Value, path: &str) -> Result<serde_json::Value, EvalError> {
        match self.value(value, path)? {
            Encoded::Inline(payload) => Ok(payload),
            Encoded::Ref(id) => Ok(serde_json::json!({ "$ref": id })),
        }
    }

    fn env(&mut self, env: &Gc<Env>, path: &str) -> Result<usize, EvalError> {
        let key = GraphKey::Env(env.cell_id());
        if let Some(id) = self.interned.get(&key) {
            return Ok(*id);
        }
        self.node_limit(path)?;
        // Reserve the id before encoding children so cycles close.
        let reserved = self.push_node("env", serde_json::json!({ "bindings": {} }));
        self.interned.insert(key, reserved);
        let mut bindings = serde_json::Map::new();
        // Encode bindings in NAME order: owned_bindings walks an unordered
        // map, and this loop assigns node ids — an unsorted walk leaks the
        // per-process hash seed into the node numbering, so two processes
        // saving the same world produced different bytes (the rebuild
        // experiment in the build-release contract pins this).
        let mut owned = env.owned_bindings();
        owned.sort_by(|a, b| a.0.cmp(&b.0));
        for (name, bound) in owned {
            let encoded = self.value(&bound, &format!("{path}.{name}"))?;
            let encoded = match encoded {
                Encoded::Inline(payload) => payload,
                Encoded::Ref(id) => serde_json::json!({ "$ref": id }),
            };
            bindings.insert(name, encoded);
        }
        let mut payload = serde_json::json!({ "bindings": bindings });
        // ADR-044: function-slot bindings ride along with the value
        // bindings so a defun survives image save/restore. Empty maps are
        // omitted to keep the fixed-point artifacts byte-stable.
        let fn_bindings = env.owned_fn_bindings();
        if !fn_bindings.is_empty() {
            let mut fns = serde_json::Map::new();
            let mut sorted = fn_bindings;
            sorted.sort_by(|a, b| a.0.cmp(&b.0));
            for (name, bound) in sorted {
                let encoded = self.value(&bound, &format!("{path}#fn.{name}"))?;
                let encoded = match encoded {
                    Encoded::Inline(payload) => payload,
                    Encoded::Ref(id) => serde_json::json!({ "$ref": id }),
                };
                fns.insert(name, encoded);
            }
            payload["fns"] = serde_json::Value::Object(fns);
        }
        // ADR-080: a binding's documentation rides the binding unit and
        // travels with the module environment.
        let mut docs = env.owned_docs();
        docs.sort_by(|a, b| a.0.cmp(&b.0));
        if !docs.is_empty() {
            let mut ledger = serde_json::Map::new();
            for (name, doc) in docs {
                let text = self.doc_payload(Some(&doc)).unwrap_or_default();
                ledger.insert(name, serde_json::Value::String(text));
            }
            payload["docs"] = serde_json::Value::Object(ledger);
        }
        // Import ledger (WP-07 slice 1, ADR-024 细则): provenance of
        // required bindings, so a restored env keeps its conflict rules.
        let imports = env.import_ledger();
        if !imports.is_empty() {
            let mut ledger = serde_json::Map::new();
            for (name, source) in imports {
                ledger.insert(name, serde_json::Value::String(source));
            }
            payload["imports"] = serde_json::Value::Object(ledger);
        }
        // ADR-072: the frame mark rides along so a restored lexical scope
        // keeps its strict head-resolution tier. Absent (the overwhelmingly
        // common global-tier case) stays byte-stable.
        if env.is_frame() {
            payload["frame"] = serde_json::Value::Bool(true);
        }
        // R-MOD-13 + ADR-087 prelude 定制: the module scope rides the
        // env node — prefix table, required set, shadow list and the
        // prelude mask — so a restored module keeps its scope and a
        // masked module keeps its prelude filter through the image
        // lifecycle. Absent when the env carries no scope (the
        // byte-stable default).
        if let Some(scope) = env.owned_scope() {
            payload["scope"] = scope_payload(&scope);
        }
        let mut method_combinations = env.owned_method_combinations();
        if !method_combinations.is_empty() {
            method_combinations.sort_by(|a, b| a.0.cmp(&b.0));
            let mut combos = serde_json::Map::new();
            for (name, combo) in method_combinations {
                let encoded = self.value(&combo, &format!("{path}#mc.{name}"))?;
                let encoded = match encoded {
                    Encoded::Inline(payload) => payload,
                    Encoded::Ref(id) => serde_json::json!({ "$ref": id }),
                };
                combos.insert(name, encoded);
            }
            payload["method_combinations"] = serde_json::Value::Object(combos);
        }
        if self.encode_parents {
            if let Some(parent) = env.parent() {
                let parent_id = self.env(&parent, &format!("{path}.parent"))?;
                payload["parent"] = serde_json::json!({ "$ref": parent_id });
            }
        }
        self.nodes[reserved].payload = payload;
        Ok(reserved)
    }

    fn function(
        &mut self,
        function: &Gc<crate::value::Function>,
        path: &str,
    ) -> Result<usize, EvalError> {
        let key = GraphKey::Function(function.cell_id());
        if let Some(id) = self.interned.get(&key) {
            return Ok(*id);
        }
        self.node_limit(path)?;
        let reserved = self.push_node("function", serde_json::json!({ "params": [] }));
        self.interned.insert(key, reserved);
        let payload = match &function.compiled {
            Some(closure) => {
                let mut payload = self.compiled_payload(
                    closure,
                    function.params.clone(),
                    function.rest_param.clone(),
                    path,
                )?;
                if let Some(text) = self.doc_payload(function.doc.borrow().as_ref()) {
                    payload["doc"] = serde_json::Value::String(text);
                }
                payload
            }
            None => {
                let body =
                    self.entry_side(&Value::from(function.body.clone()), &format!("{path}.body"))?;
                let env_id = self.env(&function.env, &format!("{path}.env"))?;
                let mut payload = serde_json::json!({
                    "params": function.params.iter().cloned().collect::<Vec<_>>(),
                    "rest": function.rest_param,
                    "body": body,
                    "env": { "$ref": env_id },
                });
                if let Some(text) = self.doc_payload(function.doc.borrow().as_ref()) {
                    payload["doc"] = serde_json::Value::String(text);
                }
                payload
            }
        };
        self.nodes[reserved].payload = payload;
        Ok(reserved)
    }

    fn macro_(&mut self, macro_: &Gc<Macro>, path: &str) -> Result<usize, EvalError> {
        let key = GraphKey::Macro(macro_.cell_id());
        if let Some(id) = self.interned.get(&key) {
            return Ok(*id);
        }
        self.node_limit(path)?;
        let reserved = self.push_node("macro", serde_json::json!({ "params": [] }));
        self.interned.insert(key, reserved);
        let payload = match &macro_.compiled {
            Some(closure) => {
                let mut payload = self.compiled_payload(
                    closure,
                    macro_.params.clone(),
                    macro_.rest_param.clone(),
                    path,
                )?;
                payload["name"] = serde_json::json!(macro_.name);
                payload
            }
            None => {
                let body =
                    self.entry_side(&Value::from(macro_.body.clone()), &format!("{path}.body"))?;
                let env_id = self.env(&macro_.env, &format!("{path}.env"))?;
                let mut payload = serde_json::json!({
                    "name": macro_.name,
                    "params": macro_.params.iter().cloned().collect::<Vec<_>>(),
                    "rest": macro_.rest_param,
                    "body": body,
                    "env": { "$ref": env_id },
                });
                if let Some(text) = self.doc_payload(macro_.doc.borrow().as_ref()) {
                    payload["doc"] = serde_json::Value::String(text);
                }
                payload
            }
        };
        self.nodes[reserved].payload = payload;
        Ok(reserved)
    }

    /// Compiled callables reference their module artifact instead of
    /// copying instructions. Captures are shared binding cells.
    fn compiled_payload(
        &mut self,
        closure: &Arc<Closure>,
        params: im::Vector<String>,
        rest: Option<String>,
        path: &str,
    ) -> Result<serde_json::Value, EvalError> {
        let module_key = GraphKey::Module(Arc::as_ptr(&closure.module) as *const u8);
        let module_id = if let Some(id) = self.interned.get(&module_key) {
            *id
        } else {
            self.node_limit(&format!("{path}.module"))?;
            let json = closure.module.to_wire_json()?;
            let id = self.push_node("module", serde_json::json!({ "json": json }));
            self.interned.insert(module_key, id);
            id
        };
        let mut captures = Vec::with_capacity(closure.captures.len());
        for (index, cell) in closure.captures.iter().enumerate() {
            let cell_id = self.cell(cell, &format!("{path}.captures[{index}]"))?;
            captures.push(serde_json::json!({ "$ref": cell_id }));
        }
        let name = closure
            .module
            .functions
            .get(closure.fn_index)
            .and_then(|record| record.name.clone());
        // fn_index is the addressing contract (unnamed lambdas restore
        // too); the name rides along as diagnostics only.
        Ok(serde_json::json!({
            "params": params.iter().cloned().collect::<Vec<_>>(),
            "rest": rest,
            "module": { "$ref": module_id },
            "fn_index": closure.fn_index,
            "function": name,
            "captures": captures,
        }))
    }

    fn cell(
        &mut self,
        cell: &Gc<std::cell::RefCell<BindingCell>>,
        path: &str,
    ) -> Result<usize, EvalError> {
        let key = GraphKey::Cell(cell.cell_id());
        if let Some(id) = self.interned.get(&key) {
            return Ok(*id);
        }
        self.node_limit(path)?;
        let reserved = self.push_node("cell", serde_json::json!({ "value": null }));
        self.interned.insert(key, reserved);
        let payload = match &*cell.borrow() {
            BindingCell::Bound(value) => {
                let encoded = self.value(value, &format!("{path}.value"))?;
                match encoded {
                    Encoded::Inline(payload) => payload,
                    Encoded::Ref(id) => serde_json::json!({ "value": { "$ref": id } }),
                }
            }
            BindingCell::Unbound { name, .. } => {
                return Err(EvalError::invalid_form(format!(
                    "unbound reserved binding {name:?} cannot be encoded at {path}"
                )));
            }
            // ADR-088 §1.1: a state descriptor is run-frame private
            // metadata, never an encodable value — the capture is refused
            // typed, matching the unbound-binding rule.
            BindingCell::State { .. } => {
                return Err(EvalError::invalid_form(format!(
                    "a state-slot descriptor cannot be encoded at {path}"
                )));
            }
        };
        self.nodes[reserved].payload = payload;
        Ok(reserved)
    }

    fn native(&mut self, native: &NativeFn, path: &str) -> Result<usize, EvalError> {
        self.node_limit(path)?;
        self.resources.push(ResourceRequirement {
            kind: "native-binding".to_string(),
            name: native.name().to_string(),
            path: path.to_string(),
        });
        Ok(self.push_node("native", serde_json::json!({ "name": native.name() })))
    }

    /// Encode a first-class package as an identity node (WP-07 slice 2):
    /// name, sorted intern/export sets, and `$ref` links to used
    /// packages. Reserving the id before encoding uses closes cycles.
    fn package(
        &mut self,
        pkg: &Gc<crate::zos::package::Package>,
        path: &str,
    ) -> Result<usize, EvalError> {
        let key = GraphKey::Package(pkg.cell_id());
        if let Some(id) = self.interned.get(&key) {
            return Ok(*id);
        }
        self.node_limit(path)?;
        let reserved = self.push_node(
            "package",
            serde_json::json!({ "name": pkg.name, "symbols": [], "exports": [], "uses": [] }),
        );
        self.interned.insert(key, reserved);
        let mut uses = Vec::with_capacity(pkg.uses().len());
        for (index, used) in pkg.uses().iter().enumerate() {
            let id = self.package(used, &format!("{path}.uses[{index}]"))?;
            uses.push(serde_json::json!({ "$ref": id }));
        }
        let payload = serde_json::json!({
            "name": pkg.name,
            "symbols": pkg.interned(),
            "exports": pkg.exports(),
            "uses": uses,
        });
        self.nodes[reserved].payload = payload;
        Ok(reserved)
    }

    fn object(
        &mut self,
        object: &dyn crate::zos::object::ZosObject,
        path: &str,
    ) -> Result<usize, EvalError> {
        if let Some(instance) = object.as_any().downcast_ref::<crate::value::ZosInstance>() {
            return self.instance(instance, path);
        }
        if let Some(gf) = object.as_any().downcast_ref::<crate::zos::gf::GFObject>() {
            return self.generic_function(gf, path);
        }
        if let Some(combo) = object
            .as_any()
            .downcast_ref::<crate::zos::gf::MethodCombinationObject>()
        {
            return self.method_combination_object(combo, path);
        }
        if let Some(method) = object
            .as_any()
            .downcast_ref::<crate::zos::gf::MethodObject>()
        {
            return self.method_object(method, path);
        }
        Err(EvalError::invalid_form(format!(
            "unsupported ZOS object type {:?} at {path}",
            object.header().class.name
        )))
    }

    fn class(
        &mut self,
        class: &Gc<crate::zos::object::Class>,
        path: &str,
    ) -> Result<usize, EvalError> {
        let key = GraphKey::Class(class.cell_id());
        if let Some(id) = self.interned.get(&key) {
            return Ok(*id);
        }
        self.node_limit(&format!("{path}.class"))?;
        let reserved = self.push_node("class", serde_json::json!({ "name": class.name }));
        self.interned.insert(key, reserved);
        let mut superclasses = Vec::with_capacity(class.superclasses.len());
        for (index, parent) in class.superclasses.iter().enumerate() {
            let id = self.class(parent, &format!("{path}.superclasses[{index}]"))?;
            superclasses.push(serde_json::json!({ "$ref": id }));
        }
        let mut slots = Vec::with_capacity(class.slots.len());
        for slot in &class.slots {
            let initform = match &slot.initform {
                Some(form) => Some(self.entry_side(form, &format!("{path}.slots.initform"))?),
                None => None,
            };
            let mut entry = serde_json::json!({
                "name": slot.name,
                "initargs": slot.initargs,
                "initform": initform,
                "accessor": slot.accessor,
                "reader": slot.reader,
                "writer": slot.writer,
                "arg_banned": slot.arg_banned,
                "arg_given": slot.arg_given,
                "scope": match slot.scope {
                    crate::zos::object::SlotScope::Class => "class",
                    crate::zos::object::SlotScope::Instance => "instance",
                },
                "required": slot.required,
                "readonly": slot.readonly,
                "type": slot.type_name,
                "type-spec": match &slot.type_spec {
                    Some(spec) => {
                        self.entry_side(spec, &format!("{path}.slots.type-spec"))?
                    }
                    None => serde_json::Value::Null,
                },
                // ADR-093 L1: the definition environment the declared
                // type was resolved in travels as an env-graph
                // reference — the same reservation discipline env
                // nodes already use closes any env ↔ class cycle, so a
                // restored slot still resolves its module-private leaf
                // types at their definition site.
                "type-env": match &slot.type_env {
                    Some(env) => serde_json::json!({
                        "$ref": self.env(env, &format!("{path}.slots.type-env"))?
                    }),
                    None => serde_json::Value::Null,
                },
            });
            if let Some(text) = self.doc_payload(slot.doc.borrow().as_ref()) {
                entry["doc"] = serde_json::Value::String(text);
            }
            slots.push(entry);
        }
        // Same node-numbering discipline as env bindings and instance
        // slots: the iteration order must not depend on the hash seed
        // (name order), because a referenced node's number follows the
        // order it was first encoded in.
        let mut shared_payload = serde_json::Map::new();
        {
            let borrowed = class.shared.borrow();
            let mut shared: Vec<(&String, &Value)> = borrowed.iter().collect();
            shared.sort_by(|a, b| a.0.cmp(b.0));
            for (name, value) in shared {
                let encoded = self.entry_side(value, &format!("{path}.shared.{name}"))?;
                shared_payload.insert(name.clone(), encoded);
            }
        }
        let mut payload = serde_json::json!({
            "name": class.name,
            "superclasses": superclasses,
            "slots": slots,
            "shared": shared_payload,
            "cpl": class.cpl,
        });
        // ADR-089 元对象闭环: the metaclass is part of the class's
        // identity, so it is recorded as a class reference. The interning
        // above already reserved THIS node, so a class that is its own
        // metaclass (`StandardClass`) closes the cycle as a self-ref
        // instead of recursing. An image written before the field
        // existed has no key; the restore falls back to the standard
        // metaclass.
        if let Some(metaclass) = class.metaclass.borrow().as_ref() {
            let meta_id = self.class(metaclass, &format!("{path}.metaclass"))?;
            payload["metaclass"] = serde_json::json!({ "$ref": meta_id });
        }
        if class.sealed {
            payload["sealed"] = serde_json::json!(true);
        }
        if let Some(text) = self.doc_payload(class.doc.borrow().as_ref()) {
            payload["doc"] = serde_json::Value::String(text);
        }
        self.nodes[reserved].payload = payload;
        Ok(reserved)
    }

    fn instance(
        &mut self,
        instance: &crate::value::ZosInstance,
        path: &str,
    ) -> Result<usize, EvalError> {
        // ADR-087 决定 3: the run identity is unique per live instance,
        // so one live instance is one node however many roots (or
        // aliases) reach it. The persistent label — the id a previous
        // run recorded — rides the node as the object's name across
        // runs; it never keys the graph.
        let key = instance.header.identity.map(GraphKey::Object);
        if let Some(key) = key {
            if let Some(id) = self.interned.get(&key) {
                return Ok(*id);
            }
        }
        self.node_limit(path)?;
        let reserved = self.push_node("instance", serde_json::json!({ "class": 0 }));
        if let Some(key) = key {
            self.interned.insert(key, reserved);
        }
        // The instance presents the revision its effective view names
        // (ADR-068 决定 3), so the image records THAT revision — the
        // class the restored instance belongs to is the class it was
        // last seen presenting.
        let effective_class = crate::zos::class::instance_view_class(instance);
        let class_id = self.class(&effective_class, path)?;
        // The EFFECTIVE view is what the instance presents right now
        // (ADR-068 决定 3): after a class commit the instance carries a
        // migrated view, and a `set-slot!` write lands there. Encoding
        // the raw slot map would drop the newest values, so the view
        // wins when it exists.
        let effective = crate::zos::class::instance_view_slots(instance);
        // Same node-numbering discipline as env bindings: slot iteration
        // must not depend on the hash seed (name order, like the fns walk).
        let mut named_slots: Vec<(&String, &Value)> = effective.iter().collect();
        named_slots.sort_by(|a, b| a.0.cmp(b.0));
        // The node id is RESERVED before the slots are encoded, so a
        // slot holding the instance itself (`(set-slot! b :next b)`)
        // resolves to this very node instead of recursing.
        let mut slots = serde_json::Map::new();
        for (name, slot) in named_slots {
            let encoded = self.value(slot, &format!("{path}.{name}"))?;
            let encoded = match encoded {
                Encoded::Inline(payload) => payload,
                Encoded::Ref(id) => serde_json::json!({ "$ref": id }),
            };
            slots.insert(name.clone(), encoded);
        }
        self.nodes[reserved].payload = serde_json::json!({
            "class": { "$ref": class_id },
            // The persistent label of the object: the label a previous
            // run recorded, or this run's identity when the object is
            // being saved for the first time.
            "identity": instance.header.persistent_id.or(instance.header.identity),
            "flags": instance.header.flags.bits(),
            "slots": slots,
        });
        Ok(reserved)
    }

    fn generic_function(
        &mut self,
        gf: &crate::zos::gf::GFObject,
        path: &str,
    ) -> Result<usize, EvalError> {
        self.node_limit(path)?;
        let class_id = self.class(&gf.header.class, &format!("{path}.class"))?;
        let gf = &*gf.gf;
        let mut methods = Vec::with_capacity(gf.methods().len());
        for (index, method) in gf.methods().iter().enumerate() {
            let body_id = self.function(&method.body, &format!("{path}.methods[{index}]"))?;
            let specializers: Vec<String> = method
                .specializers
                .iter()
                .map(|specializer| specializer.encode_image_str())
                .collect();
            let mut entry = serde_json::json!({
                "specializers": specializers,
                "qualifier": method.qualifier.label(),
                "body": { "$ref": body_id },
            });
            if let Some(text) = self.doc_payload(method.doc.borrow().as_ref()) {
                entry["doc"] = serde_json::Value::String(text);
            }
            methods.push(entry);
        }
        // The dispatch cache is derived state; restore rebuilds it.
        let mut payload = serde_json::json!({
            "class": { "$ref": class_id },
            "name": gf.name,
            "lambda_list": gf.lambda_list,
            "methods": methods,
        });
        if let Some(mc) = gf.method_combination() {
            if !matches!(mc.kind, crate::zos::gf::MethodCombinationKind::Standard) {
                payload["method_combination"] =
                    self.encode_method_combination(&mc, &format!("{path}.method_combination"))?;
            }
        }
        if let Some(text) = self.doc_payload(gf.doc.borrow().as_ref()) {
            payload["doc"] = serde_json::Value::String(text);
        }
        Ok(self.push_node("generic-function", payload))
    }

    fn encode_method_combination(
        &mut self,
        combo: &crate::zos::gf::MethodCombination,
        path: &str,
    ) -> Result<serde_json::Value, EvalError> {
        match &combo.kind {
            crate::zos::gf::MethodCombinationKind::Standard => Ok(serde_json::json!({
                "kind": "standard",
                "name": combo.name,
            })),
            crate::zos::gf::MethodCombinationKind::ShortForm {
                operator,
                identity_with_one_argument,
                most_specific_last,
            } => Ok(serde_json::json!({
                "kind": "short",
                "name": combo.name,
                "operator": operator,
                "identity_with_one_argument": identity_with_one_argument,
                "most_specific_last": most_specific_last,
            })),
            crate::zos::gf::MethodCombinationKind::LongForm { combiner } => {
                let encoded = self.value(combiner, &format!("{path}.combiner"))?;
                let combiner_payload = match encoded {
                    Encoded::Inline(p) => p,
                    Encoded::Ref(id) => serde_json::json!({ "$ref": id }),
                };
                Ok(serde_json::json!({
                    "kind": "long",
                    "name": combo.name,
                    "combiner": combiner_payload,
                }))
            }
        }
    }

    fn method_combination_object(
        &mut self,
        obj: &crate::zos::gf::MethodCombinationObject,
        path: &str,
    ) -> Result<usize, EvalError> {
        self.node_limit(path)?;
        let class_id = self.class(&obj.header.class, &format!("{path}.class"))?;
        let mut payload = self.encode_method_combination(&obj.combo, path)?;
        payload["class"] = serde_json::json!({ "$ref": class_id });
        Ok(self.push_node("method-combination", payload))
    }

    fn method_object(
        &mut self,
        obj: &crate::zos::gf::MethodObject,
        path: &str,
    ) -> Result<usize, EvalError> {
        self.node_limit(path)?;
        let class_id = self.class(&obj.header.class, &format!("{path}.class"))?;
        let body_id = self.function(&obj.method.body, &format!("{path}.body"))?;
        let specializers: Vec<String> = obj
            .method
            .specializers
            .iter()
            .map(|specializer| specializer.encode_image_str())
            .collect();
        let mut payload = serde_json::json!({
            "class": { "$ref": class_id },
            "specializers": specializers,
            "qualifier": obj.method.qualifier.label(),
            "body": { "$ref": body_id },
        });
        if let Some(text) = self.doc_payload(obj.method.doc.borrow().as_ref()) {
            payload["doc"] = serde_json::Value::String(text);
        }
        Ok(self.push_node("method", payload))
    }
}

fn root_kind(value: &Value) -> &'static str {
    match value {
        Value::Nil => "nil",
        Value::Boolean(_) => "boolean",
        Value::Integer(_) => "integer",
        // A bigint root rides the integer node kind: its payload is the
        // exact decimal text, which the integer restore arm parses at
        // both widths (ADR-028 细则).
        Value::BigInt(_) => "integer",
        Value::Float(f) => {
            if f.is_finite() {
                "float"
            } else {
                // ADR-070: the non-finite dispatch reading is its own
                // node kind — the payload is canonical text, not a JSON
                // number (which cannot hold ±inf/NaN).
                "nonfinite-float"
            }
        }
        Value::String(_) => "string",
        Value::Symbol(_) => "symbol",
        Value::DsRef(_) => "dsref",
        Value::Keyword(_) => "keyword",
        Value::Char(_) => "char",
        Value::Rational(_) => "rational",
        Value::Complex(_) => "complex",
        Value::List(_) => "list",
        Value::Vector(_) => "vector",
        Value::Map(_) => "map",
        Value::Set(_) => "set",
        _ => unreachable!("identity carriers and refused values never inline at root"),
    }
}

/// The plain-data module scope payload (R-MOD-13 + ADR-087 prelude
/// 定制): every collection sorted, so two processes saving the same
/// world produce the same bytes.
fn scope_payload(scope: &crate::module::ModuleScope) -> serde_json::Value {
    let mut map = serde_json::Map::new();
    if let Some(module) = &scope.module {
        map.insert("module".into(), serde_json::json!(module));
    }
    if !scope.prefixes.is_empty() {
        let mut prefixes = serde_json::Map::new();
        let mut entries: Vec<_> = scope.prefixes.iter().collect();
        entries.sort_by(|a, b| a.0.cmp(b.0));
        for (prefix, path) in entries {
            prefixes.insert(prefix.clone(), serde_json::json!(path));
        }
        map.insert("prefixes".into(), serde_json::Value::Object(prefixes));
    }
    if !scope.required.is_empty() {
        let mut required: Vec<String> = scope.required.iter().cloned().collect();
        required.sort();
        map.insert("required".into(), serde_json::json!(required));
    }
    if !scope.shadow.is_empty() {
        let mut shadow = scope.shadow.clone();
        shadow.sort();
        map.insert("shadow".into(), serde_json::json!(shadow));
    }
    if scope.prelude_none {
        map.insert("prelude-none".into(), serde_json::Value::Bool(true));
    }
    if !scope.prelude_hidden.is_empty() {
        let mut hidden = scope.prelude_hidden.clone();
        hidden.sort();
        map.insert("prelude-hidden".into(), serde_json::json!(hidden));
    }
    serde_json::Value::Object(map)
}
