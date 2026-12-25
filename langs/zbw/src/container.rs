//! `ZBW-Container` 24-byte header, 16-byte section directory, `StringPoolView`,
//! and `ExecWordsView` (MCU Flash XIP).

use alloc::vec::Vec;
use core::str;

use crate::crc32c::crc32c;
use crate::varint::{Cursor, align_up, write_zero_padding};
use crate::{DecodeError, DecodeLimits};

pub const MAGIC: [u8; 4] = *b"ZBW2";
pub const FORMAT_VERSION: u16 = 2;
pub const HEADER_SIZE: usize = 24;
pub const SECTION_ENTRY_SIZE: usize = 16;

/// Header flags (`flags: u16 LE`).
pub mod header_flags {
    pub const HAS_SPANS: u16 = 1 << 0;
    pub const HAS_DOCS: u16 = 1 << 1;
    pub const DOCS_STRIPPED: u16 = 1 << 2;
    pub const HAS_CHECKSUM: u16 = 1 << 3;
    pub const HAS_EXEC_WORDS: u16 = 1 << 4;
    pub const HAS_STR_HASHES: u16 = 1 << 5;
    pub const KNOWN_MASK: u16 =
        HAS_SPANS | HAS_DOCS | DOCS_STRIPPED | HAS_CHECKSUM | HAS_EXEC_WORDS | HAS_STR_HASHES;
}

/// Section flags (`section_flags: u16 LE`).
pub mod section_flags {
    pub const XIP_READY: u16 = 1 << 0;
    pub const KNOWN_MASK: u16 = XIP_READY;
}

/// Standard section IDs (`< 0x8000` critical fail-closed; `>= 0x8000` auxiliary skippable).
pub mod section_id {
    pub const AUXILIARY_BIT: u16 = 0x8000;

    // Critical sections (< 0x8000)
    pub const STRING_POOL: u16 = 0x0001;
    pub const CONST_POOL: u16 = 0x0002;
    pub const PROTO_TABLE: u16 = 0x0003;
    pub const BYTECODE: u16 = 0x0004;
    pub const MODULE_META: u16 = 0x0005;
    pub const INTERFACE_TABLE: u16 = 0x0006;
    pub const FFI_MANIFEST: u16 = 0x0007;
    pub const EXEC_WORDS: u16 = 0x0008;
    pub const HEAP_GRAPH: u16 = 0x0009;
    pub const BUNDLE_INDEX: u16 = 0x000A;

    // Auxiliary sections (>= 0x8000)
    pub const SPAN_TABLE: u16 = 0x8001;
    pub const DOC_TABLE: u16 = 0x8002;
    pub const PROFILE_HINTS: u16 = 0x8003;
    pub const LSP_INDEX: u16 = 0x8004;

    #[inline]
    pub const fn is_critical(id: u16) -> bool {
        id < AUXILIARY_BIT
    }

    #[inline]
    pub const fn is_known_critical(id: u16) -> bool {
        matches!(
            id,
            STRING_POOL
                | CONST_POOL
                | PROTO_TABLE
                | BYTECODE
                | MODULE_META
                | INTERFACE_TABLE
                | FFI_MANIFEST
                | EXEC_WORDS
                | HEAP_GRAPH
                | BUNDLE_INDEX
        )
    }
}

/// Container payload kind (`payload_kind: u16 LE`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u16)]
pub enum PayloadKind {
    Module = 0x0001,
    Bundle = 0x0002,
    ImageSnapshot = 0x0003,
    InterfaceOnly = 0x0004,
}

impl PayloadKind {
    pub const fn from_u16(raw: u16) -> Option<Self> {
        match raw {
            0x0001 => Some(Self::Module),
            0x0002 => Some(Self::Bundle),
            0x0003 => Some(Self::ImageSnapshot),
            0x0004 => Some(Self::InterfaceOnly),
            _ => None,
        }
    }
}

/// Decoded 24-byte `ZBW-Container` header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContainerHeader {
    pub format_version: u16,
    pub payload_kind: PayloadKind,
    pub flags: u16,
    pub abi_epoch: u32,
    pub section_count: u32,
    pub payload_checksum: u32,
}

/// Decoded 16-byte section directory entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SectionEntry {
    pub section_id: u16,
    pub section_flags: u16,
    pub align_pow2: u8,
    pub offset: u32,
    pub length: u32,
}

/// Zero-copy validated view over a `ZBW-Container` byte buffer.
#[derive(Debug, Clone)]
pub struct ContainerView<'a> {
    bytes: &'a [u8],
    header: ContainerHeader,
    sections: Vec<SectionEntry>,
}

