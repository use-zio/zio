//! Bundle payload format shared by every execution surface: the native
//! app footer and the browser's embedded payload carry the same JSON
//! record. Only code travels — source text, portable module JSON, image
//! JSON. Files the program reaches live inside the payload; nothing
//! outside the bundle is reachable, and no authority is stored.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};

use crate::bootstrap::{ModuleRoots, language_context_with_io};
use crate::context::EvalContext;
use crate::env::Env;
use crate::error::EvalError;
use crate::gc::Gc;
use crate::io::{EntryKind, EntryMeta, HostStream, IoHost, OpenMode};
use crate::module::{Module, ModuleTable};
use crate::span::SourceMap;

pub const MAGIC: &[u8; 8] = b"ZIOBNDL1";
/// The binary footer layout version: magic, version, payload bounds,
/// checksum. The footer framing is unchanged by the ADR-096/097/098 switch;
/// the payload carries its own format version ([`BUNDLE_VERSION`]).
pub const FOOTER_VERSION: u32 = 1;
/// magic(8) + version(4) + payload_len(8) + payload_offset(8) + checksum(8)
pub const FOOTER_LEN: usize = 36;
/// The payload format identifier.
pub const BUNDLE_FORMAT: &str = "zio-bundle";
/// The bundle payload format version — the artifact-format axis, independent
/// of the product version. Version 2 marks the post-switch payload: its
/// source text and compiled module entries were produced under the new
/// reader, so a version 1 payload is refused with the rebuild instruction and
/// never run under the new semantics.
pub const BUNDLE_VERSION: u32 = 2;

/// What the bundle runs: top-level source, a portable module, or a
/// restored image entered explicitly. The image entry carries a zioge
/// container (ADR-045 决定 4): the bytes ride base64 in the JSON payload,
/// and restore goes through the same `open_zioge` chain as the CLI. A
/// payload still carrying the old `json` image graph is a typed refusal
/// pointing at the rebuild path — the old name keeps no runtime track.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum EntrySpec {
    Source {
        name: String,
        text: String,
    },
    Module {
        name: String,
        json: String,
    },
    Image {
        name: String,
        /// The zioge container bytes, base64.
        zioge: String,
        /// Legacy `json` graph payloads are refused, never run: the
        /// field is read only to name the migration in the error.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        json: Option<String>,
        entry: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Bundle {
    pub format: String,
    /// The payload format version ([`BUNDLE_VERSION`]), independent of the
    /// product version.
    pub version: u32,
    pub entry: EntrySpec,
    /// Declared modules, name -> source text.
    pub modules: BTreeMap<String, String>,
    /// Provenance of the build that produced this payload (version, source
    /// ref, build time). Optional so a payload written before the stamp
    /// existed still decodes — an older artifact is not a corrupt one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build: Option<crate::build::BuildInfo>,
}

impl Bundle {
    pub fn encode(&self) -> Result<String, EvalError> {
        serde_json::to_string(self)
            .map_err(|error| EvalError::custom(format!("bundle encode: {error}")))
    }

    pub fn decode(payload: &str) -> Result<Self, EvalError> {
        let bundle: Bundle = serde_json::from_str(payload)
            .map_err(|error| EvalError::custom(format!("bundle decode: {error}")))?;
        if bundle.format != BUNDLE_FORMAT || bundle.version != BUNDLE_VERSION {
            return Err(EvalError::custom(
                if bundle.format == BUNDLE_FORMAT && bundle.version < BUNDLE_VERSION {
                    format!(
                        "bundle payload format version {} predates the v0.1 syntax switch \
                     (ADR-096/097/098); this runtime reads version {BUNDLE_VERSION} only — \
                     rebuild the application with this toolchain",
                        bundle.version
                    )
                } else {
                    format!(
                        "bundle {:?} v{} is not supported (this runtime reads {:?} v{BUNDLE_VERSION})",
                        bundle.format, bundle.version, BUNDLE_FORMAT
                    )
                },
            ));
        }
        Ok(bundle)
    }
}

pub fn fnv1a(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100_0000_01b3);
    }
    hash
}

