//! Decides one provider login in one transaction: refuse, link, update or create
//! a session, with the Audit entries that explain the outcome.

// Rust guideline compliant 2026-07-21

use std::collections::BTreeSet;

use chrono::Duration;
use flakeradar_core::auth::{AccessLevel, AuditOutcome, Caller, CallerKind, Scope};
use flakeradar_core::federated::VerifiedIdentity;
use flakeradar_core::group_mapping::{MappedAccess, MappingDecision, MappingRule, evaluate};
use sea_orm::entity::prelude::DateTimeWithTimeZone;
use sea_orm::sqlx::error::Error as SqlxError;
use sea_orm::{
    ConnectionTrait, DbBackend, DbErr, RuntimeErr, Statement, TransactionSession, TransactionTrait,
    Value,
};
use serde_json::{Value as JsonValue, json};

use crate::audit::{self, AuditRecord};
use crate::auth::{
    self, AuthError, SESSION_IDLE_DAYS, SESSION_TOTAL_DAYS, hash_secret, lock_active_admins,
    username_key, validate_username,
};
use crate::error::DbError;
use crate::group_mapping::{self, MAPPING_LOCK_KEY};
use crate::link::{self, LinkClaim};
use crate::oauth;
use crate::sql::{get, one, optional_timestamp, repos_from_json, required_one};

/// How many username candidates a first login tries before refusing.
const USERNAME_ATTEMPTS: u32 = 50;

/// The maximum username length the `users.username` column holds.
const USERNAME_MAX_CHARS: usize = 100;

/// How long a provider login waits for a Group mapping save to release the lock.
///
/// A longer wait answers [`SignInOutcome::Busy`]. A reverse proxy upstream
/// timeout must exceed this wait so the browser receives the busy redirect.
pub const SIGN_IN_LOCK_WAIT: &str = "10s";

/// Why a provider login was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignInRefusal {
    /// The User is disabled in FlakeRadar.
    Disabled,
    /// The link has no matching row.
    LinkUnknown,
    /// The link expired.
    LinkExpired,
    /// The link was already used.
    LinkUsed,
    /// The provider identity belongs to another User.
    IdentityInUse,
    /// No User is linked to this identity.
    UnknownIdentity,
    /// Converting this User would remove the last active local admin.
    LastLocalAdmin,
    /// Rules exist and the provider sent no known group list.
    UnknownGroups,
    /// Rules exist and no rule matches the provider groups.
    NoGroupMatch,
    /// A first login has no usable username claim.
    UsernameMissing,
}

impl SignInRefusal {
    fn action_reason(self) -> &'static str {
        match self {
            Self::Disabled => "disabled",
            Self::LinkUnknown => "link_unknown",
            Self::LinkExpired => "link_expired",
            Self::LinkUsed => "link_used",
            Self::IdentityInUse => "identity_in_use",
            Self::UnknownIdentity => "unknown_identity",
            Self::LastLocalAdmin => "last_local_admin",
            Self::UnknownGroups => "unknown_groups",
            Self::NoGroupMatch => "no_group_match",
            Self::UsernameMissing => "username_missing",
        }
    }

    fn audit_outcome(self) -> AuditOutcome {
        match self {
            Self::Disabled | Self::IdentityInUse | Self::LastLocalAdmin | Self::NoGroupMatch => {
                AuditOutcome::Denied
            }
            Self::LinkUnknown
            | Self::LinkExpired
            | Self::LinkUsed
            | Self::UnknownIdentity
            | Self::UnknownGroups
            | Self::UsernameMissing => AuditOutcome::Failed,
        }
    }
}

/// What one provider login answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SignInOutcome {
    /// A session was created; the value is its cookie secret.
    SignedIn {
        /// The User who signed in.
        user_id: i64,
        /// The new session's cookie secret.
        secret: String,
    },
    /// The login was refused and audited; no link or identity changed.
    Refused(SignInRefusal),
    /// A Group mapping save held the mapping lock longer than the wait allows.
    Busy,
}

/// The browser facts a session records.
#[derive(Debug, Clone, Copy)]
pub struct SignInFacts<'a> {
    /// The client's address.
    pub ip: Option<&'a str>,
    /// The client's `User-Agent`.
    pub user_agent: Option<&'a str>,
    /// The session cookie the request already carried.
    pub previous_secret: Option<&'a str>,
}

