//! zioge container layer (ADR-045): a validated ZIP container whose
//! manifest is restricted Zio data and whose snapshot is the existing
//! logical object graph. The snapshot is the current `zio-image` graph
//! format (version 2; a pre-switch graph is refused by the graph gate);
//! zioge is the product identity around it — format id,
//! kind (env/app), runtime/features/target compatibility, per-entry
//! digests and the deterministic build contract.
//!
//! Parsing never evaluates: the manifest goes through the same reader
//! rules as `package.zio` / `zio.lock` and only the restricted data shapes survive.

pub mod bindings;

use std::collections::BTreeMap;

use unicode_normalization::UnicodeNormalization;

use zio_core::archive::{
    ArchiveEntry, ArchiveLimits, ArchiveReader, validate_entry_name, write_archive,
};
use zio_core::error::EvalError;
use zio_core::image::{ImageLimits, save, wire};
use zio_core::reader;
use zio_core::sexp::Sexp;
use zio_core::value::Value;

pub const ZIOGE_FORMAT: &str = "zioge";
pub const ZIOGE_VERSION: u32 = 1;
pub const MANIFEST_NAME: &str = "manifest.zio";
pub const SNAPSHOT_ENTRY: &str = "snapshot/graph.json";
/// Manifest schema this builder emits and parser accepts.
pub const MANIFEST_SCHEMA: i64 = 1;

/// What the image declares itself to be (ADR-045 决定 4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageKind {
    /// No application entry: restore hands the environment to the host.
    Env,
    /// Declares an entry definition the restore side calls.
    App,
}

impl ImageKind {
    fn as_str(self) -> &'static str {
        match self {
            ImageKind::Env => "env",
            ImageKind::App => "app",
        }
    }

    fn parse(text: &str, what: &str) -> Result<Self, EvalError> {
        match text {
            "env" => Ok(ImageKind::Env),
            "app" => Ok(ImageKind::App),
            other => Err(EvalError::invalid_form(format!(
                "{what}: unknown kind {other:?} (allowed: \"env\", \"app\")"
            ))),
        }
    }
}

/// The restricted data shapes a zioge manifest may contain — the same
/// strictness `zio.lock` keeps (no lists, symbols, floats or nil).
#[derive(Debug, Clone, PartialEq)]
pub enum ZData {
    Bool(bool),
    Int(i64),
    Str(String),
    Vec(Vec<ZData>),
    Map(BTreeMap<String, ZData>),
}

impl ZData {
    pub fn as_str(&self) -> Option<&str> {
        match self {
            ZData::Str(s) => Some(s),
            _ => None,
        }
    }

    pub fn as_int(&self) -> Option<i64> {
        match self {
            ZData::Int(i) => Some(*i),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            ZData::Bool(b) => Some(*b),
            _ => None,
        }
    }

    pub fn as_vec(&self) -> Option<&[ZData]> {
        match self {
            ZData::Vec(items) => Some(items),
            _ => None,
        }
    }

    pub fn as_map(&self) -> Option<&BTreeMap<String, ZData>> {
        match self {
            ZData::Map(map) => Some(map),
            _ => None,
        }
    }
}

/// Parse restricted Zio data from text: exactly one literal, the same
/// reader rules `zio.lock` keeps. This is the entry point for deployment
/// bindings files and any other restricted-data document built on the
/// manifest's data model.
pub fn parse_zdata(text: &str, what: &str) -> Result<ZData, EvalError> {
    let forms = reader::read_program(text).map_err(|error| {
        EvalError::invalid_form(format!("{what} is not valid zio data: {error}"))
    })?;
    if forms.len() != 1 {
        return Err(EvalError::invalid_form(format!(
            "{what}: expected exactly one data literal, found {}",
            forms.len()
        )));
    }
    sexp_to_zdata(&forms[0], what)
}

fn sexp_to_zdata(sexp: &Sexp, what: &str) -> Result<ZData, EvalError> {
    let fail = |reason: String| Err(EvalError::invalid_form(format!("{what}: {reason}")));
    match sexp {
        Sexp::Boolean(b) => Ok(ZData::Bool(*b)),
        Sexp::Integer(i, _) => Ok(ZData::Int(*i)),
        Sexp::String(s, _) => Ok(ZData::Str(s.clone())),
        Sexp::Vector(items, _) => Ok(ZData::Vec(
            items
                .iter()
                .map(|item| sexp_to_zdata(item, what))
                .collect::<Result<Vec<_>, _>>()?,
        )),
        Sexp::Map(entries, _) => {
            let mut map = BTreeMap::new();
            for (key, value) in entries {
                let name = match key {
                    // Keyword keys are the house style; string keys are
                    // accepted for names a keyword cannot spell.
                    Sexp::Keyword(name, _) | Sexp::String(name, _) => name.clone(),
                    other => {
                        return fail(format!("manifest key {other:?} is not a keyword or string"));
                    }
                };
                map.insert(name, sexp_to_zdata(value, what)?);
            }
            Ok(ZData::Map(map))
        }
        other => fail(format!(
            "{other:?} is not manifest data (strings, integers, booleans, vectors, keyword-keyed maps)"
        )),
    }
}

/// Escape a string into zio data literal form.
fn quote_string(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            other => out.push(other),
        }
    }
    out.push('"');
    out
}

/// Emit one key: keywords in house style, string keys quoted.
fn emit_key(name: &str) -> String {
    if name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        && !name.is_empty()
    {
        format!(":{name}")
    } else {
        quote_string(name)
    }
}

/// Deterministic restricted-data emitter: sorted keys, 72-column inline
/// budget, nested layout when a value does not fit. Regenerating the
/// same manifest is byte-stable — this is the build-reproducibility
/// contract, not a style preference.
pub fn emit_zdata(value: &ZData, indent: usize) -> String {
    let pad = " ".repeat(indent);
    match value {
        ZData::Bool(b) => b.to_string(),
        ZData::Int(i) => i.to_string(),
        ZData::Str(s) => quote_string(s),
        ZData::Vec(items) => {
            let inner: Vec<String> = items.iter().map(|item| emit_zdata(item, indent)).collect();
            let joined = inner.join(" ");
            if format!("[{joined}]").len() + pad.len() <= 72 {
                format!("[{joined}]")
            } else {
                let item_pad = " ".repeat(indent + 2);
                let lines = inner
                    .iter()
                    .map(|text| format!("{item_pad}{text}"))
                    .collect::<Vec<_>>()
                    .join("\n");
                format!("[\n{lines}\n{pad}]")
            }
        }
        ZData::Map(map) => {
            let entries: Vec<(String, String)> = map
                .iter()
                .map(|(key, value)| (emit_key(key), emit_zdata(value, indent + 2 + key.len() + 1)))
                .collect();
            let inline = entries
                .iter()
                .map(|(key, value)| format!("{key} {value}"))
                .collect::<Vec<_>>()
                .join(" ");
            if format!("{{{inline}}}").len() + pad.len() <= 72 {
                format!("{{{inline}}}")
            } else {
                let entry_pad = " ".repeat(indent + 2);
                let lines = entries
                    .iter()
                    .map(|(key, value)| format!("{entry_pad}{key} {value}"))
                    .collect::<Vec<_>>()
                    .join("\n");
                format!("{{\n{lines}\n{pad}}}")
            }
        }
    }
}

