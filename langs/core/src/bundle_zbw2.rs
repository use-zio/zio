//! ZBW2 (`zio-zbw`) binary codec for [`Bundle`] (`PayloadKind::Bundle` + `BUNDLE_INDEX`).
//!
//! Replaces the ad-hoc `ZB1B` binary header with a CRC32C-verified, aligned `ZBW2`
//! container carrying:
//! - `0x0001 STRING_POOL`: deduplicated UTF-8 string pool (zero-copy on decode)
//! - `0x000A BUNDLE_INDEX`: compact ULEB128-encoded bundle manifest, entry,
//!   modules, optional package lock graph, and optional build provenance.

use std::collections::{BTreeMap, HashMap};

use zio_zbw::container::{
    ContainerBuilder, ContainerView, PayloadKind, StringPoolView, encode_string_pool, header_flags,
    section_id,
};
use zio_zbw::varint::{Cursor, write_uleb128};
use zio_zbw::{DecodeError, DecodeLimits};

use crate::build::BuildInfo;
use crate::bundle::{BUNDLE_FORMAT, BUNDLE_VERSION, Bundle, BundlePack, BundlePackages, EntrySpec};
use crate::error::EvalError;

/// Returns `true` if `bytes` starts with the 4-byte `ZBW2` container magic.
#[inline]
pub fn is_zbw2_bundle(bytes: &[u8]) -> bool {
    bytes.len() >= 4 && bytes[..4] == zio_zbw::container::MAGIC
}

fn zbw_err(err: DecodeError) -> EvalError {
    EvalError::custom(format!("bundle zbw2: {err}"))
}

/// Strings larger than this threshold (typically unique module/entry source texts)
/// skip `HashMap` deduplication to avoid hashing large single-use blobs.
const LARGE_STRING_INTERN_THRESHOLD: usize = 256;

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
        if s.len() > LARGE_STRING_INTERN_THRESHOLD {
            let idx = self.list.len() as u64;
            self.list.push(s);
            return idx;
        }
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
    let idx_usize = usize::try_from(idx)
        .map_err(|_| EvalError::custom("bundle zbw2: string index overflow"))?;
    pool.get(idx_usize).ok_or_else(|| {
        EvalError::custom(format!(
            "bundle zbw2: string pool index {idx} out of bounds"
        ))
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
    usize::try_from(v).map_err(|_| EvalError::custom(format!("bundle zbw2: {what} exceeds usize")))
}

fn write_string_map<'a>(
    out: &mut Vec<u8>,
    map: &'a BTreeMap<String, String>,
    interner: &mut StringInterner<'a>,
) {
    write_uleb128(out, map.len() as u64);
    for (k, v) in map {
        write_uleb128(out, interner.intern(k));
        write_uleb128(out, interner.intern(v));
    }
}

fn read_string_map(
    cur: &mut Cursor<'_>,
    pool: &StringPoolView<'_>,
    limits: &DecodeLimits,
    what: &'static str,
) -> Result<BTreeMap<String, String>, EvalError> {
    let count = read_usize(cur, what)?;
    cur.checked_count(count, limits.max_constants, 2, what)
        .map_err(zbw_err)?;
    let mut map = BTreeMap::new();
    for _ in 0..count {
        let k_sid = cur.read_uleb128().map_err(zbw_err)?;
        let v_sid = cur.read_uleb128().map_err(zbw_err)?;
        map.insert(
            pool_str(pool, k_sid)?.to_owned(),
            pool_str(pool, v_sid)?.to_owned(),
        );
    }
    Ok(map)
}

