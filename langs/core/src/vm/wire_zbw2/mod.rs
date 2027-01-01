//! ZBW2 (`zio-zbw`) direct single-pass binary codec for `ModuleArtifact`.
//!
//! Replaces the intermediate `WireModule` / JSON `WireValue` layer:
//! - Encodes directly from `&ModuleArtifact` into a `ZBW2` container
//!   (`STRING_POOL`, `CONST_POOL`, `PROTO_TABLE`, `BYTECODE`, `MODULE_META`,
//!   plus auxiliary `SPAN_TABLE` and `DOC_TABLE`).
//! - Decodes in a single pass directly into `ModuleArtifact` using zero-copy
//!   `StringPoolView`, DAG-validated `ZBW-Value` constants, typed flat capture
//!   descriptors (zero JSON), and lazy auxiliary section skipping via
//!   `DecodeOptions`.

mod ops;
mod value;

use std::sync::Arc;

use im::Vector;

use zio_zbw::container::{ContainerBuilder, ContainerView, PayloadKind, header_flags, section_id};
use zio_zbw::varint::{Cursor, write_uleb128};
use zio_zbw::{DecodeLimits, DecodeOptions};

use crate::doc::{Doc, DocFormat};
use crate::error::EvalError;

use super::*;
use ops::{decode_instruction, encode_instruction};
use value::{
    StringInterner, constants_numeric_eq, decode_capture, decode_constant_zbw,
    doc_format_from_code, doc_format_to_code, encode_capture, encode_constant_zbw, pool_opt_str,
    pool_str, read_u32, read_usize, zbw_err,
};

/// Returns `true` if `bytes` begins with the 4-byte `ZBW2` container magic.
#[inline]
pub fn is_zbw2(bytes: &[u8]) -> bool {
    bytes.len() >= 4 && bytes[..4] == zio_zbw::container::MAGIC
}

// ─── Public Encoder / Single-Pass Decoder / Zero-Decode Doc Stripper ────

