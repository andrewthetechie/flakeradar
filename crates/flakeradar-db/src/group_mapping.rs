//! Group mapping storage: list rules, preview a save and apply it atomically.
//!
//! A save takes the exclusive advisory lock [`MAPPING_LOCK_KEY`], reads every
//! federated User under its row lock, recomputes the preview the admin
//! confirmed, and applies the new access set-based in one transaction.

// Rust guideline compliant 2026-07-21

use std::collections::BTreeMap;

use flakeradar_core::account::{GroupMappingPreviewOut, GroupMappingRuleOut, GroupMappingSaveOut};
use flakeradar_core::auth::{AccessLevel, AuditOutcome, Caller, CallerKind, Scope};
use flakeradar_core::federated::Groups;
use flakeradar_core::group_mapping::{
    AccessChange, MappedAccess, MappingDecision, MappingRule, classify_change, evaluate,
};
use sea_orm::entity::prelude::DateTimeWithTimeZone;
use sea_orm::{
    ConnectionTrait, DbBackend, Statement, TransactionSession as _, TransactionTrait, Value,
};
use serde_json::{Value as JsonValue, json};

use crate::audit::{self, AuditRecord};
use crate::auth::AuthError;
use crate::error::DbError;
use crate::link;
use crate::oauth;
use crate::sql::{
    bigint_array, get, groups_from_json, one, optional_timestamp, repos_from_json, rows, text_array,
};

/// Advisory-lock key that serializes Group mapping saves against logins.
///
/// Logins take the shared form before locking a User; a save takes the exclusive
/// form, so later logins see the new rules and no login leaves old-rule access
/// after the save commits. The key is fixed so every replica agrees.
pub const MAPPING_LOCK_KEY: i64 = 726_300_004;

/// The placeholder access written when a federated User has no matching rule.
const NO_ACCESS_LEVEL: AccessLevel = AccessLevel::Read;

const SELECT_USERS: &str = "SELECT u.id, u.username, u.access_level, u.all_repos, \
        u.disabled_at, i.groups, \
        COALESCE((SELECT jsonb_agg(r.repo_name ORDER BY r.repo_name) \
                    FROM user_repos r WHERE r.user_id = u.id), '[]'::jsonb) AS repos \
   FROM users u LEFT JOIN user_identities i ON i.user_id = u.id \
  WHERE u.password_hash IS NULL ORDER BY u.id";

const SELECT_USERS_FOR_UPDATE: &str = "SELECT u.id, u.username, u.access_level, u.all_repos, \
        u.disabled_at, i.groups, \
        COALESCE((SELECT jsonb_agg(r.repo_name ORDER BY r.repo_name) \
                    FROM user_repos r WHERE r.user_id = u.id), '[]'::jsonb) AS repos \
   FROM users u LEFT JOIN user_identities i ON i.user_id = u.id \
  WHERE u.password_hash IS NULL ORDER BY u.id FOR UPDATE OF u";

/// Lists the stored rules ordered by group name in byte order.
///
/// # Errors
///
/// Returns [`DbError::UnusableStoredValue`] for a stored Access level this
/// version does not know, or [`DbError::Database`] when a query fails.
#[tracing::instrument(target = "flakeradar_otel", name = "list group mappings", skip_all, fields(db.operation.name = "list group mappings"))]
pub async fn list_rules(db: &impl ConnectionTrait) -> Result<Vec<MappingRule>, DbError> {
    let mut rules: Vec<MappingRule> = Vec::new();
    for row in rows(
        db,
        "SELECT m.group_name, m.access_level, m.all_repos, \
                COALESCE((SELECT jsonb_agg(r.repo_name ORDER BY r.repo_name) \
                            FROM group_mapping_repos r WHERE r.mapping_id = m.id), \
                         '[]'::jsonb) AS repos \
           FROM group_mappings m ORDER BY m.group_name COLLATE \"C\"",
        Vec::new(),
    )
    .await?
    {
        let group: String = get(&row, "group_name")?;
        let access_text: String = get(&row, "access_level")?;
        let access_level =
            AccessLevel::from_wire(&access_text).ok_or_else(|| DbError::UnusableStoredValue {
                column: "access_level",
                what: "one of read, write or admin",
                detail: format!("got '{access_text}'"),
            })?;
        let all_repos: bool = get(&row, "all_repos")?;
        let repos_json: JsonValue = get(&row, "repos")?;
        let repos = repos_from_json(&repos_json)?;
        let scope = rule_scope(access_level, all_repos, repos);
        rules.push(MappingRule {
            group,
            access_level,
            scope,
        });
    }
    Ok(rules)
}

