//! The MCP tool list, caller matrix and Scope isolation for every read tool.
//!
//! Only an OAuth grant opens `/mcp/` (ADR 0016). API tokens, the shared token
//! and session cookies are all refused there.

// Rust guideline compliant 2026-07-21

#![expect(
    clippy::expect_used,
    clippy::panic,
    reason = "a test fails loudly when a tool is undeclared or answers the wrong thing"
)]

use std::sync::Arc;

use axum::Router;
use axum::http::{Method, StatusCode};
use chrono::{DateTime, FixedOffset};
use flakeradar::app::{AppState, build_app};
use flakeradar_core::auth::{AccessLevel, Caller};
use flakeradar_core::federated::{Groups, VerifiedIdentity};
use flakeradar_db::auth::{self as db_auth, NewToken};
use flakeradar_db::federated::{self, SignInFacts, SignInOutcome};
use flakeradar_test_support::{
    FixedClock, MCP_CHALLENGE, MCP_PUBLIC_URL, MCP_REDIRECT_URI, MCP_VERIFIER, Reply, TestDb,
    make_job, make_job_execution, make_pipeline, make_project, make_test_case, mcp_meta, mcp_post,
    mcp_sign_in, post, request_with_headers, settings,
};
use sea_orm::{ConnectionTrait as _, DbBackend, Statement};
use serde_json::{Value, json};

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
    ReadSession,
    ReadGrant,
    WriteGrant,
    AdminGrant,
    FederatedGrant,
}

impl Who {
    fn label(self) -> &'static str {
        match self {
            Self::Anonymous => "anonymous",
            Self::ReadToken => "read token",
            Self::WriteToken => "write token",
            Self::ReadAllToken => "read-all token",
            Self::Legacy => "legacy token",
            Self::ReadSession => "session cookie",
            Self::ReadGrant => "read grant",
            Self::WriteGrant => "write grant",
            Self::AdminGrant => "admin grant",
            Self::FederatedGrant => "federated grant",
        }
    }
}

struct Fixture {
    db: TestDb,
    app: Router,
    test_one: i64,
    test_two: i64,
    job_one: i64,
    job_two: i64,
    read_token: String,
    write_token: String,
    all_token: String,
    read_cookie: String,
    read_grant: String,
    write_grant: String,
    admin_grant: String,
    federated_grant: String,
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

    let read_token = seed_secret(&db, "read", AccessLevel::Read, false, &["acme/one"]).await;
    let write_token = seed_secret(&db, "write", AccessLevel::Write, false, &["acme/one"]).await;
    let all_token = seed_secret(&db, "all", AccessLevel::Read, true, &[]).await;
    let state = AppState::new(
        db.connection().clone(),
        Arc::new(settings(&[("FLAKERADAR_PUBLIC_URL", MCP_PUBLIC_URL)])),
    )
    .expect("app state")
    .with_clock(Arc::new(FixedClock::new(instant())));
    let app = build_app(state);
    let read = mcp_sign_in(&app, &db, "reader", AccessLevel::Read, &["acme/one"]).await;
    let write = mcp_sign_in(&app, &db, "writer", AccessLevel::Write, &["acme/one"]).await;
    let admin = mcp_sign_in(&app, &db, "root", AccessLevel::Admin, &[]).await;
    let federated_grant = federated_mcp_grant(&db, &app).await;
    Fixture {
        db,
        app,
        test_one: i64::from(test_one.id),
        test_two: i64::from(test_two.id),
        job_one: i64::from(job_one.id),
        job_two: i64::from(job_two.id),
        read_token,
        write_token,
        all_token,
        read_cookie: read.cookie,
        read_grant: read.access_token,
        write_grant: write.access_token,
        admin_grant: admin.access_token,
        federated_grant,
    }
}

