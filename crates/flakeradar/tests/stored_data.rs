//! What an install already holds stays readable: password hashes, sealed TOTP
//! secrets, the encryption key and the issued secrets.
//!
//! Every fixture was written by the code on `main` at `afe2260`, with argon2
//! 0.5, base64 0.22 and rand 0.8, from dummy values. A fixture is never
//! regenerated: one that stops passing means an upgrade lost stored data.

// Rust guideline compliant 2026-07-21

#![expect(
    clippy::expect_used,
    reason = "a fixture that cannot be read has failed the test"
)]

use std::collections::BTreeSet;

use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE_NO_PAD};
use base64::{DecodeError, Engine as _};
use flakeradar::totp::{new_secret, open, recovery_codes, seal};
use flakeradar::totp_key::{TotpKey, TotpKeys};
use flakeradar_db::auth::{
    AuthError, TOKEN_PREFIX, generate_token_secret, hash_password, hash_secret, random_secret,
    verify_password,
};
use flakeradar_db::totp::StoredTotp;

/// Each dummy password with the PHC string argon2 0.5 made of it.
const PASSWORD_HASHES: [(&str, &str); 2] = [
    (
        "correct horse battery staple",
        "$argon2id$v=19$m=19456,t=2,p=1$ismuWf5DetKBOkRNlbnrkA$\
         c2csHuVRk77/FDVCL8aomIgrGT/ZwTqTaL5fzKtwjts",
    ),
    (
        "pässwörd-ünïcode-🔑-dummy",
        "$argon2id$v=19$m=19456,t=2,p=1$2fxUA+1cTA2nLqy37XLXDw$\
         gD+d9/OI6kPMLwcBI4bT3OFGR2OtrMpW0xe4gZci3KA",
    ),
];

/// The algorithm, version and parameters every stored hash carries.
const HASH_PREFIX: &str = "$argon2id$v=19$m=19456,t=2,p=1$";

/// An API token secret and the digest stored for it.
const TOKEN: (&str, &str) = (
    "flkr_8jpxHIu5GvD1Y1TJ-SYkzzs0zn7tbnQbLMjO-PovJEg",
    "e13a75b1115cb01ff5b35e7d6c681f79080f8aa499e17d9bda9f51c52b7719fa",
);

/// A session, ticket or OAuth secret and the digest stored for it.
const SECRET: (&str, &str) = (
    "G_4LjbZDXF2-AYsO7OngLYLdwbMkiYBMRx9Ug5uzEwQ",
    "c4534686a015b1ae87a688e2c6d3e358d90baa0ff3ec18d36d2b1ada4e74bcf3",
);

/// The bytes 0 to 31 as `openssl rand -base64 32` would spell them.
const KEY_TEXT: &str = "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8=";

/// The id stored beside what that key sealed.
const KEY_ID: &str = "630dcd2966c43366";

/// The TOTP secret sealed in [`sealed_on_main`].
const TOTP_SECRET: &[u8] = b"dummy-totp-secret-20";

/// The row `main` stored when it sealed [`TOTP_SECRET`] for User 42.
fn sealed_on_main() -> StoredTotp {
    StoredTotp {
        user_id: 42,
        key_id: KEY_ID.to_owned(),
        nonce: vec![
            0xb0, 0xa0, 0x99, 0x38, 0x30, 0x56, 0x6f, 0xf2, 0x99, 0x87, 0xe5, 0x16,
        ],
        ciphertext: vec![
            0xf1, 0x51, 0xbe, 0xc1, 0x29, 0xdd, 0x86, 0xc9, 0xb1, 0x2d, 0x4f, 0x67, 0xef, 0x68,
            0xe0, 0x29, 0xe5, 0xb2, 0x50, 0x2b, 0x03, 0xc5, 0xc9, 0x41, 0x2b, 0x96, 0xd9, 0x3d,
            0x24, 0xd3, 0x32, 0xe6, 0x2f, 0x47, 0x0f, 0x10,
        ],
        confirmed: true,
    }
}

fn keys() -> TotpKeys {
    TotpKeys {
        current: TotpKey::from_base64(KEY_TEXT),
        previous: None,
    }
}

#[test]
fn a_password_hashed_on_main_still_verifies_and_a_wrong_one_does_not() {
    for (password, stored) in PASSWORD_HASHES {
        assert!(
            verify_password(password, stored).expect("readable"),
            "{password}"
        );
        let wrong = format!("{password}!");
        assert!(
            !verify_password(&wrong, stored).expect("readable"),
            "{password}"
        );
    }
}

