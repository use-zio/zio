//! Still-image restore: bounded validation first, then a build that
//! materializes the whole graph before the context is touched. Nothing
//! partial is committed: a failure anywhere leaves the target context
//! unmodified.
//!
//! Identity rules mirror the encoder: environments and binding cells are
//! reserved before their contents fill (they have interior mutability),
//! so env ↔ closure cycles close on the same object. Functions, macros
//! and instances build after their children — a value cycle can only run
//! through an environment, never through a function directly.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use super::ImageLimits;
use super::wire::{self, Node};
use crate::bytecode::{BindingCell, Closure, ModuleArtifact};
use crate::context::EvalContext;
use crate::env::Env;
use crate::error::EvalError;
use crate::gc::Gc;
use crate::macros::value_to_sexp;
use crate::module::Module;
use crate::value::{Function, Macro, Value};
use crate::zos::gf::{GFObject, GenericFunction, Method, MethodQualifier, Specializer};
use crate::zos::object::{Class, ObjectFlags, SlotDefinition};

/// Validate and rebuild `image` inside `ctx`, returning the root values
/// in root order. Modules register last, after every root has built.
pub fn restore_image(
    ctx: &EvalContext,
    image: &wire::Image,
    limits: &ImageLimits,
) -> Result<Vec<Value>, EvalError> {
    image.validate(limits)?;
    // Runtime compatibility (ADR-045 决定 5): same major.minor is
    // compatible; the legacy exact-equality gate is gone.
    if !super::zioge::runtime_compatible(&image.header.runtime) {
        return Err(EvalError::invalid_form(format!(
            "runtime compatibility mismatch: image was saved by {}, this is {}",
            image.header.runtime,
            env!("CARGO_PKG_VERSION")
        )));
    }
    // Native bindings are named requirements: the target context must
    // already hold the registration, else restore fails with the path
    // that needed it. Pointer and counter ids never travel in the format.
    for resource in &image.resources {
        if resource.kind != "native-binding" {
            return Err(EvalError::invalid_form(format!(
                "unknown resource kind {:?} at {}",
                resource.kind, resource.path
            )));
        }
        let bound = ctx
            .env
            .get_fn(&resource.name)
            .or_else(|| ctx.env.get(&resource.name));
        let ok =
            matches!(&bound, Some(Value::NativeFunction(native)) if native.name() == resource.name);
        if !ok {
            return Err(EvalError::invalid_form(format!(
                "missing native binding {:?} required at {}",
                resource.name, resource.path
            )));
        }
    }

    let mut builder = Builder {
        image,
        values: HashMap::new(),
        envs: HashMap::new(),
        cells: HashMap::new(),
        modules: HashMap::new(),
        classes: HashMap::new(),
        packages: HashMap::new(),
        building: HashSet::new(),
        pending_envs: Vec::new(),
        pending_cells: Vec::new(),
        pending_packages: Vec::new(),
        depth: 0,
        limits,
        ctx,
    };
    let mut roots = Vec::with_capacity(image.roots.len());
    for id in &image.roots {
        roots.push(builder.value(*id)?);
    }
    // Module environments join the graph before the link phase, so their
    // bindings fill with everything else.
    let mut module_envs = Vec::with_capacity(image.modules.len());
    for record in &image.modules {
        let Some(env_id) = record.env else {
            return Err(EvalError::invalid_form(format!(
                "module {:?} has no environment to restore",
                record.name
            )));
        };
        module_envs.push(builder.env(env_id)?);
    }
    // Link phase: every value now exists, so env bindings and capture
    // cells resolve to the shared objects instead of half-built ones.
    while let Some(id) = builder.pending_envs.first().copied() {
        builder.pending_envs.remove(0);
        builder.fill_env(id)?;
    }
    while let Some(id) = builder.pending_cells.first().copied() {
        builder.pending_cells.remove(0);
        builder.fill_cell(id)?;
    }
    while let Some(id) = builder.pending_packages.first().copied() {
        builder.pending_packages.remove(0);
        builder.fill_package(id)?;
    }

    // Commit point: everything above built without touching `ctx`.
    for (record, env) in image.modules.iter().zip(module_envs) {
        // P1c (ADR-045): source text captured at save time re-registers
        // under its recorded file name, so describe/doc queries work in
        // the restored context without the original checkout. Never
        // inferred from a name alone — no text, no registration.
        let source = record.source_text.as_ref().and_then(|text| {
            record
                .source
                .as_ref()
                .map(|name| ctx.source_map.register(name.clone(), text.clone()))
        });
        ctx.modules.borrow_mut().modules.push(Module {
            name: record.name.split('.').map(str::to_string).collect(),
            env,
            exports: record.exports.clone(),
            source,
            doc: std::cell::RefCell::new(
                record
                    .doc
                    .clone()
                    .map(|text| crate::doc::Doc::new(text, crate::doc::DocFormat::Unknown)),
            ),
        });
    }
    // P1c (ADR-045): bind every restored artifact's provenance to this
    // context's source map, so describe/doc resolve compiled members
    // against the carried source text exactly as they did at compile
    // time — the wire already embeds the text; only the registration
    // was missing.
    for artifact in builder.modules.values() {
        if let Some(source) = &artifact.source {
            source.bind(&artifact.name, ctx)?;
        }
    }
    // Restored packages register under their names (WP-07 slice 2):
    // same-name entries in the target context are replaced, matching
    // `defpackage` re-declaration.
    for node in &image.nodes {
        if node.kind == "package" {
            let pkg = builder.package(node.id)?;
            crate::context::ModuleRegistry::register_package(ctx, pkg);
        }
    }
    Ok(roots)
}