/// Previews the counts a save with `rules` would apply.
///
/// `actor_user_id` is the signed-in admin's User id, when the Caller is a User;
/// it drives `actor_loses_access`.
///
/// # Errors
///
/// Returns [`DbError::UnusableStoredValue`] for an unusable stored value or the
/// database error when a query fails.
#[tracing::instrument(target = "flakeradar_otel", name = "preview group mappings", skip_all, fields(db.operation.name = "preview group mappings"))]
pub async fn preview_rules(
    db: &impl ConnectionTrait,
    rules: &[MappingRule],
    actor_user_id: Option<i64>,
) -> Result<GroupMappingPreviewOut, DbError> {
    let users = load_users(db, false).await?;
    let local_admins = count_active_local_admins(db).await?;
    let plans = plan_users(&users, rules);
    Ok(preview_from_plans(
        &users,
        &plans,
        local_admins,
        actor_user_id,
        rules.is_empty(),
    ))
}

/// Replaces the rules and applies them to every federated User in one
/// transaction, answering the applied counts.
///
/// The save takes the exclusive mapping lock, checks the rule list the page
/// started from against the stored rules, locks every federated User row,
/// recomputes the preview, refuses a save whose preview differs from `expected`
/// or that leaves no admin who can sign in, then applies the new access and
/// ends the sessions and MCP grants of Users who lose access completely.
///
/// # Errors
///
/// Returns [`AuthError::Conflict`] when the rules or Users changed since the
/// preview, or when no admin can sign in after the save, and
/// [`AuthError::Database`] when a statement fails.
#[expect(
    clippy::too_many_lines,
    reason = "the lock order, checks and set-based apply read best in one transaction"
)]
#[tracing::instrument(target = "flakeradar_otel", name = "replace group mappings", skip_all, fields(db.operation.name = "replace group mappings"))]
pub async fn replace_rules(
    db: &(impl ConnectionTrait + TransactionTrait),
    rules: &[MappingRule],
    expected: &GroupMappingPreviewOut,
    expected_before: &[MappingRule],
    actor: &Caller,
    ip: Option<&str>,
    now: DateTimeWithTimeZone,
) -> Result<GroupMappingSaveOut, AuthError> {
    let mut rules = rules.to_vec();
    rules.sort_by(|left, right| left.group.cmp(&right.group));
    let mut expected_before = expected_before.to_vec();
    expected_before.sort_by(|left, right| left.group.cmp(&right.group));

    let transaction = db.begin().await?;
    exec(
        &transaction,
        "SELECT pg_advisory_xact_lock($1)",
        vec![Value::from(MAPPING_LOCK_KEY)],
    )
    .await?;

    let before = list_rules(&transaction).await?;
    if before != expected_before {
        transaction.rollback().await?;
        return Err(AuthError::Conflict(
            "The Group mapping changed since the preview. Preview again.".to_owned(),
        ));
    }

    let users = load_users(&transaction, true).await?;
    let local_admins = count_active_local_admins(&transaction).await?;
    let plans = plan_users(&users, &rules);
    let actor_user_id = actor_user_id(actor);
    let preview = preview_from_plans(
        &users,
        &plans,
        local_admins,
        actor_user_id,
        rules.is_empty(),
    );
    if preview != *expected {
        transaction.rollback().await?;
        return Err(AuthError::Conflict(
            "The Users changed since the preview. Preview again.".to_owned(),
        ));
    }
    if preview.admins_after == 0 {
        transaction.rollback().await?;
        return Err(AuthError::Conflict(
            "This save leaves no admin who can sign in. Add an admin rule or a local admin first."
                .to_owned(),
        ));
    }

    let changed_rules = before != rules;
    if changed_rules {
        write_rules(&transaction, &rules, now).await?;
    }

    if !rules.is_empty() {
        let mut updates: BTreeMap<(AccessLevel, bool), Vec<i64>> = BTreeMap::new();
        let mut clear_repos: Vec<i64> = Vec::new();
        let mut repo_users: Vec<i64> = Vec::new();
        let mut repo_names: Vec<String> = Vec::new();
        let mut lost: Vec<i64> = Vec::new();
        let mut audits: Vec<(i64, &str, MappedAccess, MappedAccess)> = Vec::new();

        for (user, plan) in users.iter().zip(plans.iter()) {
            match plan {
                Plan::Unknown | Plan::Unchanged => {}
                Plan::Lose => {
                    let placeholder = MappedAccess::from_row(NO_ACCESS_LEVEL, false, Vec::new());
                    updates
                        .entry((placeholder.access_level, false))
                        .or_default()
                        .push(user.id);
                    clear_repos.push(user.id);
                    lost.push(user.id);
                    audits.push((user.id, &user.username, user.current.clone(), placeholder));
                }
                Plan::Update { target, .. } => {
                    let all = target.scope.is_all();
                    updates
                        .entry((target.access_level, all))
                        .or_default()
                        .push(user.id);
                    if all {
                        clear_repos.push(user.id);
                    } else {
                        repo_users.push(user.id);
                        repo_names.extend(target.scope.repo_names());
                    }
                    audits.push((
                        user.id,
                        &user.username,
                        user.current.clone(),
                        target.clone(),
                    ));
                }
            }
        }

        for ((level, all), ids) in &updates {
            exec(
                &transaction,
                "UPDATE users SET access_level = $2, all_repos = $3 WHERE id = ANY($1::bigint[])",
                vec![
                    bigint_array(ids),
                    Value::from(level.as_str().to_owned()),
                    Value::from(*all),
                ],
            )
            .await?;
        }
        if !clear_repos.is_empty() {
            exec(
                &transaction,
                "DELETE FROM user_repos WHERE user_id = ANY($1::bigint[])",
                vec![bigint_array(&clear_repos)],
            )
            .await?;
        }
        if !repo_users.is_empty() {
            exec(
                &transaction,
                "DELETE FROM user_repos WHERE user_id = ANY($1::bigint[])",
                vec![bigint_array(&repo_users)],
            )
            .await?;
            exec(
                &transaction,
                "INSERT INTO user_repos (user_id, repo_name) \
                 SELECT * FROM unnest($1::bigint[], $2::text[])",
                vec![bigint_array(&repo_users), text_array(&repo_names)],
            )
            .await?;
        }
        if !lost.is_empty() {
            let _ = exec(
                &transaction,
                "DELETE FROM sessions WHERE user_id = ANY($1::bigint[])",
                vec![bigint_array(&lost)],
            )
            .await?;
            let _ = oauth::end_grants_for(&transaction, &lost, now).await?;
            let _ = link::cancel_unused_many(
                &transaction,
                &lost,
                actor,
                ip,
                now,
                Some("group_mapping.update"),
            )
            .await?;
        }
        record_access_updates(&transaction, &audits, actor, ip, now).await?;
    }

    if changed_rules {
        audit::record(
            &transaction,
            AuditRecord {
                caller: actor,
                ip,
                action: "group_mapping.update",
                repo: None,
                target: None,
                outcome: AuditOutcome::Ok,
                detail: Some(json!({
                    "before": rules_json(&before),
                    "after": rules_json(&rules),
                    "gain": preview.gain,
                    "lose": preview.lose,
                    "change": preview.change,
                    "unknown_groups": preview.unknown_groups,
                })),
                at: now,
            },
        )
        .await?;
    }

    transaction.commit().await?;
    Ok(GroupMappingSaveOut {
        rules: rules.iter().map(rule_out).collect(),
        gain: preview.gain,
        lose: preview.lose,
        change: preview.change,
        unknown_groups: preview.unknown_groups,
    })
}

