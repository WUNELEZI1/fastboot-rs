//! Minimal ext4 filesystem image generation
//!
//! Builds a minimal ext4 image mountable by the Linux kernel,
//! containing a valid superblock, group descriptors, inode table and root directory.
//! Supports a 4096-byte block size with a single block group.
//!
//! ## Design constraint (format of huge partitions, e.g. userdata of 100+ GB)
//!
//! When the caller wraps this structural prefix as sparse via `write_partition_sparse`,
//! it passes `total_size = prefix.len()` (**flash only structural blocks, not the whole partition**); the rest
//! was zeroed by the preceding `erase` and lies outside the filesystem. The generator therefore declares **only
//! the blocks it actually uses** (~20 blocks, ~80KB) rather than the whole partition. Official `make_ext4fs` fills
//! the partition, but under our "erase then write structure" scheme this is the only internally consistent
//! choice (a `total_blocks` far beyond the written single-group structure makes the kernel refuse to mount).
//!
//! Because the structure is always far smaller than `BLOCKS_PER_GROUP` (32768 -> 128MB), one block group
//! describes a filesystem of any partition size, with no multi-group layout and no full-partition allocation.

/// ext4 magic
const EXT4_MAGIC: u16 = 0xEF53;

/// Default block size
const BLOCK_SIZE: u64 = 4096;

/// Block size log (1024 << 2 = 4096)
const LOG_BLOCK_SIZE: u32 = 2;

/// Blocks per block group (standard value; the structure is always smaller, hence a single group)
const BLOCKS_PER_GROUP: u32 = 32768;

/// Inodes per block group
const INODES_PER_GROUP: u32 = 256;

/// Inode size
const INODE_SIZE: u16 = 256;

/// Root directory inode number
const ROOT_INODE: u32 = 2;

/// File type: directory
const FILE_TYPE_DIR: u8 = 2;

/// Default volume label
const VOLUME_LABEL: &[u8] = b"fastboot-rs";

