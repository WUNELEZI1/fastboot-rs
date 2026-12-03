//! 文件系统层：仅保留 format 所需的最小镜像生成。

pub mod f2fs;

pub use f2fs::create_minimal_f2fs;