/// runtime bytes + payload text, with a checksummed footer.
pub fn append_payload(runtime: &[u8], payload: &str) -> Vec<u8> {
    let mut out = runtime.to_vec();
    let offset = out.len() as u64;
    let bytes = payload.as_bytes();
    out.extend_from_slice(bytes);
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&FOOTER_VERSION.to_le_bytes());
    out.extend_from_slice(&(bytes.len() as u64).to_le_bytes());
    out.extend_from_slice(&offset.to_le_bytes());
    out.extend_from_slice(&fnv1a(bytes).to_le_bytes());
    out
}

/// The bundle payload of `exe`, or None when this is a plain runtime.
pub fn read_payload(exe: &[u8]) -> Result<Option<String>, EvalError> {
    if exe.len() < FOOTER_LEN || &exe[exe.len() - FOOTER_LEN..exe.len() - FOOTER_LEN + 8] != MAGIC {
        return Ok(None);
    }
    let tail = &exe[exe.len() - FOOTER_LEN..];
    let version = u32::from_le_bytes(tail[8..12].try_into().expect("4 bytes"));
    if version != FOOTER_VERSION {
        return Err(EvalError::custom(format!(
            "bundle footer version {version} is not supported (expected {FOOTER_VERSION})"
        )));
    }
    let len = u64::from_le_bytes(tail[12..20].try_into().expect("8 bytes"));
    let offset = u64::from_le_bytes(tail[20..28].try_into().expect("8 bytes"));
    let checksum = u64::from_le_bytes(tail[28..36].try_into().expect("8 bytes"));
    let limit = (exe.len() - FOOTER_LEN) as u64;
    if offset + len > limit {
        return Err(EvalError::custom(format!(
            "bundle payload is out of bounds: offset {offset} + length {len} exceeds {limit}"
        )));
    }
    let payload = &exe[offset as usize..(offset + len) as usize];
    if fnv1a(payload) != checksum {
        return Err(EvalError::custom(
            "bundle payload checksum mismatch: the file is corrupt",
        ));
    }
    String::from_utf8(payload.to_vec())
        .map(Some)
        .map_err(|error| EvalError::custom(format!("bundle payload is not UTF-8: {error}")))
}

/// The payload's declared modules as the one source a `require` inside
/// the bundle resolves from. The loader is closed: a name the payload
/// does not declare is a typed not-found even when `host_files` lets
/// the program's own file reads reach the host, so a granted path can
/// never add a module to a bundle. Each module is evaluated in its own
/// child env with its own scope and export collection — the same
/// identity and surface a file load gives it — never in the entry's
/// root env.
#[derive(Clone)]
struct BundleModules {
    /// Display name (`.`-joined segments) -> source text.
    sources: BTreeMap<String, String>,
    io: Arc<dyn IoHost>,
    source_map: Arc<SourceMap>,
    modules: Rc<RefCell<ModuleTable>>,
    compiler_env: Gc<Env>,
    /// ADR-087 D4.3/D6: the host's foreign-loader slot, shared with
    /// every module the bundle loads. A bundle that never arms it stays
    /// unarmed: a foreign require without a grant refuses by name.
    foreign_loader: crate::context::ForeignLoaderSlot,
}

impl BundleModules {
    fn loader(&self) -> Box<crate::context::ModuleLoader> {
        let modules = self.clone();
        Box::new(move |name, _source, parent_env| modules.load(name, parent_env))
    }

