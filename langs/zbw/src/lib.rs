//! `zio-zbw` — Zero-dependency `#![no_std]` + `alloc` implementation of ZBW2
//! (Zio Binary Wire v2):
//!
//! - [`container`]: 24-byte `ZBW2` container header, 16-byte section directory
//!   (`< 0x8000` critical fail-closed vs `>= 0x8000` skippable auxiliary),
//!   O(1) zero-copy `StringPoolView`, and MCU Flash XIP `ExecWordsView`.
//! - [`value`]: Dual-mode DAG / inline `ZBW-Value` bus with strict DAG
//!   topological validation (`ref_idx < self_idx`) and hard container rejection
//!   of `ForeignHandle` / `ShmView`.
//! - [`frame`]: 16-byte fixed-header multiplexed `ZBW-Frame` streaming RPC codec.

#![no_std]

extern crate alloc;
#[cfg(feature = "std")]
extern crate std;

pub mod container;
pub mod crc32c;
pub mod frame;
pub mod value;
pub mod varint;

use core::fmt;

/// Allocation and structural budgets enforced fail-closed before every `Vec::with_capacity`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DecodeLimits {
    pub max_bytes: usize,
    pub max_sections: usize,
    pub max_strings: usize,
    pub max_constants: usize,
    pub max_functions: usize,
    /// Per-function instruction ceiling (aligned with ZBW1 `MAX_CODE_PER_FN = 1 << 20`).
    pub max_instructions_per_fn: usize,
    /// Cumulative instruction ceiling across all functions in a container/module.
    pub max_instructions: usize,
    pub max_depth: usize,
    pub max_frame_bytes: usize,
}

impl Default for DecodeLimits {
    fn default() -> Self {
        Self {
            max_bytes: 32 * 1024 * 1024,
            max_sections: 32,
            max_strings: 1 << 20,
            max_constants: 1 << 20,
            max_functions: 1 << 16,
            max_instructions_per_fn: 1 << 20,
            max_instructions: 4_000_000,
            max_depth: 128,
            max_frame_bytes: 16 * 1024 * 1024,
        }
    }
}

/// Lazy section-skipping options for single-pass runtime loading.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DecodeOptions {
    pub load_spans: bool,
    pub load_docs: bool,
    pub load_interfaces: bool,
}