struct LockedUser {
    id: i64,
    username: String,
    password_hash: Option<String>,
    disabled: bool,
    current: MappedAccess,
}

fn anonymous_caller(name: Option<&str>) -> Caller {
    let name: String = name
        .unwrap_or_default()
        .chars()
        .filter(|c| !c.is_control())
        .take(100)
        .collect();
    Caller {
        kind: CallerKind::Anonymous,
        id: None,
        name,
        access: AccessLevel::Read,
        scope: Scope::Repos(BTreeSet::new()),
        client_name: None,
        secret_id: None,
    }
}

fn user_caller(user: &LockedUser) -> Caller {
    Caller::user(
        user.id,
        user.username.clone(),
        AccessLevel::Read,
        Scope::all(),
    )
}

fn groups_value(identity: &VerifiedIdentity) -> Value {
    match identity.groups.as_stored() {
        Some(groups) => Value::Json(Some(Box::new(json!(groups)))),
        None => Value::Json(None),
    }
}

async fn lock_user(
    transaction: &impl ConnectionTrait,
    user_id: i64,
) -> Result<Option<LockedUser>, DbError> {
    let Some(row) = one(
        transaction,
        "SELECT u.id, u.username, u.password_hash, u.disabled_at, u.access_level, \
                u.all_repos \
           FROM users u WHERE u.id = $1 FOR UPDATE OF u"
            .to_owned(),
        vec![Value::from(user_id)],
    )
    .await?
    else {
        return Ok(None);
    };
    let access_text: String = get(&row, "access_level")?;
    let access_level =
        AccessLevel::from_wire(&access_text).ok_or_else(|| DbError::UnusableStoredValue {
            column: "access_level",
            what: "one of read, write or admin",
            detail: format!("got '{access_text}'"),
        })?;
    let all_repos: bool = get(&row, "all_repos")?;
    let repos_row = required_one(
        transaction,
        "SELECT COALESCE(jsonb_agg(r.repo_name ORDER BY r.repo_name), '[]'::jsonb) AS repos \
           FROM user_repos r WHERE r.user_id = $1"
            .to_owned(),
        vec![Value::from(user_id)],
        "the User Repo list",
    )
    .await?;
    let repos_json: JsonValue = get(&repos_row, "repos")?;
    let repos = repos_from_json(&repos_json)?;
    Ok(Some(LockedUser {
        id: get(&row, "id")?,
        username: get(&row, "username")?,
        password_hash: get(&row, "password_hash")?,
        disabled: optional_timestamp(&row, "disabled_at")?.is_some(),
        current: MappedAccess::from_row(access_level, all_repos, repos),
    }))
}

async fn identity_owner(
    transaction: &impl ConnectionTrait,
    issuer: &str,
    subject: &str,
    lock: bool,
) -> Result<Option<i64>, DbError> {
    let suffix = if lock { " FOR UPDATE" } else { "" };
    let sql =
        format!("SELECT user_id FROM user_identities WHERE issuer = $1 AND subject = $2{suffix}");
    let row = one(
        transaction,
        sql,
        vec![
            Value::from(issuer.to_owned()),
            Value::from(subject.to_owned()),
        ],
    )
    .await?;
    row.map(|row| get(&row, "user_id")).transpose()
}

async fn record_refusal(
    transaction: &impl ConnectionTrait,
    actor: &Caller,
    ip: Option<&str>,
    refusal: SignInRefusal,
    now: DateTimeWithTimeZone,
) -> Result<(), AuthError> {
    audit::record(
        transaction,
        AuditRecord {
            caller: actor,
            ip,
            action: "login",
            repo: None,
            target: None,
            outcome: refusal.audit_outcome(),
            detail: Some(json!({
                "method": "provider",
                "reason": refusal.action_reason(),
            })),
            at: now,
        },
    )
    .await?;
    Ok(())
}

async fn commit_refusal<T>(
    transaction: T,
    actor: &Caller,
    ip: Option<&str>,
    refusal: SignInRefusal,
    now: DateTimeWithTimeZone,
) -> Result<SignInOutcome, AuthError>
where
    T: ConnectionTrait + TransactionSession,
{
    record_refusal(&transaction, actor, ip, refusal, now).await?;
    transaction.commit().await?;
    Ok(SignInOutcome::Refused(refusal))
}