struct Builder<'a> {
    image: &'a wire::Image,
    values: HashMap<usize, Value>,
    envs: HashMap<usize, Gc<Env>>,
    cells: HashMap<usize, Gc<RefCell<BindingCell>>>,
    modules: HashMap<usize, Arc<ModuleArtifact>>,
    classes: HashMap<usize, Gc<Class>>,
    packages: HashMap<usize, Gc<crate::zos::package::Package>>,
    pending_packages: Vec<usize>,
    /// Function/macro nodes currently being built — a direct value cycle
    /// through them is unrepresentable and named here instead of hanging.
    building: HashSet<usize>,
    /// Env/cell nodes reserved but not yet linked; filled once every
    /// value exists.
    pending_envs: Vec<usize>,
    pending_cells: Vec<usize>,
    depth: usize,
    limits: &'a ImageLimits,
    ctx: &'a EvalContext,
}

impl Builder<'_> {
    fn node(&self, id: usize) -> Result<&Node, EvalError> {
        self.image
            .nodes
            .get(id)
            .ok_or_else(|| EvalError::invalid_form(format!("reference to missing node {id}")))
    }

    fn entering(&mut self, path: &str) -> Result<(), EvalError> {
        if self.depth > self.limits.max_depth {
            return Err(EvalError::invalid_form(format!(
                "restore exceeds nesting limit {} at {path}",
                self.limits.max_depth
            )));
        }
        self.depth += 1;
        Ok(())
    }

    fn ref_id(reference: &serde_json::Value, path: &str) -> Result<usize, EvalError> {
        reference
            .get("$ref")
            .and_then(|r| r.as_u64())
            .map(|id| id as usize)
            .ok_or_else(|| EvalError::invalid_form(format!("malformed reference at {path}")))
    }

    /// Build a value from an inline payload — the encoder's inline form
    /// (`{"value": …}` scalars, `{"seq", "items"}` sequences, `{"entries"}`
    /// maps) — or follow a reference to a node.
    fn payload_value(
        &mut self,
        payload: &serde_json::Value,
        path: &str,
    ) -> Result<Value, EvalError> {
        match payload {
            serde_json::Value::Null => Ok(Value::Nil),
            serde_json::Value::Bool(inner) => Ok(Value::Boolean(*inner)),
            serde_json::Value::Number(number) => {
                if let Some(int) = number.as_i64() {
                    Ok(Value::Integer(int))
                } else {
                    Ok(Value::Float(number.as_f64().unwrap_or_default()))
                }
            }
            serde_json::Value::String(inner) => Ok(Value::String(inner.clone())),
            serde_json::Value::Object(map) => {
                if map.contains_key("$ref") {
                    let id = Self::ref_id(payload, path)?;
                    return self.value(id);
                }
                if map.contains_key("value") && map.len() <= 2 {
                    let inner = self.payload_value(&map["value"], &format!("{path}.value"))?;
                    let coerced = match map.get("kind").and_then(|k| k.as_str()) {
                        Some("symbol") => match inner {
                            Value::String(name) => Value::Symbol(name),
                            other => other,
                        },
                        Some("keyword") => match inner {
                            Value::String(name) => Value::Keyword(name),
                            other => other,
                        },
                        Some("char") => match inner {
                            Value::String(name) => Value::Char(name.chars().next().unwrap_or('\0')),
                            other => other,
                        },
                        Some("bigint") => match &inner {
                            Value::String(text) => text
                                .parse::<num_bigint::BigInt>()
                                .map(|b| Value::BigInt(std::sync::Arc::new(b)))
                                .unwrap_or(inner),
                            _ => inner,
                        },
                        _ => inner,
                    };
                    return Ok(coerced);
                }
                self.entering(path)?;
                let built = if let Some(items) = map.get("items").and_then(|i| i.as_array()) {
                    let mut values = im::Vector::new();
                    for (index, item) in items.iter().enumerate() {
                        values.push_back(self.payload_value(item, &format!("{path}[{index}]"))?);
                    }
                    match map.get("seq").and_then(|s| s.as_str()) {
                        Some("vector") => Value::Vector(Arc::new(values)),
                        // ADR-069: a set restores as a set, in the order
                        // the image carried it.
                        Some("set") => Value::set(values),
                        _ => Value::from_spine(Arc::new(values)),
                    }
                } else if let Some(entries) = map.get("entries").and_then(|e| e.as_array()) {
                    let mut map = im::HashMap::new();
                    for (index, pair) in entries.iter().enumerate() {
                        let Some(pair) = pair.as_array() else {
                            return Err(EvalError::invalid_form(format!(
                                "malformed map entry at {path}[{index}]"
                            )));
                        };
                        let key = self.payload_value(
                            pair.first().unwrap_or(&serde_json::Value::Null),
                            &format!("{path}[{index}].key"),
                        )?;
                        let value = self.payload_value(
                            pair.get(1).unwrap_or(&serde_json::Value::Null),
                            &format!("{path}[{index}].value"),
                        )?;
                        map.insert(key, value);
                    }
                    Value::Map(map)
                } else {
                    return Err(EvalError::invalid_form(format!(
                        "unrecognized inline payload at {path}"
                    )));
                };
                self.depth -= 1;
                Ok(built)
            }
            serde_json::Value::Array(_) => Err(EvalError::invalid_form(format!(
                "unexpected bare array payload at {path}"
            ))),
        }
    }

    /// Build the value for node `id`. Environments and cells reserve
    /// before filling; everything else builds after its children.
    fn value(&mut self, id: usize) -> Result<Value, EvalError> {
        if let Some(built) = self.values.get(&id) {
            return Ok(built.clone());
        }
        if !self.building.insert(id) {
            return Err(EvalError::invalid_form(format!(
                "value cycle through node {id}; only environments can close cycles"
            )));
        }
        let node = self.node(id)?.clone();
        let path = format!("nodes[{id}]");
        self.entering(&path)?;
        let built = match node.kind.as_str() {
            "nil" => Value::Nil,
            "boolean" => Value::Boolean(node.payload["value"].as_bool().unwrap_or(false)),
            "integer" => match node.payload["value"].as_i64() {
                Some(int) => Value::Integer(int),
                // Wider integer texts restore exactly (ADR-028 细则);
                // `unwrap_or_default` would silently zero them.
                None => match node.payload["value"]
                    .as_str()
                    .and_then(|t| t.parse::<num_bigint::BigInt>().ok())
                {
                    Some(b) => Value::BigInt(std::sync::Arc::new(b)),
                    None => Value::Integer(node.payload["value"].as_i64().unwrap_or_default()),
                },
            },
            "float" => Value::Float(node.payload["value"].as_f64().unwrap_or_default()),
            // ADR-070: the dispatch reading encoded as tagged text.
            "nonfinite-float" => match node.payload["value"].as_str() {
                Some("inf") => Value::Float(f64::INFINITY),
                Some("-inf") => Value::Float(f64::NEG_INFINITY),
                Some("-nan") => Value::Float(-f64::NAN),
                _ => Value::Float(f64::NAN),
            },
            "string" => Value::String(node.payload["value"].as_str().unwrap_or_default().into()),
            "symbol" => Value::Symbol(node.payload["value"].as_str().unwrap_or_default().into()),
            "keyword" => Value::Keyword(node.payload["value"].as_str().unwrap_or_default().into()),
            "char" => Value::Char(
                node.payload["value"]
                    .as_str()
                    .and_then(|s| s.chars().next())
                    .unwrap_or('\0'),
            ),
            "list" | "vector" => {
                let mut values = im::Vector::new();
                if let Some(items) = node.payload["items"].as_array() {
                    for (index, item) in items.iter().enumerate() {
                        values.push_back(self.payload_value(item, &format!("{path}[{index}]"))?);
                    }
                }
                if node.kind == "vector" {
                    Value::Vector(Arc::new(values))
                } else {
                    Value::from_spine(Arc::new(values))
                }
            }
            "map" => {
                let mut entries = im::HashMap::new();
                if let Some(pairs) = node.payload["entries"].as_array() {
                    for (index, pair) in pairs.iter().enumerate() {
                        let Some(pair) = pair.as_array() else {
                            continue;
                        };
                        let key = self.payload_value(
                            pair.first().unwrap_or(&serde_json::Value::Null),
                            &format!("{path}[{index}].key"),
                        )?;
                        let value = self.payload_value(
                            pair.get(1).unwrap_or(&serde_json::Value::Null),
                            &format!("{path}[{index}].value"),
                        )?;
                        entries.insert(key, value);
                    }
                }
                Value::Map(entries)
            }
            "function" => self.function(id, &path)?,
            "package" => {
                let pkg = self.package(id)?;
                Value::Package(pkg)
            }
            "macro" => self.macro_(id, &path)?,
            "native" => {
                let name = node.payload["name"].as_str().unwrap_or_default();
                match self.ctx.env.get_fn(name).or_else(|| self.ctx.env.get(name)) {
                    Some(Value::NativeFunction(native)) => Value::NativeFunction(native),
                    _ => {
                        return Err(EvalError::invalid_form(format!(
                            "missing native binding {name:?} at {path}"
                        )));
                    }
                }
            }
            "buffer" => {
                let bytes = node.payload["bytes"]
                    .as_array()
                    .map(|items| {
                        items
                            .iter()
                            .filter_map(|b| b.as_u64().map(|b| b as u8))
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                Value::Buffer(Arc::new(parking_lot::Mutex::new(bytes)))
            }
            "instance" => self.instance(&node, &path)?,
            "generic-function" => self.generic_function(&node, &path)?,
            other => {
                return Err(EvalError::invalid_form(format!(
                    "cannot build value for node kind {other:?} at {path}"
                )));
            }
        };
        self.building.remove(&id);
        self.values.insert(id, built.clone());
        self.depth -= 1;
        Ok(built)
    }

    /// Build an environment node: parent chains are acyclic, so the chain
    /// resolves now; bindings link in the final phase. Reservation before
    /// return is what closes env ↔ closure cycles on the same Arc.
    fn env(&mut self, id: usize) -> Result<Gc<Env>, EvalError> {
        if let Some(built) = self.envs.get(&id) {
            return Ok(built.clone());
        }
        let node = self.node(id)?.clone();
        if node.kind != "env" {
            return Err(EvalError::invalid_form(format!(
                "node {id} is {}, expected an environment",
                node.kind
            )));
        }
        let path = format!("nodes[{id}]");
        let parent = match node.payload.get("parent") {
            Some(parent) => {
                let parent_id = Self::ref_id(parent, &format!("{path}.parent"))?;
                Some(self.env(parent_id)?)
            }
            None => None,
        };
        let env = Gc::new(Env::new(parent));
        // ADR-072: restore the frame mark (absent = global tier, the
        // pre-ADR-072 payload shape).
        if node.payload.get("frame") == Some(&serde_json::Value::Bool(true)) {
            env.mark_frame();
        }
        self.envs.insert(id, env.clone());
        self.pending_envs.push(id);
        Ok(env)
    }

    fn fill_env(&mut self, id: usize) -> Result<(), EvalError> {
        let node = self.node(id)?.clone();
        let path = format!("nodes[{id}]");
        let env = self.envs[&id].clone();
        let bindings: Vec<(String, serde_json::Value)> = node.payload["bindings"]
            .as_object()
            .map(|map| map.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
            .unwrap_or_default();
        for (name, encoded) in bindings {
            let value = self.payload_value(&encoded, &format!("{path}.{name}"))?;
            env.set(name, value);
        }
        // ADR-080: a binding's documentation rides the binding unit and
        // travels with the module environment.
        if let Some(docs) = node.payload["docs"].as_object() {
            for (name, text) in docs {
                if let Some(text) = text.as_str() {
                    env.set_doc(
                        name,
                        Some(crate::doc::Doc::new(
                            text.to_string(),
                            crate::doc::DocFormat::Unknown,
                        )),
                    );
                }
            }
        }
        // ADR-044: function-slot bindings restore alongside values. The
        // env node keeps them in an optional "fns" map; absence means the
        // env had none (fixed-point artifacts stay byte-stable).
        if let Some(fns) = node.payload["fns"].as_object() {
            for (name, encoded) in fns {
                let value = self.payload_value(encoded, &format!("{path}#fn.{name}"))?;
                env.restore_fn(name.clone(), value);
            }
        }
        // Import ledger: provenance recorded without conflict checks —
        // the imports were validated when the original require ran
        // (WP-07 slice 1, ADR-024 细则). A provenance mark implies the
        // module completed a require here, so the required-set follows.
        if let Some(ledger) = node.payload["imports"].as_object() {
            for (name, source) in ledger {
                let Some(source) = source.as_str() else {
                    return Err(EvalError::invalid_form(format!(
                        "env {path} import ledger entry for {name} must be a module name string"
                    )));
                };
                env.mark_import(name, source);
                env.note_required(source);
            }
        }
        Ok(())
    }

    fn function(&mut self, id: usize, path: &str) -> Result<Value, EvalError> {
        let node = self.node(id)?.clone();
        let function = if let Some(module_field) = node.payload.get("module") {
            let module_id = Self::ref_id(module_field, &format!("{path}.module"))?;
            let module = self.module(module_id)?;
            let index = self.compiled_index(&node, &module, path)?;
            let mut captures = im::Vector::new();
            if let Some(items) = node.payload["captures"].as_array() {
                for (cell_index, cell) in items.iter().enumerate() {
                    let cell_id = Self::ref_id(cell, &format!("{path}.captures[{cell_index}]"))?;
                    captures
                        .push_back(self.cell(cell_id, &format!("{path}.captures[{cell_index}]"))?);
                }
            }
            Function {
                params: params_of(&node),
                rest_param: rest_of(&node),
                body: crate::sexp::Sexp::Nil,
                env: Gc::new(Env::new(None)),
                compiled: Some(Arc::new(Closure {
                    module,
                    fn_index: index,
                    captures,
                })),
                doc: std::cell::RefCell::new(crate::doc::from_payload(&node.payload["doc"])),
            }
        } else {
            let body = self.payload_value(
                node.payload.get("body").unwrap_or(&serde_json::Value::Null),
                &format!("{path}.body"),
            )?;
            let env_id = Self::ref_id(&node.payload["env"], &format!("{path}.env"))?;
            Function {
                params: params_of(&node),
                rest_param: rest_of(&node),
                body: value_to_sexp(&body)?,
                env: self.env(env_id)?,
                compiled: None,
                doc: std::cell::RefCell::new(crate::doc::from_payload(&node.payload["doc"])),
            }
        };
        Ok(Value::Function(Gc::new(function)))
    }

    /// Locate a compiled callable inside its module artifact. New images
    /// carry `fn_index` directly (unnamed lambdas restore too — the P1
    /// snapshot gap); older payloads fall back to the recorded name.
    fn compiled_index(
        &self,
        node: &Node,
        module: &Arc<ModuleArtifact>,
        path: &str,
    ) -> Result<usize, EvalError> {
        if let Some(index) = node.payload.get("fn_index").and_then(|v| v.as_u64()) {
            let index = index as usize;
            return if index < module.functions.len() {
                Ok(index)
            } else {
                Err(EvalError::invalid_form(format!(
                    "module artifact has {} functions, fn_index {index} is out of range at {path}",
                    module.functions.len()
                )))
            };
        }
        let name = node.payload["function"].as_str().ok_or_else(|| {
            EvalError::invalid_form(format!(
                "compiled function without fn_index or name cannot be restored at {path}"
            ))
        })?;
        module
            .functions
            .iter()
            .position(|record| record.name.as_deref() == Some(name))
            .ok_or_else(|| {
                EvalError::invalid_form(format!(
                    "module artifact has no function named {name:?} at {path}"
                ))
            })
    }

    fn macro_(&mut self, id: usize, path: &str) -> Result<Value, EvalError> {
        let node = self.node(id)?.clone();
        let name: String = node.payload["name"].as_str().unwrap_or_default().into();
        if let Some(module_field) = node.payload.get("module") {
            // Compiled macro: restore the closure exactly like a function
            // (the P1 snapshot gap — macros previously degraded to AST,
            // which also broke restore for compiled-only payloads).
            let module_id = Self::ref_id(module_field, &format!("{path}.module"))?;
            let module = self.module(module_id)?;
            let index = self.compiled_index(&node, &module, path)?;
            let mut captures = im::Vector::new();
            if let Some(items) = node.payload["captures"].as_array() {
                for (cell_index, cell) in items.iter().enumerate() {
                    let cell_id = Self::ref_id(cell, &format!("{path}.captures[{cell_index}]"))?;
                    captures
                        .push_back(self.cell(cell_id, &format!("{path}.captures[{cell_index}]"))?);
                }
            }
            Ok(Value::Macro(Gc::new(Macro {
                name,
                params: params_of(&node),
                rest_param: rest_of(&node),
                body: crate::sexp::Sexp::Nil,
                env: Gc::new(Env::new(None)),
                compiled: Some(Arc::new(Closure {
                    module,
                    fn_index: index,
                    captures,
                })),
                doc: std::cell::RefCell::new(crate::doc::from_payload(&node.payload["doc"])),
            })))
        } else {
            let env_id = Self::ref_id(&node.payload["env"], &format!("{path}.env"))?;
            let body = self.payload_value(
                node.payload.get("body").unwrap_or(&serde_json::Value::Null),
                &format!("{path}.body"),
            )?;
            Ok(Value::Macro(Gc::new(Macro {
                name,
                params: params_of(&node),
                rest_param: rest_of(&node),
                body: value_to_sexp(&body)?,
                env: self.env(env_id)?,
                compiled: None,
                doc: Default::default(),
            })))
        }
    }

    fn cell(&mut self, id: usize, _path: &str) -> Result<Gc<RefCell<BindingCell>>, EvalError> {
        if let Some(built) = self.cells.get(&id) {
            return Ok(built.clone());
        }
        let reserved = Gc::new(RefCell::new(BindingCell::Bound(Value::Nil)));
        self.cells.insert(id, reserved.clone());
        self.pending_cells.push(id);
        Ok(reserved)
    }

    fn fill_cell(&mut self, id: usize) -> Result<(), EvalError> {
        let node = self.node(id)?.clone();
        let path = format!("nodes[{id}]");
        let cell = self.cells[&id].clone();
        let value = self.payload_value(
            node.payload
                .get("value")
                .unwrap_or(&serde_json::Value::Null),
            &format!("{path}.value"),
        )?;
        *cell.borrow_mut() = BindingCell::Bound(value);
        Ok(())
    }

    /// Build a package node: reserved before its uses resolve so use
    /// cycles close on the same Gc cell, filled in the link phase
    /// (WP-07 slice 2, ADR-024 细则 2).
    fn package(&mut self, id: usize) -> Result<Gc<crate::zos::package::Package>, EvalError> {
        if let Some(built) = self.packages.get(&id) {
            return Ok(built.clone());
        }
        let node = self.node(id)?.clone();
        if node.kind != "package" {
            return Err(EvalError::invalid_form(format!(
                "node {id} is {}, expected a package",
                node.kind
            )));
        }
        let pkg = Gc::new(crate::zos::package::Package::new(
            node.payload["name"]
                .as_str()
                .unwrap_or_default()
                .to_string(),
        ));
        self.packages.insert(id, pkg.clone());
        self.pending_packages.push(id);
        Ok(pkg)
    }

    fn fill_package(&mut self, id: usize) -> Result<(), EvalError> {
        let node = self.node(id)?.clone();
        let path = format!("nodes[{id}]");
        let pkg = self.packages[&id].clone();
        if let Some(items) = node.payload["symbols"].as_array() {
            for name in items {
                let Some(name) = name.as_str() else {
                    return Err(EvalError::invalid_form(format!(
                        "package {path} symbols must be strings"
                    )));
                };
                pkg.intern(name);
            }
        }
        if let Some(items) = node.payload["exports"].as_array() {
            for name in items {
                let Some(name) = name.as_str() else {
                    return Err(EvalError::invalid_form(format!(
                        "package {path} exports must be strings"
                    )));
                };
                pkg.intern(name);
                pkg.export(name)
                    .map_err(|e| EvalError::invalid_form(format!("package {path}: {e}")))?;
            }
        }
        if let Some(used) = node.payload["uses"].as_array() {
            for (index, item) in used.iter().enumerate() {
                let id = Self::ref_id(item, &format!("{path}.uses[{index}]"))?;
                let target = self.package(id)?;
                crate::zos::package::Package::add_use(&pkg, &target)
                    .map_err(|e| EvalError::invalid_form(format!("package {path}: {e}")))?;
            }
        }
        Ok(())
    }

    fn module(&mut self, id: usize) -> Result<Arc<ModuleArtifact>, EvalError> {
        if let Some(built) = self.modules.get(&id) {
            return Ok(built.clone());
        }
        let node = self.node(id)?.clone();
        let json = node.payload["json"].as_str().ok_or_else(|| {
            EvalError::invalid_form(format!("module node {id} has no artifact json"))
        })?;
        let value = crate::bytecode::deserialize_module(json)?;
        let artifact = Arc::new(crate::bytecode::value_to_artifact(&value)?);
        self.modules.insert(id, artifact.clone());
        Ok(artifact)
    }

    fn class(&mut self, id: usize) -> Result<Gc<Class>, EvalError> {
        if let Some(built) = self.classes.get(&id) {
            return Ok(built.clone());
        }
        let node = self.node(id)?.clone();
        let path = format!("nodes[{id}]");
        let mut superclasses = Vec::new();
        if let Some(parents) = node.payload["superclasses"].as_array() {
            for (index, parent) in parents.iter().enumerate() {
                let parent_id = Self::ref_id(parent, &format!("{path}.superclasses[{index}]"))?;
                superclasses.push(self.class(parent_id)?);
            }
        }
        let mut slots = Vec::new();
        if let Some(defs) = node.payload["slots"].as_array() {
            for def in defs {
                let initform = match def.get("initform") {
                    Some(form) if !form.is_null() => {
                        Some(self.payload_value(form, &format!("{path}.slots.initform"))?)
                    }
                    _ => None,
                };
                slots.push(SlotDefinition {
                    name: def["name"].as_str().unwrap_or_default().into(),
                    initargs: def["initargs"]
                        .as_array()
                        .map(|items| {
                            items
                                .iter()
                                .filter_map(|s| s.as_str().map(str::to_string))
                                .collect()
                        })
                        .unwrap_or_default(),
                    initform,
                    initform_sexp: None,
                    initform_env: None,
                    definition_site: None,
                    accessor: def["accessor"].as_str().map(str::to_string),
                    type_name: def["type"].as_str().map(str::to_string),
                    doc: std::cell::RefCell::new(crate::doc::from_payload(&def["doc"])),
                });
            }
        }
        let class = Gc::new(Class {
            version: None,
            doc: std::cell::RefCell::new(crate::doc::from_payload(&node.payload["doc"])),
            name: node.payload["name"].as_str().unwrap_or_default().into(),
            superclasses,
            slots,
            cpl: node.payload["cpl"]
                .as_array()
                .map(|items| {
                    items
                        .iter()
                        .filter_map(|s| s.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default(),
        });
        self.classes.insert(id, class.clone());
        Ok(class)
    }

    fn instance(&mut self, node: &Node, path: &str) -> Result<Value, EvalError> {
        let class_id = Self::ref_id(&node.payload["class"], &format!("{path}.class"))?;
        let class = self.class(class_id)?;
        let mut instance = crate::value::ZosInstance::new(class);
        instance.header.identity = node.payload["identity"].as_u64();
        instance.header.flags =
            ObjectFlags::from_bits(node.payload["flags"].as_u64().unwrap_or(0) as u8);
        if let Some(slots) = node.payload["slots"].as_object() {
            for (name, encoded) in slots {
                let value = self.payload_value(encoded, &format!("{path}.{name}"))?;
                instance.slots.insert(name.clone(), value);
            }
        }
        Ok(Value::object(Box::new(instance)))
    }

    fn generic_function(&mut self, node: &Node, path: &str) -> Result<Value, EvalError> {
        let class_id = Self::ref_id(&node.payload["class"], &format!("{path}.class"))?;
        let class = self.class(class_id)?;
        let gf = GenericFunction::new(
            node.payload["name"].as_str().unwrap_or_default().into(),
            node.payload["lambda_list"]
                .as_array()
                .map(|items| {
                    items
                        .iter()
                        .filter_map(|s| s.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default(),
        );
        *gf.doc.borrow_mut() = crate::doc::from_payload(&node.payload["doc"]);
        if let Some(methods) = node.payload["methods"].as_array() {
            for method in methods {
                let body_id = Self::ref_id(&method["body"], &format!("{path}.methods.body"))?;
                let body = match self.value(body_id)? {
                    Value::Function(body) => body,
                    other => {
                        return Err(EvalError::invalid_form(format!(
                            "method body is {}, expected a function at {path}",
                            other.value_type()
                        )));
                    }
                };
                let specializers = method["specializers"]
                    .as_array()
                    .map(|items| {
                        items
                            .iter()
                            .filter_map(|s| s.as_str())
                            .map(|s| match s.strip_prefix("exact:") {
                                Some(name) => Specializer::Exact(name.to_string()),
                                None => Specializer::T,
                            })
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                let qualifier = match method["qualifier"].as_str() {
                    Some("before") => MethodQualifier::Before,
                    Some("after") => MethodQualifier::After,
                    Some("around") => MethodQualifier::Around,
                    _ => MethodQualifier::Primary,
                };
                gf.add_method(Gc::new(Method {
                    specializers,
                    qualifier,
                    body,
                    doc: std::cell::RefCell::new(crate::doc::from_payload(&method["doc"])),
                }));
            }
        }
        Ok(Value::object(Box::new(GFObject {
            header: crate::zos::object::ObjectHeader {
                class,
                flags: ObjectFlags::NONE,
                identity: None,
            },
            gf: Gc::new(gf),
        })))
    }
}

fn params_of(node: &Node) -> im::Vector<String> {
    node.payload["params"]
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(|s| s.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

fn rest_of(node: &Node) -> Option<String> {
    node.payload["rest"].as_str().map(str::to_string)
}
