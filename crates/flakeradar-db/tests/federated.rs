//! The federated sign-in transaction: link use, refusals that keep the link,
//! identity ownership, local-admin protection and concurrent finishes.

// Rust guideline compliant 2026-07-21

#![expect(
    clippy::expect_used,
    clippy::panic,
    reason = "a test fails loudly when the transaction answers the wrong outcome"
)]

use flakeradar_core::auth::Caller;
use flakeradar_core::federated::{Groups, VerifiedIdentity};
use flakeradar_db::auth::{self as db_auth, AuthError, NewUser};
use flakeradar_db::federated::{self, SignInFacts, SignInOutcome, SignInRefusal};
use flakeradar_db::link;
use flakeradar_db::{DbSettings, connect_session};
use flakeradar_test_support::{FIXTURE_INSTANT, TestDb, database_name, wait_until};
use sea_orm::{ConnectionTrait, Statement, TransactionTrait};

async fn local_user(db: &TestDb, name: &str, admin: bool) -> i64 {
    let new = NewUser {
        username: name.to_owned(),
        password: "correct-horse-1!".to_owned(),
        access_level: if admin {
            flakeradar_core::auth::AccessLevel::Admin
        } else {
            flakeradar_core::auth::AccessLevel::Read
        },
        all_repos: true,
        repos: Vec::new(),
        must_change_password: false,
        created_by: "test".to_owned(),
    };
    db_auth::create_user(
        db.connection(),
        &new,
        &Caller::cli(),
        None,
        FIXTURE_INSTANT.fixed_offset(),
    )
    .await
    .expect("a local User")
    .id
}

async fn pending_user(db: &TestDb, name: &str) -> i64 {
    db.connection()
        .execute_unprepared(&format!(
            "INSERT INTO users \
             (username, username_key, password_hash, access_level, all_repos, created_at, created_by_name) \
             VALUES ('{name}', '{name}', NULL, 'read', true, now(), 'test')"
        ))
        .await
        .expect("a pending User");
    let row = db
        .connection()
        .query_one_raw(Statement::from_string(
            sea_orm::DbBackend::Postgres,
            format!("SELECT id FROM users WHERE username_key = '{name}'"),
        ))
        .await
        .expect("the User is read")
        .expect("one row");
    row.try_get("", "id").expect("an id")
}

fn identity(subject: &str) -> VerifiedIdentity {
    VerifiedIdentity {
        issuer: "https://issuer.example".to_owned(),
        subject: subject.to_owned(),
        username: Some("ada".to_owned()),
        groups: Groups::Known(vec!["team".to_owned()]),
    }
}

fn facts() -> SignInFacts<'static> {
    SignInFacts {
        ip: Some("127.0.0.1"),
        user_agent: Some("federated-test"),
        previous_secret: None,
    }
}

async fn make_link(
    db: &TestDb,
    user_id: i64,
    secret: &str,
    now: chrono::DateTime<chrono::FixedOffset>,
) -> i64 {
    link::create(db.connection(), user_id, secret, &Caller::cli(), None, now)
        .await
        .expect("a link");
    link::preview(db.connection(), secret, now)
        .await
        .expect("preview")
        .expect("a live link")
        .link_id
}

#[tokio::test]
async fn a_refused_link_login_keeps_the_link_and_a_later_login_spends_it() {
    let db = TestDb::new().await.expect("a test database");
    let user_id = local_user(&db, "pending", false).await;
    let now = FIXTURE_INSTANT.fixed_offset();
    let link_id = make_link(&db, user_id, "link-secret", now).await;
    db.connection()
        .execute_unprepared("UPDATE users SET disabled_at = now()")
        .await
        .expect("disabled");

    let refused = federated::sign_in(
        db.connection(),
        &identity("sub-1"),
        Some(link_id),
        facts(),
        now,
    )
    .await
    .expect("a verdict");
    assert_eq!(refused, SignInOutcome::Refused(SignInRefusal::Disabled));
    assert!(
        link::preview(db.connection(), "link-secret", now)
            .await
            .expect("preview")
            .is_some(),
        "a refused login does not use up the link"
    );

    db.connection()
        .execute_unprepared("UPDATE users SET disabled_at = NULL")
        .await
        .expect("enabled");
    let signed_in = federated::sign_in(
        db.connection(),
        &identity("sub-1"),
        Some(link_id),
        facts(),
        now,
    )
    .await
    .expect("a verdict");
    assert!(matches!(signed_in, SignInOutcome::SignedIn { user_id: id, .. } if id == user_id));
    assert_eq!(
        link::preview(db.connection(), "link-secret", now)
            .await
            .expect("preview after use"),
        None
    );
    let row = db
        .connection()
        .query_one_raw(Statement::from_string(
            sea_orm::DbBackend::Postgres,
            format!(
                "SELECT count(*) AS total FROM audit_events \
                  WHERE action IN ('link.use', 'user.convert') AND target = '{user_id}'"
            ),
        ))
        .await
        .expect("audit read")
        .expect("one row");
    assert_eq!(row.try_get::<i64>("", "total").expect("total"), 2);

    let login = db
        .connection()
        .query_one_raw(Statement::from_string(
            sea_orm::DbBackend::Postgres,
            "SELECT count(*) AS total FROM audit_events \
              WHERE action = 'login' AND outcome = 'ok' AND detail ->> 'method' = 'provider'"
                .to_owned(),
        ))
        .await
        .expect("audit read")
        .expect("one row");
    assert_eq!(login.try_get::<i64>("", "total").expect("total"), 1);
}

#[tokio::test]
async fn a_claimed_link_that_cannot_be_spent_rolls_the_login_back() {
    let db = TestDb::new().await.expect("a test database");
    let user_id = pending_user(&db, "pending").await;
    let now = FIXTURE_INSTANT.fixed_offset();
    let link_id = make_link(&db, user_id, "link-secret", now).await;
    db.connection()
        .execute_unprepared(
            "CREATE FUNCTION skip_link_use() RETURNS trigger LANGUAGE plpgsql AS $$ \
             BEGIN RETURN NULL; END; $$; \
             CREATE TRIGGER skip_link_use BEFORE UPDATE ON user_login_links \
             FOR EACH ROW EXECUTE FUNCTION skip_link_use();",
        )
        .await
        .expect("the link update blocker installs");

    let result = federated::sign_in(
        db.connection(),
        &identity("sub-1"),
        Some(link_id),
        facts(),
        now,
    )
    .await;
    assert!(
        matches!(result, Err(AuthError::Database(_))),
        "a link that was not spent fails the login: {result:?}"
    );
    let identities = db
        .connection()
        .query_one_raw(Statement::from_string(
            sea_orm::DbBackend::Postgres,
            "SELECT count(*) AS total FROM user_identities".to_owned(),
        ))
        .await
        .expect("identity count")
        .expect("one row")
        .try_get::<i64>("", "total")
        .expect("total");
    assert_eq!(identities, 0, "the rolled-back login writes no identity");
    assert!(
        link::preview(db.connection(), "link-secret", now)
            .await
            .expect("preview")
            .is_some(),
        "the rolled-back login leaves the link live"
    );
}

