//! A route-list-driven access matrix for every HTTP route and Caller kind.
//!
//! The route list comes from the published OpenAPI document, so a route added
//! without a declared access rule fails this test. A second test walks every
//! route literal in the router source and every OpenAPI path to prove that each
//! is either in the one explicit open table or closed by the default-deny gate.

// Rust guideline compliant 2026-07-21

#![expect(
    clippy::expect_used,
    clippy::panic,
    reason = "a test fails loudly when a route is undeclared or answers the wrong status"
)]

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use chrono::{DateTime, Duration, FixedOffset};
use flakeradar::app::{AppState, build_app};
use flakeradar_core::auth::{AccessLevel, Caller};
use flakeradar_db::auth::{self as db_auth, NewFederatedUser, NewToken, NewUser};
use flakeradar_test_support::{
    FixedClock, MCP_PUBLIC_URL, Reply, TestDb, make_job, make_junit, make_pipeline, make_project,
    make_report, make_test_case, mcp_sign_in, send, settings,
};
use sea_orm::{ConnectionTrait as _, DbBackend, Statement};
use serde_json::{Value, json};

const PASSWORD: &str = "correct-horse-1!";

fn instant() -> DateTime<FixedOffset> {
    DateTime::parse_from_rfc3339("2026-07-21T12:00:00+00:00").expect("a fixed instant")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Rule {
    Open,
    Metrics,
    Read,
    ProtectedWrite,
    HumanWrite,
    AdminDelete,
    Admin,
    /// A User's own account or OAuth approval: a User session only.
    OwnAccount,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Who {
    Anonymous,
    BadCredential,
    ExpiredToken,
    RevokedToken,
    DisabledUser,
    ForcedPasswordChange,
    ReadLimitedToken,
    WriteLimitedToken,
    ReadAllToken,
    WriteAllToken,
    ReadLimitedUser,
    WriteLimitedUser,
    ReadAllUser,
    WriteAllUser,
    AdminUser,
    FederatedLimitedUser,
    /// An admin who signs in at the identity provider and has no password.
    FederatedAdminUser,
    OAuthOnRest,
}

impl Who {
    const ALL: [Self; 18] = [
        Self::Anonymous,
        Self::BadCredential,
        Self::ExpiredToken,
        Self::RevokedToken,
        Self::DisabledUser,
        Self::ForcedPasswordChange,
        Self::ReadLimitedToken,
        Self::WriteLimitedToken,
        Self::ReadAllToken,
        Self::WriteAllToken,
        Self::ReadLimitedUser,
        Self::WriteLimitedUser,
        Self::ReadAllUser,
        Self::WriteAllUser,
        Self::AdminUser,
        Self::FederatedLimitedUser,
        Self::FederatedAdminUser,
        Self::OAuthOnRest,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::Anonymous => "anonymous",
            Self::BadCredential => "bad credential",
            Self::ExpiredToken => "expired token",
            Self::RevokedToken => "revoked token",
            Self::DisabledUser => "disabled User",
            Self::ForcedPasswordChange => "forced password change",
            Self::ReadLimitedToken => "read-limited token",
            Self::WriteLimitedToken => "write-limited token",
            Self::ReadAllToken => "read-all token",
            Self::WriteAllToken => "write-all token",
            Self::ReadLimitedUser => "read-limited session",
            Self::WriteLimitedUser => "write-limited session",
            Self::ReadAllUser => "read-all session",
            Self::WriteAllUser => "write-all session",
            Self::AdminUser => "admin session",
            Self::FederatedLimitedUser => "federated write-limited session",
            Self::FederatedAdminUser => "federated admin session",
            Self::OAuthOnRest => "OAuth token on REST",
        }
    }

    fn is_user_session(self) -> bool {
        matches!(
            self,
            Self::ReadLimitedUser
                | Self::WriteLimitedUser
                | Self::ReadAllUser
                | Self::WriteAllUser
                | Self::AdminUser
                | Self::FederatedLimitedUser
                | Self::FederatedAdminUser
        )
    }

    fn covers_all_repos(self) -> bool {
        matches!(
            self,
            Self::ReadAllToken
                | Self::WriteAllToken
                | Self::ReadAllUser
                | Self::WriteAllUser
                | Self::AdminUser
                | Self::FederatedAdminUser
        )
    }

    fn can_write(self) -> bool {
        matches!(
            self,
            Self::WriteLimitedToken
                | Self::WriteAllToken
                | Self::WriteLimitedUser
                | Self::WriteAllUser
                | Self::AdminUser
                | Self::FederatedLimitedUser
                | Self::FederatedAdminUser
        )
    }

    fn is_invalid(self) -> bool {
        matches!(
            self,
            Self::Anonymous
                | Self::BadCredential
                | Self::ExpiredToken
                | Self::RevokedToken
                | Self::DisabledUser
                | Self::OAuthOnRest
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Expect {
    Allowed,
    Denied401,
    Denied403,
}

#[expect(
    clippy::match_same_arms,
    reason = "the table lists every rule and Caller outcome explicitly"
)]
fn expect(rule: Rule, who: Who, method: &str, path: &str) -> Expect {
    use Expect::{Allowed, Denied401, Denied403};
    use Rule::{Admin, AdminDelete, HumanWrite, Metrics, Open, OwnAccount, ProtectedWrite, Read};
    if who.is_invalid() {
        return if rule == Open { Allowed } else { Denied401 };
    }
    if who == Who::ForcedPasswordChange {
        return if rule == Open || (method == "POST" && path == "/api/account/password") {
            Allowed
        } else {
            Denied403
        };
    }
    if rule == Open {
        return Allowed;
    }
    match rule {
        Open => Allowed,
        Metrics => {
            if who.covers_all_repos() {
                Allowed
            } else {
                Denied403
            }
        }
        Read => Allowed,
        ProtectedWrite => {
            if who.can_write() {
                Allowed
            } else {
                Denied403
            }
        }
        HumanWrite => {
            if who.is_user_session() && who.can_write() {
                Allowed
            } else {
                Denied403
            }
        }
        AdminDelete | Admin => {
            if matches!(who, Who::AdminUser | Who::FederatedAdminUser) {
                Allowed
            } else {
                Denied403
            }
        }
        OwnAccount => {
            if who.is_user_session() {
                Allowed
            } else {
                Denied403
            }
        }
    }
}

/// The declared access rule for one method and OpenAPI path template.
#[expect(
    clippy::match_same_arms,
    reason = "the route table names each moved method separately"
)]
fn rule(method: &str, path: &str) -> Rule {
    match (method, path) {
        ("GET", "/api/health" | "/api/health/ready") => Rule::Open,
        ("GET", "/api/auth/state" | "/api/auth/captcha" | "/api/auth/oidc/callback")
        | (
            "POST",
            "/api/auth/login"
            | "/api/auth/login/totp"
            | "/api/auth/logout"
            | "/api/auth/link"
            | "/api/auth/oidc/start",
        ) => Rule::Open,
        ("GET" | "POST", "/.well-known/oauth-protected-resource")
        | (
            "GET",
            "/.well-known/oauth-protected-resource/mcp" | "/.well-known/oauth-authorization-server",
        )
        | ("POST", "/oauth/register" | "/oauth/token" | "/oauth/revoke") => Rule::Open,
        _ if path.starts_with("/api/account/") => Rule::OwnAccount,
        // Only a signed-in User approves a client or sends dashboard telemetry.
        ("GET" | "POST", "/api/oauth/authorize") | ("POST", "/api/telemetry/browser") => {
            Rule::OwnAccount
        }
        ("GET", "/metrics") => Rule::Metrics,
        (
            "GET",
            "/api/repos"
            | "/api/tests"
            | "/api/summary"
            | "/api/tests/{test_id}/history"
            | "/api/jobs"
            | "/api/jobs/summary"
            | "/api/jobs/{job_id}/history"
            | "/api/ci-runs/{ci_run_id}/failures"
            | "/api/reports"
            | "/api/reports/summary"
            | "/api/reports/{report_id}"
            | "/api/quarantine",
        ) => Rule::Read,
        ("POST", "/api/ingest" | "/api/ingest/pipeline" | "/api/reports/{report_id}/retry") => {
            Rule::ProtectedWrite
        }
        ("DELETE", "/api/reports/{report_id}") => Rule::ProtectedWrite,
        ("PUT" | "DELETE", "/api/tests/{test_id}/issue" | "/api/jobs/{job_id}/issue") => {
            Rule::ProtectedWrite
        }
        (
            "POST",
            "/api/tests/{test_id}/quarantine"
            | "/api/tests/{test_id}/acknowledge"
            | "/api/jobs/{job_id}/acknowledge",
        ) => Rule::HumanWrite,
        ("DELETE", "/api/repos" | "/api/repos/projects/{project}") => Rule::AdminDelete,
        _ if path.starts_with("/api/admin/") => Rule::Admin,
        _ => panic!("route {method} {path} has no declared access rule"),
    }
}

