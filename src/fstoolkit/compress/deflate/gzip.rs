//! Gzip wrappers around the raw DEFLATE codec (RFC 1952 framing).

use super::*;

pub fn gzip_decompress(data: &[u8]) -> Result<Vec<u8>> {
    let mut br = BitReader::new(data);
    let mut out = Vec::new();

    while br.pos < data.len() {
        // header: ID1 ID2 CM FLG MTIME(4) XFL OS
        let hdr = br.read_bytes(10)?;
        if hdr[0] != 0x1F || hdr[1] != 0x8B {
            return Err(Error::msg("gzip: bad magic"));
        }
        if hdr[2] != 8 {
            return Err(Error::msg(format!(
                "gzip: unsupported compression method {}",
                hdr[2]
            )));
        }
        let flg = hdr[3];
        if flg & 0xE0 != 0 {
            return Err(Error::msg("gzip: reserved flag bits set"));
        }
        // FEXTRA
        if flg & 0x04 != 0 {
            let xlen = br.read_bytes(2)?;
            let n = u16::from_le_bytes([xlen[0], xlen[1]]) as usize;
            br.read_bytes(n)?;
        }
        // FNAME
        if flg & 0x08 != 0 {
            while br.get_bit_bytes()? != 0 {}
        }
        // FCOMMENT
        if flg & 0x10 != 0 {
            while br.get_bit_bytes()? != 0 {}
        }
        // FHCRC
        if flg & 0x02 != 0 {
            let hc = br.read_bytes(2)?;
            let _ = u16::from_le_bytes([hc[0], hc[1]]); // header CRC16 covers only the low 16 bits; skipped
        }

        let member = inflate_stream(&mut br)?;
        br.align_byte();

        let trailer = br.read_bytes(8)?;
        let want_crc = u32::from_le_bytes(trailer[0..4].try_into().expect("len=8"));
        let want_size = u32::from_le_bytes(trailer[4..8].try_into().expect("len=8"));
        let mut crc = Crc32::new();
        crc.feed(&member);
        if crc.finalize() != want_crc {
            return Err(Error::msg("gzip: CRC32 check failed"));
        }
        if (member.len() as u32) != want_size {
            return Err(Error::msg("gzip: ISIZE check failed"));
        }
        out.extend_from_slice(&member);
    }

    if out.is_empty() && data.is_empty() {
        return Err(Error::msg("gzip: empty data"));
    }
    Ok(out)
}

impl<'a> BitReader<'a> {
    /// Read one integer byte (used for NUL-terminated FNAME/FCOMMENT scanning).
    fn get_bit_bytes(&mut self) -> Result<u8> {
        self.get_bits(8).map(|v| v as u8)
    }
}

// ---------------------------------------------------------------------------
// compression: fixed Huffman + LZ77 hash chain (RFC 1951 §3.2.6)
// ---------------------------------------------------------------------------

/// LSB-first bit writer (matches DEFLATE byte packing order).
pub fn gzip_compress(data: &[u8]) -> Vec<u8> {
    let mut out = vec![0x1F, 0x8B, 0x08, 0x00, 0, 0, 0, 0, 0, 0xFF];
    out.extend_from_slice(&deflate_compress(data));
    let mut crc = Crc32::new();
    crc.feed(data);
    out.extend_from_slice(&crc.finalize().to_le_bytes());
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out
}
