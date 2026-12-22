//! The MCP tool list, caller matrix and Scope isolation for every read tool.

// Rust guideline compliant 2026-07-21

#![expect(
    clippy::expect_used,
    clippy::panic,
    reason = "a test fails loudly when a tool is undeclared or answers the wrong thing"
)]

use std::sync::Arc;

use axum::Router;
use axum::http::StatusCode;
use chrono::{DateTime, FixedOffset};
use flakeradar::app::{AppState, build_app};
use flakeradar_core::auth::{AccessLevel, Caller};
use flakeradar_db::auth::{self as db_auth, NewToken, NewUser};
use flakeradar_test_support::{
    FixedClock, Reply, TestDb, make_job, make_job_execution, make_pipeline, make_project,
    make_test_case, mcp_meta, mcp_post, settings,
};
use serde_json::{Value, json};

const PASSWORD: &str = "correct-horse-1!";
const SHARED: &str = "mcp-matrix-token";

fn instant() -> DateTime<FixedOffset> {
    DateTime::parse_from_rfc3339("2026-07-21T12:00:00+00:00").expect("a fixed instant")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ToolRule {
    Read,
    Write,
}

fn tool_rule(name: &str) -> ToolRule {
    match name {
        "list_repos" | "list_projects" | "top_flaky_tests" | "search_tests" | "get_test"
        | "top_flaky_jobs" | "search_jobs" | "get_job" | "ci_run_failures" | "get_settings" => {
            ToolRule::Read
        }
        "link_issue" | "unlink_issue" => ToolRule::Write,
        _ => panic!("MCP tool {name} has no declared access rule"),
    }
}

#[derive(Debug, Clone, Copy)]
enum Who {
    Anonymous,
    ReadToken,
    WriteToken,
    ReadAllToken,
    Legacy,
    ReadUser,
    WriteUser,
    AdminUser,
}

impl Who {
    fn label(self) -> &'static str {
        match self {
            Self::Anonymous => "anonymous",
            Self::ReadToken => "read token",
            Self::WriteToken => "write token",
            Self::ReadAllToken => "read-all token",
            Self::Legacy => "legacy token",
            Self::ReadUser => "read session",
            Self::WriteUser => "write session",
            Self::AdminUser => "admin session",
        }
    }
}

struct Fixture {
    _db: TestDb,
    app: Router,
    test_one: i64,
    test_two: i64,
    job_one: i64,
    job_two: i64,
    read_token: String,
    write_token: String,
    all_token: String,
    read_cookie: String,
    write_cookie: String,
    admin_cookie: String,
}

