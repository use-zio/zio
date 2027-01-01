//! ZBW2 (`zio-zbw`) binary codec for runtime [`Image`] heap graphs
//! (`PayloadKind::ImageSnapshot` + `STRING_POOL` + `HEAP_GRAPH`).
//!
//! Encodes the full runtime heap graph directly as `ZBW-Value` payloads inside a
//! CRC32C-verified `ZBW2` container with zero JSON strings:
//! - Every `{"$ref": id}` cross-node edge encodes natively as `ZbwValue::HeapRef(id)`
//!   (`0x14 + ULEB128`).
//! - All repeated strings (node kinds, JSON object keys, string values, module
//!   names, exports, resource paths) are deduplicated into `0x0001 STRING_POOL`.
//! - Decoding enforces [`Image::validate`] with [`ImageLimits`] as the trust boundary.

use std::collections::HashMap;

use serde_json::{Map as JsonMap, Number as JsonNumber, Value as JsonValue};
use zio_zbw::container::{
    ContainerBuilder, ContainerView, PayloadKind, StringPoolView, encode_string_pool, header_flags,
    section_id,
};
use zio_zbw::value::{CANONICAL_NAN_BITS, mode, tag};
use zio_zbw::varint::{Cursor, write_sleb128, write_uleb128};
use zio_zbw::{DecodeError, DecodeLimits};

use crate::error::EvalError;

use super::ImageLimits;
use super::wire::{Header, Image, ModuleRecord, Node, ResourceRequirement};

/// Returns `true` if `bytes` begins with the 4-byte `ZBW2` container magic.
#[inline]
pub fn is_zbw2_image(bytes: &[u8]) -> bool {
    bytes.len() >= 4 && bytes[..4] == zio_zbw::container::MAGIC
}

fn zbw_err(err: DecodeError) -> EvalError {
    EvalError::custom(format!("image zbw2: {err}"))
}

struct StringInterner<'a> {
    list: Vec<&'a str>,
    index: HashMap<&'a str, u64>,
}

impl<'a> StringInterner<'a> {
    fn with_capacity(cap: usize) -> Self {
        Self {
            list: Vec::with_capacity(cap),
            index: HashMap::with_capacity(cap),
        }
    }

    #[inline]
    fn intern(&mut self, s: &'a str) -> u64 {
        if let Some(&idx) = self.index.get(s) {
            return idx;
        }
        let idx = self.list.len() as u64;
        self.index.insert(s, idx);
        self.list.push(s);
        idx
    }

    #[inline]
    fn intern_opt(&mut self, s: Option<&'a str>) -> u64 {
        match s {
            Some(text) => self.intern(text) + 1,
            None => 0,
        }
    }

    fn encode_section(&self) -> Result<Vec<u8>, EvalError> {
        encode_string_pool(&self.list, None).map_err(zbw_err)
    }
}

fn pool_str<'a>(pool: &StringPoolView<'a>, idx: u64) -> Result<&'a str, EvalError> {
    let idx_usize =
        usize::try_from(idx).map_err(|_| EvalError::custom("image zbw2: string index overflow"))?;
    pool.get(idx_usize).ok_or_else(|| {
        EvalError::custom(format!("image zbw2: string pool index {idx} out of bounds"))
    })
}

fn pool_opt_str<'a>(pool: &StringPoolView<'a>, raw: u64) -> Result<Option<&'a str>, EvalError> {
    if raw == 0 {
        Ok(None)
    } else {
        Ok(Some(pool_str(pool, raw - 1)?))
    }
}

fn read_usize(cur: &mut Cursor<'_>, what: &'static str) -> Result<usize, EvalError> {
    let v = cur.read_uleb128().map_err(zbw_err)?;
    usize::try_from(v).map_err(|_| EvalError::custom(format!("image zbw2: {what} exceeds usize")))
}

fn write_opt_usize(out: &mut Vec<u8>, v: Option<usize>) {
    match v {
        Some(n) => write_uleb128(out, (n as u64) + 1),
        None => write_uleb128(out, 0),
    }
}

