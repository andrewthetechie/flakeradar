//! Decides one provider login in one transaction: refuse, link, update or create
//! a session, with the Audit entries that explain the outcome.

// Rust guideline compliant 2026-07-21

use std::collections::BTreeSet;

use chrono::Duration;
use flakeradar_core::auth::{AccessLevel, AuditOutcome, Caller, CallerKind, Scope};
use flakeradar_core::federated::VerifiedIdentity;
use sea_orm::entity::prelude::DateTimeWithTimeZone;
use sea_orm::{ConnectionTrait, DbBackend, Statement, TransactionSession, TransactionTrait, Value};
use serde_json::json;

use crate::audit::{self, AuditRecord};
use crate::auth::{
    self, AuthError, SESSION_IDLE_DAYS, SESSION_TOTAL_DAYS, hash_secret, lock_active_admins,
};
use crate::error::DbError;
use crate::link::{self, LinkClaim};
use crate::oauth;
use crate::sql::{get, one, optional_timestamp};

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
        }
    }

    fn audit_outcome(self) -> AuditOutcome {
        match self {
            Self::Disabled | Self::IdentityInUse | Self::LastLocalAdmin => AuditOutcome::Denied,
            Self::LinkUnknown | Self::LinkExpired | Self::LinkUsed | Self::UnknownIdentity => {
                AuditOutcome::Failed
            }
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
    access_level: String,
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
        "SELECT id, username, password_hash, disabled_at, access_level \
           FROM users WHERE id = $1 FOR UPDATE"
            .to_owned(),
        vec![Value::from(user_id)],
    )
    .await?
    else {
        return Ok(None);
    };
    Ok(Some(LockedUser {
        id: get(&row, "id")?,
        username: get(&row, "username")?,
        password_hash: get(&row, "password_hash")?,
        disabled: optional_timestamp(&row, "disabled_at")?.is_some(),
        access_level: get(&row, "access_level")?,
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

/// Applies one verified provider identity and starts a session on success.
///
/// The link or identity row is read without a lock to find the User; any link
/// conversion locks the active local admins first, then the User row, then the
/// link or identity row. A refusal commits its Audit entry but leaves the link
/// and identity unchanged.
///
/// # Errors
///
/// Returns [`AuthError::Database`] when a statement fails.
#[expect(
    clippy::too_many_lines,
    reason = "the transaction's lock order and commit branches read best in one function"
)]
pub async fn sign_in(
    db: &(impl ConnectionTrait + TransactionTrait),
    identity: &VerifiedIdentity,
    link: Option<i64>,
    facts: SignInFacts<'_>,
    now: DateTimeWithTimeZone,
) -> Result<SignInOutcome, AuthError> {
    let transaction = db.begin().await?;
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
        return commit_refusal(
            transaction,
            &actor,
            facts.ip,
            SignInRefusal::UnknownIdentity,
            now,
        )
        .await;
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
        transaction
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                "UPDATE users SET last_provider_login_at = $2, last_login_at = $2 WHERE id = $1",
                vec![Value::from(user_id), Value::from(now)],
            ))
            .await?;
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
    let was_local_admin = converting && current.access_level == "admin";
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
    // before writing the replacement (the trigger checks both directions).
    if converting {
        transaction
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                "UPDATE users SET password_hash = NULL, must_change_password = FALSE WHERE id = $1",
                vec![Value::from(user_id)],
            ))
            .await?;
    }
    let had_identity = one(
        &transaction,
        "SELECT 1 AS found FROM user_identities WHERE user_id = $1".to_owned(),
        vec![Value::from(user_id)],
    )
    .await?
    .is_some();
    transaction
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "DELETE FROM user_identities WHERE user_id = $1",
            vec![Value::from(user_id)],
        ))
        .await?;
    transaction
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
        .await?;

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
    if !link::mark_used(&transaction, link_row.id, now).await? {
        transaction.rollback().await?;
        return Err(AuthError::Database(DbError::Database(
            sea_orm::DbErr::Custom("a claimed link was already spent".to_owned()),
        )));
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
