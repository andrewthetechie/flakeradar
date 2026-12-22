//! A route-list-driven access matrix for every HTTP route and Caller kind.
//!
//! The route list comes from the published OpenAPI document, so a route added
//! without a declared access rule fails this test.

// Rust guideline compliant 2026-07-21

#![expect(
    clippy::expect_used,
    clippy::panic,
    reason = "a test fails loudly when a route is undeclared or answers the wrong status"
)]

use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use chrono::{DateTime, FixedOffset};
use flakeradar::app::{AppState, build_app};
use flakeradar_core::auth::{AccessLevel, Caller};
use flakeradar_db::auth::{self as db_auth, NewToken, NewUser};
use flakeradar_test_support::{
    FixedClock, Reply, TestDb, make_job, make_junit, make_pipeline, make_project, make_report,
    make_test_case, send, settings,
};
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
    ProtectedRead,
    ProtectedWrite,
    HumanWrite,
    AdminDelete,
    Admin,
    /// A User's own account: a session only.
    OwnAccount,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Who {
    Anonymous,
    ReadLimitedToken,
    WriteLimitedToken,
    ReadAllToken,
    Legacy,
    ReadLimitedUser,
    WriteLimitedUser,
    AdminUser,
}

impl Who {
    const ALL: [Self; 8] = [
        Self::Anonymous,
        Self::ReadLimitedToken,
        Self::WriteLimitedToken,
        Self::ReadAllToken,
        Self::Legacy,
        Self::ReadLimitedUser,
        Self::WriteLimitedUser,
        Self::AdminUser,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::Anonymous => "anonymous",
            Self::ReadLimitedToken => "read-limited token",
            Self::WriteLimitedToken => "write-limited token",
            Self::ReadAllToken => "read-all token",
            Self::Legacy => "legacy token",
            Self::ReadLimitedUser => "read-limited session",
            Self::WriteLimitedUser => "write-limited session",
            Self::AdminUser => "admin session",
        }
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
    clippy::unnested_or_patterns,
    reason = "the table lists every rule and Caller outcome explicitly"
)]
fn expect(rule: Rule, who: Who) -> Expect {
    use Expect::{Allowed, Denied401, Denied403};
    use Rule::{
        Admin, AdminDelete, HumanWrite, Metrics, Open, OwnAccount, ProtectedRead, ProtectedWrite,
        Read,
    };
    use Who::{
        AdminUser, Anonymous, Legacy, ReadAllToken, ReadLimitedToken, ReadLimitedUser,
        WriteLimitedToken, WriteLimitedUser,
    };
    match (rule, who) {
        (Open, _) | (Read, _) => Allowed,
        (ProtectedRead, Anonymous) => Denied401,
        (ProtectedRead, _) => Allowed,
        (Metrics, ReadLimitedToken | WriteLimitedToken | ReadLimitedUser | WriteLimitedUser) => {
            Denied403
        }
        (Metrics, _) => Allowed,
        (ProtectedWrite, Anonymous) => Denied401,
        (ProtectedWrite, ReadLimitedToken | ReadAllToken | ReadLimitedUser) => Denied403,
        (ProtectedWrite, _) => Allowed,
        (HumanWrite, Anonymous | Legacy | WriteLimitedUser | AdminUser) => Allowed,
        (HumanWrite, _) => Denied403,
        (AdminDelete, Anonymous) => Denied401,
        (AdminDelete, Legacy | AdminUser) => Allowed,
        (AdminDelete, _) => Denied403,
        (Admin, Anonymous) => Denied401,
        (Admin, AdminUser) => Allowed,
        (Admin, _) => Denied403,
        (OwnAccount, Anonymous) => Denied401,
        (OwnAccount, ReadLimitedUser | WriteLimitedUser | AdminUser) => Allowed,
        (OwnAccount, _) => Denied403,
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
        ("GET", "/api/auth/state" | "/api/auth/captcha")
        | ("POST", "/api/auth/login" | "/api/auth/login/totp" | "/api/auth/logout") => Rule::Open,
        _ if path.starts_with("/api/account/") => Rule::OwnAccount,
        // Where an MCP client finds and uses the authorization server. The
        // routes authenticate the client by what the request carries.
        (
            "GET",
            "/.well-known/oauth-authorization-server" | "/.well-known/oauth-protected-resource",
        )
        | ("POST", "/oauth/register" | "/oauth/token" | "/oauth/revoke") => Rule::Open,
        // Only a signed-in User approves a client.
        ("GET" | "POST", "/api/oauth/authorize") => Rule::OwnAccount,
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
            | "/api/reports/{report_id}",
        ) => Rule::Read,
        ("GET", "/api/quarantine") => Rule::ProtectedRead,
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
        (
            "DELETE",
            "/api/repos/{owner}/{name}" | "/api/repos/{owner}/{name}/projects/{project}",
        ) => Rule::AdminDelete,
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
    all_token: String,
    shared: &'static str,
    read_cookie: String,
    write_cookie: String,
    admin_cookie: String,
}

