use std::sync::{Arc, OnceLock};
use std::time::Duration;

use argon2::{
    Argon2,
    password_hash::{
        Error as PasswordHashError, PasswordHash, PasswordHasher, PasswordVerifier, SaltString,
        rand_core::{OsRng, RngCore},
    },
};
use tokio::sync::{OnceCell, OwnedSemaphorePermit, Semaphore};

use crate::error::StorageError;

/// Prefix placed on `StorageError::Crypto` messages when the password-hashing queue times out.
pub const HASH_OVERLOADED_PREFIX: &str = "password hash overloaded:";

/// Default maximum time a hashing/verification request waits in the concurrency queue.
pub const HASH_QUEUE_TIMEOUT: Duration = Duration::from_secs(5);

static HASH_SEMAPHORE: OnceLock<Arc<Semaphore>> = OnceLock::new();
static DUMMY_ARGON2_HASH: OnceCell<String> = OnceCell::const_new();

fn default_max_concurrent_hashes() -> usize {
    std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .clamp(2, 8)
}

/// Optionally overrides the global password-hashing concurrency limit before first use.
pub fn configure_password_hash_concurrency(max_concurrent: usize) {
    let limit = max_concurrent.max(1);
    let _ = HASH_SEMAPHORE.set(Arc::new(Semaphore::new(limit)));
}

fn hash_semaphore() -> &'static Arc<Semaphore> {
    HASH_SEMAPHORE.get_or_init(|| Arc::new(Semaphore::new(default_max_concurrent_hashes())))
}

async fn acquire_hash_permit(
    semaphore: &Arc<Semaphore>,
    timeout: Duration,
) -> Result<OwnedSemaphorePermit, StorageError> {
    match tokio::time::timeout(timeout, semaphore.clone().acquire_owned()).await {
        Ok(Ok(permit)) => Ok(permit),
        Ok(Err(_)) => Err(StorageError::Crypto(format!(
            "{HASH_OVERLOADED_PREFIX} semaphore closed"
        ))),
        Err(_) => Err(StorageError::Crypto(format!(
            "{HASH_OVERLOADED_PREFIX} timed out waiting after {}ms",
            timeout.as_millis()
        ))),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VerifyOutcome {
    pub valid: bool,
    pub needs_rehash: bool,
}

/// Hashes a plaintext password using Argon2id on Tokio's blocking thread pool,
/// bounded by the global hashing concurrency semaphore with a queue timeout.
pub async fn hash_password(password: String) -> Result<String, StorageError> {
    let permit = acquire_hash_permit(hash_semaphore(), HASH_QUEUE_TIMEOUT).await?;
    tokio::task::spawn_blocking(move || {
        // Keep the permit alive until the blocking Argon2id task finishes,
        // even if the caller's future is cancelled mid-flight.
        let _permit = permit;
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
    let permit = acquire_hash_permit(hash_semaphore(), HASH_QUEUE_TIMEOUT).await?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        bcrypt::hash(password, cost)
            .map_err(|e| StorageError::Crypto(format!("bcrypt hash failed: {e}")))
    })
    .await
    .map_err(|e| StorageError::Crypto(format!("bcrypt hashing task failed: {e}")))?
}

/// Verifies a plaintext password against either an Argon2 (`$argon2...`) or legacy Bcrypt
/// (`$2a$`, `$2b$`, `$2y$`) PHC hash on Tokio's blocking thread pool, bounded by the global
/// hashing concurrency semaphore with a queue timeout.
///
/// Legacy Bcrypt matches report `needs_rehash = true` so callers can transparently upgrade
/// user hashes to Argon2id on successful login.
pub async fn verify_password(
    password: String,
    password_hash: String,
) -> Result<VerifyOutcome, StorageError> {
    let permit = acquire_hash_permit(hash_semaphore(), HASH_QUEUE_TIMEOUT).await?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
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

/// Pre-computes the lazy dummy Argon2id PHC hash so missing-user login checks pay the exact same
/// single verification cost as existing-user login checks.
pub async fn warm_dummy_password_hash() -> Result<(), StorageError> {
    let _ = get_dummy_hash().await?;
    Ok(())
}

async fn get_dummy_hash() -> Result<&'static String, StorageError> {
    DUMMY_ARGON2_HASH
        .get_or_try_init(|| async {
            let mut secret = [0u8; 32];
            OsRng.fill_bytes(&mut secret);
            hash_password(hex::encode(secret)).await
        })
        .await
}

/// Performs a constant-cost Argon2id verification against a dummy hash to equalize login timing
/// for non-existent or disabled accounts.
pub async fn dummy_verify_password(password: String) -> Result<(), StorageError> {
    let dummy_hash = get_dummy_hash().await?.clone();
    let _ = verify_password(password, dummy_hash).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[tokio::test]
    async fn hash_permit_bounds_concurrency_and_times_out_when_full() {
        let sem = Arc::new(Semaphore::new(2));
        let in_flight = Arc::new(AtomicUsize::new(0));
        let max_seen = Arc::new(AtomicUsize::new(0));

        let mut handles = Vec::new();
        for _ in 0..4 {
            let sem_c = sem.clone();
            let in_flight_c = in_flight.clone();
            let max_seen_c = max_seen.clone();
            handles.push(tokio::spawn(async move {
                let _permit = acquire_hash_permit(&sem_c, Duration::from_secs(2))
                    .await
                    .expect("queued permit should succeed within timeout");
                let cur = in_flight_c.fetch_add(1, Ordering::SeqCst) + 1;
                max_seen_c.fetch_max(cur, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(60)).await;
                in_flight_c.fetch_sub(1, Ordering::SeqCst);
            }));
        }

        for h in handles {
            h.await.unwrap();
        }
        assert_eq!(max_seen.load(Ordering::SeqCst), 2);

        // Hold both permits and verify a 3rd caller times out with HASH_OVERLOADED_PREFIX.
        let _p1 = acquire_hash_permit(&sem, Duration::from_millis(50))
            .await
            .unwrap();
        let _p2 = acquire_hash_permit(&sem, Duration::from_millis(50))
            .await
            .unwrap();
        let err = acquire_hash_permit(&sem, Duration::from_millis(40))
            .await
            .expect_err("expected queue timeout when semaphore is saturated");
        assert!(
            err.to_string().contains(HASH_OVERLOADED_PREFIX),
            "unexpected error: {err}"
        );
    }

    #[tokio::test]
    async fn dummy_verify_runs_real_argon2_without_error() {
        warm_dummy_password_hash().await.unwrap();
        dummy_verify_password("not-the-real-password".to_string())
            .await
            .unwrap();
    }
}