#[tokio::test]
async fn an_identity_store_failure_fails_the_login_without_consuming_the_link() {
    let db = TestDb::new().await.expect("a test database");
    let user_id = local_user(&db, "ada", false).await;
    let now = FIXTURE_INSTANT.fixed_offset();
    let link_id = make_link(&db, user_id, "link-secret", now).await;
    db.connection()
        .execute_unprepared(
            "CREATE FUNCTION refuse_identity_insert() RETURNS trigger LANGUAGE plpgsql AS $$ \
             BEGIN RAISE EXCEPTION 'the identity store is broken' USING ERRCODE = 'check_violation'; \
             END; $$; \
             CREATE TRIGGER refuse_identity_insert BEFORE INSERT ON user_identities \
             FOR EACH ROW EXECUTE FUNCTION refuse_identity_insert();",
        )
        .await
        .expect("the identity write blocker installs");

    let result = federated::sign_in(
        db.connection(),
        &identity("sub-broken"),
        Some(link_id),
        facts(),
        now,
    )
    .await;
    assert!(
        matches!(result, Err(AuthError::Database(_))),
        "a non-conflict identity write failure fails the login: {result:?}"
    );
    let identities = db
        .connection()
        .query_one_raw(Statement::from_string(
            sea_orm::DbBackend::Postgres,
            "SELECT count(*) AS total FROM user_identities".to_owned(),
        ))
        .await
        .expect("identity count")
        .expect("one row")
        .try_get::<i64>("", "total")
        .expect("total");
    assert_eq!(identities, 0, "the failed login writes no identity");
    let local = db
        .connection()
        .query_one_raw(Statement::from_string(
            sea_orm::DbBackend::Postgres,
            format!("SELECT password_hash IS NOT NULL AS local FROM users WHERE id = {user_id}"),
        ))
        .await
        .expect("user read")
        .expect("one row")
        .try_get::<bool>("", "local")
        .expect("local");
    assert!(local, "the failed conversion keeps the password");
    assert!(
        link::preview(db.connection(), "link-secret", now)
            .await
            .expect("preview")
            .is_some(),
        "the failed login leaves the link live"
    );
}

#[tokio::test]
async fn an_unknown_identity_is_refused_and_told_to_ask_an_admin() {
    let db = TestDb::new().await.expect("a test database");
    let now = FIXTURE_INSTANT.fixed_offset();
    let outcome = federated::sign_in(db.connection(), &identity("nobody"), None, facts(), now)
        .await
        .expect("a verdict");
    assert_eq!(
        outcome,
        SignInOutcome::Refused(SignInRefusal::UnknownIdentity)
    );
    let row = db
        .connection()
        .query_one_raw(Statement::from_string(
            sea_orm::DbBackend::Postgres,
            "SELECT count(*) AS total FROM audit_events \
              WHERE action = 'login' AND outcome = 'failed' \
                AND detail ->> 'reason' = 'unknown_identity'"
                .to_owned(),
        ))
        .await
        .expect("audit read")
        .expect("one row");
    assert_eq!(row.try_get::<i64>("", "total").expect("total"), 1);
}

#[tokio::test]
async fn a_known_identity_updates_groups_and_creates_a_session() {
    let db = TestDb::new().await.expect("a test database");
    let user_id = pending_user(&db, "ada").await;
    let now = FIXTURE_INSTANT.fixed_offset();
    let link_id = make_link(&db, user_id, "link", now).await;
    federated::sign_in(
        db.connection(),
        &identity("sub-1"),
        Some(link_id),
        facts(),
        now,
    )
    .await
    .expect("first sign in");
    let later = now + chrono::Duration::hours(1);
    let mut updated = identity("sub-1");
    updated.groups = Groups::Known(vec!["new-team".to_owned()]);
    let outcome = federated::sign_in(db.connection(), &updated, None, facts(), later)
        .await
        .expect("second sign in");
    let secret = match outcome {
        SignInOutcome::SignedIn {
            user_id: id,
            secret,
        } => {
            assert_eq!(id, user_id);
            secret
        }
        SignInOutcome::Refused(refused) => panic!("expected SignedIn, got {refused:?}"),
        SignInOutcome::Busy => panic!("expected SignedIn, got Busy"),
    };
    assert!(
        flakeradar_db::login::session_id(db.connection(), &secret)
            .await
            .expect("session lookup")
            .is_some()
    );
    let row = db
        .connection()
        .query_one_raw(Statement::from_string(
            sea_orm::DbBackend::Postgres,
            format!("SELECT groups::text AS groups FROM user_identities WHERE user_id = {user_id}"),
        ))
        .await
        .expect("identity read")
        .expect("one row");
    let groups: String = row.try_get("", "groups").expect("groups");
    assert!(groups.contains("new-team"), "{groups}");
}

#[tokio::test]
async fn an_identity_owned_by_another_user_refuses_the_link_without_conversion() {
    let db = TestDb::new().await.expect("a test database");
    let first = local_user(&db, "first", false).await;
    let second = local_user(&db, "second", false).await;
    let now = FIXTURE_INSTANT.fixed_offset();
    let first_link = make_link(&db, first, "link-first", now).await;
    let second_link = make_link(&db, second, "link-second", now).await;
    federated::sign_in(
        db.connection(),
        &identity("shared"),
        Some(first_link),
        facts(),
        now,
    )
    .await
    .expect("first linked");
    let refused = federated::sign_in(
        db.connection(),
        &identity("shared"),
        Some(second_link),
        facts(),
        now,
    )
    .await
    .expect("second verdict");
    assert_eq!(
        refused,
        SignInOutcome::Refused(SignInRefusal::IdentityInUse)
    );
    let row = db
        .connection()
        .query_one_raw(Statement::from_string(
            sea_orm::DbBackend::Postgres,
            format!("SELECT password_hash IS NOT NULL AS local FROM users WHERE id = {second}"),
        ))
        .await
        .expect("user read")
        .expect("one row");
    assert!(row.try_get::<bool>("", "local").expect("local"));
    assert!(
        link::preview(db.connection(), "link-second", now)
            .await
            .expect("preview")
            .is_some()
    );
}

