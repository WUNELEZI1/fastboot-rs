//! CRC-32 (IEEE 802.3 / zlib) and the small byte helpers shared by the sparse
//! reader and writer.

// ==================== CRC-32 (IEEE 802.3 / zlib) ====================

/// Standard CRC-32 (reflected table algorithm, polynomial 0xEDB88320, init 0xFFFFFFFF, final xor 0xFFFFFFFF),
/// identical to Android sparse's CRC32 chunk.
pub struct Crc32 {
    state: u32,
}

impl Default for Crc32 {
    fn default() -> Self {
        Self::new()
    }
}

impl Crc32 {
    pub fn new() -> Self {
        Crc32 { state: 0xFFFF_FFFF }
    }

    /// feeds arbitrary byte sequences (AOSP CRCs the expanded raw data).
    pub fn feed(&mut self, mut data: &[u8]) {
        let mut crc = self.state;
        while !data.is_empty() {
            // Byte-wise table lookup (small table, L1-friendly; no 4/8-byte unrolling needed).
            let b = data[0];
            crc = (crc >> 8) ^ CRC_TABLE[((crc ^ b as u32) & 0xFF) as usize];
            data = &data[1..];
        }
        self.state = crc;
    }

    /// Finish the checksum with the output xor mask.
    pub fn finalize(self) -> u32 {
        self.state ^ 0xFFFF_FFFF
    }
}

/// Build the CRC-32 table at compile time (zero runtime cost).
const fn build_crc_table() -> [u32; 256] {
    let mut table = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut crc = i as u32;
        let mut j = 0;
        while j < 8 {
            if crc & 1 != 0 {
                crc = (crc >> 1) ^ 0xEDB8_8320;
            } else {
                crc >>= 1;
            }
            j += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
}

const CRC_TABLE: [u32; 256] = build_crc_table();

// ==================== byte reading helpers ====================

#[inline]
pub(super) fn rd_u16(d: &[u8], off: usize) -> u16 {
    u16::from_le_bytes(d[off..off + 2].try_into().unwrap())
}

#[inline]
pub(super) fn rd_u32(d: &[u8], off: usize) -> u32 {
    u32::from_le_bytes(d[off..off + 4].try_into().unwrap())
}

/// Fill `buf` with the 4-byte `value` (repeated little-endian words).
pub(super) fn fill_buf(buf: &mut [u8], value: u32) {
    let w = value.to_le_bytes();
    let mut i = 0;
    while i + 4 <= buf.len() {
        buf[i..i + 4].copy_from_slice(&w);
        i += 4;
    }
}

/// Feed `src` repeatedly into `crc` for `total` bytes (expanded FILL / DONT_CARE data).
/// An empty `src` feeds zeros.
pub(super) fn feed_repeated(crc: &mut Crc32, src: &[u8], total: u64) {
    if src.is_empty() {
        let zeros = [0u8; 4096];
        let mut remaining = total;
        while remaining > 0 {
            let n = remaining.min(zeros.len() as u64) as usize;
            crc.feed(&zeros[..n]);
            remaining -= n as u64;
        }
        return;
    }
    let mut remaining = total;
    while remaining > 0 {
        let n = remaining.min(src.len() as u64) as usize;
        crc.feed(&src[..n]);
        remaining -= n as u64;
    }
}