async fn make_token(
    db: &TestDb,
    name: &str,
    access: AccessLevel,
    all: bool,
    repos: Vec<String>,
) -> String {
    db_auth::create_token(
        db.connection(),
        &NewToken {
            name: name.to_owned(),
            access_level: access,
            all_repos: all,
            repos,
            expires_at: None,
        },
        &Caller::cli(),
        None,
        instant(),
    )
    .await
    .expect("token")
    .secret
}

async fn make_cookie(db: &TestDb, user_id: i64) -> String {
    let (_id, secret) = db_auth::create_session(db.connection(), user_id, instant(), None, None)
        .await
        .expect("session");
    format!("flakeradar_session={secret}")
}

#[expect(
    clippy::too_many_lines,
    reason = "one fixture seeds every resource the route matrix drives"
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
    let admin = db_auth::create_user(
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
    .expect("admin");
    let reader = db_auth::create_user(
        db.connection(),
        &NewUser {
            username: "reader".to_owned(),
            password: PASSWORD.to_owned(),
            access_level: AccessLevel::Read,
            all_repos: false,
            repos: vec!["acme/one".to_owned()],
            must_change_password: false,
            created_by: "test".to_owned(),
        },
        &Caller::cli(),
        None,
        instant(),
    )
    .await
    .expect("reader");
    let writer = db_auth::create_user(
        db.connection(),
        &NewUser {
            username: "writer".to_owned(),
            password: PASSWORD.to_owned(),
            access_level: AccessLevel::Write,
            all_repos: false,
            repos: vec!["acme/one".to_owned()],
            must_change_password: false,
            created_by: "test".to_owned(),
        },
        &Caller::cli(),
        None,
        instant(),
    )
    .await
    .expect("writer");
    let read_token = make_token(
        &db,
        "read",
        AccessLevel::Read,
        false,
        vec!["acme/one".to_owned()],
    )
    .await;
    let write_token = make_token(
        &db,
        "write",
        AccessLevel::Write,
        false,
        vec!["acme/one".to_owned()],
    )
    .await;
    let all_token = make_token(&db, "all", AccessLevel::Read, true, Vec::new()).await;
    let read_cookie = make_cookie(&db, reader.id).await;
    let write_cookie = make_cookie(&db, writer.id).await;
    let admin_cookie = make_cookie(&db, admin.id).await;
    let settings = settings(&[
        ("FLAKERADAR_API_TOKEN", "shared-matrix-token"),
        // MCP sign-in is on, so its routes enforce their rules.
        ("FLAKERADAR_PUBLIC_URL", "http://localhost:5173"),
    ]);
    let state = AppState::new(db.connection().clone(), Arc::new(settings))
        .expect("app state")
        .with_clock(Arc::new(FixedClock::new(instant())));
    let app = build_app(state);
    Fixture {
        _db: db,
        app,
        test_id: i64::from(test.id),
        job_id: i64::from(job.id),
        report_id: i64::from(report.id),
        read_token,
        write_token,
        all_token,
        shared: "shared-matrix-token",
        read_cookie,
        write_cookie,
        admin_cookie,
    }
}

impl Fixture {
    fn headers(&self, who: Who) -> Vec<(&'static str, &str)> {
        match who {
            Who::Anonymous => Vec::new(),
            Who::ReadLimitedToken => vec![("x-api-key", &self.read_token)],
            Who::WriteLimitedToken => vec![("x-api-key", &self.write_token)],
            Who::ReadAllToken => vec![("x-api-key", &self.all_token)],
            Who::Legacy => vec![("x-api-key", self.shared)],
            Who::ReadLimitedUser => vec![
                ("cookie", &self.read_cookie),
                ("origin", "http://localhost:5173"),
                ("host", "localhost:5173"),
            ],
            Who::WriteLimitedUser => vec![
                ("cookie", &self.write_cookie),
                ("origin", "http://localhost:5173"),
                ("host", "localhost:5173"),
            ],
            Who::AdminUser => vec![
                ("cookie", &self.admin_cookie),
                ("origin", "http://localhost:5173"),
                ("host", "localhost:5173"),
            ],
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
        } else if path == "/api/ci-runs/{ci_run_id}/failures" {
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
            ("PATCH", "/api/admin/tokens/{id}") => Some(json!({"name": "renamed"})),
            ("POST", "/api/admin/tokens/{id}/rotate") => Some(json!({})),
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
                let expected = expect(declared, who);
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
                    Expect::Denied401 => assert_eq!(
                        reply.status,
                        StatusCode::UNAUTHORIZED,
                        "{method} {path} as {} should be 401, got {}: {}",
                        who.label(),
                        reply.status,
                        reply.text()
                    ),
                    Expect::Denied403 => assert_eq!(
                        reply.status,
                        StatusCode::FORBIDDEN,
                        "{method} {path} as {} should be 403, got {}: {}",
                        who.label(),
                        reply.status,
                        reply.text()
                    ),
                }
            }
        }
    }
    assert!(count >= 40, "the document listed only {count} routes");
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
