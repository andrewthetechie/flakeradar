//! The auth foundation's detail paths: database helpers, filters, validation
//! and the failure arms the main flow does not reach.

// Rust guideline compliant 2026-07-21

#![expect(
    clippy::expect_used,
    reason = "a test fails loudly when a fixture or an answer is not what it should be"
)]

use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{HeaderMap, HeaderValue, Method, Request, StatusCode};
use chrono::{DateTime, Duration, FixedOffset, Utc};
use flakeradar::app::{AppState, build_app};
use flakeradar_core::auth::{AccessLevel, Caller, CallerKind, Scope as AccessScope, UserOut};
use flakeradar_db::audit::{self, AuditFilter, AuditRecord};
use flakeradar_db::auth::{
    self as db_auth, AuthError, NewToken, NewUser, TokenPatch, UserPatch, validate_username,
};
use flakeradar_test_support::{
    FixedClock, Reply, TestDb, make_junit, make_project, make_report, make_test_case, send,
    settings,
};
use sea_orm::ConnectionTrait as _;
use sea_orm::DbBackend;
use sea_orm::Statement;
use serde_json::{Value, json};

const PASSWORD: &str = "correct-horse-1!";
const ORIGIN: &str = "http://localhost:5173";

fn instant() -> DateTime<FixedOffset> {
    DateTime::parse_from_rfc3339("2026-07-21T12:00:00+00:00").expect("a fixed instant")
}

fn test_settings(pairs: &[(&str, &str)]) -> flakeradar::settings::Settings {
    settings(pairs)
}

fn app_at(db: &TestDb, pairs: &[(&str, &str)]) -> Router {
    let state = AppState::new(db.connection().clone(), Arc::new(test_settings(pairs)))
        .expect("the app state builds")
        .with_clock(Arc::new(FixedClock::new(instant())));
    build_app(state)
}

async fn seed_admin(db: &TestDb) -> (UserOut, String) {
    let new = NewUser {
        username: "root".to_owned(),
        password: PASSWORD.to_owned(),
        access_level: AccessLevel::Admin,
        all_repos: true,
        repos: Vec::new(),
        must_change_password: false,
        created_by: "test".to_owned(),
    };
    let user = db_auth::create_user(db.connection(), &new, &Caller::cli(), None, instant())
        .await
        .expect("the admin is created");
    let (_id, secret) = db_auth::create_session(db.connection(), user.id, instant(), None, None)
        .await
        .expect("the session is created");
    (user, format!("flakeradar_session={secret}"))
}

async fn seed_token(db: &TestDb, name: &str, access: AccessLevel, repos: &[&str]) -> String {
    let new = NewToken {
        name: name.to_owned(),
        access_level: access,
        all_repos: repos.is_empty(),
        repos: repos.iter().map(|repo| (*repo).to_owned()).collect(),
        expires_at: None,
    };
    db_auth::create_token(db.connection(), &new, &Caller::cli(), None, instant())
        .await
        .expect("the token is created")
        .secret
}

async fn send_json(
    app: &Router,
    method: Method,
    uri: &str,
    headers: &[(&str, &str)],
    body: Option<Value>,
) -> Reply {
    let mut builder = Request::builder().method(method).uri(uri);
    for (name, value) in headers {
        builder = builder.header(*name, *value);
    }
    let body = match body {
        Some(value) => {
            builder = builder.header("content-type", "application/json");
            Body::from(value.to_string())
        }
        None => Body::empty(),
    };
    send(app, builder.body(body).expect("the request builds")).await
}

async fn seed_alice(db: &TestDb) -> UserOut {
    db_auth::create_user(
        db.connection(),
        &NewUser {
            username: "alice".to_owned(),
            password: PASSWORD.to_owned(),
            access_level: AccessLevel::Write,
            all_repos: false,
            repos: vec!["acme/app".to_owned()],
            must_change_password: false,
            created_by: "test".to_owned(),
        },
        &Caller::cli(),
        None,
        instant(),
    )
    .await
    .expect("the user is created")
}

async fn seed_ci_token(db: &TestDb) -> flakeradar_core::auth::ApiTokenCreatedOut {
    db_auth::create_token(
        db.connection(),
        &NewToken {
            name: "ci".to_owned(),
            access_level: AccessLevel::Read,
            all_repos: false,
            repos: vec!["acme/app".to_owned()],
            expires_at: Some((instant() + Duration::days(1)).with_timezone(&Utc)),
        },
        &Caller::cli(),
        None,
        instant(),
    )
    .await
    .expect("token")
}

