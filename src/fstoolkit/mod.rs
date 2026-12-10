//! # fstoolkit (embedded, self-contained)
//!
//! A dependency-free, self-contained Android filesystem / image read-write-erase toolkit.
//! Targets Windows x86_64, nightly + edition 2024; also runs host-side regression tests.
//!
//! Scope: the filesystem/image implementation embedded here (absorbed from fs_toolkit-rs, MIT, by WUNELEZI1),
//! keeping fastboot-rs fully self-contained with no external crates for filesystem work.
//!
//! Layers:
//! - [`api`]: **high-level entry point** (probe/read/extract/rewrite/write-back); preferred by other projects.
//! - [`error`] / [`io`] / [`traits`]: core abstractions (random-access IO, read/write/erase traits).
//! - [`image`]: image layer (sparse / gpt / super lp_metadata / bootimg / vendor_boot / payload).
//! - [`fs`]: filesystem layer (ext4 / f2fs / erofs).
//! - [`compress`]: self-contained compression (lz4 / DEFLATE / gzip / bzip2 / xz / zstd / xxhash; lz4 and gzip include the encoder).
//! - [`archive`]: archive layer (cpio newc for boot ramdisk parsing/rewriting; zip reading).

// Embedded library modules (absorbed from fs_toolkit-rs, MIT).
// - Keep the full upstream public API surface (including building blocks the CLI does not use yet);
// - Keep upstream idioms without stylistic rewrites, easing future sync:
//   constant-sized `chunks_exact(N)` is intentional, and nested `collapsible_if` conditions
//   read better when separated by comments.
#![allow(unused_imports, dead_code)]
#![allow(clippy::chunks_exact_to_as_chunks, clippy::collapsible_if)]

pub mod error;
pub mod io;
pub mod traits;

pub mod archive;
pub mod compress;
pub mod fs;
pub mod image;

pub use error::{Error, Result};
pub use io::{FileImage, MemImage, RandomRead};
pub use traits::{Content, Entry, EntryKind, FsEraser, FsReader, FsWriter, Node};
