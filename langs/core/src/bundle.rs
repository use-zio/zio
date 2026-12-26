//! Bundle payload format shared by every execution surface: the native
//! app footer and the browser's embedded payload carry the same JSON
//! record. Only code travels — source text, portable module JSON, image
//! JSON. Files the program reaches live inside the payload; nothing
//! outside the bundle is reachable, and no authority is stored.

use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};

use crate::bootstrap::{LoadProfile, ModuleRoots, language_context_with_io};
use crate::error::EvalError;
use crate::io::{EntryKind, EntryMeta, HostStream, IoHost, OpenMode};
use crate::module::{PackageGraph, PackageNode, module_path_segments};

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
/// Magic header for the zero-dependency binary bundle container (`ZB1B`).
pub const BUNDLE_BIN_MAGIC: &[u8; 4] = b"ZB1B";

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

/// Portable lock edges and only the module sources reached by the build.
/// No cache paths, credentials or host grants travel with the package.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct BundlePackages {
    pub roots: BTreeMap<String, String>,
    pub packs: BTreeMap<String, BundlePack>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct BundlePack {
    pub package: String,
    pub major: u64,
    pub sha256: String,
    pub deps: BTreeMap<String, String>,
    pub modules: BTreeMap<String, String>,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub packages: Option<BundlePackages>,
    /// Provenance of the build that produced this payload (version, source
    /// ref, build time). Optional so a payload written before the stamp
    /// existed still decodes — an older artifact is not a corrupt one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build: Option<crate::build::BuildInfo>,
}

impl Bundle {
    #[cfg(feature = "json")]
    pub fn encode(&self) -> Result<String, EvalError> {
        serde_json::to_string(self)
            .map_err(|error| EvalError::custom(format!("bundle encode: {error}")))
    }

    #[cfg(feature = "json")]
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

    /// Encode this bundle into the deterministic, zero-dependency `ZB1B` binary
    /// container format (no `serde_json` dependency on the decode path).
    pub fn encode_bin(&self) -> Result<Vec<u8>, EvalError> {
        let mut out = Vec::with_capacity(256);
        out.extend_from_slice(BUNDLE_BIN_MAGIC);
        out.extend_from_slice(&self.version.to_le_bytes());
        bin_write_str(&mut out, &self.format)?;
        match &self.entry {
            EntrySpec::Source { name, text } => {
                out.push(0);
                bin_write_str(&mut out, name)?;
                bin_write_str(&mut out, text)?;
            }
            EntrySpec::Module { name, json } => {
                out.push(1);
                bin_write_str(&mut out, name)?;
                bin_write_str(&mut out, json)?;
            }
            EntrySpec::Image {
                name,
                zioge,
                json,
                entry,
            } => {
                out.push(2);
                bin_write_str(&mut out, name)?;
                bin_write_str(&mut out, zioge)?;
                bin_write_opt_str(&mut out, json.as_deref())?;
                bin_write_str(&mut out, entry)?;
            }
        }
        bin_write_map(&mut out, &self.modules)?;
        match &self.packages {
            None => out.push(0),
            Some(pkgs) => {
                out.push(1);
                bin_write_map(&mut out, &pkgs.roots)?;
                let count = u32::try_from(pkgs.packs.len())
                    .map_err(|_| EvalError::custom("bundle encode_bin: too many packs"))?;
                out.extend_from_slice(&count.to_le_bytes());
                for (key, pack) in &pkgs.packs {
                    bin_write_str(&mut out, key)?;
                    bin_write_str(&mut out, &pack.package)?;
                    out.extend_from_slice(&pack.major.to_le_bytes());
                    bin_write_str(&mut out, &pack.sha256)?;
                    bin_write_map(&mut out, &pack.deps)?;
                    bin_write_map(&mut out, &pack.modules)?;
                }
            }
        }
        match &self.build {
            None => out.push(0),
            Some(info) => {
                out.push(1);
                bin_write_str(&mut out, &info.version)?;
                bin_write_str(&mut out, &info.commit)?;
                bin_write_str(&mut out, &info.git_ref)?;
                bin_write_str(&mut out, &info.build_time)?;
                bin_write_str(&mut out, &info.target)?;
                bin_write_str(&mut out, &info.profile)?;
            }
        }
        Ok(out)
    }