#[tokio::test]
async fn database_auth_validates_names_and_passwords() {
    let db = TestDb::new().await.expect("a test database");
    let _user = seed_alice(&db).await;
    let _ = db_auth::verify_password(PASSWORD, "not a hash").expect_err("a bad hash is refused");
    assert!(
        db_auth::verify_password(PASSWORD, &db_auth::hash_password(PASSWORD).expect("hash"))
            .expect("verify")
    );
    assert!(db_auth::password_matches(
        PASSWORD,
        &db_auth::hash_password(PASSWORD).expect("hash")
    ));
    let _ = validate_username(" ").expect_err("a blank username is refused");
    for https in [
        "https://x.test",
        "HTTPS://X.Test",
        "https://x.test:443",
        " HTTPS://X.Test:443 ",
    ] {
        assert!(
            db_auth::session_cookie_name(https).starts_with("__Host-"),
            "{https}"
        );
    }
    for http in ["http://x.test", "http://x.test:80", "not a url"] {
        assert_eq!(
            db_auth::session_cookie_name(http),
            "flakeradar_session",
            "{http}"
        );
    }

    // Invalid names and Repos are refused before a write.
    let invalid_user = NewUser {
        username: "bad".to_owned(),
        password: PASSWORD.to_owned(),
        access_level: AccessLevel::Read,
        all_repos: false,
        repos: vec!["not a repo".to_owned()],
        must_change_password: false,
        created_by: "test".to_owned(),
    };
    assert!(matches!(
        db_auth::create_user(
            db.connection(),
            &invalid_user,
            &Caller::cli(),
            None,
            instant()
        )
        .await,
        Err(AuthError::Invalid(_))
    ));
    let invalid_token = NewToken {
        name: " ".to_owned(),
        access_level: AccessLevel::Read,
        all_repos: true,
        repos: Vec::new(),
        expires_at: None,
    };
    assert!(matches!(
        db_auth::create_token(
            db.connection(),
            &invalid_token,
            &Caller::cli(),
            None,
            instant()
        )
        .await,
        Err(AuthError::Invalid(_))
    ));
    let bad_repo_token = NewToken {
        name: "ci".to_owned(),
        access_level: AccessLevel::Read,
        all_repos: false,
        repos: vec!["bad".to_owned()],
        expires_at: None,
    };
    assert!(matches!(
        db_auth::create_token(
            db.connection(),
            &bad_repo_token,
            &Caller::cli(),
            None,
            instant()
        )
        .await,
        Err(AuthError::Invalid(_))
    ));
}

#[tokio::test]
async fn database_auth_reports_missing_rows() {
    let db = TestDb::new().await.expect("a test database");
    // Unknown ids are NotFound on every update and delete.
    for result in [
        db_auth::update_user(
            db.connection(),
            9999,
            &UserPatch::default(),
            &Caller::cli(),
            None,
            instant(),
        )
        .await
        .map(|_| ()),
        db_auth::disable_user(db.connection(), 9999, &Caller::cli(), None, instant())
            .await
            .map(|_| ()),
        db_auth::enable_user(db.connection(), 9999, &Caller::cli(), None, instant())
            .await
            .map(|_| ()),
        db_auth::delete_user(db.connection(), 9999, &Caller::cli(), None, instant()).await,
        db_auth::set_password(
            db.connection(),
            9999,
            PASSWORD,
            false,
            &Caller::cli(),
            None,
            instant(),
        )
        .await,
        db_auth::update_token(
            db.connection(),
            9999,
            &TokenPatch::default(),
            &Caller::cli(),
            None,
            instant(),
        )
        .await
        .map(|_| ()),
        db_auth::rotate_token(db.connection(), 9999, 0, &Caller::cli(), None, instant())
            .await
            .map(|_| ()),
        db_auth::revoke_token(db.connection(), 9999, &Caller::cli(), None, instant()).await,
    ] {
        assert!(matches!(result, Err(AuthError::NotFound(_))), "{result:?}");
    }
    assert!(
        db_auth::get_user(db.connection(), 9999, instant())
            .await
            .expect("query")
            .is_none()
    );
    assert!(
        db_auth::get_token(db.connection(), 9999, instant())
            .await
            .expect("query")
            .is_none()
    );
    assert!(matches!(
        db_auth::create_session(db.connection(), 9999, instant(), None, None).await,
        Err(AuthError::NotFound(_))
    ));
}

#[tokio::test]
async fn database_auth_updates_partial_user_fields() {
    let db = TestDb::new().await.expect("a test database");
    let user = seed_alice(&db).await;
    // Patch branches: no Repo list change, token name only, and expired null.
    let unchanged = db_auth::update_user(
        db.connection(),
        user.id,
        &UserPatch {
            access_level: Some(AccessLevel::Read),
            all_repos: None,
            repos: None,
        },
        &Caller::cli(),
        None,
        instant(),
    )
    .await
    .expect("update succeeds");
    assert_eq!(unchanged.repos, vec!["acme/app".to_owned()]);
}

