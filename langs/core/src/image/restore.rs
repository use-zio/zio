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
use std::collections::VecDeque;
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
use crate::zos::gf::{
    GFObject, GenericFunction, Method, MethodCombination, MethodCombinationKind,
    MethodCombinationObject, MethodObject, MethodQualifier, Specializer,
};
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
    if !super::runtime_zioge::runtime_compatible(&image.header.runtime) {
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
        let ok = matches!(&bound, Some(Value::NativeFunction(native)) if native.name() == resource.name)
            || crate::builtins::zos_access::resolve_amop_default_native(&resource.name).is_some();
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
        pending_envs: VecDeque::new(),
        pending_cells: VecDeque::new(),
        pending_instances: VecDeque::new(),
        pending_classes: VecDeque::new(),
        pending_packages: VecDeque::new(),
        depth: 0,
        limits,
        ctx,
    };
    let mut roots = Vec::with_capacity(image.roots.len());
    for id in &image.roots {
        roots.push(builder.value(*id)?);
    }
    let mut restored_mcs = Vec::with_capacity(image.method_combinations.len());
    for id in &image.method_combinations {
        restored_mcs.push(builder.value(*id)?);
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
    //
    // The class and instance fills can publish further nodes (a shared
    // slot holding an instance, an instance slot holding another
    // instance), so the lists are drained until nothing is left.
    loop {
        let mut progressed = false;
        while let Some(id) = builder.pending_envs.pop_front() {
            builder.fill_env(id)?;
            progressed = true;
        }
        while let Some(id) = builder.pending_cells.pop_front() {
            builder.fill_cell(id)?;
            progressed = true;
        }
        while let Some(id) = builder.pending_packages.pop_front() {
            builder.fill_package(id)?;
            progressed = true;
        }
        while let Some(id) = builder.pending_classes.pop_front() {
            builder.fill_class(id)?;
            progressed = true;
        }
        while let Some(id) = builder.pending_instances.pop_front() {
            builder.fill_instance(id)?;
            progressed = true;
        }
        if !progressed {
            break;
        }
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
    // Restored session method combinations register on the target root env
    // after all graph nodes and links succeed (ADR-011 / R-ZOS-10).
    for mc_val in restored_mcs {
        if let Value::Object(obj) = &mc_val {
            if let Some(combo) = crate::zos::gf::method_combination_shared(obj.inner()) {
                ctx.env
                    .register_method_combination(&combo.name, mc_val.clone());
            }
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
    /// Function/macro nodes currently being built — a direct value cycle
    /// through them is unrepresentable and named here instead of hanging.
    building: HashSet<usize>,
    /// Env/cell/package nodes reserved but not yet linked; filled once
    /// every value exists.
    pending_envs: VecDeque<usize>,
    pending_cells: VecDeque<usize>,
    pending_packages: VecDeque<usize>,
    /// Instance nodes reserved but not yet linked. An instance may
    /// close a cycle through its own slots (`(set-slot! b :next b)`),
    /// so the instance is published before its slots are filled and
    /// the fill happens in the link phase.
    pending_instances: VecDeque<usize>,
    /// Class nodes reserved but not yet linked. A class-shared slot may
    /// hold an instance of that very class (Class → Instance → Class),
    /// so the class is published before its shared storage is filled.
    pending_classes: VecDeque<usize>,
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
            serde_json::Value::String(inner) => Ok(Value::String(inner.into())),
            serde_json::Value::Object(map) => {
                if map.contains_key("$ref") {
                    let id = Self::ref_id(payload, path)?;
                    return self.value(id);
                }
                if map.contains_key("value") && map.len() <= 2 {
                    let inner = self.payload_value(&map["value"], &format!("{path}.value"))?;
                    let coerced = match map.get("kind").and_then(|k| k.as_str()) {
                        Some("symbol") => match inner {
                            Value::String(name) => Value::Symbol(name.as_str().into()),
                            other => other,
                        },
                        Some("dsref") => match inner {
                            Value::String(name) => Value::DsRef(name.as_str().into()),
                            other => other,
                        },
                        Some("keyword") => match inner {
                            Value::String(name) => Value::Keyword(name.as_str().into()),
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
                        Some("rational") => match &inner {
                            Value::String(text) => text
                                .parse::<num_rational::Ratio<num_bigint::BigInt>>()
                                .map(|r| Value::Rational(Arc::new(r)))
                                .unwrap_or(inner),
                            _ => inner,
                        },
                        _ => inner,
                    };
                    return Ok(coerced);
                }
                if map.get("kind").and_then(|k| k.as_str()) == Some("complex") {
                    self.entering(path)?;
                    let real = self.payload_value(&map["real"], &format!("{path}.real"))?;
                    let imag = self.payload_value(&map["imag"], &format!("{path}.imag"))?;
                    self.depth -= 1;
                    return Ok(Value::Complex(Arc::new((real, imag))));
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
                    Value::Map(Arc::new(map))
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
            // Instances and classes close their cycles by being PUBLISHED
            // before their contents are filled, so a re-entry finds them
            // in `values` above; a cycle that reaches this point goes
            // through a kind that cannot be published early.
            return Err(EvalError::invalid_form(format!(
                "value cycle through node {id}; only environments and published objects can close cycles"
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
            "rational" => node.payload["value"]
                .as_str()
                .and_then(|text| text.parse::<num_rational::Ratio<num_bigint::BigInt>>().ok())
                .map(|ratio| Value::Rational(Arc::new(ratio)))
                .unwrap_or(Value::Nil),
            "complex" => {
                let real = self.payload_value(&node.payload["real"], &format!("{path}.real"))?;
                let imag = self.payload_value(&node.payload["imag"], &format!("{path}.imag"))?;
                Value::Complex(Arc::new((real, imag)))
            }
            "set" => {
                let mut values = im::Vector::new();
                if let Some(items) = node.payload["items"].as_array() {
                    for (index, item) in items.iter().enumerate() {
                        values.push_back(self.payload_value(item, &format!("{path}[{index}]"))?);
                    }
                }
                Value::set(values)
            }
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
                Value::Map(Arc::new(entries))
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
                    _ => match crate::builtins::zos_access::resolve_amop_default_native(name) {
                        Some(native) => Value::NativeFunction(Arc::new(native)),
                        None => {
                            return Err(EvalError::invalid_form(format!(
                                "missing native binding {name:?} at {path}"
                            )));
                        }
                    },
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
            "method-combination" => self.method_combination_object(&node, &path)?,
            "method" => self.method_object(&node, &path)?,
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
        self.pending_envs.push_back(id);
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
        // R-MOD-13 + ADR-087 prelude 定制: the module scope restores with
        // the env — a masked module keeps its prelude filter, a scoped
        // script keeps its prefix table. Plain data, validated when the
        // image was written.
        if let Some(scope) = node.payload.get("scope") {
            env.set_module_scope(decode_scope(scope, &path)?);
        }
        if let Some(combos) = node.payload["method_combinations"].as_object() {
            for (name, encoded) in combos {
                let value = self.payload_value(encoded, &format!("{path}#mc.{name}"))?;
                env.register_method_combination(name, value);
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
                definition_site: std::cell::RefCell::new(None),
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
                definition_site: std::cell::RefCell::new(None),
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
        self.pending_cells.push_back(id);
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
        self.pending_packages.push_back(id);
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
        let value = crate::bytecode::deserialize_module(json).map_err(|error| {
            EvalError::invalid_form(format!(
                "image module node {id} carries an unreadable compiled artifact: {error}"
            ))
        })?;
        let artifact = Arc::new(crate::bytecode::value_to_artifact(&value)?);
        self.modules.insert(id, artifact.clone());
        Ok(artifact)
    }

    /// Build a class node.
    ///
    /// A class-shared slot may hold an instance of that very class
    /// (Class → Instance → Class), so the class is PUBLISHED before its
    /// shared storage is filled, and the fill happens in the link
    /// phase — the same reservation discipline the environment nodes
    /// use.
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
                // ADR-093 L1: the declared slot type on the image. The
                // resolved spec travels as an inline leaf name or a
                // descriptor node carrying its captured predicate
                // closure. An image written before the field existed
                // has none — but a slot that declared `:type <Name>`
                // must not silently forget it: the declared NAME
                // survives the wire, so the restored slot keeps judging
                // it as a nominal leaf (the write-time environment
                // resolves the name; `type_env` is `None` after a
                // restore — the `initform_env` degradation precedent).
                let type_spec = match def.get("type-spec") {
                    Some(payload) if !payload.is_null() => {
                        Some(self.payload_value(payload, &format!("{path}.slots.type-spec"))?)
                    }
                    _ => def["type"]
                        .as_str()
                        .map(|declared| Value::Symbol(declared.into())),
                };
                // The definition environment rides the env graph (the
                // node reserves before its bindings fill, so an env ↔
                // class cycle cannot recurse). An image written before
                // the field existed has none — the old-image fallback
                // judges the leaf through the engine environment.
                let type_env = match def.get("type-env") {
                    Some(payload) if !payload.is_null() => {
                        let env_id = Self::ref_id(payload, &format!("{path}.slots.type-env"))?;
                        Some(self.env(env_id)?)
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
                    reader: def["reader"].as_str().map(str::to_string),
                    writer: def["writer"].as_str().map(str::to_string),
                    // An image written before the ban flag existed has
                    // none — the slot keeps its declared aliases.
                    arg_banned: def["arg_banned"].as_bool().unwrap_or(false),
                    // ADR-011 D4: an image written before the flag existed
                    // has none — the slot keeps inheriting parent aliases.
                    arg_given: def["arg_given"].as_bool().unwrap_or(false),
                    scope: match def["scope"].as_str() {
                        Some("class") => crate::zos::object::SlotScope::Class,
                        _ => crate::zos::object::SlotScope::Instance,
                    },
                    required: def["required"].as_bool().unwrap_or(false),
                    readonly: def["readonly"].as_bool().unwrap_or(false),
                    type_name: def["type"].as_str().map(str::to_string),
                    type_spec,
                    type_env,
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
            // The shared storage is filled in the link phase — a shared
            // slot may hold an instance of this very class.
            shared: std::cell::RefCell::new(std::collections::HashMap::new()),
            metaclass: Default::default(),
            sealed: node.payload["sealed"].as_bool().unwrap_or(false),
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
        self.pending_classes.push_back(id);
        Ok(class)
    }

    /// Fill a class's shared storage. The class is already published,
    /// so a shared slot may hold an instance of it.
    fn fill_class(&mut self, id: usize) -> Result<(), EvalError> {
        let node = self.node(id)?.clone();
        let path = format!("nodes[{id}]");
        let class = self.classes[&id].clone();
        if let Some(entries) = node.payload["shared"].as_object() {
            for (name, encoded) in entries {
                let value = self.payload_value(encoded, &format!("{path}.shared.{name}"))?;
                class.shared.borrow_mut().insert(name.clone(), value);
            }
        }
        // ADR-089 元对象闭环: the metaclass ref is linked here, in the
        // link phase — the metaclass may itself reference this class
        // (`StandardClass` is its own metaclass), and every class node
        // is published in `self.classes` before its fill runs, so the
        // cycle resolves without recursion. An image written before the
        // field existed has no key: metaclass `None` IS the standard
        // metaclass, so old records keep their default.
        if !node.payload["metaclass"].is_null() {
            let meta_id = Self::ref_id(&node.payload["metaclass"], &format!("{path}.metaclass"))?;
            let metaclass = self.class(meta_id)?;
            *class.metaclass.borrow_mut() = Some(metaclass);
        }
        Ok(())
    }

    /// Build an instance node.
    ///
    /// An instance may close a cycle through its own slots — `(set-slot!
    /// b :next b)` — so the instance is PUBLISHED before its slots are
    /// filled, and the fill happens in the link phase.
    fn instance(&mut self, node: &Node, path: &str) -> Result<Value, EvalError> {
        let class_id = Self::ref_id(&node.payload["class"], &format!("{path}.class"))?;
        let class = self.class(class_id)?;
        let mut instance = crate::value::ZosInstance::new(class);
        // ADR-087 决定 3: the restored instance gets a FRESH run
        // identity — two restores of one image are two runs, so they
        // must be two distinct live objects. The id the image recorded
        // is kept as the object's persistent label (its name across
        // runs), isolated from the run identity. An image written
        // before the identity field existed has none.
        instance.header.persistent_id = node.payload["identity"].as_u64();
        instance.header.flags =
            ObjectFlags::from_bits(node.payload["flags"].as_u64().unwrap_or(0) as u8);
        // ADR-088 §2: a `make-effect` LEXICAL LABEL rebinds onto the
        // DESTINATION session's kernel `Effect` root, resolved from the
        // environment's own registry — the same pattern as the
        // Type/Protocol rebinds below. The image's class node records the
        // saving run's class, whose version-less rebuild can never carry
        // the kernel identity mark, so `effect_instance_class` — the gate
        // `resolve_perform_op` and every clause walk read — would refuse
        // a label whose mint bit survived the wire. Matching is identity:
        // only the kernel root is restored, never the image's recorded
        // ancestry (no class graph, no capability comes with it), and the
        // run identity stays fresh per restore above.
        if instance
            .header
            .flags
            .contains(crate::zos::object::ObjectFlags::EFFECT_TAG)
        {
            if instance.header.flags.contains(ObjectFlags::TYPE_DESCRIPTOR)
                || instance.header.flags.contains(ObjectFlags::PROTOCOL_OBJECT)
            {
                return Err(EvalError::invalid_form(format!(
                    "effect tag with mixed kernel metadata at {path}: the EFFECT_TAG mark is incompatible with TYPE_DESCRIPTOR/PROTOCOL_OBJECT"
                )));
            }
            let Some(effect) = crate::zos::class::effect_root(&self.ctx.env) else {
                return Err(EvalError::invalid_form(format!(
                    "effect tag at {path} requires the bootstrapped kernel Effect root (ADR-088 §2)"
                )));
            };
            instance.header.class = effect;
        }
        // ADR-093 L1: kernel descriptor/protocol instances rebind onto the
        // CURRENT session's canonical kernel class. The image recorded a
        // class node from the saving run, whose Gc identity cannot carry
        // across runs; all such instances shared one kernel class there,
        // so they share the rebound one here (image-internal sharing is
        // preserved — cross-VM pointer identity is not claimed).
        else if instance
            .header
            .flags
            .contains(crate::zos::object::ObjectFlags::TYPE_DESCRIPTOR)
        {
            instance.header.class = crate::builtins::types::type_class();
        } else if instance
            .header
            .flags
            .contains(crate::zos::object::ObjectFlags::PROTOCOL_OBJECT)
        {
            instance.header.class = crate::builtins::protocols::protocol_class();
        }
        let value = Value::object(Box::new(instance));
        self.values.insert(node.id, value.clone());
        self.pending_instances.push_back(node.id);
        Ok(value)
    }

    /// Fill an instance's slots. The instance is already published, so
    /// a slot may hold the instance itself (a self-cycle) or another
    /// instance of the same class.
    fn fill_instance(&mut self, id: usize) -> Result<(), EvalError> {
        let node = self.node(id)?.clone();
        let path = format!("nodes[{id}]");
        let value = self.values[&id].clone();
        let Value::Object(cell) = &value else {
            return Err(EvalError::invalid_form(format!(
                "node {id} is not an instance"
            )));
        };
        let Some(instance) = cell
            .inner()
            .as_any()
            .downcast_ref::<crate::value::ZosInstance>()
        else {
            return Err(EvalError::invalid_form(format!(
                "node {id} is not an instance"
            )));
        };
        if let Some(slots) = node.payload["slots"].as_object() {
            for (name, encoded) in slots {
                let value = self.payload_value(encoded, &format!("{path}.{name}"))?;
                instance.set_slot_raw(name, value);
            }
        }
        Ok(())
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
                            .map(Specializer::decode_image_str)
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                let qualifier = method["qualifier"]
                    .as_str()
                    .map(MethodQualifier::from_keyword_str)
                    .unwrap_or(MethodQualifier::Primary);
                gf.add_method(Gc::new(Method {
                    specializers,
                    qualifier,
                    body,
                    doc: std::cell::RefCell::new(crate::doc::from_payload(&method["doc"])),
                }));
            }
        }
        if let Some(mc_payload) = node.payload.get("method_combination") {
            if !mc_payload.is_null() {
                let combo = self
                    .decode_method_combination(mc_payload, &format!("{path}.method_combination"))?;
                let mc = if matches!(combo.kind, MethodCombinationKind::Standard) {
                    None
                } else {
                    Some(Gc::new(combo))
                };
                gf.set_method_combination(mc);
            }
        }
        if let Some(bit) = crate::builtins::zos_access::amop_protocol_bit_for_name(&gf.name) {
            gf.bind_protocol_flag(self.ctx.env.amop_flags(), bit, 1);
        }
        Ok(Value::object(Box::new(GFObject {
            header: crate::zos::object::ObjectHeader {
                class,
                flags: ObjectFlags::NONE,
                // ADR-087 决定 3: a restored generic function mints its
                // own run identity, exactly as `GFObject::new` does —
                // `identity: None` made every restored GF compare equal
                // to every other one and collapse into one map key.
                identity: Some(crate::value::next_object_identity()),
                persistent_id: None,
            },
            gf: Gc::new(gf),
        })))
    }

    fn decode_method_combination(
        &mut self,
        payload: &serde_json::Value,
        path: &str,
    ) -> Result<MethodCombination, EvalError> {
        let name = payload["name"].as_str().unwrap_or("standard").to_string();
        let kind = match payload["kind"].as_str().unwrap_or("standard") {
            "standard" => MethodCombinationKind::Standard,
            "short" => {
                let operator = payload["operator"]
                    .as_str()
                    .ok_or_else(|| {
                        EvalError::invalid_form(format!(
                            "short method combination missing operator at {path}"
                        ))
                    })?
                    .to_string();
                let identity_with_one_argument = payload["identity_with_one_argument"]
                    .as_bool()
                    .unwrap_or(false);
                let most_specific_last = payload["most_specific_last"].as_bool().unwrap_or(false);
                MethodCombinationKind::ShortForm {
                    operator,
                    identity_with_one_argument,
                    most_specific_last,
                }
            }
            "long" => {
                let combiner_val = payload.get("combiner").ok_or_else(|| {
                    EvalError::invalid_form(format!(
                        "long method combination missing combiner at {path}"
                    ))
                })?;
                let combiner = self.payload_value(combiner_val, &format!("{path}.combiner"))?;
                MethodCombinationKind::LongForm { combiner }
            }
            other => {
                return Err(EvalError::invalid_form(format!(
                    "unknown method combination kind {other:?} at {path}"
                )));
            }
        };
        Ok(MethodCombination { name, kind })
    }

    fn method_combination_object(&mut self, node: &Node, path: &str) -> Result<Value, EvalError> {
        let combo = self.decode_method_combination(&node.payload, path)?;
        let mut obj = MethodCombinationObject::new(combo);
        if let Some(class_ref) = node.payload.get("class") {
            if !class_ref.is_null() {
                let class_id = Self::ref_id(class_ref, &format!("{path}.class"))?;
                obj.header.class = self.class(class_id)?;
            }
        }
        Ok(Value::object(Box::new(obj)))
    }

    fn method_object(&mut self, node: &Node, path: &str) -> Result<Value, EvalError> {
        let class_id = Self::ref_id(&node.payload["class"], &format!("{path}.class"))?;
        let class = self.class(class_id)?;
        let body_id = Self::ref_id(&node.payload["body"], &format!("{path}.body"))?;
        let body = match self.value(body_id)? {
            Value::Function(body) => body,
            other => {
                return Err(EvalError::invalid_form(format!(
                    "method body is {}, expected a function at {path}",
                    other.value_type()
                )));
            }
        };
        let specializers = node.payload["specializers"]
            .as_array()
            .map(|items| {
                items
                    .iter()
                    .filter_map(|s| s.as_str())
                    .map(Specializer::decode_image_str)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let qualifier = node.payload["qualifier"]
            .as_str()
            .map(MethodQualifier::from_keyword_str)
            .unwrap_or(MethodQualifier::Primary);
        let method = Gc::new(Method {
            specializers,
            qualifier,
            body,
            doc: std::cell::RefCell::new(crate::doc::from_payload(&node.payload["doc"])),
        });
        let mut obj = MethodObject::new(method);
        obj.header.class = class;
        Ok(Value::object(Box::new(obj)))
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

/// Rebuild the plain-data module scope payload (R-MOD-13 + ADR-087
/// prelude 定制) written by the encoder.
fn decode_scope(
    payload: &serde_json::Value,
    path: &str,
) -> Result<crate::module::ModuleScope, EvalError> {
    let invalid = |what: &str| EvalError::invalid_form(format!("env {path} scope payload: {what}"));
    let mut scope = crate::module::ModuleScope::default();
    if let Some(module) = payload.get("module") {
        scope.module = Some(
            module
                .as_str()
                .ok_or_else(|| invalid("module must be a string"))?
                .to_string(),
        );
    }
    if let Some(prefixes) = payload.get("prefixes") {
        for (prefix, target) in prefixes
            .as_object()
            .ok_or_else(|| invalid("prefixes must be an object"))?
        {
            scope.prefixes.insert(
                prefix.clone(),
                target
                    .as_str()
                    .ok_or_else(|| invalid("prefix target must be a string"))?
                    .to_string(),
            );
        }
    }
    if let Some(required) = payload.get("required") {
        for name in required
            .as_array()
            .ok_or_else(|| invalid("required must be an array"))?
        {
            scope.required.insert(
                name.as_str()
                    .ok_or_else(|| invalid("required entry must be a string"))?
                    .to_string(),
            );
        }
    }
    if let Some(shadow) = payload.get("shadow") {
        for name in shadow
            .as_array()
            .ok_or_else(|| invalid("shadow must be an array"))?
        {
            scope.shadow.push(
                name.as_str()
                    .ok_or_else(|| invalid("shadow entry must be a string"))?
                    .to_string(),
            );
        }
    }
    if let Some(flag) = payload.get("prelude-none") {
        scope.prelude_none = flag
            .as_bool()
            .ok_or_else(|| invalid("prelude-none must be a boolean"))?;
    }
    if let Some(hidden) = payload.get("prelude-hidden") {
        for name in hidden
            .as_array()
            .ok_or_else(|| invalid("prelude-hidden must be an array"))?
        {
            scope.prelude_hidden.push(
                name.as_str()
                    .ok_or_else(|| invalid("prelude-hidden entry must be a string"))?
                    .to_string(),
            );
        }
    }
    Ok(scope)
}