/// Encode a [`Bundle`] into a deterministic, CRC32C-verified `ZBW2` container
/// (`PayloadKind::Bundle`, `STRING_POOL` + `BUNDLE_INDEX`).
pub fn encode_bundle_zbw2(bundle: &Bundle) -> Result<Vec<u8>, EvalError> {
    let est_strings = 16 + bundle.modules.len() * 2;
    let mut interner = StringInterner::with_capacity(est_strings);
    let mut index_buf = Vec::with_capacity(256 + bundle.modules.len() * 8);

    index_buf.extend_from_slice(&bundle.version.to_le_bytes());
    write_uleb128(&mut index_buf, interner.intern(&bundle.format));

    match &bundle.entry {
        EntrySpec::Source { name, text } => {
            index_buf.push(0);
            write_uleb128(&mut index_buf, interner.intern(name));
            write_uleb128(&mut index_buf, interner.intern(text));
        }
        EntrySpec::Module { name, json } => {
            index_buf.push(1);
            write_uleb128(&mut index_buf, interner.intern(name));
            write_uleb128(&mut index_buf, interner.intern(json));
        }
        EntrySpec::Image {
            name,
            zioge,
            json,
            entry,
        } => {
            index_buf.push(2);
            write_uleb128(&mut index_buf, interner.intern(name));
            write_uleb128(&mut index_buf, interner.intern(zioge));
            write_uleb128(&mut index_buf, interner.intern_opt(json.as_deref()));
            write_uleb128(&mut index_buf, interner.intern(entry));
        }
    }

    write_string_map(&mut index_buf, &bundle.modules, &mut interner);

    match &bundle.packages {
        None => index_buf.push(0),
        Some(pkgs) => {
            index_buf.push(1);
            write_string_map(&mut index_buf, &pkgs.roots, &mut interner);
            write_uleb128(&mut index_buf, pkgs.packs.len() as u64);
            for (key, pack) in &pkgs.packs {
                write_uleb128(&mut index_buf, interner.intern(key));
                write_uleb128(&mut index_buf, interner.intern(&pack.package));
                write_uleb128(&mut index_buf, pack.major);
                write_uleb128(&mut index_buf, interner.intern(&pack.sha256));
                write_string_map(&mut index_buf, &pack.deps, &mut interner);
                write_string_map(&mut index_buf, &pack.modules, &mut interner);
            }
        }
    }

    match &bundle.build {
        None => index_buf.push(0),
        Some(info) => {
            index_buf.push(1);
            write_uleb128(&mut index_buf, interner.intern(&info.version));
            write_uleb128(&mut index_buf, interner.intern(&info.commit));
            write_uleb128(&mut index_buf, interner.intern(&info.git_ref));
            write_uleb128(&mut index_buf, interner.intern(&info.build_time));
            write_uleb128(&mut index_buf, interner.intern(&info.target));
            write_uleb128(&mut index_buf, interner.intern(&info.profile));
        }
    }

    let string_pool_buf = interner.encode_section()?;

    ContainerBuilder::new(PayloadKind::Bundle, bundle.version)
        .with_flags(header_flags::HAS_CHECKSUM)
        .add_section(section_id::STRING_POOL, 0, 3, string_pool_buf)
        .map_err(zbw_err)?
        .add_section(section_id::BUNDLE_INDEX, 0, 3, index_buf)
        .map_err(zbw_err)?
        .finish()
        .map_err(zbw_err)
}

/// Decode a `ZBW2` bundle container into a validated [`Bundle`].
pub fn decode_bundle_zbw2(bytes: &[u8]) -> Result<Bundle, EvalError> {
    decode_bundle_zbw2_with_limits(bytes, &DecodeLimits::default())
}