/// Encode a `ModuleArtifact` directly into a deterministic `ZBW2` container
/// (zero intermediate `WireModule` and zero JSON).
pub fn encode_module_zbw2(artifact: &ModuleArtifact) -> Result<Vec<u8>, EvalError> {
    let mut interner = StringInterner::with_capacity(
        artifact.constants.len() / 2 + artifact.functions.len() * 2 + 16,
    );

    // 1. MODULE_META (0x0005)
    let mut meta_buf = Vec::new();
    meta_buf.extend_from_slice(&artifact.version.to_le_bytes());
    write_uleb128(&mut meta_buf, interner.intern(&artifact.name));
    write_uleb128(&mut meta_buf, artifact.entry as u64);
    write_uleb128(
        &mut meta_buf,
        interner.intern_opt(artifact.entry_name.as_deref()),
    );
    write_uleb128(&mut meta_buf, artifact.docs.len() as u64);
    write_uleb128(
        &mut meta_buf,
        interner.intern_opt(artifact.source.as_ref().map(|s| s.text.as_str())),
    );

    // 2. CONST_POOL (0x0002)
    let mut const_buf = Vec::with_capacity(artifact.constants.len() * 4 + 8);
    write_uleb128(&mut const_buf, artifact.constants.len() as u64);
    for c in artifact.constants.iter() {
        encode_constant_zbw(&mut const_buf, c, &artifact.constants, &mut interner)?;
    }

    // 3. PROTO_TABLE (0x0003) + BYTECODE (0x0004)
    let mut proto_buf = Vec::with_capacity(artifact.functions.len() * 24 + 8);
    let mut bytecode_buf = Vec::with_capacity(artifact.functions.len() * 64 + 64);
    write_uleb128(&mut proto_buf, artifact.functions.len() as u64);

    let mut has_spans = false;
    let mut has_fn_docs = false;

    for f in artifact.functions.iter() {
        if !f.debug.is_empty() {
            has_spans = true;
        }
        if f.doc.is_some() {
            has_fn_docs = true;
        }
        write_uleb128(&mut proto_buf, interner.intern_opt(f.name.as_deref()));
        write_uleb128(&mut proto_buf, f.params.len() as u64);
        for p in f.params.iter() {
            write_uleb128(&mut proto_buf, interner.intern(p));
        }
        write_uleb128(&mut proto_buf, interner.intern_opt(f.rest.as_deref()));
        write_uleb128(&mut proto_buf, f.locals as u64);
        write_uleb128(&mut proto_buf, f.state_locals.len() as u64);
        for &sl in f.state_locals.iter() {
            write_uleb128(&mut proto_buf, sl as u64);
        }
        write_uleb128(&mut proto_buf, f.captures.len() as u64);
        for cap in f.captures.iter() {
            encode_capture(&mut proto_buf, cap)?;
        }
        let code_offset = bytecode_buf.len() as u64;
        write_uleb128(&mut proto_buf, code_offset);
        write_uleb128(&mut proto_buf, f.code.len() as u64);
        for instr in f.code.iter() {
            encode_instruction(&mut bytecode_buf, instr, &artifact.slots, &mut interner)?;
        }
    }

    // 4. Optional SPAN_TABLE (0x8001)
    let span_buf = if has_spans {
        let mut buf = Vec::new();
        write_uleb128(&mut buf, artifact.functions.len() as u64);
        for f in artifact.functions.iter() {
            write_uleb128(&mut buf, f.debug.len() as u64);
            for span in f.debug.iter() {
                match span {
                    Some((line, col)) => {
                        buf.push(1);
                        write_uleb128(&mut buf, *line as u64);
                        write_uleb128(&mut buf, *col as u64);
                    }
                    None => buf.push(0),
                }
            }
        }
        Some(buf)
    } else {
        None
    };

    // 5. Optional DOC_TABLE (0x8002)
    let has_docs = !artifact.docs.is_empty() || has_fn_docs;
    let doc_buf = if has_docs {
        let mut buf = Vec::new();
        write_uleb128(&mut buf, artifact.docs.len() as u64);
        for d in artifact.docs.iter() {
            write_uleb128(&mut buf, interner.intern(d.as_str()));
            buf.push(doc_format_to_code(d.format));
        }
        let fn_doc_count = artifact
            .functions
            .iter()
            .filter(|f| f.doc.is_some())
            .count();
        write_uleb128(&mut buf, fn_doc_count as u64);
        for (fn_idx, f) in artifact.functions.iter().enumerate() {
            if let Some(doc_text) = &f.doc {
                write_uleb128(&mut buf, fn_idx as u64);
                write_uleb128(&mut buf, interner.intern(doc_text));
                buf.push(doc_format_to_code(
                    f.doc_format.unwrap_or(DocFormat::Unknown),
                ));
            }
        }
        Some(buf)
    } else {
        None
    };

    // 6. STRING_POOL (0x0001) — finalized after all strings have been interned
    let string_pool_buf = interner.encode_section()?;

    let mut flags = header_flags::HAS_CHECKSUM;
    if has_spans {
        flags |= header_flags::HAS_SPANS;
    }
    if has_docs {
        flags |= header_flags::HAS_DOCS;
    }

    let mut builder = ContainerBuilder::new(PayloadKind::Module, artifact.version)
        .with_flags(flags)
        .add_section(section_id::STRING_POOL, 0, 3, string_pool_buf)
        .map_err(zbw_err)?
        .add_section(section_id::CONST_POOL, 0, 3, const_buf)
        .map_err(zbw_err)?
        .add_section(section_id::PROTO_TABLE, 0, 3, proto_buf)
        .map_err(zbw_err)?
        .add_section(section_id::BYTECODE, 0, 3, bytecode_buf)
        .map_err(zbw_err)?
        .add_section(section_id::MODULE_META, 0, 3, meta_buf)
        .map_err(zbw_err)?;

    if let Some(buf) = span_buf {
        builder = builder
            .add_section(section_id::SPAN_TABLE, 0, 3, buf)
            .map_err(zbw_err)?;
    }
    if let Some(buf) = doc_buf {
        builder = builder
            .add_section(section_id::DOC_TABLE, 0, 3, buf)
            .map_err(zbw_err)?;
    }

    builder.finish().map_err(zbw_err)
}

