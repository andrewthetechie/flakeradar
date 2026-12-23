//! ALTCHA proof-of-work challenges and their single-use verification.
//!
//! The signing secrets are random per process, so a restart voids outstanding
//! challenges. The widget needs a secure context, so only an HTTPS instance asks
//! for one.

// Rust guideline compliant 2026-07-21

use std::collections::{BTreeMap, HashMap};
use std::sync::{Mutex, PoisonError};

use altcha::{
    Challenge, CreateChallengeOptions, Payload, VerifySolutionOptions, create_challenge,
    verify_solution,
};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use chrono::{DateTime, FixedOffset};
use flakeradar_db::auth::random_secret;
use rand::RngExt as _;
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;

/// PBKDF2 iterations per guess. With [`COUNTERS`] a browser spends a few
/// seconds of one core.
const COST: u32 = 5_000;

/// The answer is drawn below this, and at least a third of it.
const COUNTERS: u32 = 6_000;

/// How long a challenge may be answered, in seconds.
const LIFETIME_SECONDS: i64 = 5 * 60;

/// The longest payload worth decoding; a real one is under 1 KiB.
const PAYLOAD_MAX: usize = 4 * 1024;

/// How many solved challenges are remembered; beyond this, solutions are
/// refused until some expire.
const REMEMBERED_MAX: usize = 10_000;

/// The data key a challenge's expiry is signed under.
///
/// The crate's own `expiresAt` is compared with the system clock, which would
/// take the server's injected clock out of the rule.
const EXPIRES: &str = "expires";

/// Issues challenges and accepts each solution once.
pub struct Captcha {
    secret: String,
    key_secret: String,
    cost: u32,
    counters: u32,
    used: Mutex<HashMap<String, i64>>,
}

impl std::fmt::Debug for Captcha {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Captcha")
    }
}

impl Default for Captcha {
    fn default() -> Self {
        Self::with_work(COST, COUNTERS)
    }
}

impl Captcha {
    /// A captcha asking for `cost` iterations over up to `counters` guesses.
    #[must_use]
    pub fn with_work(cost: u32, counters: u32) -> Self {
        Self {
            secret: random_secret(),
            key_secret: random_secret(),
            cost,
            counters: counters.max(3),
            used: Mutex::default(),
        }
    }

    /// A new signed challenge, or `None` when the parameters are refused.
    ///
    /// # Panics
    ///
    /// Panics when the system generator fails.
    #[must_use]
    pub fn challenge(&self, now: DateTime<FixedOffset>) -> Option<Challenge> {
        let expires = now.timestamp() + LIFETIME_SECONDS;
        create_challenge(CreateChallengeOptions {
            algorithm: "PBKDF2/SHA-256".to_owned(),
            cost: self.cost,
            counter: Some(UnwrapErr(SysRng).random_range(self.counters / 3..self.counters)),
            data: Some(BTreeMap::from([(EXPIRES.to_owned(), expires.into())])),
            hmac_signature_secret: Some(self.secret.clone()),
            hmac_key_signature_secret: Some(self.key_secret.clone()),
            ..CreateChallengeOptions::default()
        })
        .ok()
    }

    /// Whether the widget's `payload` solves a live challenge not used before.
    #[must_use]
    pub fn accept(&self, payload: &str, now: DateTime<FixedOffset>) -> bool {
        if payload.len() > PAYLOAD_MAX {
            return false;
        }
        let Some(payload) = STANDARD
            .decode(payload)
            .ok()
            .and_then(|raw| serde_json::from_slice::<Payload>(&raw).ok())
        else {
            return false;
        };
        let options = VerifySolutionOptions {
            hmac_key_signature_secret: Some(self.key_secret.clone()),
            ..VerifySolutionOptions::new(&payload.challenge, &payload.solution, self.secret.clone())
        };
        if !verify_solution(options).is_ok_and(|result| result.verified) {
            return false;
        }
        let parameters = &payload.challenge.parameters;
        let Some(expires) = parameters
            .data
            .as_ref()
            .and_then(|data| data.get(EXPIRES))
            .and_then(serde_json::Value::as_i64)
        else {
            return false;
        };
        let now = now.timestamp();
        if now >= expires {
            return false;
        }
        let mut used = self.used.lock().unwrap_or_else(PoisonError::into_inner);
        if used.len() >= REMEMBERED_MAX {
            used.retain(|_, until| *until > now);
        }
        // The nonce is signed, so a replay under another spelling of the
        // signature still names the same challenge.
        if used.len() >= REMEMBERED_MAX || used.contains_key(&parameters.nonce) {
            return false;
        }
        let _ = used.insert(parameters.nonce.clone(), expires);
        true
    }
}

