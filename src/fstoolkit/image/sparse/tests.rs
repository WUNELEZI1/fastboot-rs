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