    /// Load one declared module under the file contract (ADR-098): the
    /// text must start with the unique literal module header, and that
    /// header must name the module it is loaded as. A headerless or
    /// misnamed payload is refused BEFORE its body runs. The header
    /// registers the module itself — this loader publishes nothing and
    /// keeps no synthetic record.
    fn load(&self, name: &[String], parent_env: &Gc<Env>) -> Result<Module, EvalError> {
        if let Some(module) = self.modules.borrow().find(name).cloned() {
            return Ok(module);
        }
        let display = name.join(".");
        // The declared module set is CLOSED: a name the payload does not
        // declare is a typed not-found, and no granted path adds one.
        let Some(text) = self.sources.get(&display) else {
            return Err(EvalError::custom(format!(
                "module not found: {display} (the bundle declares no such module)"
            )));
        };
        let label = format!("{display}.zio");
        let forms =
            crate::reader::reader::read_program(text).map_err(|error| error.into_eval(&label))?;
        let unit = crate::module::scan_source_unit(&forms)?;
        let Some(declaration) = unit.module else {
            return Err(EvalError::custom(format!(
                "{label}: not an importable module — a bundle module starts with the unique literal module header (ADR-098)"
            )));
        };
        if declaration.segments != name {
            return Err(EvalError::custom(format!(
                "{label}: module header declares {} but the bundle loads it as {} (ADR-098 路径即路径)",
                declaration.path, display
            )));
        }
        let path = std::path::PathBuf::from(&label);
        self.modules.borrow_mut().begin_loading(&path)?;
        let result = (|| {
            // Same visibility and identity as a file load: the module env
            // hangs under the prelude tier, never the requiring env.
            let module_env = Gc::new(Env::new(Some(prelude_root(parent_env.clone()))));
            let mut ctx = EvalContext::with_shared_modules_and_compiler(
                module_env,
                self.loader(),
                Arc::clone(&self.io),
                Arc::clone(&self.source_map),
                self.modules.clone(),
                Some(self.compiler_env.clone()),
            );
            ctx.module_file.set(true);
            // The load shares the host's foreign-loader slot: a header's
            // foreign require resolves where the host granted it, and an
            // unarmed slot refuses by name.
            ctx.foreign_loader = self.foreign_loader.clone();
            crate::bytecode::run_source(&ctx, &label, text)?;
            // The header registered the module; that record IS the
            // module. Keep the SourceId this load registered for the
            // payload text (frozen images / doc queries).
            let source_id = ctx.source_map.get_latest_id(&label);
            let mut table = self.modules.borrow_mut();
            let module = table.find_mut(&declaration.segments).ok_or_else(|| {
                EvalError::custom(format!(
                    "{label}: module {} did not register; its header must be the first form (ADR-098)",
                    declaration.path
                ))
            })?;
            if module.source.is_none() {
                module.source = source_id;
            }
            Ok(module.clone())
        })();
        self.modules.borrow_mut().end_loading(&path);
        result
    }
}

/// The prelude tier a bundle module env hangs under: the outermost env
/// of the requiring chain (ADR-098 决定 3), matching the file loader.
fn prelude_root(mut env: Gc<Env>) -> Gc<Env> {
    while let Some(parent) = env.parent() {
        env = parent;
    }
    env
}

/// Run a bundle payload against `io` as the whole authority the program
/// has. The bundle is hermetic: files live in the payload, and nothing
/// else is reachable.
pub fn run_payload(io: Arc<dyn IoHost>, payload: &str) -> Result<String, EvalError> {
    run_payload_with(io, payload, false)
}

