//! Admin routes for Tracker rows, credentials and connection tests.

// Rust guideline compliant 2026-07-21

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::{get, post, put};
use chrono::Utc;
use flakeradar_core::auth::AuditOutcome;
use flakeradar_core::dto::{
    LocSegment, TrackerCreateIn, TrackerCredentialIn, TrackerCredentialState, TrackerListOut,
    TrackerOut, TrackerPatchIn, TrackerTestOut, ValidationIssue,
};
use flakeradar_core::identity::has_dot_part;
use flakeradar_core::tracker::TrackerKind;
use flakeradar_db::audit::{self, AuditRecord};
use flakeradar_db::trackers::{
    self, NewTracker, SealedCredential, TrackerCounts, TrackerError, TrackerPatch, TrackerRow,
};
use sea_orm::TransactionTrait as _;
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::app::AppState;
use crate::caller::Auth;
use crate::error::{ApiError, RouteError, RouteResult};
use crate::extract::{ApiJson, ApiPath, ApiQuery, FromJsonObject, SecretJson, Validate};
use crate::totp_key::TotpKeys;
use crate::trackers::credential::{self, TrackerToken};
use crate::trackers::http::validate_address;
use crate::trackers::registry::{self, TrackerState};

const NAME_MAX: usize = 100;
const LABEL_MAX: usize = 100;
const DESTINATION_MAX: usize = 255;
const CREDENTIAL_MAX: usize = 4096;

/// The admin Tracker routes.
pub fn router() -> axum::Router<AppState> {
    axum::Router::new()
        .route(
            "/api/admin/trackers",
            get(list_trackers).post(create_tracker),
        )
        .route(
            "/api/admin/trackers/{id}",
            get(get_tracker)
                .patch(update_tracker)
                .delete(delete_tracker),
        )
        .route(
            "/api/admin/trackers/{id}/credential",
            put(replace_credential),
        )
        .route("/api/admin/trackers/{id}/disable", post(disable_tracker))
        .route("/api/admin/trackers/{id}/enable", post(enable_tracker))
        .route("/api/admin/trackers/{id}/test", post(test_tracker))
}

/// The path parameter naming one Tracker.
#[derive(Debug, Clone, Copy, Deserialize)]
pub struct TrackerPath {
    /// The Tracker's id.
    id: i64,
}

/// The `confirm=true` query parameter a destructive change takes.
#[derive(Debug, Clone, Copy, Default, Deserialize)]
pub struct ConfirmQuery {
    /// Whether the caller confirmed the change.
    #[serde(default)]
    confirm: bool,
}

impl Validate for ConfirmQuery {
    fn validate(&self) -> crate::error::ApiResult<()> {
        Ok(())
    }
}

fn decode_body<T: serde::de::DeserializeOwned>(
    object: &Map<String, Value>,
) -> crate::error::ApiResult<T> {
    serde_json::from_value(Value::Object(object.clone())).map_err(|error| {
        ApiError::unprocessable(vec![ValidationIssue {
            r#type: "value_error".to_owned(),
            loc: vec![LocSegment::Field("body".to_owned())],
            msg: error.to_string(),
            input: None,
            ctx: None,
        }])
    })
}

impl FromJsonObject for TrackerPatchIn {
    fn from_object(object: &Map<String, Value>) -> crate::error::ApiResult<Self> {
        decode_body(object)
    }
}

fn body_loc(field: &str) -> Vec<LocSegment> {
    vec![
        LocSegment::Field("body".to_owned()),
        LocSegment::Field(field.to_owned()),
    ]
}

fn value_error(field: &str, message: impl Into<String>) -> ValidationIssue {
    ValidationIssue {
        r#type: "value_error".to_owned(),
        loc: body_loc(field),
        msg: message.into(),
        input: None,
        ctx: None,
    }
}