#[tokio::test]
async fn the_last_local_admin_cannot_be_converted_by_link() {
    let db = TestDb::new().await.expect("a test database");
    let admin = local_user(&db, "root", true).await;
    db.connection()
        .execute_unprepared(
            "INSERT INTO users \
             (username, username_key, password_hash, access_level, all_repos, created_at, created_by_name) \
             VALUES ('fed-root', 'fed-root', NULL, 'admin', true, now(), 'test')",
        )
        .await
        .expect("a federated admin");
    db.connection()
        .execute_unprepared(
            "INSERT INTO user_identities (user_id, issuer, subject, groups, created_at, updated_at) \
             SELECT id, 'https://issuer.example', 'fed-root-sub', NULL, now(), now() \
               FROM users WHERE username_key = 'fed-root'",
        )
        .await
        .expect("identity");
    let now = FIXTURE_INSTANT.fixed_offset();
    let admin_link = make_link(&db, admin, "admin-link", now).await;
    let refused = federated::sign_in(
        db.connection(),
        &identity("root-sub"),
        Some(admin_link),
        facts(),
        now,
    )
    .await
    .expect("verdict");
    assert_eq!(
        refused,
        SignInOutcome::Refused(SignInRefusal::LastLocalAdmin)
    );
    assert!(
        link::preview(db.connection(), "admin-link", now)
            .await
            .expect("preview")
            .is_some()
    );

    let _second_admin = local_user(&db, "root2", true).await;
    let signed_in = federated::sign_in(
        db.connection(),
        &identity("root-sub"),
        Some(admin_link),
        facts(),
        now,
    )
    .await
    .expect("verdict");
    assert!(matches!(signed_in, SignInOutcome::SignedIn { .. }));
}

#[tokio::test]
async fn two_logins_with_one_link_have_one_winner() {
    let db = TestDb::new().await.expect("a test database");
    let user = pending_user(&db, "p").await;
    let now = FIXTURE_INSTANT.fixed_offset();
    let link_id = make_link(&db, user, "once", now).await;
    let who = identity("sub");
    let first = federated::sign_in(db.connection(), &who, Some(link_id), facts(), now);
    let second = federated::sign_in(db.connection(), &who, Some(link_id), facts(), now);
    let (left, right) = tokio::join!(first, second);
    let left = left.expect("no database error");
    let right = right.expect("no database error");
    let winners = [&left, &right]
        .into_iter()
        .filter(|outcome| matches!(outcome, SignInOutcome::SignedIn { .. }))
        .count();
    assert_eq!(winners, 1, "{left:?} {right:?}");
}

#[tokio::test]
async fn concurrent_admin_changes_serialize_with_sign_in() {
    for action in ["delete", "disable", "replace"] {
        let db = TestDb::new().await.expect("a test database");
        let user = local_user(&db, "target", false).await;
        let now = FIXTURE_INSTANT.fixed_offset();
        let link_id = make_link(&db, user, "link", now).await;
        let who = identity("sub");
        let sign_in = federated::sign_in(db.connection(), &who, Some(link_id), facts(), now);
        let admin = async {
            match action {
                "delete" => {
                    db_auth::delete_user(db.connection(), user, &Caller::cli(), None, now).await
                }
                "disable" => {
                    db_auth::disable_user(db.connection(), user, &Caller::cli(), None, now)
                        .await
                        .map(|_| ())
                }
                _ => link::create(db.connection(), user, "new-link", &Caller::cli(), None, now)
                    .await
                    .map(|_| ()),
            }
        };
        let (signed, admin) = tokio::join!(sign_in, admin);
        let signed = signed.expect("no database error from sign-in");
        assert!(
            admin.is_ok() || matches!(admin, Err(AuthError::NotFound(_))),
            "{action}: {admin:?}"
        );
        let _ = (signed, admin);
    }
}

#[tokio::test]
async fn a_federated_admin_does_not_count_as_a_local_admin() {
    let db = TestDb::new().await.expect("a test database");
    let local_admin = local_user(&db, "local-root", true).await;
    db.connection()
        .execute_unprepared(
            "INSERT INTO users \
             (username, username_key, password_hash, access_level, all_repos, created_at, created_by_name) \
             VALUES ('fed-root', 'fed-root', NULL, 'admin', true, now(), 'test')",
        )
        .await
        .expect("a federated admin");
    db.connection()
        .execute_unprepared(
            "INSERT INTO user_identities (user_id, issuer, subject, groups, created_at, updated_at) \
             SELECT id, 'https://issuer.example', 'fed-root-sub', NULL, now(), now() \
               FROM users WHERE username_key = 'fed-root'",
        )
        .await
        .expect("identity");
    let now = FIXTURE_INSTANT.fixed_offset();
    let admin_link = make_link(&db, local_admin, "admin-link", now).await;
    let refused = federated::sign_in(
        db.connection(),
        &identity("admin-sub"),
        Some(admin_link),
        facts(),
        now,
    )
    .await
    .expect("verdict");
    assert_eq!(
        refused,
        SignInOutcome::Refused(SignInRefusal::LastLocalAdmin)
    );
}