/// Like [`run_payload`], but a path the payload does not contain falls
/// through to the host I/O. Only a host that itself refuses ungranted
/// paths may use this — the WASI runtime, where the caller named the
/// directories with `--grant`.
pub fn run_payload_with(
    io: Arc<dyn IoHost>,
    payload: &str,
    host_files: bool,
) -> Result<String, EvalError> {
    let bundle = Bundle::decode(payload)?;
    let host: Arc<dyn IoHost> = Arc::new(BundleIoHost {
        base: io,
        files: Mutex::new(bundle.modules.clone()),
        host_files,
    });
    let ctx = language_context_with_io(ModuleRoots::empty(), Arc::clone(&host))?;
    let sources = BundleModules {
        sources: bundle
            .modules
            .iter()
            .map(|(name, text)| {
                (
                    crate::module::module_path_segments(name).join("."),
                    text.clone(),
                )
            })
            .collect(),
        io: Arc::clone(&host),
        source_map: Arc::clone(&ctx.source_map),
        modules: ctx.modules.clone(),
        compiler_env: ctx.compiler_env.clone(),
        foreign_loader: ctx.foreign_loader.clone(),
    };
    *ctx.loader.borrow_mut() = Some(sources.loader());
    // Every declared module is loaded before the entry, so a broken
    // module refuses the run even when the entry never requires it.
    for name in bundle.modules.keys() {
        sources.load(&crate::module::module_path_segments(name), &ctx.env)?;
    }
    let value = match &bundle.entry {
        EntrySpec::Source { name, text } => crate::bytecode::run_source(&ctx, name, text)?,
        EntrySpec::Module { name, json } => {
            let module = crate::bytecode::deserialize_module(json)?;
            crate::bytecode::execute_module(&ctx, &module)
                .map_err(|error| EvalError::custom(format!("cannot execute {name}: {error}")))?
        }
        EntrySpec::Image {
            zioge, json, entry, ..
        } => {
            // The old name keeps only the conversion boundary: a payload
            // still carrying the legacy JSON graph is refused with the
            // rebuild guidance, never executed.
            if json.is_some() {
                return Err(EvalError::custom(
                    "bundle image entry is legacy zio-image; rebuild the application from \
                     a .zioge container (`zio image convert OLD -o NEW.zioge` first, then \
                     `zio build NEW.zioge ...`)",
                ));
            }
            let bytes = base64_decode(zioge).map_err(|error| {
                EvalError::custom(format!("bundle image entry is not valid base64: {error}"))
            })?;
            if !bytes.starts_with(b"PK\x03\x04") {
                return Err(EvalError::custom(
                    "bundle image entry is not a zioge container",
                ));
            }
            let product = crate::image::zioge::open_zioge(
                bytes,
                &crate::image::ImageLimits::default(),
                "bundle image entry",
            )
            .map_err(|error| EvalError::custom(format!("bundle image entry: {error}")))?;
            let roots = crate::image::restore::restore_image(
                &ctx,
                &product.graph,
                &crate::image::ImageLimits::default(),
            )?;
            for (index, root) in roots.iter().enumerate() {
                let key = product
                    .graph
                    .root_names
                    .get(index)
                    .cloned()
                    .unwrap_or_else(|| format!("root-{index}"));
                ctx.env.set(key, root.clone());
            }
            crate::bytecode::run_source(&ctx, "bundle-entry", entry)?
        }
    };
    // ADR-050 §7: the top-level exit display comes from the real return
    // protocol — the register still holding >1 values renders "v1; v2".
    Ok(crate::mvalues::exit_display(&value))
}

/// Files live inside the bundle; `host_files` lets an unclaimed path
/// reach a host that enforces its own grants.
pub struct BundleIoHost {
    base: Arc<dyn IoHost>,
    files: Mutex<BTreeMap<String, String>>,
    host_files: bool,
}

impl BundleIoHost {
    fn read(&self, path: &str) -> Result<String, EvalError> {
        if let Some(text) = self
            .files
            .lock()
            .map_err(|_| EvalError::custom("bundle file map is poisoned"))?
            .get(path)
            .cloned()
        {
            return Ok(text);
        }
        if self.host_files {
            return self.base.read_file(path);
        }
        Err(EvalError::custom(format!("{path} is not in the bundle")))
    }

    fn payload(&self, path: &str) -> Result<Option<String>, EvalError> {
        Ok(self
            .files
            .lock()
            .map_err(|_| EvalError::custom("bundle file map is poisoned"))?
            .get(path)
            .cloned())
    }
}

impl IoHost for BundleIoHost {
    fn print(&self, msg: &str) -> Result<(), EvalError> {
        self.base.print(msg)
    }

    fn println(&self, msg: &str) -> Result<(), EvalError> {
        self.base.println(msg)
    }

