//! Loads Tracker rows and builds their clients for one batch.

// Rust guideline compliant 2026-07-21

use std::sync::Arc;

use flakeradar_db::DbError;
use flakeradar_db::trackers::{self, SealedCredential, TrackerRow};
use sea_orm::ConnectionTrait;

use crate::totp_key::TotpKeys;
use crate::trackers::Tracker;
use crate::trackers::credential::open;
use crate::trackers::github::GithubTracker;
use crate::trackers::gitlab::GitLabTracker;
use crate::trackers::http::Http;

/// Why a Tracker has no client.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrackerState {
    /// A usable client is ready.
    Ready,
    /// The Tracker has no stored credential.
    NoCredential,
    /// The stored credential cannot be decrypted.
    UnreadableCredential,
    /// This version has no adapter for the Tracker's kind.
    UnsupportedKind,
    /// The Tracker is disabled, so no client is built for it.
    Disabled,
}

/// One Tracker row and its client, when ready.
#[derive(Clone)]
pub struct LoadedTracker {
    /// The Tracker row.
    pub tracker: TrackerRow,
    /// The adapter, when the Tracker is ready.
    pub client: Option<Arc<dyn Tracker>>,
    /// Why the Tracker is not ready.
    pub state: TrackerState,
}

impl std::fmt::Debug for LoadedTracker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LoadedTracker")
            .field("tracker", &self.tracker.id)
            .field("state", &self.state)
            .finish_non_exhaustive()
    }
}

impl LoadedTracker {
    /// The client, when the Tracker is ready.
    #[must_use]
    pub fn ready(&self) -> Option<&dyn Tracker> {
        self.client.as_deref()
    }
}

/// Builds one loaded Tracker from its row and credential.
#[must_use]
pub fn build(
    row: TrackerRow,
    credential: Option<SealedCredential>,
    keys: &TotpKeys,
    http: &Http,
) -> LoadedTracker {
    if !row.enabled {
        return LoadedTracker {
            tracker: row,
            client: None,
            state: TrackerState::Disabled,
        };
    }
    let state = match row.kind {
        flakeradar_core::tracker::TrackerKind::GitHub => match credential {
            None => TrackerState::NoCredential,
            Some(sealed) => match open(keys, row.id, &sealed) {
                Some(token) => {
                    let token_secret = token.to_secret();
                    if token_secret.expose().is_empty() {
                        TrackerState::NoCredential
                    } else {
                        match GithubTracker::new(row.clone(), token_secret, http.clone()) {
                            Ok(client) => {
                                return LoadedTracker {
                                    tracker: row,
                                    client: Some(Arc::new(client)),
                                    state: TrackerState::Ready,
                                };
                            }
                            Err(_) => TrackerState::UnreadableCredential,
                        }
                    }
                }
                None => TrackerState::UnreadableCredential,
            },
        },
        flakeradar_core::tracker::TrackerKind::GitLab => match credential {
            None => TrackerState::NoCredential,
            Some(sealed) => match open(keys, row.id, &sealed) {
                Some(token) => {
                    let token_secret = token.to_secret();
                    if token_secret.expose().is_empty() {
                        TrackerState::NoCredential
                    } else {
                        match GitLabTracker::new(row.clone(), token_secret, http.clone()) {
                            Ok(client) => {
                                return LoadedTracker {
                                    tracker: row,
                                    client: Some(Arc::new(client)),
                                    state: TrackerState::Ready,
                                };
                            }
                            Err(_) => TrackerState::UnreadableCredential,
                        }
                    }
                }
                None => TrackerState::UnreadableCredential,
            },
        },
        _ => TrackerState::UnsupportedKind,
    };
    LoadedTracker {
        tracker: row,
        client: None,
        state,
    }
}

/// Loads every Tracker and builds the ready clients once.
///
/// # Errors
///
/// Returns [`DbError`] when the Tracker rows cannot be read.
pub async fn load(
    db: &impl ConnectionTrait,
    keys: &TotpKeys,
    http: &Http,
) -> Result<Vec<LoadedTracker>, DbError> {
    let rows = trackers::list_trackers_with_credentials(db).await?;
    Ok(rows
        .into_iter()
        .map(|(row, credential)| build(row, credential, keys, http))
        .collect())
}

/// Loads one Tracker by id.
///
/// # Errors
///
/// Returns [`DbError`] when the Tracker row or credential cannot be read.
pub async fn load_one(
    db: &impl ConnectionTrait,
    keys: &TotpKeys,
    http: &Http,
    id: i32,
) -> Result<Option<LoadedTracker>, DbError> {
    let Some(row) = trackers::tracker_row(db, id).await? else {
        return Ok(None);
    };
    let credential = trackers::tracker_credential(db, id).await?;
    Ok(Some(build(row, credential, keys, http)))
}
