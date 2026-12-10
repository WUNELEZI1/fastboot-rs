//! Minimal f2fs image generation (used by `format`).

pub mod format;

pub use format::{F2fsEraser, create_minimal_f2fs};