    fn read_line(&self) -> Result<String, EvalError> {
        self.base.read_line()
    }

    fn read_stdin_bytes(&self, n: usize) -> Result<String, EvalError> {
        self.base.read_stdin_bytes(n)
    }

    fn current_dir(&self) -> Result<String, EvalError> {
        self.base.current_dir()
    }

    fn read_file(&self, path: &str) -> Result<String, EvalError> {
        self.read(path)
    }

    fn write_file(&self, path: &str, data: &str) -> Result<(), EvalError> {
        if self
            .files
            .lock()
            .map_err(|_| EvalError::custom("bundle file map is poisoned"))?
            .contains_key(path)
            || !self.host_files
        {
            self.files
                .lock()
                .map_err(|_| EvalError::custom("bundle file map is poisoned"))?
                .insert(path.to_string(), data.to_string());
            return Ok(());
        }
        self.base.write_file(path, data)
    }

    fn file_exists(&self, path: &str) -> Result<bool, EvalError> {
        if self
            .files
            .lock()
            .map_err(|_| EvalError::custom("bundle file map is poisoned"))?
            .contains_key(path)
        {
            return Ok(true);
        }
        if self.host_files {
            return self.base.file_exists(path);
        }
        Ok(false)
    }

    fn canonicalize_path(&self, path: &str) -> Result<String, EvalError> {
        self.read(path)?;
        Ok(path.to_string())
    }

    fn is_directory(&self, path: &str) -> Result<bool, EvalError> {
        Ok(path == "." || path.is_empty())
    }

    /// Streams address host grants only: a payload-private name stays
    /// in the bundle's text map and never falls through to the host, so
    /// a grant cannot be widened by naming a bundled module.
    fn open_file(&self, path: &str, mode: OpenMode) -> Result<Arc<dyn HostStream>, EvalError> {
        if self
            .files
            .lock()
            .map_err(|_| EvalError::custom("bundle file map is poisoned"))?
            .contains_key(path)
        {
            return Err(EvalError::custom(format!(
                "invalid-input: {path} is payload-private; file streams address host grants only"
            )));
        }
        if self.host_files {
            return self.base.open_file(path, mode);
        }
        Err(EvalError::custom(format!("{path} is not in the bundle")))
    }

    fn read_file_bytes(&self, path: &str) -> Result<Vec<u8>, EvalError> {
        if let Some(text) = self
            .files
            .lock()
            .map_err(|_| EvalError::custom("bundle file map is poisoned"))?
            .get(path)
            .cloned()
        {
            return Ok(text.into_bytes());
        }
        if self.host_files {
            return self.base.read_file_bytes(path);
        }
        Err(EvalError::custom(format!("{path} is not in the bundle")))
    }

    fn write_file_bytes(&self, path: &str, data: &[u8]) -> Result<(), EvalError> {
        let mut files = self
            .files
            .lock()
            .map_err(|_| EvalError::custom("bundle file map is poisoned"))?;
        if files.contains_key(path) || !self.host_files {
            let text =
                String::from_utf8(data.to_vec()).map_err(|_| EvalError::encoding_error(path))?;
            files.insert(path.to_string(), text);
            return Ok(());
        }
        drop(files);
        self.base.write_file_bytes(path, data)
    }

    // The FS face follows the same rule as the text reads: a
    // payload-private name never reaches the host, and an unclaimed
    // path reaches it only when `host_files` arms the host's grants.
    fn stat_path(&self, path: &str) -> Result<EntryMeta, EvalError> {
        if let Some(text) = self.payload(path)? {
            return Ok(EntryMeta {
                kind: EntryKind::File,
                size: text.len() as u64,
                readonly: false,
                modified_ms: None,
            });
        }
        if self.host_files {
            return self.base.stat_path(path);
        }
        Err(EvalError::custom(format!("{path} is not in the bundle")))
    }