async fn create_federated_session(
    transaction: &(impl ConnectionTrait + TransactionTrait),
    user_id: i64,
    facts: SignInFacts<'_>,
    now: DateTimeWithTimeZone,
) -> Result<String, AuthError> {
    if let Some(previous) = facts.previous_secret {
        let _ = transaction
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                "DELETE FROM sessions WHERE secret_hash = $1",
                vec![Value::from(hash_secret(previous))],
            ))
            .await?;
    }
    let _ = transaction
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "DELETE FROM sessions WHERE user_id = $1 AND (created_at <= $2 OR last_seen_at <= $3)",
            vec![
                Value::from(user_id),
                Value::from(now - Duration::days(SESSION_TOTAL_DAYS)),
                Value::from(now - Duration::days(SESSION_IDLE_DAYS)),
            ],
        ))
        .await?;
    let (_id, secret) =
        auth::create_session(transaction, user_id, now, facts.ip, facts.user_agent).await?;
    Ok(secret)
}

fn is_lock_timeout(error: &DbErr) -> bool {
    let (DbErr::Conn(runtime) | DbErr::Exec(runtime) | DbErr::Query(runtime)) = error else {
        return false;
    };
    let RuntimeErr::SqlxError(error) = runtime else {
        return false;
    };
    matches!(
        error.as_ref(),
        SqlxError::Database(database)
            if database.code().is_some_and(|code| code.as_ref() == "55P03")
    )
}

fn candidate_username(base: &str, attempt: u32) -> String {
    if attempt == 1 {
        return base.to_owned();
    }
    let suffix = format!("-{attempt}");
    let room = USERNAME_MAX_CHARS.saturating_sub(suffix.chars().count());
    let prefix: String = base.chars().take(room).collect();
    format!("{}{suffix}", prefix.trim_end())
}

async fn store_identity_groups(
    transaction: &impl ConnectionTrait,
    user_id: i64,
    identity: &VerifiedIdentity,
    now: DateTimeWithTimeZone,
) -> Result<(), AuthError> {
    transaction
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "UPDATE user_identities SET groups = $3, updated_at = $4 \
              WHERE user_id = $1 AND issuer = $2 AND subject = $5",
            vec![
                Value::from(user_id),
                Value::from(identity.issuer.clone()),
                groups_value(identity),
                Value::from(now),
                Value::from(identity.subject.clone()),
            ],
        ))
        .await?;
    Ok(())
}