/// One federated User as the save reads it under its row lock.
struct LoadedUser {
    id: i64,
    username: String,
    current: MappedAccess,
    groups: Groups,
    disabled: bool,
}

/// What a save does to one federated User.
enum Plan {
    /// The groups are unknown or not stored, so the row stays unchanged.
    Unknown,
    /// The access stays the same.
    Unchanged,
    /// The access changes to the target.
    Update {
        target: MappedAccess,
        change: AccessChange,
    },
    /// No rule matches, so the User loses all access.
    Lose,
}

async fn load_users(db: &impl ConnectionTrait, lock: bool) -> Result<Vec<LoadedUser>, DbError> {
    let sql = if lock {
        SELECT_USERS_FOR_UPDATE
    } else {
        SELECT_USERS
    };
    let mut users = Vec::new();
    for row in rows(db, sql, Vec::new()).await? {
        let id: i64 = get(&row, "id")?;
        let username: String = get(&row, "username")?;
        let access_text: String = get(&row, "access_level")?;
        let access_level =
            AccessLevel::from_wire(&access_text).ok_or_else(|| DbError::UnusableStoredValue {
                column: "access_level",
                what: "one of read, write or admin",
                detail: format!("got '{access_text}'"),
            })?;
        let all_repos: bool = get(&row, "all_repos")?;
        let repos_json: JsonValue = get(&row, "repos")?;
        let repos = repos_from_json(&repos_json)?;
        let current = MappedAccess::from_row(access_level, all_repos, repos);
        let groups_json: Option<JsonValue> = get(&row, "groups")?;
        let groups = groups_from_json(groups_json)?;
        let disabled = optional_timestamp(&row, "disabled_at")?.is_some();
        users.push(LoadedUser {
            id,
            username,
            current,
            groups,
            disabled,
        });
    }
    Ok(users)
}