struct Fixture {
    _db: TestDb,
    app: Router,
    test_id: i64,
    job_id: i64,
    report_id: i64,
    read_token: String,
    write_token: String,
    read_all_token: String,
    write_all_token: String,
    expired_token: String,
    revoked_token: String,
    oauth_token: String,
    read_cookie: String,
    write_cookie: String,
    read_all_cookie: String,
    write_all_cookie: String,
    admin_cookie: String,
    federated_cookie: String,
    federated_admin_cookie: String,
    disabled_cookie: String,
    forced_cookie: String,
}

async fn make_token(
    db: &TestDb,
    name: &str,
    access: AccessLevel,
    all: bool,
    repos: Vec<String>,
    expires_at: Option<DateTime<FixedOffset>>,
) -> (i64, String) {
    let created = db_auth::create_token(
        db.connection(),
        &NewToken {
            name: name.to_owned(),
            access_level: access,
            all_repos: all,
            repos,
            expires_at: expires_at.map(|at| at.with_timezone(&chrono::Utc)),
        },
        &Caller::cli(),
        None,
        instant(),
    )
    .await
    .expect("token");
    (created.token.id, created.secret)
}

async fn make_cookie(db: &TestDb, user_id: i64) -> String {
    let (_id, secret) = db_auth::create_session(db.connection(), user_id, instant(), None, None)
        .await
        .expect("session");
    format!("flakeradar_session={secret}")
}