fn read_opt_usize(cur: &mut Cursor<'_>, what: &'static str) -> Result<Option<usize>, EvalError> {
    let raw = cur.read_uleb128().map_err(zbw_err)?;
    if raw == 0 {
        Ok(None)
    } else {
        usize::try_from(raw - 1)
            .map(Some)
            .map_err(|_| EvalError::custom(format!("image zbw2: {what} exceeds usize")))
    }
}

fn encode_json_as_zbw<'a>(
    out: &mut Vec<u8>,
    val: &'a JsonValue,
    interner: &mut StringInterner<'a>,
    depth: usize,
    max_depth: usize,
) -> Result<(), EvalError> {
    if depth > max_depth {
        return Err(EvalError::custom(
            "image zbw2: node payload exceeds max nesting depth",
        ));
    }
    match val {
        JsonValue::Null => out.push(tag::NIL),
        JsonValue::Bool(false) => out.push(tag::FALSE),
        JsonValue::Bool(true) => out.push(tag::TRUE),
        JsonValue::Number(n) => {
            if let Some(i) = n.as_i64() {
                out.push(tag::INT64);
                write_sleb128(out, i);
            } else if let Some(u) = n.as_u64() {
                out.push(tag::BIGINT);
                out.push(0); // positive sign
                let be = u.to_be_bytes();
                let first_nz = be.iter().position(|&b| b != 0).unwrap_or(be.len());
                let mag = &be[first_nz..];
                write_uleb128(out, mag.len() as u64);
                out.extend_from_slice(mag);
            } else if let Some(f) = n.as_f64() {
                out.push(tag::FLOAT64);
                let bits = if f.is_nan() {
                    CANONICAL_NAN_BITS
                } else {
                    f.to_bits()
                };
                out.extend_from_slice(&bits.to_le_bytes());
            } else {
                return Err(EvalError::custom(
                    "image zbw2: non-representable JSON number",
                ));
            }
        }
        JsonValue::String(s) => {
            out.push(tag::STRING_REF);
            write_uleb128(out, interner.intern(s));
        }
        JsonValue::Array(arr) => {
            out.push(tag::VECTOR);
            out.push(mode::INLINE);
            write_uleb128(out, arr.len() as u64);
            for item in arr {
                encode_json_as_zbw(out, item, interner, depth + 1, max_depth)?;
            }
        }
        JsonValue::Object(map) => {
            // Native compact encoding for cross-node edges `{"$ref": id}`
            if map.len() == 1
                && let Some(JsonValue::Number(n)) = map.get("$ref")
                && let Some(id) = n.as_u64()
            {
                out.push(tag::HEAP_REF);
                write_uleb128(out, id);
                return Ok(());
            }
            out.push(tag::MAP);
            out.push(mode::INLINE);
            write_uleb128(out, map.len() as u64);
            for (k, v) in map {
                out.push(tag::STRING_REF);
                write_uleb128(out, interner.intern(k));
                encode_json_as_zbw(out, v, interner, depth + 1, max_depth)?;
            }
        }
    }
    Ok(())
}