async fn seed_secret(
    db: &TestDb,
    name: &str,
    access: AccessLevel,
    all: bool,
    repos: &[&str],
) -> String {
    db_auth::create_token(
        db.connection(),
        &NewToken {
            name: name.to_owned(),
            access_level: access,
            all_repos: all,
            repos: repos.iter().map(|repo| (*repo).to_owned()).collect(),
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

async fn seed_session(db: &TestDb, user_id: i64) -> String {
    let (_id, secret) = db_auth::create_session(db.connection(), user_id, instant(), None, None)
        .await
        .expect("session");
    format!("flakeradar_session={secret}")
}

#[expect(
    clippy::too_many_lines,
    reason = "one fixture seeds every resource the MCP tool matrix drives"
)]
async fn fixture() -> Fixture {
    let db = TestDb::new().await.expect("a test database");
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
    let test_one = make_test_case(&one)
        .name("one_test")
        .flakiness_score(0.8)
        .create(&db)
        .await;
    let test_two = make_test_case(&two)
        .name("two_test")
        .flakiness_score(0.8)
        .create(&db)
        .await;
    let pipe_one = make_pipeline()
        .repo("acme/one")
        .name("ci")
        .create(&db)
        .await;
    let pipe_two = make_pipeline()
        .repo("acme/two")
        .name("ci")
        .create(&db)
        .await;
    let job_one = make_job(&pipe_one)
        .name("one_job")
        .flakiness_score(0.8)
        .create(&db)
        .await;
    let job_two = make_job(&pipe_two)
        .name("two_job")
        .flakiness_score(0.8)
        .create(&db)
        .await;
    make_job_execution(&job_one)
        .ci_job_id("one-exec")
        .create(&db)
        .await;
    make_job_execution(&job_two)
        .ci_job_id("two-exec")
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
    let read_token = seed_secret(&db, "read", AccessLevel::Read, false, &["acme/one"]).await;
    let write_token = seed_secret(&db, "write", AccessLevel::Write, false, &["acme/one"]).await;
    let all_token = seed_secret(&db, "all", AccessLevel::Read, true, &[]).await;
    let read_cookie = seed_session(&db, reader.id).await;
    let write_cookie = seed_session(&db, writer.id).await;
    let admin_cookie = seed_session(&db, admin.id).await;
    let state = AppState::new(
        db.connection().clone(),
        Arc::new(settings(&[("FLAKERADAR_API_TOKEN", SHARED)])),
    )
    .expect("app state")
    .with_clock(Arc::new(FixedClock::new(instant())));
    let app = build_app(state);
    Fixture {
        _db: db,
        app,
        test_one: i64::from(test_one.id),
        test_two: i64::from(test_two.id),
        job_one: i64::from(job_one.id),
        job_two: i64::from(job_two.id),
        read_token,
        write_token,
        all_token,
        read_cookie,
        write_cookie,
        admin_cookie,
    }
}

impl Fixture {
    fn headers(&self, who: Who) -> Vec<(&'static str, String)> {
        match who {
            Who::Anonymous => Vec::new(),
            Who::ReadToken => vec![("authorization", format!("Bearer {}", self.read_token))],
            Who::WriteToken => vec![("authorization", format!("Bearer {}", self.write_token))],
            Who::ReadAllToken => vec![("authorization", format!("Bearer {}", self.all_token))],
            Who::Legacy => vec![("authorization", format!("Bearer {SHARED}"))],
            Who::ReadUser => vec![
                ("cookie", self.read_cookie.clone()),
                ("origin", "http://localhost".to_owned()),
            ],
            Who::WriteUser => vec![
                ("cookie", self.write_cookie.clone()),
                ("origin", "http://localhost".to_owned()),
            ],
            Who::AdminUser => vec![
                ("cookie", self.admin_cookie.clone()),
                ("origin", "http://localhost".to_owned()),
            ],
        }
    }

    fn arguments(&self, tool: &str) -> Value {
        match tool {
            "list_repos" | "get_settings" => json!({}),
            "list_projects" | "top_flaky_tests" | "top_flaky_jobs" => {
                json!({"repo": "acme/one"})
            }
            "search_tests" | "search_jobs" => {
                json!({"repo": "acme/one", "query": "one"})
            }
            "get_test" | "unlink_issue" => json!({"test_id": self.test_one}),
            "get_job" => json!({"job_id": self.job_one}),
            "ci_run_failures" => json!({"repo": "acme/one", "ci_run_id": "run-one"}),
            "link_issue" => json!({"test_id": self.test_one, "number": 10}),
            other => panic!("no arguments fixture for {other}"),
        }
    }

    async fn call_tool(&self, tool: &str, arguments: Value, who: Who) -> Reply {
        let params = json!({
            "name": tool,
            "arguments": arguments,
            "_meta": mcp_meta(),
        });
        let body = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": params,
        });
        let headers = self.headers(who);
        let borrowed: Vec<(&str, &str)> = headers
            .iter()
            .map(|(name, value)| (*name, value.as_str()))
            .chain([("mcp-method", "tools/call"), ("mcp-name", tool)])
            .collect();
        mcp_post(&self.app, &body, &borrowed).await
    }
}

fn tool_error_text(reply: &Reply) -> Option<String> {
    let body = reply.json();
    let result = body.get("result")?;
    if result.get("isError") != Some(&Value::Bool(true)) {
        return None;
    }
    result
        .get("content")
        .and_then(Value::as_array)
        .and_then(|blocks| blocks.first())
        .and_then(|block| block.get("text"))
        .and_then(Value::as_str)
        .map(str::to_owned)
}

