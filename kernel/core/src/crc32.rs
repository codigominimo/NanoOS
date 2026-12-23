//! CRC-32 (IEEE 802.3, reflected polynomial 0xEDB88320) used by the
//! persistent snapshot store for superblocks and payload integrity.

/// Incremental CRC-32 update.  Start from `crc = 0` (the function applies the
/// conventional initial and final XOR internally on each call, so a single
/// call is the standard CRC-32 of `bytes`).
pub fn update(mut crc: u32, bytes: &[u8]) -> u32 {
    crc = !crc;
    for &byte in bytes {
        crc ^= byte as u32;
        let mut bit = 0;
        while bit < 8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
            bit += 1;
        }
    }
    !crc
}

/// Standard CRC-32 of a complete byte slice.
pub fn crc32(bytes: &[u8]) -> u32 {
    update(0, bytes)
}
