//! `ZBW-Frame` 16-byte fixed-header streaming RPC frame codec (`:process` backend).

use alloc::vec::Vec;

use crate::crc32c::crc32c;
use crate::value::{ValueContext, ZbwValue, decode_value, encode_value};
use crate::varint::Cursor;
use crate::{DecodeError, DecodeLimits};

pub const FRAME_HEADER_SIZE: usize = 16;

/// Frame header flags (`flags: u16 LE`).
pub mod frame_flags {
    pub const HAS_CHECKSUM: u16 = 1 << 0;
    pub const END_OF_STREAM: u16 = 1 << 1;
    pub const URGENT_CANCEL: u16 = 1 << 2;
    pub const KNOWN_MASK: u16 = HAS_CHECKSUM | END_OF_STREAM | URGENT_CANCEL;
}

/// Standard `ZBW-Frame` message kinds (`kind: u16 LE`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u16)]
pub enum FrameKind {
    Hello = 0x0001,
    HelloAck = 0x0002,
    CallReq = 0x0010,
    CallOk = 0x0011,
    CallErr = 0x0012,
    HandleRelease = 0x0020,
    ShmRelease = 0x0021,
    CancelReq = 0x0030,
    EventPush = 0x0040,
    Close = 0x00FF,
}

impl FrameKind {
    pub const fn from_u16(raw: u16) -> Option<Self> {
        match raw {
            0x0001 => Some(Self::Hello),
            0x0002 => Some(Self::HelloAck),
            0x0010 => Some(Self::CallReq),
            0x0011 => Some(Self::CallOk),
            0x0012 => Some(Self::CallErr),
            0x0020 => Some(Self::HandleRelease),
            0x0021 => Some(Self::ShmRelease),
            0x0030 => Some(Self::CancelReq),
            0x0040 => Some(Self::EventPush),
            0x00FF => Some(Self::Close),
            _ => None,
        }
    }
}

/// Decoded 16-byte `ZBW-Frame` header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameHeader {
    pub frame_len: u32,
    pub kind: FrameKind,
    pub flags: u16,
    pub req_id: u32,
    pub crc32c: u32,
}

/// Complete decoded `ZBW-Frame`.
#[derive(Debug, Clone, PartialEq)]
pub struct Frame {
    pub header: FrameHeader,
    pub payload: ZbwValue,
}

/// Encode a `ZBW-Frame` (16-byte header + `ZBW-Value` payload).
pub fn encode_frame(
    kind: FrameKind,
    flags: u16,
    req_id: u32,
    payload: &ZbwValue,
    limits: &DecodeLimits,
) -> Result<Vec<u8>, DecodeError> {
    if (flags & !frame_flags::KNOWN_MASK) != 0 {
        return Err(DecodeError::UnknownFlags {
            what: "frame header",
            flags,
        });
    }
    let mut body = Vec::new();
    encode_value(&mut body, payload)?;
    if body.len() > limits.max_frame_bytes {
        return Err(DecodeError::LimitExceeded {
            what: "frame payload",
            got: body.len(),
            limit: limits.max_frame_bytes,
        });
    }
    let cksum = if (flags & frame_flags::HAS_CHECKSUM) != 0 {
        crc32c(&body)
    } else {
        0
    };
    let mut out = Vec::with_capacity(FRAME_HEADER_SIZE + body.len());
    out.extend_from_slice(&(body.len() as u32).to_le_bytes());
    out.extend_from_slice(&(kind as u16).to_le_bytes());
    out.extend_from_slice(&flags.to_le_bytes());
    out.extend_from_slice(&req_id.to_le_bytes());
    out.extend_from_slice(&cksum.to_le_bytes());
    out.extend_from_slice(&body);
    Ok(out)
}

/// Decode a single `ZBW-Frame` from `bytes` (fails closed on trailing bytes).
pub fn decode_frame(bytes: &[u8], limits: &DecodeLimits) -> Result<Frame, DecodeError> {
    let mut cur = Cursor::new(bytes);
    let frame_len = cur.read_u32_le()?;
    let raw_kind = cur.read_u16_le()?;
    let kind = FrameKind::from_u16(raw_kind)
        .ok_or(DecodeError::UnknownFrameKind { kind: raw_kind })?;
    let flags = cur.read_u16_le()?;
    if (flags & !frame_flags::KNOWN_MASK) != 0 {
        return Err(DecodeError::UnknownFlags {
            what: "frame header",
            flags,
        });
    }
    let req_id = cur.read_u32_le()?;
    let expected_crc = cur.read_u32_le()?;

    let payload_len = frame_len as usize;
    if payload_len > limits.max_frame_bytes {
        return Err(DecodeError::LimitExceeded {
            what: "frame payload",
            got: payload_len,
            limit: limits.max_frame_bytes,
        });
    }
    let payload_bytes = cur.read_exact(payload_len, "frame payload")?;
    cur.finish("frame")?;

    if (flags & frame_flags::HAS_CHECKSUM) != 0 {
        let actual = crc32c(payload_bytes);
        if actual != expected_crc {
            return Err(DecodeError::ChecksumMismatch {
                expected: expected_crc,
                actual,
            });
        }
    } else if expected_crc != 0 {
        return Err(DecodeError::NonZeroPadding {
            what: "frame crc32c without HAS_CHECKSUM",
        });
    }

    let mut pcur = Cursor::new(payload_bytes);
    let payload = decode_value(&mut pcur, ValueContext::Frame, limits, None)?;
    pcur.finish("frame value payload")?;

    Ok(Frame {
        header: FrameHeader {
            frame_len,
            kind,
            flags,
            req_id,
            crc32c: expected_crc,
        },
        payload,
    })
}