#[tokio::test]
async fn every_mcp_tool_has_a_rule_and_answers_every_caller_kind() {
    let fixture = fixture().await;
    let tools: Vec<String> = flakeradar::mcp::tools()
        .into_iter()
        .map(|tool| tool.name.to_string())
        .collect();
    assert_eq!(tools.len(), 12, "{tools:?}");
    for tool in &tools {
        let rule = tool_rule(tool);
        for who in [
            Who::ReadToken,
            Who::WriteToken,
            Who::ReadAllToken,
            Who::Legacy,
            Who::ReadUser,
            Who::WriteUser,
            Who::AdminUser,
        ] {
            let reply = fixture.call_tool(tool, fixture.arguments(tool), who).await;
            assert_eq!(
                reply.status,
                StatusCode::OK,
                "{tool} as {} answered HTTP {}: {}",
                who.label(),
                reply.status,
                reply.text()
            );
            let error = tool_error_text(&reply);
            match (rule, who) {
                (ToolRule::Write, Who::ReadToken | Who::ReadAllToken | Who::ReadUser) => {
                    let text = error.unwrap_or_else(|| {
                        panic!("{tool} as {} should refuse: {}", who.label(), reply.text())
                    });
                    assert!(text.contains("cannot write"), "{tool}: {text}");
                }
                _ => {
                    if let Some(text) = error {
                        assert!(
                            !text.contains("cannot write"),
                            "{tool} as {} was refused as a write: {text}",
                            who.label()
                        );
                    }
                }
            }
        }
        let anonymous = fixture
            .call_tool(tool, fixture.arguments(tool), Who::Anonymous)
            .await;
        assert_eq!(
            anonymous.status,
            StatusCode::UNAUTHORIZED,
            "{tool} anonymous answered {}",
            anonymous.status
        );
        assert_eq!(
            anonymous.header("www-authenticate").as_deref(),
            Some("Bearer")
        );
    }
}

fn result_text(reply: &Reply) -> String {
    reply.json().to_string()
}

#[tokio::test]
async fn every_mcp_read_tool_hides_the_other_repo_from_a_scoped_token() {
    let fixture = fixture().await;
    let token = Who::ReadToken;

    let reply = fixture.call_tool("list_repos", json!({}), token).await;
    let text = result_text(&reply);
    assert!(text.contains("acme/one"), "{text}");
    assert!(!text.contains("acme/two"), "{text}");

    let reply = fixture
        .call_tool("list_projects", json!({"repo": "acme/two"}), token)
        .await;
    let missing = tool_error_text(&reply).expect("unknown repo is a tool error");
    assert!(missing.contains("Unknown repo"), "{missing}");
    let reply = fixture
        .call_tool("list_projects", json!({"repo": "acme/one"}), token)
        .await;
    assert!(tool_error_text(&reply).is_none());

    for (tool, arguments, banned) in [
        ("top_flaky_tests", json!({"repo": "acme/two"}), "two_test"),
        (
            "search_tests",
            json!({"repo": "acme/two", "query": "two"}),
            "two_test",
        ),
        ("top_flaky_jobs", json!({"repo": "acme/two"}), "two_job"),
        (
            "search_jobs",
            json!({"repo": "acme/two", "query": "two"}),
            "two_job",
        ),
    ] {
        let reply = fixture.call_tool(tool, arguments, token).await;
        let text = result_text(&reply);
        assert!(!text.contains(banned), "{tool} leaked {banned}: {text}");
        assert!(tool_error_text(&reply).is_none() || tool == "top_flaky_tests");
    }

    let reply = fixture
        .call_tool("get_test", json!({"test_id": fixture.test_two}), token)
        .await;
    let text = tool_error_text(&reply).expect("outside test is not found");
    assert!(
        text.contains(&format!("No test with id {}", fixture.test_two)),
        "{text}"
    );
    assert!(!text.contains("two_test"), "{text}");

    let reply = fixture
        .call_tool(
            "get_test",
            json!({"repo": "acme/two", "name": "two_test"}),
            token,
        )
        .await;
    let text = tool_error_text(&reply).expect("named test outside is not found");
    assert!(text.contains("No test named"), "{text}");

    let reply = fixture
        .call_tool("get_job", json!({"job_id": fixture.job_two}), token)
        .await;
    let text = tool_error_text(&reply).expect("outside job is not found");
    assert!(
        text.contains(&format!("No job with id {}", fixture.job_two)),
        "{text}"
    );
    assert!(!text.contains("two_job"), "{text}");

    let reply = fixture
        .call_tool(
            "ci_run_failures",
            json!({"repo": "acme/two", "ci_run_id": "run-two"}),
            token,
        )
        .await;
    let text = tool_error_text(&reply).expect("outside CI run is not found");
    assert_eq!(text, "Repo not found");

    // The all-repos token still sees both Repos.
    let reply = fixture
        .call_tool("list_repos", json!({}), Who::ReadAllToken)
        .await;
    let text = result_text(&reply);
    assert!(
        text.contains("acme/one") && text.contains("acme/two"),
        "{text}"
    );
}
