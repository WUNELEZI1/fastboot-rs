//! Image layer: sparse codec / boot image builder.

pub mod bootimg;
pub mod sparse;

pub use bootimg::{BootHeader, Part, Version, build_image, parse_header};
pub use sparse::{Crc32, SPARSE_MAGIC, SparseChunk, SparseError, SparseImage};
