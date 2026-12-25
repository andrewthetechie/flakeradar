//! Provider login with Group mapping rules: the decision table, first-login
//! Users, username numbering, stored groups and concurrency with a save.

// Rust guideline compliant 2026-07-21

#![expect(
    clippy::expect_used,
    clippy::panic,
    reason = "a test fails loudly when a login outcome or stored row is wrong"
)]

use flakeradar_core::auth::{AccessLevel, Caller, Scope};
use flakeradar_core::federated::{Groups, VerifiedIdentity};
use flakeradar_core::group_mapping::MappingRule;
use flakeradar_db::auth::{self as db_auth, AuthError, UserPatch};
use flakeradar_db::federated::{self, SignInFacts, SignInOutcome, SignInRefusal};
use flakeradar_db::group_mapping::{preview_rules, replace_rules};
use flakeradar_db::link;
use flakeradar_db::{DbSettings, connect_session};
use flakeradar_test_support::{CapturedLog, FIXTURE_INSTANT, TestDb, wait_until};
use sea_orm::{ConnectionTrait, DatabaseConnection, Statement, TransactionTrait, Value};

fn rule(group: &str, level: AccessLevel, all: bool, repos: &[&str]) -> MappingRule {
    let scope = if all {
        Scope::All
    } else {
        Scope::from_repos(repos.iter().map(|name| (*name).to_owned()))
            .expect("valid test Repo names")
    };
    MappingRule {
        group: group.to_owned(),
        access_level: level,
        scope,
    }
}

fn identity(subject: &str, username: Option<&str>, groups: Groups) -> VerifiedIdentity {
    VerifiedIdentity {
        issuer: "https://issuer.example".to_owned(),
        subject: subject.to_owned(),
        username: username.map(str::to_owned),
        groups,
    }
}

fn known(groups: &[&str]) -> Groups {
    Groups::Known(groups.iter().map(|group| (*group).to_owned()).collect())
}

fn facts() -> SignInFacts<'static> {
    SignInFacts {
        ip: Some("127.0.0.1"),
        user_agent: Some("group-mapping-test"),
        previous_secret: None,
    }
}

async fn scalar(db: &TestDb, sql: &str) -> i64 {
    let row = db
        .connection()
        .query_one_raw(Statement::from_string(
            sea_orm::DbBackend::Postgres,
            sql.to_owned(),
        ))
        .await
        .expect("the query runs")
        .expect("one row");
    row.try_get("", "value").expect("a value")
}

async fn count(db: &TestDb, from_where: &str) -> i64 {
    scalar(
        db,
        &format!("SELECT count(*)::bigint AS value FROM {from_where}"),
    )
    .await
}

async fn insert_numbered_federated_users(db: &TestDb, count: usize) {
    let mut values = Vec::new();
    for index in 0..count {
        values.push(format!(
            "('user-{index}', 'user-{index}', NULL, 'read', true, now(), 'test')"
        ));
    }
    db.connection()
        .execute_unprepared(&format!(
            "INSERT INTO users \
             (username, username_key, password_hash, access_level, all_repos, \
              created_at, created_by_name) VALUES {}",
            values.join(", ")
        ))
        .await
        .expect("the federated Users insert");
    db.connection()
        .execute_unprepared(
            "INSERT INTO user_identities \
             (user_id, issuer, subject, groups, created_at, updated_at) \
             SELECT id, 'https://issuer.example', 'subject-' || split_part(username_key, '-', 2), '[\"team\"]'::jsonb, \
                    now(), now() \
               FROM users WHERE username_key LIKE 'user-%'",
        )
        .await
        .expect("the identities insert");
}

async fn count_save_statements(
    db: &TestDb,
    rules: &[MappingRule],
    expected_before: &[MappingRule],
    expected_change: u64,
    now: chrono::DateTime<chrono::FixedOffset>,
) -> usize {
    let preview = preview_rules(db.connection(), rules, None)
        .await
        .expect("preview");
    // The test pool logs every SQL statement at INFO, so the capture sees each
    // statement that the save runs.
    let log = CapturedLog::install();
    let saved = replace_rules(
        db.connection(),
        rules,
        &preview,
        expected_before,
        &Caller::cli(),
        None,
        now,
    )
    .await
    .expect("the save commits");
    let statements = log.lines_holding("sqlx::query").len();
    drop(log);
    assert_eq!(
        saved.change, expected_change,
        "the save changes the expected Users"
    );
    statements
}

#[expect(
    clippy::option_option,
    reason = "the outer None means no identity and the inner None unknown groups"
)]
async fn insert_user(
    db: &TestDb,
    name: &str,
    local: bool,
    level: &str,
    all_repos: bool,
    repos: &[&str],
    groups: Option<Option<&[&str]>>,
) -> i64 {
    let hash = if local {
        "'$argon2id$placeholder'"
    } else {
        "NULL"
    };
    let row = db
        .connection()
        .query_one_raw(Statement::from_string(
            sea_orm::DbBackend::Postgres,
            format!(
                "INSERT INTO users \
                 (username, username_key, password_hash, access_level, all_repos, \
                  created_at, created_by_name) \
                 VALUES ('{name}', '{}', {hash}, '{level}', {all_repos}, now(), 'test') \
                 RETURNING id",
                name.to_lowercase()
            ),
        ))
        .await
        .expect("the User inserts")
        .expect("one id row");
    let id: i64 = row.try_get("", "id").expect("an id");
    for repo in repos {
        db.connection()
            .execute_unprepared(&format!(
                "INSERT INTO user_repos (user_id, repo_name) VALUES ({id}, '{repo}')"
            ))
            .await
            .expect("a Repo row");
    }
    if let Some(groups) = groups {
        let groups_json = groups
            .map(|list| serde_json::to_string(&list).expect("json"))
            .map_or_else(|| "NULL".to_owned(), |text| format!("'{text}'::jsonb"));
        db.connection()
            .execute_unprepared(&format!(
                "INSERT INTO user_identities \
                 (user_id, issuer, subject, groups, created_at, updated_at) \
                 VALUES ({id}, 'https://issuer.example', '{name}', {groups_json}, now(), now())"
            ))
            .await
            .expect("an identity");
    }
    id
}

async fn insert_session_and_grant(
    db: &TestDb,
    user_id: i64,
    now: chrono::DateTime<chrono::FixedOffset>,
) {
    let stamp = now.to_rfc3339();
    db.connection()
        .execute_unprepared(&format!(
            "INSERT INTO sessions (user_id, secret_hash, created_at, last_seen_at) \
             VALUES ({user_id}, repeat('{user_id}', 64), '{stamp}', '{stamp}')"
        ))
        .await
        .expect("a session");
    db.connection()
        .execute_unprepared(&format!(
            "INSERT INTO oauth_grants \
             (user_id, client_id, client_name, resource, read_only, created_at, last_used_at) \
             VALUES ({user_id}, 'client-{user_id}', 'Client', 'https://flake.example/mcp/', \
                     false, '{stamp}', '{stamp}')"
        ))
        .await
        .expect("a grant");
    db.connection()
        .execute_unprepared(&format!(
            "INSERT INTO oauth_tokens \
             (secret_hash, grant_id, kind, read_only, expires_at) \
             SELECT repeat('{user_id}', 64), id, 'access', false, \
                    '{stamp}'::timestamptz + interval '30 days' \
               FROM oauth_grants WHERE user_id = {user_id} LIMIT 1"
        ))
        .await
        .expect("a token");
}

async fn seed_rules(
    db: &TestDb,
    rules: &[MappingRule],
    now: chrono::DateTime<chrono::FixedOffset>,
) {
    let admin = insert_user(db, "seed-admin", true, "admin", true, &[], None).await;
    let _ = admin;
    let preview = preview_rules(db.connection(), rules, None)
        .await
        .expect("preview");
    replace_rules(
        db.connection(),
        rules,
        &preview,
        &[],
        &Caller::cli(),
        None,
        now,
    )
    .await
    .expect("seed rules");
}

