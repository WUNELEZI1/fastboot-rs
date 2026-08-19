//! 最小 ext4 文件系统镜像生成
//!
//! 生成一个可被 Linux 内核挂载的最小 ext4 文件系统镜像，
//! 包含有效的 superblock、group descriptors、inode table 和根目录。
//! 支持 4096 字节块大小，单个 block group。

/// ext4 魔数
const EXT4_MAGIC: u16 = 0xEF53;

/// 默认块大小
const BLOCK_SIZE: u64 = 4096;

/// 块大小的对数（1024 << 2 = 4096）
const LOG_BLOCK_SIZE: u32 = 2;

/// 每个 block group 的最大块数
const BLOCKS_PER_GROUP: u32 = 32768;

/// 每个 block group 的 inode 数
const INODES_PER_GROUP: u32 = 256;

/// inode 大小
const INODE_SIZE: u16 = 256;

/// 根目录 inode 编号
const ROOT_INODE: u32 = 2;

/// 文件类型: 目录
const FILE_TYPE_DIR: u8 = 2;

/// 默认卷标
const VOLUME_LABEL: &[u8] = b"fastboot-rs";

/// 生成最小 ext4 文件系统的**结构前缀**（superblock / GDT / bitmap / inode table / 根目录数据块）。
///
/// 该实现只分配「结构区」大小的内存（`(data_block_start+1)` 个块，约 80KB），**不**为整个分区分配
/// `partition_size` 的内存——这是 format 大分区（如 userdata 可达上百 GB）时的关键约束：否则
/// `vec![0u8; partition_size]` 会因分配整块分区镜像而 OOM / 极慢。
///
/// 返回的 `Vec<u8>` 为结构前缀，`prefix.len()` 为 `BLOCK_SIZE` 的整数倍；剩余到 `partition_size`
/// 的区域全为零。调用方应通过 [`crate::sparse::SparseImage::write_partition_sparse`] 把它封装成
/// 覆盖整个分区的 sparse 后再刷写。
///
/// `partition_size`: 分区大小（字节），必须 >= 16MB
pub fn create_minimal_ext4(partition_size: u64) -> Vec<u8> {
    assert!(partition_size >= 16 * 1024 * 1024, "分区太小，至少需要 16MB");

    let total_blocks = (partition_size / BLOCK_SIZE) as u32;
    let blocks_per_group = BLOCKS_PER_GROUP.min(total_blocks);
    let inodes_per_group = INODES_PER_GROUP;

    // 计算 inode table 占用的块数
    let inode_table_blocks =
        (inodes_per_group as u64 * INODE_SIZE as u64).div_ceil(BLOCK_SIZE);

    // 数据块起始位置
    let data_block_start = 1 + 1 + 1 + inode_table_blocks as u32; // block bitmap + inode bitmap + inode table
    let used_blocks = data_block_start + 1; // +1 for root dir data block

    // 只分配结构区（到根目录数据块末尾），避免为整个分区分配内存
    let structure_len = (used_blocks as u64 * BLOCK_SIZE) as usize;
    let mut image = vec![0u8; structure_len];

    // ==================== Superblock (偏移 1024 字节) ====================
    let sb = &mut image[1024..2048];

    // s_inodes_count (0x00)
    write_u32_le(sb, 0x00, inodes_per_group);
    // s_blocks_count_lo (0x04)
    write_u32_le(sb, 0x04, total_blocks);
    // s_r_blocks_count_lo (0x08) - 保留块数
    write_u32_le(sb, 0x08, 0);
    // s_free_blocks_count_lo (0x0C)
    write_u32_le(sb, 0x0C, total_blocks - used_blocks);
    // s_free_inodes_count (0x10)
    write_u32_le(sb, 0x10, inodes_per_group - 1); // 只有根目录 inode 已用
    // s_first_data_block (0x14) - 对于 4096 块大小，为 0
    write_u32_le(sb, 0x14, 0);
    // s_log_block_size (0x18) - 4096 = 1024 << 2
    write_u32_le(sb, 0x18, LOG_BLOCK_SIZE);
    // s_log_cluster_size (0x1C) - 同块大小
    write_u32_le(sb, 0x1C, LOG_BLOCK_SIZE);
    // s_blocks_per_group (0x20)
    write_u32_le(sb, 0x20, blocks_per_group);
    // s_clusters_per_group (0x24) - 同 blocks_per_group
    write_u32_le(sb, 0x24, blocks_per_group);
    // s_inodes_per_group (0x28)
    write_u32_le(sb, 0x28, inodes_per_group);
    // s_mtime (0x2C) - 挂载时间
    write_u32_le(sb, 0x2C, 0);
    // s_wtime (0x30) - 写入时间
    write_u32_le(sb, 0x30, 0);
    // s_mnt_count (0x34)
    write_u16_le(sb, 0x34, 0);
    // s_max_mnt_count (0x36) - -1 表示不检查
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

    // s_first_ino (0x54) - 第一个非保留 inode
    write_u32_le(sb, 0x54, 11);
    // s_inode_size (0x58)
    write_u16_le(sb, 0x58, INODE_SIZE);
    // s_block_group_nr (0x5A) - 当前正在操作的 block group
    write_u16_le(sb, 0x5A, 0);
    // s_feature_compat (0x5C)
    write_u32_le(sb, 0x5C, 0);
    // s_feature_incompat (0x60) - FILETYPE | FLEX_BG
    write_u32_le(sb, 0x60, 0x42); // 0x2 (FILETYPE) | 0x40 (FLEX_BG)
    // s_feature_ro_compat (0x64)
    write_u32_le(sb, 0x64, 0);
    // s_uuid (0x68) - 16 字节 UUID
    // 使用固定 UUID 以便可重复
    let uuid: [u8; 16] = [
        0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77,
        0x88, 0x99, 0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0xFF,
    ];
    sb[0x68..0x78].copy_from_slice(&uuid);
    // s_volume_name (0x78) - 16 字节
    let label_len = VOLUME_LABEL.len().min(16);
    sb[0x78..0x78 + label_len].copy_from_slice(&VOLUME_LABEL[..label_len]);

    // s_last_mounted (0x88) - 64 字节
    // 保持为零

    // s_algorithm_usage_bitmap (0xC8) - 4 字节
    write_u32_le(sb, 0xC8, 0);

    // s_prealloc_blocks (0xCC)
    write_u8(sb, 0xCC, 0);
    // s_prealloc_dir_blocks (0xCD)
    write_u8(sb, 0xCD, 0);

    // s_reserved_gdt_blocks (0xCE) - 2 字节
    write_u16_le(sb, 0xCE, 0);

    // s_journal_uuid (0xD0) - 16 字节
    // 保持为零（无日志）

    // s_journal_inum (0xE0)
    write_u32_le(sb, 0xE0, 0);
    // s_journal_dev (0xE4)
    write_u32_le(sb, 0xE4, 0);
    // s_last_orphan (0xE8)
    write_u32_le(sb, 0xE8, 0);

    // s_hash_seed (0xEC) - 16 字节
    // 保持为零

    // s_def_hash_version (0xFC)
    write_u8(sb, 0xFC, 0);
    // s_reserved_char_pad (0xFD)
    write_u8(sb, 0xFD, 0);

    // s_default_mount_opts (0xFE) - 4 字节
    write_u32_le(sb, 0xFE, 0);

    // s_first_meta_bg (0x102) - 4 字节
    write_u32_le(sb, 0x102, 0);

    // s_mkfs_time (0x106) - 4 字节
    write_u32_le(sb, 0x106, 0);

    // s_jnl_blocks (0x10A) - 17 * 4 字节
    // 保持为零

    // ==================== Group Descriptors (偏移 2048 字节) ====================
    let gdt = &mut image[2048..2080];

    // bg_block_bitmap_lo (0x00)
    write_u32_le(gdt, 0x00, 1);
    // bg_inode_bitmap_lo (0x04)
    write_u32_le(gdt, 0x04, 2);
    // bg_inode_table_lo (0x08)
    write_u32_le(gdt, 0x08, 3);
    // bg_free_blocks_count_lo (0x0C)
    write_u16_le(gdt, 0x0C, (total_blocks - used_blocks) as u16);
    // bg_free_inodes_count_lo (0x0E)
    write_u16_le(gdt, 0x0E, (inodes_per_group - 1) as u16);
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
    // bg_itable_unused_lo (0x1C)
    write_u16_le(gdt, 0x1C, (inodes_per_group - 1) as u16);
    // bg_checksum (0x1E)
    write_u16_le(gdt, 0x1E, 0);

    // ==================== Block Bitmap (Block 1) ====================
    let block_bitmap_start = BLOCK_SIZE as usize;
    // 标记前 used_blocks 个块为已用 (1)
    for i in 0..used_blocks as usize {
        let byte_idx = block_bitmap_start + i / 8;
        let bit_idx = i % 8;
        image[byte_idx] |= 1 << bit_idx;
    }

    // ==================== Inode Bitmap (Block 2) ====================
    let inode_bitmap_start = (2 * BLOCK_SIZE) as usize;
    // 标记 inode 2 (root) 为已用
    // inode 编号从 1 开始，所以 inode 2 对应 bit 1（bit 0 对应 inode 1 即 bad block inode）
    image[inode_bitmap_start] |= 0x06; // bit 1 (inode 1) and bit 2 (inode 2) 已用

    // ==================== Inode Table (Block 3 开始) ====================
    let inode_table_start = (3 * BLOCK_SIZE) as usize;

    // 每个 inode 256 字节，inode 编号从 1 开始
    // inode 1: bad block inode (保留，可保持为零)
    // inode 2: root directory inode

    // 根目录 inode 偏移: inode_table_start + (2 - 1) * INODE_SIZE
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
    // i_block[0] (0x28): 指向数据块 11
    write_u32_le(root_inode, 0x28, data_block_start);
    // i_block[1..15] 保持为零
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
    // i_extra_isize (0x76): 扩展 inode 大小
    write_u16_le(root_inode, 0x76, 0);

    // ==================== 根目录数据块 (Block data_block_start) ====================
    let dir_block_start = (data_block_start as u64 * BLOCK_SIZE) as usize;
    let dir_block = &mut image[dir_block_start..dir_block_start + BLOCK_SIZE as usize];

    let mut offset = 0;

    // 条目 ".": inode=2, type=dir
    // ext4_dir_entry: inode(4) + rec_len(2) + name_len(1) + file_type(1) + name
    let _entry1_size = 4 + 2 + 1 + 1 + 1; // = 9, padded to 12
    let entry1_rec_len = 12u16;
    write_u32_le(dir_block, offset, ROOT_INODE);
    offset += 4;
    write_u16_le(dir_block, offset, entry1_rec_len);
    offset += 2;
    write_u8(dir_block, offset, 1); // name_len = 1
    offset += 1;
    write_u8(dir_block, offset, FILE_TYPE_DIR); // file_type = 2 (dir)
    offset += 1;
    dir_block[offset] = b'.';
    offset += 1;

    // 条目 "..": inode=2, type=dir, 最后一个条目填满剩余空间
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
    // 剩余空间保持为零

    image
}