fn decode_zbw_as_json(
    cur: &mut Cursor<'_>,
    pool: &StringPoolView<'_>,
    limits: &DecodeLimits,
    depth: usize,
    max_depth: usize,
) -> Result<JsonValue, EvalError> {
    if depth > max_depth {
        return Err(EvalError::custom(
            "image zbw2: decoded payload exceeds max nesting depth",
        ));
    }
    match cur.read_u8().map_err(zbw_err)? {
        tag::NIL => Ok(JsonValue::Null),
        tag::FALSE => Ok(JsonValue::Bool(false)),
        tag::TRUE => Ok(JsonValue::Bool(true)),
        tag::INT64 => {
            let i = cur.read_sleb128().map_err(zbw_err)?;
            Ok(JsonValue::Number(JsonNumber::from(i)))
        }
        tag::BIGINT => {
            let sign = cur.read_u8().map_err(zbw_err)?;
            if sign != 0 {
                return Err(EvalError::custom(
                    "image zbw2: unexpected negative BigInt in JSON payload",
                ));
            }
            let len = cur.read_usize().map_err(zbw_err)?;
            cur.checked_count(len, limits.max_bytes, 1, "bigint")
                .map_err(zbw_err)?;
            let mag = cur.read_exact(len, "bigint").map_err(zbw_err)?;
            if mag.first() == Some(&0) {
                return Err(EvalError::custom("image zbw2: non-canonical BigInt"));
            }
            if mag.len() > 8 {
                return Err(EvalError::custom("image zbw2: BigInt exceeds u64"));
            }
            let mut u = 0u64;
            for &b in mag {
                u = (u << 8) | u64::from(b);
            }
            Ok(JsonValue::Number(JsonNumber::from(u)))
        }
        tag::FLOAT64 => {
            let bits = cur.read_u64_le().map_err(zbw_err)?;
            let f = f64::from_bits(bits);
            JsonNumber::from_f64(f)
                .map(JsonValue::Number)
                .ok_or_else(|| EvalError::custom("image zbw2: non-finite float in JSON payload"))
        }
        tag::STRING_REF => {
            let idx = cur.read_uleb128().map_err(zbw_err)?;
            Ok(JsonValue::String(pool_str(pool, idx)?.to_owned()))
        }
        tag::STRING_INLINE => {
            let len = cur.read_usize().map_err(zbw_err)?;
            cur.checked_count(len, limits.max_bytes, 1, "string inline")
                .map_err(zbw_err)?;
            let raw = cur.read_exact(len, "string inline").map_err(zbw_err)?;
            let s = std::str::from_utf8(raw)
                .map_err(|_| EvalError::custom("image zbw2: invalid UTF-8"))?;
            Ok(JsonValue::String(s.to_owned()))
        }
        tag::HEAP_REF => {
            let id = cur.read_uleb128().map_err(zbw_err)?;
            let mut obj = JsonMap::with_capacity(1);
            obj.insert("$ref".to_owned(), JsonValue::Number(JsonNumber::from(id)));
            Ok(JsonValue::Object(obj))
        }
        tag::VECTOR => {
            let m = cur.read_u8().map_err(zbw_err)?;
            if m != mode::INLINE {
                return Err(EvalError::custom(
                    "image zbw2: vector in HEAP_GRAPH must use inline mode",
                ));
            }
            let count = cur.read_usize().map_err(zbw_err)?;
            cur.checked_count(count, limits.max_bytes, 1, "vector")
                .map_err(zbw_err)?;
            let mut out = Vec::with_capacity(count);
            for _ in 0..count {
                out.push(decode_zbw_as_json(cur, pool, limits, depth + 1, max_depth)?);
            }
            Ok(JsonValue::Array(out))
        }
        tag::MAP => {
            let m = cur.read_u8().map_err(zbw_err)?;
            if m != mode::INLINE {
                return Err(EvalError::custom(
                    "image zbw2: map in HEAP_GRAPH must use inline mode",
                ));
            }
            let count = cur.read_usize().map_err(zbw_err)?;
            cur.checked_count(count, limits.max_bytes, 2, "map")
                .map_err(zbw_err)?;
            let mut obj = JsonMap::with_capacity(count);
            for _ in 0..count {
                let key = match cur.read_u8().map_err(zbw_err)? {
                    tag::STRING_REF => {
                        let idx = cur.read_uleb128().map_err(zbw_err)?;
                        pool_str(pool, idx)?.to_owned()
                    }
                    tag::STRING_INLINE => {
                        let len = cur.read_usize().map_err(zbw_err)?;
                        cur.checked_count(len, limits.max_bytes, 1, "map key")
                            .map_err(zbw_err)?;
                        let raw = cur.read_exact(len, "map key").map_err(zbw_err)?;
                        std::str::from_utf8(raw)
                            .map_err(|_| EvalError::custom("image zbw2: invalid UTF-8"))?
                            .to_owned()
                    }
                    _ => {
                        return Err(EvalError::custom(
                            "image zbw2: object key in HEAP_GRAPH must be string",
                        ));
                    }
                };
                let val = decode_zbw_as_json(cur, pool, limits, depth + 1, max_depth)?;
                obj.insert(key, val);
            }
            Ok(JsonValue::Object(obj))
        }
        tag::FOREIGN_HANDLE | tag::SHM_VIEW => {
            Err(zbw_err(DecodeError::ForbiddenHandleInContainer {
                tag: tag::FOREIGN_HANDLE,
            }))
        }
        other => Err(EvalError::custom(format!(
            "image zbw2: unsupported ZBW-Value tag 0x{other:02x} in HEAP_GRAPH"
        ))),
    }
}

