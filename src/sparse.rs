//! Android sparse 镜像格式解析（对应 AOSP `sparse_format.h`）。
//!
//! sparse 镜像是 Android 对超大分区的紧凑表示：把"全零 / 重复填充"区域用
//! `DONT_CARE` / `FILL` chunk 描述，仅 `RAW` chunk 携带真实数据。Host 端
//! （fastboot）需把每个 chunk 还原成原始字节流，按块 `download` + `flash` 写入设备，
//! bootloader 在多次 `flash:<part>` 之间保持写入偏移、顺序追加。
//!
//! 本模块只做**解析与校验**，不触碰任何设备 I/O，因此零平台依赖、可独立测试。

pub const SPARSE_MAGIC: u32 = 0xed26ff3a;

const CHUNK_RAW: u16 = 0xCAC1;
const CHUNK_FILL: u16 = 0xCAC2;
const CHUNK_DONT_CARE: u16 = 0xCAC3;
const CHUNK_CRC32: u16 = 0xCAC4;

/// 一个 chunk 的语义化表示。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SparseChunk<'a> {
    /// 原始数据切片（直接取自镜像缓冲，零拷贝）
    Raw(&'a [u8]),
    /// 4 字节填充值 + 该 chunk 展开后的总字节数
    Fill { value: u32, bytes: u64 },
    /// 不关心内容的区域：需下载零缓冲并 `flash` 以推进写入偏移（字节数）
    DontCare(u64),
    /// CRC32 chunk（数据内的校验和，Host 端忽略）
    Crc(u32),
}

struct ChunkMeta {
    ty: u16,
    /// RAW: 数据在镜像中的偏移与长度
    offset: usize,
    len: usize,
    /// FILL / CRC 的 4 字节值
    value: u32,
    /// FILL / DONT_CARE 展开后的字节数
    bytes: u64,
}

/// 解析后的 sparse 镜像，提供逐 chunk 迭代。
pub struct SparseImage<'a> {
    data: &'a [u8],
    #[allow(dead_code)]
    blk_size: u32,
    chunks: Vec<ChunkMeta>,
}

impl<'a> SparseImage<'a> {
    /// 解析 sparse 镜像。
    ///
    /// - `magic` 不匹配 → [`SparseError::NotSparse`]（调用方应视为原始镜像）；
    /// - 其它任何结构非法 → 对应的 [`SparseError`]（调用方应视为损坏并上报）。
    pub fn parse(data: &'a [u8]) -> Result<Self, SparseError> {
        if data.len() < 28 {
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
        let file_hdr_size = rd_u16(data, 8) as usize;
        let chunk_hdr_size = rd_u16(data, 10) as usize;
        if file_hdr_size < 28 || chunk_hdr_size < 12 {
            return Err(SparseError::BadHeader);
        }
        let blk_size = rd_u32(data, 12);
        if blk_size == 0 || !blk_size.is_multiple_of(4) {
            return Err(SparseError::BadBlockSize(blk_size));
        }
        let total_chunks = rd_u32(data, 20) as usize;

        let mut chunks = Vec::with_capacity(total_chunks);
        let mut pos = file_hdr_size;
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
                    ChunkMeta { ty: cty, offset, len: dlen, value: 0, bytes }
                }
                CHUNK_FILL => {
                    if total_sz - chunk_hdr_size != 4 {
                        return Err(SparseError::BadChunk);
                    }
                    let value = rd_u32(data, pos + chunk_hdr_size);
                    ChunkMeta { ty: cty, offset: 0, len: 0, value, bytes }
                }
                CHUNK_DONT_CARE => {
                    if total_sz != chunk_hdr_size {
                        return Err(SparseError::BadChunk);
                    }
                    ChunkMeta { ty: cty, offset: 0, len: 0, value: 0, bytes }
                }
                CHUNK_CRC32 => {
                    if total_sz - chunk_hdr_size != 4 {
                        return Err(SparseError::BadChunk);
                    }
                    let value = rd_u32(data, pos + chunk_hdr_size);
                    ChunkMeta { ty: cty, offset: 0, len: 0, value, bytes }
                }
                _ => return Err(SparseError::UnknownChunkType(cty)),
            };
            chunks.push(meta);
            pos += total_sz;
        }

        Ok(Self { data, blk_size, chunks })
    }

    /// 逐个 chunk 迭代，供刷写逻辑使用。
    pub fn chunks(&self) -> impl Iterator<Item = SparseChunk<'_>> {
        self.chunks.iter().map(|m| match m.ty {
            CHUNK_RAW => SparseChunk::Raw(&self.data[m.offset..m.offset + m.len]),
            CHUNK_FILL => SparseChunk::Fill { value: m.value, bytes: m.bytes },
            CHUNK_DONT_CARE => SparseChunk::DontCare(m.bytes),
            CHUNK_CRC32 => SparseChunk::Crc(m.value),
            _ => unreachable!(),
        })
    }

    /// 展开后的原始镜像总字节数（用于日志 / 校验）。
    #[allow(dead_code)]
    pub fn expanded_size(&self) -> u64 {
        self.chunks.iter().map(|m| m.bytes).sum()
    }
}

/// 解析失败原因。
#[derive(Debug)]
pub enum SparseError {
    /// 不是 sparse 镜像（magic 不匹配），应按原始镜像处理
    NotSparse,
    UnsupportedVersion(u16),
    BadHeader,
    BadBlockSize(u32),
    Truncated,
    BadChunk,
    UnknownChunkType(u16),
}

impl std::fmt::Display for SparseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SparseError::NotSparse => write!(f, "不是 sparse 镜像"),
            SparseError::UnsupportedVersion(v) => write!(f, "不支持的 sparse 版本 {v}"),
            SparseError::BadHeader => write!(f, "sparse 文件头非法"),
            SparseError::BadBlockSize(b) => write!(f, "sparse 块大小非法: {b}"),
            SparseError::Truncated => write!(f, "sparse 镜像截断"),
            SparseError::BadChunk => write!(f, "sparse chunk 结构非法"),
            SparseError::UnknownChunkType(t) => write!(f, "未知 sparse chunk 类型 {t:#06x}"),
        }
    }
}

impl std::error::Error for SparseError {}

#[inline]
fn rd_u16(d: &[u8], off: usize) -> u16 {
    u16::from_le_bytes(d[off..off + 2].try_into().unwrap())
}

#[inline]
fn rd_u32(d: &[u8], off: usize) -> u32 {
    u32::from_le_bytes(d[off..off + 4].try_into().unwrap())
}