/// The external-resource kinds a contract entry may declare (ADR-046
/// 决定 4). The enum is frozen: an unknown kind is a typed rejection, not
/// an extension point.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExternalKind {
    Archive,
    Env,
    Secret,
    PublicKey,
    Database,
}

impl ExternalKind {
    pub fn as_str(self) -> &'static str {
        match self {
            ExternalKind::Archive => "archive",
            ExternalKind::Env => "env",
            ExternalKind::Secret => "secret",
            ExternalKind::PublicKey => "public-key",
            ExternalKind::Database => "database",
        }
    }

    fn parse(text: &str) -> Result<Self, EvalError> {
        match text {
            "archive" => Ok(ExternalKind::Archive),
            "env" => Ok(ExternalKind::Env),
            "secret" => Ok(ExternalKind::Secret),
            "public-key" => Ok(ExternalKind::PublicKey),
            "database" => Ok(ExternalKind::Database),
            other => Err(EvalError::invalid_form(format!(
                "unknown external kind {other:?} (allowed: archive, env, secret, public-key, database)"
            ))),
        }
    }
}

/// One typed external-contract entry (ADR-046 外部环境契约). Common
/// fields are `:id :kind :required :interface :requirements`; the
/// kind-restricted fields live in `fields`, shape-validated per kind by
/// [`parse_external`]. Nothing here authorizes anything: a contract
/// declares what the image needs, the deployment binding (outside the
/// image) decides where it comes from.
#[derive(Debug, Clone, PartialEq)]
pub struct ExternalEntry {
    pub id: String,
    pub kind: ExternalKind,
    /// Defaults to `true`: a resource is required unless the image
    /// explicitly declares otherwise (fail-closed by default).
    pub required: bool,
    /// `:interface` — what the resource must expose (open map).
    pub interface: Option<ZData>,
    /// `:requirements` — permissions and state preconditions (open map).
    pub requirements: Option<ZData>,
    /// Kind-restricted fields, each validated against the kind's field
    /// table. Keys are the frozen names; values keep their restricted
    /// scalar/shape form.
    pub fields: BTreeMap<String, ZData>,
}

impl ExternalEntry {
    pub fn str_field(&self, key: &str) -> Option<&str> {
        self.fields.get(key).and_then(ZData::as_str)
    }

    pub fn int_field(&self, key: &str) -> Option<i64> {
        self.fields.get(key).and_then(ZData::as_int)
    }

    pub fn bool_field(&self, key: &str) -> Option<bool> {
        self.fields.get(key).and_then(ZData::as_bool)
    }

    pub fn str_vec_field(&self, key: &str) -> Option<Vec<&str>> {
        self.fields.get(key).and_then(|value| {
            value.as_vec().map(|items| {
                items
                    .iter()
                    .filter_map(ZData::as_str)
                    .collect::<Vec<&str>>()
            })
        })
    }

    pub fn map_field(&self, key: &str) -> Option<&BTreeMap<String, ZData>> {
        self.fields.get(key).and_then(ZData::as_map)
    }

    pub fn vec_field(&self, key: &str) -> Option<&[ZData]> {
        self.fields.get(key).and_then(ZData::as_vec)
    }
}

/// One entry in a kind's restricted field table: the shape its value
/// must have when the field is present.
#[derive(Clone, Copy)]
enum FieldShape {
    Str,
    Int,
    Bool,
    StrVec,
    Map,
    /// A vector whose entries are keyword maps.
    MapVec,
}

/// The kind-restricted field tables (zioge.org 外部环境契约). A field
/// outside the entry kind's table is an unknown field and rejected; a
/// present field must match its declared shape.
fn kind_field_table(kind: ExternalKind) -> &'static [(&'static str, FieldShape)] {
    match kind {
        ExternalKind::Archive => &[
            ("sha256", FieldShape::Str),
            ("max-bytes", FieldShape::Int),
            ("formats", FieldShape::StrVec),
            ("mount-point", FieldShape::Str),
            ("read-only", FieldShape::Bool),
        ],
        ExternalKind::Env => &[
            ("name", FieldShape::Str),
            ("type", FieldShape::Str),
            ("default", FieldShape::Str),
            ("scope", FieldShape::Str),
        ],
        ExternalKind::Secret => &[("purpose", FieldShape::Str), ("rotation", FieldShape::Str)],
        ExternalKind::PublicKey => &[
            ("purpose", FieldShape::Str),
            ("identity", FieldShape::Str),
            ("algorithm", FieldShape::Str),
            ("rotation", FieldShape::Str),
        ],
        ExternalKind::Database => &[
            ("driver", FieldShape::Str),
            ("permissions", FieldShape::StrVec),
            ("schema", FieldShape::Map),
            ("extensions", FieldShape::StrVec),
            ("datasets", FieldShape::MapVec),
        ],
    }
}

fn shape_name(shape: FieldShape) -> &'static str {
    match shape {
        FieldShape::Str => "a string",
        FieldShape::Int => "an integer",
        FieldShape::Bool => "a boolean",
        FieldShape::StrVec => "a vector of strings",
        FieldShape::Map => "a keyword map",
        FieldShape::MapVec => "a vector of keyword maps",
    }
}

fn check_shape(value: &ZData, shape: FieldShape) -> bool {
    match shape {
        FieldShape::Str => value.as_str().is_some(),
        FieldShape::Int => value.as_int().is_some(),
        FieldShape::Bool => value.as_bool().is_some(),
        FieldShape::StrVec => value
            .as_vec()
            .is_some_and(|items| items.iter().all(|item| item.as_str().is_some())),
        FieldShape::Map => value.as_map().is_some(),
        FieldShape::MapVec => value
            .as_vec()
            .is_some_and(|items| items.iter().all(|item| item.as_map().is_some())),
    }
}