#[test]
fn a_new_password_hash_has_the_shape_main_wrote() {
    let password = PASSWORD_HASHES[0].0;
    let salts: BTreeSet<String> = std::iter::repeat_with(|| {
        let hash = hash_password(password).expect("hashed");
        let rest = hash.strip_prefix(HASH_PREFIX).expect("same parameters");
        let (salt, output) = rest.split_once('$').expect("a salt and an output");
        assert_eq!(STANDARD_NO_PAD.decode(salt).expect("base64").len(), 16);
        assert_eq!(STANDARD_NO_PAD.decode(output).expect("base64").len(), 32);
        assert!(verify_password(password, &hash).expect("readable"));
        salt.to_owned()
    })
    .take(2)
    .collect();
    assert_eq!(salts.len(), 2, "each hash draws its own salt");
}

#[test]
fn a_stored_value_that_is_no_hash_is_an_error_and_a_cut_one_never_verifies() {
    let (password, stored) = PASSWORD_HASHES[0];
    assert!(matches!(
        verify_password(password, "not a hash"),
        Err(AuthError::Invalid(_))
    ));
    let (without_output, _) = stored.rsplit_once('$').expect("an output");
    assert!(!verify_password(password, without_output).unwrap_or(false));
}

#[test]
fn a_secret_issued_on_main_keeps_its_digest_and_a_new_one_its_encoding() {
    for (secret, digest) in [TOKEN, SECRET] {
        assert_eq!(hash_secret(secret), digest);
    }
    let token = generate_token_secret();
    let bare = token.strip_prefix(TOKEN_PREFIX).expect("the prefix");
    for secret in [bare.to_owned(), random_secret()] {
        assert_eq!(secret.len(), SECRET.0.len());
        assert_eq!(
            URL_SAFE_NO_PAD.decode(&secret).expect("base64url").len(),
            32
        );
    }
    assert_ne!(random_secret(), random_secret());
}

#[test]
fn the_secret_alphabet_is_decoded_as_strictly_as_before() {
    let secret = SECRET.0;
    assert_eq!(URL_SAFE_NO_PAD.decode(secret).expect("canonical").len(), 32);
    // Padding, a last symbol with bits past the 32nd byte, and the other alphabet.
    let trailing = format!("{}R", secret.strip_suffix('Q').expect("ends in Q"));
    assert!(matches!(
        URL_SAFE_NO_PAD.decode(format!("{secret}=")),
        Err(DecodeError::InvalidPadding)
    ));
    assert!(matches!(
        URL_SAFE_NO_PAD.decode(trailing),
        Err(DecodeError::InvalidLastSymbol { .. })
    ));
    assert!(matches!(
        URL_SAFE_NO_PAD.decode(secret.replace('-', "+")),
        Err(DecodeError::InvalidByte(..))
    ));
}

#[test]
fn the_encryption_key_is_read_as_strictly_as_before() {
    let key = TotpKey::from_base64(&format!(" {KEY_TEXT}\n")).expect("surrounding space");
    assert_eq!(key.id(), KEY_ID);
    let unpadded = KEY_TEXT.trim_end_matches('=');
    for refused in [
        unpadded.to_owned(),
        format!("{KEY_TEXT}="),
        // The last symbol carries bits past the 32nd byte.
        KEY_TEXT.replace("Hh8=", "Hh9="),
        KEY_TEXT.replacen('A', "-", 1),
        KEY_TEXT.replacen("AAEC", "AAEC ", 1),
        STANDARD.encode([0_u8; 31]),
        STANDARD.encode([0_u8; 33]),
    ] {
        assert!(TotpKey::from_base64(&refused).is_none(), "{refused:?}");
    }
}

#[test]
fn a_totp_secret_sealed_on_main_opens_again_and_only_for_its_user() {
    let sealed = sealed_on_main();
    assert_eq!(open(&keys(), &sealed).as_deref(), Some(TOTP_SECRET));
    let moved = StoredTotp {
        user_id: 43,
        ..sealed
    };
    assert_eq!(open(&keys(), &moved), None);
}

#[test]
fn each_seal_draws_its_own_nonce_and_opens() {
    let keys = keys();
    let key = keys.current.as_ref().expect("a key");
    let secret = new_secret();
    assert_eq!(secret.len(), 20);
    assert_ne!(secret, new_secret());
    let first = seal(key, 42, &secret).expect("sealed");
    let second = seal(key, 42, &secret).expect("sealed");
    assert_eq!(first.nonce.len(), 12);
    assert_ne!(first.nonce, second.nonce);
    assert_eq!(open(&keys, &first), Some(secret));
}

#[test]
fn recovery_codes_keep_their_shape() {
    let codes = recovery_codes();
    assert_eq!(codes.iter().collect::<BTreeSet<_>>().len(), 10);
    for code in codes {
        let groups: Vec<&str> = code.split('-').collect();
        assert_eq!(groups.len(), 4, "{code}");
        for group in groups {
            assert_eq!(group.len(), 4, "{code}");
            assert!(
                group
                    .chars()
                    .all(|c| "abcdefghjkmnpqrstuvwxyz23456789".contains(c)),
                "{code}"
            );
        }
    }
}