async fn count_active_local_admins(db: &impl ConnectionTrait) -> Result<u64, DbError> {
    let row = one(
        db,
        "SELECT count(*)::bigint AS n FROM users WHERE access_level = 'admin' \
           AND disabled_at IS NULL AND password_hash IS NOT NULL"
            .to_owned(),
        Vec::new(),
    )
    .await?
    .ok_or_else(|| {
        DbError::Database(sea_orm::DbErr::RecordNotFound(
            "the active local admin count answered no row".to_owned(),
        ))
    })?;
    let count: i64 = get(&row, "n")?;
    Ok(u64::try_from(count).unwrap_or(0))
}

fn plan_users(users: &[LoadedUser], rules: &[MappingRule]) -> Vec<Plan> {
    users
        .iter()
        .map(|user| {
            let plan = match evaluate(rules, &user.groups) {
                MappingDecision::NoRules => Plan::Unchanged,
                MappingDecision::UnknownGroups => Plan::Unknown,
                MappingDecision::NoMatch => Plan::Lose,
                MappingDecision::Access(target) => {
                    match classify_change(&user.current, Some(&target)) {
                        AccessChange::Unchanged => Plan::Unchanged,
                        change => Plan::Update { target, change },
                    }
                }
            };
            if rules.is_empty() && matches!(user.groups, Groups::Unknown) {
                Plan::Unknown
            } else {
                plan
            }
        })
        .collect()
}