#[expect(
    clippy::too_many_lines,
    reason = "the username loop, savepoint rollback and audit read best in one function"
)]
async fn create_first_login_user(
    transaction: &(impl ConnectionTrait + TransactionTrait),
    identity: &VerifiedIdentity,
    mapped: &MappedAccess,
    actor: &Caller,
    facts: SignInFacts<'_>,
    now: DateTimeWithTimeZone,
) -> Result<Result<(i64, String), SignInRefusal>, AuthError> {
    let Some(raw) = identity.username.as_deref() else {
        return Ok(Err(SignInRefusal::UsernameMissing));
    };
    let Ok(base) = validate_username(raw) else {
        return Ok(Err(SignInRefusal::UsernameMissing));
    };
    let all_repos = mapped.scope.is_all();
    let repos = mapped.scope.repo_names();
    let savepoint = transaction.begin().await?;
    let mut created: Option<(i64, String)> = None;
    for attempt in 1..=USERNAME_ATTEMPTS {
        let username = candidate_username(&base, attempt);
        let key = username_key(&username);
        let row = savepoint
            .query_one_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                "INSERT INTO users \
                 (username, username_key, password_hash, must_change_password, access_level, \
                  all_repos, created_at, created_by_name, last_provider_login_at, last_login_at) \
                 VALUES ($1, $2, NULL, FALSE, $3, $4, $5, 'identity provider', $5, $5) \
                 ON CONFLICT (username_key) DO NOTHING RETURNING id",
                vec![
                    Value::from(username.clone()),
                    Value::from(key),
                    Value::from(mapped.access_level.as_str().to_owned()),
                    Value::from(all_repos),
                    Value::from(now),
                ],
            ))
            .await?;
        if let Some(row) = row {
            created = Some((get(&row, "id")?, username));
            break;
        }
    }
    let Some((user_id, username)) = created else {
        savepoint.rollback().await?;
        return Ok(Err(SignInRefusal::UsernameMissing));
    };
    for repo in &repos {
        let _ = savepoint
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                "INSERT INTO user_repos (user_id, repo_name) VALUES ($1, $2)",
                vec![Value::from(user_id), Value::from(repo.clone())],
            ))
            .await?;
    }
    let identity_insert = savepoint
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "INSERT INTO user_identities \
             (user_id, issuer, subject, groups, created_at, updated_at) \
             VALUES ($1, $2, $3, $4, $5, $5)",
            vec![
                Value::from(user_id),
                Value::from(identity.issuer.clone()),
                Value::from(identity.subject.clone()),
                groups_value(identity),
                Value::from(now),
            ],
        ))
        .await;
    match identity_insert {
        Ok(_) => {}
        Err(error)
            if matches!(
                error.sql_err(),
                Some(sea_orm::SqlErr::UniqueConstraintViolation(_))
            ) =>
        {
            savepoint.rollback().await?;
            return Ok(Err(SignInRefusal::IdentityInUse));
        }
        Err(error) => return Err(AuthError::Database(DbError::Database(error))),
    }
    savepoint.commit().await?;
    audit::record(
        transaction,
        AuditRecord {
            caller: actor,
            ip: facts.ip,
            action: "user.create",
            repo: None,
            target: Some(&user_id.to_string()),
            outcome: AuditOutcome::Ok,
            detail: Some(json!({
                "access_level": mapped.access_level.as_str(),
                "all_repos": all_repos,
                "repos": &repos,
                "name": username,
                "login_method": "federated",
                "provider_username": raw,
            })),
            at: now,
        },
    )
    .await?;
    let secret = create_federated_session(transaction, user_id, facts, now).await?;
    Ok(Ok((user_id, secret)))
}

/// Applies one verified provider identity and starts a session on success.
///
/// The link or identity row is read without a lock to find the User; any link
/// conversion locks the active local admins first, then the User row, then the
/// link or identity row. The shared mapping lock keeps a save from interleaving,
/// and a save holds it exclusively while it rewrites the rules and Users.
///
/// # Errors
///
/// Returns [`AuthError::Database`] when a statement fails.
pub async fn sign_in(
    db: &(impl ConnectionTrait + TransactionTrait),
    identity: &VerifiedIdentity,
    link: Option<i64>,
    facts: SignInFacts<'_>,
    now: DateTimeWithTimeZone,
) -> Result<SignInOutcome, AuthError> {
    sign_in_with_wait(db, identity, link, facts, now, SIGN_IN_LOCK_WAIT).await
}

