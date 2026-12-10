//! Dependency-free error layer: context string plus an optional OS error code for structured handling.

use std::fmt;

/// Unified error type. Zero third-party deps; replaces anyhow.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error {
    msg: String,
    os_code: Option<u32>,
}

pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    /// Build from a message.
    pub fn msg(s: impl Into<String>) -> Self {
        Error {
            msg: s.into(),
            os_code: None,
        }
    }

    /// Build from a message plus an OS error code (structured, avoiding string matching).
    pub fn os(s: impl Into<String>, code: u32) -> Self {
        Error {
            msg: s.into(),
            os_code: Some(code),
        }
    }

    /// The OS error code.
    pub fn os_code(&self) -> Option<u32> {
        self.os_code
    }

    /// The message text.
    pub fn message(&self) -> &str {
        &self.msg
    }

    /// Prepend a context prefix.
    pub fn context(mut self, ctx: impl AsRef<str>) -> Self {
        self.msg = format!("{}: {}", ctx.as_ref(), self.msg);
        self
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.os_code {
            Some(c) => write!(f, "{} (os error {c})", self.msg),
            None => write!(f, "{}", self.msg),
        }
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        let code = e.raw_os_error().map(|c| c as u32);
        Error {
            msg: e.to_string(),
            os_code: code,
        }
    }
}

impl From<String> for Error {
    fn from(s: String) -> Self {
        Error::msg(s)
    }
}

impl From<&str> for Error {
    fn from(s: &str) -> Self {
        Error::msg(s)
    }
}

impl From<std::str::Utf8Error> for Error {
    fn from(e: std::str::Utf8Error) -> Self {
        Error::msg(format!("UTF-8 decode failed: {e}"))
    }
}

impl From<std::string::FromUtf8Error> for Error {
    fn from(e: std::string::FromUtf8Error) -> Self {
        Error::msg(format!("UTF-8 conversion failed: {e}"))
    }
}

impl From<std::num::ParseIntError> for Error {
    fn from(e: std::num::ParseIntError) -> Self {
        Error::msg(format!("integer parse failed: {e}"))
    }
}
