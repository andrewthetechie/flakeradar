//! Admin routes for Repo Tracker and Destination assignment.

// Rust guideline compliant 2026-07-21

use axum::Json;
use axum::extract::State;
use axum::routing::{get, put};
use flakeradar_core::auth::AuditOutcome;
use flakeradar_core::dto::{
    LocSegment, RepoAssignmentIn, RepoAssignmentListOut, RepoAssignmentOut, ValidationIssue,
};
use flakeradar_core::identity::{has_dot_part, normalize_repo};
use flakeradar_core::tracker::TrackerKind;
use flakeradar_db::audit::{self, AuditRecord};
use flakeradar_db::trackers::{
    self, RepoAssignment, RepoAssignmentChoice, RepoForge, RepoSourceForge,
};
use sea_orm::TransactionTrait as _;
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::app::AppState;
use crate::caller::Auth;
use crate::error::{ApiError, RouteError, RouteResult, identity_error};
use crate::extract::{ApiJson, ApiQuery, FromJsonObject, Validate};
use crate::trackers::http::validate_address;

const DESTINATION_MAX: usize = 255;

/// The admin Repo assignment routes.
pub fn router() -> axum::Router<AppState> {
    axum::Router::new()
        .route("/api/admin/repos", get(list_repo_assignments))
        .route("/api/admin/repos/assignment", put(assign_repo))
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

impl FromJsonObject for RepoAssignmentIn {
    fn from_object(object: &Map<String, Value>) -> crate::error::ApiResult<Self> {
        decode_body(object)
    }
}

/// The `repo` query parameter, a Repo name of two or more parts.
#[derive(Debug, Clone, Deserialize)]
pub struct RepoQuery {
    /// The Repo's name.
    pub repo: String,
}

impl Validate for RepoQuery {
    fn validate(&self) -> crate::error::ApiResult<()> {
        normalize_repo(&self.repo)
            .map(|_| ())
            .map_err(|error| identity_error(&error))
    }
}

fn check_destination(destination: &str, issues: &mut Vec<ValidationIssue>) {
    let count = destination.chars().count();
    if count == 0 || count > DESTINATION_MAX {
        issues.push(ValidationIssue {
            r#type: "value_error".to_owned(),
            loc: body_loc("destination"),
            msg: format!("destination must be 1 to {DESTINATION_MAX} characters"),
            input: None,
            ctx: None,
        });
    } else if destination.chars().any(char::is_control) {
        issues.push(ValidationIssue {
            r#type: "value_error".to_owned(),
            loc: body_loc("destination"),
            msg: "destination must be printable text".to_owned(),
            input: None,
            ctx: None,
        });
    } else if has_dot_part(destination) || destination.split('/').any(str::is_empty) {
        issues.push(ValidationIssue {
            r#type: "value_error".to_owned(),
            loc: body_loc("destination"),
            msg: "destination must not contain a '.', '..' or empty path part".to_owned(),
            input: None,
            ctx: None,
        });
    }
}

#[expect(
    clippy::option_option,
    reason = "None keeps the Forge, Some(None) clears it and Some(Some(forge)) sets it"
)]
fn check_forge(
    body: &RepoAssignmentIn,
    issues: &mut Vec<ValidationIssue>,
) -> Option<Option<RepoForge>> {
    match (&body.forge_kind, &body.forge_address) {
        (None, None) => None,
        (Some(None), Some(None)) => Some(None),
        (Some(Some(kind)), Some(Some(address))) => match validate_address(address) {
            Ok(address) => Some(Some(RepoForge {
                kind: *kind,
                address,
            })),
            Err(error) => {
                issues.push(ValidationIssue {
                    r#type: "value_error".to_owned(),
                    loc: body_loc("forge_address"),
                    msg: error.to_string(),
                    input: None,
                    ctx: None,
                });
                None
            }
        },
        _ => {
            issues.push(ValidationIssue {
                r#type: "value_error".to_owned(),
                loc: body_loc("forge_kind"),
                msg: "forge_kind and forge_address must be set or cleared together".to_owned(),
                input: None,
                ctx: None,
            });
            None
        }
    }
}

fn body_loc(field: &str) -> Vec<LocSegment> {
    vec![
        LocSegment::Field("body".to_owned()),
        LocSegment::Field(field.to_owned()),
    ]
}

