//! Filesystem layer: only the minimal image generation needed by format.

pub mod f2fs;

pub use f2fs::create_minimal_f2fs;