async fn access_and_repos(
    db: &TestDb,
    user_id: i64,
) -> (String, bool, Vec<String>, Option<serde_json::Value>) {
    let row = db
        .connection()
        .query_one_raw(Statement::from_string(
            sea_orm::DbBackend::Postgres,
            format!(
                "SELECT u.access_level, u.all_repos, \
                        COALESCE((SELECT jsonb_agg(r.repo_name ORDER BY r.repo_name) \
                                    FROM user_repos r WHERE r.user_id = u.id), '[]'::jsonb) AS repos, \
                        i.groups AS groups \
                   FROM users u LEFT JOIN user_identities i ON i.user_id = u.id \
                  WHERE u.id = {user_id}"
            ),
        ))
        .await
        .expect("the User is readable")
        .expect("one row");
    let level: String = row.try_get("", "access_level").expect("level");
    let all: bool = row.try_get("", "all_repos").expect("all");
    let repos: serde_json::Value = row.try_get("", "repos").expect("repos");
    let repos: Vec<String> = serde_json::from_value(repos).expect("array");
    let groups: Option<serde_json::Value> = row.try_get("", "groups").expect("groups");
    (level, all, repos, groups)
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
async fn an_unknown_identity_with_unknown_groups_is_refused_under_rules() {
    let db = TestDb::new().await.expect("a test database");
    let now = FIXTURE_INSTANT.fixed_offset();
    seed_rules(
        &db,
        &[rule("team", AccessLevel::Write, false, &["acme/x"])],
        now,
    )
    .await;
    let users = count(&db, "users").await;
    let outcome = federated::sign_in(
        db.connection(),
        &identity("stranger", Some("stranger"), Groups::Unknown),
        None,
        facts(),
        now,
    )
    .await
    .expect("verdict");
    assert_eq!(
        outcome,
        SignInOutcome::Refused(SignInRefusal::UnknownGroups)
    );
    assert_eq!(count(&db, "users").await, users, "no User is created");
    assert_eq!(count(&db, "user_identities").await, 0);
    assert_eq!(
        count(
            &db,
            "audit_events WHERE action = 'login' AND outcome = 'failed' \
             AND detail->>'reason' = 'unknown_groups'"
        )
        .await,
        1
    );
}

#[tokio::test]
async fn a_non_unique_identity_insert_error_rolls_back_the_first_login() {
    let db = TestDb::new().await.expect("a test database");
    let now = FIXTURE_INSTANT.fixed_offset();
    seed_rules(&db, &[rule("team", AccessLevel::Read, true, &[])], now).await;
    db.connection()
        .execute_unprepared(
            "CREATE FUNCTION refuse_identity() RETURNS trigger LANGUAGE plpgsql AS $$ \
             BEGIN RAISE EXCEPTION 'identity insert refused for this test'; END $$",
        )
        .await
        .expect("the trigger function");
    db.connection()
        .execute_unprepared(
            "CREATE TRIGGER refuse_identity BEFORE INSERT ON user_identities \
             FOR EACH ROW EXECUTE FUNCTION refuse_identity()",
        )
        .await
        .expect("the trigger");
    let users = count(&db, "users").await;
    let error = federated::sign_in(
        db.connection(),
        &identity("sub-new", Some("new-user"), known(&["team"])),
        None,
        facts(),
        now,
    )
    .await
    .expect_err("the identity insert error is returned");
    assert!(matches!(error, AuthError::Database(_)), "{error:?}");
    assert_eq!(
        count(&db, "users").await,
        users,
        "the savepoint rolled back"
    );
    assert_eq!(
        count(&db, "audit_events WHERE action = 'user.create'").await,
        0
    );
}

#[tokio::test]
async fn a_stored_access_level_this_version_does_not_know_refuses_sign_in() {
    let db = TestDb::new().await.expect("a test database");
    let now = FIXTURE_INSTANT.fixed_offset();
    db.connection()
        .execute_unprepared("ALTER TABLE users DROP CONSTRAINT ck_users_access_level")
        .await
        .expect("the stored-value check is removed for the test row");
    let user = insert_user(
        &db,
        "broken",
        false,
        "read",
        true,
        &[],
        Some(Some(&["team"])),
    )
    .await;
    db.connection()
        .execute_unprepared(&format!(
            "UPDATE users SET access_level = 'owner' WHERE id = {user}"
        ))
        .await
        .expect("a User with an unknown level");
    let error = federated::sign_in(
        db.connection(),
        &identity("broken", Some("broken"), known(&["team"])),
        None,
        facts(),
        now,
    )
    .await
    .expect_err("an unknown stored level refuses sign-in");
    assert!(
        matches!(
            error,
            AuthError::Database(flakeradar_db::DbError::UnusableStoredValue {
                column: "access_level",
                ..
            })
        ),
        "{error:?}"
    );
}

#[tokio::test]
async fn unknown_groups_refuse_without_changing_sessions_groups_or_a_link() {
    let db = TestDb::new().await.expect("a test database");
    let now = FIXTURE_INSTANT.fixed_offset();
    seed_rules(
        &db,
        &[rule("team", AccessLevel::Write, false, &["acme/x"])],
        now,
    )
    .await;
    let user = insert_user(
        &db,
        "ada",
        false,
        "write",
        false,
        &["acme/x"],
        Some(Some(&["team"])),
    )
    .await;
    insert_session_and_grant(&db, user, now).await;

    let outcome = federated::sign_in(
        db.connection(),
        &identity("ada", Some("ada"), Groups::Unknown),
        None,
        facts(),
        now,
    )
    .await
    .expect("verdict");
    assert_eq!(
        outcome,
        SignInOutcome::Refused(SignInRefusal::UnknownGroups)
    );
    let (level, _, repos, groups) = access_and_repos(&db, user).await;
    assert_eq!(level, "write");
    assert_eq!(repos, vec!["acme/x".to_owned()]);
    assert_eq!(groups, Some(serde_json::json!(["team"])));
    assert_eq!(
        count(&db, &format!("sessions WHERE user_id = {user}")).await,
        1
    );
    assert_eq!(
        count(&db, &format!("oauth_grants WHERE user_id = {user}")).await,
        1
    );
    assert_eq!(
        count(
            &db,
            "audit_events WHERE action = 'login' AND outcome = 'failed' \
             AND detail->>'reason' = 'unknown_groups'"
        )
        .await,
        1
    );

    let target = insert_user(&db, "zero", true, "read", true, &[], None).await;
    insert_session_and_grant(&db, target, now).await;
    let link_id = make_link(&db, target, "zero-link", now).await;
    let outcome = federated::sign_in(
        db.connection(),
        &identity("zero", Some("zero"), Groups::Unknown),
        Some(link_id),
        facts(),
        now,
    )
    .await
    .expect("verdict");
    assert_eq!(
        outcome,
        SignInOutcome::Refused(SignInRefusal::UnknownGroups)
    );
    assert!(
        link::preview(db.connection(), "zero-link", now)
            .await
            .expect("preview")
            .is_some(),
        "a refused login does not use up the link"
    );
    assert_eq!(
        count(&db, &format!("user_identities WHERE user_id = {target}")).await,
        0
    );
    assert_eq!(
        count(&db, &format!("sessions WHERE user_id = {target}")).await,
        1,
        "a refused login leaves the earlier session alone"
    );
    assert_eq!(
        count(
            &db,
            &format!("users WHERE id = {target} AND password_hash IS NOT NULL")
        )
        .await,
        1
    );
}

#[tokio::test]
async fn no_group_match_resets_a_known_identity_and_stores_its_groups() {
    let db = TestDb::new().await.expect("a test database");
    let now = FIXTURE_INSTANT.fixed_offset();
    seed_rules(
        &db,
        &[rule("team", AccessLevel::Write, false, &["acme/x"])],
        now,
    )
    .await;
    let user = insert_user(
        &db,
        "ada",
        false,
        "write",
        false,
        &["acme/x"],
        Some(Some(&["team"])),
    )
    .await;
    insert_session_and_grant(&db, user, now).await;

    let outcome = federated::sign_in(
        db.connection(),
        &identity("ada", Some("ada"), known(&["other"])),
        None,
        facts(),
        now,
    )
    .await
    .expect("verdict");
    assert_eq!(outcome, SignInOutcome::Refused(SignInRefusal::NoGroupMatch));
    let (level, all, repos, groups) = access_and_repos(&db, user).await;
    assert_eq!(
        (level.as_str(), all, repos),
        ("read", false, Vec::new()),
        "a User with no matching rule loses the stale access"
    );
    assert_eq!(
        groups,
        Some(serde_json::json!(["other"])),
        "the known groups from the refused login are stored"
    );
    assert_eq!(
        count(&db, &format!("user_identities WHERE user_id = {user}")).await,
        1
    );
    assert_eq!(
        count(&db, &format!("sessions WHERE user_id = {user}")).await,
        0
    );
    assert_eq!(
        count(&db, &format!("oauth_grants WHERE user_id = {user}")).await,
        0
    );
    assert_eq!(
        count(
            &db,
            &format!(
                "audit_events WHERE action = 'user.update' AND target = '{user}' \
                 AND detail->>'source' = 'group_mapping' \
                 AND detail->'old'->>'access_level' = 'write' \
                 AND detail->'new'->>'access_level' = 'read'"
            )
        )
        .await,
        1
    );
    assert_eq!(
        count(
            &db,
            "audit_events WHERE action = 'login' AND outcome = 'denied' \
             AND detail->>'reason' = 'no_group_match'"
        )
        .await,
        1
    );
}

#[tokio::test]
async fn a_link_target_keeps_its_password_sessions_and_link_on_no_match() {
    let db = TestDb::new().await.expect("a test database");
    let now = FIXTURE_INSTANT.fixed_offset();
    seed_rules(
        &db,
        &[rule("team", AccessLevel::Write, false, &["acme/x"])],
        now,
    )
    .await;
    let target = insert_user(&db, "local", true, "write", false, &["acme/x"], None).await;
    insert_session_and_grant(&db, target, now).await;
    let link_id = make_link(&db, target, "local-link", now).await;

    let outcome = federated::sign_in(
        db.connection(),
        &identity("local", Some("local"), known(&["other"])),
        Some(link_id),
        facts(),
        now,
    )
    .await
    .expect("verdict");
    assert_eq!(outcome, SignInOutcome::Refused(SignInRefusal::NoGroupMatch));
    assert!(
        link::preview(db.connection(), "local-link", now)
            .await
            .expect("preview")
            .is_some(),
        "the link stays usable"
    );
    let (level, all, repos, groups) = access_and_repos(&db, target).await;
    assert_eq!(
        (level.as_str(), all, repos),
        ("write", false, vec!["acme/x".to_owned()])
    );
    assert_eq!(
        groups, None,
        "no identity or groups were written on the link path"
    );
    assert_eq!(
        count(
            &db,
            &format!("users WHERE id = {target} AND password_hash IS NOT NULL")
        )
        .await,
        1
    );
    assert_eq!(
        count(&db, &format!("sessions WHERE user_id = {target}")).await,
        1
    );
    assert_eq!(
        count(
            &db,
            &format!("audit_events WHERE action = 'user.update' AND target = '{target}'")
        )
        .await,
        0
    );

    let outcome = federated::sign_in(
        db.connection(),
        &identity("stranger", Some("stranger"), known(&["other"])),
        None,
        facts(),
        now,
    )
    .await
    .expect("verdict");
    assert_eq!(outcome, SignInOutcome::Refused(SignInRefusal::NoGroupMatch));
    assert_eq!(
        count(&db, "users WHERE username_key = 'stranger'").await,
        0,
        "a no-match login creates no User"
    );
    assert_eq!(
        count(
            &db,
            "audit_events WHERE action = 'login' AND outcome = 'denied' \
             AND detail->>'reason' = 'no_group_match'"
        )
        .await,
        2
    );
}

#[tokio::test]
async fn a_valid_link_applies_the_mapped_access_after_conversion() {
    let db = TestDb::new().await.expect("a test database");
    let now = FIXTURE_INSTANT.fixed_offset();
    seed_rules(
        &db,
        &[
            rule("team", AccessLevel::Write, false, &["acme/x"]),
            rule("boss", AccessLevel::Admin, true, &[]),
        ],
        now,
    )
    .await;
    let target = insert_user(&db, "convert", true, "read", true, &[], None).await;
    insert_session_and_grant(&db, target, now).await;
    let link_id = make_link(&db, target, "convert-link", now).await;

    let outcome = federated::sign_in(
        db.connection(),
        &identity("convert", Some("convert"), known(&["team"])),
        Some(link_id),
        facts(),
        now,
    )
    .await
    .expect("verdict");
    assert!(matches!(outcome, SignInOutcome::SignedIn { user_id, .. } if user_id == target));
    let (level, all, repos, groups) = access_and_repos(&db, target).await;
    assert_eq!((level.as_str(), all), ("write", false));
    assert_eq!(repos, vec!["acme/x".to_owned()]);
    assert_eq!(groups, Some(serde_json::json!(["team"])));
    assert_eq!(
        count(
            &db,
            &format!("users WHERE id = {target} AND password_hash IS NULL")
        )
        .await,
        1
    );
    assert_eq!(
        count(
            &db,
            &format!(
                "audit_events WHERE action = 'user.update' AND target = '{target}' \
                 AND detail->>'source' = 'group_mapping'"
            )
        )
        .await,
        1
    );
    assert_eq!(
        count(
            &db,
            &format!("audit_events WHERE action = 'user.convert' AND target = '{target}'")
        )
        .await,
        1
    );
    assert_eq!(
        count(&db, &format!("sessions WHERE user_id = {target}")).await,
        1,
        "conversion ends the earlier session and creates the new one"
    );
}

#[tokio::test]
async fn a_known_identity_gets_the_mapped_access_and_keeps_its_sessions() {
    let db = TestDb::new().await.expect("a test database");
    let now = FIXTURE_INSTANT.fixed_offset();
    seed_rules(
        &db,
        &[
            rule("team", AccessLevel::Write, false, &["acme/x"]),
            rule("boss", AccessLevel::Admin, true, &[]),
        ],
        now,
    )
    .await;
    let user = insert_user(&db, "ada", false, "read", false, &[], Some(Some(&["old"]))).await;
    insert_session_and_grant(&db, user, now).await;

    let outcome = federated::sign_in(
        db.connection(),
        &identity("ada", Some("ada"), known(&["team"])),
        None,
        facts(),
        now,
    )
    .await
    .expect("verdict");
    assert!(matches!(outcome, SignInOutcome::SignedIn { user_id, .. } if user_id == user));
    let (level, all, repos, groups) = access_and_repos(&db, user).await;
    assert_eq!((level.as_str(), all), ("write", false));
    assert_eq!(repos, vec!["acme/x".to_owned()]);
    assert_eq!(groups, Some(serde_json::json!(["team"])));
    assert_eq!(
        count(&db, &format!("sessions WHERE user_id = {user}")).await,
        2,
        "a Scope change keeps the earlier session and adds the new one"
    );
    assert_eq!(
        count(
            &db,
            &format!(
                "audit_events WHERE action = 'user.update' AND target = '{user}' \
                 AND detail->>'source' = 'group_mapping'"
            )
        )
        .await,
        1
    );
    assert_eq!(
        scalar(
            &db,
            &format!(
                "SELECT count(*)::bigint AS value FROM users WHERE id = {user} \
                 AND last_provider_login_at = '{now}'::timestamptz"
            )
        )
        .await,
        1
    );

    let outcome = federated::sign_in(
        db.connection(),
        &identity("ada", Some("renamed-provider-name"), known(&["boss"])),
        None,
        facts(),
        now,
    )
    .await
    .expect("verdict");
    assert!(matches!(outcome, SignInOutcome::SignedIn { .. }));
    let (level, all, repos, groups) = access_and_repos(&db, user).await;
    assert_eq!((level.as_str(), all, repos), ("admin", true, Vec::new()));
    assert_eq!(groups, Some(serde_json::json!(["boss"])));
    assert_eq!(
        scalar(
            &db,
            &format!(
                "SELECT count(*)::bigint AS value FROM users WHERE id = {user} \
                 AND username = 'ada' AND username_key = 'ada'"
            )
        )
        .await,
        1,
        "a known identity keeps its FlakeRadar username"
    );
    assert_eq!(
        count(
            &db,
            &format!(
                "audit_events WHERE action = 'user.update' AND target = '{user}' \
                 AND detail->>'source' = 'group_mapping'"
            )
        )
        .await,
        2
    );
}

#[tokio::test]
async fn a_mapped_login_and_access_change_keep_a_link_but_losing_all_access_cancels_it() {
    let db = TestDb::new().await.expect("a test database");
    let now = FIXTURE_INSTANT.fixed_offset();
    let write_rule = rule("team", AccessLevel::Write, false, &["acme/x"]);
    seed_rules(&db, std::slice::from_ref(&write_rule), now).await;
    let user = insert_user(&db, "ada", false, "read", true, &[], Some(Some(&["team"]))).await;
    make_link(&db, user, "mapped-link", now).await;

    let outcome = federated::sign_in(
        db.connection(),
        &identity("ada", Some("ada"), known(&["team"])),
        None,
        facts(),
        now,
    )
    .await
    .expect("verdict");
    assert!(
        matches!(outcome, SignInOutcome::SignedIn { user_id, .. } if user_id == user),
        "{outcome:?}"
    );
    assert!(
        link::preview(db.connection(), "mapped-link", now)
            .await
            .expect("preview")
            .is_some(),
        "a mapped login keeps the unused link"
    );

    let read_rule = rule("team", AccessLevel::Read, true, &[]);
    let preview = preview_rules(db.connection(), std::slice::from_ref(&read_rule), None)
        .await
        .expect("preview");
    assert_eq!((preview.lose, preview.change), (0, 1));
    let saved = replace_rules(
        db.connection(),
        std::slice::from_ref(&read_rule),
        &preview,
        std::slice::from_ref(&write_rule),
        &Caller::cli(),
        None,
        now,
    )
    .await
    .expect("the save commits");
    assert_eq!((saved.lose, saved.change), (0, 1));
    assert!(
        link::preview(db.connection(), "mapped-link", now)
            .await
            .expect("preview")
            .is_some(),
        "a save that keeps access keeps the unused link"
    );

    let losing_rule = rule("boss", AccessLevel::Read, true, &[]);
    let preview = preview_rules(db.connection(), std::slice::from_ref(&losing_rule), None)
        .await
        .expect("preview");
    assert_eq!(preview.lose, 1);
    let saved = replace_rules(
        db.connection(),
        std::slice::from_ref(&losing_rule),
        &preview,
        std::slice::from_ref(&read_rule),
        &Caller::cli(),
        None,
        now,
    )
    .await
    .expect("the save commits");
    assert_eq!(saved.lose, 1);
    assert!(
        link::preview(db.connection(), "mapped-link", now)
            .await
            .expect("preview")
            .is_none(),
        "a save that removes all access cancels the unused link"
    );
    assert_eq!(
        count(
            &db,
            &format!(
                "audit_events WHERE action = 'link.cancel' AND target = '{user}' \
                 AND detail->>'reason' = 'group_mapping.update'"
            )
        )
        .await,
        1
    );
}

#[tokio::test]
async fn a_first_login_creates_the_user_with_the_mapped_access_and_audits_it() {
    let db = TestDb::new().await.expect("a test database");
    let now = FIXTURE_INSTANT.fixed_offset();
    seed_rules(
        &db,
        &[
            rule("team", AccessLevel::Write, false, &["acme/x"]),
            rule("boss", AccessLevel::Admin, true, &[]),
        ],
        now,
    )
    .await;

    let outcome = federated::sign_in(
        db.connection(),
        &identity("new-sub", Some("alice"), known(&["team"])),
        None,
        facts(),
        now,
    )
    .await
    .expect("verdict");
    let SignInOutcome::SignedIn { user_id, .. } = outcome else {
        panic!("expected SignedIn, got {outcome:?}");
    };
    let row = db
        .connection()
        .query_one_raw(Statement::from_string(
            sea_orm::DbBackend::Postgres,
            format!(
                "SELECT username, created_by_name, password_hash, access_level, all_repos \
                   FROM users WHERE id = {user_id}"
            ),
        ))
        .await
        .expect("the User is readable")
        .expect("one row");
    assert_eq!(
        row.try_get::<String>("", "created_by_name").expect("name"),
        "identity provider"
    );
    assert_eq!(
        row.try_get::<String>("", "username").expect("username"),
        "alice"
    );
    assert_eq!(
        row.try_get::<Option<String>>("", "password_hash")
            .expect("hash"),
        None
    );
    assert_eq!(
        row.try_get::<String>("", "access_level").expect("level"),
        "write"
    );
    let (_, all, repos, groups) = access_and_repos(&db, user_id).await;
    assert_eq!((all, repos), (false, vec!["acme/x".to_owned()]));
    assert_eq!(groups, Some(serde_json::json!(["team"])));
    assert_eq!(
        count(&db, &format!("sessions WHERE user_id = {user_id}")).await,
        1
    );
    let detail: serde_json::Value = db
        .connection()
        .query_one_raw(Statement::from_string(
            sea_orm::DbBackend::Postgres,
            format!(
                "SELECT detail FROM audit_events \
                  WHERE action = 'user.create' AND target = '{user_id}'"
            ),
        ))
        .await
        .expect("audit row")
        .expect("one row")
        .try_get("", "detail")
        .expect("detail");
    assert_eq!(detail["provider_username"], "alice");
    assert_eq!(detail["login_method"], "federated");
    assert_eq!(detail["name"], "alice");
    assert_eq!(
        count(
            &db,
            "audit_events WHERE action = 'login' AND outcome = 'ok' \
             AND detail->>'method' = 'provider'"
        )
        .await,
        1
    );

    let outcome = federated::sign_in(
        db.connection(),
        &identity("boss-sub", Some("root"), known(&["boss"])),
        None,
        facts(),
        now,
    )
    .await
    .expect("verdict");
    let SignInOutcome::SignedIn { user_id, .. } = outcome else {
        panic!("expected SignedIn, got {outcome:?}");
    };
    let (level, all, repos, _) = access_and_repos(&db, user_id).await;
    assert_eq!((level.as_str(), all, repos), ("admin", true, Vec::new()));
}

#[tokio::test]
async fn a_first_login_without_a_usable_username_is_refused() {
    let db = TestDb::new().await.expect("a test database");
    let now = FIXTURE_INSTANT.fixed_offset();
    seed_rules(
        &db,
        &[rule("team", AccessLevel::Write, false, &["acme/x"])],
        now,
    )
    .await;
    for username in [None, Some("   "), Some("bad\nname"), Some(&"x".repeat(101))] {
        let outcome = federated::sign_in(
            db.connection(),
            &identity("missing-sub", username, known(&["team"])),
            None,
            facts(),
            now,
        )
        .await
        .expect("verdict");
        assert_eq!(
            outcome,
            SignInOutcome::Refused(SignInRefusal::UsernameMissing)
        );
    }
    assert_eq!(
        count(&db, "users WHERE username_key = 'missing-sub'").await,
        0
    );
    assert_eq!(
        count(
            &db,
            "audit_events WHERE action = 'login' AND outcome = 'failed' \
             AND detail->>'reason' = 'username_missing'"
        )
        .await,
        4
    );
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "the scenario sets up its rows, runs the race and checks the stored result"
)]
async fn first_logins_number_colliding_usernames_up_to_fifty_attempts() {
    let db = TestDb::new().await.expect("a test database");
    let now = FIXTURE_INSTANT.fixed_offset();
    seed_rules(&db, &[rule("team", AccessLevel::Read, true, &[])], now).await;

    let first_identity = identity("sub-a", Some("alice"), known(&["team"]));
    let second_identity = identity("sub-b", Some("alice"), known(&["team"]));
    let (first, second) = tokio::join!(
        federated::sign_in(db.connection(), &first_identity, None, facts(), now,),
        federated::sign_in(db.connection(), &second_identity, None, facts(), now,)
    );
    assert!(matches!(
        first.expect("verdict"),
        SignInOutcome::SignedIn { .. }
    ));
    assert!(matches!(
        second.expect("verdict"),
        SignInOutcome::SignedIn { .. }
    ));
    let mut names: Vec<String> = db
        .connection()
        .query_all_raw(Statement::from_string(
            sea_orm::DbBackend::Postgres,
            "SELECT username FROM users WHERE username_key IN ('alice', 'alice-2') \
             ORDER BY username_key"
                .to_owned(),
        ))
        .await
        .expect("query")
        .into_iter()
        .map(|row| row.try_get("", "username").expect("name"))
        .collect();
    names.sort();
    assert_eq!(names, vec!["alice".to_owned(), "alice-2".to_owned()]);

    let other = federated::sign_in(
        db.connection(),
        &identity("sub-c", Some("Alice"), known(&["team"])),
        None,
        facts(),
        now,
    )
    .await
    .expect("verdict");
    assert!(matches!(other, SignInOutcome::SignedIn { .. }));
    assert_eq!(
        scalar(
            &db,
            "SELECT count(*)::bigint AS value FROM users WHERE username = 'Alice-3'"
        )
        .await,
        1,
        "a capital A collides with the lowercase key and takes the next number"
    );

    let long = "z".repeat(100);
    let first_long = insert_user(&db, &long, true, "read", true, &[], None).await;
    let _ = first_long;
    let outcome = federated::sign_in(
        db.connection(),
        &identity("sub-long", Some(&long), known(&["team"])),
        None,
        facts(),
        now,
    )
    .await
    .expect("verdict");
    assert!(matches!(outcome, SignInOutcome::SignedIn { .. }));
    assert_eq!(
        scalar(
            &db,
            &format!(
                "SELECT count(*)::bigint AS value FROM users \
                 WHERE username = '{}-2' AND length(username) = 100",
                "z".repeat(98)
            )
        )
        .await,
        1,
        "a long name loses trailing characters so the suffix fits in 100 characters"
    );

    let db = TestDb::new().await.expect("a test database");
    seed_rules(&db, &[rule("team", AccessLevel::Read, true, &[])], now).await;
    for number in 1..=50 {
        let name = if number == 1 {
            "bob".to_owned()
        } else {
            format!("bob-{number}")
        };
        let _ = insert_user(&db, &name, true, "read", true, &[], None).await;
    }
    let outcome = federated::sign_in(
        db.connection(),
        &identity("bob-sub", Some("bob"), known(&["team"])),
        None,
        facts(),
        now,
    )
    .await
    .expect("verdict");
    assert_eq!(
        outcome,
        SignInOutcome::Refused(SignInRefusal::UsernameMissing)
    );
    assert_eq!(
        count(&db, "users WHERE username = 'bob-51'").await,
        0,
        "numbering stops after fifty attempts"
    );
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one scenario checks the local User and the numbered first-login User across two logins"
)]
async fn a_provider_identity_with_a_local_users_username_never_touches_the_local_user() {
    let db = TestDb::new().await.expect("a test database");
    let now = FIXTURE_INSTANT.fixed_offset();
    seed_rules(
        &db,
        &[rule("team", AccessLevel::Write, false, &["acme/x"])],
        now,
    )
    .await;
    let local = insert_user(&db, "ada", true, "admin", true, &[], None).await;
    insert_session_and_grant(&db, local, now).await;
    let local_unchanged = format!(
        "users WHERE id = {local} AND username = 'ada' AND username_key = 'ada' \
         AND password_hash = '$argon2id$placeholder' AND access_level = 'admin' \
         AND all_repos = true AND disabled_at IS NULL AND must_change_password = false"
    );
    assert_eq!(count(&db, &local_unchanged).await, 1);
    assert_eq!(
        count(&db, &format!("sessions WHERE user_id = {local}")).await,
        1
    );
    assert_eq!(
        count(&db, &format!("oauth_grants WHERE user_id = {local}")).await,
        1
    );
    assert_eq!(
        count(&db, &format!("user_identities WHERE user_id = {local}")).await,
        0
    );
    let users_before = count(&db, "users").await;

    let outcome = federated::sign_in(
        db.connection(),
        &identity("sub-collide", Some("ada"), known(&["team"])),
        None,
        facts(),
        now,
    )
    .await
    .expect("verdict");
    let new_user = match outcome {
        SignInOutcome::SignedIn { user_id, .. } => user_id,
        other => panic!("the colliding username must create a new User, got {other:?}"),
    };
    assert_ne!(new_user, local);
    assert_eq!(count(&db, &local_unchanged).await, 1);
    assert_eq!(
        count(&db, &format!("sessions WHERE user_id = {local}")).await,
        1
    );
    assert_eq!(
        count(&db, &format!("oauth_grants WHERE user_id = {local}")).await,
        1
    );
    assert_eq!(
        count(&db, &format!("user_identities WHERE user_id = {local}")).await,
        0
    );
    assert_eq!(count(&db, "users").await, users_before + 1);
    assert_eq!(
        count(
            &db,
            &format!(
                "users WHERE id = {new_user} AND username = 'ada-2' \
                 AND username_key = 'ada-2' AND password_hash IS NULL \
                 AND access_level = 'write' AND all_repos = false"
            )
        )
        .await,
        1
    );
    assert_eq!(
        count(
            &db,
            &format!("user_repos WHERE user_id = {new_user} AND repo_name = 'acme/x'")
        )
        .await,
        1
    );
    assert_eq!(
        count(
            &db,
            &format!(
                "user_identities WHERE user_id = {new_user} \
                 AND issuer = 'https://issuer.example' AND subject = 'sub-collide'"
            )
        )
        .await,
        1
    );

    let again = federated::sign_in(
        db.connection(),
        &identity("sub-collide", Some("ada"), known(&["team"])),
        None,
        facts(),
        now,
    )
    .await
    .expect("verdict");
    assert!(
        matches!(again, SignInOutcome::SignedIn { user_id, .. } if user_id == new_user),
        "the known identity signs in again, not the local User"
    );
    assert_eq!(count(&db, &local_unchanged).await, 1);
    assert_eq!(
        count(&db, &format!("sessions WHERE user_id = {local}")).await,
        1
    );
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "the scenario sets up its rows, runs the race and checks the stored result"
)]
async fn a_save_and_many_logins_at_once_leave_no_old_rule_access() {
    let db = TestDb::new().await.expect("a test database");
    let now = FIXTURE_INSTANT.fixed_offset();
    let _admin = insert_user(&db, "admin", true, "admin", true, &[], None).await;
    let old_rule = rule("team", AccessLevel::Read, true, &[]);
    seed_rules(&db, std::slice::from_ref(&old_rule), now).await;

    insert_numbered_federated_users(&db, 200).await;

    let new_rule = rule("team", AccessLevel::Write, false, &["acme/x"]);
    let new_rules = vec![new_rule.clone()];
    let preview = preview_rules(db.connection(), &new_rules, None)
        .await
        .expect("preview");
    assert_eq!(preview.change, 200);

    let last_user = scalar(
        &db,
        "SELECT max(id)::bigint AS value FROM users WHERE username_key LIKE 'user-%'",
    )
    .await;
    let blocker = db.connection().begin().await.expect("a transaction");
    blocker
        .execute_unprepared(&format!(
            "SELECT id FROM users WHERE id = {last_user} FOR UPDATE"
        ))
        .await
        .expect("the test holds the last User row so the save keeps the mapping lock");
    let save_connection = db.connection().clone();
    let save_rules = new_rules.clone();
    let save_preview = preview;
    let save_before = vec![old_rule.clone()];
    let save = tokio::spawn(async move {
        replace_rules(
            &save_connection,
            &save_rules,
            &save_preview,
            &save_before,
            &Caller::cli(),
            None,
            now,
        )
        .await
    });
    wait_for_exclusive_mapping_lock(&db).await;
    let mut logins = Vec::new();
    for index in 0..20 {
        let connection = db.connection().clone();
        logins.push(tokio::spawn(async move {
            federated::sign_in(
                &connection,
                &identity(&format!("subject-{index}"), None, known(&["team"])),
                None,
                facts(),
                now,
            )
            .await
        }));
    }
    // The pool has five connections: the blocker and the save hold two, and
    // the three remaining connections let three logins wait on the shared
    // lock. The other logins wait for a pool connection. The probe uses its
    // own connection so it cannot compete with the logins for the pool, and it
    // is scoped to this database and the exclusive mode so a lock in another
    // test database cannot look like the save.
    let probe = connect_session(db.url(), DbSettings::default())
        .await
        .expect("a separate probe connection");
    wait_for_lock_wait_count_on(&probe, "pg_advisory_xact_lock_shared", 3).await;
    probe.close().await.expect("the probe closes");
    blocker.commit().await.expect("the save resumes");
    for login in logins {
        let outcome = login
            .await
            .expect("the login task finishes")
            .expect("no database error");
        assert!(
            matches!(outcome, SignInOutcome::SignedIn { .. }),
            "a login during the save succeeds: {outcome:?}"
        );
    }
    let saved = save
        .await
        .expect("the save task finishes")
        .expect("the save commits");
    assert_eq!(saved.change, 200);

    let user = scalar(
        &db,
        "SELECT id AS value FROM users WHERE username_key = 'user-21'",
    )
    .await;
    let outcome = federated::sign_in(
        db.connection(),
        &identity("subject-21", None, known(&["team"])),
        None,
        facts(),
        now,
    )
    .await
    .expect("fresh login");
    assert!(
        matches!(outcome, SignInOutcome::SignedIn { user_id, .. } if user_id == user),
        "{outcome:?}"
    );
    let (level, all, repos, _) = access_and_repos(&db, user).await;
    assert_eq!(
        (level.as_str(), all, repos),
        ("write", false, vec!["acme/x".to_owned()]),
        "a login after the save reads the new rules"
    );

    let large_statements = count_save_statements(
        &db,
        std::slice::from_ref(&old_rule),
        std::slice::from_ref(&new_rule),
        200,
        now,
    )
    .await;

    let small_db = TestDb::new().await.expect("a small test database");
    seed_rules(&small_db, std::slice::from_ref(&new_rule), now).await;
    insert_numbered_federated_users(&small_db, 2).await;
    small_db
        .connection()
        .execute_unprepared(
            "UPDATE users SET access_level = 'write', all_repos = false \
              WHERE username_key LIKE 'user-%'; \
             INSERT INTO user_repos (user_id, repo_name) \
             SELECT id, 'acme/x' FROM users WHERE username_key LIKE 'user-%'",
        )
        .await
        .expect("the two Users hold the old rule's access");
    let small_statements = count_save_statements(
        &small_db,
        std::slice::from_ref(&old_rule),
        std::slice::from_ref(&new_rule),
        2,
        now,
    )
    .await;
    assert!(
        large_statements > 0,
        "the statement log captures the save statements"
    );
    assert_eq!(
        small_statements, large_statements,
        "a save runs the same number of statements for 2 and 200 changed Users: \
         {small_statements} and {large_statements}"
    );
}