async fn make_user(
    db: &TestDb,
    username: &str,
    access: AccessLevel,
    all_repos: bool,
    must_change_password: bool,
) -> i64 {
    db_auth::create_user(
        db.connection(),
        &NewUser {
            username: username.to_owned(),
            password: PASSWORD.to_owned(),
            access_level: access,
            all_repos,
            repos: if all_repos {
                Vec::new()
            } else {
                vec!["acme/one".to_owned()]
            },
            must_change_password,
            created_by: "test".to_owned(),
        },
        &Caller::cli(),
        None,
        instant(),
    )
    .await
    .expect("user")
    .id
}

/// A session of an admin with no password and a provider identity.
async fn make_federated_admin(db: &TestDb) -> String {
    let id = db_auth::create_federated_user(
        db.connection(),
        &NewFederatedUser {
            username: "fed-root".to_owned(),
            access_level: AccessLevel::Admin,
            all_repos: true,
            repos: Vec::new(),
            created_by: "test".to_owned(),
        },
        &Caller::cli(),
        None,
        instant(),
    )
    .await
    .expect("federated admin")
    .id;
    db.connection()
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "INSERT INTO user_identities \
             (user_id, issuer, subject, groups, created_at, updated_at) \
             VALUES ($1, 'https://id.example.com', 'fed-root', '[]', $2, $2)",
            [id.into(), instant().into()],
        ))
        .await
        .expect("identity");
    make_cookie(db, id).await
}

