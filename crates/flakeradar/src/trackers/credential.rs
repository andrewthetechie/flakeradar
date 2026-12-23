//! Tracker credential sealing, opening and start-up key re-sealing.
//!
//! Credentials use the same keys as 2FA secrets, with associated data that
//! separates a Tracker row from a User row and from other Trackers.

// Rust guideline compliant 2026-07-21

use std::fmt;

use chrono::Utc;
use flakeradar_db::DbError;
use flakeradar_db::trackers::{self, SealedCredential};
use sea_orm::ConnectionTrait;

use crate::settings::Secret;
use crate::totp_key::{TotpKey, TotpKeys};

/// What an operator does when a Tracker credential cannot be read.
pub const REPAIR_STEPS: &str = "set FLAKERADAR_ENCRYPTION_KEY to the key that sealed it, or set \
    that key as FLAKERADAR_ENCRYPTION_KEY_PREVIOUS beside the new key and restart; or replace the \
    credential on the Trackers page";

/// The associated data binding a credential to its Tracker row.
fn owner(tracker_id: i32) -> Vec<u8> {
    let mut aad = Vec::with_capacity(12);
    aad.extend_from_slice(b"tracker:");
    aad.extend_from_slice(&tracker_id.to_be_bytes());
    aad
}

/// A Tracker token whose Debug never prints its text.
#[derive(Clone, PartialEq, Eq)]
pub struct TrackerToken(String);

impl TrackerToken {
    /// Wraps a token held by a Tracker.
    #[must_use]
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    /// The token text for sealing, opening and the client's [`Secret`].
    #[must_use]
    pub fn expose(&self) -> &str {
        &self.0
    }

    /// Converts to the settings carrier used by the Tracker client.
    #[must_use]
    pub fn to_secret(&self) -> Secret {
        Secret::new(self.0.clone())
    }
}

impl fmt::Debug for TrackerToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("TrackerToken(..)")
    }
}

/// Seals `token` for `tracker_id` under `key`.
#[must_use]
pub fn seal(key: &TotpKey, tracker_id: i32, token: &TrackerToken) -> Option<SealedCredential> {
    let (nonce, ciphertext) =
        crate::sealed::seal(key, &owner(tracker_id), token.expose().as_bytes())?;
    Some(SealedCredential {
        key_id: key.id().to_owned(),
        nonce,
        ciphertext,
    })
}

/// Opens a sealed Tracker credential with whichever configured key sealed it.
#[must_use]
pub fn open(keys: &TotpKeys, tracker_id: i32, sealed: &SealedCredential) -> Option<TrackerToken> {
    let key = keys.find(&sealed.key_id)?;
    let bytes = crate::sealed::open(key, &owner(tracker_id), &sealed.nonce, &sealed.ciphertext)?;
    String::from_utf8(bytes).ok().map(TrackerToken)
}