#[tokio::test]
async fn database_auth_updates_and_rotates_tokens() {
    let db = TestDb::new().await.expect("a test database");
    let token = db_auth::create_token(
        db.connection(),
        &NewToken {
            name: "ci".to_owned(),
            access_level: AccessLevel::Read,
            all_repos: false,
            repos: vec!["acme/app".to_owned()],
            expires_at: Some((instant() + Duration::days(1)).with_timezone(&Utc)),
        },
        &Caller::cli(),
        None,
        instant(),
    )
    .await
    .expect("token");
    let renamed = db_auth::update_token(
        db.connection(),
        token.token.id,
        &TokenPatch {
            name: Some("ci2".to_owned()),
            ..TokenPatch::default()
        },
        &Caller::cli(),
        None,
        instant(),
    )
    .await
    .expect("rename");
    assert_eq!(renamed.name, "ci2");
    let never = db_auth::update_token(
        db.connection(),
        token.token.id,
        &TokenPatch {
            access_level: Some(AccessLevel::Write),
            repos: Some(vec!["acme/app".to_owned()]),
            ..TokenPatch::default()
        },
        &Caller::cli(),
        None,
        instant(),
    )
    .await
    .expect("repos update");
    assert_eq!(never.access_level, AccessLevel::Write);
    let _ = db_auth::update_token(
        db.connection(),
        token.token.id,
        &TokenPatch {
            expires_at: Some(None),
            ..TokenPatch::default()
        },
        &Caller::cli(),
        None,
        instant(),
    )
    .await
    .expect("expiry removed");
    assert!(matches!(
        db_auth::rotate_token(
            db.connection(),
            token.token.id,
            -1,
            &Caller::cli(),
            None,
            instant()
        )
        .await,
        Err(AuthError::Invalid(_))
    ));
}

#[tokio::test]
async fn database_auth_resolves_and_expires_sessions_and_tokens() {
    let db = TestDb::new().await.expect("a test database");
    let user = seed_alice(&db).await;
    let token = seed_ci_token(&db).await;
    let (session_id, session_secret) =
        db_auth::create_session(db.connection(), user.id, instant(), None, Some("agent"))
            .await
            .expect("session");
    assert_eq!(session_id, 1);
    let resolved = db_auth::resolve_session(
        db.connection(),
        &session_secret,
        instant(),
        Duration::hours(24),
    )
    .await
    .expect("query")
    .expect("session");
    assert_eq!(resolved.user.id, user.id);
    assert!(
        db_auth::resolve_session(
            db.connection(),
            &session_secret,
            instant() + Duration::minutes(2),
            Duration::hours(24)
        )
        .await
        .expect("query")
        .is_some(),
        "a second resolve bumps last_seen_at"
    );
    assert!(
        db_auth::resolve_session(
            db.connection(),
            &session_secret,
            instant() + Duration::days(8),
            Duration::hours(24)
        )
        .await
        .expect("query")
        .is_none()
    );
    assert!(
        db_auth::resolve_session(
            db.connection(),
            &session_secret,
            instant() + Duration::days(31),
            Duration::hours(24)
        )
        .await
        .expect("query")
        .is_none()
    );
    let resolved_token = db_auth::resolve_token(db.connection(), &token.secret, instant())
        .await
        .expect("query")
        .expect("token");
    assert_eq!(resolved_token.id, token.token.id);
    assert!(
        db_auth::resolve_token(
            db.connection(),
            &token.secret,
            instant() + Duration::minutes(2)
        )
        .await
        .expect("query")
        .is_some()
    );
}

#[tokio::test]
async fn database_auth_verifies_login_and_changes_passwords() {
    let db = TestDb::new().await.expect("a test database");
    let user = seed_alice(&db).await;
    // Login verification and password change helpers.
    assert!(
        db_auth::verify_login(db.connection(), "nobody", PASSWORD, instant())
            .await
            .expect("query")
            .is_none()
    );
    assert!(
        db_auth::verify_login(db.connection(), "alice", "wrong-password-1!", instant())
            .await
            .expect("query")
            .is_none()
    );
    assert!(
        db_auth::verify_login(db.connection(), "alice", PASSWORD, instant())
            .await
            .expect("query")
            .is_some()
    );
    db_auth::mark_password_changed(db.connection(), user.id, "another-pass-2!")
        .await
        .expect("change");
    assert!(
        db_auth::verify_login(db.connection(), "alice", "another-pass-2!", instant())
            .await
            .expect("query")
            .is_some()
    );
    db_auth::disable_user(db.connection(), user.id, &Caller::cli(), None, instant())
        .await
        .expect("disable");
    assert!(
        db_auth::verify_login(db.connection(), "alice", "another-pass-2!", instant())
            .await
            .expect("query")
            .is_none()
    );
    assert!(matches!(
        db_auth::create_session(db.connection(), user.id, instant(), None, None).await,
        Err(AuthError::Invalid(_))
    ));
}

