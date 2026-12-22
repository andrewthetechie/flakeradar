//! Argon2 on the blocking pool, a few at a time.
//!
//! One hash holds about 19 MiB and tens of milliseconds of a core, so running
//! them on the async workers, or without a bound, lets a login flood stall the
//! server.

// Rust guideline compliant 2026-07-21

use std::sync::{Arc, OnceLock};

use flakeradar_db::auth::{AuthError, hash_password, random_secret, verify_password};

use crate::gate::{Gate, GateError};

/// The longest password that is ever hashed, in bytes.
///
/// No password manager makes one near this, and hashing time grows with input.
pub const PASSWORD_MAX_BYTES: usize = 1024;

/// Why a password could not be hashed or checked.
#[derive(Debug, thiserror::Error)]
pub enum HashingError {
    /// Too much hashing is already queued.
    #[error("too much password work is queued")]
    Busy,
    /// The blocking task died.
    #[error("the password task did not finish")]
    Task,
    /// Argon2 refused.
    #[error(transparent)]
    Hash(#[from] AuthError),
}

/// Hashes and checks passwords, a few at a time with a bounded queue.
#[derive(Debug, Clone, Default)]
pub struct Passwords {
    gate: Gate,
    /// The hash an unknown username is checked against, at the same cost.
    dummy: Arc<OnceLock<String>>,
}

impl Passwords {
    /// Passwords that admit `capacity` pieces of work, running or waiting.
    pub(crate) fn with_capacity(capacity: usize) -> Self {
        Self {
            gate: Gate::with_capacity(capacity),
            dummy: Arc::default(),
        }
    }

    /// Runs `work` behind the gate.
    async fn blocking<T: Send + 'static>(
        &self,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> Result<T, HashingError> {
        self.gate.run(work).await.map_err(|error| match error {
            GateError::Busy => HashingError::Busy,
            GateError::Task => HashingError::Task,
        })
    }

    /// Whether `password` matches `stored`.
    ///
    /// With no stored hash the same work runs against a dummy and the answer is
    /// `false`, so an unknown username costs what a wrong password costs.
    ///
    /// # Errors
    ///
    /// Returns [`HashingError`] when the queue is full or the work does not
    /// finish.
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
    /// Returns [`HashingError`] when the queue is full, Argon2 refuses or the
    /// work does not finish.
    pub async fn hash(&self, password: String) -> Result<String, HashingError> {
        Ok(self.blocking(move || hash_password(&password)).await??)
    }
}

#[cfg(test)]
mod tests {
    use super::{HashingError, Passwords};

    #[tokio::test]
    async fn work_that_does_not_finish_is_reported_as_lost() {
        let lost = Passwords::default()
            .blocking(|| panic!("the work fails"))
            .await;
        assert!(matches!(lost, Err::<(), _>(HashingError::Task)));
    }
}
