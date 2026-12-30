//! Pure zero-dependency Castagnoli CRC32C (`0x82F63B78`) with hardware
//! acceleration (x86_64 SSE4.2 / aarch64 CRC) and `#![no_std]` slicing-by-8 fallback.

const POLY: u32 = 0x82F6_3B78;

const fn make_tables() -> [[u32; 256]; 8] {
    let mut tables = [[0u32; 256]; 8];
    let mut i = 0usize;
    while i < 256 {
        let mut crc = i as u32;
        let mut bit = 0;
        while bit < 8 {
            if (crc & 1) != 0 {
                crc = (crc >> 1) ^ POLY;
            } else {
                crc >>= 1;
            }
            bit += 1;
        }
        tables[0][i] = crc;
        i += 1;
    }

    let mut t = 1usize;
    while t < 8 {
        let mut j = 0usize;
        while j < 256 {
            let prev = tables[t - 1][j];
            tables[t][j] = (prev >> 8) ^ tables[0][(prev & 0xFF) as usize];
            j += 1;
        }
        t += 1;
    }
    tables
}

static TABLES: [[u32; 256]; 8] = make_tables();

/// Pure safe `#![no_std]` slicing-by-8 Castagnoli CRC32C.
pub fn crc32c_software(bytes: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    let (chunks, remainder) = bytes.as_chunks::<8>();

    for chunk in chunks {
        let lo = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]) ^ crc;
        let hi = u32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]);
        crc = TABLES[7][(lo & 0xFF) as usize]
            ^ TABLES[6][((lo >> 8) & 0xFF) as usize]
            ^ TABLES[5][((lo >> 16) & 0xFF) as usize]
            ^ TABLES[4][(lo >> 24) as usize]
            ^ TABLES[3][(hi & 0xFF) as usize]
            ^ TABLES[2][((hi >> 8) & 0xFF) as usize]
            ^ TABLES[1][((hi >> 16) & 0xFF) as usize]
            ^ TABLES[0][(hi >> 24) as usize];
    }

    for &b in remainder {
        let idx = ((crc ^ u32::from(b)) & 0xFF) as usize;
        crc = (crc >> 8) ^ TABLES[0][idx];
    }
    !crc
}

#[cfg(all(
    target_arch = "x86_64",
    any(target_feature = "sse4.2", feature = "std")
))]
#[target_feature(enable = "sse4.2")]
unsafe fn crc32c_sse42(bytes: &[u8]) -> u32 {
    use core::arch::x86_64::{_mm_crc32_u8, _mm_crc32_u64};

    let mut crc: u64 = 0xFFFF_FFFF;
    let (chunks, remainder) = bytes.as_chunks::<8>();
    for chunk in chunks {
        crc = _mm_crc32_u64(crc, u64::from_le_bytes(*chunk));
    }
    let mut crc32 = crc as u32;
    for &b in remainder {
        crc32 = _mm_crc32_u8(crc32, b);
    }
    !crc32
}

#[cfg(all(target_arch = "aarch64", any(target_feature = "crc", feature = "std")))]
#[target_feature(enable = "crc")]
unsafe fn crc32c_aarch64(bytes: &[u8]) -> u32 {
    use core::arch::aarch64::{__crc32cb, __crc32cd};

    let mut crc: u32 = 0xFFFF_FFFF;
    let (chunks, remainder) = bytes.as_chunks::<8>();
    for chunk in chunks {
        crc = __crc32cd(crc, u64::from_le_bytes(*chunk));
    }
    for &b in remainder {
        crc = __crc32cb(crc, b);
    }
    !crc
}

/// Compute the Castagnoli CRC32C checksum over `bytes`.
///
/// Uses hardware CRC32C instructions when available (x86_64 SSE4.2 or aarch64 CRC,
/// via compile-time `target_feature` or runtime detection when the `std` feature is
/// enabled), falling back to pure `#![no_std]` slicing-by-8 everywhere else.
#[inline]
pub fn crc32c(bytes: &[u8]) -> u32 {
    #[cfg(all(target_arch = "x86_64", target_feature = "sse4.2"))]
    unsafe {
        crc32c_sse42(bytes)
    }
    #[cfg(all(
        target_arch = "x86_64",
        not(target_feature = "sse4.2"),
        feature = "std"
    ))]
    {
        if std::arch::is_x86_feature_detected!("sse4.2") {
            return unsafe { crc32c_sse42(bytes) };
        }
    }
    #[cfg(all(target_arch = "aarch64", target_feature = "crc"))]
    unsafe {
        crc32c_aarch64(bytes)
    }
    #[cfg(all(target_arch = "aarch64", not(target_feature = "crc"), feature = "std"))]
    {
        if std::arch::is_aarch64_feature_detected!("crc") {
            return unsafe { crc32c_aarch64(bytes) };
        }
    }
    #[cfg(not(any(
        all(target_arch = "x86_64", target_feature = "sse4.2"),
        all(target_arch = "aarch64", target_feature = "crc")
    )))]
    {
        crc32c_software(bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::{TABLES, crc32c, crc32c_software};

    fn crc32c_ref(bytes: &[u8]) -> u32 {
        let mut crc = 0xFFFF_FFFFu32;
        for &b in bytes {
            let idx = ((crc ^ u32::from(b)) & 0xFF) as usize;
            crc = (crc >> 8) ^ TABLES[0][idx];
        }
        !crc
    }

    #[test]
    fn crc32c_standard_check_value() {
        // RFC 3720 / iSCSI check value for ASCII "123456789" is 0xE3069283.
        assert_eq!(crc32c(b"123456789"), 0xE306_9283);
        assert_eq!(crc32c_software(b"123456789"), 0xE306_9283);
        assert_eq!(crc32c(b""), 0x0000_0000);
        assert_eq!(crc32c_software(b""), 0x0000_0000);
    }

    #[test]
    fn crc32c_matches_software_and_bytewise_across_lengths() {
        let mut buf = alloc::vec::Vec::with_capacity(257);
        for i in 0..=256usize {
            let expected = crc32c_ref(&buf);
            assert_eq!(
                crc32c_software(&buf),
                expected,
                "software mismatch at len={i}"
            );
            assert_eq!(crc32c(&buf), expected, "dispatch mismatch at len={i}");
            buf.push(((i * 31 + 17) & 0xFF) as u8);
        }
        let big: alloc::vec::Vec<u8> = (0..4099usize)
            .map(|i| ((i * 73 + 11) & 0xFF) as u8)
            .collect();
        let expected_big = crc32c_ref(&big);
        assert_eq!(crc32c_software(&big), expected_big);
        assert_eq!(crc32c(&big), expected_big);
    }
}