fn preview_from_plans(
    users: &[LoadedUser],
    plans: &[Plan],
    local_admins: u64,
    actor_user_id: Option<i64>,
    rules_empty: bool,
) -> GroupMappingPreviewOut {
    let mut preview = GroupMappingPreviewOut {
        gain: 0,
        lose: 0,
        change: 0,
        unknown_groups: 0,
        admins_local: local_admins,
        admins_after: local_admins,
        admins_unknown_groups: 0,
        actor_loses_access: false,
    };
    for (user, plan) in users.iter().zip(plans.iter()) {
        match plan {
            Plan::Unknown => {
                preview.unknown_groups += 1;
                if !user.disabled && user.current.access_level.is_admin() {
                    if rules_empty {
                        preview.admins_after += 1;
                    } else {
                        preview.admins_unknown_groups += 1;
                    }
                }
            }
            Plan::Unchanged => {
                if !user.disabled && user.current.access_level.is_admin() {
                    preview.admins_after += 1;
                }
            }
            Plan::Update { target, change } => {
                if !user.disabled && target.access_level.is_admin() {
                    preview.admins_after += 1;
                }
                match change {
                    AccessChange::Gain => preview.gain += 1,
                    AccessChange::Change => preview.change += 1,
                    AccessChange::Lose => {
                        preview.lose += 1;
                        if Some(user.id) == actor_user_id {
                            preview.actor_loses_access = true;
                        }
                    }
                    AccessChange::Unchanged => {}
                }
            }
            Plan::Lose => {
                preview.lose += 1;
                if Some(user.id) == actor_user_id {
                    preview.actor_loses_access = true;
                }
            }
        }
    }
    preview
}

/// The User id of a User Caller, or `None` for other Caller kinds.
#[must_use]
pub fn actor_user_id(actor: &Caller) -> Option<i64> {
    (actor.kind == CallerKind::User)
        .then_some(actor.id)
        .flatten()
}

fn rule_scope(access_level: AccessLevel, all_repos: bool, repos: Vec<String>) -> Scope {
    if all_repos || access_level.is_admin() {
        Scope::All
    } else {
        Scope::Repos(repos.into_iter().collect())
    }
}

/// Converts one stored rule into its admin API shape.
#[must_use]
pub fn rule_out(rule: &MappingRule) -> GroupMappingRuleOut {
    GroupMappingRuleOut {
        group: rule.group.clone(),
        access_level: rule.access_level,
        all_repos: rule.scope.is_all(),
        repos: rule.scope.repo_names(),
    }
}

fn rules_json(rules: &[MappingRule]) -> JsonValue {
    JsonValue::Array(
        rules
            .iter()
            .map(|rule| {
                json!({
                    "group": rule.group,
                    "access_level": rule.access_level.as_str(),
                    "all_repos": rule.scope.is_all(),
                    "repos": rule.scope.repo_names(),
                })
            })
            .collect(),
    )
}

async fn exec(db: &impl ConnectionTrait, sql: &str, values: Vec<Value>) -> Result<u64, DbError> {
    Ok(db
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            sql,
            values,
        ))
        .await?
        .rows_affected())
}