fn check_text(field: &str, value: &str, min: usize, max: usize, issues: &mut Vec<ValidationIssue>) {
    let count = value.chars().count();
    if count < min {
        issues.push(ValidationIssue::string_too_short(
            body_loc(field),
            Value::from(value),
            min,
        ));
    } else if count > max {
        issues.push(ValidationIssue::string_too_long(
            body_loc(field),
            Value::from(value),
            max,
        ));
    } else if value.chars().any(char::is_control) {
        issues.push(value_error(field, "must be printable text"));
    }
}

fn check_destination_parts(field: &str, value: &str, issues: &mut Vec<ValidationIssue>) {
    if has_dot_part(value) || value.split('/').any(str::is_empty) {
        issues.push(value_error(
            field,
            "destination must not contain a '.', '..' or empty path part",
        ));
    }
}

fn check_address(field: &str, value: &str, issues: &mut Vec<ValidationIssue>) -> Option<String> {
    match validate_address(value) {
        Ok(normalized) => Some(normalized),
        Err(error) => {
            issues.push(value_error(field, error.to_string()));
            None
        }
    }
}

/// GitLab takes label lists as comma-separated names, so a label cannot hold one.
fn check_labels(
    kind: Option<TrackerKind>,
    issue_label: Option<&str>,
    declined_label: Option<&str>,
    issues: &mut Vec<ValidationIssue>,
) {
    if kind != Some(TrackerKind::GitLab) {
        return;
    }
    for (field, value) in [
        ("issue_label", issue_label),
        ("declined_label", declined_label),
    ] {
        if let Some(label) = value
            && label.contains(',')
        {
            issues.push(value_error(field, "GitLab labels cannot contain commas"));
        }
    }
}

fn check_update_labels(
    body: &TrackerPatchIn,
    stored: Option<&TrackerRow>,
    issues: &mut Vec<ValidationIssue>,
) {
    check_labels(
        body.kind.or_else(|| stored.map(|row| row.kind)),
        body.issue_label
            .as_deref()
            .or_else(|| stored.map(|row| row.issue_label.as_str())),
        body.declined_label
            .as_deref()
            .or_else(|| stored.map(|row| row.declined_label.as_str())),
        issues,
    );
}

fn check_kind(kind: TrackerKind, issues: &mut Vec<ValidationIssue>) {
    if !matches!(
        kind,
        TrackerKind::GitHub | TrackerKind::GitLab | TrackerKind::Forgejo | TrackerKind::Plugin
    ) {
        issues.push(value_error(
            "kind",
            "this version supports only the github, gitlab, forgejo and plugin Tracker kinds",
        ));
    }
}

fn check_credential(value: &str, issues: &mut Vec<ValidationIssue>) {
    if value.is_empty() {
        issues.push(value_error("credential", "credential is required"));
    } else if value.len() > CREDENTIAL_MAX {
        issues.push(value_error(
            "credential",
            format!("credential must be at most {CREDENTIAL_MAX} bytes"),
        ));
    } else if value.bytes().any(|byte| !(0x21..=0x7E).contains(&byte)) {
        issues.push(value_error(
            "credential",
            "credential must be visible ASCII without spaces",
        ));
    }
}

fn finish(issues: Vec<ValidationIssue>) -> RouteResult<()> {
    if issues.is_empty() {
        Ok(())
    } else {
        Err(ApiError::unprocessable(issues).into())
    }
}

fn require_key(state: &AppState) -> RouteResult<&crate::totp_key::TotpKey> {
    state.settings().totp_keys.current.as_ref().ok_or_else(|| {
        ApiError::new(
            StatusCode::CONFLICT,
            "FLAKERADAR_ENCRYPTION_KEY is not set; set it before saving a credential",
        )
        .into()
    })
}

/// Whether the stored credential alone opens with the configured keys.
fn credential_state(
    keys: &TotpKeys,
    id: i32,
    sealed: Option<&SealedCredential>,
) -> TrackerCredentialState {
    let Some(sealed) = sealed else {
        return TrackerCredentialState::None;
    };
    match credential::open(keys, id, sealed) {
        Some(token) if !token.expose().is_empty() => TrackerCredentialState::Ready,
        _ => TrackerCredentialState::Unreadable,
    }
}

