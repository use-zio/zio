//! Image wire format: the record layout an encoded runtime graph travels
//! in, plus bounded validation. Node ids are dense (`id == index`); every
//! cross-node edge is a `{"$ref": id}` payload value. Validation is the
//! only trust boundary — nothing here reads a payload without passing it.

use serde::{Deserialize, Serialize};

use crate::error::EvalError;

use super::ImageLimits;

pub const FORMAT: &str = "zio-image";
/// The image graph format version — the artifact-format axis, independent of
/// the product version and of [`Header::runtime`] (provenance only). The
/// ADR-096/097/098 switch changed what a graph may carry (compiled module
/// artifacts and AST bodies read under the old reader), so a version 1 graph
/// is refused and never reinterpreted — not by the runtime, and not by the
/// conversion boundary either: this runtime does not convert a pre-switch
/// graph, so one must be re-exported by the release that wrote it.
///
/// The version axis is independent of the legacy *container*: a `.zio-image`
/// file is the bare JSON text, and the conversion boundary carries the
/// current graph version in it. The container is legacy; the graph inside it
/// is not, and it keeps saying which graph version it is.
pub const FORMAT_VERSION: u32 = 2;
/// The retired pre-switch graph format. Named so a refusal can say which
/// version it refused, and so a fixture can reproduce one.
pub const LEGACY_FORMAT_VERSION: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Header {
    pub format: String,
    /// The graph format version: exact match against [`FORMAT_VERSION`].
    /// This axis is independent of the product version, so a product
    /// version bump never makes an old-format graph acceptable.
    #[serde(rename = "format_version")]
    pub format_version: u32,
    /// The product version that wrote the graph: provenance and the
    /// runtime-compatibility axis, never the format gate.
    pub runtime: String,
    pub profile: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Node {
    pub id: usize,
    pub kind: String,
    pub payload: serde_json::Value,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ResourceRequirement {
    pub kind: String,
    pub name: String,
    pub path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ModuleRecord {
    pub name: String,
    pub exports: Vec<String>,
    /// Node id of the module's own environment.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub env: Option<usize>,
    /// Source file name, when the module was loaded from disk.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// Full source text captured at save time (P1c, ADR-045): a restored
    /// context re-registers it so describe/doc queries work without the
    /// original checkout. Absent for env-only images or inline modules.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_text: Option<String>,
    /// The module's documentation (ADR-080). Absent when the module
    /// carries none; an empty string marks a documentation that was
    /// stripped from the artifact (`--strip-doc`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub doc: Option<String>,
}

/// One encoded runtime graph. `roots` are node ids; `nodes` are dense by
/// id. Modules and resources are side tables: modules record what restore
/// must re-bind, resources name what restore must re-grant or refuse.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Image {
    pub header: Header,
    pub roots: Vec<usize>,
    /// Names for `roots`, same length. A name is a binding key the
    /// restore side chooses; it is not a path and carries no authority.
    #[serde(default)]
    pub root_names: Vec<String>,
    pub nodes: Vec<Node>,
    #[serde(default)]
    pub modules: Vec<ModuleRecord>,
    #[serde(default)]
    pub resources: Vec<ResourceRequirement>,
    /// Session-registered custom AMOP method combinations (ADR-011 / R-ZOS-10).
    /// Omitted when empty to keep non-AMOP images byte-stable.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub method_combinations: Vec<usize>,
}

impl Image {
    /// Parse a current-format graph. A pre-switch (version 1) graph is
    /// refused here with rebuild guidance.
    pub fn parse(text: &str) -> Result<Self, EvalError> {
        Self::parse_with_limits(text, &ImageLimits::default())
    }

    /// [`Image::parse`] against explicit budgets.
    pub fn parse_with_limits(text: &str, limits: &ImageLimits) -> Result<Self, EvalError> {
        let image: Image = serde_json::from_str(text)
            .map_err(|error| EvalError::invalid_form(format!("malformed image: {error}")))?;
        image.validate(limits)?;
        Ok(image)
    }

    pub fn canonical(&self) -> Result<String, EvalError> {
        serde_json::to_string(self).map_err(|error| EvalError::custom(format!("encode: {error}")))
    }

    /// Bounded structural validation against the current format version.
    /// Every failure is a named error; the reference walk is iterative so a
    /// hostile payload cannot exhaust the stack while being rejected.
    pub fn validate(&self, limits: &ImageLimits) -> Result<(), EvalError> {
        self.validate_version(limits, FORMAT_VERSION)
    }

    /// Validation against an explicit format version. The runtime and the
    /// conversion boundary both pass [`FORMAT_VERSION`]: the boundary
    /// repacks a graph, it does not reinterpret an older one.
    fn validate_version(&self, limits: &ImageLimits, expected: u32) -> Result<(), EvalError> {
        if self.header.format != FORMAT {
            return Err(EvalError::invalid_form(format!(
                "unknown image format {:?}; expected {FORMAT:?}",
                self.header.format
            )));
        }
        if self.header.format_version != expected {
            let detail = if self.header.format_version < expected {
                "it predates the v0.1 syntax switch (ADR-096/097/098) and this runtime does not \
                 convert it — re-save the image with this runtime, or re-export it with the \
                 release that wrote it"
            } else {
                "it was written by a newer runtime — upgrade this runtime"
            };
            return Err(EvalError::invalid_form(format!(
                "image graph format version {} is not readable (this runtime reads {expected}): \
                 {detail}",
                self.header.format_version
            )));
        }
        let bytes = self.canonical()?.len();
        if bytes > limits.max_bytes {
            return Err(EvalError::invalid_form(format!(
                "image exceeds byte limit: {bytes} > {}",
                limits.max_bytes
            )));
        }
        if self.nodes.len() > limits.max_nodes {
            return Err(EvalError::invalid_form(format!(
                "image exceeds node limit: {} > {}",
                self.nodes.len(),
                limits.max_nodes
            )));
        }
        for (index, node) in self.nodes.iter().enumerate() {
            if node.id != index {
                return Err(EvalError::invalid_form(format!(
                    "duplicate node id {} at index {index} (ids must be dense)",
                    node.id
                )));
            }
            let path = format!("nodes[{}]", node.id);
            check_shape(node, &path)?;
            check_module_artifact(node, &path)?;
            let mut edges = 0usize;
            for (id, at) in collect_refs(&node.payload, &path, limits)? {
                edges += 1;
                if edges > limits.max_edges {
                    return Err(EvalError::invalid_form(format!(
                        "image exceeds edge limit: {edges} > {} at {at}",
                        limits.max_edges
                    )));
                }
                if id >= self.nodes.len() {
                    return Err(EvalError::invalid_form(format!(
                        "reference to missing node {id} at {at}"
                    )));
                }
            }
        }
        for id in &self.roots {
            if *id >= self.nodes.len() {
                return Err(EvalError::invalid_form(format!(
                    "root references missing node {id}"
                )));
            }
        }
        if !self.root_names.is_empty() && self.root_names.len() != self.roots.len() {
            return Err(EvalError::invalid_form(format!(
                "image has {} roots but {} root names",
                self.roots.len(),
                self.root_names.len()
            )));
        }
        let mut seen_names = std::collections::HashSet::new();
        for name in &self.root_names {
            if !seen_names.insert(name) {
                return Err(EvalError::invalid_form(format!(
                    "duplicate root name {name:?}"
                )));
            }
        }
        for module in &self.modules {
            if module.name.is_empty() {
                return Err(EvalError::invalid_form("module record with empty name"));
            }
            if let Some(id) = module.env {
                if id >= self.nodes.len() {
                    return Err(EvalError::invalid_form(format!(
                        "module {:?} references missing env node {id}",
                        module.name
                    )));
                }
            }
        }
        for resource in &self.resources {
            if resource.name.is_empty() {
                return Err(EvalError::invalid_form(format!(
                    "resource {:?} at {} has an empty name",
                    resource.kind, resource.path
                )));
            }
        }
        for id in &self.method_combinations {
            if *id >= self.nodes.len() {
                return Err(EvalError::invalid_form(format!(
                    "method_combinations references missing node {id}"
                )));
            }
        }
        Ok(())
    }
}

/// Required top-level payload field per kind, structural only — semantic
/// reconstruction belongs to restore, not validation.
fn check_shape(node: &Node, path: &str) -> Result<(), EvalError> {
    let Some(object) = node.payload.as_object() else {
        return Err(EvalError::invalid_form(format!(
            "payload mismatch for kind {} at {path}: not an object",
            node.kind
        )));
    };
    let field = match node.kind.as_str() {
        "nil" | "boolean" | "integer" | "float" | "nonfinite-float" | "string" | "symbol"
        | "keyword" | "char" | "cell" => "value",
        "list" | "vector" => "items",
        "map" => "entries",
        "env" => "bindings",
        "function" | "macro" => "params",
        "native" => "name",
        "buffer" => "bytes",
        "instance" => "class",
        "class" => "name",
        "generic-function" | "method-combination" => "name",
        "method" => "body",
        "package" => "name",
        "module" => "json",
        other => {
            return Err(EvalError::invalid_form(format!(
                "unknown node kind {other:?} at {path}"
            )));
        }
    };
    let Some(value) = object.get(field) else {
        return Err(EvalError::invalid_form(format!(
            "payload mismatch: kind {} missing {field:?} at {path}",
            node.kind
        )));
    };
    let type_ok = match node.kind.as_str() {
        "nil" => value.is_null(),
        "boolean" => value.is_boolean(),
        // An integer node's payload is a machine-range number or the
        // exact decimal text of a wider literal (ADR-028 细则).
        "integer" => {
            value.is_i64() || value.is_u64() || {
                value
                    .as_str()
                    .is_some_and(|t| t.parse::<num_bigint::BigInt>().is_ok())
            }
        }
        "float" => value.is_number(),
        // ADR-070: the non-finite dispatch reading travels as canonical
        // text (`inf` / `-inf` / `nan` / `-nan`), never a JSON number.
        "nonfinite-float" => matches!(
            value.as_str(),
            Some("inf") | Some("-inf") | Some("nan") | Some("-nan")
        ),
        "string" | "symbol" | "keyword" => value.is_string(),
        "char" => value.is_string(),
        "native" | "class" | "generic-function" | "method-combination" | "package" | "module" => {
            value.is_string()
        }
        "buffer" => value.is_array(),
        "list" | "vector" | "map" | "env" | "function" | "macro" | "cell" | "instance"
        | "method" => true,
        _ => false,
    };
    if type_ok {
        Ok(())
    } else {
        Err(EvalError::invalid_form(format!(
            "payload mismatch: kind {} has wrong {field:?} type at {path}",
            node.kind
        )))
    }
}

/// A module node embeds a compiled wire artifact as a JSON string. Its own
/// format version is the gate: a graph carrying a pre-switch artifact is
/// refused at validation, never restored halfway.
fn check_module_artifact(node: &Node, path: &str) -> Result<(), EvalError> {
    if node.kind != "module" {
        return Ok(());
    }
    let Some(json) = node.payload["json"].as_str() else {
        return Err(EvalError::invalid_form(format!(
            "module node payload is not a string at {path}"
        )));
    };
    match artifact_wire_version(json) {
        Some(version) if version == crate::vm::MODULE_VERSION => Ok(()),
        Some(version) if version < crate::vm::MODULE_VERSION => {
            Err(EvalError::invalid_form(format!(
                "module node at {path} carries a compiled artifact of wire format version \
                 {version}, which predates the v0.1 syntax switch; re-save the image with this \
                 runtime — an old artifact is never reinterpreted"
            )))
        }
        Some(version) => Err(EvalError::invalid_form(format!(
            "module node at {path} carries a compiled artifact of wire format version {version} \
             from a newer compiler than this runtime (reads {})",
            crate::vm::MODULE_VERSION
        ))),
        None => Err(EvalError::invalid_form(format!(
            "module node at {path} carries an artifact with no wire format version"
        ))),
    }
}

/// The wire format version of an embedded module artifact. The canonical
/// serializer writes `version` first, so the common path reads the prefix
/// instead of parsing a multi-megabyte artifact just to see its version; a
/// non-canonical key order falls back to a full parse.
fn artifact_wire_version(json: &str) -> Option<u32> {
    let rest = json.strip_prefix('{')?.trim_start();
    if let Some(rest) = rest.strip_prefix("\"version\"") {
        let rest = rest.trim_start().strip_prefix(':')?.trim_start();
        let end = rest
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(rest.len());
        if let Ok(version) = rest[..end].parse::<u32>() {
            return Some(version);
        }
    }
    serde_json::from_str::<serde_json::Value>(json)
        .ok()?
        .get("version")?
        .as_u64()
        .and_then(|version| u32::try_from(version).ok())
}

/// Iteratively collect `{"$ref": id}` values from a payload, capping
/// nesting depth. Returns `(node id, path)` pairs in encounter order.
fn collect_refs(
    payload: &serde_json::Value,
    root: &str,
    limits: &ImageLimits,
) -> Result<Vec<(usize, String)>, EvalError> {
    let mut refs = Vec::new();
    let mut stack = vec![(payload, root.to_string(), 0usize)];
    while let Some((value, path, depth)) = stack.pop() {
        if depth > limits.max_depth {
            return Err(EvalError::invalid_form(format!(
                "payload exceeds nesting limit {} at {path}",
                limits.max_depth
            )));
        }
        match value {
            serde_json::Value::Object(map) => {
                if let Some(reference) = map.get("$ref") {
                    let Some(id) = reference.as_u64() else {
                        return Err(EvalError::invalid_form(format!(
                            "malformed reference at {path}"
                        )));
                    };
                    refs.push((id as usize, path));
                    continue;
                }
                for (key, child) in map {
                    stack.push((child, format!("{path}.{key}"), depth + 1));
                }
            }
            serde_json::Value::Array(items) => {
                for (index, child) in items.iter().enumerate() {
                    stack.push((child, format!("{path}[{index}]"), depth + 1));
                }
            }
            _ => {}
        }
    }
    Ok(refs)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn graph(format_version: u32) -> Image {
        Image {
            header: Header {
                format: FORMAT.to_string(),
                format_version,
                runtime: "0.0.1".to_string(),
                profile: "test".to_string(),
            },
            roots: vec![0],
            root_names: Vec::new(),
            nodes: vec![Node {
                id: 0,
                kind: "integer".to_string(),
                payload: serde_json::json!({ "value": 1 }),
            }],
            modules: Vec::new(),
            resources: Vec::new(),
            method_combinations: Vec::new(),
        }
    }

    #[test]
    fn the_format_axis_is_exact_and_independent_of_the_product_version() {
        // A pre-switch graph is refused even when the product version string
        // matches exactly: the format gate never reads `runtime`.
        let mut old = graph(LEGACY_FORMAT_VERSION);
        old.header.runtime = "0.0.1".to_string();
        let error = old.validate(&ImageLimits::default()).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("predates the v0.1 syntax switch"),
            "{error}"
        );
        // A newer format is refused too, with the upgrade direction.
        let error = graph(FORMAT_VERSION + 1)
            .validate(&ImageLimits::default())
            .unwrap_err();
        assert!(error.to_string().contains("newer runtime"), "{error}");
        assert!(
            graph(FORMAT_VERSION)
                .validate(&ImageLimits::default())
                .is_ok()
        );
    }

    #[test]
    fn a_graph_carrying_a_pre_switch_compiled_artifact_is_refused() {
        let mut image = graph(FORMAT_VERSION);
        image.nodes.push(Node {
            id: 1,
            kind: "module".to_string(),
            payload: serde_json::json!({
                "json": r#"{"version":1,"name":"old.zio","entry":0,"functions":[],"constants":[]}"#
            }),
        });
        let error = image.validate(&ImageLimits::default()).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("predates the v0.1 syntax switch"),
            "{error}"
        );
        let mut current = graph(FORMAT_VERSION);
        current.nodes.push(Node {
            id: 1,
            kind: "module".to_string(),
            payload: serde_json::json!({
                "json": format!(
                    r#"{{"version":{},"name":"new.zio","entry":0,"functions":[],"constants":[]}}"#,
                    crate::vm::MODULE_VERSION
                )
            }),
        });
        current.validate(&ImageLimits::default()).unwrap();
    }

    #[test]
    fn a_pre_switch_graph_is_refused_by_every_read_path() {
        // The retired graph version is named so a fixture can reproduce
        // one, but no read path accepts it: not the runtime, and not the
        // conversion boundary either — a pre-switch graph must be
        // re-exported by the release that wrote it, never reinterpreted
        // under the current semantics.
        let legacy = graph(LEGACY_FORMAT_VERSION);
        let text = legacy.canonical().unwrap();
        assert!(Image::parse(&text).is_err());
    }
}