    /// Decode a `ZB1B` binary bundle container (fail-closed, zero `serde_json`).
    pub fn decode_bin(bytes: &[u8]) -> Result<Self, EvalError> {
        if bytes.len() < 8 || &bytes[0..4] != BUNDLE_BIN_MAGIC {
            return Err(EvalError::custom("bundle decode_bin: invalid ZB1B magic"));
        }
        let version = u32::from_le_bytes(bytes[4..8].try_into().expect("4 bytes"));
        let mut cursor = 8usize;
        let format = bin_read_str(bytes, &mut cursor)?;
        if format != BUNDLE_FORMAT || version != BUNDLE_VERSION {
            return Err(EvalError::custom(
                if format == BUNDLE_FORMAT && version < BUNDLE_VERSION {
                    format!(
                        "bundle payload format version {version} predates the v0.1 syntax switch                      (ADR-096/097/098); this runtime reads version {BUNDLE_VERSION} only —                      rebuild the application with this toolchain"
                    )
                } else {
                    format!(
                        "bundle {format:?} v{version} is not supported (this runtime reads {BUNDLE_FORMAT:?} v{BUNDLE_VERSION})"
                    )
                },
            ));
        }
        let entry_tag = bin_read_u8(bytes, &mut cursor)?;
        let entry = match entry_tag {
            0 => EntrySpec::Source {
                name: bin_read_str(bytes, &mut cursor)?,
                text: bin_read_str(bytes, &mut cursor)?,
            },
            1 => EntrySpec::Module {
                name: bin_read_str(bytes, &mut cursor)?,
                json: bin_read_str(bytes, &mut cursor)?,
            },
            2 => EntrySpec::Image {
                name: bin_read_str(bytes, &mut cursor)?,
                zioge: bin_read_str(bytes, &mut cursor)?,
                json: bin_read_opt_str(bytes, &mut cursor)?,
                entry: bin_read_str(bytes, &mut cursor)?,
            },
            other => {
                return Err(EvalError::custom(format!(
                    "bundle decode_bin: unknown entry tag {other}"
                )));
            }
        };
        let modules = bin_read_map(bytes, &mut cursor)?;
        let packages = match bin_read_u8(bytes, &mut cursor)? {
            0 => None,
            1 => {
                let roots = bin_read_map(bytes, &mut cursor)?;
                let count = bin_read_u32(bytes, &mut cursor)? as usize;
                let mut packs = BTreeMap::new();
                for _ in 0..count {
                    let key = bin_read_str(bytes, &mut cursor)?;
                    let package = bin_read_str(bytes, &mut cursor)?;
                    let major = bin_read_u64(bytes, &mut cursor)?;
                    let sha256 = bin_read_str(bytes, &mut cursor)?;
                    let deps = bin_read_map(bytes, &mut cursor)?;
                    let pack_modules = bin_read_map(bytes, &mut cursor)?;
                    packs.insert(
                        key,
                        BundlePack {
                            package,
                            major,
                            sha256,
                            deps,
                            modules: pack_modules,
                        },
                    );
                }
                Some(BundlePackages { roots, packs })
            }
            other => {
                return Err(EvalError::custom(format!(
                    "bundle decode_bin: invalid packages flag {other}"
                )));
            }
        };
        let build = match bin_read_u8(bytes, &mut cursor)? {
            0 => None,
            1 => Some(crate::build::BuildInfo {
                version: bin_read_str(bytes, &mut cursor)?,
                commit: bin_read_str(bytes, &mut cursor)?,
                git_ref: bin_read_str(bytes, &mut cursor)?,
                build_time: bin_read_str(bytes, &mut cursor)?,
                target: bin_read_str(bytes, &mut cursor)?,
                profile: bin_read_str(bytes, &mut cursor)?,
            }),
            other => {
                return Err(EvalError::custom(format!(
                    "bundle decode_bin: invalid build flag {other}"
                )));
            }
        };
        if cursor != bytes.len() {
            return Err(EvalError::custom(format!(
                "bundle decode_bin: {} trailing bytes",
                bytes.len() - cursor
            )));
        }
        Ok(Bundle {
            format,
            version,
            entry,
            modules,
            packages,
            build,
        })
    }

