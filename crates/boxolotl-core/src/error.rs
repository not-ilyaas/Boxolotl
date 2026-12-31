use serde::{Deserialize, Serialize};
use std::fmt;

/// An error with a stable `code` for programs and a `message` for people.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Error {
    pub code: String,
    pub message: String,
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

impl Error {
    pub fn new(code: &str, message: impl Into<String>) -> Self {
        Self { code: code.into(), message: message.into() }
    }
    pub fn invalid(message: impl Into<String>) -> Self {
        Self::new("invalid", message)
    }
    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new("not_found", message)
    }
    pub fn state(message: impl Into<String>) -> Self {
        Self::new("wrong_state", message)
    }
    pub fn unsupported(message: impl Into<String>) -> Self {
        Self::new("unsupported", message)
    }
    pub fn corrupt(message: impl Into<String>) -> Self {
        Self::new("corrupt", message)
    }
    /// Wraps an I/O error with the thing that was being done.
    pub fn io(what: impl fmt::Display, e: std::io::Error) -> Self {
        let code = if e.kind() == std::io::ErrorKind::NotFound { "not_found" } else { "io" };
        Self::new(code, format!("{what}: {e}"))
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}
impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        let code = if e.kind() == std::io::ErrorKind::NotFound { "not_found" } else { "io" };
        Self::new(code, e.to_string())
    }
}
impl From<serde_json::Error> for Error {
    fn from(e: serde_json::Error) -> Self {
        Self::new("bad_data", e.to_string())
    }
}
