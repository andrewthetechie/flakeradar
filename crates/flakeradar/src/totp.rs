//! TOTP codes, sealed secrets, recovery codes and the start-up key check.
//!
//! Codes are SHA-1, six digits, 30 seconds, with one step of tolerance either
//! side. A secret is sealed with AES-256-GCM under a random nonce, bound to its
//! User's id, so a row moved to another User does not open.

// Rust guideline compliant 2026-07-21

use std::fmt::Write as _;

use aes_gcm::aead::{Aead as _, Payload};
use aes_gcm::{Aes256Gcm, KeyInit as _, Nonce};
use flakeradar_db::DbError;
use flakeradar_db::auth::hash_secret;
use flakeradar_db::totp::{self as store, StoredTotp};
use qrcodegen::{QrCode, QrCodeEcc};
use rand::Rng as _;
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use rand::seq::IndexedRandom as _;
use sea_orm::ConnectionTrait;
use totp_rs::{Builder, Secret, Totp};

use crate::totp_key::{TotpKey, TotpKeys};

/// The name an authenticator app files the account under.
const ISSUER: &str = "FlakeRadar";

/// The secret length RFC 4226 recommends.
const SECRET_BYTES: usize = 20;

/// The nonce length AES-GCM is defined for.
const NONCE_BYTES: usize = 12;

/// How many recovery codes one enrollment hands out, as the contract fixes.
const RECOVERY_CODES: usize = 10;

/// The characters of a recovery code: no `0`, `1`, `i`, `l` or `o` to misread.
const RECOVERY_ALPHABET: &[u8] = b"abcdefghjkmnpqrstuvwxyz23456789";

/// The characters in one recovery code, about 79 bits.
const RECOVERY_CHARS: usize = 16;

/// The light margin a QR reader needs, in modules.
const QR_BORDER: i32 = 4;

/// What an operator does when stored secrets cannot be read.
pub const REPAIR_STEPS: &str = "set FLAKERADAR_ENCRYPTION_KEY to the key that sealed them, or set \
    it as FLAKERADAR_ENCRYPTION_KEY_PREVIOUS beside the new key and restart; if the key is lost, reset 2FA for \
    each User (admin page, or `flakeradar admin reset-password <name> --clear-2fa`)";

/// A fresh random secret from the operating system's generator.
///
/// # Panics
///
/// Panics when the system generator fails.
#[must_use]
pub fn new_secret() -> Vec<u8> {
    let mut bytes = vec![0_u8; SECRET_BYTES];
    UnwrapErr(SysRng).fill_bytes(&mut bytes);
    bytes
}

/// The associated data that ties a sealed secret to its User.
fn owner(user_id: i64) -> [u8; 8] {
    user_id.to_be_bytes()
}

/// Seals `secret` for `user_id` under `key`.
///
/// Answers `None` when the cipher refuses, which for a 20-byte secret it does
/// not.
///
/// # Panics
///
/// Panics when the system generator supplies no nonce.
#[must_use]
pub fn seal(key: &TotpKey, user_id: i64, secret: &[u8]) -> Option<StoredTotp> {
    let cipher = Aes256Gcm::new(&(*key.bytes()).into());
    let mut nonce = [0_u8; NONCE_BYTES];
    UnwrapErr(SysRng).fill_bytes(&mut nonce);
    let payload = Payload {
        msg: secret,
        aad: &owner(user_id),
    };
    let ciphertext = cipher.encrypt(&Nonce::from(nonce), payload).ok()?;
    Some(StoredTotp {
        user_id,
        key_id: key.id().to_owned(),
        nonce: nonce.to_vec(),
        ciphertext,
        confirmed: false,
    })
}

/// Opens a sealed secret with whichever configured key sealed it.
///
/// Answers `None` when no configured key has its id or the seal does not verify.
#[must_use]
pub fn open(keys: &TotpKeys, sealed: &StoredTotp) -> Option<Vec<u8>> {
    let key = keys.find(&sealed.key_id)?;
    let cipher = Aes256Gcm::new(&(*key.bytes()).into());
    let nonce: [u8; NONCE_BYTES] = sealed.nonce.as_slice().try_into().ok()?;
    let payload = Payload {
        msg: &sealed.ciphertext,
        aad: &owner(sealed.user_id),
    };
    cipher.decrypt(&Nonce::from(nonce), payload).ok()
}