#[tokio::test]
async fn database_auth_refuses_corrupt_stored_access_levels() {
    let db = TestDb::new().await.expect("a test database");
    let user = db_auth::create_user(
        db.connection(),
        &NewUser {
            username: "root".to_owned(),
            password: PASSWORD.to_owned(),
            access_level: AccessLevel::Admin,
            all_repos: true,
            repos: Vec::new(),
            must_change_password: false,
            created_by: "test".to_owned(),
        },
        &Caller::cli(),
        None,
        instant(),
    )
    .await
    .expect("user");
    let token = db_auth::create_token(
        db.connection(),
        &NewToken {
            name: "ci".to_owned(),
            access_level: AccessLevel::Read,
            all_repos: true,
            repos: Vec::new(),
            expires_at: None,
        },
        &Caller::cli(),
        None,
        instant(),
    )
    .await
    .expect("token");
    for sql in [
        "ALTER TABLE users DROP CONSTRAINT ck_users_access_level",
        "ALTER TABLE api_tokens DROP CONSTRAINT ck_api_tokens_access_level",
        "UPDATE users SET access_level = 'bogus'",
        "UPDATE api_tokens SET access_level = 'bogus'",
    ] {
        db.connection()
            .execute_unprepared(sql)
            .await
            .expect("the fixture statement runs");
    }
    assert!(matches!(
        db_auth::get_user(db.connection(), user.id, instant()).await,
        Err(AuthError::Database(_))
    ));
    assert!(matches!(
        db_auth::list_tokens(db.connection(), 10, 0, instant()).await,
        Err(AuthError::Database(_))
    ));
    assert!(matches!(
        db_auth::resolve_token(db.connection(), &token.secret, instant()).await,
        Err(AuthError::Database(_))
    ));
}

#[tokio::test]
async fn audit_filters_dates_corrupt_rows_and_pruning_work() {
    let db = TestDb::new().await.expect("a test database");
    let (_admin, cookie) = seed_admin(&db).await;
    let app = app_at(&db, &[]);
    let ci_token = seed_token(&db, "ci", AccessLevel::Read, &["acme/app"]).await;
    let reply = send_json(
        &app,
        Method::GET,
        "/api/tests",
        &[("x-api-key", ci_token.as_str())],
        None,
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK);
    let filter_uri = "/api/admin/audit?caller_kind=cli&caller_id=1&repo=acme/app&action=token.create&outcome=ok&from=2026-07-01&to=2026-07-22&limit=10&offset=0";
    let reply = send_json(&app, Method::GET, filter_uri, &[("cookie", &cookie)], None).await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    let reads_uri = "/api/admin/audit/reads?caller_kind=api_token&caller_id=1&repo=acme/app&action=read.tests&from=2026-07-01&to=2026-07-22&limit=10&offset=0";
    let reply = send_json(&app, Method::GET, reads_uri, &[("cookie", &cookie)], None).await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    let reply = send_json(
        &app,
        Method::GET,
        "/api/admin/audit?action=never.happened",
        &[("cookie", &cookie)],
        None,
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK);
    assert_eq!(reply.json()["total"], 0);

    // Old entries are pruned and recent ones kept.
    let old_at = (instant() - Duration::days(100)).fixed_offset();
    let old_day = old_at.date_naive();
    audit::record(
        db.connection(),
        AuditRecord {
            caller: &Caller::system(),
            ip: None,
            action: "old.action",
            repo: None,
            target: None,
            outcome: flakeradar_core::auth::AuditOutcome::Ok,
            detail: None,
            at: old_at,
        },
    )
    .await
    .expect("old audit row");
    db.connection()
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "INSERT INTO audit_read_counts (day, caller_kind, caller_name, action, count) \
             VALUES ($1, 'system', 'system', 'read.old', 1)",
            [old_day.into()],
        ))
        .await
        .expect("old read row");
    let pruned = audit::prune(db.connection(), instant(), 10)
        .await
        .expect("prune");
    assert_eq!(pruned.events, 1);
    assert_eq!(pruned.read_counts, 1);
    let again = audit::prune(db.connection(), instant(), 10)
        .await
        .expect("prune");
    assert_eq!(again.events, 0);

    // Corrupt stored spellings are refused by the readers.
    db.connection()
        .execute_unprepared(
            "ALTER TABLE audit_events DROP CONSTRAINT ck_audit_events_caller_kind; \
             ALTER TABLE audit_events DROP CONSTRAINT ck_audit_events_outcome; \
             INSERT INTO audit_events (at, caller_kind, caller_name, action, outcome) \
             VALUES (now(), 'bogus', 'x', 'x', 'ok')",
        )
        .await
        .expect("bad event row");
    let _ = audit::list_events(db.connection(), &AuditFilter::default(), 10, 0)
        .await
        .expect_err("a bad kind is refused");
    db.connection()
        .execute_unprepared(
            "UPDATE audit_events SET caller_kind = 'system', outcome = 'bogus' WHERE caller_name = 'x'",
        )
        .await
        .expect("bad outcome");
    let _ = audit::list_events(db.connection(), &AuditFilter::default(), 10, 0)
        .await
        .expect_err("a bad outcome is refused");
    db.connection()
        .execute_unprepared(
            "ALTER TABLE audit_read_counts DROP CONSTRAINT ck_audit_read_counts_caller_kind; \
             INSERT INTO audit_read_counts (day, caller_kind, caller_name, action, count) \
             VALUES (current_date, 'bogus', 'x', 'x', 1)",
        )
        .await
        .expect("bad read row");
    let _ = audit::list_reads(db.connection(), &AuditFilter::default(), 10, 0)
        .await
        .expect_err("a bad read kind is refused");
}

