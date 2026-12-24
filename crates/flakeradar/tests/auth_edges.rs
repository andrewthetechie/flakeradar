//! Edge coverage for the auth foundation: generated relations, vanished rows,
//! denied admin deletes, Audit warnings and scoped writes.

// Rust guideline compliant 2026-07-21

#![expect(
    clippy::expect_used,
    reason = "a test fails loudly when a fixture or an answer is not what it should be"
)]

use std::io::Write as _;
use std::net::SocketAddr;
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::extract::{ConnectInfo, FromRequestParts as _};
use axum::http::{Method, Request, StatusCode};
use chrono::{DateTime, FixedOffset};
use flakeradar::app::{AppState, build_app};
use flakeradar::caller::Auth;
use flakeradar::error::RouteError;
use flakeradar_core::auth::{AccessLevel, Caller, Scope as AccessScope};
use flakeradar_core::tracker::ForgeKind;
use flakeradar_db::auth::{self as db_auth, AuthError, NewToken, NewUser, UserPatch};
use flakeradar_db::entities::{
    api_token_repos, api_token_secrets, api_tokens, audit_events, audit_read_counts, sessions,
    user_repos, users,
};
use flakeradar_db::issue_links::LinkError;
use flakeradar_db::reads;
use flakeradar_db::trackers::RepoForge;
use flakeradar_db::{DbError, audit};
use flakeradar_db::{
    NewJunitReport, NewPipelineReport, accept_junit_report, accept_pipeline_report,
};
use flakeradar_test_support::{
    FixedClock, Reply, TestDb, ensure_test_default_tracker, make_job, make_job_execution,
    make_pipeline, make_project, make_test_case, send, settings,
};
use sea_orm::Related;
use sea_orm::{ConnectionTrait as _, DbBackend, Statement};
use serde_json::{Value, json};

const PASSWORD: &str = "correct-horse-1!";
const ORIGIN: &str = "http://localhost:5173";

fn instant() -> DateTime<FixedOffset> {
    DateTime::parse_from_rfc3339("2026-07-21T12:00:00+00:00").expect("a fixed instant")
}

fn tracing_on() {
    let _ = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_ansi(false)
        .with_writer(std::io::sink)
        .try_init();
}

fn test_settings() -> flakeradar::settings::Settings {
    settings(&[])
}

fn app(db: &TestDb) -> Router {
    let state = AppState::new(db.connection().clone(), Arc::new(test_settings()))
        .expect("the app state builds")
        .with_clock(Arc::new(FixedClock::new(instant())));
    build_app(state)
}

async fn seed_user(
    db: &TestDb,
    username: &str,
    access: AccessLevel,
    all_repos: bool,
    repos: &[&str],
) -> flakeradar_core::auth::UserOut {
    let new = NewUser {
        username: username.to_owned(),
        password: PASSWORD.to_owned(),
        access_level: access,
        all_repos,
        repos: repos.iter().map(|repo| (*repo).to_owned()).collect(),
        must_change_password: false,
        created_by: "test".to_owned(),
    };
    db_auth::create_user(db.connection(), &new, &Caller::cli(), None, instant())
        .await
        .expect("the User is created")
}

async fn session_cookie(db: &TestDb, user_id: i64) -> String {
    let (_id, secret) = db_auth::create_session(db.connection(), user_id, instant(), None, None)
        .await
        .expect("the session is created");
    format!("flakeradar_session={secret}")
}

