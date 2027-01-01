//! Canonical ULEB128 / ZigZag SLEB128 primitives and fail-closed cursor.

use alloc::vec::Vec;

use crate::DecodeError;

/// Align `offset` up to a power-of-two boundary `align`.
#[inline]
pub const fn align_up(offset: usize, align: usize) -> Option<usize> {
    let mask = align.wrapping_sub(1);
    match offset.checked_add(mask) {
        Some(v) => Some(v & !mask),
        None => None,
    }
}

/// Encode an unsigned 64-bit integer in canonical ULEB128.
#[inline]
pub fn write_uleb128(out: &mut Vec<u8>, value: u64) {
    if value < 0x80 {
        out.push(value as u8);
        return;
    }
    write_uleb128_multi(out, value);
}

fn write_uleb128_multi(out: &mut Vec<u8>, mut value: u64) {
    loop {
        let mut byte = (value & 0x7F) as u8;
        value >>= 7;
        if value != 0 {
            byte |= 0x80;
        }
        out.push(byte);
        if value == 0 {
            break;
        }
    }
}

/// Encode a signed 64-bit integer using ZigZag + canonical ULEB128.
#[inline]
pub fn write_sleb128(out: &mut Vec<u8>, value: i64) {
    let zz = ((value << 1) ^ (value >> 63)) as u64;
    write_uleb128(out, zz);
}

/// Pad `out` with `0x00` bytes until `out.len()` is a multiple of `align` (power of two).
pub fn write_zero_padding(out: &mut Vec<u8>, align: usize) {
    let rem = out.len() & (align - 1);
    if rem != 0 {
        let pad = align - rem;
        out.resize(out.len() + pad, 0);
    }
}

/// Fail-closed read-only byte cursor with budget checks.
#[derive(Debug, Clone, Copy)]
pub struct Cursor<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Cursor<'a> {
    #[inline]
    pub const fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    #[inline]
    pub const fn position(&self) -> usize {
        self.pos
    }

    #[inline]
    pub const fn remaining(&self) -> usize {
        self.data.len() - self.pos
    }

    #[inline]
    pub fn remaining_slice(&self) -> &'a [u8] {
        &self.data[self.pos..]
    }

    #[inline]
    pub fn slice(&self, start: usize, end: usize) -> &'a [u8] {
        &self.data[start..end]
    }

    /// Verify that `count` fits within `limit` and that at least
    /// `count * min_bytes_per_item` bytes remain in the buffer before allocating.
    #[inline]
    pub fn checked_count(
        &self,
        count: usize,
        limit: usize,
        min_bytes_per_item: usize,
        what: &'static str,
    ) -> Result<usize, DecodeError> {
        if count > limit {
            return Err(DecodeError::LimitExceeded {
                what,
                got: count,
                limit,
            });
        }
        let needed = count
            .checked_mul(min_bytes_per_item)
            .ok_or(DecodeError::LimitExceeded {
                what,
                got: count,
                limit,
            })?;
        if needed > self.remaining() {
            return Err(DecodeError::UnexpectedEof {
                what,
                needed,
                remaining: self.remaining(),
            });
        }
        Ok(count)
    }

    #[inline]
    pub fn read_u8(&mut self) -> Result<u8, DecodeError> {
        if self.pos >= self.data.len() {
            return Err(DecodeError::UnexpectedEof {
                what: "u8",
                needed: 1,
                remaining: 0,
            });
        }
        let b = self.data[self.pos];
        self.pos += 1;
        Ok(b)
    }

    #[inline]
    pub fn read_u16_le(&mut self) -> Result<u16, DecodeError> {
        let bytes = self.read_exact(2, "u16")?;
        Ok(u16::from_le_bytes([bytes[0], bytes[1]]))
    }

    #[inline]
    pub fn read_u32_le(&mut self) -> Result<u32, DecodeError> {
        let bytes = self.read_exact(4, "u32")?;
        Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    #[inline]
    pub fn read_u64_le(&mut self) -> Result<u64, DecodeError> {
        let bytes = self.read_exact(8, "u64")?;
        Ok(u64::from_le_bytes([
            bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        ]))
    }

    #[inline]
    pub fn read_exact(&mut self, len: usize, what: &'static str) -> Result<&'a [u8], DecodeError> {
        let end = self
            .pos
            .checked_add(len)
            .ok_or(DecodeError::UnexpectedEof {
                what,
                needed: len,
                remaining: self.remaining(),
            })?;
        if end > self.data.len() {
            return Err(DecodeError::UnexpectedEof {
                what,
                needed: len,
                remaining: self.remaining(),
            });
        }
        let slice = &self.data[self.pos..end];
        self.pos = end;
        Ok(slice)
    }

    /// Verify that the next `len` bytes are all `0x00` and advance past them.
    pub fn expect_zero_bytes(&mut self, len: usize, what: &'static str) -> Result<(), DecodeError> {
        let bytes = self.read_exact(len, what)?;
        if bytes.iter().any(|&b| b != 0) {
            return Err(DecodeError::NonZeroPadding { what });
        }
        Ok(())
    }

    /// Read a canonical ULEB128 integer (up to 64 bits).
    /// Rejects non-canonical trailing zero bytes and >64-bit overflow.
    #[inline]
    pub fn read_uleb128(&mut self) -> Result<u64, DecodeError> {
        let first = self.read_u8()?;
        if first < 0x80 {
            return Ok(u64::from(first));
        }
        self.read_uleb128_multi(first)
    }

    fn read_uleb128_multi(&mut self, first: u8) -> Result<u64, DecodeError> {
        let mut result = u64::from(first & 0x7F);
        let mut shift: u32 = 7;
        for idx in 1..10 {
            let byte = self.read_u8()?;
            let low = u64::from(byte & 0x7F);
            if idx == 9 && byte > 0x01 {
                return Err(DecodeError::VarintOverflow);
            }
            // Reject non-canonical trailing 0x00 continuation byte (e.g. [0x80, 0x00]).
            if byte == 0 {
                return Err(DecodeError::NonCanonicalVarint);
            }
            result |= low << shift;
            if (byte & 0x80) == 0 {
                return Ok(result);
            }
            shift += 7;
        }
        Err(DecodeError::VarintOverflow)
    }

    #[inline]
    pub fn read_usize(&mut self) -> Result<usize, DecodeError> {
        let v = self.read_uleb128()?;
        usize::try_from(v).map_err(|_| DecodeError::VarintOverflow)
    }

    /// Read a ZigZag-encoded SLEB128 signed 64-bit integer.
    #[inline]
    pub fn read_sleb128(&mut self) -> Result<i64, DecodeError> {
        let zz = self.read_uleb128()?;
        Ok(((zz >> 1) as i64) ^ (-((zz & 1) as i64)))
    }

    #[inline]
    pub fn finish(&self, what: &'static str) -> Result<(), DecodeError> {
        if self.remaining() != 0 {
            return Err(DecodeError::TrailingBytes {
                what,
                remaining: self.remaining(),
            });
        }
        Ok(())
    }
}