#[tokio::test]
async fn set_password_converts_a_federated_user_to_local_and_ends_its_access() {
    let db = TestDb::new().await.expect("a test database");
    let user = pending_user(&db, "p").await;
    let now = FIXTURE_INSTANT.fixed_offset();
    let link_id = make_link(&db, user, "link", now).await;
    federated::sign_in(
        db.connection(),
        &identity("sub"),
        Some(link_id),
        facts(),
        now,
    )
    .await
    .expect("linked");
    db_auth::set_password_hash(
        db.connection(),
        user,
        "another-hash".to_owned(),
        true,
        &Caller::cli(),
        None,
        now,
    )
    .await
    .expect("converted");
    let row = db
        .connection()
        .query_one_raw(Statement::from_string(
            sea_orm::DbBackend::Postgres,
            format!(
                "SELECT password_hash IS NOT NULL AS local, \
                        (SELECT count(*) FROM user_identities WHERE user_id = users.id) AS identities, \
                        (SELECT count(*) FROM sessions WHERE user_id = users.id) AS sessions \
                   FROM users WHERE id = {user}"
            ),
        ))
        .await
        .expect("user read")
        .expect("one row");
    assert!(row.try_get::<bool>("", "local").expect("local"));
    assert_eq!(row.try_get::<i64>("", "identities").expect("identities"), 0);
    assert_eq!(row.try_get::<i64>("", "sessions").expect("sessions"), 0);
    let convert = db
        .connection()
        .query_one_raw(Statement::from_string(
            sea_orm::DbBackend::Postgres,
            format!(
                "SELECT count(*) AS total FROM audit_events \
                  WHERE action = 'user.convert' AND detail ->> 'from' = 'federated' \
                    AND detail ->> 'to' = 'local' AND target = '{user}'"
            ),
        ))
        .await
        .expect("audit read")
        .expect("one row");
    assert_eq!(convert.try_get::<i64>("", "total").expect("total"), 1);
}

#[tokio::test]
async fn a_password_login_audits_its_method() {
    let db = TestDb::new().await.expect("a test database");
    let user = local_user(&db, "ada", false).await;
    let now = FIXTURE_INSTANT.fixed_offset();
    let credentials = flakeradar_db::login::by_id(db.connection(), user)
        .await
        .expect("credentials")
        .expect("User");
    let hash = credentials.password_hash.expect("a local hash");
    let outcome = flakeradar_db::login::sign_in(
        db.connection(),
        flakeradar_db::login::SignIn {
            user_id: user,
            password_hash: &hash,
            ip: None,
            user_agent: None,
            previous_secret: None,
        },
        &Caller::cli(),
        now,
    )
    .await
    .expect("password login");
    assert!(matches!(
        outcome,
        flakeradar_db::login::Started::SignedIn(_)
    ));
    let row = db
        .connection()
        .query_one_raw(Statement::from_string(
            sea_orm::DbBackend::Postgres,
            "SELECT count(*) AS total FROM audit_events \
              WHERE action = 'login' AND outcome = 'ok' AND detail ->> 'method' = 'password'"
                .to_owned(),
        ))
        .await
        .expect("audit read")
        .expect("one row");
    assert_eq!(row.try_get::<i64>("", "total").expect("total"), 1);
}

#[tokio::test]
async fn concurrent_password_conversion_serializes_with_sign_in() {
    let db = TestDb::new().await.expect("a test database");
    let user = local_user(&db, "target", false).await;
    let now = FIXTURE_INSTANT.fixed_offset();
    let link_id = make_link(&db, user, "link", now).await;
    let who = identity("sub");
    let sign_in = federated::sign_in(db.connection(), &who, Some(link_id), facts(), now);
    let cli = Caller::cli();
    let reset = db_auth::set_password_hash(
        db.connection(),
        user,
        "another-hash".to_owned(),
        false,
        &cli,
        None,
        now,
    );
    let (signed, reset) = tokio::join!(sign_in, reset);
    let _ = signed.expect("no database error from sign-in");
    reset.expect("no database error from reset");
}

#[tokio::test]
async fn a_federated_session_ends_at_the_provider_login_age_but_a_local_one_does_not() {
    let db = TestDb::new().await.expect("a test database");
    let local = local_user(&db, "local", false).await;
    let pending = pending_user(&db, "fed").await;
    let now = FIXTURE_INSTANT.fixed_offset();
    let link_id = make_link(&db, pending, "link", now).await;
    let signed = federated::sign_in(
        db.connection(),
        &identity("sub"),
        Some(link_id),
        facts(),
        now,
    )
    .await
    .expect("sign in");
    let federated_secret = match signed {
        SignInOutcome::SignedIn { secret, .. } => secret,
        SignInOutcome::Refused(refused) => panic!("expected SignedIn, got {refused:?}"),
        SignInOutcome::Busy => panic!("expected SignedIn, got Busy"),
    };
    let (_id, local_secret) = db_auth::create_session(db.connection(), local, now, None, None)
        .await
        .expect("local session");
    let max_age = chrono::Duration::hours(24);
    assert!(
        db_auth::resolve_session(db.connection(), &federated_secret, now, max_age)
            .await
            .expect("resolve")
            .is_some()
    );
    let later = now + chrono::Duration::hours(25);
    assert!(
        db_auth::resolve_session(db.connection(), &federated_secret, later, max_age)
            .await
            .expect("resolve")
            .is_none(),
        "a federated session ends after the provider-login age"
    );
    assert!(
        db_auth::resolve_session(db.connection(), &local_secret, later, max_age)
            .await
            .expect("resolve")
            .is_some(),
        "a local session is unaffected"
    );
}

#[tokio::test]
async fn a_federated_user_cannot_sign_in_with_a_password() {
    let db = TestDb::new().await.expect("a test database");
    let pending = pending_user(&db, "fed").await;
    let now = FIXTURE_INSTANT.fixed_offset();
    let link_id = make_link(&db, pending, "link", now).await;
    federated::sign_in(
        db.connection(),
        &identity("sub"),
        Some(link_id),
        facts(),
        now,
    )
    .await
    .expect("linked");
    let started = flakeradar_db::login::sign_in(
        db.connection(),
        flakeradar_db::login::SignIn {
            user_id: pending,
            password_hash: "not-a-password-hash",
            ip: None,
            user_agent: None,
            previous_secret: None,
        },
        &Caller::cli(),
        now,
    )
    .await
    .expect("attempt");
    assert_eq!(started, flakeradar_db::login::Started::Refused);
}

#[tokio::test]
async fn a_first_link_login_audits_replaced_false_and_a_relink_true() {
    let db = TestDb::new().await.expect("a test database");
    let user = pending_user(&db, "p").await;
    let now = FIXTURE_INSTANT.fixed_offset();
    let first = make_link(&db, user, "first", now).await;
    federated::sign_in(
        db.connection(),
        &identity("sub-1"),
        Some(first),
        facts(),
        now,
    )
    .await
    .expect("first login");
    let row = db
        .connection()
        .query_one_raw(Statement::from_string(
            sea_orm::DbBackend::Postgres,
            "SELECT detail ->> 'replaced' AS replaced FROM audit_events \
              WHERE action = 'link.use' ORDER BY id DESC LIMIT 1"
                .to_owned(),
        ))
        .await
        .expect("audit read")
        .expect("one row");
    assert_eq!(
        row.try_get::<String>("", "replaced").expect("replaced"),
        "false"
    );

    let second = make_link(&db, user, "second", now).await;
    federated::sign_in(
        db.connection(),
        &identity("sub-2"),
        Some(second),
        facts(),
        now,
    )
    .await
    .expect("second login");
    let row = db
        .connection()
        .query_one_raw(Statement::from_string(
            sea_orm::DbBackend::Postgres,
            "SELECT detail ->> 'replaced' AS replaced FROM audit_events \
              WHERE action = 'link.use' ORDER BY id DESC LIMIT 1"
                .to_owned(),
        ))
        .await
        .expect("audit read")
        .expect("one row");
    assert_eq!(
        row.try_get::<String>("", "replaced").expect("replaced"),
        "true"
    );
}