async fn wait_for_exclusive_mapping_lock(db: &TestDb) {
    let connection = db.connection().clone();
    wait_until("the save holds the exclusive mapping lock", || {
        let connection = connection.clone();
        async move {
            let row = connection
                .query_one_raw(Statement::from_string(
                    sea_orm::DbBackend::Postgres,
                    "SELECT count(*)::bigint AS n FROM pg_locks \
                      WHERE locktype = 'advisory' AND mode = 'ExclusiveLock' \
                        AND granted AND objsubid = 1 \
                        AND classid = 0 AND objid = 726300004 \
                        AND database = (SELECT oid FROM pg_database \
                                         WHERE datname = current_database())"
                        .to_owned(),
                ))
                .await
                .expect("the lock probe runs")
                .expect("one row");
            row.try_get::<i64>("", "n").expect("count") > 0
        }
    })
    .await;
}

async fn wait_for_lock_wait(db: &TestDb, sql_fragment: &str) {
    let connection = db.connection().clone();
    wait_until("a statement waits on the lock", || {
        let connection = connection.clone();
        let fragment = sql_fragment.to_owned();
        async move {
            let row = connection
                .query_one_raw(Statement::from_string(
                    sea_orm::DbBackend::Postgres,
                    format!(
                        "SELECT count(*)::bigint AS n FROM pg_stat_activity \
                          WHERE datname = current_database() \
                            AND wait_event_type = 'Lock' \
                            AND query ILIKE '%{fragment}%'"
                    ),
                ))
                .await
                .expect("the lock probe runs")
                .expect("one row");
            row.try_get::<i64>("", "n").expect("count") > 0
        }
    })
    .await;
}

