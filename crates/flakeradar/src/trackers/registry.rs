//! Loads Tracker rows and builds their clients for one batch.

// Rust guideline compliant 2026-07-21

use std::sync::Arc;

use flakeradar_db::DbError;
use flakeradar_db::trackers::{self, SealedCredential, TrackerRow};
use sea_orm::ConnectionTrait;

use crate::settings::Secret;
use crate::totp_key::TotpKeys;
use crate::trackers::Tracker;
use crate::trackers::credential::open;
use crate::trackers::forgejo::ForgejoTracker;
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
        flakeradar_core::tracker::TrackerKind::GitHub => {
            match build_client(&row, credential, keys, |row, token| {
                GithubTracker::new(row, token, http.clone())
                    .map(|client| Arc::new(client) as Arc<dyn Tracker>)
            }) {
                Ok(client) => {
                    return LoadedTracker {
                        tracker: row,
                        client: Some(client),
                        state: TrackerState::Ready,
                    };
                }
                Err(state) => state,
            }
        }
        flakeradar_core::tracker::TrackerKind::GitLab => {
            match build_client(&row, credential, keys, |row, token| {
                GitLabTracker::new(row, token, http.clone())
                    .map(|client| Arc::new(client) as Arc<dyn Tracker>)
            }) {
                Ok(client) => {
                    return LoadedTracker {
                        tracker: row,
                        client: Some(client),
                        state: TrackerState::Ready,
                    };
                }
                Err(state) => state,
            }
        }
        flakeradar_core::tracker::TrackerKind::Forgejo => {
            match build_client(&row, credential, keys, |row, token| {
                ForgejoTracker::new(row, token, http.clone())
                    .map(|client| Arc::new(client) as Arc<dyn Tracker>)
            }) {
                Ok(client) => {
                    return LoadedTracker {
                        tracker: row,
                        client: Some(client),
                        state: TrackerState::Ready,
                    };
                }
                Err(state) => state,
            }
        }
        flakeradar_core::tracker::TrackerKind::Plugin => TrackerState::UnsupportedKind,
    };
    LoadedTracker {
        tracker: row,
        client: None,
        state,
    }
}

/// Opens one stored credential and builds its client with `make`.
fn build_client(
    row: &TrackerRow,
    credential: Option<SealedCredential>,
    keys: &TotpKeys,
    make: impl FnOnce(TrackerRow, Secret) -> anyhow::Result<Arc<dyn Tracker>>,
) -> Result<Arc<dyn Tracker>, TrackerState> {
    let Some(sealed) = credential else {
        return Err(TrackerState::NoCredential);
    };
    let Some(token) = open(keys, row.id, &sealed) else {
        return Err(TrackerState::UnreadableCredential);
    };
    let token = token.to_secret();
    if token.expose().is_empty() {
        return Err(TrackerState::NoCredential);
    }
    make(row.clone(), token).map_err(|_error| TrackerState::UnreadableCredential)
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
