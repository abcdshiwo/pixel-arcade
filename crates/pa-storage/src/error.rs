use thiserror::Error;

#[derive(Debug, Error)]
pub enum StorageError {
    #[error("payload exceeds maximum size of {max_bytes} bytes")]
    PayloadTooLarge { max_bytes: u64 },

    #[error("not found: {0}")]
    NotFound(String),

    #[error("range not satisfiable for resource of size {total_size} bytes")]
    RangeNotSatisfiable { total_size: u64 },

    #[error("hash mismatch: expected {expected}, got {actual}")]
    HashMismatch { expected: String, actual: String },

    #[error("conflict: {0}")]
    Conflict(String),

    #[error("validation error: {0}")]
    Validation(String),

    #[error("database error: {0}")]
    Database(#[from] sqlx::Error),

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("HTTP storage error: {0}")]
    Http(String),

    #[error("crypto error: {0}")]
    Crypto(String),
}

impl From<pa_core::CoreError> for StorageError {
    fn from(err: pa_core::CoreError) -> Self {
        match err {
            pa_core::CoreError::Validation(msg) => Self::Validation(msg),
            pa_core::CoreError::InvalidUtf8 => {
                Self::Validation("UTF-8 text decoding error".to_string())
            }
        }
    }
}