async fn wait_for_lock_wait_count(db: &TestDb, sql_fragment: &str, expected: i64) {
    wait_for_lock_wait_count_on(db.connection(), sql_fragment, expected).await;
}

async fn wait_for_lock_wait_count_on(
    connection: &DatabaseConnection,
    sql_fragment: &str,
    expected: i64,
) {
    wait_until("the statements wait on the lock", || {
        let fragment = sql_fragment.to_owned();
        let connection = connection.clone();
        async move {
            let row = connection
                .query_one_raw(Statement::from_string(
                    sea_orm::DbBackend::Postgres,
                    format!(
                        "SELECT count(*)::bigint AS n FROM pg_stat_activity \
                          WHERE datname = current_database() \
                            AND wait_event_type = 'Lock' \
                            AND query ILIKE '%{fragment}%'"
                    ),
                ))
                .await
                .expect("the lock probe runs")
                .expect("one row");
            row.try_get::<i64>("", "n").expect("count") >= expected
        }
    })
    .await;
}

#[tokio::test]
async fn a_save_a_link_login_and_a_patch_do_not_form_a_lock_cycle() {
    let db = TestDb::new().await.expect("a test database");
    let now = FIXTURE_INSTANT.fixed_offset();
    let admin = insert_user(&db, "admin", true, "admin", true, &[], None).await;
    let target = insert_user(&db, "patch-target", true, "read", true, &[], None).await;
    let link_user = insert_user(&db, "link-user", true, "read", true, &[], None).await;
    let link_id = make_link(&db, link_user, "cycle-link", now).await;
    let preview = preview_rules(db.connection(), &[], None)
        .await
        .expect("preview");
    let holder = db.connection().begin().await.expect("a transaction");
    holder
        .execute_unprepared(&format!(
            "SELECT id FROM users WHERE id = {admin} FOR UPDATE"
        ))
        .await
        .expect("the blocker holds the local admin row");
    let connection = db.connection().clone();
    let patch = tokio::spawn(async move {
        flakeradar_db::auth::update_user(
            &connection,
            target,
            &UserPatch {
                access_level: Some(AccessLevel::Write),
                all_repos: Some(true),
                repos: None,
            },
            &Caller::cli(),
            None,
            now,
        )
        .await
    });
    wait_for_lock_wait(&db, "access_level =").await;
    let held_by_patch = scalar(
        &db,
        "SELECT count(*)::bigint AS value \
           FROM pg_locks l JOIN pg_stat_activity a ON a.pid = l.pid \
          WHERE a.datname = current_database() \
            AND a.wait_event_type = 'Lock' \
            AND a.query ILIKE '%access_level =%' \
            AND l.locktype = 'advisory' AND l.mode = 'ShareLock' AND l.granted \
            AND l.classid = 0 AND l.objid = 726300004 AND l.objsubid = 1",
    )
    .await;
    assert_eq!(
        held_by_patch, 1,
        "the PATCH holds the shared mapping lock while it waits on an admin row"
    );
    let connection = db.connection().clone();
    let login = tokio::spawn(async move {
        federated::sign_in(
            &connection,
            &identity("link-sub", Some("link-user"), known(&[])),
            Some(link_id),
            facts(),
            now,
        )
        .await
    });
    wait_for_lock_wait_count(&db, "access_level =", 2).await;
    let connection = db.connection().clone();
    let save = tokio::spawn(async move {
        replace_rules(&connection, &[], &preview, &[], &Caller::cli(), None, now).await
    });
    wait_for_lock_wait(&db, "pg_advisory_xact_lock($1)").await;
    holder.rollback().await.expect("the blocker releases");
    let patch = patch.await.expect("the patch task finishes");
    assert!(patch.is_ok(), "the patch completes: {patch:?}");
    let login = login.await.expect("the login task finishes");
    assert!(
        matches!(login, Ok(SignInOutcome::SignedIn { user_id, .. }) if user_id == link_user),
        "the link login completes: {login:?}"
    );
    let save = save.await.expect("the save task finishes");
    assert!(save.is_ok(), "the save completes: {save:?}");
}

