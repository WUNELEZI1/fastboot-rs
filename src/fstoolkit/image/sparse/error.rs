//! Sparse parse/verify error type.

/// Parse failure reason.
#[derive(Debug)]
pub enum SparseError {
    /// Not a sparse image (bad magic); treat as raw
    NotSparse,
    UnsupportedVersion(u16),
    BadHeader,
    BadBlockSize(u32),
    Truncated,
    BadChunk,
    UnknownChunkType(u16),
    /// CRC-32 mismatch (image may be corrupt)
    CrcMismatch,
}

impl std::fmt::Display for SparseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SparseError::NotSparse => write!(f, "not a sparse image"),
            SparseError::UnsupportedVersion(v) => write!(f, "unsupported sparse version {v}"),
            SparseError::BadHeader => write!(f, "invalid sparse file header"),
            SparseError::BadBlockSize(b) => write!(f, "invalid sparse block size: {b}"),
            SparseError::Truncated => write!(f, "truncated sparse image"),
            SparseError::BadChunk => write!(f, "invalid sparse chunk structure"),
            SparseError::UnknownChunkType(t) => write!(f, "unknown sparse chunk type {t:#06x}"),
            SparseError::CrcMismatch => {
                write!(f, "sparse image CRC-32 mismatch (image may be corrupt)")
            }
        }
    }
}

impl std::error::Error for SparseError {}
