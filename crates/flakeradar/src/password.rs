//! Argon2 on the blocking pool, a few at a time.
//!
//! One hash holds about 19 MiB and tens of milliseconds of a core, so running
//! them on the async workers, or without a bound, lets a login flood stall the
//! server.

// Rust guideline compliant 2026-07-21

use std::sync::{Arc, OnceLock};

use flakeradar_db::auth::{AuthError, hash_password, random_secret, verify_password};

use crate::gate::{Gate, GateError};

/// Why a password could not be hashed or checked.
#[derive(Debug, thiserror::Error)]
pub enum HashingError {
    /// Too much hashing is already queued.
    #[error("too much password work is queued")]
    Busy,
    /// The blocking task died.
    #[error("the password task did not finish")]
    Task,
    /// Argon2 could not do the work.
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
    /// Returns [`HashingError`] when the queue is full, the work does not
    /// finish or Argon2 cannot run. That is no verdict on the password.
    pub async fn verify(
        &self,
        password: String,
        stored: Option<String>,
    ) -> Result<bool, HashingError> {
        let dummy = Arc::clone(&self.dummy);
        Ok(self
            .blocking(move || {
                check(
                    &dummy,
                    &password,
                    stored.as_deref(),
                    || hash_password(&random_secret()),
                    verify_password,
                )
            })
            .await??)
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

/// Checks `password` against `stored`, or against the dummy without one.
///
/// The dummy is made before either check, so while `make` fails a known and an
/// unknown username fail alike. Only a hash `make` completed is kept, and a
/// failed attempt is made again on the next call.
fn check(
    dummy: &OnceLock<String>,
    password: &str,
    stored: Option<&str>,
    make: impl FnOnce() -> Result<String, AuthError>,
    verify: impl FnOnce(&str, &str) -> Result<bool, AuthError>,
) -> Result<bool, AuthError> {
    let dummy = if let Some(made) = dummy.get() {
        made
    } else {
        let fresh = make()?;
        dummy.get_or_init(|| fresh)
    };
    match verify(password, stored.unwrap_or(dummy)) {
        Ok(matches) => Ok(matches && stored.is_some()),
        // An unusable stored hash opens nothing.
        Err(AuthError::Invalid(_)) => Ok(false),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::OnceLock;

    use flakeradar_db::auth::{AuthError, hash_password, verify_password};

    use super::{HashingError, Passwords, check};

    const PASSWORD: &str = "correct horse battery staple";

    fn refused() -> Result<String, AuthError> {
        Err(AuthError::Hashing("out of memory".to_owned()))
    }

    #[test]
    fn a_dummy_that_cannot_be_made_is_not_kept_and_both_kinds_of_user_fail_alike() {
        let stored = hash_password(PASSWORD).expect("hashed");
        let dummy = OnceLock::new();
        for known in [Some(stored.as_str()), None] {
            let answer = check(&dummy, PASSWORD, known, refused, verify_password);
            assert!(matches!(answer, Err(AuthError::Hashing(_))), "{known:?}");
            assert_eq!(dummy.get(), None);
        }
        let make = || hash_password("the dummy");
        assert!(
            !check(&dummy, "the dummy", None, make, verify_password).expect("made on the retry")
        );
        assert!(
            dummy
                .get()
                .is_some_and(|made| made.starts_with("$argon2id$"))
        );
        assert!(
            check(&dummy, PASSWORD, Some(&stored), refused, verify_password)
                .expect("not made again")
        );
    }

    #[test]
    fn a_stored_hash_that_asks_for_the_wrong_thing_opens_nothing() {
        let stored = hash_password(PASSWORD).expect("hashed");
        let other_version = stored.replace("v=19", "v=18");
        assert!(matches!(
            verify_password(PASSWORD, &other_version),
            Err(AuthError::Invalid(_))
        ));
        let dummy = OnceLock::from(stored);
        let answer = check(
            &dummy,
            PASSWORD,
            Some(&other_version),
            refused,
            verify_password,
        );
        assert!(!answer.expect("a verdict"));
    }

    #[test]
    fn a_check_that_runs_out_of_memory_is_no_verdict() {
        let stored = hash_password(PASSWORD).expect("hashed");
        let dummy = OnceLock::from(stored);
        let answer = check(&dummy, PASSWORD, Some("a stored hash"), refused, |_, _| {
            Err(AuthError::Hashing("out of memory".to_owned()))
        });
        assert!(matches!(answer, Err(AuthError::Hashing(_))), "{answer:?}");
    }

    #[tokio::test]
    async fn work_that_does_not_finish_is_reported_as_lost() {
        let lost = Passwords::default()
            .blocking(|| panic!("the work fails"))
            .await;
        assert!(matches!(lost, Err::<(), _>(HashingError::Task)));
    }
}