    fn list_dir(&self, path: &str) -> Result<Vec<String>, EvalError> {
        if self.host_files {
            return self.base.list_dir(path);
        }
        Err(EvalError::custom(format!("{path} is not in the bundle")))
    }

    fn make_dir(&self, path: &str, recursive: bool) -> Result<(), EvalError> {
        if self.host_files {
            return self.base.make_dir(path, recursive);
        }
        Err(EvalError::custom(format!("{path} is not in the bundle")))
    }

    fn remove_path(&self, path: &str, recursive: bool) -> Result<(), EvalError> {
        if self.payload(path)?.is_some() {
            return Err(EvalError::custom(format!(
                "invalid-input: {path} is payload-private; the bundle owns it"
            )));
        }
        if self.host_files {
            return self.base.remove_path(path, recursive);
        }
        Err(EvalError::custom(format!("{path} is not in the bundle")))
    }

    fn rename_path(&self, from: &str, to: &str) -> Result<(), EvalError> {
        for path in [from, to] {
            if self.payload(path)?.is_some() {
                return Err(EvalError::custom(format!(
                    "invalid-input: {path} is payload-private; the bundle owns it"
                )));
            }
        }
        if self.host_files {
            return self.base.rename_path(from, to);
        }
        Err(EvalError::custom(format!("{from} is not in the bundle")))
    }

    fn write_file_bytes_atomic(&self, path: &str, data: &[u8]) -> Result<(), EvalError> {
        if self.payload(path)?.is_some() || !self.host_files {
            return self.write_file_bytes(path, data);
        }
        self.base.write_file_bytes_atomic(path, data)
    }
}

