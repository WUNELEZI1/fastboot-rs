use super::*;

#[test]
fn test_create_minimal_f2fs_128mb() {
    let partition_size = 128 * 1024 * 1024u64;
    let image = create_minimal_f2fs(partition_size);
    // Structure prefix (superblock/CP/SIT/NAT/SSA plus the main-area root inode and data block),
    // length = (main_blkaddr=4096 + ROOT_DATA_BLOCK_OFFSET=1 + 1) * 4096, independent of partition size
    assert_eq!(image.len(), 4098 * 4096);

    // verify the superblock magic
    let magic = u32::from_le_bytes([
        image[SB_OFFSET + SB_MAGIC],
        image[SB_OFFSET + SB_MAGIC + 1],
        image[SB_OFFSET + SB_MAGIC + 2],
        image[SB_OFFSET + SB_MAGIC + 3],
    ]);
    assert_eq!(magic, F2FS_MAGIC);

    // verify the block size
    let log_blocksize = u32::from_le_bytes([
        image[SB_OFFSET + SB_LOG_BLOCKSIZE],
        image[SB_OFFSET + SB_LOG_BLOCKSIZE + 1],
        image[SB_OFFSET + SB_LOG_BLOCKSIZE + 2],
        image[SB_OFFSET + SB_LOG_BLOCKSIZE + 3],
    ]);
    assert_eq!(log_blocksize, 12);

    // verify the root inode number
    let root_ino = u32::from_le_bytes([
        image[SB_OFFSET + SB_ROOT_INO],
        image[SB_OFFSET + SB_ROOT_INO + 1],
        image[SB_OFFSET + SB_ROOT_INO + 2],
        image[SB_OFFSET + SB_ROOT_INO + 3],
    ]);
    assert_eq!(root_ino, 3);

    // verify the main-area start block
    let main_blkaddr = u32::from_le_bytes([
        image[SB_OFFSET + SB_MAIN_BLKADDR],
        image[SB_OFFSET + SB_MAIN_BLKADDR + 1],
        image[SB_OFFSET + SB_MAIN_BLKADDR + 2],
        image[SB_OFFSET + SB_MAIN_BLKADDR + 3],
    ]);
    assert_eq!(main_blkaddr, 4096);

    // verify the root inode i_mode
    let root_node_offset = main_blkaddr as usize * BLOCK_SIZE;
    let i_mode = u16::from_le_bytes([
        image[root_node_offset + INODE_I_MODE],
        image[root_node_offset + INODE_I_MODE + 1],
    ]);
    assert_eq!(i_mode, 0x41ED);

    // verify the root data block
    let root_data_offset = (main_blkaddr + ROOT_DATA_BLOCK_OFFSET) as usize * BLOCK_SIZE;
    // Check the dentry bitmap: bits 0 and 1 must be set
    assert_eq!(image[root_data_offset + DENTRY_BITMAP] & 0x03, 0x03);

    // Check entry 0: "." inode = root_ino
    let entry0_offset = root_data_offset + DENTRY_ENTRIES;
    let entry0_ino = u32::from_le_bytes([
        image[entry0_offset + 4],
        image[entry0_offset + 5],
        image[entry0_offset + 6],
        image[entry0_offset + 7],
    ]);
    assert_eq!(entry0_ino, 3);
    assert_eq!(image[root_data_offset + DENTRY_FILENAME], b'.');

    // Check entry 1: ".." inode = root_ino
    let entry1_offset = root_data_offset + DENTRY_ENTRIES + 11;
    let entry1_ino = u32::from_le_bytes([
        image[entry1_offset + 4],
        image[entry1_offset + 5],
        image[entry1_offset + 6],
        image[entry1_offset + 7],
    ]);
    assert_eq!(entry1_ino, 3);
    assert_eq!(image[root_data_offset + DENTRY_FILENAME + 8], b'.');
    assert_eq!(image[root_data_offset + DENTRY_FILENAME + 9], b'.');

    // Wrap with write_partition_sparse: expanded_size equals the prefix length (no full partition)
    let mut sparse = Vec::new();
    crate::fstoolkit::image::sparse::SparseImage::write_partition_sparse(
        &image,
        4096,
        image.len() as u64,
        &mut sparse,
        true,
    )
    .unwrap();
    let img = crate::fstoolkit::image::sparse::SparseImage::parse(&sparse).unwrap();
    assert_eq!(img.expanded_size(), image.len() as u64);
    img.verify_crc().unwrap(); // CRC self-consistent
}

#[test]
fn test_create_minimal_f2fs_238gb() {
    // Huge partition (userdata 238GB): the prefix is still 4098*4096, independent of partition size
    let partition_size = 238u64 * 1024 * 1024 * 1024;
    let image = create_minimal_f2fs(partition_size);
    assert_eq!(image.len(), 4098 * 4096);

    // Self-consistent: CRC / expanded_size do not depend on partition size
    let mut sparse = Vec::new();
    crate::fstoolkit::image::sparse::SparseImage::write_partition_sparse(
        &image,
        4096,
        image.len() as u64,
        &mut sparse,
        true,
    )
    .unwrap();
    let img = crate::fstoolkit::image::sparse::SparseImage::parse(&sparse).unwrap();
    assert_eq!(img.expanded_size(), image.len() as u64);
    img.verify_crc().unwrap();
}

#[test]
fn test_hash_filename() {
    let h = hash_filename(b".");
    // 0 * 13 + 46 = 46
    assert_eq!(h, 46);
    let h2 = hash_filename(b"..");
    // 46 * 13 + 46 = 644
    assert_eq!(h2, 644);
}