/// Parse and type the `:external` vector: every entry a keyword map with
/// an id, a known kind, boolean-or-absent `:required`, only fields its
/// kind's table knows, each present field in the declared shape, and
/// unique ids across the vector. Every rejection names the entry id and
/// the surrounding document (`what`).
pub fn parse_external(value: &ZData, what: &str) -> Result<Vec<ExternalEntry>, EvalError> {
    let items = value.as_vec().ok_or_else(|| {
        EvalError::invalid_form(format!(
            "{what}: :external must be a vector of keyword maps"
        ))
    })?;
    let mut entries: Vec<ExternalEntry> = Vec::with_capacity(items.len());
    let mut seen: Vec<String> = Vec::with_capacity(items.len());
    for item in items {
        let map = item.as_map().ok_or_else(|| {
            EvalError::invalid_form(format!(
                "{what}: :external entries must be keyword maps, found {}",
                describe_zdata(item)
            ))
        })?;
        let id = map
            .get("id")
            .and_then(ZData::as_str)
            .filter(|id| !id.is_empty())
            .ok_or_else(|| {
                EvalError::invalid_form(format!(
                    "{what}: external entry requires a non-empty string :id"
                ))
            })?
            .to_string();
        let path = format!("{what}: external entry {id:?}");
        let kind_text = map
            .get("kind")
            .and_then(ZData::as_str)
            .ok_or_else(|| EvalError::invalid_form(format!("{path}: :kind must be a string")))?
            .to_string();
        let kind = ExternalKind::parse(&kind_text)
            .map_err(|error| EvalError::invalid_form(format!("{path}: {error}")))?;
        let table = kind_field_table(kind);
        let mut required = true;
        let mut interface = None;
        let mut requirements = None;
        let mut fields = BTreeMap::new();
        for (key, value) in map {
            let name = key.as_str();
            match name {
                "id" | "kind" => {}
                "required" => {
                    required = value.as_bool().ok_or_else(|| {
                        EvalError::invalid_form(format!("{path}: :required must be a boolean"))
                    })?;
                }
                "interface" => match value.as_map() {
                    Some(_) => interface = Some(value.clone()),
                    None => {
                        return Err(EvalError::invalid_form(format!(
                            "{path}: :interface must be a keyword map"
                        )));
                    }
                },
                "requirements" => match value.as_map() {
                    Some(_) => requirements = Some(value.clone()),
                    None => {
                        return Err(EvalError::invalid_form(format!(
                            "{path}: :requirements must be a keyword map"
                        )));
                    }
                },
                _ => {
                    let shape = table
                        .iter()
                        .find(|(field, _)| *field == name)
                        .map(|(_, shape)| *shape)
                        .ok_or_else(|| {
                            EvalError::invalid_form(format!(
                                "{path}: unknown field :{key} for kind {:?} (allowed: {})",
                                kind.as_str(),
                                table
                                    .iter()
                                    .map(|(field, _)| format!(":{field}"))
                                    .collect::<Vec<_>>()
                                    .join(" ")
                            ))
                        })?;
                    if !check_shape(value, shape) {
                        return Err(EvalError::invalid_form(format!(
                            "{path}: :{key} must be {}",
                            shape_name(shape)
                        )));
                    }
                    fields.insert(key.clone(), value.clone());
                }
            }
        }
        if seen.iter().any(|prior| prior == &id) {
            return Err(EvalError::invalid_form(format!(
                "{path}: duplicate external id {id:?}"
            )));
        }
        seen.push(id.clone());
        entries.push(ExternalEntry {
            id,
            kind,
            required,
            interface,
            requirements,
            fields,
        });
    }
    Ok(entries)
}

/// Re-emit typed entries as restricted data. This is the inverse of
/// [`parse_external`] on validated shapes: keys sorted, common fields
/// always present (`:required` in its canonical default included), so
/// emit→parse→emit is stable.
pub fn external_to_zdata(entries: &[ExternalEntry]) -> ZData {
    ZData::Vec(
        entries
            .iter()
            .map(|entry| {
                let mut map = BTreeMap::new();
                map.insert("id".to_string(), ZData::Str(entry.id.clone()));
                map.insert(
                    "kind".to_string(),
                    ZData::Str(entry.kind.as_str().to_string()),
                );
                map.insert("required".to_string(), ZData::Bool(entry.required));
                if let Some(interface) = &entry.interface {
                    map.insert("interface".to_string(), interface.clone());
                }
                if let Some(requirements) = &entry.requirements {
                    map.insert("requirements".to_string(), requirements.clone());
                }
                for (key, value) in &entry.fields {
                    map.insert(key.clone(), value.clone());
                }
                ZData::Map(map)
            })
            .collect(),
    )
}

fn describe_zdata(value: &ZData) -> &'static str {
    match value {
        ZData::Bool(_) => "boolean",
        ZData::Int(_) => "integer",
        ZData::Str(_) => "string",
        ZData::Vec(_) => "vector",
        ZData::Map(_) => "map",
    }
}

/// One recovery hook (ADR-045 归档布局 hooks/ 区，P4 生命周期冻结):
/// a Zio source file inside the container, executed by the restore side
/// in depends+order with a budget. `depends` entries are paths of other
/// declared hooks.
#[derive(Debug, Clone, PartialEq)]
pub struct HookEntry {
    /// Container path; must live under the reserved `hooks/` prefix.
    pub path: String,
    /// SHA-256 of the hook source bytes (64 lowercase hex).
    pub sha256: String,
    /// Tie-break order among hooks whose dependencies are satisfied.
    pub order: i64,
    /// Paths of hooks that must run first.
    pub depends: Vec<String>,
}

const HOOK_KEYS: &[&str] = &["path", "sha256", "order", "depends"];

/// Validate hook paths and the depends graph: every path lives under the
/// reserved `hooks/` prefix with archive-name path rules, digests are
/// 64-hex, dependencies reference declared hooks, and the graph is
/// acyclic (Kahn). Duplicate paths are rejected.
pub fn validate_hook_entries(hooks: &[HookEntry], what: &str) -> Result<(), EvalError> {
    let fail = |reason: String| Err(EvalError::invalid_form(format!("{what}: hook: {reason}")));
    let mut seen: Vec<&str> = Vec::with_capacity(hooks.len());
    for hook in hooks {
        if seen.contains(&hook.path.as_str()) {
            return fail(format!("duplicate hook path {:?}", hook.path));
        }
        seen.push(&hook.path);
        let rest = hook.path.strip_prefix("hooks/").ok_or_else(|| {
            EvalError::invalid_form(format!(
                "{what}: hook path {:?} must live under the reserved \"hooks/\" prefix",
                hook.path
            ))
        })?;
        if rest.is_empty() {
            return fail("empty hook path under \"hooks/\"".into());
        }
        // Path rules are the archive entry rules minus the reserved
        // rejection (the hooks/ prefix is this entry's home).
        if hook.path.chars().nfc().ne(hook.path.chars()) {
            return fail(format!("hook path {:?} is not NFC-normalized", hook.path));
        }
        if hook.path.contains('\\') || hook.path.contains('\0') || hook.path.contains(':') {
            return fail(format!(
                "hook path {:?} carries a separator or drive-like character outside the '/' convention",
                hook.path
            ));
        }
        if hook.path.as_bytes().iter().any(|b| *b < 0x20) {
            return fail(format!(
                "hook path {:?} carries a control character",
                hook.path
            ));
        }
        for segment in rest.split('/') {
            if segment.is_empty() || segment == "." || segment == ".." {
                return fail(format!(
                    "hook path {:?} carries an empty or dot path segment",
                    hook.path
                ));
            }
        }
        if hook.sha256.len() != 64
            || !hook
                .sha256
                .chars()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
        {
            return fail(format!(
                "hook {:?}: :sha256 must be 64 lowercase hex characters",
                hook.path
            ));
        }
    }
    for hook in hooks {
        for dependency in &hook.depends {
            if !seen.contains(&dependency.as_str()) {
                return fail(format!(
                    "hook {:?} depends on {:?}, which is not a declared hook",
                    hook.path, dependency
                ));
            }
        }
    }
    // Kahn: every accepted node is one whose dependencies all ran.
    let mut pending: Vec<&HookEntry> = hooks.iter().collect();
    let mut satisfied: Vec<&str> = Vec::with_capacity(hooks.len());
    while !pending.is_empty() {
        let before = pending.len();
        pending.retain(|hook| {
            let ready = hook
                .depends
                .iter()
                .all(|dependency| satisfied.contains(&dependency.as_str()));
            if ready {
                satisfied.push(&hook.path);
            }
            !ready
        });
        if pending.len() == before {
            return fail(format!(
                "hook dependency cycle among {:?}",
                pending
                    .iter()
                    .map(|hook| hook.path.as_str())
                    .collect::<Vec<_>>()
            ));
        }
    }
    Ok(())
}