#[expect(
    clippy::too_many_lines,
    reason = "one fixture seeds every resource and every Caller the route matrix drives"
)]
async fn fixture() -> Fixture {
    let db = TestDb::new().await.expect("a test database");
    let one = make_project()
        .repo("acme/one")
        .project("default")
        .create(&db)
        .await;
    let _two = make_project()
        .repo("acme/two")
        .project("default")
        .create(&db)
        .await;
    let test = make_test_case(&one)
        .name("one_test")
        .flakiness_score(0.8)
        .create(&db)
        .await;
    let pipeline = make_pipeline()
        .repo("acme/one")
        .name("ci")
        .create(&db)
        .await;
    let job = make_job(&pipeline)
        .name("one_job")
        .flakiness_score(0.8)
        .create(&db)
        .await;
    let report = make_report(&one, one.repo_id)
        .commit_sha("abc")
        .status("failed")
        .create(&db)
        .await;

    let reader = make_user(&db, "reader", AccessLevel::Read, false, false).await;
    let writer = make_user(&db, "writer", AccessLevel::Write, false, false).await;
    let read_all = make_user(&db, "read-all", AccessLevel::Read, true, false).await;
    let write_all = make_user(&db, "write-all", AccessLevel::Write, true, false).await;
    let admin = make_user(&db, "root", AccessLevel::Admin, true, false).await;
    let forced = make_user(&db, "forced", AccessLevel::Write, true, true).await;
    let disabled = make_user(&db, "disabled", AccessLevel::Read, true, false).await;
    let disabled_cookie = make_cookie(&db, disabled).await;
    db_auth::disable_user(db.connection(), disabled, &Caller::cli(), None, instant())
        .await
        .expect("disable");

    let read_cookie = make_cookie(&db, reader).await;
    let write_cookie = make_cookie(&db, writer).await;
    let read_all_cookie = make_cookie(&db, read_all).await;
    let write_all_cookie = make_cookie(&db, write_all).await;
    let admin_cookie = make_cookie(&db, admin).await;
    let federated = db_auth::create_federated_user(
        db.connection(),
        &NewFederatedUser {
            username: "federated".to_owned(),
            access_level: AccessLevel::Write,
            all_repos: false,
            repos: vec!["acme/one".to_owned()],
            created_by: "test".to_owned(),
        },
        &Caller::cli(),
        None,
        instant(),
    )
    .await
    .expect("federated user")
    .id;
    let federated_cookie = make_cookie(&db, federated).await;
    let forced_cookie = make_cookie(&db, forced).await;
    let federated_admin_cookie = make_federated_admin(&db).await;

    let (_, read_token) = make_token(
        &db,
        "read",
        AccessLevel::Read,
        false,
        vec!["acme/one".to_owned()],
        None,
    )
    .await;
    let (_, write_token) = make_token(
        &db,
        "write",
        AccessLevel::Write,
        false,
        vec!["acme/one".to_owned()],
        None,
    )
    .await;
    let (_, read_all_token) =
        make_token(&db, "all", AccessLevel::Read, true, Vec::new(), None).await;
    let (_, write_all_token) =
        make_token(&db, "write-all", AccessLevel::Write, true, Vec::new(), None).await;
    let (_, expired_token) = make_token(
        &db,
        "expired",
        AccessLevel::Read,
        true,
        Vec::new(),
        Some(instant() - Duration::days(1)),
    )
    .await;
    let (revoked_id, revoked_token) =
        make_token(&db, "revoked", AccessLevel::Write, true, Vec::new(), None).await;
    db_auth::revoke_token(db.connection(), revoked_id, &Caller::cli(), None, instant())
        .await
        .expect("revoke");

    let state = AppState::new(
        db.connection().clone(),
        Arc::new(settings(&[("FLAKERADAR_PUBLIC_URL", MCP_PUBLIC_URL)])),
    )
    .expect("app state")
    .with_clock(Arc::new(FixedClock::new(instant())));
    let app = build_app(state);
    let oauth_token = mcp_sign_in(&app, &db, "oauth-user", AccessLevel::Read, &["acme/one"])
        .await
        .access_token;

    Fixture {
        _db: db,
        app,
        test_id: i64::from(test.id),
        job_id: i64::from(job.id),
        report_id: i64::from(report.id),
        read_token,
        write_token,
        read_all_token,
        write_all_token,
        expired_token,
        revoked_token,
        oauth_token,
        read_cookie,
        write_cookie,
        read_all_cookie,
        write_all_cookie,
        admin_cookie,
        federated_cookie,
        federated_admin_cookie,
        disabled_cookie,
        forced_cookie,
    }
}

/// The cookie and same-origin headers a User session write sends.
fn cookie_headers(value: &str) -> Vec<(&'static str, &str)> {
    vec![
        ("cookie", value),
        ("origin", MCP_PUBLIC_URL),
        ("host", "localhost:8000"),
    ]
}

