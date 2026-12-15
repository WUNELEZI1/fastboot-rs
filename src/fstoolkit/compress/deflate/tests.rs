use super::*;

#[test]
fn stored_block() {
    // BFINAL=1, BTYPE=00, LEN=5, NLEN=~5, "hello"
    let data = [0x01, 0x05, 0x00, 0xFA, 0xFF, b'h', b'e', b'l', b'l', b'o'];
    assert_eq!(inflate(&data).unwrap(), b"hello");
}

#[test]
fn deflate_fixed_huffman() {
    // zlib.compressobj(wbits=-15) output (fixed Huffman) for "hello hello hello world"
    let raw_def: &[u8] = &[
        0xcb, 0x48, 0xcd, 0xc9, 0xc9, 0x57, 0xc8, 0x40, 0x22, 0xcb, 0xf3, 0x8b, 0x72, 0x52, 0x00,
    ];
    let got = inflate(raw_def).unwrap();
    assert_eq!(&got, b"hello hello hello world");
}

#[test]
fn deflate_dynamic_huffman() {
    // zlib level=6 output (dynamic Huffman) for a sentence repeated 8 times
    let raw_def: &[u8] = &[
        0x0b, 0xc9, 0x48, 0x55, 0x28, 0x2c, 0xcd, 0x4c, 0xce, 0x56, 0x48, 0x2a, 0xca, 0x2f, 0xcf,
        0x53, 0x48, 0xcb, 0xaf, 0x50, 0xc8, 0x2a, 0xcd, 0x2d, 0x28, 0x56, 0xc8, 0x2f, 0x4b, 0x2d,
        0x52, 0x28, 0x01, 0x4a, 0xe7, 0x24, 0x56, 0x55, 0x2a, 0xa4, 0xe4, 0xa7, 0xeb, 0x29, 0x84,
        0x8c, 0x2a, 0x26, 0x57, 0x31, 0x00,
    ];
    let expect = b"The quick brown fox jumps over the lazy dog. ".repeat(8);
    assert_eq!(inflate(raw_def).unwrap(), expect);
}

#[test]
fn gzip_roundtrip() {
    // Hand-build a deterministic gzip with stored blocks (covers the container plus CRC32/ISIZE).
    let raw = b"hello hello hello world";
    let mut body = Vec::new();
    body.push(0x01); // BFINAL=1, stored
    body.extend_from_slice(&(raw.len() as u16).to_le_bytes());
    body.extend_from_slice(&(!(raw.len() as u16)).to_le_bytes());
    body.extend_from_slice(raw);
    let mut crc = Crc32::new();
    crc.feed(raw);
    let mut gz2 = vec![0x1f, 0x8b, 0x08, 0x00, 0, 0, 0, 0, 0, 0xff];
    gz2.extend_from_slice(&body);
    gz2.extend_from_slice(&crc.finalize().to_le_bytes());
    gz2.extend_from_slice(&(raw.len() as u32).to_le_bytes());
    assert_eq!(gzip_decompress(&gz2).unwrap(), raw);
}

#[test]
fn gzip_crc_mismatch_rejected() {
    let raw = b"abc";
    let mut body = vec![0x01];
    body.extend_from_slice(&3u16.to_le_bytes());
    body.extend_from_slice(&(!3u16).to_le_bytes());
    body.extend_from_slice(raw);
    let mut gz = vec![0x1f, 0x8b, 0x08, 0, 0, 0, 0, 0, 0, 0xff];
    gz.extend_from_slice(&body);
    gz.extend_from_slice(&0u32.to_le_bytes()); // wrong CRC
    gz.extend_from_slice(&3u32.to_le_bytes());
    assert!(gzip_decompress(&gz).is_err());
}

#[test]
fn deflate_compress_roundtrip() {
    let cases: Vec<Vec<u8>> = vec![
        Vec::new(),
        b"a".to_vec(),
        b"hello hello hello world".to_vec(),
        (0..10_000u32).map(|i| (i * 7 % 251) as u8).collect(),
        vec![b'x'; 100_000],
        b"The quick brown fox jumps over the lazy dog. ".repeat(500),
    ];
    for data in cases {
        let c = deflate_compress(&data);
        assert_eq!(inflate(&c).unwrap(), data, "roundtrip len={}", data.len());
    }
}

#[test]
fn gzip_compress_roundtrip() {
    for data in [
        Vec::new(),
        b"boot ramdisk test ".repeat(500),
        vec![0u8; 70_000],
    ] {
        let gz = gzip_compress(&data);
        assert_eq!(gzip_decompress(&gz).unwrap(), data);
    }
}