#[tokio::test]
async fn a_link_that_moves_to_another_user_before_the_claim_is_refused() {
    let db = TestDb::new().await.expect("a test database");
    let now = FIXTURE_INSTANT.fixed_offset();
    let admin = insert_user(&db, "admin", true, "admin", true, &[], None).await;
    let first = insert_user(&db, "first", true, "read", true, &[], None).await;
    let second = insert_user(&db, "second", true, "read", true, &[], None).await;
    let link_id = make_link(&db, first, "move-link", now).await;
    let holder = db.connection().begin().await.expect("a transaction");
    holder
        .execute_unprepared(&format!(
            "SELECT id FROM users WHERE id = {admin} FOR UPDATE"
        ))
        .await
        .expect("the blocker holds the local admin row");
    let connection = db.connection().clone();
    let login = tokio::spawn(async move {
        federated::sign_in(
            &connection,
            &identity("move-sub", Some("mover"), known(&[])),
            Some(link_id),
            facts(),
            now,
        )
        .await
    });
    wait_for_lock_wait(&db, "access_level =").await;
    holder
        .execute_unprepared(&format!(
            "UPDATE user_login_links SET user_id = {second} WHERE id = {link_id}"
        ))
        .await
        .expect("the link moves to another User");
    holder.commit().await.expect("the move commits");
    let outcome = login
        .await
        .expect("the login task finishes")
        .expect("no database error");
    assert_eq!(outcome, SignInOutcome::Refused(SignInRefusal::LinkUnknown));
    assert!(
        link::preview(db.connection(), "move-link", now)
            .await
            .expect("preview")
            .is_some(),
        "the moved link is not spent"
    );
}