fn tracker_out(
    row: TrackerRow,
    counts: TrackerCounts,
    credential_state: TrackerCredentialState,
) -> TrackerOut {
    TrackerOut {
        id: row.id,
        name: row.name,
        kind: row.kind,
        address: row.address,
        issue_label: row.issue_label,
        declined_label: row.declined_label,
        default_destination: row.default_destination,
        enabled: row.enabled,
        is_default: row.is_default,
        has_credential: counts.has_credential,
        link_count: counts.live_links,
        assigned_repos: counts.assigned_repos,
        credential_state,
        last_success_at: row.last_success_at,
        last_error_at: row.last_error_at,
        last_error: row.last_error,
    }
}

fn tracker_id(path: TrackerPath) -> RouteResult<i32> {
    let Ok(id) = i32::try_from(path.id) else {
        return Err(RouteError::NotFound("Tracker not found".to_owned()));
    };
    Ok(id)
}

async fn load_out(state: &AppState, id: i32) -> RouteResult<TrackerOut> {
    let (row, counts, sealed) = trackers::tracker_for_admin(state.pool(), id)
        .await?
        .ok_or_else(|| RouteError::NotFound("Tracker not found".to_owned()))?;
    let state_name = credential_state(&state.settings().totp_keys, id, sealed.as_ref());
    Ok(tracker_out(row, counts, state_name))
}

async fn admin(
    state: &AppState,
    auth: &Auth,
    action: &'static str,
    target: Option<&str>,
) -> RouteResult<()> {
    auth.require_admin_session_for(state, action, target)
        .await
        .map_err(RouteError::Rejected)
}

/// Lists every Tracker.
///
/// # Errors
///
/// Answers the admin session or a database refusal.
#[utoipa::path(get, path = "/api/admin/trackers", tag = "admin", responses((status = 200, body = TrackerListOut)), security(("session" = [])))]
pub async fn list_trackers(
    State(state): State<AppState>,
    auth: Auth,
) -> RouteResult<Json<TrackerListOut>> {
    admin(&state, &auth, "tracker.read", None).await?;
    let found = trackers::list_trackers_for_admin(state.pool()).await?;
    let total = i64::try_from(found.len()).unwrap_or(i64::MAX);
    let keys = &state.settings().totp_keys;
    let items = found
        .into_iter()
        .map(|(row, counts, sealed)| {
            let state_name = credential_state(keys, row.id, sealed.as_ref());
            tracker_out(row, counts, state_name)
        })
        .collect();
    Ok(Json(TrackerListOut { items, total }))
}

/// Reads one Tracker.
///
/// # Errors
///
/// Answers the admin session, 404 or a database refusal.
#[utoipa::path(get, path = "/api/admin/trackers/{id}", tag = "admin", params(("id" = i64, Path, description = "The Tracker's id")), responses((status = 200, body = TrackerOut), (status = 404, description = "Tracker not found")), security(("session" = [])))]
pub async fn get_tracker(
    State(state): State<AppState>,
    auth: Auth,
    ApiPath(path): ApiPath<TrackerPath>,
) -> RouteResult<Json<TrackerOut>> {
    let id = tracker_id(path)?;
    admin(&state, &auth, "tracker.read", Some(&id.to_string())).await?;
    Ok(Json(load_out(&state, id).await?))
}

