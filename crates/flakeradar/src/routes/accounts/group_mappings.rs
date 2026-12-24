//! Admin Group mapping routes: list rules, preview a save and save it.

// Rust guideline compliant 2026-07-21

use std::collections::BTreeSet;

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;

use flakeradar_core::account::{
    GroupMappingListOut, GroupMappingPreviewIn, GroupMappingPreviewOut, GroupMappingRuleIn,
    GroupMappingRuleOut, GroupMappingSaveOut, GroupMappingUpdateIn,
};
use flakeradar_core::auth::{AccessLevel, Scope};
use flakeradar_core::group_mapping::MappingRule;
use flakeradar_db::group_mapping::{self, list_rules, preview_rules, replace_rules};

use super::{ApiError, ApiJson, AppState, Auth, RouteResult, admin, decode_object};
use crate::extract::FromJsonObject;

impl FromJsonObject for GroupMappingPreviewIn {
    fn from_object(
        object: &serde_json::Map<String, serde_json::Value>,
    ) -> crate::error::ApiResult<Self> {
        decode_object(object)
    }
}

impl FromJsonObject for GroupMappingUpdateIn {
    fn from_object(
        object: &serde_json::Map<String, serde_json::Value>,
    ) -> crate::error::ApiResult<Self> {
        decode_object(object)
    }
}

/// The most Group mapping rules one save accepts.
///
/// A save applies every rule in one transaction under the exclusive mapping
/// lock. More rules would hold logins for longer than their lock wait allows.
const MAX_RULES: usize = 500;

fn invalid(message: &str) -> ApiError {
    ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, message)
}

fn validate_fields(
    group: String,
    access_level: AccessLevel,
    all_repos: bool,
    repos: Vec<String>,
) -> Result<MappingRule, ApiError> {
    if group.is_empty() || group.chars().all(char::is_whitespace) {
        return Err(invalid("group must not be empty"));
    }
    if group != group.trim() {
        return Err(invalid(
            "group must not have leading or trailing whitespace",
        ));
    }
    if group.chars().count() > 255 {
        return Err(invalid("group must be at most 255 characters"));
    }
    if group.chars().any(char::is_control) {
        return Err(invalid("group must not contain control characters"));
    }
    let scope = if access_level.is_admin() {
        if !all_repos || !repos.is_empty() {
            return Err(invalid(
                "an admin rule always covers all Repos; send all_repos true with no repos",
            ));
        }
        Scope::All
    } else {
        if all_repos && !repos.is_empty() {
            return Err(invalid(
                "all_repos true and a non-empty repos list contradict each other; \
                 send all_repos true with no repos, or all_repos false with repos",
            ));
        }
        Scope::from_parts(all_repos, repos).map_err(|error| invalid(&error.to_string()))?
    };
    Ok(MappingRule {
        group,
        access_level,
        scope,
    })
}

fn validate_rules(rules: Vec<GroupMappingRuleIn>) -> Result<Vec<MappingRule>, ApiError> {
    if rules.len() > MAX_RULES {
        return Err(invalid("at most 500 Group mapping rules are allowed"));
    }
    let mut seen = BTreeSet::new();
    let mut out = Vec::with_capacity(rules.len());
    for rule in rules {
        if !seen.insert(rule.group.clone()) {
            return Err(invalid("group names must be unique"));
        }
        out.push(validate_fields(
            rule.group,
            rule.access_level,
            rule.all_repos,
            rule.repos,
        )?);
    }
    Ok(out)
}

fn validate_old_rules(rules: Vec<GroupMappingRuleOut>) -> Result<Vec<MappingRule>, ApiError> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::with_capacity(rules.len());
    for rule in rules {
        if !seen.insert(rule.group.clone()) {
            return Err(invalid("group names must be unique"));
        }
        out.push(validate_fields(
            rule.group,
            rule.access_level,
            rule.all_repos,
            rule.repos,
        )?);
    }
    Ok(out)
}

/// Lists the Group mapping rules.
///
/// # Errors
///
/// Answers the admin session or a database failure.
#[utoipa::path(get, path = "/api/admin/group-mappings", tag = "admin", responses((status = 200, body = GroupMappingListOut)),
    security(("session" = []))
)]
pub async fn list_group_mappings(
    State(state): State<AppState>,
    auth: Auth,
) -> RouteResult<Json<GroupMappingListOut>> {
    admin(&state, &auth, "group_mapping.update", None).await?;
    let rules = list_rules(state.pool()).await?;
    Ok(Json(GroupMappingListOut {
        rules: rules.iter().map(group_mapping::rule_out).collect(),
    }))
}

/// Previews what saving these rules would do to Users and admins.
///
/// # Errors
///
/// Answers the admin session, validation or database refusal.
#[utoipa::path(post, path = "/api/admin/group-mappings/preview", tag = "admin", request_body = GroupMappingPreviewIn, responses((status = 200, body = GroupMappingPreviewOut), (status = 422, description = "A rule breaks a field rule")),
    security(("session" = []))
)]
pub async fn preview_group_mappings(
    State(state): State<AppState>,
    auth: Auth,
    ApiJson(body): ApiJson<GroupMappingPreviewIn>,
) -> RouteResult<Json<GroupMappingPreviewOut>> {
    admin(&state, &auth, "group_mapping.update", None).await?;
    let rules = validate_rules(body.rules)?;
    let actor_user_id = group_mapping::actor_user_id(&auth.caller);
    let preview = preview_rules(state.pool(), &rules, actor_user_id).await?;
    Ok(Json(preview))
}

/// Saves the Group mapping rules and applies them to federated Users.
///
/// # Errors
///
/// Answers the admin session, validation, conflict or database refusal.
#[utoipa::path(put, path = "/api/admin/group-mappings", tag = "admin", request_body = GroupMappingUpdateIn, responses((status = 200, body = GroupMappingSaveOut), (status = 409, description = "The rules or Users changed since the preview, or no admin can sign in"), (status = 422, description = "A rule breaks a field rule")),
    security(("session" = []))
)]
pub async fn save_group_mappings(
    State(state): State<AppState>,
    auth: Auth,
    ApiJson(body): ApiJson<GroupMappingUpdateIn>,
) -> RouteResult<Json<GroupMappingSaveOut>> {
    admin(&state, &auth, "group_mapping.update", None).await?;
    let rules = validate_rules(body.rules)?;
    let before = validate_old_rules(body.expected_before)?;
    let saved = replace_rules(
        state.pool(),
        &rules,
        &body.expected,
        &before,
        &auth.caller,
        auth.client_ip.as_deref(),
        state.clock().now(),
    )
    .await?;
    Ok(Json(saved))
}