/// 计算 superblock 的校验和（可用于验证）
#[allow(dead_code)]
fn superblock_checksum(_sb: &[u8]) -> u32 {
    // 简单的 CRC-32C 风格校验，但为了最小实现，返回 0
    // 实际 ext4 使用 CRC-32C
    0
}

/// 从字符串解析 u64，按**十六进制**语义解析（支持可选 `0x`/`0X` 前缀）。
///
/// 设备 `partition-size:<part>` 变量在多数 bootloader（含 MediaTek LK）下返回的是**无 `0x`
/// 前缀的十六进制**（如 `1a638f8000`），而官方 fastboot 会自行补 `0x` 前缀后输出。
/// 因此这里对无前缀字符串也按十六进制解析（`u64::from_str_radix(s, 16)` 对纯数字串同样
/// 返回正确的 hex 值），仅当它不含十六进制字符时才回退十进制，兼顾二者。
pub fn parse_u64_hex(s: &str) -> Result<u64, std::num::ParseIntError> {
    let s = s.trim();
    if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        return u64::from_str_radix(hex, 16);
    }
    match u64::from_str_radix(s, 16) {
        Ok(v) => Ok(v),
        // 字符串不含十六进制字符（如纯十进制 "80000" 仍被 hex 解析为 0x80000，故此处仅兜底）
        Err(_) => s.parse(),
    }
}