/// Creates a federated User under a Group mapping rule and signs an MCP client in for it.
async fn federated_mcp_grant(db: &TestDb, app: &Router) -> String {
    db.connection()
        .execute_unprepared(
            "WITH inserted AS (\
               INSERT INTO group_mappings \
                 (group_name, access_level, all_repos, created_at, updated_at) \
               VALUES ('team', 'write', false, now(), now()) RETURNING id\
             ) \
             INSERT INTO group_mapping_repos (mapping_id, repo_name) \
             SELECT id, 'acme/one' FROM inserted",
        )
        .await
        .expect("the Group mapping rule inserts");
    let identity = VerifiedIdentity {
        issuer: "https://issuer.example".to_owned(),
        subject: "fed-mcp".to_owned(),
        username: Some("fed-mcp".to_owned()),
        groups: Groups::Known(vec!["team".to_owned()]),
    };
    let outcome = federated::sign_in(
        db.connection(),
        &identity,
        None,
        SignInFacts {
            ip: Some("127.0.0.1"),
            user_agent: Some("mcp-matrix"),
            previous_secret: None,
        },
        instant(),
    )
    .await
    .expect("the federated login runs");
    let secret = match outcome {
        SignInOutcome::SignedIn { secret, .. } => secret,
        other => panic!("the federated login must succeed, got {other:?}"),
    };
    let cookie = format!("flakeradar_session={secret}");
    mcp_grant_for_cookie(app, &cookie).await
}

/// Approves an MCP client for the User behind `cookie` and answers its access token.
async fn mcp_grant_for_cookie(app: &Router, cookie: &str) -> String {
    let json_headers = [("content-type", "application/json")];
    let registration =
        json!({"client_name": "Federated matrix client", "redirect_uris": [MCP_REDIRECT_URI]})
            .to_string();
    let reply = post(app, "/oauth/register", &json_headers, registration).await;
    let client_id = text_of(&reply, "client_id");
    let query = format!(
        "/api/oauth/authorize?response_type=code&client_id={client_id}\
         &redirect_uri={MCP_REDIRECT_URI}&code_challenge={MCP_CHALLENGE}\
         &code_challenge_method=S256&state=s"
    );
    let reply = request_with_headers(app, Method::GET, &query, &[("cookie", cookie)]).await;
    let request_id = text_of(&reply, "request_id");
    let decision = json!({
        "request_id": request_id,
        "decision": "approve",
        "read_only": false,
    })
    .to_string();
    let headers = [
        ("content-type", "application/json"),
        ("cookie", cookie),
        ("origin", MCP_PUBLIC_URL),
    ];
    let reply = post(app, "/api/oauth/authorize", &headers, decision).await;
    let redirect = text_of(&reply, "redirect_to");
    let code = redirect
        .split_once("?code=")
        .and_then(|(_, rest)| rest.split('&').next())
        .expect("the redirect carries a code");
    let exchange = format!(
        "grant_type=authorization_code&code={code}&client_id={client_id}\
         &redirect_uri={MCP_REDIRECT_URI}&code_verifier={MCP_VERIFIER}"
    );
    let form_headers = [("content-type", "application/x-www-form-urlencoded")];
    let reply = post(app, "/oauth/token", &form_headers, exchange).await;
    text_of(&reply, "access_token")
}

fn text_of(reply: &Reply, name: &str) -> String {
    reply
        .json()
        .get(name)
        .and_then(Value::as_str)
        .unwrap_or_else(|| panic!("no {name} in {}: {}", reply.status, reply.text()))
        .to_owned()
}