/// Creates one Tracker.
///
/// # Errors
///
/// Answers the admin session, 409 or 422.
#[utoipa::path(post, path = "/api/admin/trackers", tag = "admin", responses((status = 201, body = TrackerOut), (status = 409, description = "Name exists or credential key is missing"), (status = 415, description = "Content-Type must be application/json"), (status = 422, description = "A field breaks its rule")), security(("session" = [])))]
pub async fn create_tracker(
    State(state): State<AppState>,
    auth: Auth,
    SecretJson(body): SecretJson<TrackerCreateIn>,
) -> RouteResult<(StatusCode, Json<TrackerOut>)> {
    admin(&state, &auth, "tracker.create", None).await?;
    let mut issues = Vec::new();
    check_text("name", &body.name, 1, NAME_MAX, &mut issues);
    check_kind(body.kind, &mut issues);
    let address = check_address("address", &body.address, &mut issues);
    check_text("issue_label", &body.issue_label, 1, LABEL_MAX, &mut issues);
    check_text(
        "declined_label",
        &body.declined_label,
        1,
        LABEL_MAX,
        &mut issues,
    );
    check_labels(
        Some(body.kind),
        Some(&body.issue_label),
        Some(&body.declined_label),
        &mut issues,
    );
    if let Some(destination) = &body.default_destination {
        check_text(
            "default_destination",
            destination,
            1,
            DESTINATION_MAX,
            &mut issues,
        );
        check_destination_parts("default_destination", destination, &mut issues);
    }
    if let Some(credential) = &body.credential {
        check_credential(credential, &mut issues);
    }
    finish(issues)?;
    let Some(address) = address else {
        return Err(ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, "address is required").into());
    };
    let key = if body.credential.is_some() {
        Some(require_key(&state)?)
    } else {
        None
    };
    let now = state.clock().now().with_timezone(&Utc);
    let tx = state.pool().begin().await?;
    let id = trackers::reserve_tracker_id(&tx).await?;
    let credential = match (&body.credential, key) {
        (Some(token), Some(key)) => Some(
            credential::seal(key, id, &TrackerToken::new(token)).ok_or_else(|| {
                ApiError::new(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "the credential could not be sealed",
                )
            })?,
        ),
        _ => None,
    };
    let new = NewTracker {
        name: body.name.clone(),
        kind: body.kind,
        address,
        issue_label: body.issue_label.clone(),
        declined_label: body.declined_label.clone(),
        default_destination: body.default_destination.clone(),
        enabled: body.enabled,
        is_default: body.is_default,
        credential,
    };
    let row = trackers::insert_tracker(&tx, id, &new, now).await?;
    let target = id.to_string();
    audit::record(
        &tx,
        AuditRecord {
            caller: &auth.caller,
            ip: auth.client_ip.as_deref(),
            action: "tracker.create",
            repo: None,
            target: Some(&target),
            outcome: AuditOutcome::Ok,
            detail: Some(json!({"name": row.name, "kind": row.kind.as_str()})),
            at: state.clock().now(),
        },
    )
    .await?;
    tx.commit().await?;
    Ok((StatusCode::CREATED, Json(load_out(&state, id).await?)))
}

