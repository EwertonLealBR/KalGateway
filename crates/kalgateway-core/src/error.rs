use thiserror::Error;

/// Error type shared across the gateway.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum Error {
    #[error("invalid resource: {0}")]
    Invalid(String),
    #[error("resource not found: {0}")]
    NotFound(String),
    #[error("conflict: {0}")]
    Conflict(String),
    #[error("store: {0}")]
    Store(String),
    #[error("configuration: {0}")]
    Config(String),
    #[error("internal: {0}")]
    Internal(String),
}

pub type Result<T> = std::result::Result<T, Error>;