/// Decode a `ZBW2` bundle container with explicit [`DecodeLimits`].
pub fn decode_bundle_zbw2_with_limits(
    bytes: &[u8],
    limits: &DecodeLimits,
) -> Result<Bundle, EvalError> {
    let view = ContainerView::parse(bytes, limits).map_err(zbw_err)?;
    let hdr = view.header();
    if hdr.payload_kind != PayloadKind::Bundle {
        return Err(EvalError::custom(format!(
            "bundle zbw2: expected Bundle payload, got {:?}",
            hdr.payload_kind
        )));
    }
    if hdr.abi_epoch != BUNDLE_VERSION {
        return Err(EvalError::custom(if hdr.abi_epoch < BUNDLE_VERSION {
            format!(
                "bundle zbw2: bundle ABI epoch {} predates the v0.1 syntax switch                  (ADR-096/097/098); this runtime reads version {BUNDLE_VERSION} only —                  rebuild the application with this toolchain",
                hdr.abi_epoch
            )
        } else {
            format!(
                "bundle zbw2: unsupported bundle ABI epoch {} (expected {BUNDLE_VERSION})",
                hdr.abi_epoch
            )
        }));
    }
    for entry in view.sections() {
        if section_id::is_critical(entry.section_id)
            && !matches!(
                entry.section_id,
                section_id::STRING_POOL | section_id::BUNDLE_INDEX
            )
        {
            return Err(EvalError::custom(format!(
                "bundle zbw2: unsupported critical section 0x{:04x} for Bundle payload",
                entry.section_id
            )));
        }
    }

    let pool = view
        .string_pool(limits)
        .map_err(zbw_err)?
        .ok_or_else(|| EvalError::custom("bundle zbw2: missing critical section STRING_POOL"))?;

    let index_bytes = view
        .section_bytes(section_id::BUNDLE_INDEX)
        .ok_or_else(|| EvalError::custom("bundle zbw2: missing critical section BUNDLE_INDEX"))?;
    let mut cur = Cursor::new(index_bytes);

    let version = cur.read_u32_le().map_err(zbw_err)?;
    let format_sid = cur.read_uleb128().map_err(zbw_err)?;
    let format = pool_str(&pool, format_sid)?.to_owned();
    if format != BUNDLE_FORMAT || version != BUNDLE_VERSION {
        return Err(EvalError::custom(
            if format == BUNDLE_FORMAT && version < BUNDLE_VERSION {
                format!(
                    "bundle payload format version {version} predates the v0.1 syntax switch \
                     (ADR-096/097/098); this runtime reads version {BUNDLE_VERSION} only — \
                     rebuild the application with this toolchain"
                )
            } else {
                format!(
                    "bundle {format:?} v{version} is not supported (this runtime reads {BUNDLE_FORMAT:?} v{BUNDLE_VERSION})"
                )
            },
        ));
    }

    let entry = match cur.read_u8().map_err(zbw_err)? {
        0 => {
            let name_sid = cur.read_uleb128().map_err(zbw_err)?;
            let text_sid = cur.read_uleb128().map_err(zbw_err)?;
            EntrySpec::Source {
                name: pool_str(&pool, name_sid)?.to_owned(),
                text: pool_str(&pool, text_sid)?.to_owned(),
            }
        }
        1 => {
            let name_sid = cur.read_uleb128().map_err(zbw_err)?;
            let json_sid = cur.read_uleb128().map_err(zbw_err)?;
            EntrySpec::Module {
                name: pool_str(&pool, name_sid)?.to_owned(),
                json: pool_str(&pool, json_sid)?.to_owned(),
            }
        }
        2 => {
            let name_sid = cur.read_uleb128().map_err(zbw_err)?;
            let zioge_sid = cur.read_uleb128().map_err(zbw_err)?;
            let json_raw = cur.read_uleb128().map_err(zbw_err)?;
            let entry_sid = cur.read_uleb128().map_err(zbw_err)?;
            EntrySpec::Image {
                name: pool_str(&pool, name_sid)?.to_owned(),
                zioge: pool_str(&pool, zioge_sid)?.to_owned(),
                json: pool_opt_str(&pool, json_raw)?.map(str::to_owned),
                entry: pool_str(&pool, entry_sid)?.to_owned(),
            }
        }
        other => {
            return Err(EvalError::custom(format!(
                "bundle zbw2: unknown entry tag {other}"
            )));
        }
    };

    let modules = read_string_map(&mut cur, &pool, limits, "modules")?;

    let packages = match cur.read_u8().map_err(zbw_err)? {
        0 => None,
        1 => {
            let roots = read_string_map(&mut cur, &pool, limits, "package roots")?;
            let pack_count = read_usize(&mut cur, "pack count")?;
            cur.checked_count(pack_count, limits.max_constants, 6, "packs")
                .map_err(zbw_err)?;
            let mut packs = BTreeMap::new();
            for _ in 0..pack_count {
                let key_sid = cur.read_uleb128().map_err(zbw_err)?;
                let pkg_sid = cur.read_uleb128().map_err(zbw_err)?;
                let major = cur.read_uleb128().map_err(zbw_err)?;
                let sha_sid = cur.read_uleb128().map_err(zbw_err)?;
                let deps = read_string_map(&mut cur, &pool, limits, "pack deps")?;
                let pack_modules = read_string_map(&mut cur, &pool, limits, "pack modules")?;
                packs.insert(
                    pool_str(&pool, key_sid)?.to_owned(),
                    BundlePack {
                        package: pool_str(&pool, pkg_sid)?.to_owned(),
                        major,
                        sha256: pool_str(&pool, sha_sid)?.to_owned(),
                        deps,
                        modules: pack_modules,
                    },
                );
            }
            Some(BundlePackages { roots, packs })
        }
        other => {
            return Err(EvalError::custom(format!(
                "bundle zbw2: invalid packages flag {other}"
            )));
        }
    };

    let build = match cur.read_u8().map_err(zbw_err)? {
        0 => None,
        1 => {
            let version_sid = cur.read_uleb128().map_err(zbw_err)?;
            let commit_sid = cur.read_uleb128().map_err(zbw_err)?;
            let git_ref_sid = cur.read_uleb128().map_err(zbw_err)?;
            let build_time_sid = cur.read_uleb128().map_err(zbw_err)?;
            let target_sid = cur.read_uleb128().map_err(zbw_err)?;
            let profile_sid = cur.read_uleb128().map_err(zbw_err)?;
            Some(BuildInfo {
                version: pool_str(&pool, version_sid)?.to_owned(),
                commit: pool_str(&pool, commit_sid)?.to_owned(),
                git_ref: pool_str(&pool, git_ref_sid)?.to_owned(),
                build_time: pool_str(&pool, build_time_sid)?.to_owned(),
                target: pool_str(&pool, target_sid)?.to_owned(),
                profile: pool_str(&pool, profile_sid)?.to_owned(),
            })
        }
        other => {
            return Err(EvalError::custom(format!(
                "bundle zbw2: invalid build flag {other}"
            )));
        }
    };

    cur.finish("BUNDLE_INDEX").map_err(zbw_err)?;

    Ok(Bundle {
        format,
        version,
        entry,
        modules,
        packages,
        build,
    })
}