/// Updates one Tracker.
///
/// # Errors
///
/// Answers the admin session, 404, 409 or 422.
#[utoipa::path(patch, path = "/api/admin/trackers/{id}", tag = "admin", params(("id" = i64, Path, description = "The Tracker's id"), ("confirm" = Option<bool>, Query, description = "Confirm an address change with live links")), responses((status = 200, body = TrackerOut), (status = 404, description = "Tracker not found"), (status = 409, description = "Name exists or live links need confirm"), (status = 422, description = "A field breaks its rule")), security(("session" = [])))]
pub async fn update_tracker(
    State(state): State<AppState>,
    auth: Auth,
    ApiPath(path): ApiPath<TrackerPath>,
    ApiQuery(confirm): ApiQuery<ConfirmQuery>,
    ApiJson(body): ApiJson<TrackerPatchIn>,
) -> RouteResult<Json<TrackerOut>> {
    let id = tracker_id(path)?;
    admin(&state, &auth, "tracker.update", Some(&id.to_string())).await?;
    let mut issues = Vec::new();
    if let Some(name) = &body.name {
        check_text("name", name, 1, NAME_MAX, &mut issues);
    }
    if let Some(kind) = body.kind {
        check_kind(kind, &mut issues);
    }
    let address = match &body.address {
        Some(address) => check_address("address", address, &mut issues),
        None => None,
    };
    if let Some(label) = &body.issue_label {
        check_text("issue_label", label, 1, LABEL_MAX, &mut issues);
    }
    if let Some(label) = &body.declined_label {
        check_text("declined_label", label, 1, LABEL_MAX, &mut issues);
    }
    let stored = if body.kind.is_none() || body.kind == Some(TrackerKind::GitLab) {
        trackers::tracker_row(state.pool(), id).await?
    } else {
        None
    };
    check_update_labels(&body, stored.as_ref(), &mut issues);
    if let Some(Some(destination)) = &body.default_destination {
        check_text(
            "default_destination",
            destination,
            1,
            DESTINATION_MAX,
            &mut issues,
        );
        check_destination_parts("default_destination", destination, &mut issues);
    }
    finish(issues)?;
    let now = state.clock().now().with_timezone(&Utc);
    let tx = state.pool().begin().await?;
    let current = trackers::tracker_row_for_update(&tx, id)
        .await?
        .ok_or_else(|| RouteError::NotFound("Tracker not found".to_owned()))?;
    let counts = trackers::tracker_counts(&tx, id)
        .await?
        .ok_or_else(|| RouteError::NotFound("Tracker not found".to_owned()))?;
    if let Some(address) = &address
        && *address != current.address.trim_end_matches('/')
        && counts.live_links > 0
        && !confirm.confirm
    {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            format!(
                "Changing the address of a Tracker with {} live links requires confirm=true. \
                 Existing links are checked on the new address next; ones not found there are \
                 cleared.",
                counts.live_links
            ),
        )
        .into());
    }
    let changes = TrackerPatch {
        name: body.name,
        kind: body.kind,
        address,
        issue_label: body.issue_label,
        declined_label: body.declined_label,
        default_destination: body.default_destination,
        enabled: body.enabled,
        is_default: body.is_default,
    };
    let updated = trackers::update_tracker(&tx, id, &changes, now)
        .await?
        .ok_or_else(|| RouteError::NotFound("Tracker not found".to_owned()))?;
    let target = id.to_string();
    audit::record(
        &tx,
        AuditRecord {
            caller: &auth.caller,
            ip: auth.client_ip.as_deref(),
            action: "tracker.update",
            repo: None,
            target: Some(&target),
            outcome: AuditOutcome::Ok,
            detail: Some(json!({"credential_cleared": updated.credential_cleared})),
            at: state.clock().now(),
        },
    )
    .await?;
    let _ = updated.row;
    tx.commit().await?;
    Ok(Json(load_out(&state, id).await?))
}

/// Replaces one Tracker's credential in place.
///
/// # Errors
///
/// Answers the admin session, 404, 409 or 422.
#[utoipa::path(put, path = "/api/admin/trackers/{id}/credential", tag = "admin", params(("id" = i64, Path, description = "The Tracker's id")), request_body = TrackerCredentialIn, responses((status = 200, body = TrackerOut), (status = 404, description = "Tracker not found"), (status = 409, description = "Credential key is missing"), (status = 415, description = "Content-Type must be application/json"), (status = 422, description = "The credential breaks its rule")), security(("session" = [])))]
pub async fn replace_credential(
    State(state): State<AppState>,
    auth: Auth,
    ApiPath(path): ApiPath<TrackerPath>,
    SecretJson(body): SecretJson<TrackerCredentialIn>,
) -> RouteResult<Json<TrackerOut>> {
    let id = tracker_id(path)?;
    admin(&state, &auth, "tracker.credential", Some(&id.to_string())).await?;
    let mut issues = Vec::new();
    check_credential(&body.credential, &mut issues);
    finish(issues)?;
    let key = require_key(&state)?;
    let now = state.clock().now().with_timezone(&Utc);
    let tx = state.pool().begin().await?;
    if trackers::tracker_row(&tx, id).await?.is_none() {
        return Err(RouteError::NotFound("Tracker not found".to_owned()));
    }
    let sealed =
        credential::seal(key, id, &TrackerToken::new(&body.credential)).ok_or_else(|| {
            ApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                "the credential could not be sealed",
            )
        })?;
    if !trackers::replace_tracker_credential(&tx, id, &sealed, now).await? {
        return Err(RouteError::NotFound("Tracker not found".to_owned()));
    }
    let target = id.to_string();
    audit::record(
        &tx,
        AuditRecord {
            caller: &auth.caller,
            ip: auth.client_ip.as_deref(),
            action: "tracker.credential",
            repo: None,
            target: Some(&target),
            outcome: AuditOutcome::Ok,
            detail: Some(json!({"has_credential": true})),
            at: state.clock().now(),
        },
    )
    .await?;
    tx.commit().await?;
    Ok(Json(load_out(&state, id).await?))
}

