//! CRC32C (Castagnoli, reflected polynomial 0x82F63B78), used for the erofs superblock checksum.
//!
//! Different from standard CRC32 (0xEDB88320) and not interchangeable. The initial value comes from the caller (erofs uses `~0`).
//! Dependency-free bitwise implementation (same algorithm as erofs-utils `erofs_crc32c`).

/// Update CRC32C. `crc` is the running value (erofs starts at `u32::MAX`); returns the updated value.
pub fn update(mut crc: u32, data: &[u8]) -> u32 {
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            crc = (crc >> 1) ^ if crc & 1 != 0 { 0x82F6_3B78 } else { 0 };
        }
    }
    crc
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc32c_known_vector() {
        // Standard check value of CRC32C("123456789") = 0xE3069283 (with final xor).
        // This implementation (erofs style) skips the final xor, so the result is its bitwise NOT.
        assert_eq!(update(u32::MAX, b"123456789"), !0xE306_9283u32);
    }

    #[test]
    fn crc32c_empty() {
        assert_eq!(update(u32::MAX, b""), u32::MAX);
    }
}