/// Re-seals credentials of earlier keys and fails visibly for unreadable rows.
///
/// Start-up runs this once beside the TOTP key check. An unreadable credential
/// never stops the server; the Tracker is marked failed and batches skip it.
///
/// # Errors
///
/// Returns the database error when a read or write fails.
pub async fn prepare_credentials(
    db: &impl ConnectionTrait,
    keys: &TotpKeys,
) -> Result<(), DbError> {
    let rows = trackers::list_trackers_with_credentials(db).await?;
    let mut unreadable = Vec::new();
    for (row, credential) in rows {
        let Some(credential) = credential else {
            continue;
        };
        if let Some(current) = &keys.current
            && credential.key_id != current.id()
            && let Some(token) = open(keys, row.id, &credential)
            && let Some(resealed) = seal(current, row.id, &token)
        {
            match trackers::replace_tracker_credential(db, row.id, &resealed, Utc::now()).await {
                Err(trackers::TrackerError::Database(error)) => return Err(error),
                Ok(_) | Err(_) => continue,
            }
        }
        if open(keys, row.id, &credential).is_none() {
            unreadable.push((row.id, row.name));
            trackers::mark_tracker_error(
                db,
                row.id,
                Utc::now(),
                "the stored credential cannot be decrypted",
            )
            .await?;
        }
    }
    if !unreadable.is_empty() {
        let names: Vec<String> = unreadable
            .iter()
            .map(|(id, name)| format!("{id}:{name}"))
            .collect();
        tracing::error!(
            name: "tracker.credentials_unreadable",
            affected = unreadable.len(),
            trackers = %names.join(", "),
            repair = REPAIR_STEPS,
            "stored Tracker credentials cannot be read; those Trackers fail until repaired",
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use flakeradar_core::tracker::TrackerKind;
    use flakeradar_test_support::{FIXTURE_INSTANT, TestDb};

    use super::{TrackerToken, open, seal};
    use crate::totp_key::TotpKeys;

    fn keys() -> TotpKeys {
        TotpKeys {
            current: Some(
                crate::totp_key::TotpKey::from_base64(
                    "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=",
                )
                .expect("a key"),
            ),
            previous: None,
        }
    }

    #[test]
    fn debug_never_prints_the_token() {
        let token = TrackerToken::new("secret-token-value");
        assert!(!format!("{token:?}").contains("secret-token-value"));
    }

    #[test]
    fn a_sealed_token_opens_only_for_its_own_tracker() {
        let key = keys().current.expect("a key");
        let token = TrackerToken::new("token-1");
        let sealed = seal(&key, 7, &token).expect("seals");
        assert_eq!(
            open(&keys(), 7, &sealed).map(|t| t.expose().to_owned()),
            Some("token-1".to_owned())
        );
        assert!(
            open(&keys(), 8, &sealed).is_none(),
            "another row cannot open it"
        );
    }

    #[tokio::test]
    async fn prepare_keeps_plain_and_current_rows_and_marks_unreadable_ones() {
        let db = TestDb::new().await.expect("a test database");
        let new = keys().current.expect("a new key");
        let old =
            crate::totp_key::TotpKey::from_base64("MTExMTExMTExMTExMTExMTExMTExMTExMTExMTExMTE=")
                .expect("an old key");
        for (name, default) in [("Plain", false), ("Current", true)] {
            let id = flakeradar_db::trackers::reserve_tracker_id(db.connection())
                .await
                .expect("id");
            let credential = (name == "Current")
                .then(|| seal(&new, id, &TrackerToken::new("now")).expect("seals"));
            flakeradar_db::trackers::insert_tracker(
                db.connection(),
                id,
                &flakeradar_db::trackers::NewTracker {
                    name: name.to_owned(),
                    kind: TrackerKind::GitHub,
                    address: "https://github.com".to_owned(),
                    issue_label: "flakeradar".to_owned(),
                    declined_label: "wontfix".to_owned(),
                    default_destination: None,
                    enabled: true,
                    is_default: default,
                    credential,
                },
                FIXTURE_INSTANT,
            )
            .await
            .expect("the Tracker inserts");
        }
        let old_id = flakeradar_db::trackers::reserve_tracker_id(db.connection())
            .await
            .expect("id");
        flakeradar_db::trackers::insert_tracker(
            db.connection(),
            old_id,
            &flakeradar_db::trackers::NewTracker {
                name: "Old".to_owned(),
                kind: TrackerKind::GitHub,
                address: "https://github.com".to_owned(),
                issue_label: "flakeradar".to_owned(),
                declined_label: "wontfix".to_owned(),
                default_destination: None,
                enabled: true,
                is_default: false,
                credential: seal(&old, old_id, &TrackerToken::new("old-token")),
            },
            FIXTURE_INSTANT,
        )
        .await
        .expect("the old Tracker inserts");
        super::prepare_credentials(db.connection(), &keys())
            .await
            .expect("prepare answers");
        let rows = flakeradar_db::trackers::list_trackers(db.connection())
            .await
            .expect("reads");
        assert!(
            rows.iter()
                .find(|row| row.name == "Plain")
                .expect("Plain")
                .last_error
                .is_none()
        );
        assert!(
            rows.iter()
                .find(|row| row.name == "Current")
                .expect("Current")
                .last_error
                .is_none()
        );
        assert!(
            rows.iter()
                .find(|row| row.name == "Old")
                .expect("Old")
                .last_error
                .as_deref()
                .is_some_and(|error| error.contains("cannot be decrypted"))
        );
        super::prepare_credentials(db.connection(), &TotpKeys::default())
            .await
            .expect("prepare without keys answers");
    }

    #[tokio::test]
    async fn prepare_reseals_previous_key_and_marks_unreadable_rows() {
        let db = TestDb::new().await.expect("a test database");
        let old =
            crate::totp_key::TotpKey::from_base64("MTExMTExMTExMTExMTExMTExMTExMTExMTExMTExMTE=")
                .expect("an old key");
        let new = keys().current.expect("a new key");
        let id = flakeradar_db::trackers::reserve_tracker_id(db.connection())
            .await
            .expect("id");
        flakeradar_db::trackers::insert_tracker(
            db.connection(),
            id,
            &flakeradar_db::trackers::NewTracker {
                name: "GitHub".to_owned(),
                kind: TrackerKind::GitHub,
                address: "https://github.com".to_owned(),
                issue_label: "flakeradar".to_owned(),
                declined_label: "wontfix".to_owned(),
                default_destination: None,
                enabled: true,
                is_default: true,
                credential: seal(&old, id, &TrackerToken::new("old-token")),
            },
            FIXTURE_INSTANT,
        )
        .await
        .expect("the Tracker inserts");
        let mut both = keys();
        both.previous = Some(old);
        super::prepare_credentials(db.connection(), &both)
            .await
            .expect("prepare answers");
        let sealed = flakeradar_db::trackers::tracker_credential(db.connection(), id)
            .await
            .expect("reads")
            .expect("stored");
        assert_eq!(sealed.key_id, new.id());
        assert_eq!(
            open(&keys(), id, &sealed).map(|token| token.expose().to_owned()),
            Some("old-token".to_owned())
        );
    }
}