/// Parse the manifest's `:hooks` vector (P4 shape: `{:path :sha256
/// :order :depends}` per entry). Unknown fields, wrong shapes and a
/// cyclic or dangling depends graph are named rejections.
pub fn parse_hooks(value: &ZData, what: &str) -> Result<Vec<HookEntry>, EvalError> {
    let items = value.as_vec().ok_or_else(|| {
        EvalError::invalid_form(format!("{what}: :hooks must be a vector of keyword maps"))
    })?;
    let mut hooks = Vec::with_capacity(items.len());
    for item in items {
        let map = item.as_map().ok_or_else(|| {
            EvalError::invalid_form(format!("{what}: :hooks entries must be keyword maps"))
        })?;
        for key in map.keys() {
            if !HOOK_KEYS.contains(&key.as_str()) {
                return Err(EvalError::invalid_form(format!(
                    "{what}: unknown :hooks field :{key} (allowed: path, sha256, order, depends)"
                )));
            }
        }
        let path = map
            .get("path")
            .and_then(ZData::as_str)
            .filter(|path| !path.is_empty())
            .ok_or_else(|| {
                EvalError::invalid_form(format!(
                    "{what}: :hooks entries require a non-empty string :path"
                ))
            })?
            .to_string();
        let sha256 = map
            .get("sha256")
            .and_then(ZData::as_str)
            .ok_or_else(|| {
                EvalError::invalid_form(format!("{what}: hook {path:?}: :sha256 must be a string"))
            })?
            .to_string();
        let order = map.get("order").and_then(ZData::as_int).ok_or_else(|| {
            EvalError::invalid_form(format!("{what}: hook {path:?}: :order must be an integer"))
        })?;
        let depends = match map.get("depends") {
            Some(value) => value
                .as_vec()
                .ok_or_else(|| {
                    EvalError::invalid_form(format!(
                        "{what}: hook {path:?}: :depends must be a vector of strings"
                    ))
                })?
                .iter()
                .map(|item| {
                    item.as_str().map(str::to_string).ok_or_else(|| {
                        EvalError::invalid_form(format!(
                            "{what}: hook {path:?}: :depends entries must be strings"
                        ))
                    })
                })
                .collect::<Result<Vec<_>, EvalError>>()?,
            None => Vec::new(),
        };
        hooks.push(HookEntry {
            path,
            sha256,
            order,
            depends,
        });
    }
    validate_hook_entries(&hooks, what)?;
    Ok(hooks)
}

/// Emit typed hooks back into restricted data; the inverse of
/// [`parse_hooks`] on validated shapes (emit→parse→emit stable).
pub fn hooks_to_zdata(hooks: &[HookEntry]) -> ZData {
    ZData::Vec(
        hooks
            .iter()
            .map(|hook| {
                let mut map = BTreeMap::new();
                map.insert("path".to_string(), ZData::Str(hook.path.clone()));
                map.insert("sha256".to_string(), ZData::Str(hook.sha256.clone()));
                map.insert("order".to_string(), ZData::Int(hook.order));
                map.insert(
                    "depends".to_string(),
                    ZData::Vec(hook.depends.iter().cloned().map(ZData::Str).collect()),
                );
                ZData::Map(map)
            })
            .collect(),
    )
}

