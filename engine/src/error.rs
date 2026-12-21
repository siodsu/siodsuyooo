//! Error type shared by all `engine` components.

use std::fmt;
use std::io;

/// Convenience result alias for the `engine` crate.
pub type EngineResult<T> = Result<T, EngineError>;

/// Failures produced by the engine adapter.
#[derive(Debug)]
pub enum EngineError {
    /// Filesystem or process I/O error.
    Io(io::Error),
    /// Persisted state could not (de)serialised.
    Store(String),
    /// Subscription or node URI could not be parsed.
    Parse(String),
    /// Subscription update failed (parse or transport).
    Subscription(String),
    /// HTTP(S) fetch failed or the server returned a non-2xx status.
    Http(String),
    /// The `shoes` engine binary could not be started.
    EngineUnavailable(String),
    /// The engine process exited immediately after start or crashed.
    EngineExited(String),
    /// Generated engine configuration is invalid for the requested state.
    Config(String),
    /// TV pairing failed or expired.
    Pairing(String),
}

impl EngineError {
    pub fn store(message: impl Into<String>) -> Self {
        EngineError::Store(message.into())
    }

    pub fn parse(message: impl Into<String>) -> Self {
        EngineError::Parse(message.into())
    }

    pub fn subscription(message: impl Into<String>) -> Self {
        EngineError::Subscription(message.into())
    }

    pub fn http(message: impl Into<String>) -> Self {
        EngineError::Http(message.into())
    }

    pub fn config(message: impl Into<String>) -> Self {
        EngineError::Config(message.into())
    }

    pub fn pairing(message: impl Into<String>) -> Self {
        EngineError::Pairing(message.into())
    }
}

impl fmt::Display for EngineError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            EngineError::Io(error) => write!(f, "engine I/O error: {error}"),
            EngineError::Store(message) => write!(f, "state store error: {message}"),
            EngineError::Parse(message) => write!(f, "parse error: {message}"),
            EngineError::Subscription(message) => write!(f, "subscription error: {message}"),
            EngineError::Http(message) => write!(f, "HTTP error: {message}"),
            EngineError::EngineUnavailable(message) => write!(f, "engine unavailable: {message}"),
            EngineError::EngineExited(message) => write!(f, "engine exited: {message}"),
            EngineError::Config(message) => write!(f, "engine config error: {message}"),
            EngineError::Pairing(message) => write!(f, "TV pairing error: {message}"),
        }
    }
}

impl std::error::Error for EngineError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            EngineError::Io(error) => Some(error),
            _ => None,
        }
    }
}

impl From<io::Error> for EngineError {
    fn from(error: io::Error) -> Self {
        EngineError::Io(error)
    }
}