impl Fixture {
    fn headers(&self, who: Who) -> Vec<(&'static str, &str)> {
        match who {
            Who::Anonymous => Vec::new(),
            Who::BadCredential => vec![("x-api-key", "not-a-real-token")],
            Who::ExpiredToken => vec![("x-api-key", self.expired_token.as_str())],
            Who::RevokedToken => vec![("x-api-key", self.revoked_token.as_str())],
            Who::DisabledUser => cookie_headers(self.disabled_cookie.as_str()),
            Who::ForcedPasswordChange => cookie_headers(self.forced_cookie.as_str()),
            Who::ReadLimitedToken => vec![("x-api-key", self.read_token.as_str())],
            Who::WriteLimitedToken => vec![("x-api-key", self.write_token.as_str())],
            Who::ReadAllToken => vec![("x-api-key", self.read_all_token.as_str())],
            Who::WriteAllToken => vec![("x-api-key", self.write_all_token.as_str())],
            Who::ReadLimitedUser => cookie_headers(self.read_cookie.as_str()),
            Who::WriteLimitedUser => cookie_headers(self.write_cookie.as_str()),
            Who::ReadAllUser => cookie_headers(self.read_all_cookie.as_str()),
            Who::WriteAllUser => cookie_headers(self.write_all_cookie.as_str()),
            Who::AdminUser => cookie_headers(self.admin_cookie.as_str()),
            Who::FederatedLimitedUser => cookie_headers(self.federated_cookie.as_str()),
            Who::FederatedAdminUser => cookie_headers(self.federated_admin_cookie.as_str()),
            Who::OAuthOnRest => vec![("authorization", &self.oauth_token)],
        }
    }

    fn uri(&self, path: &str, method: &str) -> String {
        let mut uri = path
            .replace("{test_id}", &self.test_id.to_string())
            .replace("{job_id}", &self.job_id.to_string())
            .replace("{report_id}", &self.report_id.to_string())
            .replace("{ci_run_id}", "missing-ci-run")
            .replace("{owner}", "missing")
            .replace("{name}", "repo")
            .replace("{project}", "default")
            .replace("{id}", "999999");
        if path == "/api/quarantine" {
            uri.push_str("?repo=acme/one&project=default");
        } else if path == "/api/admin/repos/assignment"
            || path == "/api/ci-runs/{ci_run_id}/failures"
            || (method == "DELETE"
                && (path == "/api/repos" || path == "/api/repos/projects/{project}"))
        {
            uri.push_str("?repo=acme/one");
        } else if path == "/api/ingest" {
            uri.push_str("?repo=acme/one&commit_sha=matrix&project=default");
        }
        if method == "GET" && path == "/api/admin/audit.csv" {
            return uri;
        }
        uri
    }

    fn body(path: &str, method: &str) -> (Option<Value>, Option<Vec<u8>>, Option<&'static str>) {
        if path == "/api/ingest" && method == "POST" {
            return (
                None,
                Some(make_junit(&[("t1", "passed")])),
                Some("application/xml"),
            );
        }
        let json_body = match (method, path) {
            ("POST", "/api/ingest/pipeline") => Some(json!({
                "repo": "acme/one",
                "provider": "github",
                "pipeline": ".github/workflows/ci.yml",
                "commit_sha": "abc",
                "branch": "main",
                "default_branch": "main",
                "ci_run_id": "42",
                "ci_run_attempt": 1,
                "jobs": [{
                    "ci_job_id": "100",
                    "name": "test",
                    "status": "passed",
                    "url": "https://github.com/acme/one/actions/runs/42/jobs/100",
                    "runner_name": "GitHub Actions 4",
                    "runner_labels": ["ubuntu-latest"]
                }]
            })),
            ("POST", "/api/admin/users") => Some(json!({
                "username": "matrix-new-user",
                "password": PASSWORD,
                "access_level": "read",
                "all_repos": true,
                "repos": []
            })),
            ("PATCH", "/api/admin/users/{id}") => Some(json!({"repos": ["acme/one"]})),
            ("POST", "/api/admin/users/{id}/password") => Some(json!({"new_password": PASSWORD})),
            ("POST", "/api/admin/tokens") => Some(json!({
                "name": "matrix-new-token",
                "access_level": "read",
                "all_repos": true,
                "repos": []
            })),
            ("PATCH", "/api/admin/tokens/{id}" | "/api/admin/trackers/{id}") => {
                Some(json!({"name": "renamed"}))
            }
            ("POST", "/api/admin/group-mappings/preview") => Some(json!({"rules": []})),
            ("PUT", "/api/admin/group-mappings") => Some(json!({
                "rules": [],
                "expected": {
                    "gain": 0,
                    "lose": 0,
                    "change": 0,
                    "unknown_groups": 0,
                    "admins_local": 1,
                    "admins_after": 1,
                    "admins_unknown_groups": 0,
                    "actor_loses_access": false
                },
                "expected_before": []
            })),
            ("POST", "/api/admin/tokens/{id}/rotate") => Some(json!({})),
            ("POST", "/api/admin/trackers") => Some(json!({
                "name": "matrix-new-tracker",
                "kind": "github",
                "address": "https://github.com"
            })),
            ("PUT", "/api/admin/trackers/{id}/credential") => {
                Some(json!({"credential": "ghs_matrix_token"}))
            }
            ("PUT", "/api/admin/repos/assignment") => Some(json!({"use_default_tracker": true})),
            ("POST", "/api/tests/{test_id}/quarantine") => Some(json!({"quarantined": true})),
            ("POST", "/api/tests/{test_id}/acknowledge" | "/api/jobs/{job_id}/acknowledge") => {
                Some(json!({"acknowledged": true, "days": 3}))
            }
            ("PUT", "/api/tests/{test_id}/issue" | "/api/jobs/{job_id}/issue") => {
                Some(json!({"number": 7}))
            }
            _ => None,
        };
        (json_body, None, None)
    }
}