impl<'a> ContainerView<'a> {
    /// Validate and open a `ZBW-Container` buffer fail-closed.
    pub fn parse(bytes: &'a [u8], limits: &DecodeLimits) -> Result<Self, DecodeError> {
        if bytes.len() > limits.max_bytes {
            return Err(DecodeError::LimitExceeded {
                what: "container bytes",
                got: bytes.len(),
                limit: limits.max_bytes,
            });
        }
        let mut cur = Cursor::new(bytes);
        let magic = cur.read_exact(4, "magic")?;
        if magic != MAGIC {
            return Err(DecodeError::BadMagic);
        }
        let format_version = cur.read_u16_le()?;
        if format_version != FORMAT_VERSION {
            return Err(DecodeError::UnsupportedVersion {
                got: format_version,
                expected: FORMAT_VERSION,
            });
        }
        let raw_kind = cur.read_u16_le()?;
        let payload_kind = PayloadKind::from_u16(raw_kind)
            .ok_or(DecodeError::UnknownPayloadKind { kind: raw_kind })?;
        let flags = cur.read_u16_le()?;
        if (flags & !header_flags::KNOWN_MASK) != 0 {
            return Err(DecodeError::UnknownFlags {
                what: "container header",
                flags,
            });
        }
        let reserved = cur.read_u16_le()?;
        if reserved != 0 {
            return Err(DecodeError::NonZeroPadding {
                what: "header reserved",
            });
        }
        let abi_epoch = cur.read_u32_le()?;
        let section_count = cur.read_u32_le()?;
        let payload_checksum = cur.read_u32_le()?;

        if (flags & header_flags::HAS_CHECKSUM) != 0 {
            let actual = crc32c(&bytes[HEADER_SIZE..]);
            if actual != payload_checksum {
                return Err(DecodeError::ChecksumMismatch {
                    expected: payload_checksum,
                    actual,
                });
            }
        } else if payload_checksum != 0 {
            return Err(DecodeError::NonZeroPadding {
                what: "payload_checksum without HAS_CHECKSUM",
            });
        }

        let count_usize = section_count as usize;
        cur.checked_count(
            count_usize,
            limits.max_sections,
            SECTION_ENTRY_SIZE,
            "sections",
        )?;

        let mut sections = Vec::with_capacity(count_usize);
        let dir_end = HEADER_SIZE + count_usize * SECTION_ENTRY_SIZE;
        let mut prev_id: Option<u16> = None;
        let mut prev_end = dir_end;

        for _ in 0..count_usize {
            let id = cur.read_u16_le()?;
            let sflags = cur.read_u16_le()?;
            let align_pow2 = cur.read_u8()?;
            cur.expect_zero_bytes(3, "section reserved")?;
            let offset = cur.read_u32_le()?;
            let length = cur.read_u32_le()?;

            if (sflags & !section_flags::KNOWN_MASK) != 0 {
                return Err(DecodeError::UnknownFlags {
                    what: "section flags",
                    flags: sflags,
                });
            }
            if let Some(prev) = prev_id
                && id <= prev
            {
                return Err(DecodeError::UnsortedSections { prev, current: id });
            }
            if section_id::is_critical(id) && !section_id::is_known_critical(id) {
                return Err(DecodeError::UnknownCriticalSection { section_id: id });
            }
            if !(3..=16).contains(&align_pow2) {
                return Err(DecodeError::InvalidAlignment { align_pow2 });
            }
            let align = 1usize << align_pow2;
            let off_usize = offset as usize;
            let len_usize = length as usize;
            if (off_usize & (align - 1)) != 0 {
                return Err(DecodeError::MisalignedSection {
                    section_id: id,
                    offset,
                    align_pow2,
                });
            }
            if off_usize < prev_end {
                return Err(DecodeError::OverlappingSection {
                    section_id: id,
                    offset,
                    prev_end,
                });
            }
            let end = off_usize
                .checked_add(len_usize)
                .ok_or(DecodeError::SectionOutOfBounds {
                    section_id: id,
                    offset,
                    length,
                })?;
            if end > bytes.len() {
                return Err(DecodeError::SectionOutOfBounds {
                    section_id: id,
                    offset,
                    length,
                });
            }
            // Verify zero-padding between prev_end and off_usize.
            if bytes[prev_end..off_usize].iter().any(|&b| b != 0) {
                return Err(DecodeError::NonZeroPadding {
                    what: "inter-section alignment padding",
                });
            }
            prev_id = Some(id);
            prev_end = end;
            sections.push(SectionEntry {
                section_id: id,
                section_flags: sflags,
                align_pow2,
                offset,
                length,
            });
        }

        // Verify trailing bytes (must be empty).
        if prev_end != bytes.len() {
            return Err(DecodeError::TrailingBytes {
                what: "container tail",
                remaining: bytes.len() - prev_end,
            });
        }

        Ok(Self {
            bytes,
            header: ContainerHeader {
                format_version,
                payload_kind,
                flags,
                abi_epoch,
                section_count,
                payload_checksum,
            },
            sections,
        })
    }