/// Build the **structural prefix** of a minimal ext4 filesystem (superblock / GDT / bitmap / inode table / root dir block).
///
/// Allocates only the structure area (`used_blocks` blocks, ~80KB), **not** `partition_size` bytes for the whole
/// partition -- critical when formatting huge partitions (userdata can reach 100+ GB), where `vec![0u8; partition_size]`
/// would OOM or crawl.
///
/// The returned `Vec<u8>` is the structural prefix with `prefix.len()` a multiple of `BLOCK_SIZE`; the declared
/// `total_blocks` equals those structure blocks (~20), and the rest of the partition is zeros outside the filesystem.
///
/// `partition_size`: partition size in bytes, used only for a minimum sanity check (must fit the structure area).
pub fn create_minimal_ext4(partition_size: u64) -> Vec<u8> {
    // With 4096-byte blocks, one block group's metadata occupies exactly 21 blocks (84KB):
    //   block 0      : superblock (@1024)
    //   block 1      : Group Descriptor Table (GDT)
    //   block 2      : block bitmap
    //   block 3      : inode bitmap
    //   block 4..19  : inode table (16 blocks)
    //   block 20     : root directory data block
    // Require the partition to fit the structure area (with a small margin).
    assert!(
        partition_size >= 21 * BLOCK_SIZE,
        "partition too small for the ext4 structure area (need at least {} bytes)",
        21 * BLOCK_SIZE
    );

    let inodes_per_group = INODES_PER_GROUP;

    // Compute blocks used by the inode table
    let inode_table_blocks = (inodes_per_group as u64 * INODE_SIZE as u64).div_ceil(BLOCK_SIZE); // 16

    // Block layout (4096-byte blocks, numbered from 0). The old code wrote the GDT at offset 2048 (a 1KiB-block
    // position), so the kernel/e2fsck read a bitmap instead of the GDT at block 1 and reported
    // "Corrupt group descriptor: bad block for block bitmap". Here everything shifts one block for 4096-byte blocks.
    let gdt_blk: u32 = 1;
    let block_bitmap_blk: u32 = 2;
    let inode_bitmap_blk: u32 = 3;
    let inode_table_blk: u32 = 4;
    let root_dir_blk = inode_table_blk + inode_table_blocks as u32; // 20
    let used_blocks = root_dir_blk + 1; // 21

    // Declared blocks = structure blocks + a small reserve of free blocks (0 free would look like a full disk after mount).
    // These reserved blocks follow the structure, lie inside the filesystem but are unused by metadata/data, and
    // read as zeros on disk (erased before format), i.e. effectively free.
    let free_slack: u32 = 16;
    let total_blocks = used_blocks + free_slack; // 37

    // Allocate only the structure area (through the root dir block), never the whole partition
    let structure_len = (used_blocks as u64 * BLOCK_SIZE) as usize;
    let mut image = vec![0u8; structure_len];

    // ==================== superblock (offset 1024) ====================
    let sb = &mut image[1024..2048];

    // s_inodes_count (0x00)
    write_u32_le(sb, 0x00, inodes_per_group);
    // s_blocks_count_lo (0x04)
    write_u32_le(sb, 0x04, total_blocks);
    // s_r_blocks_count_lo (0x08) - reserved blocks
    write_u32_le(sb, 0x08, 0);
    // s_free_blocks_count_lo (0x0C)
    write_u32_le(sb, 0x0C, total_blocks - used_blocks);
    // s_free_inodes_count (0x10): inodes 1..10 are reserved (used), so free = 256 - 10 = 246.
    write_u32_le(sb, 0x10, inodes_per_group - 10);
    // s_first_data_block (0x14) - 0 for a 4096-byte block size
    write_u32_le(sb, 0x14, 0);
    // s_log_block_size (0x18) - 4096 = 1024 << 2
    write_u32_le(sb, 0x18, LOG_BLOCK_SIZE);
    // s_log_cluster_size (0x1C) - same as block size
    write_u32_le(sb, 0x1C, LOG_BLOCK_SIZE);
    // s_blocks_per_group (0x20)
    write_u32_le(sb, 0x20, BLOCKS_PER_GROUP);
    // s_clusters_per_group (0x24) - same as blocks_per_group
    write_u32_le(sb, 0x24, BLOCKS_PER_GROUP);
    // s_inodes_per_group (0x28)
    write_u32_le(sb, 0x28, inodes_per_group);
    // s_mtime (0x2C) - mount time
    write_u32_le(sb, 0x2C, 0);
    // s_wtime (0x30) - write time
    write_u32_le(sb, 0x30, 0);
    // s_mnt_count (0x34)
    write_u16_le(sb, 0x34, 0);
    // s_max_mnt_count (0x36) - -1 disables the check
    write_u16_le(sb, 0x36, 0xFFFF);
    // s_magic (0x38)
    write_u16_le(sb, 0x38, EXT4_MAGIC);
    // s_state (0x3A) - 1 = clean
    write_u16_le(sb, 0x3A, 1);
    // s_errors (0x3C) - 1 = continue
    write_u16_le(sb, 0x3C, 1);
    // s_minor_rev_level (0x3E)
    write_u16_le(sb, 0x3E, 0);
    // s_lastcheck (0x40)
    write_u32_le(sb, 0x40, 0);
    // s_checkinterval (0x44)
    write_u32_le(sb, 0x44, 0);
    // s_creator_os (0x48) - 0 = Linux
    write_u32_le(sb, 0x48, 0);
    // s_rev_level (0x4C) - 1 = dynamic
    write_u32_le(sb, 0x4C, 1);
    // s_def_resuid (0x50)
    write_u16_le(sb, 0x50, 0);
    // s_def_resgid (0x52)
    write_u16_le(sb, 0x52, 0);

    // s_first_ino (0x54) - first non-reserved inode
    write_u32_le(sb, 0x54, 11);
    // s_inode_size (0x58)
    write_u16_le(sb, 0x58, INODE_SIZE);
    // s_block_group_nr (0x5A) - block group in use
    write_u16_le(sb, 0x5A, 0);
    // s_feature_compat (0x5C)
    write_u32_le(sb, 0x5C, 0);
    // s_feature_incompat (0x60): FILETYPE(0x2) only.
    // The old code wrote 0x42 calling it FLEX_BG, but 0x40 is INCOMPAT_EXTENTS; the root inode uses legacy
    // i_block[] direct mapping with i_flags=0 and no extent-tree header (magic 0xF30A), contradicting EXTENTS.
    // The bogus bit is dropped; only file-type-in-dirent remains (used by root entries).
    write_u32_le(sb, 0x60, 0x2);
    // s_feature_ro_compat (0x64)
    write_u32_le(sb, 0x64, 0);
    // s_uuid (0x68) - 16-byte UUID
    // A fixed UUID keeps output reproducible
    let uuid: [u8; 16] = [
        0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xAA, 0xBB, 0xCC, 0xDD, 0xEE,
        0xFF,
    ];
    sb[0x68..0x78].copy_from_slice(&uuid);
    // s_volume_name (0x78) - 16 bytes
    let label_len = VOLUME_LABEL.len().min(16);
    sb[0x78..0x78 + label_len].copy_from_slice(&VOLUME_LABEL[..label_len]);

    // s_last_mounted (0x88) - 64 bytes
    // left as zeros

    // s_algorithm_usage_bitmap (0xC8) - 4 bytes
    write_u32_le(sb, 0xC8, 0);

    // s_prealloc_blocks (0xCC)
    write_u8(sb, 0xCC, 0);
    // s_prealloc_dir_blocks (0xCD)
    write_u8(sb, 0xCD, 0);

    // s_reserved_gdt_blocks (0xCE) - 2 bytes
    write_u16_le(sb, 0xCE, 0);

    // s_journal_uuid (0xD0) - 16 bytes
    // zeros (no journal)

    // s_journal_inum (0xE0)
    write_u32_le(sb, 0xE0, 0);
    // s_journal_dev (0xE4)
    write_u32_le(sb, 0xE4, 0);
    // s_last_orphan (0xE8)
    write_u32_le(sb, 0xE8, 0);

    // s_hash_seed (0xEC) - 16 bytes
    // left as zeros

    // s_def_hash_version (0xFC)
    write_u8(sb, 0xFC, 0);
    // s_reserved_char_pad (0xFD)
    write_u8(sb, 0xFD, 0);

    // s_default_mount_opts (0xFE) - 4 bytes
    write_u32_le(sb, 0xFE, 0);

    // s_first_meta_bg (0x102) - 4 bytes
    write_u32_le(sb, 0x102, 0);

    // s_mkfs_time (0x106) - 4 bytes
    write_u32_le(sb, 0x106, 0);

    // s_jnl_blocks (0x10A) - 17 * 4 bytes
    // left as zeros

    // ==================== group descriptors (block 1, offset 4096) ====================
    let gdt = &mut image
        [(gdt_blk as usize) * BLOCK_SIZE as usize..(gdt_blk as usize) * BLOCK_SIZE as usize + 32];

    // bg_block_bitmap_lo (0x00)
    write_u32_le(gdt, 0x00, block_bitmap_blk);
    // bg_inode_bitmap_lo (0x04)
    write_u32_le(gdt, 0x04, inode_bitmap_blk);
    // bg_inode_table_lo (0x08)
    write_u32_le(gdt, 0x08, inode_table_blk);
    // bg_free_blocks_count_lo (0x0C)
    write_u16_le(gdt, 0x0C, (total_blocks - used_blocks) as u16);
    // bg_free_inodes_count_lo (0x0E): same as s_free_inodes_count = 246
    write_u16_le(gdt, 0x0E, (inodes_per_group - 10) as u16);
    // bg_used_dirs_count_lo (0x10)
    write_u16_le(gdt, 0x10, 1);
    // bg_flags (0x12)
    write_u16_le(gdt, 0x12, 0);
    // bg_exclude_bitmap_lo (0x14)
    write_u32_le(gdt, 0x14, 0);
    // bg_block_bitmap_csum_lo (0x18)
    write_u16_le(gdt, 0x18, 0);
    // bg_inode_bitmap_csum_lo (0x1A)
    write_u16_le(gdt, 0x1A, 0);
    // bg_itable_unused_lo (0x1C): used inodes = 10 reserved (1..10, including root inode 2) plus none,
    // consistent with s_free_inodes_count(246).
    write_u16_le(gdt, 0x1C, (inodes_per_group - 10) as u16);
    // bg_checksum (0x1E)
    write_u16_le(gdt, 0x1E, 0);

    // ==================== Block Bitmap (block 2) ====================
    let block_bitmap_start = (block_bitmap_blk as usize) * BLOCK_SIZE as usize;
    // Mark the first used_blocks blocks as used (1): block 0 (superblock) through block 20 (root dir).
    for i in 0..used_blocks as usize {
        let byte_idx = block_bitmap_start + i / 8;
        let bit_idx = i % 8;
        image[byte_idx] |= 1 << bit_idx;
    }
    // Bits beyond the group boundary ([total_blocks, s_blocks_per_group)) must be 1 or e2fsck reports
    // "Padding at end of block bitmap is not set".
    for i in total_blocks as usize..BLOCKS_PER_GROUP as usize {
        let byte_idx = block_bitmap_start + i / 8;
        let bit_idx = i % 8;
        image[byte_idx] |= 1 << bit_idx;
    }

    // ==================== Inode Bitmap (block 3) ====================
    let inode_bitmap_start = (inode_bitmap_blk as usize) * BLOCK_SIZE as usize;
    // Inodes start at 1; 1..10 are reserved and must be marked used (bits 0..9), while unused inodes
    // stay 0. Then s_free_inodes_count = 256 - 10 = 246 matches the bitmap (no longer "only inode 2").
    // Bits beyond s_inodes_per_group (padding) are 1, matching the block bitmap convention.
    for i in 0..10 {
        let byte_idx = inode_bitmap_start + i / 8;
        let bit_idx = i % 8;
        image[byte_idx] |= 1 << bit_idx;
    }
    for i in INODES_PER_GROUP as usize..BLOCKS_PER_GROUP as usize {
        let byte_idx = inode_bitmap_start + i / 8;
        let bit_idx = i % 8;
        image[byte_idx] |= 1 << bit_idx;
    }

    // ==================== inode table (starts at block 4) ====================
    let inode_table_start = (inode_table_blk as usize) * BLOCK_SIZE as usize;

    // 256 bytes per inode, numbered from 1
    // inode 1: bad block inode (reserved; may stay zero)
    // inode 2: root directory inode

    // Root inode offset: inode_table_start + (2 - 1) * INODE_SIZE
    let root_inode_offset = inode_table_start + (ROOT_INODE as usize - 1) * INODE_SIZE as usize;
    let root_inode = &mut image[root_inode_offset..root_inode_offset + INODE_SIZE as usize];

    // i_mode (0x00): S_IFDIR | 0755 = 0x41ED
    write_u16_le(root_inode, 0x00, 0x41ED);
    // i_uid (0x02)
    write_u16_le(root_inode, 0x02, 0);
    // i_size_lo (0x04): 1 block = 4096 bytes
    write_u32_le(root_inode, 0x04, BLOCK_SIZE as u32);
    // i_atime (0x08)
    write_u32_le(root_inode, 0x08, 0);
    // i_ctime (0x0C)
    write_u32_le(root_inode, 0x0C, 0);
    // i_mtime (0x10)
    write_u32_le(root_inode, 0x10, 0);
    // i_dtime (0x14)
    write_u32_le(root_inode, 0x14, 0);
    // i_gid (0x18)
    write_u16_le(root_inode, 0x18, 0);
    // i_links_count (0x1A): 2 (for "." and "..")
    write_u16_le(root_inode, 0x1A, 2);
    // i_blocks_lo (0x1C): 1 block = 8 sectors (512 bytes each)
    write_u32_le(root_inode, 0x1C, 8);
    // i_flags (0x20)
    write_u32_le(root_inode, 0x20, 0);
    // i_osd1 (0x24)
    write_u32_le(root_inode, 0x24, 0);
    // i_block[0] (0x28): points at root dir block 20
    write_u32_le(root_inode, 0x28, root_dir_blk);
    // i_block[1..15] remain zero
    // i_generation (0x64)
    write_u32_le(root_inode, 0x64, 0);
    // i_file_acl (0x68)
    write_u32_le(root_inode, 0x68, 0);
    // i_size_high (0x6C)
    write_u32_le(root_inode, 0x6C, 0);
    // i_obso_faddr (0x70)
    write_u32_le(root_inode, 0x70, 0);
    // i_osd2 (0x74)
    write_u16_le(root_inode, 0x74, 0);
    // i_extra_isize (0x76): extra inode size
    write_u16_le(root_inode, 0x76, 0);

    // ==================== root directory block (block 20) ====================
    let dir_block_start = (root_dir_blk as u64 * BLOCK_SIZE) as usize;
    let dir_block = &mut image[dir_block_start..dir_block_start + BLOCK_SIZE as usize];

    let mut offset = 0usize;

    // entry ".": inode=2, type=dir
    // ext4_dir_entry: inode(4) + rec_len(2) + name_len(1) + file_type(1) + name(1)
    let entry1_rec_len = 12u16; // 4+2+1+1+1 = 9, 4-byte aligned to 12
    write_u32_le(dir_block, offset, ROOT_INODE);
    offset += 4;
    write_u16_le(dir_block, offset, entry1_rec_len);
    offset += 2;
    write_u8(dir_block, offset, 1); // name_len = 1
    offset += 1;
    write_u8(dir_block, offset, FILE_TYPE_DIR); // file_type = 2 (dir)
    offset += 1;
    dir_block[offset] = b'.';
    // Entries align by rec_len: the next must start at the entry1_rec_len boundary (12), padding stays 0.
    offset = entry1_rec_len as usize;

    // entry "..": inode=2, type=dir; the last entry fills the rest (rec_len = block size - 12)
    let entry2_rec_len = (BLOCK_SIZE as u16) - entry1_rec_len;
    write_u32_le(dir_block, offset, ROOT_INODE);
    offset += 4;
    write_u16_le(dir_block, offset, entry2_rec_len);
    offset += 2;
    write_u8(dir_block, offset, 2); // name_len = 2
    offset += 1;
    write_u8(dir_block, offset, FILE_TYPE_DIR); // file_type = 2 (dir)
    offset += 1;
    dir_block[offset] = b'.';
    dir_block[offset + 1] = b'.';
    // the remaining space stays zero

    image
}

