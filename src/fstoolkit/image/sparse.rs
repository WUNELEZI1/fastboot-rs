//! Android sparse image format: parse, verify and generate (matching AOSP `sparse_format.h`).
//!
//! A sparse image is Android's compact representation of huge partitions: all-zero / repeated-fill
//! regions become `DONT_CARE` / `FILL` chunks and only `RAW` chunks carry real data. The host (fastboot)
//! expands each chunk into the raw byte stream and `download` + `flash`es it; the bootloader keeps
//! the write offset across successive `flash:<part>` calls and appends in order.
//!
//! This module is platform-independent and independently testable:
//! - [`SparseImage::parse`]: strict parsing and validation (version / header size / block size / chunk layout / total blocks).
//! - [`SparseImage::verify_crc`]: CRC-32 over the **expanded** raw data, per AOSP convention.
//! - [`SparseImage::write`]: encode any raw image as sparse (zero blocks -> `DONT_CARE`, uniform fills ->
//!   `FILL`, the rest -> `RAW`) with a correct CRC-32 chunk, interoperable with native `simg2img` output.

pub const SPARSE_MAGIC: u32 = 0xed26ff3a;

const CHUNK_RAW: u16 = 0xCAC1;
const CHUNK_FILL: u16 = 0xCAC2;
const CHUNK_DONT_CARE: u16 = 0xCAC3;
const CHUNK_CRC32: u16 = 0xCAC4;

/// Fixed sparse file header size (AOSP `sparse_header`).
const FILE_HDR_SIZE: u16 = 28;
/// Fixed sparse chunk header size (AOSP `chunk_header`).
const CHUNK_HDR_SIZE: u16 = 12;

/// Semantic representation of one chunk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SparseChunk<'a> {
    /// Raw data slice (borrowed from the image buffer, zero-copy)
    Raw(&'a [u8]),
    /// 4-byte fill value plus the expanded size of this chunk
    Fill { value: u32, bytes: u64 },
    /// Don't-care region: download zeros and `flash` to advance the write offset (bytes)
    DontCare(u64),
    /// CRC32 chunk (CRC-32 of the expanded data, used by the host for verification)
    Crc(u32),
}

struct ChunkMeta {
    ty: u16,
    /// RAW: offset and length of the data in the image
    offset: usize,
    len: usize,
    /// 4-byte value for FILL / CRC
    value: u32,
    /// Expanded byte count for FILL / DONT_CARE
    bytes: u64,
}

/// Parsed sparse image providing per-chunk iteration and verification.
mod crc;
mod encode;
mod error;

pub use crc::Crc32;
use crc::{feed_repeated, fill_buf, rd_u16, rd_u32};
pub use error::SparseError;

pub struct SparseImage<'a> {
    #[allow(dead_code)]
    data: &'a [u8],
    #[allow(dead_code)]
    blk_size: u32,
    chunks: Vec<ChunkMeta>,
    /// Checksum carried by the CRC32 chunk (if any)
    crc_value: Option<u32>,
}