    #[inline]
    pub const fn header(&self) -> &ContainerHeader {
        &self.header
    }

    #[inline]
    pub fn sections(&self) -> &[SectionEntry] {
        &self.sections
    }

    /// Look up a section payload slice by `section_id` in O(log n) via binary search.
    pub fn section_bytes(&self, id: u16) -> Option<&'a [u8]> {
        let idx = self
            .sections
            .binary_search_by_key(&id, |s| s.section_id)
            .ok()?;
        let entry = self.sections[idx];
        let start = entry.offset as usize;
        let end = start + entry.length as usize;
        Some(&self.bytes[start..end])
    }

    /// Parse `0x0001 STRING_POOL` as a zero-copy O(1) lookup view.
    pub fn string_pool(
        &self,
        limits: &DecodeLimits,
    ) -> Result<Option<StringPoolView<'a>>, DecodeError> {
        match self.section_bytes(section_id::STRING_POOL) {
            Some(raw) => Ok(Some(StringPoolView::parse(raw, limits)?)),
            None => Ok(None),
        }
    }

    /// Parse `0x0008 EXEC_WORDS` as a zero-copy Flash XIP instruction view.
    pub fn exec_words(
        &self,
        limits: &DecodeLimits,
    ) -> Result<Option<ExecWordsView<'a>>, DecodeError> {
        match self.section_bytes(section_id::EXEC_WORDS) {
            Some(raw) => Ok(Some(ExecWordsView::parse(raw, limits)?)),
            None => Ok(None),
        }
    }
}

/// Zero-copy O(1) lookup view over `0x0001 STRING_POOL`.
#[derive(Debug, Clone, Copy)]
pub struct StringPoolView<'a> {
    count: usize,
    offsets_bytes: &'a [u8],
    hashes_bytes: Option<&'a [u8]>,
    data: &'a str,
}

impl<'a> StringPoolView<'a> {
    pub fn parse(raw: &'a [u8], limits: &DecodeLimits) -> Result<Self, DecodeError> {
        let mut cur = Cursor::new(raw);
        let count = cur.read_u32_le()? as usize;
        let pool_flags = cur.read_u32_le()?;
        if (pool_flags & !0x0001) != 0 {
            return Err(DecodeError::NonZeroPadding {
                what: "STRING_POOL pool_flags",
            });
        }
        let has_hashes = (pool_flags & 0x0001) != 0;
        if count > limits.max_strings {
            return Err(DecodeError::LimitExceeded {
                what: "string pool",
                got: count,
                limit: limits.max_strings,
            });
        }
        let offset_entries = count.checked_add(1).ok_or(DecodeError::VarintOverflow)?;
        let offsets_len = offset_entries
            .checked_mul(4)
            .ok_or(DecodeError::VarintOverflow)?;
        let offsets_bytes = cur.read_exact(offsets_len, "STRING_POOL offsets")?;

        let aligned_pos = align_up(cur.position(), 8).ok_or(DecodeError::VarintOverflow)?;
        let pad_len = aligned_pos - cur.position();
        cur.expect_zero_bytes(pad_len, "STRING_POOL offset table padding")?;

        let hashes_bytes = if has_hashes {
            let hlen = count.checked_mul(8).ok_or(DecodeError::VarintOverflow)?;
            Some(cur.read_exact(hlen, "STRING_POOL hashes")?)
        } else {
            None
        };

        let raw_data = cur.remaining_slice();
        // Validate the entire contiguous UTF-8 blob once (SIMD-accelerated in core::str),
        // then verify every offset lands on a UTF-8 char boundary in O(1).
        let data = str::from_utf8(raw_data).map_err(|_| DecodeError::InvalidUtf8)?;

        let mut prev = read_u32_at(offsets_bytes, 0);
        if prev != 0 {
            return Err(DecodeError::InvalidValue(
                "STRING_POOL offsets[0] must be 0",
            ));
        }
        for i in 1..=count {
            let next = read_u32_at(offsets_bytes, i);
            let next_usize = next as usize;
            if next < prev || next_usize > data.len() {
                return Err(DecodeError::InvalidValue(
                    "STRING_POOL non-monotonic or out-of-bounds offset",
                ));
            }
            if !data.is_char_boundary(next_usize) {
                return Err(DecodeError::InvalidUtf8);
            }
            prev = next;
        }
        if (prev as usize) != data.len() {
            return Err(DecodeError::TrailingBytes {
                what: "STRING_POOL data",
                remaining: data.len() - prev as usize,
            });
        }

        Ok(Self {
            count,
            offsets_bytes,
            hashes_bytes,
            data,
        })
    }

