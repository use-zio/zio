//! zioge container layer (ADR-045): a validated ZIP container whose
//! manifest is restricted Zio data and whose snapshot is the existing
//! logical object graph. The graph codec is unchanged (`zio-image` v1
//! wire encoding); zioge is the product identity around it — format id,
//! kind (env/app), runtime/features/target compatibility, per-entry
//! digests and the deterministic build contract.
//!
//! Parsing never evaluates: the manifest goes through the same reader
//! rules as zio.pkg and only the restricted data shapes survive.

use std::collections::BTreeMap;

use super::{save, wire, ImageLimits};
use crate::archive::{
    validate_entry_name, write_archive, ArchiveEntry, ArchiveReader, ArchiveLimits,
};
use crate::error::EvalError;
use crate::reader;
use crate::sexp::Sexp;
use crate::value::Value;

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
/// strictness zio.pkg keeps (no lists, symbols, floats or nil).
#[derive(Debug, Clone, PartialEq)]
pub enum ZData {
    Bool(bool),
    Int(i64),
    Str(String),
    Vec(Vec<ZData>),
    Map(BTreeMap<String, ZData>),
}

impl ZData {
    fn as_str(&self) -> Option<&str> {
        match self {
            ZData::Str(s) => Some(s),
            _ => None,
        }
    }

    fn as_int(&self) -> Option<i64> {
        match self {
            ZData::Int(i) => Some(*i),
            _ => None,
        }
    }

    fn as_vec(&self) -> Option<&[ZData]> {
        match self {
            ZData::Vec(items) => Some(items),
            _ => None,
        }
    }

    fn as_map(&self) -> Option<&BTreeMap<String, ZData>> {
        match self {
            ZData::Map(map) => Some(map),
            _ => None,
        }
    }
}

fn sexp_to_zdata(sexp: &Sexp, what: &str) -> Result<ZData, EvalError> {
    let fail = |reason: String| {
        Err(EvalError::invalid_form(format!("{what}: {reason}")))
    };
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
                        return fail(format!(
                            "manifest key {other:?} is not a keyword or string"
                        ));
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
    if name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') && !name.is_empty() {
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
                .map(|(key, value)| {
                    (emit_key(key), emit_zdata(value, indent + 2 + key.len() + 1))
                })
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

/// The typed manifest view. `external`, `hooks` and `provenance` ride as
/// validated restricted data — their per-kind shapes are frozen by the
/// external-contract (P3) and lifecycle (P4) work packages, and this layer
/// refuses to guess them.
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
    pub external: Option<ZData>,
    pub hooks: Option<ZData>,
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
    let forms = reader::read_program(text)
        .map_err(|error| EvalError::invalid_form(format!("{what} is not valid zio data: {error}")))?;
    if forms.len() != 1 {
        return Err(EvalError::invalid_form(format!(
            "{what}: expected exactly one data literal, found {}",
            forms.len()
        )));
    }
    let data = sexp_to_zdata(&forms[0], what)?;
    let map = data
        .as_map()
        .ok_or_else(|| EvalError::invalid_form(format!("{what}: manifest must be a keyword map")))?;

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
    let version = map.get("format-version").and_then(ZData::as_int).ok_or_else(|| {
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
                item.as_str()
                    .map(str::to_string)
                    .ok_or_else(|| {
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
                .ok_or_else(|| EvalError::invalid_form(format!("{what}: :target must be a string")))?
                .to_string(),
        ),
        None => None,
    };
    let snapshot = map
        .get("snapshot")
        .and_then(ZData::as_map)
        .ok_or_else(|| EvalError::invalid_form(format!("{what}: :snapshot must be a keyword map")))?;
    let snapshot_path = snapshot
        .get("path")
        .and_then(ZData::as_str)
        .ok_or_else(|| EvalError::invalid_form(format!("{what}: :snapshot :path must be a string")))?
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
        .ok_or_else(|| EvalError::invalid_form(format!("{what}: :snapshot :nodes must be an integer")))? as u64;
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
            let size = entry
                .get("size")
                .and_then(ZData::as_int)
                .ok_or_else(|| {
                    EvalError::invalid_form(format!("{what}: :contents :size must be an integer"))
                })? as u64;
            let sha256 = entry
                .get("sha256")
                .and_then(ZData::as_str)
                .ok_or_else(|| {
                    EvalError::invalid_form(format!("{what}: :contents :sha256 must be a string"))
                })?
                .to_string();
            Ok::<ContentEntry, EvalError>(ContentEntry {
                path,
                size,
                sha256,
            })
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
        external: raw("external")?,
        hooks: raw("hooks")?,
        provenance: raw("provenance")?,
    })
}