    /// Auto-detect and decode a `ZBW2` container, `ZB1B` binary bundle, or legacy UTF-8 JSON bundle.
    pub fn decode_bytes(bytes: &[u8]) -> Result<Self, EvalError> {
        if crate::bundle_zbw2::is_zbw2_bundle(bytes) {
            return Self::decode_zbw2(bytes);
        }
        if bytes.starts_with(BUNDLE_BIN_MAGIC) {
            Self::decode_bin(bytes)
        } else {
            #[cfg(feature = "json")]
            {
                let text = std::str::from_utf8(bytes).map_err(|error| {
                    EvalError::custom(format!("bundle payload is not UTF-8: {error}"))
                })?;
                Self::decode(text)
            }
            #[cfg(not(feature = "json"))]
            {
                Err(EvalError::custom(
                    "bundle decode: legacy JSON bundle requires zio-core 'json' feature; encode as ZB1B binary",
                ))
            }
        }
    }
}

fn bin_write_str(out: &mut Vec<u8>, s: &str) -> Result<(), EvalError> {
    let len = u32::try_from(s.len())
        .map_err(|_| EvalError::custom("bundle encode_bin: string exceeds u32::MAX"))?;
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(s.as_bytes());
    Ok(())
}

fn bin_write_opt_str(out: &mut Vec<u8>, s: Option<&str>) -> Result<(), EvalError> {
    match s {
        None => out.push(0),
        Some(v) => {
            out.push(1);
            bin_write_str(out, v)?;
        }
    }
    Ok(())
}

fn bin_write_map(out: &mut Vec<u8>, map: &BTreeMap<String, String>) -> Result<(), EvalError> {
    let len = u32::try_from(map.len())
        .map_err(|_| EvalError::custom("bundle encode_bin: map exceeds u32::MAX"))?;
    out.extend_from_slice(&len.to_le_bytes());
    for (k, v) in map {
        bin_write_str(out, k)?;
        bin_write_str(out, v)?;
    }
    Ok(())
}

fn bin_read_u8(bytes: &[u8], cursor: &mut usize) -> Result<u8, EvalError> {
    let b = *bytes
        .get(*cursor)
        .ok_or_else(|| EvalError::custom("bundle decode_bin: unexpected EOF reading u8"))?;
    *cursor += 1;
    Ok(b)
}

fn bin_read_u32(bytes: &[u8], cursor: &mut usize) -> Result<u32, EvalError> {
    let end = cursor
        .checked_add(4)
        .filter(|&e| e <= bytes.len())
        .ok_or_else(|| EvalError::custom("bundle decode_bin: unexpected EOF reading u32"))?;
    let val = u32::from_le_bytes(bytes[*cursor..end].try_into().expect("4 bytes"));
    *cursor = end;
    Ok(val)
}

fn bin_read_u64(bytes: &[u8], cursor: &mut usize) -> Result<u64, EvalError> {
    let end = cursor
        .checked_add(8)
        .filter(|&e| e <= bytes.len())
        .ok_or_else(|| EvalError::custom("bundle decode_bin: unexpected EOF reading u64"))?;
    let val = u64::from_le_bytes(bytes[*cursor..end].try_into().expect("8 bytes"));
    *cursor = end;
    Ok(val)
}