impl<'a> SparseImage<'a> {
    /// Parse a sparse image.
    ///
    /// - A mismatched `magic` -> [`SparseError::NotSparse`] (callers should treat it as a raw image);
    /// - Any other invalid structure -> the matching [`SparseError`] (treat as corrupt and report).
    pub fn parse(data: &'a [u8]) -> Result<Self, SparseError> {
        if data.len() < FILE_HDR_SIZE as usize {
            return Err(SparseError::NotSparse);
        }
        let magic = rd_u32(data, 0);
        if magic != SPARSE_MAGIC {
            return Err(SparseError::NotSparse);
        }
        let major = rd_u16(data, 4);
        if major != 1 {
            return Err(SparseError::UnsupportedVersion(major));
        }
        let minor = rd_u16(data, 6);
        // AOSP defines only minor 0 / 1 today; higher versions are reserved and unsupported.
        if minor > 1 {
            return Err(SparseError::UnsupportedVersion(minor));
        }
        let file_hdr_size = rd_u16(data, 8) as usize;
        let chunk_hdr_size = rd_u16(data, 10) as usize;
        if file_hdr_size < FILE_HDR_SIZE as usize || chunk_hdr_size < CHUNK_HDR_SIZE as usize {
            return Err(SparseError::BadHeader);
        }
        let blk_size = rd_u32(data, 12);
        // The spec requires a power-of-two block size; anything else is corrupt (catches most structural errors).
        if blk_size == 0 || !blk_size.is_power_of_two() {
            return Err(SparseError::BadBlockSize(blk_size));
        }
        let total_blks = rd_u32(data, 16) as u64;
        let total_chunks = rd_u32(data, 20) as usize;
        // data[24..28] is the header image_checksum field (modern AOSP tools write 0; the real CRC lives in the CRC32 chunk).

        let mut chunks = Vec::with_capacity(total_chunks);
        let mut pos = file_hdr_size;
        let mut blk_acc = 0u64;
        let mut crc_value = None;

        for _ in 0..total_chunks {
            if pos + chunk_hdr_size > data.len() {
                return Err(SparseError::Truncated);
            }
            let cty = rd_u16(data, pos);
            let chunk_sz = rd_u32(data, pos + 4) as u64;
            let total_sz = rd_u32(data, pos + 8) as usize;
            if total_sz < chunk_hdr_size || pos + total_sz > data.len() {
                return Err(SparseError::Truncated);
            }
            let bytes = chunk_sz * blk_size as u64;

            let meta = match cty {
                CHUNK_RAW => {
                    let dlen = total_sz - chunk_hdr_size;
                    if dlen != chunk_sz as usize * blk_size as usize {
                        return Err(SparseError::BadChunk);
                    }
                    let offset = pos + chunk_hdr_size;
                    ChunkMeta {
                        ty: cty,
                        offset,
                        len: dlen,
                        value: 0,
                        bytes,
                    }
                }
                CHUNK_FILL => {
                    if total_sz - chunk_hdr_size != 4 {
                        return Err(SparseError::BadChunk);
                    }
                    let value = rd_u32(data, pos + chunk_hdr_size);
                    ChunkMeta {
                        ty: cty,
                        offset: 0,
                        len: 0,
                        value,
                        bytes,
                    }
                }
                CHUNK_DONT_CARE => {
                    if total_sz != chunk_hdr_size {
                        return Err(SparseError::BadChunk);
                    }
                    ChunkMeta {
                        ty: cty,
                        offset: 0,
                        len: 0,
                        value: 0,
                        bytes,
                    }
                }
                CHUNK_CRC32 => {
                    if total_sz - chunk_hdr_size != 4 {
                        return Err(SparseError::BadChunk);
                    }
                    let value = rd_u32(data, pos + chunk_hdr_size);
                    crc_value = Some(value);
                    ChunkMeta {
                        ty: cty,
                        offset: 0,
                        len: 0,
                        value,
                        bytes: 0,
                    }
                }
                _ => return Err(SparseError::UnknownChunkType(cty)),
            };
            chunks.push(meta);
            blk_acc += chunk_sz;
            pos += total_sz;
        }

        // Chunk block counts must sum to the header's total_blks (catches truncation / forged headers).
        if blk_acc != total_blks {
            return Err(SparseError::BadHeader);
        }

        Ok(Self {
            data,
            blk_size,
            chunks,
            crc_value,
        })
    }