#[tokio::test]
async fn a_sign_in_times_out_busy_without_writing_or_using_a_link() {
    let db = TestDb::new().await.expect("a test database");
    let now = FIXTURE_INSTANT.fixed_offset();
    seed_rules(
        &db,
        &[rule("team", AccessLevel::Write, false, &["acme/x"])],
        now,
    )
    .await;
    let user = insert_user(&db, "ada", false, "read", true, &[], Some(Some(&["team"]))).await;
    let audits = count(&db, "audit_events").await;
    let holder = db.connection().begin().await.expect("a transaction");
    holder
        .execute_unprepared("SELECT pg_advisory_xact_lock(726300004)")
        .await
        .expect("the save holds the exclusive mapping lock");
    let outcome = federated::sign_in_with_wait(
        db.connection(),
        &identity("ada", Some("ada"), known(&["team"])),
        None,
        facts(),
        now,
        "200ms",
    )
    .await
    .expect("no database error");
    holder.rollback().await.expect("the lock releases");
    assert_eq!(outcome, SignInOutcome::Busy);
    assert_eq!(count(&db, "audit_events").await, audits, "no Audit row");
    let (level, all, repos, _) = access_and_repos(&db, user).await;
    assert_eq!(
        (level, all, repos),
        ("read".to_owned(), true, Vec::new()),
        "nothing was written"
    );
    assert_eq!(
        count(&db, &format!("sessions WHERE user_id = {user}")).await,
        0
    );

    let target = insert_user(&db, "zero", true, "read", true, &[], None).await;
    let link_id = make_link(&db, target, "zero-link", now).await;
    let holder = db.connection().begin().await.expect("a transaction");
    holder
        .execute_unprepared("SELECT pg_advisory_xact_lock(726300004)")
        .await
        .expect("the save holds the exclusive mapping lock");
    let audits = count(&db, "audit_events").await;
    let outcome = federated::sign_in_with_wait(
        db.connection(),
        &identity("zero", Some("zero"), known(&["team"])),
        Some(link_id),
        facts(),
        now,
        "200ms",
    )
    .await
    .expect("no database error");
    holder.rollback().await.expect("the lock releases");
    assert_eq!(outcome, SignInOutcome::Busy);
    assert!(
        link::preview(db.connection(), "zero-link", now)
            .await
            .expect("preview")
            .is_some(),
        "the link is not used"
    );
    assert_eq!(
        count(&db, "audit_events").await,
        audits,
        "still no Audit row"
    );
}

#[tokio::test]
async fn a_sign_in_cancelled_by_a_statement_timeout_is_an_error_without_writing() {
    let db = TestDb::new().await.expect("a test database");
    let now = FIXTURE_INSTANT.fixed_offset();
    seed_rules(
        &db,
        &[rule("team", AccessLevel::Write, false, &["acme/x"])],
        now,
    )
    .await;
    let user = insert_user(&db, "ada", false, "read", true, &[], Some(Some(&["team"]))).await;
    let target = insert_user(&db, "zero", true, "read", true, &[], None).await;
    let link_id = make_link(&db, target, "zero-link", now).await;
    let audits = count(&db, "audit_events").await;
    let holder = db.connection().begin().await.expect("a transaction");
    holder
        .execute_unprepared("SELECT pg_advisory_xact_lock(726300004)")
        .await
        .expect("the save holds the exclusive mapping lock");
    let short = connect_session(db.url(), DbSettings::new(0.2).expect("a command timeout"))
        .await
        .expect("a short-timeout connection");
    let error = federated::sign_in_with_wait(
        &short,
        &identity("zero", Some("zero"), known(&["team"])),
        Some(link_id),
        facts(),
        now,
        "10s",
    )
    .await
    .expect_err("a cancelled lock wait is an error, not Busy");
    holder.rollback().await.expect("the lock releases");
    assert!(
        matches!(error, AuthError::Database(_)),
        "a statement timeout is a database error: {error:?}"
    );
    short.close().await.expect("the short-timeout pool closes");
    assert_eq!(count(&db, "audit_events").await, audits, "no Audit row");
    let (level, all, repos, _) = access_and_repos(&db, user).await;
    assert_eq!(
        (level, all, repos),
        ("read".to_owned(), true, Vec::new()),
        "nothing was written"
    );
    assert_eq!(
        count(&db, &format!("sessions WHERE user_id = {target}")).await,
        0
    );
    assert!(
        link::preview(db.connection(), "zero-link", now)
            .await
            .expect("preview")
            .is_some(),
        "the link is not used"
    );
}

