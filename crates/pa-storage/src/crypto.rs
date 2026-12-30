use argon2::{
    Argon2,
    password_hash::{
        Error as PasswordHashError, PasswordHash, PasswordHasher, PasswordVerifier, SaltString,
        rand_core::OsRng,
    },
};

use crate::error::StorageError;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VerifyOutcome {
    pub valid: bool,
    pub needs_rehash: bool,
}

/// Hashes a plaintext password using Argon2id on Tokio's blocking thread pool.
pub async fn hash_password(password: String) -> Result<String, StorageError> {
    tokio::task::spawn_blocking(move || {
        let salt = SaltString::generate(&mut OsRng);
        let argon2 = Argon2::default();
        argon2
            .hash_password(password.as_bytes(), &salt)
            .map(|h| h.to_string())
            .map_err(|e| StorageError::Crypto(format!("argon2 hash failed: {e}")))
    })
    .await
    .map_err(|e| StorageError::Crypto(format!("password hashing task failed: {e}")))?
}

/// Hashes a plaintext password using Bcrypt with an explicit cost factor on Tokio's blocking pool.
/// Useful for room password compatibility or generating legacy Bcrypt hashes in tests.
pub async fn hash_password_bcrypt_cost(
    password: String,
    cost: u32,
) -> Result<String, StorageError> {
    tokio::task::spawn_blocking(move || {
        bcrypt::hash(password, cost)
            .map_err(|e| StorageError::Crypto(format!("bcrypt hash failed: {e}")))
    })
    .await
    .map_err(|e| StorageError::Crypto(format!("bcrypt hashing task failed: {e}")))?
}

/// Verifies a plaintext password against either an Argon2 (`$argon2...`) or legacy Bcrypt
/// (`$2a$`, `$2b$`, `$2y$`) PHC hash on Tokio's blocking thread pool.
///
/// Legacy Bcrypt matches report `needs_rehash = true` so callers can transparently upgrade
/// user hashes to Argon2id on successful login.
pub async fn verify_password(
    password: String,
    password_hash: String,
) -> Result<VerifyOutcome, StorageError> {
    tokio::task::spawn_blocking(move || {
        if password_hash.starts_with("$argon2") {
            let parsed = PasswordHash::new(&password_hash)
                .map_err(|e| StorageError::Crypto(format!("invalid argon2 hash format: {e}")))?;
            match Argon2::default().verify_password(password.as_bytes(), &parsed) {
                Ok(()) => Ok(VerifyOutcome {
                    valid: true,
                    needs_rehash: !password_hash.starts_with("$argon2id$"),
                }),
                Err(PasswordHashError::Password) => Ok(VerifyOutcome {
                    valid: false,
                    needs_rehash: false,
                }),
                Err(e) => Err(StorageError::Crypto(format!("argon2 verify error: {e}"))),
            }
        } else if password_hash.starts_with("$2a$")
            || password_hash.starts_with("$2b$")
            || password_hash.starts_with("$2y$")
        {
            let valid = bcrypt::verify(password, &password_hash)
                .map_err(|e| StorageError::Crypto(format!("bcrypt verify error: {e}")))?;
            Ok(VerifyOutcome {
                valid,
                needs_rehash: valid,
            })
        } else {
            Ok(VerifyOutcome {
                valid: false,
                needs_rehash: false,
            })
        }
    })
    .await
    .map_err(|e| StorageError::Crypto(format!("password verification task failed: {e}")))?
}