async fn seed_token(
    db: &TestDb,
    name: &str,
    access: AccessLevel,
    all_repos: bool,
    repos: &[&str],
) -> String {
    let new = NewToken {
        name: name.to_owned(),
        access_level: access,
        all_repos,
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

#[test]
fn every_new_relation_resolves() {
    let _ = <users::Entity as Related<sessions::Entity>>::to();
    let _ = <users::Entity as Related<user_repos::Entity>>::to();
    let _ = <user_repos::Entity as Related<users::Entity>>::to();
    let _ = <api_tokens::Entity as Related<api_token_repos::Entity>>::to();
    let _ = <api_tokens::Entity as Related<api_token_secrets::Entity>>::to();
    let _ = <api_token_repos::Entity as Related<api_tokens::Entity>>::to();
    let _ = <api_token_secrets::Entity as Related<api_tokens::Entity>>::to();
    let _ = <sessions::Entity as Related<users::Entity>>::to();
    let _ = std::any::type_name::<audit_events::Entity>();
    let _ = std::any::type_name::<audit_read_counts::Entity>();
    let _: LinkError = sea_orm::DbErr::RecordNotFound("missing".to_owned()).into();
    let _: AuthError = sea_orm::DbErr::RecordNotFound("missing".to_owned()).into();
    let mapped: RouteError = DbError::OutOfScope {
        detail: "This credential does not cover that Repo.".to_owned(),
    }
    .into();
    assert_eq!(mapped.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one test installs each trigger that makes a CRUD row vanish"
)]
async fn database_auth_vanished_rows_and_list_edge_cases() {
    let db = TestDb::new().await.expect("a test database");
    let new = NewUser {
        username: "alice".to_owned(),
        password: PASSWORD.to_owned(),
        access_level: AccessLevel::Read,
        all_repos: true,
        repos: Vec::new(),
        must_change_password: false,
        created_by: "test".to_owned(),
    };
    let skip = "CREATE OR REPLACE FUNCTION skip_row() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RETURN NULL; END; $$";
    db.connection()
        .execute_unprepared(skip)
        .await
        .expect("skip fn");

    // A BEFORE INSERT trigger that returns NULL makes RETURNING answer no row.
    for table in ["users", "sessions", "api_tokens", "api_token_secrets"] {
        db.connection()
            .execute_unprepared(&format!(
                "CREATE TRIGGER skip_row BEFORE INSERT ON {table} FOR EACH ROW EXECUTE FUNCTION skip_row()"
            ))
            .await
            .expect("skip trigger");
    }
    assert!(matches!(
        db_auth::create_user(db.connection(), &new, &Caller::cli(), None, instant()).await,
        Err(AuthError::Database(_))
    ));
    for table in ["users", "sessions", "api_tokens", "api_token_secrets"] {
        db.connection()
            .execute_unprepared(&format!("DROP TRIGGER skip_row ON {table}"))
            .await
            .expect("drop skip trigger");
    }

    // A normal user exists for session and token tests.
    let user = db_auth::create_user(db.connection(), &new, &Caller::cli(), None, instant())
        .await
        .expect("user");
    db.connection()
        .execute_unprepared(
            "CREATE TRIGGER skip_row BEFORE INSERT ON sessions FOR EACH ROW EXECUTE FUNCTION skip_row()",
        )
        .await
        .expect("session trigger");
    assert!(matches!(
        db_auth::create_session(db.connection(), user.id, instant(), None, None).await,
        Err(AuthError::Database(_))
    ));
    db.connection()
        .execute_unprepared("DROP TRIGGER skip_row ON sessions")
        .await
        .expect("drop session trigger");

    let token_new = NewToken {
        name: "ci".to_owned(),
        access_level: AccessLevel::Read,
        all_repos: true,
        repos: Vec::new(),
        expires_at: None,
    };
    db.connection()
        .execute_unprepared(
            "CREATE TRIGGER skip_row BEFORE INSERT ON api_tokens FOR EACH ROW EXECUTE FUNCTION skip_row()",
        )
        .await
        .expect("token trigger");
    assert!(matches!(
        db_auth::create_token(db.connection(), &token_new, &Caller::cli(), None, instant()).await,
        Err(AuthError::Database(_))
    ));
    db.connection()
        .execute_unprepared("DROP TRIGGER skip_row ON api_tokens")
        .await
        .expect("drop token trigger");

    // AFTER INSERT / UPDATE triggers delete the row the read-back expects.
    let delete_new = "CREATE OR REPLACE FUNCTION delete_new_row() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN \
        DELETE FROM users WHERE id = NEW.id; RETURN NULL; END; $$";
    db.connection()
        .execute_unprepared(delete_new)
        .await
        .expect("delete fn");
    db.connection()
        .execute_unprepared(
            "CREATE TRIGGER delete_new_row AFTER INSERT ON users FOR EACH ROW EXECUTE FUNCTION delete_new_row()",
        )
        .await
        .expect("user delete trigger");
    let vanished = NewUser {
        username: "vanished".to_owned(),
        ..new.clone()
    };
    assert!(matches!(
        db_auth::create_user(db.connection(), &vanished, &Caller::cli(), None, instant()).await,
        Err(AuthError::NotFound(_))
    ));
    db.connection()
        .execute_unprepared("DROP TRIGGER delete_new_row ON users")
        .await
        .expect("drop user delete trigger");

    // Token create then read-back sees no row after its secret trigger deletes
    // the token the secret belongs to.
    db.connection()
        .execute_unprepared(
            "CREATE FUNCTION delete_token_on_secret() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN \
             DELETE FROM api_tokens WHERE id = NEW.token_id; RETURN NEW; END; $$",
        )
        .await
        .expect("token delete fn");
    db.connection()
        .execute_unprepared(
            "CREATE TRIGGER delete_new_token AFTER INSERT ON api_token_secrets FOR EACH ROW EXECUTE FUNCTION delete_token_on_secret()",
        )
        .await
        .expect("token delete trigger");
    assert!(matches!(
        db_auth::create_token(db.connection(), &token_new, &Caller::cli(), None, instant()).await,
        Err(AuthError::NotFound(_))
    ));
    db.connection()
        .execute_unprepared("DROP TRIGGER delete_new_token ON api_token_secrets")
        .await
        .expect("drop token delete trigger");
    db.connection()
        .execute_unprepared("DROP FUNCTION delete_token_on_secret()")
        .await
        .expect("drop token delete fn");

    // Update / disable / enable / token patch and rotate read-backs vanish.
    let delete_updated_user = "CREATE OR REPLACE FUNCTION delete_updated_user() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN \
        DELETE FROM users WHERE id = NEW.id; RETURN NULL; END; $$";
    db.connection()
        .execute_unprepared(delete_updated_user)
        .await
        .expect("fn");
    db.connection()
        .execute_unprepared(
            "CREATE TRIGGER delete_updated_user AFTER UPDATE ON users FOR EACH ROW EXECUTE FUNCTION delete_updated_user()",
        )
        .await
        .expect("user update trigger");
    assert!(matches!(
        db_auth::update_user(
            db.connection(),
            user.id,
            &UserPatch::default(),
            &Caller::cli(),
            None,
            instant()
        )
        .await,
        Err(AuthError::NotFound(_))
    ));
    assert!(matches!(
        db_auth::disable_user(db.connection(), user.id, &Caller::cli(), None, instant()).await,
        Err(AuthError::NotFound(_))
    ));
    // Recreate the user to test enable on a disabled row.
    db.connection()
        .execute_unprepared("DROP TRIGGER delete_updated_user ON users")
        .await
        .expect("drop user update trigger");
    let user2 = db_auth::create_user(
        db.connection(),
        &NewUser {
            username: "bob".to_owned(),
            ..new.clone()
        },
        &Caller::cli(),
        None,
        instant(),
    )
    .await
    .expect("user2");
    db_auth::disable_user(db.connection(), user2.id, &Caller::cli(), None, instant())
        .await
        .expect("disable user2");
    db.connection()
        .execute_unprepared(
            "CREATE TRIGGER delete_updated_user AFTER UPDATE ON users FOR EACH ROW EXECUTE FUNCTION delete_updated_user()",
        )
        .await
        .expect("user update trigger again");
    assert!(matches!(
        db_auth::enable_user(db.connection(), user2.id, &Caller::cli(), None, instant()).await,
        Err(AuthError::NotFound(_))
    ));
    db.connection()
        .execute_unprepared("DROP TRIGGER delete_updated_user ON users")
        .await
        .expect("drop user update trigger");

    let token = db_auth::create_token(
        db.connection(),
        &NewToken {
            name: "tok".to_owned(),
            ..token_new
        },
        &Caller::cli(),
        None,
        instant(),
    )
    .await
    .expect("token");
    db.connection()
        .execute_unprepared(
            "CREATE OR REPLACE FUNCTION delete_updated_token() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN \
             DELETE FROM api_tokens WHERE id = NEW.id; RETURN NULL; END; $$; \
             CREATE TRIGGER delete_updated_token AFTER UPDATE ON api_tokens FOR EACH ROW EXECUTE FUNCTION delete_updated_token()",
        )
        .await
        .expect("token update trigger");
    assert!(matches!(
        db_auth::update_token(
            db.connection(),
            token.token.id,
            &flakeradar_db::auth::TokenPatch::default(),
            &Caller::cli(),
            None,
            instant()
        )
        .await,
        Err(AuthError::NotFound(_))
    ));
    db.connection()
        .execute_unprepared("DROP TRIGGER delete_updated_token ON api_tokens")
        .await
        .expect("drop token update trigger");
    // Rotate reads the token after inserting a secret; deleting it from that
    // trigger makes load_token answer None.
    db.connection()
        .execute_unprepared(
            "CREATE OR REPLACE FUNCTION delete_token_on_secret() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN \
             DELETE FROM api_tokens WHERE id = NEW.token_id; RETURN NEW; END; $$; \
             CREATE TRIGGER delete_token_on_secret AFTER INSERT ON api_token_secrets \
             FOR EACH ROW EXECUTE FUNCTION delete_token_on_secret()",
        )
        .await
        .expect("secret trigger");
    assert!(matches!(
        db_auth::rotate_token(
            db.connection(),
            token.token.id,
            0,
            &Caller::cli(),
            None,
            instant()
        )
        .await,
        Err(AuthError::NotFound(_))
    ));
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one test drives every authorization refusal and tracing path"
)]
async fn denied_admin_issue_unlink_scoped_writes_and_tracing_paths() {
    tracing_on();
    let db = TestDb::new().await.expect("a test database");
    ensure_test_default_tracker(db.connection())
        .await
        .expect("the default Tracker exists");
    let one = make_project()
        .repo("acme/one")
        .project("default")
        .create(&db)
        .await;
    let two = make_project()
        .repo("acme/two")
        .project("default")
        .create(&db)
        .await;
    let test_one = make_test_case(&one).name("one").create(&db).await;
    let test_two = make_test_case(&two).name("two").create(&db).await;
    let admin = seed_user(&db, "root", AccessLevel::Admin, true, &[]).await;
    let admin_cookie = session_cookie(&db, admin.id).await;
    let reader = seed_user(&db, "reader", AccessLevel::Read, false, &["acme/one"]).await;
    let reader_cookie = session_cookie(&db, reader.id).await;
    let writer = seed_user(&db, "writer", AccessLevel::Write, false, &["acme/one"]).await;
    let writer_cookie = session_cookie(&db, writer.id).await;
    let read_token = seed_token(&db, "read", AccessLevel::Read, false, &["acme/one"]).await;
    let write_token = seed_token(&db, "write", AccessLevel::Write, false, &["acme/one"]).await;
    let empty_token = seed_token(&db, "empty", AccessLevel::Read, false, &[]).await;
    let app = app(&db);
    let admin_write = [
        ("cookie", admin_cookie.as_str()),
        ("origin", ORIGIN),
        ("host", "localhost:5173"),
    ];

    // POST with explicit null expiry takes the Never arm.
    let reply = send_json(
        &app,
        Method::POST,
        "/api/admin/tokens",
        &admin_write,
        Some(json!({"name": "never", "access_level": "read", "all_repos": true, "repos": [], "expires_at": null})),
    )
    .await;
    assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.text());
    assert_eq!(reply.json()["token"]["expires_at"], Value::Null);

    // Delete routes allow an admin session only and refuse API tokens and
    // non-admin sessions; a stale shared token is simply an invalid credential.
    for headers in [
        vec![("x-api-key", write_token.as_str())],
        vec![
            ("cookie", reader_cookie.as_str()),
            ("origin", ORIGIN),
            ("host", "localhost:5173"),
        ],
    ] {
        let reply = send_json(
            &app,
            Method::DELETE,
            "/api/repos?repo=acme%2Fapp",
            &headers,
            None,
        )
        .await;
        assert_eq!(reply.status, StatusCode::FORBIDDEN, "{headers:?}");
    }
    let reply = send_json(
        &app,
        Method::DELETE,
        "/api/repos?repo=acme%2Fapp",
        &[("x-api-key", "stale-shared-token")],
        None,
    )
    .await;
    assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
    let reply = send_json(
        &app,
        Method::DELETE,
        "/api/repos?repo=acme%2Fapp",
        &admin_write,
        None,
    )
    .await;
    assert_eq!(reply.status, StatusCode::NOT_FOUND);

    // A read-only token cannot unlink an issue.
    let reply = send_json(
        &app,
        Method::DELETE,
        &format!("/api/tests/{}/issue", test_one.id),
        &[("x-api-key", read_token.as_str())],
        None,
    )
    .await;
    assert_eq!(reply.status, StatusCode::FORBIDDEN);

    // Write token links and unlinks in Scope; unlink outside Scope is 404.
    let body = json!({"number": 11});
    for method in [Method::PUT, Method::DELETE] {
        let is_put = method == Method::PUT;
        let reply = send_json(
            &app,
            method,
            &format!("/api/tests/{}/issue", test_one.id),
            &[
                ("x-api-key", write_token.as_str()),
                ("content-type", "application/json"),
            ],
            is_put.then_some(body.clone()),
        )
        .await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    }
    let reply = send_json(
        &app,
        Method::DELETE,
        &format!("/api/tests/{}/issue", test_two.id),
        &[("x-api-key", write_token.as_str())],
        None,
    )
    .await;
    assert_eq!(reply.status, StatusCode::NOT_FOUND);

    // A Write User limited to acme/one cannot quarantine a Test in acme/two:
    // the decision write answers None through its Access Scope check.
    let reply = send_json(
        &app,
        Method::POST,
        &format!("/api/tests/{}/quarantine", test_two.id),
        &[
            ("cookie", writer_cookie.as_str()),
            ("origin", ORIGIN),
            ("host", "localhost:5173"),
        ],
        Some(json!({"quarantined": true})),
    )
    .await;
    assert_eq!(reply.status, StatusCode::NOT_FOUND);

    // An empty named Scope filters every read out.
    let reply = send_json(
        &app,
        Method::GET,
        "/api/tests",
        &[("x-api-key", empty_token.as_str())],
        None,
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK);
    assert_eq!(reply.json()["total"], 0);

    // Direct database accepts refuse an upload outside the Access Scope.
    let limited = AccessScope::from_repos(["acme/one".to_owned()]).expect("scope");
    let junit = NewJunitReport {
        project_id: 0,
        repo_id: 0,
        body: Vec::new(),
        commit_sha: "abc".to_owned(),
        branch: "main".to_owned(),
        ci_run_id: String::new(),
        root: None,
        line_base: None,
        ci_job_id: None,
        ci_run_attempt: None,
        pipeline: None,
        default_branch: None,
        trace_context: None,
        upload_forge: None,
    };
    assert!(matches!(
        accept_junit_report(
            db.connection(),
            &limited,
            &Caller::cli(),
            None,
            "acme/two",
            "default",
            junit,
            instant()
        )
        .await,
        Err(DbError::OutOfScope { .. })
    ));
    let junit_with_forge = NewJunitReport {
        project_id: 0,
        repo_id: 0,
        body: Vec::new(),
        commit_sha: "def".to_owned(),
        branch: "main".to_owned(),
        ci_run_id: String::new(),
        root: None,
        line_base: None,
        ci_job_id: None,
        ci_run_attempt: None,
        pipeline: None,
        default_branch: None,
        trace_context: None,
        upload_forge: Some(RepoForge {
            kind: ForgeKind::GitLab,
            address: "https://gitlab.example".to_owned(),
        }),
    };
    assert!(matches!(
        accept_junit_report(
            db.connection(),
            &limited,
            &Caller::cli(),
            None,
            "acme/two",
            "default",
            junit_with_forge,
            instant()
        )
        .await,
        Err(DbError::OutOfScope { .. })
    ));
    let row = db
        .connection()
        .query_one_raw(Statement::from_string(
            DbBackend::Postgres,
            "SELECT upload_forge_kind, upload_forge_address FROM repos \
             WHERE name = 'acme/two'"
                .to_owned(),
        ))
        .await
        .expect("the Repo row reads")
        .expect("the Repo exists");
    let kind: Option<String> = row.try_get("", "upload_forge_kind").expect("a kind");
    let address: Option<String> = row.try_get("", "upload_forge_address").expect("an address");
    assert_eq!(
        kind, None,
        "an out-of-scope upload leaves the upload Forge NULL"
    );
    assert_eq!(
        address, None,
        "an out-of-scope upload leaves the upload Forge NULL"
    );
    let pipeline = NewPipelineReport {
        repo_id: 0,
        body: Vec::new(),
        commit_sha: "abc".to_owned(),
        branch: "main".to_owned(),
        ci_run_id: String::new(),
        ci_run_attempt: 1,
        pipeline: None,
        default_branch: None,
        trace_context: None,
    };
    assert!(matches!(
        accept_pipeline_report(
            db.connection(),
            &limited,
            &Caller::cli(),
            None,
            "acme/two",
            pipeline,
            instant()
        )
        .await,
        Err(DbError::OutOfScope { .. })
    ));

    // Audit warnings are emitted when inserts fail and never break the answer.
    db.connection()
        .execute_unprepared(
            "CREATE FUNCTION refuse_audit() RETURNS trigger LANGUAGE plpgsql AS $$ \
             BEGIN RAISE EXCEPTION 'no audit' USING ERRCODE = 'P0001'; END; $$; \
             CREATE TRIGGER refuse_audit BEFORE INSERT ON audit_events \
             FOR EACH ROW EXECUTE FUNCTION refuse_audit()",
        )
        .await
        .expect("trigger");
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
        Some("acme/one"),
        None,
        instant(),
    )
    .await;
    db.connection()
        .execute_unprepared("DROP TRIGGER refuse_audit ON audit_events")
        .await
        .expect("drop trigger");

    // ConnectInfo reaches the Auth extractor and the socket peer is recorded.
    let parts_request = Request::builder()
        .method(Method::GET)
        .uri("/api/tests")
        .body(())
        .expect("request");
    let (mut parts, ()) = parts_request.into_parts();
    parts
        .extensions
        .insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 1234))));
    let state = AppState::new(db.connection().clone(), Arc::new(test_settings()))
        .expect("state")
        .with_clock(Arc::new(FixedClock::new(instant())));
    let error = Auth::from_request_parts(&mut parts, &state)
        .await
        .expect_err("a request with no credential is refused");
    assert_eq!(error.status(), StatusCode::UNAUTHORIZED);

    // Closed database: Caller lookups log the resolver failure and answer 500;
    // a request with no credential needs no lookup and stays 401.
    let pool = db.connection().clone();
    let closed_state = AppState::new(pool.clone(), Arc::new(test_settings()))
        .expect("state")
        .with_clock(Arc::new(FixedClock::new(instant())));
    let closed = build_app(closed_state);
    pool.close().await.expect("the pool closes");
    let reply = send_json(
        &closed,
        Method::GET,
        "/api/tests",
        &[("x-api-key", "flkr_unknown")],
        None,
    )
    .await;
    assert_eq!(reply.status, StatusCode::INTERNAL_SERVER_ERROR);
    let reply = send_json(&closed, Method::GET, "/api/tests", &[], None).await;
    assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
    let reply = send_json(
        &closed,
        Method::GET,
        "/api/tests",
        &[("cookie", "flakeradar_session=unknown")],
        None,
    )
    .await;
    assert_eq!(reply.status, StatusCode::INTERNAL_SERVER_ERROR);
}