#[tokio::test]
async fn a_federated_admin_can_be_disabled_demoted_and_deleted() {
    async fn federated_admin(db: &TestDb, name: &str) -> i64 {
        db.connection()
            .execute_unprepared(&format!(
                "INSERT INTO users \
                 (username, username_key, password_hash, access_level, all_repos, created_at, created_by_name) \
                 VALUES ('{name}', '{name}', NULL, 'admin', true, now(), 'test')"
            ))
            .await
            .expect("a federated admin");
        let row = db
            .connection()
            .query_one_raw(Statement::from_string(
                sea_orm::DbBackend::Postgres,
                format!("SELECT id FROM users WHERE username_key = '{name}'"),
            ))
            .await
            .expect("user read")
            .expect("one row");
        row.try_get("", "id").expect("an id")
    }
    let db = TestDb::new().await.expect("a test database");
    let now = FIXTURE_INSTANT.fixed_offset();
    let cli = Caller::cli();

    let disabled = federated_admin(&db, "disabled").await;
    db_auth::disable_user(db.connection(), disabled, &cli, None, now)
        .await
        .expect("a federated admin can be disabled with no local admin");

    let demoted = federated_admin(&db, "demoted").await;
    db_auth::update_user(
        db.connection(),
        demoted,
        &db_auth::UserPatch {
            access_level: Some(flakeradar_core::auth::AccessLevel::Read),
            all_repos: Some(true),
            repos: None,
        },
        &cli,
        None,
        now,
    )
    .await
    .expect("a federated admin can be demoted with no local admin");

    let deleted = federated_admin(&db, "deleted").await;
    db_auth::delete_user(db.connection(), deleted, &cli, None, now)
        .await
        .expect("a federated admin can be deleted with no local admin");
}

#[tokio::test]
async fn concurrent_password_reset_of_federated_user_serializes_with_sign_in() {
    let db = TestDb::new().await.expect("a test database");
    let user = pending_user(&db, "fed").await;
    let now = FIXTURE_INSTANT.fixed_offset();
    let link_id = make_link(&db, user, "link", now).await;
    federated::sign_in(
        db.connection(),
        &identity("sub"),
        Some(link_id),
        facts(),
        now,
    )
    .await
    .expect("linked");
    let who = identity("sub");
    let sign_in = federated::sign_in(db.connection(), &who, None, facts(), now);
    let cli = Caller::cli();
    let reset = db_auth::set_password_hash(
        db.connection(),
        user,
        "another-hash".to_owned(),
        false,
        &cli,
        None,
        now,
    );
    let (signed, reset) = tokio::join!(sign_in, reset);
    let _ = signed.expect("no database error from sign-in");
    reset.expect("no database error from reset");
}

#[tokio::test]
async fn the_last_local_admin_cannot_be_disabled_deleted_or_demoted_with_a_federated_admin() {
    let db = TestDb::new().await.expect("a test database");
    let admin = local_user(&db, "root", true).await;
    db.connection()
        .execute_unprepared(
            "INSERT INTO users \
             (username, username_key, password_hash, access_level, all_repos, created_at, created_by_name) \
             VALUES ('fed-root', 'fed-root', NULL, 'admin', true, now(), 'test')",
        )
        .await
        .expect("a federated admin");
    db.connection()
        .execute_unprepared(
            "INSERT INTO user_identities (user_id, issuer, subject, groups, created_at, updated_at) \
             SELECT id, 'https://issuer.example', 'fed-root-sub', NULL, now(), now() \
               FROM users WHERE username_key = 'fed-root'",
        )
        .await
        .expect("identity");
    let now = FIXTURE_INSTANT.fixed_offset();
    let cli = Caller::cli();
    assert!(matches!(
        db_auth::disable_user(db.connection(), admin, &cli, None, now).await,
        Err(AuthError::Conflict(_))
    ));
    assert!(matches!(
        db_auth::delete_user(db.connection(), admin, &cli, None, now).await,
        Err(AuthError::Conflict(_))
    ));
    assert!(matches!(
        db_auth::update_user(
            db.connection(),
            admin,
            &db_auth::UserPatch {
                access_level: Some(flakeradar_core::auth::AccessLevel::Read),
                all_repos: Some(true),
                repos: None,
            },
            &cli,
            None,
            now,
        )
        .await,
        Err(AuthError::Conflict(_))
    ));
    assert!(
        db_auth::has_active_local_admin(db.connection())
            .await
            .expect("admin check")
    );
}

#[tokio::test]
async fn a_federated_login_ends_the_previous_session_secret() {
    let db = TestDb::new().await.expect("a test database");
    let user = pending_user(&db, "p").await;
    let now = FIXTURE_INSTANT.fixed_offset();
    let link_id = make_link(&db, user, "link", now).await;
    let (_session_id, previous) = db_auth::create_session(db.connection(), user, now, None, None)
        .await
        .expect("a previous session");
    let outcome = federated::sign_in(
        db.connection(),
        &identity("new-sub"),
        Some(link_id),
        SignInFacts {
            ip: Some("127.0.0.1"),
            user_agent: Some("federated-test"),
            previous_secret: Some(&previous),
        },
        now,
    )
    .await
    .expect("verdict");
    assert!(
        matches!(outcome, SignInOutcome::SignedIn { .. }),
        "{outcome:?}"
    );
    assert!(
        db_auth::resolve_session(db.connection(), &previous, now, chrono::Duration::hours(24))
            .await
            .expect("session lookup")
            .is_none(),
        "the previous session cookie no longer works"
    );
}