fn assignment_out(
    assignment: RepoAssignment,
    effective_forge: Option<RepoSourceForge>,
) -> RepoAssignmentOut {
    let (tracker_id, tracker_name) = match (&assignment.tracker, assignment.uses_default) {
        (Some(tracker), false) => (Some(tracker.id), Some(tracker.name.clone())),
        _ => (None, None),
    };
    let effective_tracker_id = assignment.tracker.as_ref().map(|tracker| tracker.id);
    let effective_tracker_name = assignment
        .tracker
        .as_ref()
        .map(|tracker| tracker.name.clone());
    let effective_tracker_kind = assignment.tracker.as_ref().map(|tracker| tracker.kind);
    let effective_destination = assignment.tracker.as_ref().and_then(|tracker| {
        trackers::effective_destination(tracker, &assignment.repo, assignment.destination.clone())
    });
    let (forge_kind, forge_address) = match assignment.forge {
        Some(forge) => (Some(forge.kind), Some(forge.address)),
        None => (None, None),
    };
    let (upload_forge_kind, upload_forge_address) = match assignment.upload_forge {
        Some(forge) => (Some(forge.kind), Some(forge.address)),
        None => (None, None),
    };
    let (effective_forge_kind, effective_forge_address, effective_forge_source) =
        match effective_forge {
            Some(forge) => (Some(forge.kind), Some(forge.base), Some(forge.source)),
            None => (None, None, None),
        };
    RepoAssignmentOut {
        repo: assignment.repo,
        use_default_tracker: assignment.uses_default,
        tracker_id,
        tracker_name,
        effective_tracker_id,
        effective_tracker_name,
        effective_tracker_kind,
        destination: assignment.destination,
        effective_destination,
        forge_kind,
        forge_address,
        upload_forge_kind,
        upload_forge_address,
        effective_forge_source,
        effective_forge_kind,
        effective_forge_address,
    }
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

/// Lists every Repo's Tracker and Destination assignment.
///
/// # Errors
///
/// Answers the admin session or a database refusal.
#[utoipa::path(get, path = "/api/admin/repos", tag = "admin", responses((status = 200, body = RepoAssignmentListOut)), security(("session" = [])))]
pub async fn list_repo_assignments(
    State(state): State<AppState>,
    auth: Auth,
) -> RouteResult<Json<RepoAssignmentListOut>> {
    admin(&state, &auth, "repo.read", None).await?;
    let assignments = trackers::repo_assignments_all(state.pool()).await?;
    let names: Vec<String> = assignments
        .iter()
        .map(|assignment| assignment.repo.clone())
        .collect();
    let mut forges = trackers::source_forges_for_repos(state.pool(), &names).await?;
    let items: Vec<RepoAssignmentOut> = assignments
        .into_iter()
        .map(|assignment| {
            let forge = forges.remove(&assignment.repo);
            assignment_out(assignment, forge)
        })
        .collect();
    let total = i64::try_from(items.len()).unwrap_or(i64::MAX);
    Ok(Json(RepoAssignmentListOut { items, total }))
}

/// Assigns one Repo's Tracker and Destination.
///
/// # Errors
///
/// Answers the admin session, 404, 422 or a database refusal.
#[utoipa::path(put, path = "/api/admin/repos/assignment", tag = "admin", params(("repo" = String, Query, description = "The Repo's name, such as owner/name or group/subgroup/name")), request_body = RepoAssignmentIn, responses((status = 200, body = RepoAssignmentOut), (status = 404, description = "Repo or Tracker not found"), (status = 422, description = "A field or combination breaks its rule")), security(("session" = [])))]
pub async fn assign_repo(
    State(state): State<AppState>,
    auth: Auth,
    ApiQuery(query): ApiQuery<RepoQuery>,
    ApiJson(body): ApiJson<RepoAssignmentIn>,
) -> RouteResult<Json<RepoAssignmentOut>> {
    let repo = normalize_repo(&query.repo).map_err(|error| identity_error(&error))?;
    admin(&state, &auth, "repo.assign", Some(&repo)).await?;
    let mut issues = Vec::new();
    if body.use_default_tracker && body.tracker_id.is_some() {
        issues.push(ValidationIssue {
            r#type: "value_error".to_owned(),
            loc: body_loc("tracker_id"),
            msg: "a Repo cannot use the default Tracker and name a Tracker".to_owned(),
            input: None,
            ctx: None,
        });
    }
    if let Some(destination) = &body.destination {
        check_destination(destination, &mut issues);
    }
    let forge_choice = check_forge(&body, &mut issues);
    if issues.is_empty()
        && let Some(tracker_id) = body.tracker_id
        && let Some(tracker) = trackers::tracker_row(state.pool(), tracker_id).await?
        && tracker.kind == TrackerKind::Plugin
        && body.destination.is_none()
        && tracker.default_destination.is_none()
    {
        issues.push(ValidationIssue {
            r#type: "value_error".to_owned(),
            loc: body_loc("destination"),
            msg: "the plugin Tracker needs a Destination for this Repo".to_owned(),
            input: None,
            ctx: None,
        });
    }
    if !issues.is_empty() {
        return Err(ApiError::unprocessable(issues).into());
    }
    let now = state.clock().now().with_timezone(&chrono::Utc);
    let choice = RepoAssignmentChoice {
        use_default_tracker: body.use_default_tracker,
        tracker_id: body.tracker_id,
        destination: body.destination.clone(),
    };
    let forge_audit = match &forge_choice {
        None => json!({"change": "unchanged"}),
        Some(None) => json!({"change": "cleared"}),
        Some(Some(forge)) => json!({
            "change": "set",
            "kind": forge.kind,
            "address": forge.address,
        }),
    };
    let upload_forge_audit = if body.clear_upload_forge {
        json!({"change": "cleared"})
    } else {
        json!({"change": "unchanged"})
    };
    let tx = state.pool().begin().await?;
    let mut assignment = trackers::assign_repo(&tx, &repo, &choice, now).await?;
    if let Some(forge_change) = forge_choice {
        trackers::set_repo_forge(&tx, &repo, forge_change.as_ref()).await?;
        assignment.forge = forge_change;
    }
    if body.clear_upload_forge {
        trackers::clear_repo_upload_forge(&tx, &repo).await?;
        assignment.upload_forge = None;
    }
    let mut forges = trackers::source_forges_for_repos(&tx, std::slice::from_ref(&repo)).await?;
    let effective_forge = forges.remove(&repo);
    let target = repo.clone();
    audit::record(
        &tx,
        AuditRecord {
            caller: &auth.caller,
            ip: auth.client_ip.as_deref(),
            action: "repo.assign",
            repo: Some(&repo),
            target: Some(&target),
            outcome: AuditOutcome::Ok,
            detail: Some(json!({
                "use_default_tracker": choice.use_default_tracker,
                "tracker_id": choice.tracker_id,
                "destination": choice.destination,
                "forge": forge_audit,
                "upload_forge": upload_forge_audit,
            })),
            at: state.clock().now(),
        },
    )
    .await?;
    tx.commit().await?;
    Ok(Json(assignment_out(assignment, effective_forge)))
}