/// The typed manifest view. `:external` is typed through
/// [`parse_external`] (P3), `:hooks` through [`parse_hooks`] (P4);
/// `provenance` rides as validated restricted data.
#[derive(Debug, Clone, PartialEq)]
pub struct ZiogeManifest {
    pub kind: ImageKind,
    pub entry: Option<String>,
    pub runtime: String,
    pub features: Vec<String>,
    pub target: Option<String>,
    pub snapshot_path: String,
    pub snapshot_sha256: String,
    pub snapshot_nodes: u64,
    /// Every container entry except the manifest itself: path, size,
    /// SHA-256. The product digest is over the final bytes (ADR-045).
    pub contents: Vec<ContentEntry>,
    pub external: Option<Vec<ExternalEntry>>,
    pub hooks: Option<Vec<HookEntry>>,
    pub provenance: Option<ZData>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ContentEntry {
    pub path: String,
    pub size: u64,
    pub sha256: String,
}

const MANIFEST_KEYS: &[&str] = &[
    "schema",
    "format",
    "format-version",
    "kind",
    "entry",
    "runtime",
    "features",
    "target",
    "snapshot",
    "contents",
    "external",
    "hooks",
    "provenance",
];

/// Parse manifest text: exactly one restricted-data literal, then the
/// frozen field contract. Unknown keys, wrong shapes and kind/entry
/// mismatches are named rejections.
pub fn parse_manifest(text: &str, what: &str) -> Result<ZiogeManifest, EvalError> {
    let forms = reader::read_program(text).map_err(|error| {
        EvalError::invalid_form(format!("{what} is not valid zio data: {error}"))
    })?;
    if forms.len() != 1 {
        return Err(EvalError::invalid_form(format!(
            "{what}: expected exactly one data literal, found {}",
            forms.len()
        )));
    }
    let data = sexp_to_zdata(&forms[0], what)?;
    let map = data.as_map().ok_or_else(|| {
        EvalError::invalid_form(format!("{what}: manifest must be a keyword map"))
    })?;

    for key in map.keys() {
        if !MANIFEST_KEYS.contains(&key.as_str()) {
            return Err(EvalError::invalid_form(format!(
                "{what}: unknown manifest key {key:?}"
            )));
        }
    }
    let schema = map
        .get("schema")
        .and_then(ZData::as_int)
        .ok_or_else(|| EvalError::invalid_form(format!("{what}: :schema must be an integer")))?;
    if schema != MANIFEST_SCHEMA {
        return Err(EvalError::invalid_form(format!(
            "{what}: unsupported manifest schema {schema}; expected {MANIFEST_SCHEMA}"
        )));
    }
    let format = map
        .get("format")
        .and_then(ZData::as_str)
        .ok_or_else(|| EvalError::invalid_form(format!("{what}: :format must be a string")))?;
    if format != ZIOGE_FORMAT {
        return Err(EvalError::invalid_form(format!(
            "{what}: unknown format {format:?}; expected {ZIOGE_FORMAT:?}"
        )));
    }
    let version = map
        .get("format-version")
        .and_then(ZData::as_int)
        .ok_or_else(|| {
            EvalError::invalid_form(format!("{what}: :format-version must be an integer"))
        })?;
    if version != ZIOGE_VERSION as i64 {
        return Err(EvalError::invalid_form(format!(
            "{what}: unsupported format version {version}; expected {ZIOGE_VERSION}"
        )));
    }
    let kind_text = map
        .get("kind")
        .and_then(ZData::as_str)
        .ok_or_else(|| EvalError::invalid_form(format!("{what}: :kind must be a string")))?;
    let kind = ImageKind::parse(kind_text, what)?;
    let entry = match map.get("entry") {
        Some(value) => Some(
            value
                .as_str()
                .ok_or_else(|| EvalError::invalid_form(format!("{what}: :entry must be a string")))?
                .to_string(),
        ),
        None => None,
    };
    match (kind, &entry) {
        (ImageKind::App, Some(name)) if !name.is_empty() => {}
        (ImageKind::App, _) => {
            return Err(EvalError::invalid_form(format!(
                "{what}: kind \"app\" requires a non-empty :entry"
            )));
        }
        (ImageKind::Env, Some(_)) => {
            return Err(EvalError::invalid_form(format!(
                "{what}: kind \"env\" must not declare an :entry"
            )));
        }
        (ImageKind::Env, None) => {}
    }
    let runtime = map
        .get("runtime")
        .and_then(ZData::as_str)
        .ok_or_else(|| EvalError::invalid_form(format!("{what}: :runtime must be a string")))?
        .to_string();
    let features = match map.get("features") {
        Some(value) => value
            .as_vec()
            .ok_or_else(|| EvalError::invalid_form(format!("{what}: :features must be a vector")))?
            .iter()
            .map(|item| {
                item.as_str().map(str::to_string).ok_or_else(|| {
                    EvalError::invalid_form(format!("{what}: :features entries must be strings"))
                })
            })
            .collect::<Result<Vec<_>, _>>()?,
        None => Vec::new(),
    };
    let target = match map.get("target") {
        Some(value) => Some(
            value
                .as_str()
                .ok_or_else(|| {
                    EvalError::invalid_form(format!("{what}: :target must be a string"))
                })?
                .to_string(),
        ),
        None => None,
    };
    let snapshot = map.get("snapshot").and_then(ZData::as_map).ok_or_else(|| {
        EvalError::invalid_form(format!("{what}: :snapshot must be a keyword map"))
    })?;
    let snapshot_path = snapshot
        .get("path")
        .and_then(ZData::as_str)
        .ok_or_else(|| {
            EvalError::invalid_form(format!("{what}: :snapshot :path must be a string"))
        })?
        .to_string();
    let snapshot_sha256 = snapshot
        .get("sha256")
        .and_then(ZData::as_str)
        .ok_or_else(|| {
            EvalError::invalid_form(format!("{what}: :snapshot :sha256 must be a string"))
        })?
        .to_string();
    let snapshot_nodes = snapshot
        .get("nodes")
        .and_then(ZData::as_int)
        .ok_or_else(|| {
            EvalError::invalid_form(format!("{what}: :snapshot :nodes must be an integer"))
        })? as u64;
    if snapshot_path != SNAPSHOT_ENTRY {
        return Err(EvalError::invalid_form(format!(
            "{what}: :snapshot :path must be {SNAPSHOT_ENTRY:?}, found {snapshot_path:?}"
        )));
    }
    let contents = map
        .get("contents")
        .and_then(ZData::as_vec)
        .ok_or_else(|| EvalError::invalid_form(format!("{what}: :contents must be a vector")))?
        .iter()
        .map(|item| {
            let entry = item.as_map().ok_or_else(|| {
                EvalError::invalid_form(format!("{what}: :contents entries must be keyword maps"))
            })?;
            let path = entry
                .get("path")
                .and_then(ZData::as_str)
                .ok_or_else(|| {
                    EvalError::invalid_form(format!("{what}: :contents :path must be a string"))
                })?
                .to_string();
            let size = entry.get("size").and_then(ZData::as_int).ok_or_else(|| {
                EvalError::invalid_form(format!("{what}: :contents :size must be an integer"))
            })? as u64;
            let sha256 = entry
                .get("sha256")
                .and_then(ZData::as_str)
                .ok_or_else(|| {
                    EvalError::invalid_form(format!("{what}: :contents :sha256 must be a string"))
                })?
                .to_string();
            Ok::<ContentEntry, EvalError>(ContentEntry { path, size, sha256 })
        })
        .collect::<Result<Vec<_>, EvalError>>()?;
    let raw = |key: &str| -> Result<Option<ZData>, EvalError> {
        match map.get(key) {
            Some(value) => {
                if value.as_map().is_none() {
                    return Err(EvalError::invalid_form(format!(
                        "{what}: :{key} must be a keyword map"
                    )));
                }
                Ok(Some(value.clone()))
            }
            None => Ok(None),
        }
    };
    let external = match map.get("external") {
        Some(value) => Some(parse_external(value, what)?),
        None => None,
    };
    let hooks = match map.get("hooks") {
        Some(value) => Some(parse_hooks(value, what)?),
        None => None,
    };
    Ok(ZiogeManifest {
        kind,
        entry,
        runtime,
        features,
        target,
        snapshot_path,
        snapshot_sha256,
        snapshot_nodes,
        contents,
        external,
        hooks,
        provenance: raw("provenance")?,
    })
}

/// Emit the manifest text, deterministic and reader-parseable.
pub fn emit_manifest(manifest: &ZiogeManifest) -> String {
    let mut map: BTreeMap<String, ZData> = BTreeMap::new();
    map.insert("schema".into(), ZData::Int(MANIFEST_SCHEMA));
    map.insert("format".into(), ZData::Str(ZIOGE_FORMAT.into()));
    map.insert("format-version".into(), ZData::Int(ZIOGE_VERSION as i64));
    map.insert("kind".into(), ZData::Str(manifest.kind.as_str().into()));
    if let Some(entry) = &manifest.entry {
        map.insert("entry".into(), ZData::Str(entry.clone()));
    }
    map.insert("runtime".into(), ZData::Str(manifest.runtime.clone()));
    if !manifest.features.is_empty() {
        map.insert(
            "features".into(),
            ZData::Vec(manifest.features.iter().cloned().map(ZData::Str).collect()),
        );
    }
    if let Some(target) = &manifest.target {
        map.insert("target".into(), ZData::Str(target.clone()));
    }
    let mut snapshot = BTreeMap::new();
    snapshot.insert(
        "path".to_string(),
        ZData::Str(manifest.snapshot_path.clone()),
    );
    snapshot.insert(
        "sha256".to_string(),
        ZData::Str(manifest.snapshot_sha256.clone()),
    );
    snapshot.insert(
        "nodes".to_string(),
        ZData::Int(manifest.snapshot_nodes as i64),
    );
    map.insert("snapshot".into(), ZData::Map(snapshot));
    map.insert(
        "contents".into(),
        ZData::Vec(
            manifest
                .contents
                .iter()
                .map(|entry| {
                    let mut item = BTreeMap::new();
                    item.insert("path".to_string(), ZData::Str(entry.path.clone()));
                    item.insert("size".to_string(), ZData::Int(entry.size as i64));
                    item.insert("sha256".to_string(), ZData::Str(entry.sha256.clone()));
                    ZData::Map(item)
                })
                .collect(),
        ),
    );
    for (key, value) in [
        (
            "external",
            manifest
                .external
                .as_ref()
                .map(|entries| external_to_zdata(entries)),
        ),
        (
            "hooks",
            manifest.hooks.as_ref().map(|hooks| hooks_to_zdata(hooks)),
        ),
        ("provenance", manifest.provenance.clone()),
    ] {
        if let Some(value) = value {
            map.insert(key.to_string(), value);
        }
    }
    format!(
        ";; Generated by zio image save; do not edit.\n{}\n",
        emit_zdata(&ZData::Map(map), 0)
    )
}

/// Everything `save_zioge` needs beyond the roots themselves.
#[derive(Debug, Clone, Default)]
pub struct SaveSpec {
    pub kind: Option<ImageKind>,
    pub entry: Option<String>,
    pub features: Vec<String>,
    pub target: Option<String>,
    pub provenance: Option<ZData>,
    /// External-contract entries as already-shaped restricted data. The
    /// save side validates them once more through [`parse_external`]
    /// before they enter the manifest — a malformed contract never
    /// reaches a `.zioge` product.
    pub external: Vec<ZData>,
    /// Recovery hooks (P4): recorded as typed manifest `:hooks` entries.
    /// Each hook's source must ride in `extra_entries` under the same
    /// path with matching bytes; the save side verifies path rules, the
    /// depends graph and the digests.
    pub hooks: Vec<HookEntry>,
    /// Application resources (validated by name rules) and hook sources
    /// under `hooks/`. The snapshot and manifest are composed by this
    /// layer.
    pub extra_entries: Vec<ArchiveEntry>,
    /// ADR-080 `--strip-doc`: the artifact keeps the documentation
    /// slots but not their text, so a restored definition reports
    /// `:missing` (stripped) and never `:unknown`.
    pub strip_doc: bool,
}

/// Save named roots plus every registered module environment into a
/// `.zioge` container (ADR-045). Same-input determinism: the graph
/// encoding and manifest emit are deterministic, the container writes a
/// fixed timestamp, and provenance comes only from the spec.
pub fn save_zioge(
    ctx: &zio_core::context::EvalContext,
    roots: &[(String, Value)],
    limits: &ImageLimits,
    spec: &SaveSpec,
) -> Result<Vec<u8>, EvalError> {
    let what = "zio image save";
    let kind = spec.kind.unwrap_or(ImageKind::Env);
    match (kind, &spec.entry) {
        (ImageKind::App, Some(name)) if !name.is_empty() => {}
        (ImageKind::App, _) => {
            return Err(EvalError::invalid_form(format!(
                "{what}: kind \"app\" requires a non-empty entry"
            )));
        }
        (ImageKind::Env, Some(_)) => {
            return Err(EvalError::invalid_form(format!(
                "{what}: kind \"env\" must not declare an entry"
            )));
        }
        (ImageKind::Env, None) => {}
    }

    let graph = save::save_named_image_with(ctx, roots, limits, spec.strip_doc)?;
    let external = parse_external(&ZData::Vec(spec.external.clone()), what)?;
    // Hook declarations are validated here, not just at parse time: a
    // malformed depends graph never reaches a `.zioge` product.
    validate_hook_entries(&spec.hooks, what)?;
    let snapshot_bytes = graph.canonical()?.into_bytes();
    let snapshot_sha = zio_core::archive::sha256_hex(&snapshot_bytes);

    let mut contents = Vec::new();
    contents.push(ContentEntry {
        path: SNAPSHOT_ENTRY.to_string(),
        size: snapshot_bytes.len() as u64,
        sha256: snapshot_sha.clone(),
    });
    // Declared hook paths are the only extras allowed under the reserved
    // prefixes: they live in the hooks/ region the layout reserves for
    // them, and their digests must match the manifest entries exactly.
    let hook_paths: Vec<&str> = spec.hooks.iter().map(|hook| hook.path.as_str()).collect();
    for entry in &spec.extra_entries {
        if !hook_paths.contains(&entry.name.as_str()) {
            validate_entry_name(&entry.name, what)?;
        }
        let digest = zio_core::archive::sha256_hex(&entry.bytes);
        contents.push(ContentEntry {
            path: entry.name.clone(),
            size: entry.bytes.len() as u64,
            sha256: digest,
        });
    }
    for hook in &spec.hooks {
        let entry = spec
            .extra_entries
            .iter()
            .find(|entry| entry.name == hook.path)
            .ok_or_else(|| {
                EvalError::invalid_form(format!(
                    "{what}: hook {:?} has no container entry carrying its source",
                    hook.path
                ))
            })?;
        let digest = zio_core::archive::sha256_hex(&entry.bytes);
        if digest != hook.sha256 {
            return Err(EvalError::invalid_form(format!(
                "{what}: hook {:?} digest mismatch (declared {}, source {digest})",
                hook.path, hook.sha256
            )));
        }
    }

    let manifest = ZiogeManifest {
        kind,
        entry: spec.entry.clone(),
        runtime: env!("CARGO_PKG_VERSION").to_string(),
        features: spec.features.clone(),
        target: spec.target.clone(),
        snapshot_path: SNAPSHOT_ENTRY.to_string(),
        snapshot_sha256: snapshot_sha,
        snapshot_nodes: graph.nodes.len() as u64,
        contents,
        external: if external.is_empty() {
            None
        } else {
            Some(external)
        },
        hooks: if spec.hooks.is_empty() {
            None
        } else {
            Some(spec.hooks.clone())
        },
        provenance: spec.provenance.clone(),
    };
    let manifest_text = emit_manifest(&manifest);

    let mut entries = Vec::with_capacity(2 + spec.extra_entries.len());
    entries.push(ArchiveEntry::new(MANIFEST_NAME, manifest_text));
    entries.push(ArchiveEntry::new(SNAPSHOT_ENTRY, snapshot_bytes));
    for entry in &spec.extra_entries {
        // Name rules were checked for the contents table above (hook
        // sources excepted — they own the hooks/ region); reject NFC
        // collisions between extras and the reserved entries here.
        if !hook_paths.contains(&entry.name.as_str()) {
            validate_entry_name(&entry.name, what)?;
        }
        entries.push(entry.clone());
    }
    write_archive(&entries, what)
}

/// An opened product: validated container, checked digests, parsed
/// manifest and graph. Restore happens on the graph through the ordinary
/// [`zio_core::image::restore::restore_image`] path.
#[derive(Debug)]
pub struct ZiogeProduct {
    pub manifest: ZiogeManifest,
    pub graph: wire::Image,
    pub archive: ArchiveReader,
}

/// Open and fully validate a `.zioge` container: archive budgets, manifest
/// field contract, runtime and target compatibility, per-entry digests,
/// graph structure. Nothing executes. Runner *features* are the host's
/// declaration — engine families are cfg facts of the host crate,
/// invisible here — so a door that knows them opens through
/// [`open_zioge_with_runner`].
pub fn open_zioge(
    bytes: Vec<u8>,
    limits: &ImageLimits,
    what: &str,
) -> Result<ZiogeProduct, EvalError> {
    let mut reader = ArchiveReader::open_with_limits(
        bytes,
        ArchiveLimits {
            max_entry_bytes: limits.max_bytes as u64,
            ..ArchiveLimits::default()
        },
        what,
    )?;
    let manifest_bytes = reader.read(MANIFEST_NAME, what)?;
    let manifest_text = String::from_utf8(manifest_bytes)
        .map_err(|_| EvalError::invalid_form(format!("{what}: manifest is not valid UTF-8")))?;
    let manifest = parse_manifest(&manifest_text, what)?;
    if !runtime_compatible(&manifest.runtime) {
        return Err(EvalError::invalid_form(format!(
            "{what}: runtime compatibility mismatch: image requires {}, this is {}",
            manifest.runtime,
            env!("CARGO_PKG_VERSION")
        )));
    }
    // Host ABI gate (zioge.org: a runtime version match never vouches for
    // the platform): a declared target must be this runner's triple.
    check_runner_target(manifest.target.as_deref(), &current_target_triple(), what)?;
    // Every listed entry must exist with its declared size and digest.
    // The manifest lists everything except itself, so a swapped payload
    // cannot hide outside the digested set.
    for entry in &manifest.contents {
        let bytes = reader.read(&entry.path, what)?;
        if bytes.len() as u64 != entry.size {
            return Err(EvalError::invalid_form(format!(
                "{what}: entry {:?} size {} does not match manifest {}",
                entry.path,
                bytes.len(),
                entry.size
            )));
        }
        let digest = zio_core::archive::sha256_hex(&bytes);
        if digest != entry.sha256 {
            return Err(EvalError::invalid_form(format!(
                "{what}: entry {:?} digest mismatch (manifest {}, actual {digest})",
                entry.path, entry.sha256
            )));
        }
    }
    let snapshot_entry = manifest
        .contents
        .iter()
        .find(|entry| entry.path == manifest.snapshot_path)
        .ok_or_else(|| {
            EvalError::invalid_form(format!(
                "{what}: manifest contents do not list the snapshot {:?}",
                manifest.snapshot_path
            ))
        })?;
    if snapshot_entry.sha256 != manifest.snapshot_sha256 {
        return Err(EvalError::invalid_form(format!(
            "{what}: snapshot digest disagrees between :snapshot and :contents"
        )));
    }
    let snapshot_bytes = reader.read(&manifest.snapshot_path, what)?;
    let graph: wire::Image = serde_json::from_slice(&snapshot_bytes)
        .map_err(|error| EvalError::invalid_form(format!("{what}: malformed snapshot: {error}")))?;
    graph.validate(limits)?;
    if graph.header.runtime != manifest.runtime {
        return Err(EvalError::invalid_form(format!(
            "{what}: graph runtime {:?} disagrees with manifest {:?}",
            graph.header.runtime, manifest.runtime
        )));
    }
    Ok(ZiogeProduct {
        manifest,
        graph,
        archive: reader,
    })
}

/// [`open_zioge`] plus the feature gate: every `:features` entry the
/// manifest requires must be in `runner_features`, the features the
/// opening host can vouch for ([`check_runner_features`]).
pub fn open_zioge_with_runner(
    bytes: Vec<u8>,
    limits: &ImageLimits,
    what: &str,
    runner_features: &[&str],
) -> Result<ZiogeProduct, EvalError> {
    let product = open_zioge(bytes, limits, what)?;
    check_runner_features(&product.manifest.features, runner_features, what)?;
    Ok(product)
}

/// Baseline features every zioge-capable native runner provides; host
/// binaries (e.g. `zio-lang`) extend this list with their optional
/// Cargo features (`jit`, `js-engine`, `host-platform`, `py-bridge`).
pub fn current_runner_features() -> Vec<&'static str> {
    vec!["core", "archive"]
}

