//! Bundle payload format shared by every execution surface: the native
//! app footer and the browser's embedded payload carry the same JSON
//! record. Only code travels — source text, portable module JSON, image
//! JSON. Files the program reaches live inside the payload; nothing
//! outside the bundle is reachable, and no authority is stored.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};

use crate::bootstrap::{ModuleRoots, language_context_with_io};
use crate::error::EvalError;
use crate::io::IoHost;

pub const MAGIC: &[u8; 8] = b"ZIOBNDL1";
pub const FOOTER_VERSION: u32 = 1;
/// magic(8) + version(4) + payload_len(8) + payload_offset(8) + checksum(8)
pub const FOOTER_LEN: usize = 36;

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
        if bundle.format != "zio-bundle" || bundle.version != 1 {
            return Err(EvalError::custom(format!(
                "bundle {:?} v{} is not supported",
                bundle.format, bundle.version
            )));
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
    let ctx = language_context_with_io(ModuleRoots::empty(), host)?;
    for (name, text) in &bundle.modules {
        if ctx.modules.borrow().is_loaded(std::slice::from_ref(name)) {
            continue;
        }
        crate::bytecode::run_source(&ctx, &format!("{name}.zio"), text)?;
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
                    "bundle image entry is legacy zio-image v1; rebuild the application from \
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
