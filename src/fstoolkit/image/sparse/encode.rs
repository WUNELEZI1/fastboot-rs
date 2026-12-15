//! Sparse chunk classification and piece assembly (the write side).

use super::*;

/// Block class (drives classification in `write`).
pub(super) enum Class {
    /// all zeros
    Zero,
    /// uniform 4-byte fill (with the value)
    Fill(u32),
    /// real data
    Raw,
}

/// Classify a block as [`Class`] (zeros / uniform fill / raw).
pub(super) fn classify(block: &[u8]) -> Class {
    debug_assert!(block.len().is_multiple_of(4));
    if block.iter().all(|&b| b == 0) {
        return Class::Zero;
    }
    let w0 = [block[0], block[1], block[2], block[3]];
    let mut i = 4;
    while i < block.len() {
        if block[i..i + 4] != w0[..] {
            return Class::Raw;
        }
        i += 4;
    }
    Class::Fill(u32::from_le_bytes(w0))
}

/// Write a chunk header (type / reserved / chunk_sz / total_sz).
/// `extra` is the byte count after the header (raw length for RAW, 4 for FILL/CRC32, 0 for DONT_CARE);
/// it must match what is actually written, or the parser's `total_sz` stepping lands mid-chunk.
///
/// AOSP `chunk_header` is 12 bytes: `chunk_type(u16) + reserved1(u16) + chunk_sz(u32) + total_sz(u32)`,
/// so 2 bytes of `reserved1` must follow `chunk_type` or fields shift and [`SparseImage::parse`] fails.
pub(super) fn write_chunk_header(out: &mut Vec<u8>, ty: u16, chunk_sz: u32, extra: u32) {
    let total_sz = CHUNK_HDR_SIZE as u32 + extra;
    out.extend_from_slice(&ty.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // reserved1
    out.extend_from_slice(&chunk_sz.to_le_bytes());
    out.extend_from_slice(&total_sz.to_le_bytes());
}

/// Packed bytes of a chunk in sparse format (header + data).
pub(super) fn chunk_packed_len(m: &ChunkMeta) -> usize {
    match m.ty {
        CHUNK_RAW => CHUNK_HDR_SIZE as usize + m.len,
        CHUNK_FILL => CHUNK_HDR_SIZE as usize + 4,
        CHUNK_DONT_CARE => CHUNK_HDR_SIZE as usize,
        _ => CHUNK_HDR_SIZE as usize,
    }
}

/// Compute the initial packed byte budget for one sparse piece.
///
/// The budget covers the file header (`FILE_HDR_SIZE`) plus the trailing CRC32 chunk header
/// (`CHUNK_HDR_SIZE`) and its 4-byte value. For non-first pieces (`start_block > 0`), `build_piece`
/// prepends a DONT_CARE hole header, so one more `CHUNK_HDR_SIZE` is reserved.
pub(super) fn piece_budget(start_block: u64) -> usize {
    let mut b = FILE_HDR_SIZE as usize + CHUNK_HDR_SIZE as usize + 4;
    if start_block > 0 {
        b += CHUNK_HDR_SIZE as usize;
    }
    b
}

/// Assemble one sparse piece: header + leading DONT_CARE hole (non-first pieces) + data chunks + CRC32 chunk.
///
/// `start_block` is the absolute first block (non-first pieces >0 and start with a DONT_CARE skip);
/// `end_block` is the absolute end block written to `total_blks` (the device validates completion).
pub(super) fn build_piece(
    data: &[u8],
    chunks: &[&ChunkMeta],
    start_block: u64,
    end_block: u64,
    block_size: u32,
) -> Result<Vec<u8>, SparseError> {
    let bs = block_size as u64;
    let hole = if start_block > 0 { 1 } else { 0 };
    let total_chunks = hole + chunks.len() + 1; // +1 CRC

    let mut out = Vec::new();
    out.extend_from_slice(&SPARSE_MAGIC.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // major
    out.extend_from_slice(&0u16.to_le_bytes()); // minor
    out.extend_from_slice(&FILE_HDR_SIZE.to_le_bytes());
    out.extend_from_slice(&CHUNK_HDR_SIZE.to_le_bytes());
    out.extend_from_slice(&block_size.to_le_bytes());
    out.extend_from_slice(&(end_block as u32).to_le_bytes());
    out.extend_from_slice(&(total_chunks as u32).to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // checksum

    let mut crc = Crc32::new();
    let mut fbuf = [0u8; 4096];

    // leading hole: DONT_CARE skips [0, start_block)
    if hole > 0 {
        let bytes = start_block * bs;
        write_chunk_header(&mut out, CHUNK_DONT_CARE, start_block as u32, 0);
        feed_repeated(&mut crc, &[], bytes);
    }

    for m in chunks {
        let blocks = (m.bytes / bs) as u32;
        match m.ty {
            CHUNK_RAW => {
                write_chunk_header(&mut out, CHUNK_RAW, blocks, m.len as u32);
                let chunk_data = &data[m.offset..m.offset + m.len];
                out.extend_from_slice(chunk_data);
                crc.feed(chunk_data);
            }
            CHUNK_FILL => {
                write_chunk_header(&mut out, CHUNK_FILL, blocks, 4);
                out.extend_from_slice(&m.value.to_le_bytes());
                fill_buf(&mut fbuf, m.value);
                feed_repeated(&mut crc, &fbuf, m.bytes);
            }
            CHUNK_DONT_CARE => {
                write_chunk_header(&mut out, CHUNK_DONT_CARE, blocks, 0);
                feed_repeated(&mut crc, &[], m.bytes);
            }
            _ => {}
        }
    }

    // trailing CRC32 chunk
    write_chunk_header(&mut out, CHUNK_CRC32, 0, 4);
    out.extend_from_slice(&crc.finalize().to_le_bytes());
    Ok(out)
}