/// Single-pass direct decoder from a `ZBW2` container into `ModuleArtifact`.
///
/// Honors `opts.load_spans` and `opts.load_docs` for lazy section skipping.
pub fn decode_module_zbw2(
    bytes: &[u8],
    limits: &DecodeLimits,
    opts: DecodeOptions,
) -> Result<ModuleArtifact, EvalError> {
    let view = ContainerView::parse(bytes, limits).map_err(zbw_err)?;
    let hdr = view.header();
    if hdr.payload_kind != PayloadKind::Module {
        return Err(EvalError::custom(format!(
            "zbw2: expected Module payload, got {:?}",
            hdr.payload_kind
        )));
    }
    if hdr.abi_epoch != MODULE_VERSION {
        return Err(EvalError::custom(format!(
            "zbw2: unsupported module ABI epoch {} (expected {MODULE_VERSION})",
            hdr.abi_epoch
        )));
    }
    if (hdr.flags & header_flags::HAS_EXEC_WORDS) != 0 {
        return Err(EvalError::custom(
            "zbw2: EXEC_WORDS flag is not supported by this bytecode loader",
        ));
    }
    for entry in view.sections() {
        if section_id::is_critical(entry.section_id)
            && !matches!(
                entry.section_id,
                section_id::STRING_POOL
                    | section_id::CONST_POOL
                    | section_id::PROTO_TABLE
                    | section_id::BYTECODE
                    | section_id::MODULE_META
            )
        {
            return Err(EvalError::custom(format!(
                "zbw2: unsupported critical section 0x{:04x} for Module payload",
                entry.section_id
            )));
        }
    }

    let pool = view
        .string_pool(limits)
        .map_err(zbw_err)?
        .ok_or_else(|| EvalError::custom("zbw2: missing critical section STRING_POOL"))?;
    let mut decoded_string_bytes: usize = 0;
    let mut charge_str = |s: &str| -> Result<(), EvalError> {
        decoded_string_bytes = decoded_string_bytes
            .checked_add(s.len())
            .ok_or_else(|| EvalError::custom("zbw2: cumulative decoded string bytes overflow"))?;
        if decoded_string_bytes > limits.max_bytes {
            return Err(EvalError::custom(format!(
                "zbw2: cumulative decoded string bytes {decoded_string_bytes} exceeds budget {}",
                limits.max_bytes
            )));
        }
        Ok(())
    };

    // 1. MODULE_META
    let meta_bytes = view
        .section_bytes(section_id::MODULE_META)
        .ok_or_else(|| EvalError::custom("zbw2: missing critical section MODULE_META"))?;
    let mut mcur = Cursor::new(meta_bytes);
    let version = mcur.read_u32_le().map_err(zbw_err)?;
    if version != MODULE_VERSION {
        return Err(EvalError::custom(format!(
            "zbw2: unsupported module version {version} (expected {MODULE_VERSION})"
        )));
    }
    let name_sid = mcur.read_uleb128().map_err(zbw_err)?;
    let name = pool_str(&pool, name_sid)?.to_owned();
    let entry = read_usize(&mut mcur, "entry fn")?;
    let entry_name_raw = mcur.read_uleb128().map_err(zbw_err)?;
    let entry_name = pool_opt_str(&pool, entry_name_raw)?.map(str::to_owned);
    let meta_doc_count = read_usize(&mut mcur, "doc count")?;
    let source_raw = mcur.read_uleb128().map_err(zbw_err)?;
    let source = pool_opt_str(&pool, source_raw)?.map(|text| {
        #[allow(clippy::arc_with_non_send_sync)]
        Arc::new(SourceProvenance::new(text.to_owned()))
    });
    mcur.finish("MODULE_META").map_err(zbw_err)?;

    // 2. CONST_POOL (DAG-validated ZBW-Value)
    let const_bytes = view
        .section_bytes(section_id::CONST_POOL)
        .ok_or_else(|| EvalError::custom("zbw2: missing critical section CONST_POOL"))?;
    let mut ccur = Cursor::new(const_bytes);
    let const_count = read_usize(&mut ccur, "const count")?;
    ccur.checked_count(const_count, limits.max_constants, 1, "constants")
        .map_err(zbw_err)?;
    let mut constants: Vec<Constant> = Vec::with_capacity(const_count);
    let mut deferred_complex: Vec<(usize, Constant, Constant)> = Vec::new();

    for i in 0..const_count {
        let c = decode_constant_zbw(
            &mut ccur,
            &pool,
            limits,
            i,
            &constants,
            &mut deferred_complex,
        )?;
        match &c {
            Constant::String(s) | Constant::Symbol(s) | Constant::Keyword(s) => charge_str(s)?,
            _ => {}
        }
        constants.push(c);
    }
    ccur.finish("CONST_POOL").map_err(zbw_err)?;

    for (slot_idx, re_c, im_c) in deferred_complex {
        let re_idx = match constants
            .iter()
            .position(|c| constants_numeric_eq(c, &re_c))
        {
            Some(idx) => idx,
            None => {
                let idx = constants.len();
                constants.push(re_c);
                idx
            }
        };
        let im_idx = match constants
            .iter()
            .position(|c| constants_numeric_eq(c, &im_c))
        {
            Some(idx) => idx,
            None => {
                let idx = constants.len();
                constants.push(im_c);
                idx
            }
        };
        constants[slot_idx] = Constant::Complex(re_idx, im_idx);
    }

    // 3. PROTO_TABLE + BYTECODE
    let proto_bytes = view
        .section_bytes(section_id::PROTO_TABLE)
        .ok_or_else(|| EvalError::custom("zbw2: missing critical section PROTO_TABLE"))?;
    let bytecode_bytes = view
        .section_bytes(section_id::BYTECODE)
        .ok_or_else(|| EvalError::custom("zbw2: missing critical section BYTECODE"))?;

    let mut pcur = Cursor::new(proto_bytes);
    let fn_count = read_usize(&mut pcur, "function count")?;
    pcur.checked_count(fn_count, limits.max_functions, 8, "functions")
        .map_err(zbw_err)?;

    let mut slots: Vec<GlobalSlot> = Vec::new();
    let mut functions: Vec<FunctionRecord> = Vec::with_capacity(fn_count);
    let mut total_instrs: usize = 0;

    for i in 0..fn_count {
        let fn_name_raw = pcur.read_uleb128().map_err(zbw_err)?;
        let fn_name = pool_opt_str(&pool, fn_name_raw)?.map(str::to_owned);
        if let Some(s) = &fn_name {
            charge_str(s)?;
        }

        let params_len = read_usize(&mut pcur, "params count")?;
        pcur.checked_count(params_len, limits.max_constants, 1, "params")
            .map_err(zbw_err)?;
        let mut params = Vector::new();
        for _ in 0..params_len {
            let pid = pcur.read_uleb128().map_err(zbw_err)?;
            let ps = pool_str(&pool, pid)?;
            charge_str(ps)?;
            params.push_back(ps.to_owned());
        }

        let rest_raw = pcur.read_uleb128().map_err(zbw_err)?;
        let rest = pool_opt_str(&pool, rest_raw)?.map(str::to_owned);
        let locals = read_usize(&mut pcur, "locals count")?;

        let state_locals_len = read_usize(&mut pcur, "state_locals count")?;
        pcur.checked_count(state_locals_len, limits.max_constants, 1, "state_locals")
            .map_err(zbw_err)?;
        let mut state_locals = Vec::with_capacity(state_locals_len);
        for _ in 0..state_locals_len {
            state_locals.push(read_u32(&mut pcur, "state_local")?);
        }

        let captures_len = read_usize(&mut pcur, "captures count")?;
        pcur.checked_count(captures_len, limits.max_constants, 2, "captures")
            .map_err(zbw_err)?;
        let mut captures = Vector::new();
        for _ in 0..captures_len {
            captures.push_back(decode_capture(&mut pcur)?);
        }

        let code_offset = read_usize(&mut pcur, "code offset")?;
        let code_len = read_usize(&mut pcur, "code length")?;
        if code_offset > bytecode_bytes.len() {
            return Err(EvalError::custom(format!(
                "zbw2: function[{i}] code_offset {code_offset} out of bounds"
            )));
        }
        if code_len > limits.max_instructions_per_fn {
            return Err(EvalError::custom(format!(
                "zbw2: function[{i}] code length {code_len} exceeds per-function limit {}",
                limits.max_instructions_per_fn
            )));
        }
        total_instrs = total_instrs
            .checked_add(code_len)
            .ok_or_else(|| EvalError::custom("zbw2: total instruction count overflow"))?;
        if total_instrs > limits.max_instructions {
            return Err(EvalError::custom(format!(
                "zbw2: total instructions {total_instrs} exceeds limit {}",
                limits.max_instructions
            )));
        }

        let mut bcur = Cursor::new(&bytecode_bytes[code_offset..]);
        bcur.checked_count(
            code_len,
            limits.max_instructions_per_fn.min(limits.max_instructions),
            1,
            "function code",
        )
        .map_err(zbw_err)?;
        let mut code = Vec::with_capacity(code_len);
        for _ in 0..code_len {
            code.push(decode_instruction(&mut bcur, &pool, &mut slots, limits)?);
        }

        let record = FunctionRecord {
            name: fn_name,
            params,
            rest,
            locals,
            state_locals,
            captures,
            code: code.into_boxed_slice(),
            debug: Vector::new(),
            doc: None,
            doc_format: None,
        };
        validate_declarations(&record)?;
        functions.push(record);
    }
    pcur.finish("PROTO_TABLE").map_err(zbw_err)?;

    // 4. Optional SPAN_TABLE (0x8001) — skipped completely when !opts.load_spans
    if opts.load_spans
        && let Some(span_bytes) = view.section_bytes(section_id::SPAN_TABLE)
    {
        let mut scur = Cursor::new(span_bytes);
        let span_fn_count = read_usize(&mut scur, "span function count")?;
        if span_fn_count != functions.len() {
            return Err(EvalError::custom(format!(
                "zbw2: SPAN_TABLE function count {span_fn_count} != {}",
                functions.len()
            )));
        }
        for record in functions.iter_mut() {
            let dlen = read_usize(&mut scur, "debug span count")?;
            scur.checked_count(dlen, limits.max_instructions, 1, "debug spans")
                .map_err(zbw_err)?;
            let mut dbg = Vector::new();
            for _ in 0..dlen {
                match scur.read_u8().map_err(zbw_err)? {
                    0 => dbg.push_back(None),
                    1 => {
                        let line = read_usize(&mut scur, "span line")?;
                        let col = read_usize(&mut scur, "span col")?;
                        dbg.push_back(Some((line, col)));
                    }
                    other => {
                        return Err(EvalError::custom(format!("zbw2: invalid span tag {other}")));
                    }
                }
            }
            record.debug = dbg;
        }
        scur.finish("SPAN_TABLE").map_err(zbw_err)?;
    }

    // 5. Optional DOC_TABLE (0x8002) — skipped completely when !opts.load_docs
    let docs: Vec<Doc> = if opts.load_docs
        && let Some(doc_bytes) = view.section_bytes(section_id::DOC_TABLE)
    {
        let mut dcur = Cursor::new(doc_bytes);
        let mod_doc_count = read_usize(&mut dcur, "module doc count")?;
        if mod_doc_count != meta_doc_count {
            return Err(EvalError::custom(format!(
                "zbw2: DOC_TABLE doc count {mod_doc_count} != MODULE_META {meta_doc_count}"
            )));
        }
        dcur.checked_count(mod_doc_count, limits.max_constants, 2, "module docs")
            .map_err(zbw_err)?;
        let mut out_docs = Vec::with_capacity(mod_doc_count);
        for _ in 0..mod_doc_count {
            let sid = dcur.read_uleb128().map_err(zbw_err)?;
            let fmt = doc_format_from_code(dcur.read_u8().map_err(zbw_err)?)?;
            out_docs.push(Doc::new(pool_str(&pool, sid)?.to_owned(), fmt));
        }

        let fn_doc_count = read_usize(&mut dcur, "fn doc count")?;
        dcur.checked_count(fn_doc_count, functions.len(), 3, "fn docs")
            .map_err(zbw_err)?;
        for _ in 0..fn_doc_count {
            let fn_idx = read_usize(&mut dcur, "fn doc fn_idx")?;
            let sid = dcur.read_uleb128().map_err(zbw_err)?;
            let fmt = doc_format_from_code(dcur.read_u8().map_err(zbw_err)?)?;
            let target = functions.get_mut(fn_idx).ok_or_else(|| {
                EvalError::custom(format!("zbw2: DOC_TABLE fn_idx {fn_idx} out of bounds"))
            })?;
            target.doc = Some(pool_str(&pool, sid)?.to_owned());
            target.doc_format = match fmt {
                DocFormat::Unknown => None,
                other => Some(other),
            };
        }
        dcur.finish("DOC_TABLE").map_err(zbw_err)?;
        out_docs
    } else {
        // ADR-080: stripped or skipped docs retain empty slot markers so
        // Attach*Doc(idx) instructions remain index-valid.
        if meta_doc_count > limits.max_constants {
            return Err(EvalError::custom(format!(
                "zbw2: doc_count {meta_doc_count} exceeds limit {}",
                limits.max_constants
            )));
        }
        (0..meta_doc_count)
            .map(|_| Doc::new(String::new(), DocFormat::Unknown))
            .collect()
    };

    if entry >= functions.len() {
        return Err(EvalError::invalid_form(format!(
            "zbw2: entry function index {entry} out of range"
        )));
    }
    for record in functions.iter() {
        validate_function(
            record,
            functions.len(),
            constants.len(),
            slots.len(),
            docs.len(),
        )?;
    }

    Ok(ModuleArtifact {
        version,
        name,
        entry,
        functions: functions.into_boxed_slice(),
        constants: constants.into_boxed_slice(),
        docs: docs.into_boxed_slice(),
        entry_name,
        source,
        slots,
        #[cfg(all(feature = "jit", target_arch = "x86_64", unix))]
        jit_cache: std::cell::RefCell::new(crate::vm::jit::ModuleJitCache::default()),
    })
}