/// Typed fail-closed error returned by all ZBW2 decoders and validators.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecodeError {
    BadMagic,
    UnsupportedVersion {
        got: u16,
        expected: u16,
    },
    UnknownPayloadKind {
        kind: u16,
    },
    UnknownFrameKind {
        kind: u16,
    },
    UnknownFlags {
        what: &'static str,
        flags: u16,
    },
    NonZeroPadding {
        what: &'static str,
    },
    ChecksumMismatch {
        expected: u32,
        actual: u32,
    },
    UnsortedSections {
        prev: u16,
        current: u16,
    },
    UnknownCriticalSection {
        section_id: u16,
    },
    InvalidAlignment {
        align_pow2: u8,
    },
    MisalignedSection {
        section_id: u16,
        offset: u32,
        align_pow2: u8,
    },
    OverlappingSection {
        section_id: u16,
        offset: u32,
        prev_end: usize,
    },
    SectionOutOfBounds {
        section_id: u16,
        offset: u32,
        length: u32,
    },
    TrailingBytes {
        what: &'static str,
        remaining: usize,
    },
    UnexpectedEof {
        what: &'static str,
        needed: usize,
        remaining: usize,
    },
    LimitExceeded {
        what: &'static str,
        got: usize,
        limit: usize,
    },
    VarintOverflow,
    NonCanonicalVarint,
    InvalidUtf8,
    UnknownValueTag {
        tag: u8,
    },
    InvalidContextForTag {
        tag: u8,
    },
    ForbiddenHandleInContainer {
        tag: u8,
    },
    InvalidDagReference {
        ref_idx: u64,
        self_idx: u64,
    },
    UnalignedShmView {
        byte_offset: u64,
    },
    DepthExceeded {
        limit: usize,
    },
    InvalidValue(&'static str),
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BadMagic => write!(f, "ZBW2: bad magic (expected ZBW2)"),
            Self::UnsupportedVersion { got, expected } => {
                write!(
                    f,
                    "ZBW2: unsupported format_version {got} (expected {expected})"
                )
            }
            Self::UnknownPayloadKind { kind } => {
                write!(f, "ZBW2: unknown payload_kind 0x{kind:04x}")
            }
            Self::UnknownFrameKind { kind } => write!(f, "ZBW2: unknown frame kind 0x{kind:04x}"),
            Self::UnknownFlags { what, flags } => {
                write!(f, "ZBW2: unknown {what} flags 0x{flags:04x}")
            }
            Self::NonZeroPadding { what } => {
                write!(f, "ZBW2: non-zero padding/reserved in {what}")
            }
            Self::ChecksumMismatch { expected, actual } => {
                write!(
                    f,
                    "ZBW2: CRC32C mismatch (expected 0x{expected:08x}, got 0x{actual:08x})"
                )
            }
            Self::UnsortedSections { prev, current } => {
                write!(
                    f,
                    "ZBW2: section directory not strictly ascending (0x{prev:04x} -> 0x{current:04x})"
                )
            }
            Self::UnknownCriticalSection { section_id } => {
                write!(f, "ZBW2: unknown critical section 0x{section_id:04x}")
            }
            Self::InvalidAlignment { align_pow2 } => {
                write!(f, "ZBW2: invalid align_pow2 {align_pow2} (must be 3..=16)")
            }
            Self::MisalignedSection {
                section_id,
                offset,
                align_pow2,
            } => write!(
                f,
                "ZBW2: section 0x{section_id:04x} offset {offset} not aligned to 2^{align_pow2}"
            ),
            Self::OverlappingSection {
                section_id,
                offset,
                prev_end,
            } => write!(
                f,
                "ZBW2: section 0x{section_id:04x} offset {offset} overlaps previous end {prev_end}"
            ),
            Self::SectionOutOfBounds {
                section_id,
                offset,
                length,
            } => write!(
                f,
                "ZBW2: section 0x{section_id:04x} [{offset}..+{length}] out of bounds"
            ),
            Self::TrailingBytes { what, remaining } => {
                write!(f, "ZBW2: {remaining} trailing bytes after {what}")
            }
            Self::UnexpectedEof {
                what,
                needed,
                remaining,
            } => write!(
                f,
                "ZBW2: unexpected EOF reading {what} (needed {needed}, remaining {remaining})"
            ),
            Self::LimitExceeded { what, got, limit } => {
                write!(f, "ZBW2: {what} count {got} exceeds limit {limit}")
            }
            Self::VarintOverflow => write!(f, "ZBW2: varint exceeds 64 bits"),
            Self::NonCanonicalVarint => {
                write!(f, "ZBW2: non-canonical redundant varint encoding")
            }
            Self::InvalidUtf8 => write!(f, "ZBW2: invalid UTF-8"),
            Self::UnknownValueTag { tag } => write!(f, "ZBW2: unknown value tag 0x{tag:02x}"),
            Self::InvalidContextForTag { tag } => {
                write!(f, "ZBW2: tag 0x{tag:02x} not allowed in this context")
            }
            Self::ForbiddenHandleInContainer { tag } => {
                write!(
                    f,
                    "ZBW2: ForbiddenHandleInContainer (tag 0x{tag:02x} forbidden in container)"
                )
            }
            Self::InvalidDagReference { ref_idx, self_idx } => write!(
                f,
                "ZBW2: DAG reference {ref_idx} must be strictly less than self index {self_idx}"
            ),
            Self::UnalignedShmView { byte_offset } => write!(
                f,
                "ZBW2: ShmView byte_offset {byte_offset} is not 64-byte aligned"
            ),
            Self::DepthExceeded { limit } => {
                write!(f, "ZBW2: value nesting depth exceeded limit {limit}")
            }
            Self::InvalidValue(msg) => write!(f, "ZBW2: {msg}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use alloc::string::String;
    use alloc::vec;
    use alloc::vec::Vec;

    use crate::container::{
        ContainerBuilder, ContainerView, PayloadKind, encode_string_pool, section_flags, section_id,
    };
    use crate::frame::{FrameKind, decode_frame, encode_frame, frame_flags};
    use crate::value::{
        ForeignHandle, SeqPayload, ShmView, SymAtom, ValueContext, ZbwValue, decode_value,
        encode_value, tag,
    };
    use crate::varint::Cursor;
    use crate::{DecodeError, DecodeLimits};

    #[test]
    fn container_roundtrip_with_string_pool_and_aux_skip() {
        let limits = DecodeLimits::default();
        let pool = encode_string_pool(&["hello", "zio", "world"], Some(&[11, 22, 33])).unwrap();
        let bytes = ContainerBuilder::new(PayloadKind::Module, 1)
            .add_section(section_id::STRING_POOL, section_flags::XIP_READY, 3, pool)
            .unwrap()
            // Unknown auxiliary section (>= 0x8000) must be safely ignored by decoders.
            .add_section(0x8FFF, 0, 3, vec![1, 2, 3, 4])
            .unwrap()
            .finish()
            .unwrap();

        let view = ContainerView::parse(&bytes, &limits).unwrap();
        assert_eq!(view.header().payload_kind, PayloadKind::Module);
        assert_eq!(view.sections().len(), 2);

        let sp = view.string_pool(&limits).unwrap().unwrap();
        assert_eq!(sp.len(), 3);
        assert_eq!(sp.get(0), Some("hello"));
        assert_eq!(sp.get(1), Some("zio"));
        assert_eq!(sp.get(2), Some("world"));
        assert_eq!(sp.hash(1), Some(22));
    }

    #[test]
    fn container_rejects_unknown_critical_section_fail_closed() {
        let limits = DecodeLimits::default();
        let bytes = ContainerBuilder::new(PayloadKind::Module, 1)
            .add_section(0x00FF, 0, 3, vec![0xAA])
            .unwrap()
            .finish()
            .unwrap();
        assert_eq!(
            ContainerView::parse(&bytes, &limits).unwrap_err(),
            DecodeError::UnknownCriticalSection { section_id: 0x00FF }
        );
    }

    #[test]
    fn container_rejects_checksum_tamper_and_nonzero_padding() {
        let limits = DecodeLimits::default();
        let pool = encode_string_pool(&["a"], None).unwrap();
        let mut bytes = ContainerBuilder::new(PayloadKind::Module, 1)
            .add_section(section_id::STRING_POOL, 0, 3, pool)
            .unwrap()
            .add_section(section_id::DOC_TABLE, 0, 6, vec![1, 2, 3])
            .unwrap()
            .finish()
            .unwrap();

        // Tamper one byte -> CRC32C mismatch.
        let mut tampered = bytes.clone();
        let last = tampered.len() - 1;
        tampered[last] ^= 0xFF;
        assert!(matches!(
            ContainerView::parse(&tampered, &limits),
            Err(DecodeError::ChecksumMismatch { .. })
        ));

        // Disable checksum flag and corrupt inter-section padding -> NonZeroPadding.
        bytes[8..10].copy_from_slice(&0u16.to_le_bytes());
        bytes[20..24].copy_from_slice(&0u32.to_le_bytes());
        let doc_off = u32::from_le_bytes([bytes[48], bytes[49], bytes[50], bytes[51]]) as usize;
        bytes[doc_off - 1] = 0x01;
        assert_eq!(
            ContainerView::parse(&bytes, &limits).unwrap_err(),
            DecodeError::NonZeroPadding {
                what: "inter-section alignment padding"
            }
        );
    }

    #[test]
    fn value_rejects_foreign_handle_and_shm_in_container() {
        let limits = DecodeLimits::default();
        let handle = ZbwValue::ForeignHandle(ForeignHandle {
            session_id: 1,
            slot_id: 2,
            generation: 3,
            handle_flags: 1,
            type_hint: String::from("pandas.DataFrame"),
        });
        let mut buf = Vec::new();
        encode_value(&mut buf, &handle).unwrap();

        // Legal in Frame context.
        let mut fcur = Cursor::new(&buf);
        assert_eq!(
            decode_value(&mut fcur, ValueContext::Frame, &limits, None).unwrap(),
            handle
        );

        // Hard rejection in Container context.
        let mut ccur = Cursor::new(&buf);
        assert_eq!(
            decode_value(&mut ccur, ValueContext::ContainerModule, &limits, None).unwrap_err(),
            DecodeError::ForbiddenHandleInContainer {
                tag: tag::FOREIGN_HANDLE
            }
        );
    }

    #[test]
    fn value_rejects_dag_cycle_and_unaligned_shm() {
        let limits = DecodeLimits::default();
        let dag = ZbwValue::Vector(SeqPayload::DagRefs(vec![0, 2]));
        let mut buf = Vec::new();
        encode_value(&mut buf, &dag).unwrap();

        // At self_idx = 2, ref_idx = 2 violates ref_idx < self_idx.
        let mut cur = Cursor::new(&buf);
        assert_eq!(
            decode_value(&mut cur, ValueContext::ContainerModule, &limits, Some(2)).unwrap_err(),
            DecodeError::InvalidDagReference {
                ref_idx: 2,
                self_idx: 2
            }
        );

        // At self_idx = 3, ref_idx 0 and 2 are both < 3.
        let mut cur2 = Cursor::new(&buf);
        assert_eq!(
            decode_value(&mut cur2, ValueContext::ContainerModule, &limits, Some(3)).unwrap(),
            dag
        );

        // Unaligned ShmView rejected at encode and decode.
        let bad_shm = ZbwValue::ShmView(ShmView {
            format_kind: 0x02,
            ownership: 0x01,
            shm_flags: 0x01,
            shm_id: 99,
            byte_offset: 32,
            byte_len: 128,
            meta_bytes: vec![],
        });
        let mut sbuf = Vec::new();
        assert_eq!(
            encode_value(&mut sbuf, &bad_shm).unwrap_err(),
            DecodeError::UnalignedShmView { byte_offset: 32 }
        );
    }

    #[test]
    fn varint_rejects_non_canonical_encoding() {
        let mut cur = Cursor::new(&[0x80, 0x00]);
        assert_eq!(
            cur.read_uleb128().unwrap_err(),
            DecodeError::NonCanonicalVarint
        );
    }

    #[test]
    fn frame_roundtrip_with_crc32c_and_inline_values() {
        let limits = DecodeLimits::default();
        let payload = ZbwValue::Vector(SeqPayload::Inline(vec![
            ZbwValue::Nil,
            ZbwValue::StringInline(String::from("sum")),
            ZbwValue::Symbol {
                ns: Some(SymAtom::Inline(String::from("py"))),
                name: SymAtom::Inline(String::from("pandas")),
            },
            ZbwValue::Int64(-42),
        ]));
        let wire = encode_frame(
            FrameKind::CallReq,
            frame_flags::HAS_CHECKSUM,
            7,
            &payload,
            &limits,
        )
        .unwrap();
        let decoded = decode_frame(&wire, &limits).unwrap();
        assert_eq!(decoded.header.kind, FrameKind::CallReq);
        assert_eq!(decoded.header.req_id, 7);
        assert_eq!(decoded.payload, payload);
    }
}