impl Bundle {
    /// Encode this bundle into a deterministic, CRC32C-verified `ZBW2` container.
    pub fn encode_zbw2(&self) -> Result<Vec<u8>, EvalError> {
        encode_bundle_zbw2(self)
    }

    /// Decode a `ZBW2` bundle container into a validated [`Bundle`].
    pub fn decode_zbw2(bytes: &[u8]) -> Result<Self, EvalError> {
        decode_bundle_zbw2(bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_bundle() -> Bundle {
        let mut modules = BTreeMap::new();
        modules.insert(
            "demo.math".into(),
            "(module demo.math (export double) (def (double x) (* x 2)))".into(),
        );
        let mut roots = BTreeMap::new();
        roots.insert("util".into(), "util@1".into());
        let mut deps = BTreeMap::new();
        deps.insert("core".into(), "core@1".into());
        let mut pack_mods = BTreeMap::new();
        pack_mods.insert("util.str".into(), "(module util.str)".into());
        let mut packs = BTreeMap::new();
        packs.insert(
            "util@1".into(),
            BundlePack {
                package: "util".into(),
                major: 1,
                sha256: "abc123".into(),
                deps,
                modules: pack_mods,
            },
        );
        Bundle {
            format: BUNDLE_FORMAT.into(),
            version: BUNDLE_VERSION,
            entry: EntrySpec::Source {
                name: "main.zio".into(),
                text: "(+ 1 2)".into(),
            },
            modules,
            packages: Some(BundlePackages { roots, packs }),
            build: Some(BuildInfo {
                version: "0.1.0-rc.3".into(),
                commit: "deadbeef".into(),
                git_ref: "main".into(),
                build_time: "2026-12-25T00:00:00Z".into(),
                target: "x86_64-unknown-linux-gnu".into(),
                profile: "release".into(),
            }),
        }
    }

    #[test]
    fn zbw2_bundle_roundtrip_and_determinism() {
        let b1 = sample_bundle();
        let bytes1 = b1.encode_zbw2().expect("encode ZBW2 bundle");
        let bytes2 = b1.encode_zbw2().expect("encode ZBW2 bundle again");
        assert_eq!(bytes1, bytes2, "ZBW2 bundle encoding must be deterministic");
        assert!(is_zbw2_bundle(&bytes1));

        let decoded = Bundle::decode_zbw2(&bytes1).expect("decode ZBW2 bundle");
        assert_eq!(decoded, b1);

        // Also cover Module and Image entry variants
        let mut b_mod = sample_bundle();
        b_mod.entry = EntrySpec::Module {
            name: "app".into(),
            json: "{}".into(),
        };
        let decoded_mod = Bundle::decode_zbw2(&b_mod.encode_zbw2().unwrap()).unwrap();
        assert_eq!(decoded_mod, b_mod);

        let mut b_img = sample_bundle();
        b_img.entry = EntrySpec::Image {
            name: "snap".into(),
            zioge: "WklPR0U=".into(),
            json: None,
            entry: "main".into(),
        };
        b_img.packages = None;
        b_img.build = None;
        let decoded_img = Bundle::decode_zbw2(&b_img.encode_zbw2().unwrap()).unwrap();
        assert_eq!(decoded_img, b_img);
    }

    #[test]
    fn zbw2_bundle_refuses_pre_switch_version_and_wrong_payload_kind() {
        let mut old = sample_bundle();
        old.version = 1;
        let old_bytes = old.encode_zbw2().expect("encode v1 fixture");
        let err = Bundle::decode_zbw2(&old_bytes).expect_err("v1 bundle must be refused");
        assert!(
            err.to_string().contains("predates"),
            "unexpected err: {err}"
        );

        let wrong_kind = ContainerBuilder::new(PayloadKind::Module, BUNDLE_VERSION)
            .add_section(
                section_id::STRING_POOL,
                0,
                3,
                encode_string_pool(&[], None).unwrap(),
            )
            .unwrap()
            .finish()
            .unwrap();
        assert!(Bundle::decode_zbw2(&wrong_kind).is_err());
    }

    #[test]
    fn zbw2_bundle_rejects_tampered_crc_and_unknown_critical_section() {
        let mut bytes = sample_bundle().encode_zbw2().unwrap();
        let last = bytes.len() - 1;
        bytes[last] ^= 0x55;
        assert!(Bundle::decode_zbw2(&bytes).is_err());

        let bad_critical = ContainerBuilder::new(PayloadKind::Bundle, BUNDLE_VERSION)
            .add_section(0x00FF, 0, 3, vec![1, 2, 3])
            .unwrap()
            .finish()
            .unwrap();
        assert!(Bundle::decode_zbw2(&bad_critical).is_err());
    }

    #[test]
    fn zbw2_bundle_rejects_empty_and_truncated_input() {
        let b = sample_bundle();
        let bytes = b.encode_zbw2().unwrap();
        assert!(is_zbw2_bundle(&bytes));
        assert!(Bundle::decode_zbw2(&[]).is_err());
        assert!(Bundle::decode_zbw2(&bytes[..bytes.len() - 4]).is_err());
        let decoded = Bundle::decode_zbw2(&bytes).expect("decode ZBW2");
        assert_eq!(decoded, b);
    }
}
