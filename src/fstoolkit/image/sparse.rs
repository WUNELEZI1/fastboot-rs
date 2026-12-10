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

// ==================== internal helpers ====================

/// Block class (drives classification in `write`).
enum Class {
    /// all zeros
    Zero,
    /// uniform 4-byte fill (with the value)
    Fill(u32),
    /// real data
    Raw,
}

/// Classify a block as [`Class`] (zeros / uniform fill / raw).
fn classify(block: &[u8]) -> Class {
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
fn write_chunk_header(out: &mut Vec<u8>, ty: u16, chunk_sz: u32, extra: u32) {
    let total_sz = CHUNK_HDR_SIZE as u32 + extra;
    out.extend_from_slice(&ty.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // reserved1
    out.extend_from_slice(&chunk_sz.to_le_bytes());
    out.extend_from_slice(&total_sz.to_le_bytes());
}

/// Packed bytes of a chunk in sparse format (header + data).
fn chunk_packed_len(m: &ChunkMeta) -> usize {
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
fn piece_budget(start_block: u64) -> usize {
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
fn build_piece(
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

/// Fill `buf` with the 4-byte `value` (repeated little-endian words).
fn fill_buf(buf: &mut [u8], value: u32) {
    let w = value.to_le_bytes();
    let mut i = 0;
    while i + 4 <= buf.len() {
        buf[i..i + 4].copy_from_slice(&w);
        i += 4;
    }
}

/// Feed `src` repeatedly into `crc` for `total` bytes (expanded FILL / DONT_CARE data).
/// An empty `src` feeds zeros.
fn feed_repeated(crc: &mut Crc32, src: &[u8], total: u64) {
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

/// Parse failure reason.
#[derive(Debug)]
pub enum SparseError {
    /// Not a sparse image (bad magic); treat as raw
    NotSparse,
    UnsupportedVersion(u16),
    BadHeader,
    BadBlockSize(u32),
    Truncated,
    BadChunk,
    UnknownChunkType(u16),
    /// CRC-32 mismatch (image may be corrupt)
    CrcMismatch,
}

impl std::fmt::Display for SparseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SparseError::NotSparse => write!(f, "not a sparse image"),
            SparseError::UnsupportedVersion(v) => write!(f, "unsupported sparse version {v}"),
            SparseError::BadHeader => write!(f, "invalid sparse file header"),
            SparseError::BadBlockSize(b) => write!(f, "invalid sparse block size: {b}"),
            SparseError::Truncated => write!(f, "truncated sparse image"),
            SparseError::BadChunk => write!(f, "invalid sparse chunk structure"),
            SparseError::UnknownChunkType(t) => write!(f, "unknown sparse chunk type {t:#06x}"),
            SparseError::CrcMismatch => {
                write!(f, "sparse image CRC-32 mismatch (image may be corrupt)")
            }
        }
    }
}

impl std::error::Error for SparseError {}

// ==================== CRC-32（IEEE 802.3 / zlib） ====================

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
fn rd_u16(d: &[u8], off: usize) -> u16 {
    u16::from_le_bytes(d[off..off + 2].try_into().unwrap())
}

#[inline]
fn rd_u32(d: &[u8], off: usize) -> u32 {
    u32::from_le_bytes(d[off..off + 4].try_into().unwrap())
}

// ==================== tests ====================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_zero_and_raw() {
        // Build: 16KiB non-uniform + 16KiB zeros + 16KiB uniform fill + 8KiB tail (partial fill).
        let mut raw: Vec<u8> = Vec::new();
        for i in 0..4096u32 {
            raw.extend_from_slice(&i.to_le_bytes());
        }
        raw.resize(raw.len() + 16384, 0); // zeros
        let fill = vec![0xABu8; 16384]; // uniform fill
        raw.extend_from_slice(&fill);
        let tail = vec![0x12u8; 8192]; // tail (under two blocks, block-aligned: 8192 = 2*4096)
        raw.extend_from_slice(&tail);

        let mut out = Vec::new();
        SparseImage::write(&raw, 4096, &mut out).unwrap();
        let img = SparseImage::parse(&out).unwrap();
        assert_eq!(img.expanded_size(), raw.len() as u64);

        // expand and compare
        let mut expanded = Vec::new();
        for c in img.chunks() {
            match c {
                SparseChunk::Raw(d) => expanded.extend_from_slice(d),
                SparseChunk::Fill { value, bytes } => {
                    let w = value.to_le_bytes();
                    let mut n = bytes;
                    while n > 0 {
                        expanded.extend_from_slice(&w);
                        n -= 4;
                    }
                }
                SparseChunk::DontCare(bytes) => expanded.resize(expanded.len() + bytes as usize, 0),
                SparseChunk::Crc(_) => {}
            }
        }
        assert_eq!(expanded, raw);
        // CRC self-consistency
        img.verify_crc().unwrap();
    }

    #[test]
    fn crc_matches_known_vector() {
        // CRC-32("123456789") = 0xCBF43926 (standard check vector).
        let mut crc = Crc32::new();
        crc.feed(b"123456789");
        assert_eq!(crc.finalize(), 0xCBF4_3926);
    }

    #[test]
    fn rejects_non_sparse() {
        assert!(matches!(
            SparseImage::parse(b"not a sparse image at all, just some bytes"),
            Err(SparseError::NotSparse)
        ));
    }

    #[test]
    fn structure_only_no_dontcare_tail() {
        // format fast path: total_size = prefix.len() emits no DONT_CARE tail,
        // so sparse holds only structural blocks (expanded_size == prefix.len(), not the whole partition).
        let mut raw = Vec::new();
        for i in 0..64u32 {
            raw.extend_from_slice(&i.to_le_bytes()); // non-zero structural block (RAW)
        }
        raw.resize(4096 * 8, 0); // 8 blocks: block 0 is RAW, the rest DONT_CARE
        let mut out = Vec::new();
        // Structure only: total_size = raw.len(), not covering the rest of the "virtual partition"
        SparseImage::write_partition_sparse(&raw, 4096, raw.len() as u64, &mut out, true).unwrap();
        let img = SparseImage::parse(&out).unwrap();
        assert_eq!(img.expanded_size(), raw.len() as u64);
        img.verify_crc().unwrap();

        // Expanded content matches raw (DONT_CARE expands to zeros)
        let mut expanded = Vec::new();
        for c in img.chunks() {
            match c {
                SparseChunk::Raw(d) => expanded.extend_from_slice(d),
                SparseChunk::DontCare(b) => expanded.resize(expanded.len() + b as usize, 0),
                SparseChunk::Fill { value, bytes } => {
                    let w = value.to_le_bytes();
                    let mut n = bytes;
                    while n > 0 {
                        expanded.extend_from_slice(&w);
                        n -= 4;
                    }
                }
                SparseChunk::Crc(_) => {}
            }
        }
        assert_eq!(expanded, raw);

        // Contrast: the full-partition variant (larger total_size) gains a DONT_CARE tail
        let mut full = Vec::new();
        SparseImage::write_partition_sparse(&raw, 4096, 4096 * 16, &mut full, true).unwrap();
        let full_img = SparseImage::parse(&full).unwrap();
        assert_eq!(full_img.expanded_size(), 4096 * 16);
        full_img.verify_crc().unwrap();
    }

    #[test]
    fn write_partition_sparse_no_dont_care() {
        // Some devices (MediaTek LK/fastbootd here) reject DONT_CARE chunks
        // ("Bogus chunk size for chunk type Dont Care"). With allow_dont_care=false
        // zero blocks must become FILL(0), so the sparse output contains no DONT_CARE chunk.
        let mut raw = Vec::new();
        for i in 0..8u32 {
            if i == 0 {
                for j in 0..1024u32 {
                    raw.extend_from_slice(&(i * 1024 + j).to_le_bytes());
                }
            } else {
                raw.resize(raw.len() + 4096, 0); // zero block
            }
        }
        let mut out = Vec::new();
        SparseImage::write_partition_sparse(&raw, 4096, raw.len() as u64, &mut out, false).unwrap();
        let img = SparseImage::parse(&out).unwrap();
        // must contain no DONT_CARE chunk
        for c in img.chunks() {
            assert!(!matches!(c, SparseChunk::DontCare(_)));
        }
        // Expanded content matches (FILL(0) writes zeros)
        let mut expanded = Vec::new();
        for c in img.chunks() {
            match c {
                SparseChunk::Raw(d) => expanded.extend_from_slice(d),
                SparseChunk::Fill { value, bytes } => {
                    let w = value.to_le_bytes();
                    let mut n = bytes;
                    while n > 0 {
                        expanded.extend_from_slice(&w);
                        n -= 4;
                    }
                }
                SparseChunk::DontCare(_) => panic!("DONT_CARE must not appear"),
                SparseChunk::Crc(_) => {}
            }
        }
        assert_eq!(expanded, raw);
        img.verify_crc().unwrap();
    }

    #[test]
    fn resparse_pieces_consistent() {
        // Build 64 blocks alternating RAW segments and zero runs (plus FILL) to force resparse
        let mut raw = Vec::new();
        for i in 0..64u32 {
            // Blocks: first 16 non-zero (RAW), middle zeros, last 16 uniform fill
            if i < 16 {
                for j in 0..1024u32 {
                    raw.extend_from_slice(&(i * 1024 + j).to_le_bytes());
                }
            } else if i >= 48 {
                raw.extend_from_slice(&vec![0xCDu8; 4096]);
            } else {
                raw.resize(raw.len() + 4096, 0);
            }
        }
        let mut out = Vec::new();
        SparseImage::write(&raw, 4096, &mut out).unwrap();
        let img = SparseImage::parse(&out).unwrap();
        assert_eq!(img.expanded_size(), raw.len() as u64);

        // A tiny max_bytes forces multiple pieces (64 blocks = 262KB expanded, 48KB budget -> at least 2)
        let pieces = img.resparse(48 * 1024).unwrap();
        assert!(
            pieces.len() >= 2,
            "expected at least 2 pieces, got {}",
            pieces.len()
        );

        // every piece is an independent, parseable sparse image
        for (i, piece) in pieces.iter().enumerate() {
            let pimg = SparseImage::parse(piece)
                .unwrap_or_else(|e| panic!("piece {} failed to parse: {e}", i + 1));
            pimg.verify_crc()
                .unwrap_or_else(|e| panic!("piece {} failed CRC: {e}", i + 1));
            // Packed size per piece stays within budget (slight overrun allowed when one chunk exceeds max)
            assert!(
                piece.len() <= 48 * 1024 + 4096,
                "piece {} too large: {}",
                i + 1,
                piece.len()
            );
        }

        // Simulate device behaviour: parse each piece and write (DONT_CARE skipped, RAW/FILL at absolute offsets)
        let mut partition = vec![0u8; raw.len()];
        for piece in &pieces {
            let pimg = SparseImage::parse(piece).unwrap();
            let mut off = 0usize;
            for c in pimg.chunks() {
                match c {
                    SparseChunk::Raw(d) => {
                        partition[off..off + d.len()].copy_from_slice(d);
                        off += d.len();
                    }
                    SparseChunk::DontCare(b) => {
                        off += b as usize; // hole: skip without writing
                    }
                    SparseChunk::Fill { value, bytes } => {
                        let w = value.to_le_bytes();
                        let mut n = bytes;
                        let mut pos = off;
                        while n > 0 {
                            partition[pos..pos + 4].copy_from_slice(&w);
                            pos += 4;
                            n -= 4;
                        }
                        off += bytes as usize;
                    }
                    SparseChunk::Crc(_) => {}
                }
            }
        }
        assert_eq!(partition, raw);
    }
}