    #[inline]
    pub const fn len(&self) -> usize {
        self.count
    }

    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// O(1) zero-copy string lookup (UTF-8 and char boundaries already validated in `parse`).
    #[inline]
    pub fn get(&self, idx: usize) -> Option<&'a str> {
        if idx >= self.count {
            return None;
        }
        let start = read_u32_at(self.offsets_bytes, idx) as usize;
        let end = read_u32_at(self.offsets_bytes, idx + 1) as usize;
        Some(&self.data[start..end])
    }

    /// O(1) optional precomputed XXH3-64 hash lookup.
    pub fn hash(&self, idx: usize) -> Option<u64> {
        let hb = self.hashes_bytes?;
        if idx >= self.count {
            return None;
        }
        let base = idx * 8;
        Some(u64::from_le_bytes([
            hb[base],
            hb[base + 1],
            hb[base + 2],
            hb[base + 3],
            hb[base + 4],
            hb[base + 5],
            hb[base + 6],
            hb[base + 7],
        ]))
    }
}

#[inline]
fn read_u32_at(buf: &[u8], index: usize) -> u32 {
    let base = index * 4;
    u32::from_le_bytes([buf[base], buf[base + 1], buf[base + 2], buf[base + 3]])
}

/// Encode a `0x0001 STRING_POOL` section payload.
pub fn encode_string_pool(
    strings: &[&str],
    hashes: Option<&[u64]>,
) -> Result<Vec<u8>, DecodeError> {
    if let Some(h) = hashes
        && h.len() != strings.len()
    {
        return Err(DecodeError::InvalidValue(
            "STRING_POOL hashes length must match strings length",
        ));
    }
    let offsets_bytes = (strings.len() + 1) * 4;
    let header_and_offsets = 8 + offsets_bytes;
    let aligned = align_up(header_and_offsets, 8).unwrap_or(header_and_offsets);
    let hashes_bytes = if hashes.is_some() {
        strings.len() * 8
    } else {
        0
    };
    let text_bytes: usize = strings.iter().map(|s| s.len()).sum();
    let mut out = Vec::with_capacity(aligned + hashes_bytes + text_bytes);
    out.extend_from_slice(&(strings.len() as u32).to_le_bytes());
    let flags: u32 = u32::from(hashes.is_some());
    out.extend_from_slice(&flags.to_le_bytes());

    let mut offset: u32 = 0;
    out.extend_from_slice(&offset.to_le_bytes());
    for s in strings {
        offset = offset
            .checked_add(s.len() as u32)
            .ok_or(DecodeError::VarintOverflow)?;
        out.extend_from_slice(&offset.to_le_bytes());
    }
    write_zero_padding(&mut out, 8);
    if let Some(h) = hashes {
        for &val in h {
            out.extend_from_slice(&val.to_le_bytes());
        }
    }
    for s in strings {
        out.extend_from_slice(s.as_bytes());
    }
    Ok(out)
}

/// Zero-copy view over `0x0008 EXEC_WORDS` (MCU Flash XIP fixed-width 32-bit instructions).
#[derive(Debug, Clone, Copy)]
pub struct ExecWordsView<'a> {
    isa_profile: u32,
    word_count: usize,
    words_bytes: &'a [u8],
}

impl<'a> ExecWordsView<'a> {
    pub fn parse(raw: &'a [u8], limits: &DecodeLimits) -> Result<Self, DecodeError> {
        let mut cur = Cursor::new(raw);
        let word_count = cur.read_u32_le()? as usize;
        let isa_profile = cur.read_u32_le()?;
        cur.checked_count(word_count, limits.max_instructions, 4, "EXEC_WORDS")?;
        let words_bytes = cur.read_exact(word_count * 4, "EXEC_WORDS")?;
        cur.finish("EXEC_WORDS")?;
        Ok(Self {
            isa_profile,
            word_count,
            words_bytes,
        })
    }

