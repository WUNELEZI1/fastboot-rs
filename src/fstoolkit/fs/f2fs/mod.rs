//! f2fs 最小镜像生成（供 `format` 使用）。

pub mod format;

pub use format::{F2fsEraser, create_minimal_f2fs};