/// [`sign_in`] with an explicit mapping-lock wait, such as `"10s"` or `"200ms"`.
///
/// # Errors
///
/// Returns [`AuthError::Database`] when a statement fails.
#[expect(
    clippy::too_many_lines,
    reason = "the transaction's lock order and commit branches read best in one function"
)]
pub async fn sign_in_with_wait(
    db: &(impl ConnectionTrait + TransactionTrait),
    identity: &VerifiedIdentity,
    link: Option<i64>,
    facts: SignInFacts<'_>,
    now: DateTimeWithTimeZone,
    wait: &str,
) -> Result<SignInOutcome, AuthError> {
    let transaction = db.begin().await?;
    let _ = transaction
        .query_one_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "SELECT set_config('lock_timeout', $1, true)",
            vec![Value::from(wait.to_owned())],
        ))
        .await?;
    let lock = transaction
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "SELECT pg_advisory_xact_lock_shared($1)",
            vec![Value::from(MAPPING_LOCK_KEY)],
        ))
        .await;
    if let Err(error) = lock {
        if is_lock_timeout(&error) {
            transaction.rollback().await?;
            return Ok(SignInOutcome::Busy);
        }
        return Err(AuthError::Database(DbError::Database(error)));
    }
    let rules: Vec<MappingRule> = group_mapping::list_rules(&transaction).await?;

    let has_link = link.is_some();
    let linked_user = match link {
        Some(link_id) => {
            if let Some(row) = link::peek(&transaction, link_id).await? {
                Some(row.user_id)
            } else {
                let actor = anonymous_caller(identity.username.as_deref());
                return commit_refusal(
                    transaction,
                    &actor,
                    facts.ip,
                    SignInRefusal::LinkUnknown,
                    now,
                )
                .await;
            }
        }
        None => None,
    };
    let identity_user = if has_link {
        None
    } else {
        identity_owner(&transaction, &identity.issuer, &identity.subject, false).await?
    };
    let Some(user_id) = linked_user.or(identity_user) else {
        let actor = anonymous_caller(identity.username.as_deref());
        return match evaluate(&rules, &identity.groups) {
            MappingDecision::NoRules => {
                commit_refusal(
                    transaction,
                    &actor,
                    facts.ip,
                    SignInRefusal::UnknownIdentity,
                    now,
                )
                .await
            }
            MappingDecision::UnknownGroups => {
                commit_refusal(
                    transaction,
                    &actor,
                    facts.ip,
                    SignInRefusal::UnknownGroups,
                    now,
                )
                .await
            }
            MappingDecision::NoMatch => {
                commit_refusal(
                    transaction,
                    &actor,
                    facts.ip,
                    SignInRefusal::NoGroupMatch,
                    now,
                )
                .await
            }
            MappingDecision::Access(mapped) => {
                match create_first_login_user(&transaction, identity, &mapped, &actor, facts, now)
                    .await?
                {
                    Err(refusal) => {
                        commit_refusal(transaction, &actor, facts.ip, refusal, now).await
                    }
                    Ok((user_id, secret)) => {
                        audit::record(
                            &transaction,
                            AuditRecord {
                                caller: &actor,
                                ip: facts.ip,
                                action: "login",
                                repo: None,
                                target: None,
                                outcome: AuditOutcome::Ok,
                                detail: Some(json!({ "method": "provider" })),
                                at: now,
                            },
                        )
                        .await?;
                        transaction.commit().await?;
                        Ok(SignInOutcome::SignedIn { user_id, secret })
                    }
                }
            }
        };
    };

    // Admin paths lock active admins before the target User row; a link login
    // takes the same order before it may convert a local admin.
    let active_admins = if has_link {
        Some(lock_active_admins(&transaction).await?)
    } else {
        None
    };
    let Some(current) = lock_user(&transaction, user_id).await? else {
        let actor = anonymous_caller(identity.username.as_deref());
        let refusal = if has_link {
            SignInRefusal::LinkUnknown
        } else {
            SignInRefusal::UnknownIdentity
        };
        return commit_refusal(transaction, &actor, facts.ip, refusal, now).await;
    };
    let actor = user_caller(&current);

    if current.disabled {
        return commit_refusal(transaction, &actor, facts.ip, SignInRefusal::Disabled, now).await;
    }

    let Some(link_id) = link else {
        // Known identity: the row must still name this User.
        let owner = identity_owner(&transaction, &identity.issuer, &identity.subject, true).await?;
        if owner != Some(user_id) {
            return commit_refusal(
                transaction,
                &actor,
                facts.ip,
                SignInRefusal::UnknownIdentity,
                now,
            )
            .await;
        }
        let decision = evaluate(&rules, &identity.groups);
        if matches!(decision, MappingDecision::UnknownGroups) {
            return commit_refusal(
                transaction,
                &actor,
                facts.ip,
                SignInRefusal::UnknownGroups,
                now,
            )
            .await;
        }
        if matches!(decision, MappingDecision::NoMatch) {
            store_identity_groups(&transaction, user_id, identity, now).await?;
            group_mapping::apply_no_access(
                &transaction,
                user_id,
                &current.username,
                &current.current,
                &actor,
                facts.ip,
                now,
            )
            .await?;
            return commit_refusal(
                transaction,
                &actor,
                facts.ip,
                SignInRefusal::NoGroupMatch,
                now,
            )
            .await;
        }
        store_identity_groups(&transaction, user_id, identity, now).await?;
        transaction
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                "UPDATE users SET last_provider_login_at = $2, last_login_at = $2 WHERE id = $1",
                vec![Value::from(user_id), Value::from(now)],
            ))
            .await?;
        if let MappingDecision::Access(mapped) = decision {
            group_mapping::apply_mapped_access(
                &transaction,
                user_id,
                &current.username,
                &current.current,
                &mapped,
                &actor,
                facts.ip,
                now,
            )
            .await?;
        }
        let secret = create_federated_session(&transaction, user_id, facts, now).await?;
        audit::record(
            &transaction,
            AuditRecord {
                caller: &actor,
                ip: facts.ip,
                action: "login",
                repo: None,
                target: None,
                outcome: AuditOutcome::Ok,
                detail: Some(json!({ "method": "provider" })),
                at: now,
            },
        )
        .await?;
        transaction.commit().await?;
        return Ok(SignInOutcome::SignedIn { user_id, secret });
    };

    // Link path: claim under lock without stamping, refuse without spending.
    let claim = link::claim(&transaction, link_id, now).await?;
    let link_row = match claim {
        LinkClaim::Claimed(row) if row.user_id == user_id => row,
        LinkClaim::Used => {
            return commit_refusal(transaction, &actor, facts.ip, SignInRefusal::LinkUsed, now)
                .await;
        }
        LinkClaim::Expired => {
            return commit_refusal(
                transaction,
                &actor,
                facts.ip,
                SignInRefusal::LinkExpired,
                now,
            )
            .await;
        }
        LinkClaim::Unknown | LinkClaim::Claimed(_) => {
            return commit_refusal(
                transaction,
                &actor,
                facts.ip,
                SignInRefusal::LinkUnknown,
                now,
            )
            .await;
        }
    };
    let decision = evaluate(&rules, &identity.groups);
    if matches!(decision, MappingDecision::UnknownGroups) {
        return commit_refusal(
            transaction,
            &actor,
            facts.ip,
            SignInRefusal::UnknownGroups,
            now,
        )
        .await;
    }
    if matches!(decision, MappingDecision::NoMatch) {
        return commit_refusal(
            transaction,
            &actor,
            facts.ip,
            SignInRefusal::NoGroupMatch,
            now,
        )
        .await;
    }
    let other_owner =
        identity_owner(&transaction, &identity.issuer, &identity.subject, true).await?;
    if other_owner.is_some_and(|owner| owner != user_id) {
        return commit_refusal(
            transaction,
            &actor,
            facts.ip,
            SignInRefusal::IdentityInUse,
            now,
        )
        .await;
    }
    let converting = current.password_hash.is_some();
    let was_local_admin = converting && current.current.access_level.is_admin();
    if was_local_admin
        && active_admins
            .as_ref()
            .is_some_and(|admins| admins.iter().all(|id| *id == user_id))
    {
        return commit_refusal(
            transaction,
            &actor,
            facts.ip,
            SignInRefusal::LastLocalAdmin,
            now,
        )
        .await;
    }

    // Clear a password before writing an identity, and remove an old identity
    // before writing the replacement (the trigger checks both directions). The
    // savepoint rolls all of it back when a concurrent login inserted the same
    // identity first.
    let identity_write = transaction.begin().await?;
    if converting {
        identity_write
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                "UPDATE users SET password_hash = NULL, must_change_password = FALSE WHERE id = $1",
                vec![Value::from(user_id)],
            ))
            .await?;
    }
    let had_identity = one(
        &identity_write,
        "SELECT 1 AS found FROM user_identities WHERE user_id = $1".to_owned(),
        vec![Value::from(user_id)],
    )
    .await?
    .is_some();
    identity_write
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "DELETE FROM user_identities WHERE user_id = $1",
            vec![Value::from(user_id)],
        ))
        .await?;
    let identity_insert = identity_write
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "INSERT INTO user_identities \
             (user_id, issuer, subject, groups, created_at, updated_at) \
             VALUES ($1, $2, $3, $4, $5, $5)",
            vec![
                Value::from(user_id),
                Value::from(identity.issuer.clone()),
                Value::from(identity.subject.clone()),
                groups_value(identity),
                Value::from(now),
            ],
        ))
        .await;
    match identity_insert {
        Ok(_) => identity_write.commit().await?,
        Err(error)
            if matches!(
                error.sql_err(),
                Some(sea_orm::SqlErr::UniqueConstraintViolation(_))
            ) =>
        {
            identity_write.rollback().await?;
            return commit_refusal(
                transaction,
                &actor,
                facts.ip,
                SignInRefusal::IdentityInUse,
                now,
            )
            .await;
        }
        Err(error) => return Err(AuthError::Database(DbError::Database(error))),
    }

    if converting {
        let _ = transaction
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                "DELETE FROM user_totp WHERE user_id = $1",
                vec![Value::from(user_id)],
            ))
            .await?;
        let _ = transaction
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                "DELETE FROM recovery_codes WHERE user_id = $1",
                vec![Value::from(user_id)],
            ))
            .await?;
        let _ = transaction
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                "DELETE FROM totp_failures WHERE user_id = $1",
                vec![Value::from(user_id)],
            ))
            .await?;
        let _ = transaction
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                "DELETE FROM login_tickets WHERE user_id = $1",
                vec![Value::from(user_id)],
            ))
            .await?;
    }
    let _ = transaction
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "DELETE FROM sessions WHERE user_id = $1",
            vec![Value::from(user_id)],
        ))
        .await?;
    let _ = oauth::end_grants(&transaction, user_id, now).await?;
    if let MappingDecision::Access(mapped) = &decision {
        group_mapping::apply_mapped_access(
            &transaction,
            user_id,
            &current.username,
            &current.current,
            mapped,
            &actor,
            facts.ip,
            now,
        )
        .await?;
    }
    if !link::mark_used(&transaction, link_row.id, now).await? {
        transaction.rollback().await?;
        return Err(AuthError::Database(DbError::Database(DbErr::Custom(
            "a claimed link was already spent".to_owned(),
        ))));
    }
    transaction
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "UPDATE users SET last_provider_login_at = $2, last_login_at = $2 WHERE id = $1",
            vec![Value::from(user_id), Value::from(now)],
        ))
        .await?;
    let session_secret = create_federated_session(&transaction, user_id, facts, now).await?;
    audit::record(
        &transaction,
        AuditRecord {
            caller: &actor,
            ip: facts.ip,
            action: "link.use",
            repo: None,
            target: Some(&user_id.to_string()),
            outcome: AuditOutcome::Ok,
            detail: Some(json!({ "replaced": had_identity })),
            at: now,
        },
    )
    .await?;
    if converting {
        audit::record(
            &transaction,
            AuditRecord {
                caller: &actor,
                ip: facts.ip,
                action: "user.convert",
                repo: None,
                target: Some(&user_id.to_string()),
                outcome: AuditOutcome::Ok,
                detail: Some(
                    json!({ "name": current.username, "from": "local", "to": "federated" }),
                ),
                at: now,
            },
        )
        .await?;
    }
    audit::record(
        &transaction,
        AuditRecord {
            caller: &actor,
            ip: facts.ip,
            action: "login",
            repo: None,
            target: None,
            outcome: AuditOutcome::Ok,
            detail: Some(json!({ "method": "provider" })),
            at: now,
        },
    )
    .await?;
    transaction.commit().await?;
    Ok(SignInOutcome::SignedIn {
        user_id,
        secret: session_secret,
    })
}

#[cfg(test)]
mod tests {
    //! Error classification needs driver failures no statement of ours raises, so
    //! the arms are checked against the errors a driver reports.

    use sea_orm::sqlx::error::Error as SqlxError;
    use sea_orm::{DbErr, RuntimeErr};

    use super::is_lock_timeout;

    #[test]
    fn only_a_lock_timeout_sqlstate_is_a_lock_timeout() {
        assert!(!is_lock_timeout(&DbErr::RecordNotFound(
            "missing".to_owned()
        )));
        assert!(!is_lock_timeout(&DbErr::Custom("other".to_owned())));
        assert!(!is_lock_timeout(&DbErr::Query(RuntimeErr::Internal(
            "the driver gave up".to_owned()
        ))));
        assert!(!is_lock_timeout(&DbErr::Exec(RuntimeErr::SqlxError(
            SqlxError::RowNotFound.into()
        ))));
        assert!(!is_lock_timeout(&DbErr::Exec(RuntimeErr::SqlxError(
            SqlxError::Protocol("55P03".to_owned()).into()
        ))));
    }
}