// ==================== 小端写入辅助函数 ====================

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
        // 现在返回结构前缀（data_block_start=19 + 根目录块 1 = 20 块），而非整块分区镜像
        assert_eq!(image.len(), 20 * 4096);

        // 验证 superblock magic
        let magic = u16::from_le_bytes([image[1024 + 0x38], image[1024 + 0x39]]);
        assert_eq!(magic, EXT4_MAGIC);

        // 验证块大小对数
        let log_block = u32::from_le_bytes([
            image[1024 + 0x18],
            image[1024 + 0x19],
            image[1024 + 0x1A],
            image[1024 + 0x1B],
        ]);
        assert_eq!(log_block, 2);

        // 验证根目录 inode
        let inode_table_start = 3 * 4096;
        let root_inode_off = inode_table_start + 256;
        let i_mode = u16::from_le_bytes([
            image[root_inode_off],
            image[root_inode_off + 1],
        ]);
        assert_eq!(i_mode, 0x41ED);

        // 验证根目录数据块位置
        // inode_table_blocks = (256 * 256 + 4095) / 4096 = 16
        // data_block_start = 1 + 1 + 1 + 16 = 19
        // 验证 inode 指向正确的数据块
        let i_block0 = u32::from_le_bytes([
            image[root_inode_off + 0x28],
            image[root_inode_off + 0x29],
            image[root_inode_off + 0x2A],
            image[root_inode_off + 0x2B],
        ]);
        assert_eq!(i_block0, 19); // data_block_start = 19

        // 验证根目录数据块
        let dir_block_start = 19 * 4096;
        let inode = u32::from_le_bytes([
            image[dir_block_start],
            image[dir_block_start + 1],
            image[dir_block_start + 2],
            image[dir_block_start + 3],
        ]);
        assert_eq!(inode, 2); // . entry point to inode 2
        // name_len 在 offset 6 (inode 4 + rec_len 2)
        assert_eq!(image[dir_block_start + 6], 1); // name_len = 1
        // name 在 offset 8 (inode 4 + rec_len 2 + name_len 1 + file_type 1)
        assert_eq!(image[dir_block_start + 8], b'.'); // name = "."

        // 用 write_partition_sparse 封装为覆盖整个分区的 sparse：expanded_size 应为分区大小
        let mut sparse = Vec::new();
        crate::sparse::SparseImage::write_partition_sparse(&image, 4096, partition_size, &mut sparse)
            .unwrap();
        let img = crate::sparse::SparseImage::parse(&sparse).unwrap();
        assert_eq!(img.expanded_size(), partition_size);
        img.verify_crc().unwrap(); // CRC 自洽
    }

    #[test]
    fn test_parse_u64_hex_variants() {
        // 带 0x 前缀
        assert_eq!(parse_u64_hex("0x1A638F8000").unwrap(), 0x1A63_8F80_00);
        // 无前缀的十六进制（MediaTek LK 的 partition-size 变量格式）
        assert_eq!(parse_u64_hex("1a638f8000").unwrap(), 0x1A63_8F80_00);
        assert_eq!(parse_u64_hex("80000").unwrap(), 0x80000);
        // 带空格
        assert_eq!(parse_u64_hex(" 0x280000000 ").unwrap(), 0x2_8000_0000);
    }
}