/// The runner's target triple in the registry's naming convention (`zio
/// pkg` per-target archives): `<arch>-apple-darwin`,
/// `<arch>-unknown-linux-gnu`, `<arch>-unknown-<os>`.
pub fn current_target_triple() -> String {
    let arch = std::env::consts::ARCH;
    match std::env::consts::OS {
        "macos" => format!("{arch}-apple-darwin"),
        "linux" => format!("{arch}-unknown-linux-gnu"),
        other => format!("{arch}-unknown-{other}"),
    }
}

/// Feature gate (zioge.org 清单字段：所需特性；宿主如实报告缺失): every
/// feature the manifest requires must be one the runner declared; the
/// first missing one is a typed rejection naming it and the runner's set.
pub fn check_runner_features(
    required: &[String],
    runner_features: &[&str],
    what: &str,
) -> Result<(), EvalError> {
    for feature in required {
        if !runner_features.contains(&feature.as_str()) {
            return Err(EvalError::invalid_form(format!(
                "{what}: missing runner feature: image requires {feature:?}, this runner has [{}]",
                runner_features.join(", ")
            )));
        }
    }
    Ok(())
}

/// Target gate (zioge.org: 含平台资源时必填，缺省为通用逻辑载荷): a
/// manifest `:target` must equal the runner's triple; the rejection names
/// both. No `:target` declares a universal payload and always passes.
pub fn check_runner_target(
    target: Option<&str>,
    runner_target: &str,
    what: &str,
) -> Result<(), EvalError> {
    match target {
        Some(required) if required != runner_target => Err(EvalError::invalid_form(format!(
            "{what}: target mismatch: image requires {required:?}, this runner is {runner_target:?}"
        ))),
        _ => Ok(()),
    }
}

