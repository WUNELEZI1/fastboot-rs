//! # fstoolkit（内嵌自研实现）
//!
//! 零第三方依赖、全部自研的 Android 文件系统 / 镜像读写擦工具链。
//! 目标平台 Windows x86_64、nightly + edition 2024；亦可 host 侧跑回归测试。
//!
//! 定位：本仓库内嵌的文件系统/镜像处理实现（源码吸收自 fs_toolkit-rs，MIT，作者 WUNELEZI1），
//! 使 fastboot-rs 在文件系统处理上完全自研、不依赖外部 crate。
//!
//! 分层：
//! - [`api`]：**高层统一入口**（探测/读取/提取/改写/写回），其他项目首选。
//! - [`error`] / [`io`] / [`traits`] / [`xattr`]：核心抽象（随机读 IO、统一读写擦 trait）。
//! - [`image`]：镜像层（sparse / gpt / super lp_metadata / bootimg / vendor_boot / payload）。
//! - [`fs`]：文件系统层（ext4 / f2fs / erofs）。
//! - [`compress`]：自研压缩（lz4 / DEFLATE / gzip / bzip2 / xz / zstd / xxhash；lz4 与 gzip 含压缩写侧）。
//! - [`archive`]：归档层（cpio newc，boot ramdisk 解析/改写；zip 读取）。

// 内嵌库模块（源码吸收自 fs_toolkit-rs，MIT）。
// - 完整保留上游公共 API 面（含当前 CLI 未使用的构建块）；
// - 保留上游既有写法，不做纯风格性改写，便于后续与上游同步：
//   `chunks_exact(N)` 的常量分块是明确意图，`collapsible_if` 的多层条件
//   在有注释分隔时更易读。
#![allow(unused_imports, dead_code)]
#![allow(clippy::chunks_exact_to_as_chunks, clippy::collapsible_if)]

pub mod api;
pub mod error;
pub mod io;
pub mod traits;
pub mod xattr;

pub mod archive;
pub mod compress;
pub mod crypto;
pub mod fs;
pub mod image;

pub use api::{AttrPatch, FsImage, FsKind, Overlay};
pub use error::{Error, Result};
pub use io::{FileImage, MemImage, RandomRead};
pub use traits::{Content, Entry, EntryKind, FsEraser, FsReader, FsWriter, Node};