#[cfg(test)]
mod tests {
    use altcha::{
        CreateChallengeOptions, Payload, SolveChallengeOptions, create_challenge, solve_challenge,
    };
    use base64::Engine as _;
    use base64::engine::general_purpose::STANDARD;
    use chrono::{DateTime, FixedOffset};

    use super::{Captcha, PAYLOAD_MAX, REMEMBERED_MAX};

    fn now() -> DateTime<FixedOffset> {
        DateTime::parse_from_rfc3339("2026-07-21T12:00:00+00:00").expect("an instant")
    }

    fn solved(captcha: &Captcha) -> Payload {
        let challenge = captcha.challenge(now()).expect("a challenge");
        let solution = solve_challenge(SolveChallengeOptions::new(&challenge))
            .expect("solvable")
            .expect("solved in time");
        Payload {
            challenge,
            solution,
        }
    }

    fn encoded(payload: &Payload) -> String {
        STANDARD.encode(serde_json::to_vec(payload).expect("it serializes"))
    }

    #[test]
    fn an_oversized_or_wrong_solution_is_refused() {
        let captcha = Captcha::with_work(10, 30);
        assert!(!captcha.accept(&"a".repeat(PAYLOAD_MAX + 1), now()));
        let mut wrong = solved(&captcha);
        wrong.solution.derived_key = "00".repeat(32);
        assert!(!captcha.accept(&encoded(&wrong), now()));
    }

    #[test]
    fn a_signed_challenge_without_an_expiry_is_refused() {
        let captcha = Captcha::with_work(10, 30);
        let challenge = create_challenge(CreateChallengeOptions {
            algorithm: "PBKDF2/SHA-256".to_owned(),
            cost: 10,
            counter: Some(12),
            hmac_signature_secret: Some(captcha.secret.clone()),
            hmac_key_signature_secret: Some(captcha.key_secret.clone()),
            ..CreateChallengeOptions::default()
        })
        .expect("a challenge");
        let solution = solve_challenge(SolveChallengeOptions::new(&challenge))
            .expect("solvable")
            .expect("solved in time");
        let payload = Payload {
            challenge,
            solution,
        };
        assert!(!captcha.accept(&encoded(&payload), now()));
    }

    #[test]
    fn a_full_memory_refuses_until_entries_expire() {
        let captcha = Captcha::with_work(10, 30);
        let fill = |until: i64| {
            let mut used = captcha.used.lock().expect("the lock");
            used.clear();
            used.extend((0..REMEMBERED_MAX).map(|n| (n.to_string(), until)));
        };
        fill(now().timestamp() + 60);
        assert!(!captcha.accept(&encoded(&solved(&captcha)), now()));
        fill(now().timestamp() - 1);
        assert!(captcha.accept(&encoded(&solved(&captcha)), now()));
    }

    #[test]
    fn a_solution_is_accepted_once_and_only_while_it_lives() {
        let captcha = Captcha::with_work(10, 30);
        assert!(!captcha.accept("not base64!", now()));

        let payload = encoded(&solved(&captcha));
        assert!(captcha.accept(&payload, now()), "solved and in time");
        assert!(!captcha.accept(&payload, now()), "spent");

        let late = encoded(&solved(&captcha));
        let an_hour_on = now() + chrono::Duration::hours(1);
        assert!(!captcha.accept(&late, an_hour_on), "expired");
    }
}
