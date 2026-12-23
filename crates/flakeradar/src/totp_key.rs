//! The encryption keys, read from the environment or a file.
//!
//! They seal TOTP secrets and Tracker credentials. `FLAKERADAR_ENCRYPTION_KEY`
//! seals new secrets. `FLAKERADAR_ENCRYPTION_KEY_PREVIOUS` is the key a rotation
//! moves away from.
//! Each also has a `_FILE` form.

// Rust guideline compliant 2026-07-21

use std::collections::BTreeMap;
use std::fmt::{self, Write as _};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use sha2::{Digest as _, Sha256};

/// The bytes an AES-256 key holds.
const KEY_BYTES: usize = 32;

/// Why an encryption key setting cannot be used. No variant carries key material.
#[derive(Debug, thiserror::Error)]
pub enum TotpKeyError {
    /// A variable and its `_FILE` form are both set.
    #[error("set {variable} or {variable}_FILE, not both")]
    Both {
        /// The variable without the suffix.
        variable: &'static str,
    },
    /// The key file cannot be read.
    #[error("reading the file {variable}_FILE names: {source}")]
    File {
        /// The variable without the suffix.
        variable: &'static str,
        /// Why the read failed.
        source: std::io::Error,
    },
    /// The value is not 32 bytes of base64.
    #[error("{variable} must be 32 bytes in base64, for example from `openssl rand -base64 32`")]
    Malformed {
        /// The variable without the suffix.
        variable: &'static str,
    },
}

/// One AES-256 key and the short id stored beside what it sealed.
#[derive(Clone, PartialEq, Eq)]
pub struct TotpKey {
    id: String,
    bytes: [u8; KEY_BYTES],
}

impl TotpKey {
    /// Reads a key from its base64 spelling; surrounding whitespace is ignored.
    ///
    /// Answers `None` unless the text is exactly 32 bytes of base64.
    #[must_use]
    pub fn from_base64(text: &str) -> Option<Self> {
        let decoded = STANDARD.decode(text.trim()).ok()?;
        let bytes: [u8; KEY_BYTES] = decoded.try_into().ok()?;
        let id = Sha256::digest(bytes)
            .iter()
            .take(8)
            .fold(String::new(), |mut id, byte| {
                let _ = write!(id, "{byte:02x}");
                id
            });
        Some(Self { id, bytes })
    }

    /// The id that says which key sealed a secret. It reveals nothing of the key.
    #[must_use]
    pub fn id(&self) -> &str {
        &self.id
    }

    /// The raw key.
    pub(crate) fn bytes(&self) -> &[u8; KEY_BYTES] {
        &self.bytes
    }
}

impl fmt::Debug for TotpKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TotpKey")
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

/// The configured keys.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TotpKeys {
    /// The key that seals secrets now. Without it, 2FA is not offered.
    pub current: Option<TotpKey>,
    /// The key a rotation moves away from.
    pub previous: Option<TotpKey>,
}

impl TotpKeys {
    /// Reads both keys from the `FLAKERADAR_*` variables.
    ///
    /// # Errors
    ///
    /// Returns [`TotpKeyError`] for a variable set twice, an unreadable file or
    /// a value that is not a key.
    pub fn from_map(values: &BTreeMap<String, String>) -> Result<Self, TotpKeyError> {
        Ok(Self {
            current: read(values, "FLAKERADAR_ENCRYPTION_KEY")?,
            previous: read(values, "FLAKERADAR_ENCRYPTION_KEY_PREVIOUS")?,
        })
    }

    /// The configured key with `id`.
    #[must_use]
    pub fn find(&self, id: &str) -> Option<&TotpKey> {
        [&self.current, &self.previous]
            .into_iter()
            .flatten()
            .find(|key| key.id == id)
    }
}

/// Reads one key from `variable` or the file `variable_FILE` names.
///
/// An empty value counts as unset.
fn read(
    values: &BTreeMap<String, String>,
    variable: &'static str,
) -> Result<Option<TotpKey>, TotpKeyError> {
    let set = |name: &str| values.get(name).filter(|value| !value.is_empty());
    let text = match (set(variable), set(&format!("{variable}_FILE"))) {
        (Some(_), Some(_)) => return Err(TotpKeyError::Both { variable }),
        (Some(value), None) => value.clone(),
        (None, Some(path)) => std::fs::read_to_string(path)
            .map_err(|source| TotpKeyError::File { variable, source })?,
        (None, None) => return Ok(None),
    };
    TotpKey::from_base64(&text)
        .map(Some)
        .ok_or(TotpKeyError::Malformed { variable })
}
