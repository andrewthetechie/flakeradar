//! AES-256-GCM sealing shared by 2FA secrets and Tracker credentials.
//!
//! Every value is bound to its row by associated data supplied by the caller.

// Rust guideline compliant 2026-07-21

use aes_gcm::aead::{Aead as _, Payload};
use aes_gcm::{Aes256Gcm, KeyInit as _, Nonce};
use rand::Rng as _;
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;

use crate::totp_key::TotpKey;

/// The nonce length AES-GCM is defined for.
pub const NONCE_BYTES: usize = 12;

/// Seals `plaintext` under `key` with `aad`, answering the nonce and ciphertext.
///
/// Answers `None` when the cipher refuses.
///
/// # Panics
///
/// Panics when the system generator supplies no nonce.
#[must_use]
pub fn seal(key: &TotpKey, aad: &[u8], plaintext: &[u8]) -> Option<(Vec<u8>, Vec<u8>)> {
    let cipher = Aes256Gcm::new(&(*key.bytes()).into());
    let mut nonce = [0_u8; NONCE_BYTES];
    UnwrapErr(SysRng).fill_bytes(&mut nonce);
    let payload = Payload {
        msg: plaintext,
        aad,
    };
    let ciphertext = cipher.encrypt(&Nonce::from(nonce), payload).ok()?;
    Some((nonce.to_vec(), ciphertext))
}

/// Opens a sealed value with `key` when `aad` matches.
#[must_use]
pub fn open(key: &TotpKey, aad: &[u8], nonce: &[u8], ciphertext: &[u8]) -> Option<Vec<u8>> {
    let cipher = Aes256Gcm::new(&(*key.bytes()).into());
    let nonce: [u8; NONCE_BYTES] = nonce.try_into().ok()?;
    let payload = Payload {
        msg: ciphertext,
        aad,
    };
    cipher.decrypt(&Nonce::from(nonce), payload).ok()
}