#[tokio::test]
async fn expired_used_unknown_and_groupless_link_logins_are_refused() {
    let db = TestDb::new().await.expect("a test database");
    let now = FIXTURE_INSTANT.fixed_offset();
    let user = pending_user(&db, "p").await;

    let expired_link = make_link(&db, user, "expired", now).await;
    let later = now + chrono::Duration::days(8);
    let expired = federated::sign_in(
        db.connection(),
        &identity("expired-sub"),
        Some(expired_link),
        facts(),
        later,
    )
    .await
    .expect("verdict");
    assert_eq!(expired, SignInOutcome::Refused(SignInRefusal::LinkExpired));

    let used_link = make_link(&db, user, "used", now).await;
    let signed = federated::sign_in(
        db.connection(),
        &identity("used-sub"),
        Some(used_link),
        facts(),
        now,
    )
    .await
    .expect("verdict");
    assert!(matches!(signed, SignInOutcome::SignedIn { .. }));
    let refused_used = federated::sign_in(
        db.connection(),
        &identity("used-sub"),
        Some(used_link),
        facts(),
        now,
    )
    .await
    .expect("verdict");
    assert_eq!(
        refused_used,
        SignInOutcome::Refused(SignInRefusal::LinkUsed)
    );

    let unknown = federated::sign_in(
        db.connection(),
        &identity("unknown-sub"),
        Some(999_999),
        facts(),
        now,
    )
    .await
    .expect("verdict");
    assert_eq!(unknown, SignInOutcome::Refused(SignInRefusal::LinkUnknown));

    let groupless = pending_user(&db, "q").await;
    let groupless_link = make_link(&db, groupless, "groupless", now).await;
    let mut who = identity("groupless-sub");
    who.groups = Groups::Unknown;
    let signed = federated::sign_in(db.connection(), &who, Some(groupless_link), facts(), now)
        .await
        .expect("verdict");
    assert!(matches!(signed, SignInOutcome::SignedIn { .. }));
    let stored = db_auth::get_user(db.connection(), groupless, now)
        .await
        .expect("user read")
        .expect("user");
    assert_eq!(stored.provider_groups, None);
}

#[tokio::test]
async fn federated_creation_checks_duplicates_scope_and_corrupt_groups() {
    let db = TestDb::new().await.expect("a test database");
    let now = FIXTURE_INSTANT.fixed_offset();
    let created = db_auth::create_federated_user(
        db.connection(),
        &db_auth::NewFederatedUser {
            username: "fed".to_owned(),
            access_level: flakeradar_core::auth::AccessLevel::Read,
            all_repos: false,
            repos: vec!["acme/app".to_owned()],
            created_by: "test".to_owned(),
        },
        &Caller::cli(),
        None,
        now,
    )
    .await
    .expect("a federated User with a scope");
    assert_eq!(created.repos, ["acme/app"]);

    let duplicate = db_auth::create_federated_user(
        db.connection(),
        &db_auth::NewFederatedUser {
            username: "FED".to_owned(),
            access_level: flakeradar_core::auth::AccessLevel::Read,
            all_repos: true,
            repos: Vec::new(),
            created_by: "test".to_owned(),
        },
        &Caller::cli(),
        None,
        now,
    )
    .await;
    assert!(matches!(duplicate, Err(AuthError::Conflict(_))));

    db.connection()
        .execute_unprepared(&format!(
            "INSERT INTO user_identities \
             (user_id, issuer, subject, groups, created_at, updated_at) \
             VALUES ({}, 'https://issuer.example', 'sub', '{{\"bad\": 1}}'::jsonb, now(), now())",
            created.id
        ))
        .await
        .expect("an identity with corrupt groups");
    let error = db_auth::get_user(db.connection(), created.id, now)
        .await
        .expect_err("a JSON object is not a groups list");
    assert!(error.to_string().contains("groups"), "{error}");
    db.connection()
        .execute_unprepared(&format!(
            "UPDATE user_identities SET groups = '[1]'::jsonb WHERE user_id = {}",
            created.id
        ))
        .await
        .expect("a non-string group item");
    let error = db_auth::get_user(db.connection(), created.id, now)
        .await
        .expect_err("a number is not a group");
    assert!(error.to_string().contains("groups"), "{error}");
    db.connection()
        .execute_unprepared(&format!(
            "UPDATE user_identities SET groups = NULL WHERE user_id = {}",
            created.id
        ))
        .await
        .expect("groups cleared");
    let credentials = flakeradar_db::login::by_username_key(db.connection(), "fed")
        .await
        .expect("lookup")
        .expect("the federated User");
    assert!(
        credentials.password_hash.is_none(),
        "a federated User has no password"
    );
}