/// Zero-decode O(retained_bytes) section-level documentation strip for `ZBW2` containers: drops
/// `0x8002 DOC_TABLE` verbatim without decoding bytecode or constants, sets
/// `DOCS_STRIPPED`, clears `HAS_DOCS`, and recomputes CRC32C.
pub fn strip_zbw2_docs(bytes: &[u8]) -> Result<Vec<u8>, EvalError> {
    let view = ContainerView::parse(bytes, &DecodeLimits::default()).map_err(zbw_err)?;
    let hdr = view.header();
    let new_flags = (hdr.flags & !header_flags::HAS_DOCS) | header_flags::DOCS_STRIPPED;

    let mut builder = ContainerBuilder::new(hdr.payload_kind, hdr.abi_epoch).with_flags(new_flags);
    for entry in view.sections() {
        if entry.section_id == section_id::DOC_TABLE {
            continue;
        }
        let body = view
            .section_bytes(entry.section_id)
            .ok_or_else(|| EvalError::custom("zbw2: section missing during doc strip"))?;
        builder = builder
            .add_section(
                entry.section_id,
                entry.section_flags,
                entry.align_pow2,
                body.to_vec(),
            )
            .map_err(zbw_err)?;
    }
    builder.finish().map_err(zbw_err)
}

impl ModuleArtifact {
    /// Encode this artifact directly into deterministic `ZBW2` binary bytes.
    pub fn to_wire_zbw2(&self) -> Result<Vec<u8>, EvalError> {
        encode_module_zbw2(self)
    }