#[tokio::test]
async fn audit_failures_are_best_effort_and_denied_entries_do_not_break_answers() {
    let db = TestDb::new().await.expect("a test database");
    db.connection()
        .execute_unprepared(
            "CREATE FUNCTION refuse_audit() RETURNS trigger LANGUAGE plpgsql AS $$ \
             BEGIN RAISE EXCEPTION 'no audit' USING ERRCODE = 'P0001'; END; $$; \
             CREATE TRIGGER refuse_audit BEFORE INSERT ON audit_events \
             FOR EACH ROW EXECUTE FUNCTION refuse_audit(); \
             CREATE TRIGGER refuse_audit_reads BEFORE INSERT ON audit_read_counts \
             FOR EACH ROW EXECUTE FUNCTION refuse_audit();",
        )
        .await
        .expect("the trigger installs");
    audit::record_read(
        db.connection(),
        &Caller::system(),
        None,
        "read.tests",
        instant(),
    )
    .await;
    audit::record_denied(
        db.connection(),
        &Caller::system(),
        None,
        "report.upload",
        Some("acme/app"),
        None,
        instant(),
    )
    .await;
    assert!(
        audit::record(
            db.connection(),
            AuditRecord {
                caller: &Caller::system(),
                ip: None,
                action: "x",
                repo: None,
                target: None,
                outcome: flakeradar_core::auth::AuditOutcome::Ok,
                detail: None,
                at: instant(),
            },
        )
        .await
        .is_err()
    );
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one scenario covers the module contract in the order it is reached"
)]
async fn admin_validation_branches_refuse_bad_input() {
    let db = TestDb::new().await.expect("a test database");
    let (_admin, cookie) = seed_admin(&db).await;
    let app = app_at(&db, &[]);
    let get_headers = [("cookie", cookie.as_str())];
    let write_headers = [
        ("cookie", cookie.as_str()),
        ("origin", ORIGIN),
        ("host", "localhost:5173"),
    ];
    for uri in [
        "/api/admin/users?limit=0",
        "/api/admin/users?limit=201",
        "/api/admin/users?offset=-1",
        "/api/admin/audit?caller_kind=bogus",
        "/api/admin/audit?outcome=bogus",
        "/api/admin/audit?from=bad",
        "/api/admin/audit?to=bad",
        "/api/admin/tokens?limit=0",
    ] {
        let reply = send_json(&app, Method::GET, uri, &get_headers, None).await;
        assert_eq!(reply.status, StatusCode::UNPROCESSABLE_ENTITY, "{uri}");
    }
    let reply = send_json(
        &app,
        Method::GET,
        "/api/admin/audit?from=2026-07-01T00:00:00Z&to=2026-07-02T00:00:00Z",
        &get_headers,
        None,
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    for body in [
        json!({}),
        json!({"username": 4, "password": PASSWORD, "access_level": "read"}),
        json!({"username": "x", "password": PASSWORD, "access_level": 4}),
    ] {
        let reply = send_json(
            &app,
            Method::POST,
            "/api/admin/users",
            &write_headers,
            Some(body),
        )
        .await;
        assert_eq!(reply.status, StatusCode::UNPROCESSABLE_ENTITY);
    }
    let bad_tokens = [
        json!({}),
        json!({"name": 4, "access_level": "read"}),
        json!({"name": "ci"}),
        json!({"name": "ci", "access_level": 4}),
        json!({"name": "ci", "access_level": "bogus"}),
        json!({"name": "ci", "access_level": "read", "all_repos": "yes"}),
        json!({"name": "ci", "access_level": "read", "repos": "acme/app"}),
        json!({"name": "ci", "access_level": "read", "repos": [4]}),
        json!({"name": "ci", "access_level": "read", "expires_at": 4}),
        json!({"name": "ci", "access_level": "read", "expires_at": "not-a-date"}),
        json!({"name": "ci", "access_level": "read", "repos": ["bad"]}),
    ];
    for body in bad_tokens {
        let reply = send_json(
            &app,
            Method::POST,
            "/api/admin/tokens",
            &write_headers,
            Some(body),
        )
        .await;
        assert_eq!(reply.status, StatusCode::UNPROCESSABLE_ENTITY);
    }
    let created = send_json(
        &app,
        Method::POST,
        "/api/admin/tokens",
        &write_headers,
        Some(json!({"name": "soon", "access_level": "read", "all_repos": true, "repos": [], "expires_at": "2026-07-30T00:00:00Z"})),
    )
    .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.text());
    let token_id = created.json()["token"]["id"].as_i64().expect("an id");
    for body in [
        json!({"name": 4}),
        json!({"access_level": "bogus"}),
        json!({"all_repos": "yes"}),
        json!({"repos": [4]}),
        json!({"expires_at": 4}),
        json!({"expires_at": "bad"}),
    ] {
        let reply = send_json(
            &app,
            Method::PATCH,
            &format!("/api/admin/tokens/{token_id}"),
            &write_headers,
            Some(body),
        )
        .await;
        assert_eq!(reply.status, StatusCode::UNPROCESSABLE_ENTITY);
    }
    for body in [
        json!({"overlap_seconds": 1.5}),
        json!({"overlap_seconds": "nope"}),
        json!({"overlap_seconds": []}),
        json!({"overlap_seconds": -1}),
        json!({"overlap_seconds": 700_000}),
    ] {
        let reply = send_json(
            &app,
            Method::POST,
            &format!("/api/admin/tokens/{token_id}/rotate"),
            &write_headers,
            Some(body),
        )
        .await;
        assert_eq!(reply.status, StatusCode::UNPROCESSABLE_ENTITY);
    }
    let unknown = 999_999_i64;
    for (method, uri, body) in [
        (Method::GET, format!("/api/admin/users/{unknown}"), None),
        (
            Method::PATCH,
            format!("/api/admin/users/{unknown}"),
            Some(json!({"repos": ["acme/app"]})),
        ),
        (Method::DELETE, format!("/api/admin/users/{unknown}"), None),
        (
            Method::POST,
            format!("/api/admin/users/{unknown}/disable"),
            None,
        ),
        (
            Method::POST,
            format!("/api/admin/users/{unknown}/enable"),
            None,
        ),
        (
            Method::POST,
            format!("/api/admin/users/{unknown}/password"),
            Some(json!({"new_password": PASSWORD})),
        ),
        (
            Method::POST,
            format!("/api/admin/users/{unknown}/totp/reset"),
            None,
        ),
        (Method::GET, format!("/api/admin/tokens/{unknown}"), None),
        (
            Method::PATCH,
            format!("/api/admin/tokens/{unknown}"),
            Some(json!({"name": "x"})),
        ),
        (
            Method::POST,
            format!("/api/admin/tokens/{unknown}/rotate"),
            Some(json!({})),
        ),
        (
            Method::POST,
            format!("/api/admin/tokens/{unknown}/revoke"),
            None,
        ),
    ] {
        let headers = if method == Method::GET {
            &get_headers[..]
        } else {
            &write_headers[..]
        };
        let reply = send_json(&app, method, &uri, headers, body).await;
        assert_eq!(
            reply.status,
            StatusCode::NOT_FOUND,
            "{uri} {}",
            reply.text()
        );
    }
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one scenario covers the module contract in the order it is reached"
)]
async fn failed_reports_respect_write_access_and_scope() {
    let db = TestDb::new().await.expect("a test database");
    let project = make_project().repo("acme/one").create(&db).await;
    let other = make_project().repo("acme/two").create(&db).await;
    let failed = make_report(&project, project.repo_id)
        .commit_sha("failed")
        .status("failed")
        .create(&db)
        .await;
    let outside = make_report(&other, other.repo_id)
        .commit_sha("outside")
        .status("failed")
        .create(&db)
        .await;
    let read_token = seed_token(&db, "reader", AccessLevel::Read, &["acme/one"]).await;
    let write_token = seed_token(&db, "writer", AccessLevel::Write, &["acme/one"]).await;
    let app = app_at(&db, &[]);
    let read_headers = [("x-api-key", read_token.as_str())];
    let write_headers = [("x-api-key", write_token.as_str())];

    let reply = send_json(
        &app,
        Method::POST,
        &format!("/api/reports/{}/retry", failed.id),
        &read_headers,
        None,
    )
    .await;
    assert_eq!(reply.status, StatusCode::FORBIDDEN);
    let reply = send_json(
        &app,
        Method::DELETE,
        &format!("/api/reports/{}", failed.id),
        &read_headers,
        None,
    )
    .await;
    assert_eq!(reply.status, StatusCode::FORBIDDEN);
    for method in [Method::POST, Method::DELETE] {
        let path = if method == Method::POST {
            format!("/api/reports/{}/retry", outside.id)
        } else {
            format!("/api/reports/{}", outside.id)
        };
        let reply = send_json(&app, method, &path, &write_headers, None).await;
        assert_eq!(reply.status, StatusCode::NOT_FOUND, "{path}");
    }
    let reply = send_json(
        &app,
        Method::POST,
        &format!("/api/reports/{}/retry", failed.id),
        &write_headers,
        None,
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    let failed2 = make_report(&project, project.repo_id)
        .commit_sha("failed2")
        .status("failed")
        .create(&db)
        .await;
    let reply = send_json(
        &app,
        Method::DELETE,
        &format!("/api/reports/{}", failed2.id),
        &write_headers,
        None,
    )
    .await;
    assert_eq!(reply.status, StatusCode::NO_CONTENT, "{}", reply.text());

    // A read-only User session can quarantine nothing; the denial is audited.
    let user = db_auth::create_user(
        db.connection(),
        &NewUser {
            username: "reader".to_owned(),
            password: PASSWORD.to_owned(),
            access_level: AccessLevel::Read,
            all_repos: true,
            repos: Vec::new(),
            must_change_password: false,
            created_by: "test".to_owned(),
        },
        &Caller::cli(),
        None,
        instant(),
    )
    .await
    .expect("user");
    let (_sid, secret) = db_auth::create_session(db.connection(), user.id, instant(), None, None)
        .await
        .expect("session");
    let cookie = format!("flakeradar_session={secret}");
    let test = make_test_case(&project).name("t1").create(&db).await;
    let reply = send_json(
        &app,
        Method::POST,
        &format!("/api/tests/{}/quarantine", test.id),
        &[
            ("cookie", cookie.as_str()),
            ("origin", ORIGIN),
            ("host", "localhost:5173"),
        ],
        Some(json!({"quarantined": true})),
    )
    .await;
    assert_eq!(reply.status, StatusCode::FORBIDDEN);

    // Pipeline upload outside the Scope is refused before any row is written.
    let body = json!({
        "repo": "acme/two",
        "provider": "github",
        "pipeline": ".github/workflows/ci.yml",
        "commit_sha": "deadbeef",
        "branch": "main",
        "default_branch": "main",
        "ci_run_id": "42",
        "ci_run_attempt": 2,
        "jobs": [{
            "ci_job_id": "100",
            "name": "test",
            "status": "passed",
            "url": "https://github.com/acme/two/actions/runs/42/jobs/100",
            "runner_name": "GitHub Actions 4",
            "runner_labels": ["ubuntu-latest"]
        }]
    });
    let reply = send_json(
        &app,
        Method::POST,
        "/api/ingest/pipeline",
        &[
            ("x-api-key", write_token.as_str()),
            ("content-type", "application/json"),
        ],
        Some(body),
    )
    .await;
    assert_eq!(reply.status, StatusCode::FORBIDDEN);
    assert_eq!(
        reply.json()["detail"],
        "This credential does not cover that Repo."
    );
}

#[tokio::test]
async fn a_broken_database_and_bad_credentials_answer_their_errors() {
    let db = TestDb::new().await.expect("a test database");
    let app = app_at(&db, &[]);
    for headers in [
        vec![("authorization", "Basic abc")],
        vec![("authorization", "Bearer ")],
        vec![("x-api-key", "wrong")],
        vec![("x-api-key", "")],
        vec![("cookie", "flakeradar_session=")],
        vec![("cookie", "flakeradar_session=unknown")],
    ] {
        let reply = send_json(&app, Method::GET, "/api/tests", &headers, None).await;
        assert_eq!(reply.status, StatusCode::UNAUTHORIZED, "{headers:?}");
    }
    let reply = send_json(
        &app,
        Method::GET,
        "/api/tests",
        &[("cookie", "broken")],
        None,
    )
    .await;
    assert_eq!(
        reply.status,
        StatusCode::UNAUTHORIZED,
        "an unrelated cookie is no credential"
    );
    let pool = db.connection().clone();
    let state = AppState::new(pool.clone(), Arc::new(test_settings(&[])))
        .expect("the app state builds")
        .with_clock(Arc::new(FixedClock::new(instant())));
    let app = build_app(state);
    pool.close().await.expect("the pool closes");
    let reply = send_json(
        &app,
        Method::GET,
        "/api/tests",
        &[("x-api-key", "flkr_unknown")],
        None,
    )
    .await;
    assert_eq!(reply.status, StatusCode::INTERNAL_SERVER_ERROR);
    let reply = send_json(
        &app,
        Method::GET,
        "/api/tests",
        &[("cookie", "flakeradar_session=unknown")],
        None,
    )
    .await;
    assert_eq!(reply.status, StatusCode::INTERNAL_SERVER_ERROR);
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one scenario covers the module contract in the order it is reached"
)]
async fn auth_validation_and_admin_guard_edges_are_covered() {
    let db = TestDb::new().await.expect("a test database");
    let cli = Caller::cli();
    let long_name = "x".repeat(101);
    for bad in [long_name.as_str(), "bad\nname", ""] {
        let _ = validate_username(bad).expect_err("bad username is refused");
        let new = NewToken {
            name: bad.to_owned(),
            access_level: AccessLevel::Read,
            all_repos: true,
            repos: Vec::new(),
            expires_at: None,
        };
        let _ = db_auth::create_token(db.connection(), &new, &cli, None, instant())
            .await
            .expect_err("bad token name is refused");
    }
    assert!(
        db_auth::find_user_by_username(db.connection(), "nobody", instant())
            .await
            .expect("query")
            .is_none()
    );
    let mut users = Vec::new();
    for name in ["one", "two"] {
        users.push(
            db_auth::create_user(
                db.connection(),
                &NewUser {
                    username: name.to_owned(),
                    password: PASSWORD.to_owned(),
                    access_level: AccessLevel::Admin,
                    all_repos: true,
                    repos: Vec::new(),
                    must_change_password: false,
                    created_by: "test".to_owned(),
                },
                &cli,
                None,
                instant(),
            )
            .await
            .expect("admin"),
        );
    }
    // Stored admin with all_repos false still reads as covering all Repos.
    db.connection()
        .execute_unprepared(&format!(
            "UPDATE users SET all_repos = FALSE WHERE id = {}",
            users[0].id
        ))
        .await
        .expect("update");
    let loaded = db_auth::get_user(db.connection(), users[0].id, instant())
        .await
        .expect("query")
        .expect("user");
    assert!(loaded.all_repos);
    // Active admin update keeps admin scope.
    let updated = db_auth::update_user(
        db.connection(),
        users[0].id,
        &UserPatch {
            access_level: Some(AccessLevel::Admin),
            all_repos: Some(false),
            repos: None,
        },
        &cli,
        None,
        instant(),
    )
    .await
    .expect("update");
    assert!(updated.all_repos);
    // Disabling one of two active admins works; enabling an active admin and
    // disabling a disabled one are no-ops; deleting a disabled admin works.
    let disabled = db_auth::disable_user(db.connection(), users[1].id, &cli, None, instant())
        .await
        .expect("disable");
    assert!(disabled.disabled_at.is_some());
    let again = db_auth::disable_user(db.connection(), users[1].id, &cli, None, instant())
        .await
        .expect("disable again");
    assert_eq!(again.disabled_at, disabled.disabled_at);
    db_auth::enable_user(db.connection(), users[0].id, &cli, None, instant())
        .await
        .expect("enable active admin");
    db_auth::delete_user(db.connection(), users[1].id, &cli, None, instant())
        .await
        .expect("delete disabled admin");
    // Promoting a regular user to admin applies the all-Repos rule.
    let promoted = db_auth::create_user(
        db.connection(),
        &NewUser {
            username: "promoted".to_owned(),
            password: PASSWORD.to_owned(),
            access_level: AccessLevel::Read,
            all_repos: false,
            repos: vec!["acme/app".to_owned()],
            must_change_password: false,
            created_by: "test".to_owned(),
        },
        &cli,
        None,
        instant(),
    )
    .await
    .expect("user");
    let promoted = db_auth::update_user(
        db.connection(),
        promoted.id,
        &UserPatch {
            access_level: Some(AccessLevel::Admin),
            ..UserPatch::default()
        },
        &cli,
        None,
        instant(),
    )
    .await
    .expect("promote");
    assert!(promoted.all_repos);
    // Revoking an already revoked token is a no-op.
    let token = db_auth::create_token(
        db.connection(),
        &NewToken {
            name: "token".to_owned(),
            access_level: AccessLevel::Read,
            all_repos: true,
            repos: Vec::new(),
            expires_at: None,
        },
        &cli,
        None,
        instant(),
    )
    .await
    .expect("token");
    db_auth::revoke_token(db.connection(), token.token.id, &cli, None, instant())
        .await
        .expect("revoke");
    db_auth::revoke_token(db.connection(), token.token.id, &cli, None, instant())
        .await
        .expect("revoke again");
}