/// Runtime compatibility rule (ADR-045 决定 5): same major and minor are
/// compatible; anything else — including non-semver strings — requires an
/// exact match. The legacy exact-equality check is replaced by this rule
/// on both the zioge and legacy restore paths.
pub fn runtime_compatible(image_runtime: &str) -> bool {
    let current = env!("CARGO_PKG_VERSION");
    if image_runtime == current {
        return true;
    }
    let prefix = |version: &str| -> Option<(u32, u32)> {
        let mut parts = version.split('.');
        let major = parts.next()?.parse::<u32>().ok()?;
        let minor = parts.next()?.parse::<u32>().ok()?;
        Some((major, minor))
    };
    match (prefix(image_runtime), prefix(current)) {
        (Some(image), Some((major, minor))) => image == (major, minor),
        _ => false,
    }
}

/// Wrap an already-encoded graph into a zioge container without a live
/// context — the host-side assembly path (P4 接口增补，向后兼容)：hosts
/// that hold a parsed graph (harness fixtures, migration tools) compose
/// the manifest around it through the same chain `convert_legacy` uses,
/// and the product is re-opened before returning so a container that
/// would not open is refused here.
pub fn container_from_graph(
    image: &wire::Image,
    limits: &ImageLimits,
    what: &str,
) -> Result<Vec<u8>, EvalError> {
    image.validate(limits)?;
    let snapshot_bytes = image.canonical()?.into_bytes();
    let snapshot_sha = zio_core::archive::sha256_hex(&snapshot_bytes);
    let manifest = ZiogeManifest {
        kind: ImageKind::Env,
        entry: None,
        runtime: image.header.runtime.clone(),
        features: Vec::new(),
        target: None,
        snapshot_path: SNAPSHOT_ENTRY.to_string(),
        snapshot_sha256: snapshot_sha.clone(),
        snapshot_nodes: image.nodes.len() as u64,
        contents: vec![ContentEntry {
            path: SNAPSHOT_ENTRY.to_string(),
            size: snapshot_bytes.len() as u64,
            sha256: snapshot_sha,
        }],
        external: None,
        hooks: None,
        provenance: None,
    };
    let entries = [
        ArchiveEntry::new(MANIFEST_NAME, emit_manifest(&manifest)),
        ArchiveEntry::new(SNAPSHOT_ENTRY, snapshot_bytes),
    ];
    let bytes = write_archive(&entries, what)?;
    let product = open_zioge(bytes.clone(), limits, what)?;
    if &product.graph != image {
        return Err(EvalError::invalid_form(format!(
            "{what}: wrapped graph does not round-trip; refusing"
        )));
    }
    Ok(bytes)
}