/// Encode an [`Image`] into a deterministic, CRC32C-verified `ZBW2` container
/// (`PayloadKind::ImageSnapshot`, `STRING_POOL` + `HEAP_GRAPH`).
pub fn encode_image_zbw2(image: &Image) -> Result<Vec<u8>, EvalError> {
    let limits = ImageLimits::default();
    let mut interner = StringInterner::with_capacity(image.nodes.len() + 32);
    let mut graph_buf = Vec::with_capacity(image.nodes.len() * 32 + 256);

    // 1. Header
    write_uleb128(&mut graph_buf, interner.intern(&image.header.format));
    graph_buf.extend_from_slice(&image.header.format_version.to_le_bytes());
    write_uleb128(&mut graph_buf, interner.intern(&image.header.runtime));
    write_uleb128(&mut graph_buf, interner.intern(&image.header.profile));

    // 2. Roots & root_names
    write_uleb128(&mut graph_buf, image.roots.len() as u64);
    for &r in &image.roots {
        write_uleb128(&mut graph_buf, r as u64);
    }
    write_uleb128(&mut graph_buf, image.root_names.len() as u64);
    for name in &image.root_names {
        write_uleb128(&mut graph_buf, interner.intern(name));
    }

    // 3. Nodes (native ZbwValue payloads, HeapRef edges)
    write_uleb128(&mut graph_buf, image.nodes.len() as u64);
    for node in &image.nodes {
        write_uleb128(&mut graph_buf, node.id as u64);
        write_uleb128(&mut graph_buf, interner.intern(&node.kind));
        encode_json_as_zbw(
            &mut graph_buf,
            &node.payload,
            &mut interner,
            0,
            limits.max_depth,
        )?;
    }

    // 4. Modules
    write_uleb128(&mut graph_buf, image.modules.len() as u64);
    for m in &image.modules {
        write_uleb128(&mut graph_buf, interner.intern(&m.name));
        write_uleb128(&mut graph_buf, m.exports.len() as u64);
        for exp in &m.exports {
            write_uleb128(&mut graph_buf, interner.intern(exp));
        }
        write_opt_usize(&mut graph_buf, m.env);
        write_uleb128(&mut graph_buf, interner.intern_opt(m.source.as_deref()));
        write_uleb128(
            &mut graph_buf,
            interner.intern_opt(m.source_text.as_deref()),
        );
        write_uleb128(&mut graph_buf, interner.intern_opt(m.doc.as_deref()));
    }

    // 5. Resources
    write_uleb128(&mut graph_buf, image.resources.len() as u64);
    for res in &image.resources {
        write_uleb128(&mut graph_buf, interner.intern(&res.kind));
        write_uleb128(&mut graph_buf, interner.intern(&res.name));
        write_uleb128(&mut graph_buf, interner.intern(&res.path));
    }

    let string_pool_buf = interner.encode_section()?;

    ContainerBuilder::new(PayloadKind::ImageSnapshot, image.header.format_version)
        .with_flags(header_flags::HAS_CHECKSUM)
        .add_section(section_id::STRING_POOL, 0, 3, string_pool_buf)
        .map_err(zbw_err)?
        .add_section(section_id::HEAP_GRAPH, 0, 3, graph_buf)
        .map_err(zbw_err)?
        .finish()
        .map_err(zbw_err)
}

