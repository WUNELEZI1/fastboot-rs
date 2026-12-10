//! A lightweight self-contained error type, replacing the `anyhow` dependency.
//!
//! Goal: keep anyhow's core ergonomics -- any std error propagates via `?`, and the `bail!` / `anyhow!`
//! macros (defined at the crate root in `main.rs`) build messages with `format!` -- while **introducing no external crates**,
//! matching the project's "zero DLL / minimal deps / single executable" stance, and smaller than pulling in `anyhow`
//! with its transitive dependencies.
//!
//! Note: `Error` deliberately does **not** implement `std::error::Error`, avoiding a coherence
//! conflict with the blanket `From` below (std already has `impl<T> From<T> for T`). Message errors are built by
//! [`Error::msg`], not `From<String>`.

use std::fmt;

/// Generic error: wraps any `std::error::Error`, or a message built by [`Error::msg`].
pub struct Error {
    inner: Box<dyn std::error::Error + Send + Sync>,
}

/// Simple message error (used by `bail!` / `anyhow!`).
struct MsgError(String);

impl fmt::Display for MsgError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}
impl fmt::Debug for MsgError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("MsgError").field(&self.0).finish()
    }
}
impl std::error::Error for MsgError {}

impl Error {
    /// Build an error from a message (equivalent to the `anyhow!` macro).
    pub fn msg(s: impl Into<String>) -> Self {
        Error {
            inner: Box::new(MsgError(s.into())),
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.inner)
    }
}
impl fmt::Debug for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.inner)
    }
}

/// Any std error -> `Error`, so `?` works for `io::Error` / `ParseIntError` / `SparseError`.
///
/// Only this one blanket impl is kept (no separate `From` for `String` / `&str`,
/// which would conflict once upstream possibly implements `std::error::Error` for `String`).
impl<E: std::error::Error + Send + Sync + 'static> From<E> for Error {
    fn from(e: E) -> Self {
        Error { inner: Box::new(e) }
    }
}

/// Result alias (replaces `anyhow::Result`).
pub type Result<T> = std::result::Result<T, Error>;