impl Fixture {
    fn headers(&self, who: Who) -> Vec<(&'static str, String)> {
        match who {
            Who::Anonymous => Vec::new(),
            Who::ReadToken => vec![("authorization", format!("Bearer {}", self.read_token))],
            Who::WriteToken => vec![("authorization", format!("Bearer {}", self.write_token))],
            Who::ReadAllToken => vec![("authorization", format!("Bearer {}", self.all_token))],
            Who::Legacy => vec![("authorization", "Bearer stale-shared-token".to_owned())],
            Who::ReadSession => vec![
                ("cookie", self.read_cookie.clone()),
                ("origin", MCP_PUBLIC_URL.to_owned()),
            ],
            Who::ReadGrant => vec![("authorization", format!("Bearer {}", self.read_grant))],
            Who::WriteGrant => vec![("authorization", format!("Bearer {}", self.write_grant))],
            Who::AdminGrant => vec![("authorization", format!("Bearer {}", self.admin_grant))],
            Who::FederatedGrant => {
                vec![("authorization", format!("Bearer {}", self.federated_grant))]
            }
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

/// Asserts that every MCP read tool hides `acme/two` from this `acme/one` grant.
async fn assert_scoped_grant_hides_the_other_repo(fixture: &Fixture, token: Who) {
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
    assert!(
        tool_error_text(&reply).is_none(),
        "a Repo in the Scope lists its Projects: {}",
        reply.text()
    );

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
        assert!(
            tool_error_text(&reply).is_none() || tool == "top_flaky_tests",
            "{tool} hides the other Repo: {text}"
        );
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
    assert_eq!(text, "Repo not found", "the other Repo stays hidden");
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
            Who::ReadGrant,
            Who::WriteGrant,
            Who::AdminGrant,
            Who::FederatedGrant,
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
            if (rule, matches!(who, Who::ReadGrant)) == (ToolRule::Write, true) {
                let text = error.unwrap_or_else(|| {
                    panic!("{tool} as {} should refuse: {}", who.label(), reply.text())
                });
                assert!(text.contains("cannot write"), "{tool}: {text}");
            } else if let Some(text) = error {
                assert!(
                    !text.contains("cannot write"),
                    "{tool} as {} was refused as a write: {text}",
                    who.label()
                );
            }
        }
        for who in [
            Who::Anonymous,
            Who::ReadToken,
            Who::WriteToken,
            Who::ReadAllToken,
            Who::Legacy,
            Who::ReadSession,
        ] {
            let refused = fixture.call_tool(tool, fixture.arguments(tool), who).await;
            assert_eq!(
                refused.status,
                StatusCode::UNAUTHORIZED,
                "{tool} as {} answered {}",
                who.label(),
                refused.status
            );
            let challenge = refused.header("www-authenticate").unwrap_or_default();
            assert!(challenge.starts_with("Bearer "), "{challenge}");
        }
    }
}

fn result_text(reply: &Reply) -> String {
    reply.json().to_string()
}

#[tokio::test]
async fn every_mcp_read_tool_hides_the_other_repo_from_a_scoped_grant() {
    let fixture = fixture().await;
    assert_scoped_grant_hides_the_other_repo(&fixture, Who::ReadGrant).await;

    // An admin's all-repos grant still sees both Repos.
    let reply = fixture
        .call_tool("list_repos", json!({}), Who::AdminGrant)
        .await;
    let text = result_text(&reply);
    assert!(
        text.contains("acme/one") && text.contains("acme/two"),
        "{text}"
    );
}

#[tokio::test]
async fn a_group_mapping_rule_scopes_a_federated_grant_and_hides_the_other_repo() {
    let fixture = fixture().await;
    let row = fixture
        .db
        .connection()
        .query_one_raw(Statement::from_string(
            DbBackend::Postgres,
            "SELECT u.all_repos, \
                    COALESCE((SELECT jsonb_agg(r.repo_name ORDER BY r.repo_name) \
                                FROM user_repos r WHERE r.user_id = u.id), '[]'::jsonb) AS repos \
               FROM users u WHERE u.username_key = 'fed-mcp'"
                .to_owned(),
        ))
        .await
        .expect("the federated User reads")
        .expect("the federated User exists");
    assert!(
        !row.try_get::<bool>("", "all_repos").expect("all_repos"),
        "the Group mapping rule narrows the Scope"
    );
    let repos: Value = row.try_get("", "repos").expect("repos");
    assert_eq!(repos, json!(["acme/one"]));
    assert_scoped_grant_hides_the_other_repo(&fixture, Who::FederatedGrant).await;
}
