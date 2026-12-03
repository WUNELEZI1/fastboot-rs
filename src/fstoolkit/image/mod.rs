//! 镜像层：sparse 编解码 / boot 镜像构建。

pub mod bootimg;
pub mod sparse;

pub use bootimg::{BootHeader, Part, Version, build_image, parse_header};
pub use sparse::{Crc32, SPARSE_MAGIC, SparseChunk, SparseError, SparseImage};