fn bin_read_str(bytes: &[u8], cursor: &mut usize) -> Result<String, EvalError> {
    let len = bin_read_u32(bytes, cursor)? as usize;
    let end = cursor
        .checked_add(len)
        .filter(|&e| e <= bytes.len())
        .ok_or_else(|| EvalError::custom("bundle decode_bin: truncated string"))?;
    let s = std::str::from_utf8(&bytes[*cursor..end])
        .map_err(|error| EvalError::custom(format!("bundle decode_bin: invalid UTF-8: {error}")))?
        .to_string();
    *cursor = end;
    Ok(s)
}

fn bin_read_opt_str(bytes: &[u8], cursor: &mut usize) -> Result<Option<String>, EvalError> {
    match bin_read_u8(bytes, cursor)? {
        0 => Ok(None),
        1 => bin_read_str(bytes, cursor).map(Some),
        other => Err(EvalError::custom(format!(
            "bundle decode_bin: invalid option flag {other}"
        ))),
    }
}

fn bin_read_map(bytes: &[u8], cursor: &mut usize) -> Result<BTreeMap<String, String>, EvalError> {
    let count = bin_read_u32(bytes, cursor)? as usize;
    // Each entry requires at least 8 bytes (two u32 lengths), bound against remaining bytes.
    let remaining = bytes.len().saturating_sub(*cursor);
    if count > remaining / 8 {
        return Err(EvalError::custom(
            "bundle decode_bin: map entry count exceeds remaining payload",
        ));
    }
    let mut map = BTreeMap::new();
    for _ in 0..count {
        let k = bin_read_str(bytes, cursor)?;
        let v = bin_read_str(bytes, cursor)?;
        map.insert(k, v);
    }
    Ok(map)
}

pub fn fnv1a(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100_0000_01b3);
    }
    hash
}

/// runtime bytes + raw payload bytes (JSON or `ZB1B` binary), with a checksummed footer.
pub fn append_payload_bytes(runtime: &[u8], bytes: &[u8]) -> Vec<u8> {
    let mut out = runtime.to_vec();
    let offset = out.len() as u64;
    out.extend_from_slice(bytes);
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&FOOTER_VERSION.to_le_bytes());
    out.extend_from_slice(&(bytes.len() as u64).to_le_bytes());
    out.extend_from_slice(&offset.to_le_bytes());
    out.extend_from_slice(&fnv1a(bytes).to_le_bytes());
    out
}

/// runtime bytes + payload text, with a checksummed footer.
pub fn append_payload(runtime: &[u8], payload: &str) -> Vec<u8> {
    append_payload_bytes(runtime, payload.as_bytes())
}

/// Raw bundle payload bytes of `exe` (supports both JSON and `ZB1B` binary),
/// or `None` when this is a plain runtime.
pub fn read_payload_bytes(exe: &[u8]) -> Result<Option<Vec<u8>>, EvalError> {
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
    Ok(Some(payload.to_vec()))
}

/// The bundle payload of `exe`, or None when this is a plain runtime.
pub fn read_payload(exe: &[u8]) -> Result<Option<String>, EvalError> {
    match read_payload_bytes(exe)? {
        None => Ok(None),
        Some(bytes) => String::from_utf8(bytes)
            .map(Some)
            .map_err(|error| EvalError::custom(format!("bundle payload is not UTF-8: {error}"))),
    }
}

fn mount_modules(
    files: &mut Vec<(String, String)>,
    root: &std::path::Path,
    modules: BTreeMap<String, String>,
) -> Result<(), EvalError> {
    for (name, text) in modules {
        let parts = module_path_segments(&name);
        if parts.is_empty()
            || name.contains(['\\', ':'])
            || (name != parts.join("/") && name != parts.join("."))
        {
            return Err(EvalError::invalid_form(format!(
                "invalid bundled module {name:?}"
            )));
        }
        let path = root
            .join(parts.iter().collect::<std::path::PathBuf>())
            .with_extension("zio");
        files.push((path.to_string_lossy().into_owned(), text));
    }
    Ok(())
}