async fn set_enabled_route(
    state: &AppState,
    auth: &Auth,
    path: &TrackerPath,
    enabled: bool,
) -> RouteResult<Json<TrackerOut>> {
    let id = tracker_id(*path)?;
    let action = if enabled {
        "tracker.enable"
    } else {
        "tracker.disable"
    };
    admin(state, auth, action, Some(&id.to_string())).await?;
    let now = state.clock().now().with_timezone(&Utc);
    let tx = state.pool().begin().await?;
    let row = trackers::set_tracker_enabled(&tx, id, enabled, now)
        .await?
        .ok_or_else(|| RouteError::NotFound("Tracker not found".to_owned()))?;
    let target = id.to_string();
    audit::record(
        &tx,
        AuditRecord {
            caller: &auth.caller,
            ip: auth.client_ip.as_deref(),
            action,
            repo: None,
            target: Some(&target),
            outcome: AuditOutcome::Ok,
            detail: None,
            at: state.clock().now(),
        },
    )
    .await?;
    let _ = row;
    tx.commit().await?;
    Ok(Json(load_out(state, id).await?))
}

/// Disables one Tracker.
///
/// # Errors
///
/// Answers the admin session, 404 or a database refusal.
#[utoipa::path(post, path = "/api/admin/trackers/{id}/disable", tag = "admin", params(("id" = i64, Path, description = "The Tracker's id")), responses((status = 200, body = TrackerOut), (status = 404, description = "Tracker not found")), security(("session" = [])))]
pub async fn disable_tracker(
    State(state): State<AppState>,
    auth: Auth,
    ApiPath(path): ApiPath<TrackerPath>,
) -> RouteResult<Json<TrackerOut>> {
    set_enabled_route(&state, &auth, &path, false).await
}

/// Enables one Tracker.
///
/// # Errors
///
/// Answers the admin session, 404 or a database refusal.
#[utoipa::path(post, path = "/api/admin/trackers/{id}/enable", tag = "admin", params(("id" = i64, Path, description = "The Tracker's id")), responses((status = 200, body = TrackerOut), (status = 404, description = "Tracker not found")), security(("session" = [])))]
pub async fn enable_tracker(
    State(state): State<AppState>,
    auth: Auth,
    ApiPath(path): ApiPath<TrackerPath>,
) -> RouteResult<Json<TrackerOut>> {
    set_enabled_route(&state, &auth, &path, true).await
}