#[tokio::test]
async fn deletes_without_scope_or_audit_fail_cleanly() {
    use flakeradar_db::{DeleteError, ProjectDelete, delete_project, delete_repo};
    let db = TestDb::new().await.expect("a test database");
    make_project()
        .repo("acme/app")
        .project("backend")
        .create(&db)
        .await;
    let limited = AccessScope::from_repos(["other/repo".to_owned()]).expect("a limited scope");
    let cli = Caller::cli();
    assert!(
        delete_repo(db.connection(), &limited, &cli, None, instant(), "acme/app")
            .await
            .expect("query")
            .is_none()
    );
    assert!(matches!(
        delete_project(
            db.connection(),
            &limited,
            &cli,
            None,
            "acme/app",
            "backend",
            instant()
        )
        .await
        .expect("query"),
        ProjectDelete::RepoNotFound
    ));
    db.connection()
        .execute_unprepared(
            "CREATE FUNCTION refuse_audit() RETURNS trigger LANGUAGE plpgsql AS $$ \
             BEGIN RAISE EXCEPTION 'no audit' USING ERRCODE = 'P0001'; END; $$; \
             CREATE TRIGGER refuse_audit BEFORE INSERT ON audit_events \
             FOR EACH ROW EXECUTE FUNCTION refuse_audit();",
        )
        .await
        .expect("trigger");
    let all = AccessScope::all();
    let now = instant();
    assert!(matches!(
        delete_repo(db.connection(), &all, &cli, None, now, "acme/app").await,
        Err(DeleteError::Database(_))
    ));
    assert!(matches!(
        delete_project(
            db.connection(),
            &all,
            &cli,
            None,
            "acme/app",
            "backend",
            now
        )
        .await,
        Err(DeleteError::Database(_))
    ));
    db.connection()
        .execute_unprepared("DROP TRIGGER refuse_audit ON audit_events")
        .await
        .expect("drop trigger");
    assert!(
        make_project()
            .repo("survivor/repo")
            .create(&db)
            .await
            .repo_id
            > 0
    );
}

#[test]
fn the_core_scope_constructor_and_caller_helpers_cover_remaining_arms() {
    let _ = CallerKind::from_wire("system");
    let _ = AccessScope::all();
    let _ = make_junit(&[("t", "passed")]);
    let mut map = HeaderMap::new();
    let _ = map.insert("origin", HeaderValue::from_static(ORIGIN));
}