/// Base64 for embedding a payload in a single HTML file; the browser
/// decodes it with `atob` and a UTF-8 decoder.
pub fn base64_encode(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let packed = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        out.push(ALPHABET[(packed >> 18) as usize & 63] as char);
        out.push(ALPHABET[(packed >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            ALPHABET[(packed >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            ALPHABET[packed as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

/// The inverse of [`base64_encode`]: standard alphabet, `=` padding.
/// Used for the zioge container bytes inside a bundle payload.
pub fn base64_decode(text: &str) -> Result<Vec<u8>, String> {
    fn value(c: u8) -> Option<u32> {
        match c {
            b'A'..=b'Z' => Some((c - b'A') as u32),
            b'a'..=b'z' => Some((c - b'a' + 26) as u32),
            b'0'..=b'9' => Some((c - b'0' + 52) as u32),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }
    let cleaned: Vec<u8> = text
        .chars()
        .filter(|c| !c.is_whitespace())
        .map(|c| c as u8)
        .collect();
    let body = match cleaned.iter().position(|&c| c == b'=') {
        Some(pad_start) if cleaned[pad_start..].iter().all(|&c| c == b'=') => &cleaned[..pad_start],
        None => &cleaned[..],
        Some(_) => return Err("padding character inside the body".to_string()),
    };
    if !cleaned.len().is_multiple_of(4) {
        return Err("length is not a multiple of 4".to_string());
    }
    let mut out = Vec::with_capacity(body.len() * 3 / 4);
    for chunk in body.chunks(4) {
        let mut packed = 0u32;
        for (index, &c) in chunk.iter().enumerate() {
            let v = value(c).ok_or_else(|| format!("invalid base64 byte {c:#x}"))?;
            packed |= v << (18 - 6 * index);
        }
        out.push((packed >> 16) as u8);
        if chunk.len() > 2 {
            out.push((packed >> 8) as u8);
        }
        if chunk.len() > 3 {
            out.push(packed as u8);
        }
    }
    Ok(out)
}

/// The default single-file browser app: the wasm-bindgen glue by URL,
/// the payload inline. Same contract as the native footer — decode the
/// payload, validate nothing else is expected, run it.
pub fn browser_html(payload: &str, glue_url: &str, title: &str) -> String {
    let encoded = base64_encode(payload.as_bytes());
    format!(
        "<!DOCTYPE html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n<title>{title}</title>\n</head>\n<body>\n<pre id=\"out\"></pre>\n<script type=\"module\">\nimport init, {{ ZioSession }} from '{glue_url}';\nconst PAYLOAD_B64 = '{encoded}';\nconst payload = new TextDecoder().decode(Uint8Array.from(atob(PAYLOAD_B64), c => c.charCodeAt(0)));\nawait init();\nconst session = new ZioSession();\ntry {{\n  const result = session.run_bundle(payload);\n  document.getElementById('out').textContent = result;\n}} catch (error) {{\n  document.getElementById('out').textContent = 'Error: ' + error;\n}}\n</script>\n</body>\n</html>\n"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn payload(version: u32) -> String {
        Bundle {
            format: BUNDLE_FORMAT.to_string(),
            version,
            entry: EntrySpec::Source {
                name: "main.zio".to_string(),
                text: "(+ 1 2)".to_string(),
            },
            modules: BTreeMap::new(),
            build: None,
        }
        .encode()
        .unwrap()
    }

    #[test]
    fn the_payload_version_axis_refuses_a_pre_switch_bundle() {
        // A pre-switch payload may carry old-reader source text; it is
        // refused wholesale instead of being reinterpreted.
        let error = Bundle::decode(&payload(BUNDLE_VERSION - 1)).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("predates the v0.1 syntax switch"),
            "{error}"
        );
        // The product version is a different axis: an unknown format is
        // refused on its own name, never accepted by version alone.
        let mut foreign: serde_json::Value =
            serde_json::from_str(&payload(BUNDLE_VERSION)).unwrap();
        foreign["format"] = serde_json::json!("other-bundle");
        let error = Bundle::decode(&foreign.to_string()).unwrap_err();
        assert!(error.to_string().contains("is not supported"), "{error}");
        assert!(Bundle::decode(&payload(BUNDLE_VERSION)).is_ok());
    }

    fn bundle_with(entry: &str, modules: &[(&str, &str)]) -> String {
        Bundle {
            format: BUNDLE_FORMAT.to_string(),
            version: BUNDLE_VERSION,
            entry: EntrySpec::Source {
                name: "main.zio".to_string(),
                text: entry.to_string(),
            },
            modules: modules
                .iter()
                .map(|(name, text)| (name.to_string(), text.to_string()))
                .collect(),
            build: None,
        }
        .encode()
        .unwrap()
    }

    #[test]
    fn a_headerless_bundle_module_is_refused_before_its_body_runs() {
        // The declared text has no module header: the load must refuse the
        // shape and never execute the body (the marker would surface).
        let payload = bundle_with("nil", &[("app/util", "(error \"body ran\")")]);
        let error = run_payload(Arc::new(crate::io::StdIoHost), &payload).unwrap_err();
        let text = error.to_string();
        assert!(text.contains("not an importable module"), "{text}");
        assert!(!text.contains("body ran"), "{text}");
    }

    #[test]
    fn a_misnamed_bundle_module_is_refused_before_its_body_runs() {
        // The header names another module than the payload key: refused
        // before the body, not reinterpreted under the key.
        let payload = bundle_with(
            "nil",
            &[(
                "app/util",
                "(module app/other (export [x]))\n(defun x () 1)\n(error \"body ran\")",
            )],
        );
        let error = run_payload(Arc::new(crate::io::StdIoHost), &payload).unwrap_err();
        let text = error.to_string();
        assert!(text.contains("declares app/other"), "{text}");
        assert!(!text.contains("body ran"), "{text}");
    }

    #[test]
    fn a_headed_bundle_module_loads_and_exports_its_surface() {
        // The positive inline case: a legal header, its export surface
        // installed by a script-level require, the body's definition read.
        let payload = bundle_with(
            "(require [app/util :refer [x]])\n(x)",
            &[("app/util", "(module app/util (export [x]))\n(defun x () 1)")],
        );
        let output = run_payload(Arc::new(crate::io::StdIoHost), &payload).unwrap();
        assert!(output.contains('1'), "{output}");
    }
}