/// Compute the superblock checksum (for verification)
#[allow(dead_code)]
fn superblock_checksum(_sb: &[u8]) -> u32 {
    // A CRC-32C-style checksum is possible, but the minimal build returns 0
    // Real ext4 uses CRC-32C
    0
}

/// Parse a u64 from a string as **hex** (optional `0x`/`0X` prefix).
///
/// On most bootloaders (including MediaTek LK) `partition-size:<part>` returns hex **without an `0x`
/// prefix** (e.g. `1a638f8000`). `u64::from_str_radix(s, 16)` also parses digit-only strings
/// correctly (`"80000"` -> `0x80000`), so no decimal fallback is needed. The old `Err(_) => s.parse()`
/// branch was dead code: digit-only strings never hit `Err`, and non-hex strings fail there anyway.
pub fn parse_u64_hex(s: &str) -> Result<u64, std::num::ParseIntError> {
    let s = s.trim();
    if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        return u64::from_str_radix(hex, 16);
    }
    u64::from_str_radix(s, 16)
}

// ==================== little-endian write helpers ====================

fn write_u8(buf: &mut [u8], offset: usize, val: u8) {
    buf[offset] = val;
}

fn write_u16_le(buf: &mut [u8], offset: usize, val: u16) {
    let bytes = val.to_le_bytes();
    buf[offset..offset + 2].copy_from_slice(&bytes);
}