/// Deletes one Tracker, clearing its links and clears and dropping its Repo assignments.
///
/// # Errors
///
/// Answers the admin session, 404 or 409 when live links need confirm.
#[utoipa::path(delete, path = "/api/admin/trackers/{id}", tag = "admin", params(("id" = i64, Path, description = "The Tracker's id"), ("confirm" = Option<bool>, Query, description = "Confirm deleting a Tracker with live links")), responses((status = 204, description = "Deleted"), (status = 404, description = "Tracker not found"), (status = 409, description = "Live links need confirm")), security(("session" = [])))]
pub async fn delete_tracker(
    State(state): State<AppState>,
    auth: Auth,
    ApiPath(path): ApiPath<TrackerPath>,
    ApiQuery(confirm): ApiQuery<ConfirmQuery>,
) -> RouteResult<StatusCode> {
    let id = tracker_id(path)?;
    admin(&state, &auth, "tracker.delete", Some(&id.to_string())).await?;
    let tx = state.pool().begin().await?;
    let row = trackers::tracker_row_for_update(&tx, id)
        .await?
        .ok_or_else(|| RouteError::NotFound("Tracker not found".to_owned()))?;
    let counts = trackers::tracker_counts(&tx, id)
        .await?
        .ok_or_else(|| RouteError::NotFound("Tracker not found".to_owned()))?;
    if counts.live_links > 0 && !confirm.confirm {
        let mut detail = format!(
            "Tracker has {} live links and {} assigned Repos; pass confirm=true to delete it",
            counts.live_links, counts.assigned_repos
        );
        if row.is_default {
            detail.push_str(
                " This is the default Tracker. Every Repo that uses the default (those with no \
                 choice of their own) has no Tracker after the delete and files nothing until \
                 you choose another default.",
            );
        }
        return Err(ApiError::new(StatusCode::CONFLICT, detail).into());
    }
    if trackers::delete_tracker(&tx, id).await?.is_none() {
        return Err(RouteError::NotFound("Tracker not found".to_owned()));
    }
    let target = id.to_string();
    audit::record(
        &tx,
        AuditRecord {
            caller: &auth.caller,
            ip: auth.client_ip.as_deref(),
            action: "tracker.delete",
            repo: None,
            target: Some(&target),
            outcome: AuditOutcome::Ok,
            detail: Some(json!({
                "live_links": counts.live_links,
                "assigned_repos": counts.assigned_repos
            })),
            at: state.clock().now(),
        },
    )
    .await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Tests one Tracker's connection and writes its health.
///
/// # Errors
///
/// Answers the admin session, 404, 409 or 422 when no client can be tested.
#[utoipa::path(post, path = "/api/admin/trackers/{id}/test", tag = "admin", params(("id" = i64, Path, description = "The Tracker's id")), responses((status = 200, body = TrackerTestOut), (status = 404, description = "Tracker not found"), (status = 409, description = "No usable credential or disabled"), (status = 422, description = "Unsupported kind")), security(("session" = [])))]
pub async fn test_tracker(
    State(state): State<AppState>,
    auth: Auth,
    ApiPath(path): ApiPath<TrackerPath>,
) -> RouteResult<Json<TrackerTestOut>> {
    let id = tracker_id(path)?;
    admin(&state, &auth, "tracker.test", Some(&id.to_string())).await?;
    let loaded = registry::load_one(state.pool(), &state.settings().totp_keys, state.http(), id)
        .await?
        .ok_or_else(|| RouteError::NotFound("Tracker not found".to_owned()))?;
    let Some(client) = loaded.ready() else {
        let error = match loaded.state {
            TrackerState::Disabled => {
                ApiError::new(StatusCode::CONFLICT, "the Tracker is disabled")
            }
            TrackerState::NoCredential => {
                ApiError::new(StatusCode::CONFLICT, "the Tracker has no credential")
            }
            TrackerState::UnreadableCredential => ApiError::new(
                StatusCode::CONFLICT,
                "the stored credential cannot be decrypted",
            ),
            TrackerState::UnsupportedKind => ApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "this Tracker kind is not supported yet",
            ),
            TrackerState::Ready => ApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                "the Tracker client did not build",
            ),
        };
        return Err(error.into());
    };
    let now = state.clock().now().with_timezone(&Utc);
    match client.check_connection().await {
        Ok(detail) => {
            let _ = trackers::mark_tracker_success(state.pool(), id, now).await;
            Ok(Json(TrackerTestOut { ok: true, detail }))
        }
        Err(error) => {
            let _ = trackers::mark_tracker_error(state.pool(), id, now, &error.detail).await;
            Ok(Json(TrackerTestOut {
                ok: false,
                detail: error.detail,
            }))
        }
    }
}

/// Maps a Tracker database refusal to the route's answer.
impl From<TrackerError> for RouteError {
    fn from(error: TrackerError) -> Self {
        match error {
            TrackerError::NotFound(detail) => Self::NotFound(detail),
            TrackerError::DuplicateName(detail) => {
                Self::Rejected(ApiError::new(StatusCode::CONFLICT, detail))
            }
            TrackerError::Database(error) => Self::from(error),
        }
    }
}