async fn call(fixture: &Fixture, method: &str, path: &str, who: Who) -> Reply {
    let method_upper = method.to_uppercase();
    let method_obj = Method::from_bytes(method_upper.as_bytes()).expect("method");
    let mut builder = Request::builder()
        .method(method_obj)
        .uri(fixture.uri(path, &method_upper));
    for (name, value) in fixture.headers(who) {
        // Signing out would end the session every later route is asked with.
        let value = if path == "/api/auth/logout" && name == "cookie" {
            "flakeradar_session=no-such-session"
        } else {
            value
        };
        builder = builder.header(name, value);
    }
    let (json_body, raw_body, content_type) = Fixture::body(path, &method_upper);
    let body = if let Some(value) = json_body {
        builder = builder.header("content-type", "application/json");
        Body::from(value.to_string())
    } else if let Some(bytes) = raw_body {
        builder = builder.header("content-type", content_type.expect("content type"));
        Body::from(bytes)
    } else {
        Body::empty()
    };
    send(&fixture.app, builder.body(body).expect("request")).await
}

#[tokio::test]
async fn a_federated_admin_writes_only_from_this_origin() {
    let fixture = fixture().await;
    for (method, path) in [
        ("POST", "/api/admin/trackers"),
        ("PUT", "/api/admin/trackers/{id}/credential"),
        ("POST", "/api/admin/trackers/{id}/test"),
        ("POST", "/api/admin/trackers/{id}/disable"),
        ("POST", "/api/admin/trackers/{id}/enable"),
        ("PUT", "/api/admin/repos/assignment"),
        ("POST", "/api/admin/group-mappings/preview"),
        ("PUT", "/api/admin/group-mappings"),
        ("DELETE", "/api/repos"),
        ("DELETE", "/api/repos/projects/{project}"),
    ] {
        let mut builder = Request::builder()
            .method(method)
            .uri(fixture.uri(path, method))
            .header("cookie", fixture.federated_admin_cookie.as_str())
            .header("origin", "https://elsewhere.example")
            .header("host", "localhost:8000");
        let (json_body, _, _) = Fixture::body(path, method);
        let body = if let Some(body) = json_body {
            builder = builder.header("content-type", "application/json");
            Body::from(body.to_string())
        } else {
            Body::empty()
        };
        let reply = send(&fixture.app, builder.body(body).expect("request")).await;
        assert_eq!(reply.status, StatusCode::FORBIDDEN, "{method} {path}");
    }
}

#[tokio::test]
async fn every_published_route_has_a_rule_and_enforces_it_for_every_caller() {
    let fixture = fixture().await;
    let document = serde_json::to_value(flakeradar::docs::document()).expect("document JSON");
    let paths = document["paths"].as_object().expect("paths object");
    let mut count = 0usize;
    for (path, item) in paths {
        let item = item.as_object().expect("path item");
        for method in item.keys() {
            if !matches!(
                method.as_str(),
                "get" | "post" | "put" | "patch" | "delete" | "head" | "options"
            ) {
                continue;
            }
            let declared = rule(&method.to_uppercase(), path);
            count += 1;
            for who in Who::ALL {
                let reply = call(&fixture, method, path, who).await;
                let expected = expect(declared, who, &method.to_uppercase(), path);
                match expected {
                    Expect::Allowed => assert!(
                        !matches!(
                            reply.status,
                            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN
                        ),
                        "{method} {path} as {} should be allowed, got {}: {}",
                        who.label(),
                        reply.status,
                        reply.text()
                    ),
                    Expect::Denied401 => {
                        assert_eq!(
                            reply.status,
                            StatusCode::UNAUTHORIZED,
                            "{method} {path} as {} should be 401, got {}: {}",
                            who.label(),
                            reply.status,
                            reply.text()
                        );
                        if who == Who::Anonymous || who == Who::BadCredential {
                            assert_eq!(
                                reply.json(),
                                json!({"detail": "Authentication required"}),
                                "{method} {path} as {} has the uniform body",
                                who.label()
                            );
                        }
                    }
                    Expect::Denied403 => {
                        assert_eq!(
                            reply.status,
                            StatusCode::FORBIDDEN,
                            "{method} {path} as {} should be 403, got {}: {}",
                            who.label(),
                            reply.status,
                            reply.text()
                        );
                        if who == Who::ForcedPasswordChange {
                            assert_eq!(
                                reply.json()["code"],
                                json!("password_change_required"),
                                "{method} {path} names the forced change"
                            );
                        }
                    }
                }
            }
        }
    }
    assert!(count >= 60, "the document listed only {count} routes");
}