async fn wait_for_user_row_lock(db: &TestDb) {
    let probe = db.connection().clone();
    wait_until("sign_in waits on the user row", || {
        let probe = probe.clone();
        async move {
            let row = probe
                .query_one_raw(Statement::from_string(
                    sea_orm::DbBackend::Postgres,
                    "SELECT count(*) AS total FROM pg_stat_activity \
                      WHERE datname = current_database() \
                        AND wait_event_type = 'Lock' \
                        AND (query ILIKE '%FROM users WHERE id = %FOR UPDATE%' \
                             OR query ILIKE '%WHERE u.id = $1 FOR UPDATE OF u%')"
                        .to_owned(),
                ))
                .await
                .expect("the lock probe runs")
                .expect("one row");
            row.try_get::<i64>("", "total").expect("total") > 0
        }
    })
    .await;
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one test covers four interleavings between the unlocked read and the row lock"
)]
async fn sign_in_refuses_when_rows_change_between_the_unlocked_read_and_the_lock() {
    let now = FIXTURE_INSTANT.fixed_offset();

    // The User is deleted after the link peek, before the User row is locked.
    let db = TestDb::new().await.expect("a test database");
    let user = pending_user(&db, "p").await;
    let link_id = make_link(&db, user, "link", now).await;
    let tx = db.connection().begin().await.expect("a transaction");
    tx.execute_unprepared(&format!(
        "SELECT id FROM users WHERE id = {user} FOR UPDATE"
    ))
    .await
    .expect("the user row locks");
    let task = tokio::spawn({
        let connection = db.connection().clone();
        async move {
            federated::sign_in(
                &connection,
                &identity("gone-sub"),
                Some(link_id),
                facts(),
                now,
            )
            .await
        }
    });
    wait_for_user_row_lock(&db).await;
    tx.execute_unprepared(&format!("DELETE FROM users WHERE id = {user}"))
        .await
        .expect("the user is deleted");
    tx.commit().await.expect("the transaction commits");
    let outcome = task
        .await
        .expect("the sign-in task finishes")
        .expect("no database error");
    assert_eq!(outcome, SignInOutcome::Refused(SignInRefusal::LinkUnknown));

    // The link is deleted after the peek, before the link row is claimed.
    let db = TestDb::new().await.expect("a test database");
    let user = pending_user(&db, "p").await;
    let link_id = make_link(&db, user, "link", now).await;
    let tx = db.connection().begin().await.expect("a transaction");
    tx.execute_unprepared(&format!(
        "SELECT id FROM users WHERE id = {user} FOR UPDATE"
    ))
    .await
    .expect("the user row locks");
    let task = tokio::spawn({
        let connection = db.connection().clone();
        async move {
            federated::sign_in(
                &connection,
                &identity("deleted-link-sub"),
                Some(link_id),
                facts(),
                now,
            )
            .await
        }
    });
    wait_for_user_row_lock(&db).await;
    tx.execute_unprepared("DELETE FROM user_login_links")
        .await
        .expect("the link is deleted");
    tx.commit().await.expect("the transaction commits");
    let outcome = task
        .await
        .expect("the sign-in task finishes")
        .expect("no database error");
    assert_eq!(outcome, SignInOutcome::Refused(SignInRefusal::LinkUnknown));

    // The identity moves to another User after the unlocked read.
    let db = TestDb::new().await.expect("a test database");
    let first = pending_user(&db, "first").await;
    let second = pending_user(&db, "second").await;
    let link_id = make_link(&db, first, "link", now).await;
    let signed = federated::sign_in(
        db.connection(),
        &identity("moved-sub"),
        Some(link_id),
        facts(),
        now,
    )
    .await
    .expect("verdict");
    assert!(matches!(signed, SignInOutcome::SignedIn { .. }));
    let tx = db.connection().begin().await.expect("a transaction");
    tx.execute_unprepared(&format!(
        "SELECT id FROM users WHERE id = {first} FOR UPDATE"
    ))
    .await
    .expect("the user row locks");
    let task = tokio::spawn({
        let connection = db.connection().clone();
        async move { federated::sign_in(&connection, &identity("moved-sub"), None, facts(), now).await }
    });
    wait_for_user_row_lock(&db).await;
    tx.execute_unprepared(&format!(
        "UPDATE user_identities SET user_id = {second} WHERE user_id = {first}"
    ))
    .await
    .expect("the identity moves");
    tx.commit().await.expect("the transaction commits");
    let outcome = task
        .await
        .expect("the sign-in task finishes")
        .expect("no database error");
    assert_eq!(
        outcome,
        SignInOutcome::Refused(SignInRefusal::UnknownIdentity)
    );

    // A known identity's User is deleted before its row is locked.
    let db = TestDb::new().await.expect("a test database");
    let user = pending_user(&db, "known").await;
    let link_id = make_link(&db, user, "link", now).await;
    let signed = federated::sign_in(
        db.connection(),
        &identity("known-sub"),
        Some(link_id),
        facts(),
        now,
    )
    .await
    .expect("verdict");
    assert!(matches!(signed, SignInOutcome::SignedIn { .. }));
    let tx = db.connection().begin().await.expect("a transaction");
    tx.execute_unprepared(&format!(
        "SELECT id FROM users WHERE id = {user} FOR UPDATE"
    ))
    .await
    .expect("the user row locks");
    let task = tokio::spawn({
        let connection = db.connection().clone();
        async move { federated::sign_in(&connection, &identity("known-sub"), None, facts(), now).await }
    });
    wait_for_user_row_lock(&db).await;
    tx.execute_unprepared(&format!("DELETE FROM users WHERE id = {user}"))
        .await
        .expect("the user is deleted");
    tx.commit().await.expect("the transaction commits");
    let outcome = task
        .await
        .expect("the sign-in task finishes")
        .expect("no database error");
    assert_eq!(
        outcome,
        SignInOutcome::Refused(SignInRefusal::UnknownIdentity)
    );
}

/// A local admin with a stored placeholder password hash.
async fn race_local_admin(db: &TestDb, name: &str) -> i64 {
    let row = db
        .connection()
        .query_one_raw(Statement::from_string(
            sea_orm::DbBackend::Postgres,
            format!(
                "INSERT INTO users \
                 (username, username_key, password_hash, must_change_password, access_level, \
                  all_repos, created_at, created_by_name) \
                 VALUES ('{name}', '{}', '$argon2id$placeholder', FALSE, 'admin', TRUE, now(), 'test') \
                 RETURNING id",
                name.to_lowercase()
            ),
        ))
        .await
        .expect("the local admin inserts")
        .expect("one id row");
    row.try_get("", "id").expect("an id")
}

/// A federated admin with an identity row and no password.
async fn race_federated_admin(db: &TestDb, name: &str) -> i64 {
    let row = db
        .connection()
        .query_one_raw(Statement::from_string(
            sea_orm::DbBackend::Postgres,
            format!(
                "INSERT INTO users \
                 (username, username_key, password_hash, must_change_password, access_level, \
                  all_repos, created_at, created_by_name) \
                 VALUES ('{name}', '{}', NULL, FALSE, 'admin', TRUE, now(), 'test') RETURNING id",
                name.to_lowercase()
            ),
        ))
        .await
        .expect("the federated admin inserts")
        .expect("one id row");
    let id: i64 = row.try_get("", "id").expect("an id");
    db.connection()
        .execute_unprepared(&format!(
            "INSERT INTO user_identities \
             (user_id, issuer, subject, groups, created_at, updated_at) \
             VALUES ({id}, 'https://issuer.example', '{name}-sub', NULL, now(), now())"
        ))
        .await
        .expect("the identity inserts");
    id
}

/// A one-connection session whose `application_name` is `name`.
async fn race_named_session(db: &TestDb, name: &str) -> sea_orm::DatabaseConnection {
    let session = connect_session(db.url(), DbSettings::default())
        .await
        .expect("a session opens");
    session
        .execute_unprepared(&format!(
            "SELECT set_config('application_name', '{name}', false)"
        ))
        .await
        .expect("the application name sets");
    session
}

/// Takes a session advisory lock on its own connection.
async fn race_hold_lock(db: &TestDb, key: i64) -> sea_orm::DatabaseConnection {
    let session = connect_session(db.url(), DbSettings::default())
        .await
        .expect("a holder session opens");
    session
        .execute_unprepared(&format!("SELECT pg_advisory_lock({key})"))
        .await
        .expect("the holder takes the advisory lock");
    session
}