    /// Iterate chunks for the flashing logic.
    pub fn chunks(&self) -> impl Iterator<Item = SparseChunk<'_>> {
        self.chunks.iter().map(|m| match m.ty {
            CHUNK_RAW => SparseChunk::Raw(&self.data[m.offset..m.offset + m.len]),
            CHUNK_FILL => SparseChunk::Fill {
                value: m.value,
                bytes: m.bytes,
            },
            CHUNK_DONT_CARE => SparseChunk::DontCare(m.bytes),
            CHUNK_CRC32 => SparseChunk::Crc(m.value),
            _ => unreachable!(),
        })
    }

    /// Total expanded bytes (for logs / verification / progress bars).
    pub fn expanded_size(&self) -> u64 {
        self.chunks.iter().map(|m| m.bytes).sum()
    }

    /// Whether the image carries a CRC32 chunk.
    #[allow(dead_code)] // Query capability for generation / verification scenarios, for future commands
    pub fn has_crc(&self) -> bool {
        self.crc_value.is_some()
    }

    /// Expected CRC32 carried by the image (`None` without a CRC chunk).
    #[allow(dead_code)]
    pub fn expected_crc(&self) -> Option<u32> {
        self.crc_value
    }

    /// Verify CRC-32 over the **expanded** data, matching native `simg2img` semantics.
    ///
    /// - No CRC chunk -> `Ok(())` (nothing to verify);
    /// - A CRC chunk that does not match -> [`SparseError::CrcMismatch`].
    ///
    /// Expansion is streamed (no full image buffer): each chunk's bytes feed [`Crc32`] in turn.
    pub fn verify_crc(&self) -> Result<(), SparseError> {
        let expected = match self.crc_value {
            Some(v) => v,
            None => return Ok(()),
        };
        let mut crc = Crc32::new();
        let mut buf = [0u8; 4096];
        for chunk in self.chunks() {
            match chunk {
                SparseChunk::Raw(d) => crc.feed(d),
                SparseChunk::Fill { value, bytes } => {
                    fill_buf(&mut buf, value);
                    feed_repeated(&mut crc, &buf, bytes);
                }
                SparseChunk::DontCare(bytes) => {
                    feed_repeated(&mut crc, &[], bytes);
                }
                SparseChunk::Crc(_) => {}
            }
        }
        if crc.finalize() != expected {
            return Err(SparseError::CrcMismatch);
        }
        Ok(())
    }

    /// Re-split a large sparse image into complete sparse pieces of <= `max_bytes` (matching AOSP `sparse_file_resparse`).
    ///
    /// Each returned piece is an **independently flashable** sparse stream: its header declares the absolute block
    /// count at the end, later pieces open with a `DONT_CARE` hole skipping already-written blocks, and
    /// `RAW`/`FILL` then land at the right offsets -- the same scheme as official fastboot `Sending sparse N/M`.
    ///
    /// `max_bytes` should be the device `max-download-size` (e.g. 256MB); accumulated packed bytes per piece
    /// stay below it. Every piece carries its own CRC-32 chunk covering that piece's expanded data.
    pub fn resparse(&self, max_bytes: usize) -> Result<Vec<Vec<u8>>, SparseError> {
        let bs = self.blk_size as u64;
        // Total blocks beyond the u32 field (>4G blocks) cannot be expressed; error out early
        if self.expanded_size().div_ceil(bs) > u32::MAX as u64 {
            return Err(SparseError::BadHeader);
        }
        let mut pieces: Vec<Vec<u8>> = Vec::new();
        let mut cur: Vec<&ChunkMeta> = Vec::new();
        let mut cur_start_block = 0u64; // absolute starting block of this piece
        let mut cur_end_block = 0u64; // absolute end block included in this piece
        // Packed byte budget for this piece: file header + trailing CRC chunk header + 4 bytes.
        // For non-first pieces (cur_start_block>0), build_piece also writes a leading DONT_CARE
        // hole chunk header (see `hole`); its CHUNK_HDR_SIZE must be budgeted or the piece may exceed
        // max_download_size by up to 12 bytes. The old code placed it in a `!cur.is_empty()` branch that
        // was always 0 (dead code).
        let mut cur_bytes = piece_budget(cur_start_block);

        for m in &self.chunks {
            if m.ty == CHUNK_CRC32 {
                continue;
            }
            let packed = chunk_packed_len(m);
            // A single chunk exceeding max_bytes cannot be split (RAW is contiguous), and the device would reject
            // the download; error out instead of silently emitting an oversized piece.
            if packed > max_bytes {
                return Err(SparseError::BadChunk);
            }
            let blocks = m.bytes / bs;
            if !cur.is_empty() && cur_bytes + packed > max_bytes {
                pieces.push(build_piece(
                    self.data,
                    &cur,
                    cur_start_block,
                    cur_end_block,
                    self.blk_size,
                )?);
                cur.clear();
                cur_start_block = cur_end_block;
                cur_bytes = piece_budget(cur_start_block);
            }
            cur.push(m);
            cur_bytes += packed;
            cur_end_block += blocks;
        }
        if !cur.is_empty() {
            pieces.push(build_piece(
                self.data,
                &cur,
                cur_start_block,
                cur_end_block,
                self.blk_size,
            )?);
        }
        if pieces.is_empty() {
            // Empty image (only a CRC chunk): emit one empty piece (no data)
            pieces.push(build_piece(self.data, &[], 0, 0, self.blk_size)?);
        }
        Ok(pieces)
    }

    /// Encode the raw image `raw` as sparse into `out`.
    ///
    /// Encoding policy (same as AOSP `make_sparse`):
    /// - all-zero block -> `DONT_CARE` (no data);
    /// - every 4 bytes equal -> `FILL` (only the 4-byte value);
    /// - otherwise -> `RAW` (real data).
    ///
    /// `block_size` must be a power of two (usually 4096); `raw` need not be aligned, and a short tail is written
    /// as `RAW` with actual bytes (`chunk_sz` stays 1, keeping consistency). A correct CRC-32 chunk is included.
    #[allow(dead_code)] // Generation API: upper layers such as format/flashall wrap raw images as sparse on demand
    pub fn write(raw: &[u8], block_size: u32, out: &mut Vec<u8>) -> Result<(), SparseError> {
        if block_size == 0 || !block_size.is_power_of_two() {
            return Err(SparseError::BadBlockSize(block_size));
        }
        let bs = block_size as usize;
        if !bs.is_multiple_of(4) {
            return Err(SparseError::BadBlockSize(block_size));
        }

        // Pre-scan: count blocks (for header total_chunks); classification matches the write loop below.
        let num_blocks = raw.len().div_ceil(bs);
        // Partition blocks beyond the u32 header field (>4G blocks) cannot be represented; error out
        if num_blocks > u32::MAX as usize {
            return Err(SparseError::BadHeader);
        }
        let total_chunks = num_blocks + 1; // +1 for the trailing CRC32 chunk
        let total_blks = num_blocks as u32;

        // ---- file header ----
        out.extend_from_slice(&SPARSE_MAGIC.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes()); // major
        out.extend_from_slice(&0u16.to_le_bytes()); // minor
        out.extend_from_slice(&FILE_HDR_SIZE.to_le_bytes());
        out.extend_from_slice(&CHUNK_HDR_SIZE.to_le_bytes());
        out.extend_from_slice(&block_size.to_le_bytes());
        out.extend_from_slice(&total_blks.to_le_bytes());
        out.extend_from_slice(&(total_chunks as u32).to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes()); // image checksum (unused)

        let mut crc = Crc32::new();
        let mut buf = [0u8; 4096];
        let mut offset = 0usize;
        while offset < raw.len() {
            let end = (offset + bs).min(raw.len());
            // A short tail is zero-padded to a full block so the output re-parses and expands consistently
            // (one block per iteration, chunk_sz always 1).
            // A loop-local `full` holds the padded tail buffer, avoiding cross-iteration writes (unused_assignments).
            let mut full = raw[offset..end].to_vec();
            let block_ref: &[u8] = if end - offset == bs {
                &raw[offset..end]
            } else {
                full.resize(bs, 0);
                &full
            };
            match classify(block_ref) {
                Class::Zero => {
                    write_chunk_header(out, CHUNK_DONT_CARE, 1, 0);
                    feed_repeated(&mut crc, &[], block_ref.len() as u64);
                }
                Class::Fill(value) => {
                    write_chunk_header(out, CHUNK_FILL, 1, 4);
                    out.extend_from_slice(&value.to_le_bytes());
                    fill_buf(&mut buf, value);
                    feed_repeated(&mut crc, &buf, block_ref.len() as u64);
                }
                Class::Raw => {
                    write_chunk_header(out, CHUNK_RAW, 1, block_ref.len() as u32);
                    out.extend_from_slice(block_ref);
                    crc.feed(block_ref);
                }
            }
            offset = end;
        }

        // ---- trailing CRC32 chunk ----
        write_chunk_header(out, CHUNK_CRC32, 0, 4);
        out.extend_from_slice(&crc.finalize().to_le_bytes());
        Ok(())
    }

    /// Encode "structural prefix plus zeros" as sparse covering the whole partition into `out`.
    ///
    /// Unlike [`Self::write`], `prefix` holds only filesystem/layout structural blocks (memory proportional to the
    /// structure area, not the whole partition); blocks after it up to `total_size` are all-zero `DONT_CARE`.
    /// This lets format avoid expanding the whole partition in memory, while `expanded_size()`
    /// equals `total_size`, so flashing advances the offset over DONT_CARE regions.
    ///
    /// Requires `prefix.len()` to be a multiple of `block_size` and `total_size >= prefix.len()`.
    /// The output carries a correct CRC-32 chunk covering the expanded partition.
    ///
    /// `allow_dont_care`: whether zero blocks may use `CHUNK_DONT_CARE`.
    /// - `true`: zero blocks become DONT_CARE (skipped by the device, no write traffic), suitable for generic AOSP fastboot.
    /// - `false`: zero blocks become `CHUNK_FILL` (value 0, 4-byte payload) -- some devices (MediaTek LK /
    ///   fastbootd here) **reject DONT_CARE** (`Bogus chunk size for chunk type Dont
    ///   Care`); FILL-0 writes zeros and is universally accepted. format uses `false`.
    pub fn write_partition_sparse(
        prefix: &[u8],
        block_size: u32,
        total_size: u64,
        out: &mut Vec<u8>,
        allow_dont_care: bool,
    ) -> Result<(), SparseError> {
        let bs = block_size as usize;
        if block_size == 0 || !block_size.is_power_of_two() || !bs.is_multiple_of(4) {
            return Err(SparseError::BadBlockSize(block_size));
        }
        if !prefix.len().is_multiple_of(bs) {
            return Err(SparseError::BadHeader);
        }
        let prefix_blocks = (prefix.len() / bs) as u32;
        let total_blocks_u64 = total_size.div_ceil(block_size as u64);
        // Partition blocks beyond the u32 header field (>4G blocks, e.g. 16TB@4K) cannot be represented; error out
        if total_blocks_u64 > u32::MAX as u64 {
            return Err(SparseError::BadHeader);
        }
        let total_blocks = total_blocks_u64 as u32;
        if prefix_blocks > total_blocks {
            return Err(SparseError::BadHeader);
        }
        let zero_blocks = total_blocks - prefix_blocks;

        // Zero blocks still contribute to the CRC (FILL/DONT_CARE are defined content and must be covered)
        // Note: with zero blocks present the chunk count grows by 1 (whether DONT_CARE or FILL).
        // ---- file header ----
        // chunks = one per prefix block (DONT_CARE/FILL/RAW) + one merged zero run (if >0) + trailing CRC32
        let total_chunks = prefix_blocks + if zero_blocks > 0 { 1 } else { 0 } + 1;
        out.extend_from_slice(&SPARSE_MAGIC.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&FILE_HDR_SIZE.to_le_bytes());
        out.extend_from_slice(&CHUNK_HDR_SIZE.to_le_bytes());
        out.extend_from_slice(&block_size.to_le_bytes());
        out.extend_from_slice(&total_blocks.to_le_bytes());
        out.extend_from_slice(&total_chunks.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes()); // image checksum (unused)

        let mut crc = Crc32::new();
        let mut fbuf = [0u8; 4096];

        // classify and write each prefix block
        for bi in 0..prefix_blocks as usize {
            let block = &prefix[bi * bs..bi * bs + bs];
            match classify(block) {
                Class::Zero => {
                    if allow_dont_care {
                        write_chunk_header(out, CHUNK_DONT_CARE, 1, 0);
                        feed_repeated(&mut crc, &[], bs as u64);
                    } else {
                        // Devices rejecting DONT_CARE get FILL(0), which is equivalent and accepted
                        write_chunk_header(out, CHUNK_FILL, 1, 4);
                        out.extend_from_slice(&0u32.to_le_bytes());
                        fill_buf(&mut fbuf, 0);
                        feed_repeated(&mut crc, &fbuf, bs as u64);
                    }
                }
                Class::Fill(value) => {
                    write_chunk_header(out, CHUNK_FILL, 1, 4);
                    out.extend_from_slice(&value.to_le_bytes());
                    fill_buf(&mut fbuf, value);
                    feed_repeated(&mut crc, &fbuf, bs as u64);
                }
                Class::Raw => {
                    write_chunk_header(out, CHUNK_RAW, 1, bs as u32);
                    out.extend_from_slice(block);
                    crc.feed(block);
                }
            }
        }

        // Remaining all-zero region: one merged chunk (DONT_CARE or FILL(0) per allow_dont_care)
        if zero_blocks > 0 {
            let bytes = zero_blocks as u64 * block_size as u64;
            if allow_dont_care {
                write_chunk_header(out, CHUNK_DONT_CARE, zero_blocks, 0);
                feed_repeated(&mut crc, &[], bytes);
            } else {
                write_chunk_header(out, CHUNK_FILL, zero_blocks, 4);
                out.extend_from_slice(&0u32.to_le_bytes());
                fill_buf(&mut fbuf, 0);
                feed_repeated(&mut crc, &fbuf, bytes);
            }
        }

        // ---- trailing CRC32 chunk ----
        write_chunk_header(out, CHUNK_CRC32, 0, 4);
        out.extend_from_slice(&crc.finalize().to_le_bytes());
        Ok(())
    }
}

use encode::{Class, build_piece, chunk_packed_len, classify, piece_budget, write_chunk_header};

// ==================== tests ====================

#[cfg(test)]
mod tests;