/// Emit the manifest text, deterministic and reader-parseable.
pub fn emit_manifest(manifest: &ZiogeManifest) -> String {
    let mut map: BTreeMap<String, ZData> = BTreeMap::new();
    map.insert("schema".into(), ZData::Int(MANIFEST_SCHEMA));
    map.insert("format".into(), ZData::Str(ZIOGE_FORMAT.into()));
    map.insert(
        "format-version".into(),
        ZData::Int(ZIOGE_VERSION as i64),
    );
    map.insert("kind".into(), ZData::Str(manifest.kind.as_str().into()));
    if let Some(entry) = &manifest.entry {
        map.insert("entry".into(), ZData::Str(entry.clone()));
    }
    map.insert("runtime".into(), ZData::Str(manifest.runtime.clone()));
    if !manifest.features.is_empty() {
        map.insert(
            "features".into(),
            ZData::Vec(
                manifest
                    .features
                    .iter()
                    .cloned()
                    .map(ZData::Str)
                    .collect(),
            ),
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
    snapshot.insert("nodes".to_string(), ZData::Int(manifest.snapshot_nodes as i64));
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
        ("external", &manifest.external),
        ("hooks", &manifest.hooks),
        ("provenance", &manifest.provenance),
    ] {
        if let Some(value) = value {
            map.insert(key.to_string(), value.clone());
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
    /// Application resources and hooks (validated by name rules). The
    /// snapshot and manifest are composed by this layer.
    pub extra_entries: Vec<ArchiveEntry>,
}

/// Save named roots plus every registered module environment into a
/// `.zioge` container (ADR-045). Same-input determinism: the graph
/// encoding and manifest emit are deterministic, the container writes a
/// fixed timestamp, and provenance comes only from the spec.
pub fn save_zioge(
    ctx: &crate::context::EvalContext,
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

    let graph = save::save_named_image(ctx, roots, limits)?;
    let snapshot_bytes = graph.canonical()?.into_bytes();
    let snapshot_sha = crate::archive::sha256_hex(&snapshot_bytes);

    let mut contents = Vec::new();
    contents.push(ContentEntry {
        path: SNAPSHOT_ENTRY.to_string(),
        size: snapshot_bytes.len() as u64,
        sha256: snapshot_sha.clone(),
    });
    for entry in &spec.extra_entries {
        validate_entry_name(&entry.name, what)?;
        contents.push(ContentEntry {
            path: entry.name.clone(),
            size: entry.bytes.len() as u64,
            sha256: crate::archive::sha256_hex(&entry.bytes),
        });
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
        external: None,
        hooks: None,
        provenance: spec.provenance.clone(),
    };
    let manifest_text = emit_manifest(&manifest);

    let mut entries = Vec::with_capacity(2 + spec.extra_entries.len());
    entries.push(ArchiveEntry::new(MANIFEST_NAME, manifest_text));
    entries.push(ArchiveEntry::new(SNAPSHOT_ENTRY, snapshot_bytes));
    for entry in &spec.extra_entries {
        // Name rules were checked for the contents table above; reject
        // NFC collisions between extras and the reserved entries here.
        validate_entry_name(&entry.name, what)?;
        entries.push(entry.clone());
    }
    write_archive(&entries, what)
}

/// An opened product: validated container, checked digests, parsed
/// manifest and graph. Restore happens on the graph through the ordinary
/// [`super::restore::restore_image`] path.
#[derive(Debug)]
pub struct ZiogeProduct {
    pub manifest: ZiogeManifest,
    pub graph: wire::Image,
    pub archive: ArchiveReader,
}

/// Open and fully validate a `.zioge` container: archive budgets, manifest
/// field contract, per-entry digests, graph structure, runtime
/// compatibility. Nothing executes.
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
    let manifest_text = String::from_utf8(manifest_bytes).map_err(|_| {
        EvalError::invalid_form(format!("{what}: manifest is not valid UTF-8"))
    })?;
    let manifest = parse_manifest(&manifest_text, what)?;
    if !runtime_compatible(&manifest.runtime) {
        return Err(EvalError::invalid_form(format!(
            "{what}: runtime compatibility mismatch: image requires {}, this is {}",
            manifest.runtime,
            env!("CARGO_PKG_VERSION")
        )));
    }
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
        let digest = crate::archive::sha256_hex(&bytes);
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

/// One-time explicit conversion from a legacy `zio-image` v1 text to the
/// zioge container (ADR-045 决定 7). The legacy graph is validated in
/// isolation — this parses and repacks, it never evaluates, initializes
/// or grants anything — and the product is re-opened before returning so
/// a conversion that would not restore is refused here.
pub fn convert_legacy(
    text: &str,
    limits: &ImageLimits,
    what: &str,
) -> Result<Vec<u8>, EvalError> {
    let graph = wire::Image::parse(text).map_err(|error| {
        EvalError::invalid_form(format!("{what}: not a legacy zio-image v1 graph: {error}"))
    })?;
    let snapshot_bytes = graph.canonical()?.into_bytes();
    let snapshot_sha = crate::archive::sha256_hex(&snapshot_bytes);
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