/// Releases the lock and closes the holder session.
async fn race_release_lock(session: sea_orm::DatabaseConnection, key: i64) {
    session
        .execute_unprepared(&format!("SELECT pg_advisory_unlock({key})"))
        .await
        .expect("the holder releases the advisory lock");
    session.close().await.expect("the holder session closes");
}

/// Waits until session `app` waits on advisory lock `key`.
async fn race_wait_lock(db: &TestDb, app: &str, key: i64) {
    let connection = db.connection().clone();
    let app = app.to_owned();
    wait_until("the named session waits on the advisory lock", || {
        let connection = connection.clone();
        let app = app.clone();
        async move {
            let row = connection
                .query_one_raw(Statement::from_string(
                    sea_orm::DbBackend::Postgres,
                    format!(
                        "SELECT count(*)::bigint AS n \
                           FROM pg_stat_activity a JOIN pg_locks l ON l.pid = a.pid \
                          WHERE a.datname = current_database() \
                            AND a.application_name = '{app}' \
                            AND a.wait_event_type = 'Lock' \
                            AND l.locktype = 'advisory' AND NOT l.granted \
                            AND l.classid = 0 AND l.objid::bigint = {key} AND l.objsubid = 1"
                    ),
                ))
                .await
                .expect("the lock wait query runs")
                .expect("the lock wait query answers");
            row.try_get::<i64>("", "n").expect("a count") > 0
        }
    })
    .await;
}

/// Overlapping admin changes cannot remove the last active local admin.
#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "the scenario stages three overlapping changes and checks the stored admins"
)]
async fn overlapping_admin_changes_keep_one_active_local_admin() {
    const SNAPSHOT_KEY: i64 = 726_320_201;
    const TARGET_LOCK_KEY: i64 = 726_320_202;

    let db = TestDb::new().await.expect("a test database");
    let now = FIXTURE_INSTANT.fixed_offset();
    let x = race_local_admin(&db, "target-admin").await;
    let y = race_local_admin(&db, "other-admin").await;
    let z = race_federated_admin(&db, "maker-admin").await;

    db_auth::disable_user(db.connection(), x, &Caller::cli(), None, now)
        .await
        .expect("X disables while Y is active");
    assert!(
        db_auth::has_active_local_admin(db.connection())
            .await
            .expect("the admin check reads")
    );

    db.connection()
        .execute_unprepared(&format!(
            "CREATE FUNCTION pause_delete_user() RETURNS boolean LANGUAGE plpgsql AS $$ \
             DECLARE q text; \
             BEGIN \
               IF current_setting('application_name', true) = 'delete-x' THEN \
                 q := current_query(); \
                 IF q ILIKE '%password_hash IS NOT NULL ORDER BY id FOR UPDATE%' THEN \
                   PERFORM pg_advisory_xact_lock({SNAPSHOT_KEY}); \
                 ELSIF q ILIKE '%SELECT 1 FROM users WHERE id =%FOR UPDATE%' \
                    OR q ILIKE '%SELECT id FROM users WHERE id = %FOR UPDATE%' THEN \
                   PERFORM pg_advisory_xact_lock({TARGET_LOCK_KEY}); \
                 END IF; \
               END IF; \
               RETURN true; \
             END $$; \
             ALTER TABLE users ENABLE ROW LEVEL SECURITY; \
             ALTER TABLE users FORCE ROW LEVEL SECURITY; \
             CREATE POLICY pause_users ON users FOR ALL \
             USING (pause_delete_user()) WITH CHECK (true)"
        ))
        .await
        .expect("the pause policy installs");
    let role = format!("pause_role_{}", database_name(&db).await);
    db.connection()
        .execute_unprepared(&format!(
            "CREATE ROLE {role} NOLOGIN NOSUPERUSER NOBYPASSRLS; \
             GRANT USAGE ON SCHEMA public TO {role}; \
             GRANT ALL PRIVILEGES ON ALL TABLES IN SCHEMA public TO {role}; \
             GRANT ALL PRIVILEGES ON ALL SEQUENCES IN SCHEMA public TO {role}; \
             GRANT EXECUTE ON FUNCTION pause_delete_user() TO {role}"
        ))
        .await
        .expect("the limited role installs");
    let snapshot_holder = race_hold_lock(&db, SNAPSHOT_KEY).await;
    let target_holder = race_hold_lock(&db, TARGET_LOCK_KEY).await;

    let delete_db = race_named_session(&db, "delete-x").await;
    delete_db
        .execute_unprepared(&format!("SET ROLE {role}"))
        .await
        .expect("the delete session takes the limited role");
    let delete_x = tokio::spawn(async move {
        db_auth::delete_user(&delete_db, x, &Caller::cli(), None, now).await
    });
    race_wait_lock(&db, "delete-x", SNAPSHOT_KEY).await;

    db_auth::set_password_hash(
        db.connection(),
        z,
        "$argon2id$made-local".to_owned(),
        false,
        &Caller::cli(),
        None,
        now,
    )
    .await
    .expect("Z becomes local");
    db_auth::disable_user(db.connection(), y, &Caller::cli(), None, now)
        .await
        .expect("Y disables while Z is active");
    race_release_lock(snapshot_holder, SNAPSHOT_KEY).await;
    race_wait_lock(&db, "delete-x", TARGET_LOCK_KEY).await;

    db_auth::enable_user(db.connection(), x, &Caller::cli(), None, now)
        .await
        .expect("X is enabled again");
    db_auth::disable_user(db.connection(), z, &Caller::cli(), None, now)
        .await
        .expect("Z disables while X is active");
    race_release_lock(target_holder, TARGET_LOCK_KEY).await;

    let result = delete_x.await.expect("the delete task finishes");
    assert!(
        matches!(result, Err(AuthError::Conflict(_))),
        "the delete refuses to remove the last active local admin, got {result:?}"
    );
    assert!(
        db_auth::has_active_local_admin(db.connection())
            .await
            .expect("the admin check reads"),
        "an active local admin remains"
    );
    assert_eq!(
        db_auth::get_user(db.connection(), x, now)
            .await
            .expect("X reads")
            .expect("X remains")
            .disabled_at,
        None,
        "X remains enabled"
    );
    db.connection()
        .execute_unprepared(&format!("DROP OWNED BY {role}; DROP ROLE {role}"))
        .await
        .expect("the limited role drops");
}