async fn write_rules(
    db: &impl ConnectionTrait,
    rules: &[MappingRule],
    now: DateTimeWithTimeZone,
) -> Result<(), DbError> {
    exec(db, "DELETE FROM group_mappings", Vec::new()).await?;
    if rules.is_empty() {
        return Ok(());
    }
    let mappings: Vec<JsonValue> = rules
        .iter()
        .map(|rule| {
            json!({
                "group_name": rule.group,
                "access_level": rule.access_level.as_str(),
                "all_repos": rule.scope.is_all(),
            })
        })
        .collect();
    exec(
        db,
        "INSERT INTO group_mappings (group_name, access_level, all_repos, created_at, updated_at) \
         SELECT r.group_name, r.access_level, r.all_repos, $1, $1 \
           FROM jsonb_to_recordset($2::jsonb) \
             AS r(group_name text, access_level text, all_repos boolean)",
        vec![Value::from(now), Value::from(JsonValue::Array(mappings))],
    )
    .await?;
    let mut repo_rows: Vec<JsonValue> = Vec::new();
    for rule in rules {
        let group = rule.group.clone();
        for repo in rule.scope.repo_names() {
            repo_rows.push(json!({ "group_name": group, "repo_name": repo }));
        }
    }
    if !repo_rows.is_empty() {
        exec(
            db,
            "INSERT INTO group_mapping_repos (mapping_id, repo_name) \
             SELECT m.id, r.repo_name \
               FROM jsonb_to_recordset($1::jsonb) \
                 AS r(group_name text, repo_name text) \
               JOIN group_mappings m ON m.group_name = r.group_name",
            vec![Value::from(JsonValue::Array(repo_rows))],
        )
        .await?;
    }
    Ok(())
}

fn access_facts(access: &MappedAccess) -> JsonValue {
    json!({
        "access_level": access.access_level.as_str(),
        "all_repos": access.scope.is_all(),
        "repos": access.scope.repo_names(),
    })
}

/// Records `user.update` for one access change caused by the Group mapping.
#[expect(
    clippy::too_many_arguments,
    reason = "the entry names the row, its old and new access, the actor and the request"
)]
#[tracing::instrument(target = "flakeradar_otel", name = "record access update", skip_all, fields(db.operation.name = "record access update"))]
pub(crate) async fn record_access_update(
    db: &impl ConnectionTrait,
    user_id: i64,
    username: &str,
    old: &MappedAccess,
    new: &MappedAccess,
    actor: &Caller,
    ip: Option<&str>,
    now: DateTimeWithTimeZone,
) -> Result<(), DbError> {
    audit::record(
        db,
        AuditRecord {
            caller: actor,
            ip,
            action: "user.update",
            repo: None,
            target: Some(&user_id.to_string()),
            outcome: AuditOutcome::Ok,
            detail: Some(json!({
                "name": username,
                "old": access_facts(old),
                "new": access_facts(new),
                "source": "group_mapping",
            })),
            at: now,
        },
    )
    .await?;
    Ok(())
}

/// Records one `user.update` Audit entry for each access change in one statement.
async fn record_access_updates(
    db: &impl ConnectionTrait,
    audits: &[(i64, &str, MappedAccess, MappedAccess)],
    actor: &Caller,
    ip: Option<&str>,
    now: DateTimeWithTimeZone,
) -> Result<(), DbError> {
    if audits.is_empty() {
        return Ok(());
    }
    let rows: Vec<JsonValue> = audits
        .iter()
        .map(|(user_id, username, old, new)| {
            json!({
                "target": user_id.to_string(),
                "detail": {
                    "name": username,
                    "old": access_facts(old),
                    "new": access_facts(new),
                    "source": "group_mapping",
                },
            })
        })
        .collect();
    let caller = audit::AuditCaller::from(actor);
    let statement = Statement::from_sql_and_values(
        DbBackend::Postgres,
        "INSERT INTO audit_events \
         (at, caller_kind, caller_id, caller_name, client_name, secret_id, action, repo, target, outcome, ip, detail) \
         SELECT $1, $2, $3, $4, $5, $6, 'user.update', NULL, r.target, 'ok', $7, r.detail \
           FROM jsonb_to_recordset($8::jsonb) AS r(target text, detail jsonb)",
        vec![
            Value::from(now),
            Value::from(caller.kind.as_str().to_owned()),
            caller.id.map_or(Value::BigInt(None), Value::from),
            Value::from(caller.name),
            caller.client_name.map_or(Value::String(None), Value::from),
            caller.secret_id.map_or(Value::BigInt(None), Value::from),
            ip.map_or(Value::String(None), |s| Value::from(s.to_owned())),
            Value::from(JsonValue::Array(rows)),
        ],
    );
    db.execute_raw(statement).await?;
    Ok(())
}