#[tokio::test]
async fn empty_rules_allow_an_unknown_groups_admin_to_sign_in() {
    let db = TestDb::new().await.expect("a test database");
    let now = FIXTURE_INSTANT.fixed_offset();
    let fed_admin = insert_user(&db, "fed-admin", false, "admin", true, &[], Some(None)).await;
    let preview = preview_rules(db.connection(), &[], None)
        .await
        .expect("preview");
    assert_eq!(preview.unknown_groups, 1);
    assert_eq!(preview.admins_local, 0);
    assert_eq!(preview.admins_after, 1);
    assert_eq!(preview.admins_unknown_groups, 0);
    let saved = replace_rules(
        db.connection(),
        &[],
        &preview,
        &[],
        &Caller::cli(),
        None,
        now,
    )
    .await;
    assert!(saved.is_ok(), "{saved:?}");
    let outcome = federated::sign_in(
        db.connection(),
        &identity("fed-admin", Some("fed-admin"), Groups::Unknown),
        None,
        facts(),
        now,
    )
    .await
    .expect("verdict");
    assert!(
        matches!(outcome, SignInOutcome::SignedIn { user_id, .. } if user_id == fed_admin),
        "{outcome:?}"
    );
}

#[tokio::test]
async fn two_first_logins_of_one_identity_answer_identity_in_use() {
    let db = TestDb::new().await.expect("a test database");
    let now = FIXTURE_INSTANT.fixed_offset();
    seed_rules(&db, &[rule("team", AccessLevel::Read, true, &[])], now).await;

    // Both logins must have read "identity unknown" before either tries to
    // insert a User. The uncommitted row holds the username_key both want, so
    // both logins wait on that insert until this transaction rolls back.
    let blocker = db.connection().begin().await.expect("a transaction");
    blocker
        .execute_unprepared(
            "INSERT INTO users \
             (username, username_key, password_hash, access_level, all_repos, \
              created_at, created_by_name) \
             VALUES ('alice', 'alice', NULL, 'read', true, now(), 'test')",
        )
        .await
        .expect("the blocker holds the username_key both logins want");

    let first_identity = identity("sub-a", Some("alice"), known(&["team"]));
    let second_identity = identity("sub-a", Some("alice"), known(&["team"]));
    let first_connection = db.connection().clone();
    let first = tokio::spawn(async move {
        federated::sign_in(&first_connection, &first_identity, None, facts(), now).await
    });
    let second_connection = db.connection().clone();
    let second = tokio::spawn(async move {
        federated::sign_in(&second_connection, &second_identity, None, facts(), now).await
    });
    wait_for_lock_wait_count(&db, "username_key", 2).await;
    blocker.rollback().await.expect("the blocker releases");

    let first = first
        .await
        .expect("the first login task finishes")
        .expect("no database error");
    let second = second
        .await
        .expect("the second login task finishes")
        .expect("no database error");
    assert_eq!(
        [&first, &second]
            .into_iter()
            .filter(|outcome| matches!(outcome, SignInOutcome::SignedIn { .. }))
            .count(),
        1,
        "one login wins: {first:?} {second:?}"
    );
    assert_eq!(
        [&first, &second]
            .into_iter()
            .filter(|outcome| {
                matches!(
                    outcome,
                    SignInOutcome::Refused(SignInRefusal::IdentityInUse)
                )
            })
            .count(),
        1,
        "the other login meets the identity constraint: {first:?} {second:?}"
    );
    assert_eq!(
        count(&db, "users WHERE username_key LIKE 'alice%'").await,
        1,
        "the rolled-back savepoint leaves no orphan User"
    );
}

#[tokio::test]
async fn repeated_no_match_logins_do_not_audit_equal_access() {
    let db = TestDb::new().await.expect("a test database");
    let now = FIXTURE_INSTANT.fixed_offset();
    seed_rules(
        &db,
        &[rule("team", AccessLevel::Write, false, &["acme/x"])],
        now,
    )
    .await;
    let user = insert_user(
        &db,
        "ada",
        false,
        "write",
        false,
        &["acme/x"],
        Some(Some(&["team"])),
    )
    .await;
    for _ in 0..3 {
        let outcome = federated::sign_in(
            db.connection(),
            &identity("ada", Some("ada"), known(&["other"])),
            None,
            facts(),
            now,
        )
        .await
        .expect("verdict");
        assert_eq!(outcome, SignInOutcome::Refused(SignInRefusal::NoGroupMatch));
    }
    assert_eq!(
        count(
            &db,
            &format!(
                "audit_events WHERE action = 'user.update' AND target = '{user}' \
                 AND detail->>'source' = 'group_mapping' \
                 AND detail->'old' = detail->'new'"
            )
        )
        .await,
        0,
        "no equal read-to-read Audit row"
    );
    assert_eq!(
        count(
            &db,
            &format!(
                "audit_events WHERE action = 'user.update' AND target = '{user}' \
                 AND detail->>'source' = 'group_mapping'"
            )
        )
        .await,
        1,
        "only the first loss changes access"
    );
}

#[tokio::test]
async fn a_change_at_login_keeps_sessions_and_grants() {
    let db = TestDb::new().await.expect("a test database");
    let now = FIXTURE_INSTANT.fixed_offset();
    seed_rules(
        &db,
        &[rule("team", AccessLevel::Read, false, &["acme/x"])],
        now,
    )
    .await;
    let user = insert_user(
        &db,
        "ada",
        false,
        "write",
        false,
        &["acme/x", "acme/y"],
        Some(Some(&["old"])),
    )
    .await;
    insert_session_and_grant(&db, user, now).await;
    let outcome = federated::sign_in(
        db.connection(),
        &identity("ada", Some("ada"), known(&["team"])),
        None,
        facts(),
        now,
    )
    .await
    .expect("verdict");
    assert!(matches!(outcome, SignInOutcome::SignedIn { .. }));
    let (level, all, repos, _) = access_and_repos(&db, user).await;
    assert_eq!(
        (level, all, repos),
        ("read".to_owned(), false, vec!["acme/x".to_owned()])
    );
    assert_eq!(
        count(&db, &format!("sessions WHERE user_id = {user}")).await,
        2
    );
    assert_eq!(
        count(&db, &format!("oauth_grants WHERE user_id = {user}")).await,
        1
    );
    assert_eq!(
        count(
            &db,
            &format!(
                "audit_events WHERE action = 'user.update' AND target = '{user}' \
                 AND detail->>'source' = 'group_mapping'"
            )
        )
        .await,
        1
    );
}

/// A one-connection session whose `application_name` is `name`.
async fn session_named(db: &TestDb, name: &str) -> DatabaseConnection {
    let session = connect_session(db.url(), DbSettings::default())
        .await
        .expect("a session opens");
    session
        .query_one_raw(Statement::from_sql_and_values(
            sea_orm::DbBackend::Postgres,
            "SELECT set_config('application_name', $1, false) AS name",
            [Value::from(name)],
        ))
        .await
        .expect("the application name sets")
        .expect("set_config answers a row");
    session
}

/// Takes session advisory lock `key` on a connection of its own.
async fn hold_advisory(db: &TestDb, key: i64) -> DatabaseConnection {
    let session = connect_session(db.url(), DbSettings::default())
        .await
        .expect("a holder session opens");
    session
        .execute_raw(Statement::from_sql_and_values(
            sea_orm::DbBackend::Postgres,
            "SELECT pg_advisory_lock($1)",
            [Value::from(key)],
        ))
        .await
        .expect("the holder takes the advisory lock");
    session
}

/// Releases `key` and closes the holder session.
async fn release_advisory(session: DatabaseConnection, key: i64) {
    session
        .query_one_raw(Statement::from_sql_and_values(
            sea_orm::DbBackend::Postgres,
            "SELECT pg_advisory_unlock($1) AS released",
            [Value::from(key)],
        ))
        .await
        .expect("the holder releases the advisory lock")
        .expect("pg_advisory_unlock answers a row");
    session.close().await.expect("the holder session closes");
}

/// Waits until the session named `app` waits on advisory lock `key`.
async fn wait_named_advisory(db: &TestDb, app: &str, key: i64) {
    let connection = db.connection().clone();
    let app = app.to_owned();
    wait_until(
        "the named session waits on the staged advisory lock",
        || {
            let connection = connection.clone();
            let app = app.clone();
            async move {
                let row = connection
                    .query_one_raw(Statement::from_sql_and_values(
                        sea_orm::DbBackend::Postgres,
                        "SELECT count(*)::bigint AS n \
                       FROM pg_stat_activity a JOIN pg_locks l ON l.pid = a.pid \
                      WHERE a.datname = current_database() \
                        AND a.application_name = $1 \
                        AND a.wait_event_type = 'Lock' \
                        AND l.locktype = 'advisory' AND NOT l.granted \
                        AND l.classid = 0 AND l.objid::bigint = $2 AND l.objsubid = 1",
                        [Value::from(app), Value::from(key)],
                    ))
                    .await
                    .expect("the lock wait query runs")
                    .expect("the lock wait query answers");
                row.try_get::<i64>("", "n").expect("a count") > 0
            }
        },
    )
    .await;
}

/// Stages two overlapping logins of one User: the login with `group-y`
/// (granting `acme/y`) commits first while the login with `group-x` (granting
/// `acme/x`) waits on the User row. The second login is the latest answer.
const STALE_REPO_RACE_KEY: i64 = 726_320_011;