fn write_u32_le(buf: &mut [u8], offset: usize, val: u32) {
    let bytes = val.to_le_bytes();
    buf[offset..offset + 4].copy_from_slice(&bytes);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_create_minimal_ext4_128mb() {
        let partition_size = 128 * 1024 * 1024u64;
        let image = create_minimal_ext4(partition_size);
        // Returns the structure prefix through the root dir block: root_dir_blk=20 + 1 = 21 blocks,
        // length = 21*4096 independent of partition size. Declared total_blocks = 21 + 16 reserved = 37.
        assert_eq!(image.len(), 21 * 4096);

        // verify the superblock magic
        let magic = u16::from_le_bytes([image[1024 + 0x38], image[1024 + 0x39]]);
        assert_eq!(magic, EXT4_MAGIC);

        // verify the block-size log
        let log_block = u32::from_le_bytes([
            image[1024 + 0x18],
            image[1024 + 0x19],
            image[1024 + 0x1A],
            image[1024 + 0x1B],
        ]);
        assert_eq!(log_block, 2);

        // verify declared total_blocks (21 + 16 reserved free) = 37
        let s_blocks_count = u32::from_le_bytes([
            image[1024 + 0x04],
            image[1024 + 0x05],
            image[1024 + 0x06],
            image[1024 + 0x07],
        ]);
        assert_eq!(s_blocks_count, 37);

        // Verify the inode bitmap: inodes 1..10 reserved (bits 0..9 = 0x3FF), other unused inode bits 0,
        // matching free_inodes = inodes_per_group - 10 = 246 in the superblock/GDT. The bitmap is block 3.
        let inode_bitmap_lo = image[3 * 4096]; // inode bitmap in block 3
        let inode_bitmap_hi = image[3 * 4096 + 1];
        assert_eq!(
            u16::from_le_bytes([inode_bitmap_lo, inode_bitmap_hi]),
            0x3FF,
            "the low 16 inode-bitmap bits must mark inodes 1..10 used (0x3FF), matching the free count"
        );
        // free inode count (superblock 0x10) = inodes_per_group - 10 = 246
        let s_free_inodes = u32::from_le_bytes([
            image[1024 + 0x10],
            image[1024 + 0x11],
            image[1024 + 0x12],
            image[1024 + 0x13],
        ]);
        assert_eq!(s_free_inodes, INODES_PER_GROUP - 10);

        // verify the root inode (inode table at block 4)
        let inode_table_start = 4 * 4096;
        let root_inode_off = inode_table_start + 256;
        let i_mode = u16::from_le_bytes([image[root_inode_off], image[root_inode_off + 1]]);
        assert_eq!(i_mode, 0x41ED);

        // verify the root data block location
        // inode_table_blocks = (256 * 256 + 4095) / 4096 = 16
        // gdt=1, block bitmap=2, inode bitmap=3, inode table=4..19, root dir=20
        // verify the inode points at the right block
        let i_block0 = u32::from_le_bytes([
            image[root_inode_off + 0x28],
            image[root_inode_off + 0x29],
            image[root_inode_off + 0x2A],
            image[root_inode_off + 0x2B],
        ]);
        assert_eq!(i_block0, 20); // root_dir_blk = 20

        // verify the root data block
        let dir_block_start = 20 * 4096;
        let inode = u32::from_le_bytes([
            image[dir_block_start],
            image[dir_block_start + 1],
            image[dir_block_start + 2],
            image[dir_block_start + 3],
        ]);
        assert_eq!(inode, 2); // . entry point to inode 2
        // name_len at offset 6 (inode 4 + rec_len 2)
        assert_eq!(image[dir_block_start + 6], 1); // name_len = 1
        // name at offset 8 (inode 4 + rec_len 2 + name_len 1 + file_type 1)
        assert_eq!(image[dir_block_start + 8], b'.'); // name = "."

        // Wrap with write_partition_sparse (format's usage: total_size = prefix.len()).
        // expanded_size equals the prefix length (filesystem blocks), not the partition size; the rest was erased.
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

        // Also verify with a huge partition: output is size-independent (still 21 structural blocks)
        let big = create_minimal_ext4(238u64 * 1024 * 1024 * 1024);
        assert_eq!(big.len(), 21 * 4096);
        let mut sparse2 = Vec::new();
        crate::fstoolkit::image::sparse::SparseImage::write_partition_sparse(
            &big,
            4096,
            big.len() as u64,
            &mut sparse2,
            true,
        )
        .unwrap();
        let img2 = crate::fstoolkit::image::sparse::SparseImage::parse(&sparse2).unwrap();
        assert_eq!(img2.expanded_size(), big.len() as u64);
        img2.verify_crc().unwrap();
    }

    #[test]
    fn test_parse_u64_hex_variants() {
        // with 0x prefix
        assert_eq!(parse_u64_hex("0x1A638F8000").unwrap(), 0x001A_638F_8000);
        // unprefixed hex (MediaTek LK partition-size format)
        assert_eq!(parse_u64_hex("1a638f8000").unwrap(), 0x001A_638F_8000);
        assert_eq!(parse_u64_hex("80000").unwrap(), 0x8_0000);
        // with spaces
        assert_eq!(parse_u64_hex(" 0x280000000 ").unwrap(), 0x2_8000_0000);
    }
}
