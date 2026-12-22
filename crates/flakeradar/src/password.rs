//! Argon2 on the blocking pool, a few at a time.
//!
//! One hash holds about 19 MiB and tens of milliseconds of a core, so running
//! them on the async workers, or without a bound, lets a login flood stall the
//! server.

// Rust guideline compliant 2026-07-21

use std::sync::{Arc, OnceLock};

use flakeradar_db::auth::{AuthError, hash_password, random_secret, verify_password};
use tokio::sync::Semaphore;

/// The longest password that is ever hashed, in bytes.
///
/// No password manager makes one near this, and hashing time grows with input.
pub const PASSWORD_MAX_BYTES: usize = 1024;

/// How many Argon2 runs may happen at once: about 80 MiB at the peak.
const CONCURRENT_HASHES: usize = 4;

/// Why a password could not be hashed or checked.
#[derive(Debug, thiserror::Error)]
pub enum HashingError {
    /// The blocking task died or the limit was closed.
    #[error("the password task did not finish")]
    Task,
    /// Argon2 refused.
    #[error(transparent)]
    Hash(#[from] AuthError),
}

/// Hashes and checks passwords with a concurrency limit.
#[derive(Debug, Clone)]
pub struct Passwords {
    permits: Arc<Semaphore>,
    /// The hash an unknown username is checked against, at the same cost.
    dummy: Arc<OnceLock<String>>,
}

impl Default for Passwords {
    fn default() -> Self {
        Self {
            permits: Arc::new(Semaphore::new(CONCURRENT_HASHES)),
            dummy: Arc::default(),
        }
    }
}

impl Passwords {
    /// Runs `work` on the blocking pool while holding a permit.
    async fn blocking<T: Send + 'static>(
        &self,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> Result<T, HashingError> {
        let permit = Arc::clone(&self.permits)
            .acquire_owned()
            .await
            .map_err(|_closed| HashingError::Task)?;
        tokio::task::spawn_blocking(move || {
            // The permit travels with the work, so a dropped request does not
            // free it while its hash is still running.
            let _permit = permit;
            work()
        })
        .await
        .map_err(|_join| HashingError::Task)
    }

    /// Whether `password` matches `stored`.
    ///
    /// With no stored hash the same work runs against a dummy and the answer is
    /// `false`, so an unknown username costs what a wrong password costs.
    ///
    /// # Errors
    ///
    /// Returns [`HashingError`] when the work does not finish.
    pub async fn verify(
        &self,
        password: String,
        stored: Option<String>,
    ) -> Result<bool, HashingError> {
        let dummy = Arc::clone(&self.dummy);
        self.blocking(move || {
            // An empty dummy would return early, so it is only kept on success.
            let dummy = dummy.get_or_init(|| hash_password(&random_secret()).unwrap_or_default());
            let known = stored.is_some();
            let hash = stored.as_deref().unwrap_or(dummy);
            verify_password(&password, hash).unwrap_or(false) && known
        })
        .await
    }

    /// Hashes a new password.
    ///
    /// # Errors
    ///
    /// Returns [`HashingError`] when Argon2 refuses or the work does not finish.
    pub async fn hash(&self, password: String) -> Result<String, HashingError> {
        Ok(self.blocking(move || hash_password(&password)).await??)
    }
}