/// One-time explicit conversion from a legacy `zio-image` container to the
/// zioge container (ADR-045 决定 7). The graph is validated in isolation —
/// this parses and repacks, it never evaluates, initializes or grants
/// anything — and the product is re-opened before returning so a conversion
/// that would not restore is refused here.
///
/// The legacy *container* is the bare JSON text; the graph inside it
/// carries its own semantic version. The container is legacy, the graph is
/// not: this runtime writes the current graph version into the container,
/// and the boundary reads exactly that version. A pre-switch graph is
/// refused here too — repacking one would reinterpret old semantics under
/// the current reader, so it must be re-exported by the release that wrote
/// it. The graph body travels byte-identically: the conversion never
/// rewrites a version, it only changes the wrapping.
pub fn convert_legacy(text: &str, limits: &ImageLimits, what: &str) -> Result<Vec<u8>, EvalError> {
    let graph = wire::Image::parse_with_limits(text, limits).map_err(|error| {
        EvalError::invalid_form(format!(
            "{what}: not a legacy zio-image graph this runtime converts: {error}"
        ))
    })?;
    let snapshot_bytes = graph.canonical()?.into_bytes();
    let snapshot_sha = zio_core::archive::sha256_hex(&snapshot_bytes);
    let manifest = ZiogeManifest {
        kind: ImageKind::Env,
        entry: None,
        runtime: graph.header.runtime.clone(),
        features: Vec::new(),
        target: None,
        snapshot_path: SNAPSHOT_ENTRY.to_string(),
        snapshot_sha256: snapshot_sha.clone(),
        snapshot_nodes: graph.nodes.len() as u64,
        contents: vec![ContentEntry {
            path: SNAPSHOT_ENTRY.to_string(),
            size: snapshot_bytes.len() as u64,
            sha256: snapshot_sha,
        }],
        external: None,
        hooks: None,
        provenance: None,
    };
    let entries = [
        ArchiveEntry::new(MANIFEST_NAME, emit_manifest(&manifest)),
        ArchiveEntry::new(SNAPSHOT_ENTRY, snapshot_bytes),
    ];
    let bytes = write_archive(&entries, what)?;
    // Self-check: a conversion that would not open is refused here, in
    // the same isolated pass.
    let product = open_zioge(bytes.clone(), limits, what)?;
    if product.graph != graph {
        return Err(EvalError::invalid_form(format!(
            "{what}: converted graph does not round-trip; refusing"
        )));
    }
    Ok(bytes)
}

#[cfg(test)]
mod freeze_gate_tests {
    use super::*;

    #[test]
    fn zioge_v1_format_version_and_runtime_compatibility_freeze_gate() {
        assert_eq!(
            ZIOGE_VERSION, 1,
            "zioge container format version is frozen at 1"
        );

        let current = env!("CARGO_PKG_VERSION");
        assert!(
            runtime_compatible(current),
            "current runtime version {current} must be compatible with itself"
        );
        // Same major.minor with a different patch is compatible (ADR-045 D5).
        let mut parts = current.split('.');
        let major: u32 = parts.next().unwrap().parse().unwrap();
        let minor: u32 = parts.next().unwrap().parse().unwrap();
        assert!(runtime_compatible(&format!("{major}.{minor}.999")));
        // Different minor or major is refused.
        assert!(!runtime_compatible(&format!("{major}.{}.0", minor + 1)));
        assert!(!runtime_compatible(&format!("{}.{minor}.0", major + 1)));
        assert!(!runtime_compatible("not-a-semver"));

        // Manifest format-version gate rejects anything other than ZIOGE_VERSION.
        for bad_ver in [0i64, 2i64] {
            let text = format!("{{:schema 1 :format \"zioge\" :format-version {bad_ver}}}");
            let err = parse_manifest(&text, "freeze-test").unwrap_err();
            assert!(
                err.to_string().contains("unsupported format version"),
                "expected unsupported format version error for {bad_ver}, got: {err}"
            );
        }
    }
}

#[cfg(test)]
mod runner_gate_tests {
    use super::*;

    #[test]
    fn a_missing_feature_is_a_named_rejection() {
        assert!(check_runner_features(&["core".into()], &["core", "archive"], "t").is_ok());
        let error =
            check_runner_features(&["core".into(), "jit".into()], &["core", "archive"], "t")
                .unwrap_err()
                .to_string();
        assert!(
            error.contains("missing runner feature") && error.contains("\"jit\""),
            "{error}"
        );
    }

    #[test]
    fn a_foreign_target_is_a_named_rejection() {
        let current = current_target_triple();
        assert!(check_runner_target(None, &current, "t").is_ok());
        assert!(check_runner_target(Some(&current), &current, "t").is_ok());
        let error = check_runner_target(Some("sparc-unknown-unknown"), &current, "t")
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("target mismatch")
                && error.contains("sparc-unknown-unknown")
                && error.contains(&current),
            "{error}"
        );
    }

    #[test]
    fn the_runner_triple_follows_the_registry_convention() {
        let triple = current_target_triple();
        assert!(triple.starts_with(std::env::consts::ARCH), "{triple}");
        if std::env::consts::OS == "linux" {
            assert_eq!(
                triple,
                format!("{}-unknown-linux-gnu", std::env::consts::ARCH)
            );
        }
    }
}