/// Every `.route("…"` literal in the server source, plus the routes registered
/// through a named constant and the routes the documentation and MCP mount.
fn router_paths() -> BTreeSet<String> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut pending = vec![root.join("src")];
    let mut paths = BTreeSet::new();
    while let Some(directory) = pending.pop() {
        for entry in std::fs::read_dir(&directory).expect("the source tree is readable") {
            let path = entry.expect("a directory entry").path();
            if path.is_dir() {
                pending.push(path);
            } else if path.extension().is_some_and(|extension| extension == "rs") {
                let text = std::fs::read_to_string(&path).expect("a source file is readable");
                let mut rest = text.as_str();
                while let Some(at) = rest.find(".route(") {
                    let after = rest.get(at + ".route(".len()..).unwrap_or_default();
                    let trimmed = after.trim_start();
                    if let Some(body) = trimmed.strip_prefix('"')
                        && let Some(end) = body.find('"')
                        && let Some(found) = body.get(..end)
                    {
                        let _ = paths.insert(found.to_owned());
                    }
                    rest = rest.get(at + ".route(".len()..).unwrap_or_default();
                }
            }
        }
    }
    for path in [
        "/openapi.json",
        "/docs",
        "/docs/redoc.standalone.js",
        "/mcp",
        flakeradar::mcp::MCP_PATH,
    ] {
        let _ = paths.insert(path.to_owned());
    }
    paths
}

fn sample_uri(path: &str) -> String {
    path.replace("{test_id}", "1")
        .replace("{job_id}", "1")
        .replace("{report_id}", "1")
        .replace("{ci_run_id}", "run")
        .replace("{owner}", "acme")
        .replace("{name}", "one")
        .replace("{project}", "default")
        .replace("{id}", "1")
}

#[tokio::test]
async fn every_router_and_openapi_route_is_table_open_or_closed() {
    let fixture = fixture().await;
    let mut routes = router_paths();
    let document = serde_json::to_value(flakeradar::docs::document()).expect("document JSON");
    for path in document["paths"].as_object().expect("paths object").keys() {
        let _ = routes.insert(path.clone());
    }
    assert!(routes.len() >= 60, "found only {} routes", routes.len());
    for path in &routes {
        let open = flakeradar::open::OPEN_PATHS.contains(&path.as_str())
            || path == "/"
            || path == "/index.html"
            || path.starts_with("/assets/");
        let reply =
            flakeradar_test_support::request(&fixture.app, Method::GET, &sample_uri(path)).await;
        if open {
            assert_ne!(
                reply.status,
                StatusCode::UNAUTHORIZED,
                "{path} is in the open table and answered 401"
            );
        } else {
            assert_eq!(
                reply.status,
                StatusCode::UNAUTHORIZED,
                "{path} is not in the open table and was not closed by the gate: {} {}",
                reply.status,
                reply.text()
            );
        }
    }
}

#[tokio::test]
async fn open_documentation_routes_need_no_credential() {
    let fixture = fixture().await;
    for path in ["/openapi.json", "/docs", "/docs/redoc.standalone.js"] {
        let reply = send(
            &fixture.app,
            Request::builder()
                .method(Method::GET)
                .uri(path)
                .body(Body::empty())
                .expect("request"),
        )
        .await;
        assert_eq!(reply.status, StatusCode::OK, "{path}");
    }
}