/// Decode a `ZBW2` image container into a validated [`Image`] using `limits`.
pub fn decode_image_zbw2_with_limits(
    bytes: &[u8],
    limits: &ImageLimits,
) -> Result<Image, EvalError> {
    if bytes.len() > limits.max_bytes {
        return Err(EvalError::invalid_form(format!(
            "image zbw2: payload {} bytes exceeds limit {}",
            bytes.len(),
            limits.max_bytes
        )));
    }
    let zbw_limits = DecodeLimits {
        max_bytes: limits.max_bytes,
        max_depth: limits.max_depth,
        max_constants: limits.max_bytes,
        ..DecodeLimits::default()
    };

    let view = ContainerView::parse(bytes, &zbw_limits).map_err(zbw_err)?;
    let hdr = view.header();
    if hdr.payload_kind != PayloadKind::ImageSnapshot {
        return Err(EvalError::invalid_form(format!(
            "image zbw2: expected Image payload, got {:?}",
            hdr.payload_kind
        )));
    }
    if hdr.abi_epoch != super::wire::FORMAT_VERSION {
        return Err(EvalError::invalid_form(format!(
            "image zbw2: unsupported image ABI epoch {} (expected {})",
            hdr.abi_epoch,
            super::wire::FORMAT_VERSION
        )));
    }
    for entry in view.sections() {
        if section_id::is_critical(entry.section_id)
            && !matches!(
                entry.section_id,
                section_id::STRING_POOL | section_id::HEAP_GRAPH
            )
        {
            return Err(EvalError::invalid_form(format!(
                "image zbw2: unsupported critical section 0x{:04x} for Image payload",
                entry.section_id
            )));
        }
    }

    let pool = view
        .string_pool(&zbw_limits)
        .map_err(zbw_err)?
        .ok_or_else(|| {
            EvalError::invalid_form("image zbw2: missing critical section STRING_POOL")
        })?;

    let graph_bytes = view.section_bytes(section_id::HEAP_GRAPH).ok_or_else(|| {
        EvalError::invalid_form("image zbw2: missing critical section HEAP_GRAPH")
    })?;
    let mut cur = Cursor::new(graph_bytes);

    // 1. Header
    let format_sid = cur.read_uleb128().map_err(zbw_err)?;
    let format = pool_str(&pool, format_sid)?.to_owned();
    let format_version = cur.read_u32_le().map_err(zbw_err)?;
    let runtime_sid = cur.read_uleb128().map_err(zbw_err)?;
    let runtime = pool_str(&pool, runtime_sid)?.to_owned();
    let profile_sid = cur.read_uleb128().map_err(zbw_err)?;
    let profile = pool_str(&pool, profile_sid)?.to_owned();
    let header = Header {
        format,
        format_version,
        runtime,
        profile,
    };

    // 2. Roots & root_names
    let root_count = read_usize(&mut cur, "root count")?;
    cur.checked_count(root_count, limits.max_nodes, 1, "roots")
        .map_err(zbw_err)?;
    let mut roots = Vec::with_capacity(root_count);
    for _ in 0..root_count {
        roots.push(read_usize(&mut cur, "root id")?);
    }

    let root_name_count = read_usize(&mut cur, "root_name count")?;
    cur.checked_count(root_name_count, limits.max_nodes, 1, "root_names")
        .map_err(zbw_err)?;
    let mut root_names = Vec::with_capacity(root_name_count);
    for _ in 0..root_name_count {
        let sid = cur.read_uleb128().map_err(zbw_err)?;
        root_names.push(pool_str(&pool, sid)?.to_owned());
    }

    // 3. Nodes
    let node_count = read_usize(&mut cur, "node count")?;
    cur.checked_count(node_count, limits.max_nodes, 3, "nodes")
        .map_err(zbw_err)?;
    let mut nodes = Vec::with_capacity(node_count);
    for _ in 0..node_count {
        let id = read_usize(&mut cur, "node id")?;
        let kind_sid = cur.read_uleb128().map_err(zbw_err)?;
        let kind = pool_str(&pool, kind_sid)?.to_owned();
        let payload = decode_zbw_as_json(&mut cur, &pool, &zbw_limits, 0, limits.max_depth)?;
        nodes.push(Node { id, kind, payload });
    }

    // 4. Modules
    let mod_count = read_usize(&mut cur, "module count")?;
    cur.checked_count(mod_count, limits.max_nodes, 5, "modules")
        .map_err(zbw_err)?;
    let mut modules = Vec::with_capacity(mod_count);
    for _ in 0..mod_count {
        let name_sid = cur.read_uleb128().map_err(zbw_err)?;
        let exp_count = read_usize(&mut cur, "module exports count")?;
        cur.checked_count(exp_count, limits.max_edges, 1, "module exports")
            .map_err(zbw_err)?;
        let mut exports = Vec::with_capacity(exp_count);
        for _ in 0..exp_count {
            let esid = cur.read_uleb128().map_err(zbw_err)?;
            exports.push(pool_str(&pool, esid)?.to_owned());
        }
        let env = read_opt_usize(&mut cur, "module env")?;
        let source_raw = cur.read_uleb128().map_err(zbw_err)?;
        let source_text_raw = cur.read_uleb128().map_err(zbw_err)?;
        let doc_raw = cur.read_uleb128().map_err(zbw_err)?;
        modules.push(ModuleRecord {
            name: pool_str(&pool, name_sid)?.to_owned(),
            exports,
            env,
            source: pool_opt_str(&pool, source_raw)?.map(str::to_owned),
            source_text: pool_opt_str(&pool, source_text_raw)?.map(str::to_owned),
            doc: pool_opt_str(&pool, doc_raw)?.map(str::to_owned),
        });
    }

    // 5. Resources
    let res_count = read_usize(&mut cur, "resource count")?;
    cur.checked_count(res_count, limits.max_nodes, 3, "resources")
        .map_err(zbw_err)?;
    let mut resources = Vec::with_capacity(res_count);
    for _ in 0..res_count {
        let kind_sid = cur.read_uleb128().map_err(zbw_err)?;
        let name_sid = cur.read_uleb128().map_err(zbw_err)?;
        let path_sid = cur.read_uleb128().map_err(zbw_err)?;
        resources.push(ResourceRequirement {
            kind: pool_str(&pool, kind_sid)?.to_owned(),
            name: pool_str(&pool, name_sid)?.to_owned(),
            path: pool_str(&pool, path_sid)?.to_owned(),
        });
    }

    cur.finish("HEAP_GRAPH").map_err(zbw_err)?;

    let image = Image {
        header,
        roots,
        root_names,
        nodes,
        modules,
        resources,
    };
    image.validate(limits)?;
    Ok(image)
}