/// The code generator for `secret`, labelled for `account`.
fn generator(secret: &[u8], account: &str) -> Option<Totp> {
    Builder::new()
        .with_secret(secret.to_vec())
        // A colon separates issuer from account in an otpauth URI.
        .with_account_name(account.replace(':', " "))
        .with_issuer(Some(ISSUER))
        .build()
        .ok()
}

/// The time step `code` belongs to at `unix_seconds`, when it is valid.
///
/// The caller still has to claim the step, which is what makes a code work once.
#[must_use]
pub fn matching_step(secret: &[u8], code: &str, unix_seconds: i64) -> Option<i64> {
    let time = u64::try_from(unix_seconds).ok()?;
    let step = generator(secret, ISSUER)?.check(code.trim(), time)?;
    i64::try_from(step).ok()
}

/// What an authenticator app needs to add the account.
pub struct Enrollment {
    /// The secret in base32, for typing by hand.
    pub secret: String,
    /// The `otpauth://` URI.
    pub uri: String,
    /// The URI as a self-contained SVG QR code.
    pub qr_svg: String,
}

impl std::fmt::Debug for Enrollment {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Enrollment(..)")
    }
}

/// Describes `secret` for `account`.
#[must_use]
pub fn enrollment(secret: &[u8], account: &str) -> Option<Enrollment> {
    let uri = generator(secret, account)?.to_url().ok()?;
    let qr_svg = qr_svg(&uri)?;
    Some(Enrollment {
        secret: Secret::from(secret.to_vec()).to_base32(),
        uri,
        qr_svg,
    })
}

/// Draws `text` as a QR code in SVG, dark on white whatever the page's theme.
fn qr_svg(text: &str) -> Option<String> {
    let code = QrCode::encode_text(text, QrCodeEcc::Medium).ok()?;
    let side = code.size() + QR_BORDER * 2;
    let mut path = String::new();
    for y in 0..code.size() {
        for x in 0..code.size() {
            if code.get_module(x, y) {
                let _ = write!(path, "M{},{}h1v1h-1z", x + QR_BORDER, y + QR_BORDER);
            }
        }
    }
    Some(format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 {side} {side}\" \
         shape-rendering=\"crispEdges\"><rect width=\"100%\" height=\"100%\" fill=\"#fff\"/>\
         <path d=\"{path}\" fill=\"#000\"/></svg>"
    ))
}

/// Ten fresh recovery codes, grouped in fours for reading.
///
/// # Panics
///
/// Panics when the system generator fails.
#[must_use]
pub fn recovery_codes() -> Vec<String> {
    std::iter::repeat_with(|| {
        let mut code = String::new();
        for position in 0..RECOVERY_CHARS {
            if position > 0 && position % 4 == 0 {
                code.push('-');
            }
            code.extend(
                RECOVERY_ALPHABET
                    .choose(&mut UnwrapErr(SysRng))
                    .copied()
                    .map(char::from),
            );
        }
        code
    })
    .take(RECOVERY_CODES)
    .collect()
}

/// The stored hash of a recovery code, ignoring case, spaces and dashes.
#[must_use]
pub fn recovery_hash(code: &str) -> String {
    let normal: String = code
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '-')
        .flat_map(char::to_lowercase)
        .collect();
    hash_secret(&normal)
}

/// How many Users have 2FA on with a secret no configured key opens.
///
/// # Errors
///
/// Returns the database error.
pub async fn unreadable(db: &impl ConnectionTrait, keys: &TotpKeys) -> Result<u64, DbError> {
    let mut count = 0;
    for sealed in store::all(db).await? {
        if sealed.confirmed && open(keys, &sealed).is_none() {
            count += 1;
        }
    }
    Ok(count)
}

/// Seals every secret of the previous key again and reports unreadable ones.
///
/// Start-up runs this once. An unreadable secret never stops the server.
///
/// # Errors
///
/// Returns the database error.
pub async fn prepare(db: &impl ConnectionTrait, keys: &TotpKeys) -> Result<(), DbError> {
    if let Some(current) = &keys.current {
        for sealed in store::all(db).await? {
            if sealed.key_id == current.id() {
                continue;
            }
            let resealed =
                open(keys, &sealed).and_then(|secret| seal(current, sealed.user_id, &secret));
            if let Some(resealed) = resealed {
                store::reseal(db, &resealed, &sealed.key_id).await?;
            }
        }
    }
    let affected = unreadable(db, keys).await?;
    if affected > 0 {
        tracing::error!(
            name: "totp.secrets_unreadable",
            affected,
            repair = REPAIR_STEPS,
            "stored 2FA secrets cannot be read; those Users can sign in with recovery codes only",
        );
    }
    Ok(())
}