async fn stale_repo_race(db: &TestDb, now: chrono::DateTime<chrono::FixedOffset>) -> (i64, String) {
    seed_rules(
        db,
        &[
            rule("group-x", AccessLevel::Write, false, &["acme/x"]),
            rule("group-y", AccessLevel::Write, false, &["acme/y"]),
        ],
        now,
    )
    .await;

    let first = federated::sign_in(
        db.connection(),
        &identity("sub-a", Some("ada"), known(&["group-x"])),
        None,
        facts(),
        now,
    )
    .await
    .expect("the first login runs");
    let user_id = match first {
        SignInOutcome::SignedIn { user_id, .. } => user_id,
        other => panic!("the first login must succeed, got {other:?}"),
    };

    db.connection()
        .execute_unprepared(&format!(
            "CREATE FUNCTION pause_login_a() RETURNS trigger LANGUAGE plpgsql AS $$ \
             BEGIN \
               IF current_setting('application_name', true) = 'login-a' \
                  AND NEW.action = 'login' THEN \
                 PERFORM pg_advisory_xact_lock({STALE_REPO_RACE_KEY}); \
               END IF; \
               RETURN NEW; \
             END $$; \
             CREATE TRIGGER pause_login_a BEFORE INSERT ON audit_events \
             FOR EACH ROW EXECUTE FUNCTION pause_login_a()"
        ))
        .await
        .expect("the login pause trigger installs");
    let holder = hold_advisory(db, STALE_REPO_RACE_KEY).await;

    let paused_session = session_named(db, "login-a").await;
    let login_a = tokio::spawn(async move {
        federated::sign_in(
            &paused_session,
            &identity("sub-a", None, known(&["group-y"])),
            None,
            facts(),
            now,
        )
        .await
    });
    wait_named_advisory(db, "login-a", STALE_REPO_RACE_KEY).await;

    let waiting_session = session_named(db, "login-b").await;
    let login_b = tokio::spawn(async move {
        federated::sign_in(
            &waiting_session,
            &identity("sub-a", None, known(&["group-x"])),
            None,
            facts(),
            now,
        )
        .await
    });
    wait_for_lock_wait(db, "FOR UPDATE OF u").await;

    release_advisory(holder, STALE_REPO_RACE_KEY).await;
    let outcome_a = login_a
        .await
        .expect("login A finishes")
        .expect("login A has no database error");
    assert!(
        matches!(outcome_a, SignInOutcome::SignedIn { user_id: id, .. } if id == user_id),
        "login A signed in: {outcome_a:?}"
    );
    let outcome_b = login_b
        .await
        .expect("login B finishes")
        .expect("login B has no database error");
    let secret_b = match outcome_b {
        SignInOutcome::SignedIn {
            user_id: id,
            secret,
        } if id == user_id => secret,
        other => panic!("login B signed in the same User, got {other:?}"),
    };
    (user_id, secret_b)
}

/// Two overlapping provider logins apply the latest login's mapped Repo.
#[tokio::test]
async fn overlapping_provider_logins_apply_the_latest_mapped_repos() {
    let db = TestDb::new().await.expect("a test database");
    let now = FIXTURE_INSTANT.fixed_offset();
    let (user_id, secret_b) = stale_repo_race(&db, now).await;

    let (level, all, repos, groups) = access_and_repos(&db, user_id).await;
    assert_eq!(
        (level.as_str(), all),
        ("write", false),
        "the latest rule sets write access"
    );
    assert_eq!(
        repos,
        vec!["acme/x".to_owned()],
        "the latest login's mapped Repo replaces the stale one"
    );
    assert_eq!(
        groups,
        Some(serde_json::json!(["group-x"])),
        "the stored groups are the latest login's answer"
    );

    let resolved =
        db_auth::resolve_session(db.connection(), &secret_b, now, chrono::Duration::days(30))
            .await
            .expect("the session resolves")
            .expect("login B's session is live");
    assert_eq!(resolved.access, AccessLevel::Write);
    assert_eq!(
        resolved.user.repos,
        vec!["acme/x".to_owned()],
        "login B's session can write only the Repo its groups grant"
    );
    assert!(
        matches!(&resolved.scope, Scope::Repos(scope) if scope.contains("acme/x") && !scope.contains("acme/y")),
        "the resolved Scope names the mapped Repo: {:?}",
        resolved.scope
    );
}

/// A provider group removal clears a Repo that an overlapping login left stale.
#[tokio::test]
async fn removing_the_provider_group_clears_the_previous_mapped_repo() {
    let db = TestDb::new().await.expect("a test database");
    let now = FIXTURE_INSTANT.fixed_offset();
    let (user_id, _) = stale_repo_race(&db, now).await;
    let (_, _, repos, _) = access_and_repos(&db, user_id).await;
    assert_eq!(
        repos,
        vec!["acme/x".to_owned()],
        "the overlapping login applied the latest Repo before the removal"
    );

    let outcome = federated::sign_in(
        db.connection(),
        &identity("sub-a", None, known(&[])),
        None,
        facts(),
        now,
    )
    .await
    .expect("the login runs");
    assert_eq!(
        outcome,
        SignInOutcome::Refused(SignInRefusal::NoGroupMatch),
        "no rule matches the empty group list"
    );
    let (level, all, repos, groups) = access_and_repos(&db, user_id).await;
    assert_eq!(
        (level.as_str(), all),
        ("read", false),
        "the placeholder access is stored"
    );
    assert!(repos.is_empty(), "the previous Repo is cleared");
    assert_eq!(groups, Some(serde_json::json!([])));
}

/// A link login that races a first login of the same identity refuses
/// `identity_in_use` and leaves the link, target and first login unchanged.
#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "the scenario stages the race and checks the rolled-back link, target and identity"
)]
async fn a_link_login_that_races_a_first_login_refuses_identity_in_use() {
    const KEY: i64 = 726_320_012;

    let db = TestDb::new().await.expect("a test database");
    let now = FIXTURE_INSTANT.fixed_offset();
    seed_rules(&db, &[rule("team", AccessLevel::Read, true, &[])], now).await;
    let target = insert_user(&db, "linked-user", true, "read", true, &[], None).await;
    let link_id = make_link(&db, target, "c-link-secret", now).await;

    db.connection()
        .execute_unprepared(&format!(
            "CREATE FUNCTION pause_link_identity() RETURNS trigger LANGUAGE plpgsql AS $$ \
             BEGIN \
               IF current_setting('application_name', true) = 'link-login' THEN \
                 PERFORM pg_advisory_xact_lock({KEY}); \
               END IF; \
               RETURN NEW; \
             END $$; \
             CREATE TRIGGER pause_link_identity BEFORE INSERT ON user_identities \
             FOR EACH ROW EXECUTE FUNCTION pause_link_identity()"
        ))
        .await
        .expect("the identity pause trigger installs");
    let holder = hold_advisory(&db, KEY).await;

    let link_db = session_named(&db, "link-login").await;
    let link_login = tokio::spawn(async move {
        federated::sign_in(
            &link_db,
            &identity("shared-sub", Some("linked-claim"), known(&["team"])),
            Some(link_id),
            facts(),
            now,
        )
        .await
    });
    wait_named_advisory(&db, "link-login", KEY).await;

    let first_login = federated::sign_in(
        db.connection(),
        &identity("shared-sub", Some("newcomer"), known(&["team"])),
        None,
        facts(),
        now,
    )
    .await
    .expect("the first login runs");
    let first_user = match first_login {
        SignInOutcome::SignedIn { user_id, .. } => user_id,
        other => panic!("the first login must succeed, got {other:?}"),
    };

    release_advisory(holder, KEY).await;
    let answer = link_login.await.expect("the link login task finishes");
    match answer {
        Ok(SignInOutcome::Refused(SignInRefusal::IdentityInUse)) => {}
        other => panic!("the link login refuses identity_in_use, got {other:?}"),
    }

    assert_eq!(
        count(
            &db,
            &format!("users WHERE id = {target} AND password_hash IS NOT NULL")
        )
        .await,
        1,
        "the failed link login left the target local"
    );
    assert_eq!(
        access_and_repos(&db, target).await.3,
        None,
        "the failed link login left no identity on the target"
    );
    assert!(
        link::preview(db.connection(), "c-link-secret", now)
            .await
            .expect("the link previews")
            .is_some(),
        "the failed link login left the link usable"
    );
    let owner = scalar(
        &db,
        "SELECT user_id AS value FROM user_identities \
          WHERE issuer = 'https://issuer.example' AND subject = 'shared-sub'",
    )
    .await;
    assert_eq!(owner, first_user, "the identity belongs to the first login");
    assert_eq!(
        count(
            &db,
            "audit_events WHERE action = 'login' AND outcome = 'denied' \
             AND detail->>'reason' = 'identity_in_use'"
        )
        .await,
        1,
        "the refusal is audited as identity_in_use"
    );
    assert_eq!(
        count(
            &db,
            &format!(
                "audit_events WHERE action IN ('link.use', 'user.convert') \
                 AND target = '{target}'"
            )
        )
        .await,
        0,
        "the rolled-back link login wrote no success audit entry"
    );
}
