use thiserror::Error;

#[derive(Debug, Error)]
pub enum VaultError {
    #[error("invalid password or tampered master key")]
    BadPassword,

    #[error("container public key does not match pinned key")]
    KeySwapped,

    #[error("corrupt container: {0}")]
    Corrupt(String),

    #[error("invalid path: {0}")]
    InvalidPath(String),

    #[error("path not found: {0}")]
    NotFound(String),

    #[error("path already exists: {0}")]
    AlreadyExists(String),

    #[error("directory is not empty: {0}")]
    NotEmpty(String),

    #[error("path is a directory: {0}")]
    IsDirectory(String),

    #[error("path is not a directory: {0}")]
    NotDirectory(String),

    #[error("invalid KDF parameters: {0}")]
    InvalidParams(String),

    #[error("crypto error: {0}")]
    Crypto(String),

    #[error("DPAPI error: {0}")]
    Dpapi(String),

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

pub type Result<T> = std::result::Result<T, VaultError>;