/// The placeholder access for a federated User with no matching rule.
#[must_use]
pub fn no_access_placeholder() -> MappedAccess {
    MappedAccess::from_row(NO_ACCESS_LEVEL, false, Vec::new())
}

/// Applies mapped access to one User and audits the change when it differs.
///
/// # Errors
///
/// Returns [`DbError::Database`] when a statement fails.
#[expect(
    clippy::too_many_arguments,
    reason = "the write updates the row, its Repos and one Audit entry"
)]
#[tracing::instrument(target = "flakeradar_otel", name = "apply mapped access", skip_all, fields(db.operation.name = "apply mapped access"))]
pub(crate) async fn apply_mapped_access(
    db: &impl ConnectionTrait,
    user_id: i64,
    username: &str,
    current: &MappedAccess,
    target: &MappedAccess,
    actor: &Caller,
    ip: Option<&str>,
    now: DateTimeWithTimeZone,
) -> Result<(), DbError> {
    if classify_change(current, Some(target)) == AccessChange::Unchanged {
        return Ok(());
    }
    let _ = exec(
        db,
        "UPDATE users SET access_level = $2, all_repos = $3 WHERE id = $1",
        vec![
            Value::from(user_id),
            Value::from(target.access_level.as_str().to_owned()),
            Value::from(target.scope.is_all()),
        ],
    )
    .await?;
    let _ = exec(
        db,
        "DELETE FROM user_repos WHERE user_id = $1",
        vec![Value::from(user_id)],
    )
    .await?;
    for repo in target.scope.repo_names() {
        let _ = exec(
            db,
            "INSERT INTO user_repos (user_id, repo_name) VALUES ($1, $2)",
            vec![Value::from(user_id), Value::from(repo)],
        )
        .await?;
    }
    record_access_update(db, user_id, username, current, target, actor, ip, now).await?;
    Ok(())
}

/// Stores the safe placeholder access and ends the User's connections.
///
/// # Errors
///
/// Returns [`DbError::Database`] when a statement fails.
#[tracing::instrument(target = "flakeradar_otel", name = "apply no access", skip_all, fields(db.operation.name = "apply no access"))]
pub(crate) async fn apply_no_access(
    db: &impl ConnectionTrait,
    user_id: i64,
    username: &str,
    old: &MappedAccess,
    actor: &Caller,
    ip: Option<&str>,
    now: DateTimeWithTimeZone,
) -> Result<(), DbError> {
    let placeholder = no_access_placeholder();
    if *old == placeholder {
        return end_no_access_connections(db, user_id, now).await;
    }
    let _ = exec(
        db,
        "UPDATE users SET access_level = $2, all_repos = $3 WHERE id = $1",
        vec![
            Value::from(user_id),
            Value::from(placeholder.access_level.as_str().to_owned()),
            Value::from(placeholder.scope.is_all()),
        ],
    )
    .await?;
    let _ = exec(
        db,
        "DELETE FROM user_repos WHERE user_id = $1",
        vec![Value::from(user_id)],
    )
    .await?;
    end_no_access_connections(db, user_id, now).await?;
    record_access_update(db, user_id, username, old, &placeholder, actor, ip, now).await?;
    Ok(())
}

async fn end_no_access_connections(
    db: &impl ConnectionTrait,
    user_id: i64,
    now: DateTimeWithTimeZone,
) -> Result<(), DbError> {
    let _ = exec(
        db,
        "DELETE FROM sessions WHERE user_id = $1",
        vec![Value::from(user_id)],
    )
    .await?;
    let _ = oauth::end_grants_for(db, &[user_id], now).await?;
    Ok(())
}