impl Image {
    /// Encode this validated runtime image into deterministic `ZBW2` binary bytes.
    pub fn to_zbw2(&self) -> Result<Vec<u8>, EvalError> {
        encode_image_zbw2(self)
    }

    /// Decode a `ZBW2` image buffer with default [`ImageLimits`] and full validation.
    pub fn from_zbw2(bytes: &[u8]) -> Result<Self, EvalError> {
        decode_image_zbw2_with_limits(bytes, &ImageLimits::default())
    }

    /// Decode a `ZBW2` image buffer with explicit [`ImageLimits`] and full validation.
    pub fn from_zbw2_with_limits(bytes: &[u8], limits: &ImageLimits) -> Result<Self, EvalError> {
        decode_image_zbw2_with_limits(bytes, limits)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::image::wire::{FORMAT, FORMAT_VERSION};

    fn sample_image() -> Image {
        Image {
            header: Header {
                format: FORMAT.into(),
                format_version: FORMAT_VERSION,
                runtime: "0.1.0-rc.3".into(),
                profile: "standard".into(),
            },
            roots: vec![0],
            root_names: vec!["main".into()],
            nodes: vec![
                Node {
                    id: 0,
                    kind: "env".into(),
                    payload: serde_json::json!({
                        "bindings": [
                            ["answer", {"value": 42}],
                            ["peer", {"$ref": 1}],
                            ["ratio", {"value": 3.5}],
                            ["flag", {"value": true}],
                            ["empty", {"value": null}]
                        ]
                    }),
                },
                Node {
                    id: 1,
                    kind: "cell".into(),
                    payload: serde_json::json!({
                        "value": {"value": "hello"}
                    }),
                },
            ],
            modules: vec![ModuleRecord {
                name: "demo.app".into(),
                exports: vec!["main".into()],
                env: Some(0),
                source: Some("app.zio".into()),
                source_text: Some("(module demo.app (export main))".into()),
                doc: Some("Demo module".into()),
            }],
            resources: vec![ResourceRequirement {
                kind: "fs".into(),
                name: "data".into(),
                path: "/data".into(),
            }],
        }
    }

    #[test]
    fn zbw2_image_roundtrip_and_determinism() {
        let img = sample_image();
        img.validate(&ImageLimits::default())
            .expect("sample image valid");

        let bin1 = img.to_zbw2().expect("encode ZBW2 image");
        let bin2 = img.to_zbw2().expect("encode ZBW2 image again");
        assert_eq!(bin1, bin2, "ZBW2 image encoding must be deterministic");
        assert!(is_zbw2_image(&bin1));

        let decoded = Image::from_zbw2(&bin1).expect("decode ZBW2 image");
        assert_eq!(decoded, img);
    }

    #[test]
    fn zbw2_image_rejects_tampered_crc_and_wrong_payload_kind() {
        let mut bin = sample_image().to_zbw2().unwrap();
        let last = bin.len() - 1;
        bin[last] ^= 0xFF;
        assert!(Image::from_zbw2(&bin).is_err());

        let wrong_kind = ContainerBuilder::new(PayloadKind::Bundle, FORMAT_VERSION)
            .add_section(
                section_id::STRING_POOL,
                0,
                3,
                encode_string_pool(&[], None).unwrap(),
            )
            .unwrap()
            .finish()
            .unwrap();
        assert!(Image::from_zbw2(&wrong_kind).is_err());
    }

    #[test]
    fn zbw2_image_enforces_limits_and_version_gate() {
        let img = sample_image();
        let bin = img.to_zbw2().unwrap();
        let tight = ImageLimits {
            max_nodes: 1,
            ..ImageLimits::default()
        };
        assert!(
            Image::from_zbw2_with_limits(&bin, &tight).is_err(),
            "max_nodes=1 must reject 2-node image"
        );

        let mut old = sample_image();
        old.header.format_version = 1;
        let old_bin = old.to_zbw2().unwrap();
        assert!(
            Image::from_zbw2(&old_bin).is_err(),
            "pre-switch format_version=1 must fail validation"
        );
    }

    #[test]
    fn zbw2_image_separates_node_limit_from_large_buffer_and_rejects_extra_critical() {
        // Low max_nodes (4) with a single buffer node containing 70,000 bytes (> 65536).
        let byte_count = 70_000usize;
        let bytes_arr: Vec<serde_json::Value> = (0..byte_count)
            .map(|i| serde_json::Value::Number(serde_json::Number::from((i & 0xFF) as u64)))
            .collect();
        let img = Image {
            header: Header {
                format: FORMAT.into(),
                format_version: FORMAT_VERSION,
                runtime: "0.0.1".into(),
                profile: "desktop".into(),
            },
            roots: vec![0],
            root_names: vec!["bigbuf".into()],
            nodes: vec![Node {
                id: 0,
                kind: "buffer".into(),
                payload: serde_json::json!({ "bytes": bytes_arr }),
            }],
            modules: vec![],
            resources: vec![],
        };
        let bin = img.to_zbw2().expect("encode 70k buffer image");

        // Must succeed with max_nodes = 4 and generous max_bytes
        let low_nodes = ImageLimits {
            max_nodes: 4,
            max_bytes: 2 * 1024 * 1024,
            ..ImageLimits::default()
        };
        let decoded = Image::from_zbw2_with_limits(&bin, &low_nodes)
            .expect("70k-byte buffer must roundtrip under low max_nodes within byte budget");
        assert_eq!(decoded, img);

        // Must fail with diagnostic error when over max_bytes
        let over_bytes = ImageLimits {
            max_nodes: 4,
            max_bytes: bin.len() - 1,
            ..ImageLimits::default()
        };
        let err = Image::from_zbw2_with_limits(&bin, &over_bytes).unwrap_err();
        assert!(
            err.to_string().contains("exceeds limit"),
            "over-budget must return diagnostic error, got: {err}"
        );

        // Inapplicable critical section in ImageSnapshot must fail closed
        let view = ContainerView::parse(&bin, &DecodeLimits::default()).unwrap();
        let mut b = ContainerBuilder::new(PayloadKind::ImageSnapshot, FORMAT_VERSION)
            .with_flags(view.header().flags);
        for s in view.sections() {
            b = b
                .add_section(
                    s.section_id,
                    s.section_flags,
                    s.align_pow2,
                    view.section_bytes(s.section_id).unwrap().to_vec(),
                )
                .unwrap();
        }
        let with_ffi = b
            .add_section(section_id::FFI_MANIFEST, 0, 3, vec![1, 2, 3])
            .unwrap()
            .finish()
            .unwrap();
        assert!(
            Image::from_zbw2(&with_ffi).is_err(),
            "inapplicable FFI_MANIFEST critical section in ImageSnapshot must fail closed"
        );
    }
}