    #[inline]
    pub const fn isa_profile(&self) -> u32 {
        self.isa_profile
    }

    #[inline]
    pub const fn len(&self) -> usize {
        self.word_count
    }

    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.word_count == 0
    }

    #[inline]
    pub fn get(&self, pc: usize) -> Option<u32> {
        if pc >= self.word_count {
            return None;
        }
        Some(read_u32_at(self.words_bytes, pc))
    }
}

/// Deterministic builder for `ZBW-Container` files (sorts sections by `section_id`,
/// inserts zero alignment padding, and computes optional CRC32C).
pub struct ContainerBuilder {
    payload_kind: PayloadKind,
    flags: u16,
    abi_epoch: u32,
    sections: Vec<(u16, u16, u8, Vec<u8>)>,
}

impl ContainerBuilder {
    pub fn new(payload_kind: PayloadKind, abi_epoch: u32) -> Self {
        Self {
            payload_kind,
            flags: header_flags::HAS_CHECKSUM,
            abi_epoch,
            sections: Vec::new(),
        }
    }

    pub fn with_flags(mut self, flags: u16) -> Self {
        self.flags = flags;
        self
    }

    /// Add a section with alignment `1 << align_pow2` (minimum `align_pow2 = 3`, i.e. 8 bytes).
    pub fn add_section(
        mut self,
        id: u16,
        sflags: u16,
        align_pow2: u8,
        data: Vec<u8>,
    ) -> Result<Self, DecodeError> {
        if !(3..=16).contains(&align_pow2) {
            return Err(DecodeError::InvalidAlignment { align_pow2 });
        }
        if self.sections.iter().any(|(existing, ..)| *existing == id) {
            return Err(DecodeError::UnsortedSections {
                prev: id,
                current: id,
            });
        }
        self.sections.push((id, sflags, align_pow2, data));
        Ok(self)
    }

    pub fn finish(mut self) -> Result<Vec<u8>, DecodeError> {
        self.sections.sort_by_key(|(id, ..)| *id);
        let section_count = self.sections.len();
        let dir_end = HEADER_SIZE + section_count * SECTION_ENTRY_SIZE;

        // Compute deterministic aligned offsets for every section.
        let mut cursor_off = dir_end;
        let mut layout = Vec::with_capacity(section_count);
        for (id, sflags, align_pow2, data) in &self.sections {
            let align = 1usize << *align_pow2;
            let aligned = align_up(cursor_off, align).ok_or(DecodeError::VarintOverflow)?;
            let offset_u32 = u32::try_from(aligned).map_err(|_| DecodeError::VarintOverflow)?;
            let len_u32 = u32::try_from(data.len()).map_err(|_| DecodeError::VarintOverflow)?;
            layout.push((*id, *sflags, *align_pow2, offset_u32, len_u32));
            cursor_off = aligned + data.len();
        }

        let mut out = Vec::with_capacity(cursor_off);
        // 24-byte header (checksum patched at the end).
        out.extend_from_slice(&MAGIC);
        out.extend_from_slice(&FORMAT_VERSION.to_le_bytes());
        out.extend_from_slice(&(self.payload_kind as u16).to_le_bytes());
        out.extend_from_slice(&self.flags.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // reserved
        out.extend_from_slice(&self.abi_epoch.to_le_bytes());
        out.extend_from_slice(&(section_count as u32).to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes()); // placeholder checksum

        // 16-byte section directory entries.
        for &(id, sflags, align_pow2, offset, length) in &layout {
            out.extend_from_slice(&id.to_le_bytes());
            out.extend_from_slice(&sflags.to_le_bytes());
            out.push(align_pow2);
            out.extend_from_slice(&[0u8; 3]); // reserved
            out.extend_from_slice(&offset.to_le_bytes());
            out.extend_from_slice(&length.to_le_bytes());
        }

        // Section payloads with zero padding between them.
        for ((_, _, _, data), &(_, _, _, offset, _)) in self.sections.iter().zip(layout.iter()) {
            let target = offset as usize;
            if out.len() < target {
                out.resize(target, 0);
            }
            out.extend_from_slice(data);
        }

        if (self.flags & header_flags::HAS_CHECKSUM) != 0 {
            let cksum = crc32c(&out[HEADER_SIZE..]);
            out[20..24].copy_from_slice(&cksum.to_le_bytes());
        }

        Ok(out)
    }
}