#[tokio::test]
async fn scoped_job_history_and_update_user_branches_are_covered() {
    let db = TestDb::new().await.expect("a test database");
    let project = make_project()
        .repo("acme/one")
        .project("default")
        .create(&db)
        .await;
    let pipeline = make_pipeline()
        .repo("acme/one")
        .name("ci")
        .create(&db)
        .await;
    let job = make_job(&pipeline).name("unit").create(&db).await;
    make_job_execution(&job)
        .ci_job_id("job-1")
        .create(&db)
        .await;
    let read_token = seed_token(&db, "reader", AccessLevel::Read, false, &["acme/one"]).await;
    let app = app(&db);
    let reply = send_json(
        &app,
        Method::GET,
        &format!("/api/jobs/{}/history", job.id),
        &[("x-api-key", read_token.as_str())],
        None,
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    let _ = project;

    // Update User guard branches: disabled admin, all_repos true/false,
    // explicit Repo list and promotion/demotion combinations.
    let admin1 = seed_user(&db, "admin1", AccessLevel::Admin, true, &[]).await;
    let _admin2 = seed_user(&db, "admin2", AccessLevel::Admin, true, &[]).await;
    db_auth::disable_user(db.connection(), admin1.id, &Caller::cli(), None, instant())
        .await
        .expect("disable admin1");
    let demoted = db_auth::update_user(
        db.connection(),
        admin1.id,
        &UserPatch {
            access_level: Some(AccessLevel::Read),
            all_repos: Some(false),
            repos: Some(vec!["acme/one".to_owned()]),
        },
        &Caller::cli(),
        None,
        instant(),
    )
    .await
    .expect("disabled admin may be demoted with a Scope");
    assert_eq!(demoted.access_level, AccessLevel::Read);
    let regular = seed_user(&db, "regular", AccessLevel::Read, false, &["acme/one"]).await;
    let all = db_auth::update_user(
        db.connection(),
        regular.id,
        &UserPatch {
            access_level: Some(AccessLevel::Read),
            all_repos: Some(true),
            repos: None,
        },
        &Caller::cli(),
        None,
        instant(),
    )
    .await
    .expect("all repos");
    assert!(all.all_repos);
    let scoped = db_auth::update_user(
        db.connection(),
        regular.id,
        &UserPatch {
            access_level: Some(AccessLevel::Read),
            all_repos: Some(false),
            repos: Some(vec!["acme/one".to_owned()]),
        },
        &Caller::cli(),
        None,
        instant(),
    )
    .await
    .expect("scoped repos");
    assert_eq!(scoped.repos, vec!["acme/one".to_owned()]);
    let promoted = db_auth::update_user(
        db.connection(),
        regular.id,
        &UserPatch {
            access_level: Some(AccessLevel::Admin),
            all_repos: None,
            repos: None,
        },
        &Caller::cli(),
        None,
        instant(),
    )
    .await
    .expect("promote");
    assert!(promoted.all_repos);
    let _ = reads::MAX_EXECUTIONS_LIMIT;
}

#[tokio::test]
async fn cli_reset_failures_name_no_secret() {
    let db = TestDb::new().await.expect("a test database");
    let dir = std::env::temp_dir().join(format!("flakeradar-admin-err-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("scratch");
    let profile = std::env::var("LLVM_PROFILE_FILE").ok();
    for (args, password) in [
        (vec!["admin", "reset-password", "Nobody"], "valid-pass-1!"),
        (vec!["admin", "reset-password", "Nobody"], "short"),
    ] {
        let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_flakeradar"));
        command
            .args(&args)
            .current_dir(&dir)
            .env_clear()
            .env("FLAKERADAR_DATABASE_URL", db.url())
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        if let Some(profile) = &profile {
            command.env("LLVM_PROFILE_FILE", profile);
        }
        let mut child = command.spawn().expect("the binary runs");
        child
            .stdin
            .as_mut()
            .expect("stdin")
            .write_all(password.as_bytes())
            .expect("write password");
        let output = child.wait_with_output().expect("exit");
        assert!(!output.status.success());
        assert!(!String::from_utf8_lossy(&output.stderr).contains(password));
    }
    // A user exists so a weak reset password reaches the password rule error arm.
    seed_user(&db, "someone", AccessLevel::Admin, true, &[]).await;
    let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_flakeradar"));
    command
        .args(["admin", "reset-password", "someone"])
        .current_dir(&dir)
        .env_clear()
        .env("FLAKERADAR_DATABASE_URL", db.url())
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    if let Some(profile) = &profile {
        command.env("LLVM_PROFILE_FILE", profile);
    }
    let mut child = command.spawn().expect("binary");
    child
        .stdin
        .as_mut()
        .expect("stdin")
        .write_all(b"short")
        .expect("password");
    let output = child.wait_with_output().expect("exit");
    assert!(!output.status.success());
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn cli_terminal_prompt_reads_a_password_and_refuses_mismatch() {
    let db = TestDb::new().await.expect("a test database");
    let dir = std::env::temp_dir().join(format!("flakeradar-pty-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("scratch");
    let profile = std::env::var("LLVM_PROFILE_FILE").ok();
    let path = std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".to_owned());
    let run = |args: &str, input: &str| {
        let command = format!("{} {args}", env!("CARGO_BIN_EXE_flakeradar"));
        let mut cmd = std::process::Command::new("script");
        cmd.args(["-qec", &command, "/dev/null"])
            .current_dir(&dir)
            .env_clear()
            .env("PATH", &path)
            .env("FLAKERADAR_DATABASE_URL", db.url())
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        if let Some(profile) = &profile {
            cmd.env("LLVM_PROFILE_FILE", profile);
        }
        let mut child = cmd.spawn().expect("script runs");
        child
            .stdin
            .as_mut()
            .expect("stdin")
            .write_all(input.as_bytes())
            .expect("write input");
        child.wait_with_output().expect("exit")
    };
    let output = run(
        "admin create ptyadmin",
        "correct-horse-1!\ncorrect-horse-1!\n",
    );
    assert!(
        output.status.success(),
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        db_auth::find_user_by_username(db.connection(), "ptyadmin", instant())
            .await
            .expect("query")
            .is_some()
    );
    let output = run(
        "admin reset-password ptyadmin",
        "correct-horse-1!\nother-pass-2!\n",
    );
    assert!(
        !output.status.success(),
        "mismatched confirmation is refused"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn a_token_scope_accepts_a_nested_repo_name() {
    let db = TestDb::new().await.expect("a test database");
    let token = seed_token(&db, "nested", AccessLevel::Read, false, &["group/sub/app"]).await;
    let project = make_project()
        .repo("group/sub/app")
        .project("backend")
        .create(&db)
        .await;
    make_test_case(&project)
        .name("scoped_nested")
        .flakiness_score(0.6)
        .create(&db)
        .await;
    make_project()
        .repo("group/sub/other")
        .project("backend")
        .create(&db)
        .await;
    let app = app(&db);
    let headers = [("x-api-key", token.as_str())];
    let repos = send_json(&app, Method::GET, "/api/repos", &headers, None).await;
    assert_eq!(repos.status, StatusCode::OK, "{}", repos.text());
    assert_eq!(
        repos.json().as_array().map(|items| {
            items
                .iter()
                .map(|item| item["name"].as_str().unwrap_or_default().to_owned())
                .collect::<Vec<_>>()
        }),
        Some(vec!["group/sub/app".to_owned()])
    );
    let tests = send_json(
        &app,
        Method::GET,
        "/api/tests?repo=group%2Fsub%2Fapp&project=backend",
        &headers,
        None,
    )
    .await;
    assert_eq!(tests.status, StatusCode::OK, "{}", tests.text());
    assert_eq!(tests.json()["total"], json!(1));
    let hidden = send_json(
        &app,
        Method::GET,
        "/api/tests?repo=group%2Fsub%2Fother&project=backend",
        &headers,
        None,
    )
    .await;
    assert_eq!(hidden.status, StatusCode::OK, "{}", hidden.text());
    assert_eq!(hidden.json()["total"], json!(0));
    let prefix = make_project()
        .repo("group/sub")
        .project("backend")
        .create(&db)
        .await;
    make_test_case(&prefix)
        .name("scoped_prefix")
        .flakiness_score(0.6)
        .create(&db)
        .await;
    let prefix_token = seed_token(&db, "prefix", AccessLevel::Read, false, &["group/sub"]).await;
    let prefix_headers = [("x-api-key", prefix_token.as_str())];
    let deeper = send_json(
        &app,
        Method::GET,
        "/api/tests?repo=group%2Fsub%2Fapp&project=backend",
        &prefix_headers,
        None,
    )
    .await;
    assert_eq!(deeper.status, StatusCode::OK, "{}", deeper.text());
    assert_eq!(
        deeper.json()["total"],
        json!(0),
        "a Scope names one Repo, not its child"
    );
    let shorter = send_json(
        &app,
        Method::GET,
        "/api/tests?repo=group%2Fsub&project=backend",
        &headers,
        None,
    )
    .await;
    assert_eq!(shorter.status, StatusCode::OK, "{}", shorter.text());
    assert_eq!(
        shorter.json()["total"],
        json!(0),
        "a nested Scope does not match a parent Repo"
    );
}