/// Run a bundle payload against `io` as the whole authority the program
/// has. The bundle is hermetic: files live in the payload, and nothing
/// else is reachable.
pub fn run_payload(io: Arc<dyn IoHost>, payload: &str) -> Result<String, EvalError> {
    run_payload_bytes_with(io, payload.as_bytes(), false)
}

/// Run a raw bundle payload (auto-detecting `ZB1B` binary or legacy JSON)
/// against `io` as the whole authority the program has.
pub fn run_payload_bytes(io: Arc<dyn IoHost>, payload: &[u8]) -> Result<String, EvalError> {
    run_payload_bytes_with(io, payload, false)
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
    run_payload_bytes_with(io, payload.as_bytes(), host_files)
}

/// Like [`run_payload_bytes`], with optional host-file fallthrough.
pub fn run_payload_bytes_with(
    io: Arc<dyn IoHost>,
    payload: &[u8],
    host_files: bool,
) -> Result<String, EvalError> {
    let bundle = Bundle::decode_bytes(payload)?;
    let host: Arc<dyn IoHost> = Arc::new(BundleIoHost {
        base: io,
        files: Mutex::new(bundle.modules.clone()),
        host_files,
    });
    let ctx = language_context_with_io(ModuleRoots::empty(), Arc::clone(&host))?;
    let project = std::path::PathBuf::from("/project");
    let mut files = Vec::new();
    let names: Vec<_> = bundle
        .modules
        .keys()
        .map(|name| module_path_segments(name))
        .collect();
    mount_modules(&mut files, &project, bundle.modules)?;
    let mut graph = PackageGraph::default();
    if let Some(packages) = bundle.packages {
        graph.project_root = Some(project.clone());
        graph.roots = packages.roots;
        for (key, pack) in packages.packs {
            if key != format!("{}@{}", pack.package, pack.major) {
                return Err(EvalError::invalid_form(format!(
                    "invalid bundled lock key {key}"
                )));
            }
            let root = std::path::PathBuf::from(format!("/packs/{}", graph.packs.len()));
            mount_modules(&mut files, &root, pack.modules)?;
            graph.packs.insert(
                key.clone(),
                PackageNode {
                    key,
                    root,
                    package: pack.package,
                    major: pack.major,
                    sha256: pack.sha256,
                    deps: pack.deps,
                },
            );
        }
    }
    let code = Arc::new(crate::io::BufferIoHost::with_files(files));
    let roots = ModuleRoots::new_with_io(vec![project], code.as_ref())?;
    let profile = LoadProfile::new(roots, Arc::clone(&ctx.source_map), host)
        .with_module_io(code)
        .with_package_graph(Rc::new(graph))
        .with_modules(ctx.modules.clone())
        .with_compiler_env(ctx.compiler_env.clone())
        .with_foreign_loader(ctx.foreign_loader.clone());
    let loader = profile.loader();
    *ctx.loader.borrow_mut() = Some(profile.loader());
    ctx.set_path_loader(profile.path_loader());
    // Preserve eager validation for explicitly declared project modules.
    // Pack modules load through their importer's edges, never as project roots.
    for name in names {
        loader(&name, "bundle", &ctx.env)?;
    }
    let value = match &bundle.entry {
        EntrySpec::Source { name, text } => crate::bytecode::run_source(&ctx, name, text)?,
        EntrySpec::Module { name, json } => {
            let module = crate::bytecode::deserialize_module_bytes(json.as_bytes())?;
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
            #[cfg(feature = "json")]
            {
                let graph = crate::image::runtime_zioge::open_zioge_graph(
                    bytes,
                    &crate::image::ImageLimits::default(),
                    "bundle image entry",
                )
                .map_err(|error| EvalError::custom(format!("bundle image entry: {error}")))?;
                let roots = crate::image::restore::restore_image(
                    &ctx,
                    &graph,
                    &crate::image::ImageLimits::default(),
                )?;
                for (index, root) in roots.iter().enumerate() {
                    let key = graph
                        .root_names
                        .get(index)
                        .cloned()
                        .unwrap_or_else(|| format!("root-{index}"));
                    ctx.env.set(key, root.clone());
                }
                crate::bytecode::run_source(&ctx, "bundle-entry", entry)?
            }
            #[cfg(not(feature = "json"))]
            {
                let _ = (bytes, entry);
                return Err(EvalError::custom(
                    "bundle image entry requires zio-core 'json' and 'archive' features",
                ));
            }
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

#[cfg(all(test, feature = "json"))]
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
            packages: None,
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
            packages: None,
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

#[cfg(test)]
mod zb1b_tests {
    use super::*;

    #[test]
    fn zb1b_roundtrip_and_auto_detect() {
        let mut modules = BTreeMap::new();
        modules.insert(
            "app/util".to_string(),
            "(module app/util (export [x]) (def x 42))".to_string(),
        );
        let bundle = Bundle {
            format: BUNDLE_FORMAT.to_string(),
            version: BUNDLE_VERSION,
            entry: EntrySpec::Source {
                name: "main.zio".to_string(),
                text: "(+ 1 2)".to_string(),
            },
            modules,
            packages: None,
            build: Some(crate::build::BuildInfo::compiled()),
        };

        let bin_bytes = bundle.encode_bin().expect("zb1b encode");
        assert!(bin_bytes.starts_with(BUNDLE_BIN_MAGIC));

        // Deterministic encoding
        assert_eq!(bin_bytes, bundle.encode_bin().expect("second encode"));

        // Direct binary decode & auto-detect decode
        assert_eq!(Bundle::decode_bin(&bin_bytes).expect("decode_bin"), bundle);
        assert_eq!(
            Bundle::decode_bytes(&bin_bytes).expect("decode_bytes bin"),
            bundle
        );

        #[cfg(feature = "json")]
        {
            let json_bytes = bundle.encode().expect("json encode").into_bytes();
            assert!(
                bin_bytes.len() < json_bytes.len(),
                "ZB1B ({}) should be smaller than JSON ({})",
                bin_bytes.len(),
                json_bytes.len()
            );
            assert_eq!(
                Bundle::decode_bytes(&json_bytes).expect("decode_bytes json"),
                bundle
            );
        }

        // Executable footer framing round-trip
        let exe = append_payload_bytes(b"FAKE_ELF_HEADER", &bin_bytes);
        let recovered = read_payload_bytes(&exe)
            .expect("read_payload_bytes")
            .expect("some");
        assert_eq!(recovered, bin_bytes);
    }

    #[test]
    fn zb1b_rejects_corrupt_truncated_and_trailing() {
        let bundle = Bundle {
            format: BUNDLE_FORMAT.to_string(),
            version: BUNDLE_VERSION,
            entry: EntrySpec::Source {
                name: "a.zio".to_string(),
                text: "1".to_string(),
            },
            modules: BTreeMap::new(),
            packages: None,
            build: None,
        };
        let bin = bundle.encode_bin().expect("encode_bin");
        // Truncated
        assert!(Bundle::decode_bin(&bin[..bin.len() - 1]).is_err());
        // Trailing byte
        let mut with_extra = bin.clone();
        with_extra.push(0);
        assert!(Bundle::decode_bin(&with_extra).is_err());
        // Wrong magic
        let mut bad_magic = bin.clone();
        bad_magic[0] = b'X';
        assert!(Bundle::decode_bin(&bad_magic).is_err());
    }
}