    /// Decode a `ZBW2` binary buffer directly into a `ModuleArtifact` with full
    /// spans and docs loaded.
    pub fn from_wire_zbw2(bytes: &[u8]) -> Result<Self, EvalError> {
        decode_module_zbw2(
            bytes,
            &DecodeLimits::default(),
            DecodeOptions {
                load_spans: true,
                load_docs: true,
                load_interfaces: true,
            },
        )
    }

    /// Decode a `ZBW2` binary buffer with explicit lazy section-skipping options.
    pub fn from_wire_zbw2_with_options(
        bytes: &[u8],
        opts: DecodeOptions,
    ) -> Result<Self, EvalError> {
        decode_module_zbw2(bytes, &DecodeLimits::default(), opts)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zbw2_core_prelude_roundtrip_and_determinism() {
        let orig = ModuleArtifact::from_wire_bin(crate::core_artifact_zbw1())
            .expect("decode embedded core ZBW1");

        let bin1 = orig.to_wire_zbw2().expect("encode ZBW2");
        let bin2 = orig.to_wire_zbw2().expect("encode ZBW2 again");
        assert_eq!(bin1, bin2, "ZBW2 encoding must be byte-exact deterministic");
        assert!(is_zbw2(&bin1));

        let decoded = ModuleArtifact::from_wire_zbw2(&bin1).expect("decode ZBW2");
        assert_eq!(decoded.version, orig.version);
        assert_eq!(decoded.name, orig.name);
        assert_eq!(decoded.entry, orig.entry);
        assert_eq!(decoded.entry_name, orig.entry_name);
        assert_eq!(decoded.functions.len(), orig.functions.len());
        assert_eq!(decoded.constants.len(), orig.constants.len());
        assert_eq!(decoded.docs.len(), orig.docs.len());
        assert_eq!(decoded.slots.len(), orig.slots.len());

        // Re-encoding the decoded artifact must be byte-for-byte identical.
        let bin3 = decoded.to_wire_zbw2().expect("re-encode decoded ZBW2");
        assert_eq!(bin1, bin3, "ZBW2 decode -> re-encode must be a fixed point");
    }

    #[test]
    fn zbw2_lazy_decode_options_skip_spans_and_docs() {
        let orig = ModuleArtifact::from_wire_bin(crate::core_artifact_zbw1())
            .expect("decode embedded core ZBW1");
        let bin = orig.to_wire_zbw2().expect("encode ZBW2");

        let fast = ModuleArtifact::from_wire_zbw2_with_options(
            &bin,
            DecodeOptions {
                load_spans: false,
                load_docs: false,
                load_interfaces: false,
            },
        )
        .expect("lazy decode ZBW2");

        assert!(
            fast.functions.iter().all(|f| f.debug.is_empty()),
            "load_spans=false must skip SPAN_TABLE"
        );
        assert!(
            fast.functions.iter().all(|f| f.doc.is_none()),
            "load_docs=false must skip function docs"
        );
        assert_eq!(
            fast.docs.len(),
            orig.docs.len(),
            "doc slot count must be preserved when DOC_TABLE is skipped"
        );
        assert!(
            fast.docs.iter().all(|d| d.as_str().is_empty()),
            "skipped module docs must use empty marker slots"
        );
    }

    #[test]
    fn zbw2_strip_docs_drops_section_and_recomputes_crc() {
        let orig = ModuleArtifact::from_wire_bin(crate::core_artifact_zbw1())
            .expect("decode embedded core ZBW1");
        let bin = orig.to_wire_zbw2().expect("encode ZBW2");
        let stripped = strip_zbw2_docs(&bin).expect("strip ZBW2 docs");

        let view = ContainerView::parse(&stripped, &DecodeLimits::default())
            .expect("stripped container must have valid CRC32C");
        assert!(view.section_bytes(section_id::DOC_TABLE).is_none());
        assert_ne!(view.header().flags & header_flags::DOCS_STRIPPED, 0);
        assert_eq!(view.header().flags & header_flags::HAS_DOCS, 0);

        let decoded = ModuleArtifact::from_wire_zbw2(&stripped).expect("decode stripped ZBW2");
        assert_eq!(decoded.functions.len(), orig.functions.len());
        assert!(decoded.functions.iter().all(|f| f.doc.is_none()));
        assert!(decoded.docs.iter().all(|d| d.as_str().is_empty()));
    }

    #[test]
    fn zbw2_rejects_tampered_crc_and_unknown_critical_section() {
        let orig = ModuleArtifact::from_wire_bin(crate::core_artifact_zbw1())
            .expect("decode embedded core ZBW1");
        let mut tampered = orig.to_wire_zbw2().expect("encode ZBW2");
        let last = tampered.len() - 1;
        tampered[last] ^= 0xFF;
        assert!(
            ModuleArtifact::from_wire_zbw2(&tampered).is_err(),
            "tampered CRC32C must fail closed"
        );

        let bad_critical = ContainerBuilder::new(PayloadKind::Module, MODULE_VERSION)
            .add_section(0x00FF, 0, 3, vec![1, 2, 3])
            .unwrap()
            .finish()
            .unwrap();
        assert!(
            ModuleArtifact::from_wire_zbw2(&bad_critical).is_err(),
            "unknown critical section < 0x8000 must fail closed"
        );
    }

    #[test]
    fn zbw2_module_rejects_wrong_abi_wrong_payload_and_inapplicable_critical_sections() {
        let orig = ModuleArtifact::from_wire_bin(crate::core_artifact_zbw1())
            .expect("decode embedded core ZBW1");
        let valid = orig.to_wire_zbw2().expect("encode ZBW2");
        let view = ContainerView::parse(&valid, &DecodeLimits::default()).expect("parse valid");

        // Helper: rebuild container with modified payload_kind, abi_epoch, or extra section.
        let rebuild = |kind: PayloadKind, abi: u32, extra_sec: Option<(u16, Vec<u8>)>| -> Vec<u8> {
            let mut b = ContainerBuilder::new(kind, abi).with_flags(view.header().flags);
            for s in view.sections() {
                let body = view.section_bytes(s.section_id).unwrap().to_vec();
                b = b
                    .add_section(s.section_id, s.section_flags, s.align_pow2, body)
                    .unwrap();
            }
            if let Some((sid, body)) = extra_sec {
                b = b.add_section(sid, 0, 3, body).unwrap();
            }
            b.finish().unwrap()
        };

        // 1. Wrong ABI epoch rejected
        let bad_abi = rebuild(PayloadKind::Module, MODULE_VERSION + 1, None);
        assert!(
            ModuleArtifact::from_wire_zbw2(&bad_abi).is_err(),
            "wrong ABI epoch must fail closed"
        );

        // 2. Wrong payload kind rejected
        let bad_kind = rebuild(PayloadKind::Bundle, MODULE_VERSION, None);
        assert!(
            ModuleArtifact::from_wire_zbw2(&bad_kind).is_err(),
            "wrong payload_kind must fail closed"
        );

        // 3. Inapplicable/unimplemented critical sections rejected
        for sid in [
            section_id::INTERFACE_TABLE,
            section_id::FFI_MANIFEST,
            section_id::EXEC_WORDS,
            section_id::HEAP_GRAPH,
            section_id::BUNDLE_INDEX,
            0x00FE,
        ] {
            let with_extra = rebuild(
                PayloadKind::Module,
                MODULE_VERSION,
                Some((sid, vec![1, 2, 3])),
            );
            let err = ModuleArtifact::from_wire_zbw2(&with_extra).unwrap_err();
            let msg = err.to_string();
            assert!(
                msg.contains("critical section"),
                "section 0x{sid:04x} should fail as unsupported critical section, got: {msg}"
            );
        }

        // 4. Legal auxiliary section (>= 0x8000) is skipped cleanly
        let with_aux = rebuild(
            PayloadKind::Module,
            MODULE_VERSION,
            Some((section_id::PROFILE_HINTS, vec![0xAA, 0xBB, 0xCC])),
        );
        let decoded = ModuleArtifact::from_wire_zbw2(&with_aux)
            .expect("legal auxiliary section must be skipped");
        assert_eq!(decoded.functions.len(), orig.functions.len());
    }

    #[test]
    fn zbw2_module_enforces_preallocation_limits_and_shared_pool_budget() {
        let orig = ModuleArtifact::from_wire_bin(crate::core_artifact_zbw1())
            .expect("decode embedded core ZBW1");
        let bin = orig.to_wire_zbw2().expect("encode ZBW2");
        let opts = DecodeOptions {
            load_spans: true,
            load_docs: true,
            load_interfaces: true,
        };

        // Exact function count boundary passes, boundary - 1 fails
        let exact_fn = DecodeLimits {
            max_functions: orig.functions.len(),
            ..DecodeLimits::default()
        };
        assert!(decode_module_zbw2(&bin, &exact_fn, opts).is_ok());
        let over_fn = DecodeLimits {
            max_functions: orig.functions.len() - 1,
            ..DecodeLimits::default()
        };
        assert!(decode_module_zbw2(&bin, &over_fn, opts).is_err());

        // Per-function instruction boundary passes, max - 1 fails
        let max_fn_code = orig.functions.iter().map(|f| f.code.len()).max().unwrap();
        let exact_per_fn = DecodeLimits {
            max_instructions_per_fn: max_fn_code,
            ..DecodeLimits::default()
        };
        assert!(decode_module_zbw2(&bin, &exact_per_fn, opts).is_ok());
        let over_per_fn = DecodeLimits {
            max_instructions_per_fn: max_fn_code - 1,
            ..DecodeLimits::default()
        };
        assert!(decode_module_zbw2(&bin, &over_per_fn, opts).is_err());

        // Total instruction boundary passes, total - 1 fails
        let total_code: usize = orig.functions.iter().map(|f| f.code.len()).sum();
        let exact_total = DecodeLimits {
            max_instructions: total_code,
            ..DecodeLimits::default()
        };
        assert!(decode_module_zbw2(&bin, &exact_total, opts).is_ok());
        let over_total = DecodeLimits {
            max_instructions: total_code - 1,
            ..DecodeLimits::default()
        };
        assert!(decode_module_zbw2(&bin, &over_total, opts).is_err());

        // Shared string pool amplification: one 4 KiB string referenced 64 times -> 256 KiB decoded
        // inside a ~4.5 KiB container, rejected when max_bytes = 64 KiB.
        let big_str = "A".repeat(4096);
        let amp_artifact = ModuleArtifact {
            version: MODULE_VERSION,
            name: "amp".to_owned(),
            entry: 0,
            functions: vec![FunctionRecord {
                name: Some("entry".to_owned()),
                params: Vector::new(),
                rest: None,
                locals: 0,
                state_locals: Vec::new(),
                captures: Vector::new(),
                code: vec![Instruction::Return].into_boxed_slice(),
                debug: Vector::new(),
                doc: None,
                doc_format: None,
            }]
            .into_boxed_slice(),
            constants: (0..64)
                .map(|_| Constant::String(big_str.clone()))
                .collect::<Vec<_>>()
                .into_boxed_slice(),
            docs: Vec::new().into_boxed_slice(),
            entry_name: None,
            source: None,
            slots: Vec::new(),
            #[cfg(all(feature = "jit", target_arch = "x86_64", unix))]
            jit_cache: std::cell::RefCell::new(crate::vm::jit::ModuleJitCache::default()),
        };
        let amp_bin = amp_artifact.to_wire_zbw2().expect("encode amp module");
        assert!(
            amp_bin.len() < 8192,
            "container stays tiny via STRING_POOL dedup"
        );
        let tight_bytes = DecodeLimits {
            max_bytes: 64 * 1024,
            ..DecodeLimits::default()
        };
        let err = decode_module_zbw2(&amp_bin, &tight_bytes, opts).unwrap_err();
        assert!(
            err.to_string().contains("cumulative decoded string bytes"),
            "shared string pool amplification must be caught: {err}"
        );
    }
}
