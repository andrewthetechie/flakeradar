//! What the sign-in routes share across requests.

// Rust guideline compliant 2026-07-21

use crate::captcha::Captcha;
use crate::login_guard::LoginGuard;
use crate::password::Passwords;

/// The hashing limit, attempt limits and captcha of one process.
#[derive(Debug, Default)]
pub struct SignInServices {
    /// Argon2 with its concurrency limit.
    pub passwords: Passwords,
    /// Attempt limits and failure counts.
    pub guard: LoginGuard,
    /// The proof-of-work challenges.
    pub captcha: Captcha,
}
