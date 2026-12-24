//! Provider login over HTTP: link preview, start, callback, cookies and refusals.

// Rust guideline compliant 2026-07-21

#![expect(
    clippy::expect_used,
    reason = "a test fails loudly when an OIDC route answers the wrong shape"
)]

use std::net::TcpListener;
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{HeaderValue, Method, Request, StatusCode};
use chrono::{DateTime, Duration, FixedOffset};
use flakeradar::app::{AppState, build_app};
use flakeradar_core::auth::{AccessLevel, Caller};
use flakeradar_db::auth as db_auth;
use flakeradar_db::clock::Clock as _;
use flakeradar_db::link;
use flakeradar_test_support::{
    CapturedLog, MOCK_CLIENT_ID, MOCK_CLIENT_SECRET, MockProvider, Reply, SteppedClock, TestDb,
    send, settings,
};
use sea_orm::{ConnectionTrait as _, TransactionTrait as _};
use serde_json::{Value, json};
use url::Url;

const ORIGIN: &str = "http://localhost:8000";
const PASSWORD: &str = "correct-horse-1!";

fn instant() -> DateTime<FixedOffset> {
    DateTime::parse_from_rfc3339("2026-07-21T12:00:00+00:00").expect("a fixed instant")
}

async fn site(issuer: Option<&str>, public_url: &str) -> (TestDb, SteppedClock, Router) {
    let db = TestDb::new().await.expect("a test database");
    let clock = SteppedClock::new(instant());
    let mut pairs = vec![("FLAKERADAR_PUBLIC_URL", public_url)];
    if let Some(issuer) = issuer {
        pairs.push(("FLAKERADAR_OIDC_ISSUER", issuer));
        pairs.push(("FLAKERADAR_OIDC_CLIENT_ID", MOCK_CLIENT_ID));
        pairs.push(("FLAKERADAR_OIDC_CLIENT_SECRET", MOCK_CLIENT_SECRET));
    }
    let state = AppState::new(db.connection().clone(), Arc::new(settings(&pairs)))
        .expect("the app state builds")
        .with_clock(Arc::new(clock.clone()));
    (db, clock, build_app(state))
}

fn origin_for(public_url: &str) -> &'static str {
    if public_url.starts_with("https://") {
        "https://flake.example.com"
    } else {
        ORIGIN
    }
}

async fn call(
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

fn post_headers(origin: &'static str) -> Vec<(&'static str, &'static str)> {
    vec![("origin", origin), ("host", "localhost:8000")]
}

fn set_cookies(reply: &Reply) -> Vec<String> {
    reply
        .headers
        .get_all("set-cookie")
        .iter()
        .filter_map(|value| value.to_str().ok())
        .map(str::to_owned)
        .collect()
}

fn cookie_pair(header: &str) -> String {
    header.split(';').next().expect("a cookie pair").to_owned()
}

async fn pending_user(db: &TestDb, name: &str, now: DateTime<FixedOffset>) -> i64 {
    db_auth::create_federated_user(
        db.connection(),
        &db_auth::NewFederatedUser {
            username: name.to_owned(),
            access_level: AccessLevel::Read,
            all_repos: true,
            repos: Vec::new(),
            created_by: "test".to_owned(),
        },
        &Caller::cli(),
        None,
        now,
    )
    .await
    .expect("a pending User")
    .id
}

async fn local_user(db: &TestDb, name: &str, now: DateTime<FixedOffset>) -> i64 {
    db_auth::create_user(
        db.connection(),
        &db_auth::NewUser {
            username: name.to_owned(),
            password: PASSWORD.to_owned(),
            access_level: AccessLevel::Read,
            all_repos: true,
            repos: Vec::new(),
            must_change_password: false,
            created_by: "test".to_owned(),
        },
        &Caller::cli(),
        None,
        now,
    )
    .await
    .expect("a local User")
    .id
}

async fn add_link(db: &TestDb, user_id: i64, secret: &str, now: DateTime<FixedOffset>) {
    link::create(db.connection(), user_id, secret, &Caller::cli(), None, now)
        .await
        .expect("a link");
}

struct Started {
    reply: Reply,
    url: Url,
    state: String,
    code: String,
    binding: String,
}

async fn start(
    app: &Router,
    provider: &MockProvider,
    origin: &'static str,
    body: Value,
    cookies: Option<&str>,
) -> Started {
    let headers = post_headers(origin);
    let mut headers = headers;
    if let Some(cookie) = cookies {
        headers.push(("cookie", cookie));
    }
    let reply = call(
        app,
        Method::POST,
        "/api/auth/oidc/start",
        &headers,
        Some(body),
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    let body = reply.json();
    let url = Url::parse(
        body.get("authorize_url")
            .and_then(Value::as_str)
            .expect("a URL"),
    )
    .expect("the authorize URL parses");
    let state = url
        .query_pairs()
        .find_map(|(key, value)| (key == "state").then_some(value.into_owned()))
        .expect("a state query");
    let code = provider.authorize(&url);
    let set_cookie = reply.header("set-cookie").expect("the binding cookie");
    let binding = cookie_pair(&set_cookie);
    Started {
        reply,
        url,
        state,
        code,
        binding,
    }
}

async fn callback(
    app: &Router,
    provider: Option<&MockProvider>,
    state: &str,
    code: Option<&str>,
    binding: Option<&str>,
    issuer: Option<&str>,
) -> Reply {
    let uri = {
        let mut query = form_urlencoded::Serializer::new(String::new());
        if let Some(code) = code {
            query.append_pair("code", code);
        }
        query.append_pair("state", state);
        if let Some(issuer) = issuer.or_else(|| provider.map(MockProvider::issuer)) {
            query.append_pair("iss", issuer);
        }
        format!("/api/auth/oidc/callback?{}", query.finish())
    };
    let mut headers = vec![("host", "localhost:8000")];
    if let Some(binding) = binding {
        headers.push(("cookie", binding));
    }
    call(app, Method::GET, &uri, &headers, None).await
}

#[tokio::test]
async fn link_preview_names_the_user_and_answers_one_404_otherwise() {
    let provider = MockProvider::start().await;
    let (db, clock, app) = site(Some(provider.issuer()), ORIGIN).await;
    let now = clock.now();
    let user = pending_user(&db, "ada", now).await;
    add_link(&db, user, "link-secret", now).await;
    let headers = post_headers(ORIGIN);

    let reply = call(
        &app,
        Method::POST,
        "/api/auth/link",
        &headers,
        Some(json!({"token": "link-secret"})),
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    assert_eq!(reply.json(), json!({"username": "ada"}));

    let missing = call(
        &app,
        Method::POST,
        "/api/auth/link",
        &headers,
        Some(json!({"token": "unknown"})),
    )
    .await;
    assert_eq!(missing.status, StatusCode::NOT_FOUND);
    let expired = call(
        &app,
        Method::POST,
        "/api/auth/link",
        &headers,
        Some(json!({"token": "link-secret"})),
    )
    .await;
    assert_eq!(expired.status, StatusCode::OK, "preview never consumes");

    clock.advance(Duration::days(8));
    let expired = call(
        &app,
        Method::POST,
        "/api/auth/link",
        &headers,
        Some(json!({"token": "link-secret"})),
    )
    .await;
    assert_eq!(expired.status, StatusCode::NOT_FOUND);
    assert_eq!(expired.json(), missing.json());
}

#[tokio::test]
async fn start_is_off_without_a_provider_and_names_the_link_only_in_the_body() {
    let provider = MockProvider::start().await;
    let (db, clock, app) = site(None, ORIGIN).await;
    let headers = post_headers(ORIGIN);
    let reply = call(
        &app,
        Method::POST,
        "/api/auth/oidc/start",
        &headers,
        Some(json!({"next": "/account"})),
    )
    .await;
    assert_eq!(reply.status, StatusCode::NOT_FOUND);
    let body = reply.json();
    assert_eq!(
        body.get("detail").and_then(Value::as_str),
        Some("Provider login is not configured")
    );

    let (db2, clock2, app2) = site(Some(provider.issuer()), ORIGIN).await;
    let _ = db;
    let _ = clock;
    let user = pending_user(&db2, "ada", clock2.now()).await;
    add_link(&db2, user, "link-secret", clock2.now()).await;
    let started = start(
        &app2,
        &provider,
        ORIGIN,
        json!({"next": "/account?tab=1#keys", "link": "link-secret"}),
        None,
    )
    .await;
    let body = started.reply.json();
    let authorize_url = body["authorize_url"].as_str().expect("authorize URL");
    assert!(!authorize_url.contains("link-secret"), "{authorize_url}");
    assert!(
        started
            .reply
            .header("set-cookie")
            .expect("cookie")
            .contains("Path=/api/auth/oidc")
    );
    let header = started.reply.header("set-cookie").expect("cookie");
    assert!(header.ends_with("; HttpOnly; SameSite=Lax; Path=/api/auth/oidc; Max-Age=600"));
    assert_eq!(
        started
            .url
            .query_pairs()
            .find_map(|(key, value)| (key == "code_challenge_method").then_some(value.into_owned()))
            .as_deref(),
        Some("S256")
    );
    assert_eq!(
        started
            .url
            .query_pairs()
            .find_map(|(key, value)| (key == "client_id").then_some(value.into_owned()))
            .as_deref(),
        Some(MOCK_CLIENT_ID)
    );

    let bad_link = call(
        &app2,
        Method::POST,
        "/api/auth/oidc/start",
        &headers,
        Some(json!({"link": "missing"})),
    )
    .await;
    assert_eq!(bad_link.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one test drives the full link login, the database checks, the audit checks and the second login"
)]
async fn a_link_login_sets_the_session_returns_to_the_page_and_spends_the_link() {
    let provider = MockProvider::start().await;
    let (db, clock, app) = site(Some(provider.issuer()), ORIGIN).await;
    let user = pending_user(&db, "ada", clock.now()).await;
    add_link(&db, user, "link-secret", clock.now()).await;
    let started = start(
        &app,
        &provider,
        ORIGIN,
        json!({"next": "/account?tab=1#keys", "link": "link-secret"}),
        None,
    )
    .await;
    let reply = callback(
        &app,
        Some(&provider),
        &started.state,
        Some(&started.code),
        Some(&started.binding),
        None,
    )
    .await;
    assert_eq!(reply.status, StatusCode::SEE_OTHER, "{}", reply.text());
    assert_eq!(
        reply.header("location").as_deref(),
        Some("/account?tab=1#keys")
    );
    let cookies = set_cookies(&reply);
    assert!(
        cookies
            .iter()
            .any(|value| value.starts_with("flakeradar_session=")),
        "{cookies:?}"
    );
    assert!(
        cookies
            .iter()
            .any(|value| value.starts_with("flakeradar_oidc=;") && value.contains("Max-Age=0")),
        "{cookies:?}"
    );
    let session = cookie_pair(
        cookies
            .iter()
            .find(|value| value.starts_with("flakeradar_session="))
            .expect("session cookie"),
    );
    let state = call(
        &app,
        Method::GET,
        "/api/auth/state",
        &[("cookie", session.as_str())],
        None,
    )
    .await;
    let state = state.json();
    assert_eq!(
        state.pointer("/user/username").and_then(Value::as_str),
        Some("ada")
    );

    let preview = call(
        &app,
        Method::POST,
        "/api/auth/link",
        &post_headers(ORIGIN),
        Some(json!({"token": "link-secret"})),
    )
    .await;
    assert_eq!(preview.status, StatusCode::NOT_FOUND, "the link is spent");
    let identity = db
        .connection()
        .query_one_raw(sea_orm::Statement::from_string(
            sea_orm::DbBackend::Postgres,
            format!(
                "SELECT count(*) AS total FROM user_identities WHERE user_id = {user} \
                   AND subject = 'subject-1'"
            ),
        ))
        .await
        .expect("identity read")
        .expect("one row");
    assert_eq!(identity.try_get::<i64>("", "total").expect("total"), 1);
    let audit = db
        .connection()
        .query_one_raw(sea_orm::Statement::from_string(
            sea_orm::DbBackend::Postgres,
            "SELECT count(*) AS total FROM audit_events \
              WHERE action = 'login' AND outcome = 'ok' \
                AND detail ->> 'method' = 'provider'"
                .to_owned(),
        ))
        .await
        .expect("audit read")
        .expect("one row");
    assert_eq!(audit.try_get::<i64>("", "total").expect("total"), 1);
    let secret_leak = db
        .connection()
        .query_one_raw(sea_orm::Statement::from_string(
            sea_orm::DbBackend::Postgres,
            "SELECT count(*) AS total FROM audit_events WHERE detail::text LIKE '%link-secret%'"
                .to_owned(),
        ))
        .await
        .expect("audit read")
        .expect("one row");
    assert_eq!(secret_leak.try_get::<i64>("", "total").expect("total"), 0);

    // The known identity signs in again without a link and keeps its return page.
    let again = start(
        &app,
        &provider,
        ORIGIN,
        json!({"next": "/account#keys"}),
        Some(&session),
    )
    .await;
    let reply = callback(
        &app,
        Some(&provider),
        &again.state,
        Some(&again.code),
        Some(&again.binding),
        None,
    )
    .await;
    assert_eq!(reply.status, StatusCode::SEE_OTHER);
    assert_eq!(reply.header("location").as_deref(), Some("/account#keys"));
}

#[tokio::test]
async fn provider_callback_logs_hold_no_state_nonce_code_or_link_secret() {
    let provider = MockProvider::start().await;
    let (db, clock, app) = site(Some(provider.issuer()), ORIGIN).await;
    let user = pending_user(&db, "ada", clock.now()).await;
    add_link(&db, user, "link-log-secret", clock.now()).await;
    let started = start(
        &app,
        &provider,
        ORIGIN,
        json!({"next": "/account", "link": "link-log-secret"}),
        None,
    )
    .await;
    let nonce = started
        .url
        .query_pairs()
        .find_map(|(key, value)| (key == "nonce").then_some(value.into_owned()))
        .expect("a nonce query");
    let (reply, logged) = CapturedLog::during_call(async {
        callback(
            &app,
            Some(&provider),
            &started.state,
            Some(&started.code),
            Some(&started.binding),
            None,
        )
        .await
    })
    .await;
    assert_eq!(reply.status, StatusCode::SEE_OTHER, "{}", reply.text());
    for secret in [
        started.state.as_str(),
        started.code.as_str(),
        nonce.as_str(),
        "link-log-secret",
    ] {
        assert!(
            !logged.contains(secret),
            "the callback log held {secret}: {logged}"
        );
    }
}

#[tokio::test]
async fn a_return_page_on_another_site_is_never_followed() {
    let provider = MockProvider::start().await;
    for (index, target) in [
        "https://evil.example/steal",
        "/..//evil.example",
        "/.%2e//evil.example",
        "/%2e%2e//evil.example",
        "/a/..//evil.example/x",
    ]
    .into_iter()
    .enumerate()
    {
        let (db, clock, app) = site(Some(provider.issuer()), ORIGIN).await;
        let name = format!("ada{index}");
        let secret = format!("link-secret-{index}");
        let user = pending_user(&db, &name, clock.now()).await;
        add_link(&db, user, &secret, clock.now()).await;
        let started = start(
            &app,
            &provider,
            ORIGIN,
            json!({"next": target, "link": secret}),
            None,
        )
        .await;
        let reply = callback(
            &app,
            Some(&provider),
            &started.state,
            Some(&started.code),
            Some(&started.binding),
            None,
        )
        .await;
        assert_eq!(reply.header("location").as_deref(), Some("/"), "{target}");
    }
}

#[tokio::test]
async fn a_provider_error_redirects_with_provider_refused_and_is_audited() {
    let provider = MockProvider::start().await;
    let (db, _clock, app) = site(Some(provider.issuer()), ORIGIN).await;
    let reply = call(
        &app,
        Method::GET,
        "/api/auth/oidc/callback?error=access_denied&state=whatever",
        &[("host", "localhost:8000")],
        None,
    )
    .await;
    assert_eq!(reply.status, StatusCode::SEE_OTHER);
    assert_eq!(
        reply.header("location").as_deref(),
        Some("/login?provider_error=provider_refused")
    );
    let audit = db
        .connection()
        .query_one_raw(sea_orm::Statement::from_string(
            sea_orm::DbBackend::Postgres,
            "SELECT count(*) AS total FROM audit_events \
              WHERE action = 'login' AND outcome = 'failed' \
                AND detail ->> 'reason' = 'provider_refused'"
                .to_owned(),
        ))
        .await
        .expect("audit read")
        .expect("one row");
    assert_eq!(audit.try_get::<i64>("", "total").expect("total"), 1);
}

#[tokio::test]
async fn an_error_callback_without_a_matching_state_keeps_a_running_login_cookie() {
    let provider = MockProvider::start().await;
    let (_db, _clock, app) = site(Some(provider.issuer()), ORIGIN).await;
    let started = start(&app, &provider, ORIGIN, json!({"next": "/"}), None).await;
    let headers = vec![
        ("host", "localhost:8000"),
        ("cookie", started.binding.as_str()),
    ];
    for uri in [
        "/api/auth/oidc/callback?error=access_denied&state=wrong",
        "/api/auth/oidc/callback?error=access_denied",
    ] {
        let reply = call(&app, Method::GET, uri, &headers, None).await;
        assert_eq!(
            reply.header("location").as_deref(),
            Some("/login?provider_error=provider_refused")
        );
        assert!(
            !set_cookies(&reply)
                .iter()
                .any(|value| value.starts_with("flakeradar_oidc=")),
            "the running login cookie stays: {uri}"
        );
    }
    let signed = callback(
        &app,
        Some(&provider),
        &started.state,
        Some(&started.code),
        Some(&started.binding),
        None,
    )
    .await;
    assert_eq!(signed.status, StatusCode::SEE_OTHER, "{}", signed.text());

    let started = start(&app, &provider, ORIGIN, json!({"next": "/"}), None).await;
    let matching = format!(
        "/api/auth/oidc/callback?error=access_denied&state={}",
        started.state
    );
    let reply = call(
        &app,
        Method::GET,
        &matching,
        &[
            ("host", "localhost:8000"),
            ("cookie", started.binding.as_str()),
        ],
        None,
    )
    .await;
    assert!(
        set_cookies(&reply)
            .iter()
            .any(|value| value.starts_with("flakeradar_oidc=;") && value.contains("Max-Age=0")),
        "a matching error clears the binding"
    );
    let stopped = callback(
        &app,
        Some(&provider),
        &started.state,
        Some(&started.code),
        Some(&started.binding),
        None,
    )
    .await;
    assert_eq!(
        stopped.header("location").as_deref(),
        Some("/login?provider_error=login_expired")
    );
}

#[tokio::test]
async fn a_state_is_used_once_expires_and_needs_the_bound_browser() {
    let provider = MockProvider::start().await;
    let (db, clock, app) = site(Some(provider.issuer()), ORIGIN).await;
    let user = pending_user(&db, "ada", clock.now()).await;
    add_link(&db, user, "link-secret", clock.now()).await;
    let started = start(
        &app,
        &provider,
        ORIGIN,
        json!({"next": "/", "link": "link-secret"}),
        None,
    )
    .await;

    let wrong = callback(
        &app,
        Some(&provider),
        &started.state,
        Some(&started.code),
        Some("flakeradar_oidc=another-browser"),
        None,
    )
    .await;
    assert_eq!(
        wrong.header("location").as_deref(),
        Some("/login?provider_error=login_expired")
    );
    let good = callback(
        &app,
        Some(&provider),
        &started.state,
        Some(&started.code),
        Some(&started.binding),
        None,
    )
    .await;
    assert_eq!(good.status, StatusCode::SEE_OTHER);
    let reused = callback(
        &app,
        Some(&provider),
        &started.state,
        Some(&started.code),
        Some(&started.binding),
        None,
    )
    .await;
    assert_eq!(
        reused.header("location").as_deref(),
        Some("/login?provider_error=login_expired")
    );

    let user2 = pending_user(&db, "bob", clock.now()).await;
    add_link(&db, user2, "bob-link", clock.now()).await;
    let expired = start(
        &app,
        &provider,
        ORIGIN,
        json!({"next": "/", "link": "bob-link"}),
        None,
    )
    .await;
    clock.advance(Duration::minutes(11));
    let reply = callback(
        &app,
        Some(&provider),
        &expired.state,
        Some(&expired.code),
        Some(&expired.binding),
        None,
    )
    .await;
    assert_eq!(
        reply.header("location").as_deref(),
        Some("/login?provider_error=login_expired")
    );
    let missing = call(
        &app,
        Method::GET,
        "/api/auth/oidc/callback",
        &[("host", "localhost:8000")],
        None,
    )
    .await;
    assert_eq!(
        missing.header("location").as_deref(),
        Some("/login?provider_error=invalid_request")
    );
    assert!(
        !set_cookies(&missing)
            .iter()
            .any(|value| value.starts_with("flakeradar_oidc=")),
        "an invalid request keeps a running login cookie"
    );
}

#[tokio::test]
async fn unrelated_callbacks_keep_a_running_login_cookie() {
    let provider = MockProvider::start().await;
    let (db, clock, app) = site(Some(provider.issuer()), ORIGIN).await;
    let user = pending_user(&db, "ada", clock.now()).await;
    add_link(&db, user, "link-secret", clock.now()).await;
    let started = start(
        &app,
        &provider,
        ORIGIN,
        json!({"next": "/", "link": "link-secret"}),
        None,
    )
    .await;
    let headers = [
        ("host", "localhost:8000"),
        ("cookie", started.binding.as_str()),
    ];
    for uri in [
        "/api/auth/oidc/callback",
        "/api/auth/oidc/callback?code=x&state=wrong",
    ] {
        let reply = call(&app, Method::GET, uri, &headers, None).await;
        assert_eq!(
            reply.status,
            StatusCode::SEE_OTHER,
            "{uri}: {}",
            reply.text()
        );
        assert!(
            !set_cookies(&reply)
                .iter()
                .any(|value| value.starts_with("flakeradar_oidc=")),
            "the running login cookie stays: {uri}"
        );
    }
    let signed = callback(
        &app,
        Some(&provider),
        &started.state,
        Some(&started.code),
        Some(&started.binding),
        None,
    )
    .await;
    assert_eq!(signed.status, StatusCode::SEE_OTHER, "{}", signed.text());
    assert_eq!(signed.header("location").as_deref(), Some("/"));
    assert!(
        set_cookies(&signed)
            .iter()
            .any(|value| value.starts_with("flakeradar_session=")),
        "the login still finishes"
    );
}

#[tokio::test]
async fn a_disabled_user_refuses_a_started_provider_login() {
    let provider = MockProvider::start().await;
    let (db, clock, app) = site(Some(provider.issuer()), ORIGIN).await;
    let user = pending_user(&db, "ada", clock.now()).await;
    add_link(&db, user, "link-secret", clock.now()).await;
    let first = start(
        &app,
        &provider,
        ORIGIN,
        json!({"next": "/", "link": "link-secret"}),
        None,
    )
    .await;
    let signed = callback(
        &app,
        Some(&provider),
        &first.state,
        Some(&first.code),
        Some(&first.binding),
        None,
    )
    .await;
    assert_eq!(signed.status, StatusCode::SEE_OTHER);

    let started = start(&app, &provider, ORIGIN, json!({"next": "/"}), None).await;
    db_auth::disable_user(db.connection(), user, &Caller::cli(), None, clock.now())
        .await
        .expect("disabled");
    let refused = callback(
        &app,
        Some(&provider),
        &started.state,
        Some(&started.code),
        Some(&started.binding),
        None,
    )
    .await;
    assert_eq!(
        refused.header("location").as_deref(),
        Some("/login?provider_error=disabled")
    );
    assert!(
        !set_cookies(&refused)
            .iter()
            .any(|value| value.starts_with("flakeradar_session=")),
        "a refusal starts no session"
    );
    let audit = db
        .connection()
        .query_one_raw(sea_orm::Statement::from_string(
            sea_orm::DbBackend::Postgres,
            "SELECT count(*) AS total FROM audit_events \
              WHERE action = 'login' AND outcome = 'denied' \
                AND detail ->> 'method' = 'provider' \
                AND detail ->> 'reason' = 'disabled'"
                .to_owned(),
        ))
        .await
        .expect("audit read")
        .expect("one row");
    assert_eq!(audit.try_get::<i64>("", "total").expect("total"), 1);
}

#[tokio::test]
async fn an_unknown_identity_and_a_provider_failure_redirect_with_a_code() {
    let provider = MockProvider::start().await;
    let (db, clock, app) = site(Some(provider.issuer()), ORIGIN).await;
    let _ = db;
    let _ = clock;
    let started = start(&app, &provider, ORIGIN, json!({"next": "/"}), None).await;
    let reply = callback(
        &app,
        Some(&provider),
        &started.state,
        Some(&started.code),
        Some(&started.binding),
        None,
    )
    .await;
    assert_eq!(
        reply.header("location").as_deref(),
        Some("/login?provider_error=unknown_identity")
    );

    provider.update(|config| {
        config.nonce_override = Some("wrong-nonce".to_owned());
    });
    let started = start(&app, &provider, ORIGIN, json!({"next": "/"}), None).await;
    let reply = callback(
        &app,
        Some(&provider),
        &started.state,
        Some(&started.code),
        Some(&started.binding),
        None,
    )
    .await;
    assert_eq!(
        reply.header("location").as_deref(),
        Some("/login?provider_error=provider_failed")
    );
}

#[tokio::test]
async fn a_missing_or_wrong_callback_iss_is_refused_over_http() {
    let provider = MockProvider::start().await;
    provider.update(|config| {
        config.iss_parameter_supported = true;
    });
    let (db, clock, app) = site(Some(provider.issuer()), ORIGIN).await;
    let user = pending_user(&db, "ada", clock.now()).await;
    add_link(&db, user, "link-secret", clock.now()).await;
    let started = start(
        &app,
        &provider,
        ORIGIN,
        json!({"next": "/", "link": "link-secret"}),
        None,
    )
    .await;
    let mut query = form_urlencoded::Serializer::new(String::new());
    query.append_pair("code", &started.code);
    query.append_pair("state", &started.state);
    let uri = format!("/api/auth/oidc/callback?{}", query.finish());
    let reply = call(
        &app,
        Method::GET,
        &uri,
        &[
            ("host", "localhost:8000"),
            ("cookie", started.binding.as_str()),
        ],
        None,
    )
    .await;
    assert_eq!(
        reply.header("location").as_deref(),
        Some("/login?provider_error=provider_failed")
    );
}

#[tokio::test]
async fn an_https_instance_sets_secure_cookies() {
    let provider = MockProvider::start().await;
    let (db, clock, app) = site(Some(provider.issuer()), "https://flake.example.com").await;
    let user = pending_user(&db, "ada", clock.now()).await;
    add_link(&db, user, "link-secret", clock.now()).await;
    let started = start(
        &app,
        &provider,
        origin_for("https://flake.example.com"),
        json!({"next": "/", "link": "link-secret"}),
        None,
    )
    .await;
    let header = started.reply.header("set-cookie").expect("cookie");
    assert!(header.starts_with("__Host-flakeradar_oidc="), "{header}");
    assert!(header.contains("; Path=/;"), "{header}");
    assert!(header.ends_with("; Secure"), "{header}");
    let value = started
        .binding
        .split_once('=')
        .expect("a cookie pair")
        .1
        .to_owned();
    let plain = callback(
        &app,
        Some(&provider),
        &started.state,
        Some(&started.code),
        Some(&format!("flakeradar_oidc={value}")),
        None,
    )
    .await;
    assert_eq!(
        plain.header("location").as_deref(),
        Some("/login?provider_error=login_expired")
    );
    let reply = callback(
        &app,
        Some(&provider),
        &started.state,
        Some(&started.code),
        Some(&started.binding),
        None,
    )
    .await;
    assert_eq!(reply.status, StatusCode::SEE_OTHER, "{}", reply.text());
    let cookies = set_cookies(&reply);
    assert!(
        cookies.iter().any(
            |value| value.starts_with("__Host-flakeradar_session=") && value.contains("Secure")
        ),
        "{cookies:?}"
    );
    assert!(
        cookies
            .iter()
            .any(|value| value.starts_with("__Host-flakeradar_oidc=;")
                && value.contains("Path=/;")
                && value.contains("Max-Age=0")),
        "{cookies:?}"
    );
}

#[tokio::test]
async fn an_unreachable_provider_answers_503_and_password_login_still_works() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("a loopback port");
    let port = listener.local_addr().expect("the address").port();
    drop(listener);
    let issuer = format!("http://127.0.0.1:{port}");
    let (db, clock, app) = site(Some(&issuer), ORIGIN).await;
    local_user(&db, "root", clock.now()).await;
    let reply = call(
        &app,
        Method::POST,
        "/api/auth/oidc/start",
        &post_headers(ORIGIN),
        Some(json!({"next": "/"})),
    )
    .await;
    assert_eq!(
        reply.status,
        StatusCode::SERVICE_UNAVAILABLE,
        "{}",
        reply.text()
    );
    let login = call(
        &app,
        Method::POST,
        "/api/auth/login",
        &post_headers(ORIGIN),
        Some(json!({"username": "root", "password": PASSWORD})),
    )
    .await;
    assert_eq!(login.status, StatusCode::OK, "{}", login.text());
}

#[tokio::test]
async fn the_provider_routes_are_limited_per_address() {
    let provider = MockProvider::start().await;
    let (_db, _clock, app) = site(Some(provider.issuer()), ORIGIN).await;
    let headers = post_headers(ORIGIN);
    for _ in 0..30 {
        let reply = call(
            &app,
            Method::POST,
            "/api/auth/link",
            &headers,
            Some(json!({"token": "missing"})),
        )
        .await;
        assert_eq!(reply.status, StatusCode::NOT_FOUND);
    }
    let limited = call(
        &app,
        Method::POST,
        "/api/auth/link",
        &headers,
        Some(json!({"token": "missing"})),
    )
    .await;
    assert_eq!(limited.status, StatusCode::TOO_MANY_REQUESTS);
    assert!(limited.header("retry-after").is_some());

    for _ in 0..30 {
        let reply = call(
            &app,
            Method::POST,
            "/api/auth/oidc/start",
            &headers,
            Some(json!({"next": "/"})),
        )
        .await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    }
    let limited = call(
        &app,
        Method::POST,
        "/api/auth/oidc/start",
        &headers,
        Some(json!({"next": "/"})),
    )
    .await;
    assert_eq!(limited.status, StatusCode::TOO_MANY_REQUESTS);

    for _ in 0..30 {
        let reply = call(
            &app,
            Method::GET,
            "/api/auth/oidc/callback",
            &[("host", "localhost:8000")],
            None,
        )
        .await;
        assert_eq!(reply.status, StatusCode::SEE_OTHER);
    }
    let limited = call(
        &app,
        Method::GET,
        "/api/auth/oidc/callback",
        &[("host", "localhost:8000")],
        None,
    )
    .await;
    assert_eq!(limited.status, StatusCode::TOO_MANY_REQUESTS);
}

async fn admin_cookie(db: &TestDb, name: &str, now: DateTime<FixedOffset>) -> String {
    let user = db_auth::create_user(
        db.connection(),
        &db_auth::NewUser {
            username: name.to_owned(),
            password: PASSWORD.to_owned(),
            access_level: AccessLevel::Admin,
            all_repos: true,
            repos: Vec::new(),
            must_change_password: false,
            created_by: "test".to_owned(),
        },
        &Caller::cli(),
        None,
        now,
    )
    .await
    .expect("an admin User");
    let (_id, secret) = db_auth::create_session(db.connection(), user.id, now, None, None)
        .await
        .expect("an admin session");
    format!("flakeradar_session={secret}")
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one test covers creating, previewing, replacing and cancelling a link"
)]
async fn admin_creates_a_federated_user_and_manages_its_link() {
    let provider = MockProvider::start().await;
    let (db, clock, app) = site(Some(provider.issuer()), ORIGIN).await;
    let cookie = admin_cookie(&db, "root", clock.now()).await;
    let admin_headers = vec![
        ("cookie", cookie.as_str()),
        ("origin", ORIGIN),
        ("host", "localhost:8000"),
    ];

    // Absent password creates a federated User waiting for a link.
    let created = call(
        &app,
        Method::POST,
        "/api/admin/users",
        &admin_headers,
        Some(json!({"username": "fed", "access_level": "read", "all_repos": true, "repos": []})),
    )
    .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.text());
    let user = created.json();
    assert_eq!(user["login_method"], json!("federated"));
    assert_eq!(user["provider_groups"], Value::Null);
    assert_eq!(user["link_expires_at"], Value::Null);
    assert_eq!(user["last_provider_login_at"], Value::Null);
    let user_id = user["id"].as_i64().expect("an id");

    // An empty password string is still a refused local password.
    let empty = call(
        &app,
        Method::POST,
        "/api/admin/users",
        &admin_headers,
        Some(json!({"username": "empty", "password": "", "access_level": "read", "all_repos": true, "repos": []})),
    )
    .await;
    assert_eq!(empty.status, StatusCode::UNPROCESSABLE_ENTITY);

    // A link is returned once and previews without being spent.
    let link_uri = format!("/api/admin/users/{user_id}/link");
    let first = call(&app, Method::POST, &link_uri, &admin_headers, None).await;
    assert_eq!(first.status, StatusCode::OK, "{}", first.text());
    let first = first.json();
    let first_url = Url::parse(first["url"].as_str().expect("a URL")).expect("URL parses");
    assert_eq!(first_url.origin().ascii_serialization(), ORIGIN);
    assert_eq!(first_url.path(), "/login");
    assert!(first_url.query().is_none(), "{}", first_url);
    let first_secret = first_url
        .fragment()
        .and_then(|fragment| fragment.strip_prefix("link="))
        .map(str::to_owned)
        .expect("a link secret in the fragment");
    assert!(first["expires_at"].is_string());
    let preview = call(
        &app,
        Method::POST,
        "/api/auth/link",
        &post_headers(ORIGIN),
        Some(json!({"token": first_secret})),
    )
    .await;
    assert_eq!(preview.status, StatusCode::OK, "{}", preview.text());
    assert_eq!(preview.json()["username"], json!("fed"));

    // Replacing makes the old link unknown.
    let second = call(&app, Method::POST, &link_uri, &admin_headers, None).await;
    assert_eq!(second.status, StatusCode::OK, "{}", second.text());
    let second_url = Url::parse(second.json()["url"].as_str().expect("a URL")).expect("URL");
    assert!(second_url.query().is_none(), "{}", second_url);
    let second_secret = second_url
        .fragment()
        .and_then(|fragment| fragment.strip_prefix("link="))
        .map(str::to_owned)
        .expect("a link secret in the fragment");
    assert_ne!(first_secret, second_secret);
    let stale = call(
        &app,
        Method::POST,
        "/api/auth/link",
        &post_headers(ORIGIN),
        Some(json!({"token": first_secret})),
    )
    .await;
    assert_eq!(stale.status, StatusCode::NOT_FOUND);

    // The User list shows the active link expiry.
    let listed = call(&app, Method::GET, "/api/admin/users", &admin_headers, None).await;
    assert_eq!(listed.status, StatusCode::OK, "{}", listed.text());
    let listed = listed.json();
    let fed = listed["items"]
        .as_array()
        .expect("items")
        .iter()
        .find(|item| item["id"] == json!(user_id))
        .expect("the federated User");
    assert_eq!(fed["login_method"], json!("federated"));
    assert!(fed["link_expires_at"].is_string());

    // 2FA reset is refused for a federated User.
    let reset = call(
        &app,
        Method::POST,
        &format!("/api/admin/users/{user_id}/totp/reset"),
        &admin_headers,
        None,
    )
    .await;
    assert_eq!(reset.status, StatusCode::CONFLICT, "{}", reset.text());

    // Cancelling removes the link, and a second cancel answers 404.
    let cancelled = call(&app, Method::DELETE, &link_uri, &admin_headers, None).await;
    assert_eq!(cancelled.status, StatusCode::NO_CONTENT);
    let gone = call(
        &app,
        Method::POST,
        "/api/auth/link",
        &post_headers(ORIGIN),
        Some(json!({"token": second_secret})),
    )
    .await;
    assert_eq!(gone.status, StatusCode::NOT_FOUND);
    let again = call(&app, Method::DELETE, &link_uri, &admin_headers, None).await;
    assert_eq!(again.status, StatusCode::NOT_FOUND);

    let actions = db
        .connection()
        .query_one_raw(sea_orm::Statement::from_string(
            sea_orm::DbBackend::Postgres,
            "SELECT count(DISTINCT action) AS total FROM audit_events \
              WHERE action IN ('link.create', 'link.replace', 'link.cancel')"
                .to_owned(),
        ))
        .await
        .expect("audit read")
        .expect("one row");
    assert_eq!(
        actions.try_get::<i64>("", "total").expect("total"),
        3,
        "link create, replace and cancel are audited"
    );
}

async fn link_is_live(app: &Router, token: &str) -> bool {
    call(
        app,
        Method::POST,
        "/api/auth/link",
        &post_headers(ORIGIN),
        Some(json!({"token": token})),
    )
    .await
    .status
        == StatusCode::OK
}

async fn link_cancel_reasons(db: &TestDb, user_id: i64) -> Vec<String> {
    let mut reasons = Vec::new();
    let rows = db
        .connection()
        .query_all_raw(sea_orm::Statement::from_string(
            sea_orm::DbBackend::Postgres,
            format!(
                "SELECT detail ->> 'reason' AS reason FROM audit_events                   WHERE action = 'link.cancel' AND target = '{user_id}' ORDER BY id"
            ),
        ))
        .await
        .expect("audit read");
    for row in rows {
        reasons.push(
            row.try_get::<Option<String>>("", "reason")
                .expect("a reason")
                .unwrap_or_default(),
        );
    }
    reasons
}

#[tokio::test]
async fn admin_and_cli_password_resets_cancel_live_links_and_new_password_signs_in() {
    let provider = MockProvider::start().await;
    let (db, clock, app) = site(Some(provider.issuer()), ORIGIN).await;
    let cookie = admin_cookie(&db, "root", clock.now()).await;
    let admin_headers = vec![
        ("cookie", cookie.as_str()),
        ("origin", ORIGIN),
        ("host", "localhost:8000"),
    ];
    let user = local_user(&db, "victim", clock.now()).await;
    add_link(&db, user, "victim-link", clock.now()).await;
    let reply = call(
        &app,
        Method::POST,
        &format!("/api/admin/users/{user}/password"),
        &admin_headers,
        Some(json!({"new_password": "battery-staple-2!"})),
    )
    .await;
    assert_eq!(reply.status, StatusCode::NO_CONTENT, "{}", reply.text());
    assert!(!link_is_live(&app, "victim-link").await);
    assert_eq!(link_cancel_reasons(&db, user).await, ["password.reset"]);
    let login = call(
        &app,
        Method::POST,
        "/api/auth/login",
        &post_headers(ORIGIN),
        Some(json!({"username": "victim", "password": "battery-staple-2!"})),
    )
    .await;
    assert_eq!(login.status, StatusCode::OK, "{}", login.text());

    let cli_user = local_user(&db, "cli-victim", clock.now()).await;
    add_link(&db, cli_user, "cli-link", clock.now()).await;
    db_auth::set_password_hash(
        db.connection(),
        cli_user,
        "another-hash".to_owned(),
        false,
        &Caller::cli(),
        None,
        clock.now(),
    )
    .await
    .expect("the CLI reset");
    assert!(!link_is_live(&app, "cli-link").await);
    assert_eq!(link_cancel_reasons(&db, cli_user).await, ["password.reset"]);
}

#[tokio::test]
async fn own_password_change_disable_and_admin_mfa_reset_cancel_live_links() {
    let provider = MockProvider::start().await;
    let (db, clock, app) = site(Some(provider.issuer()), ORIGIN).await;
    let cookie = admin_cookie(&db, "root", clock.now()).await;
    let admin_headers = vec![
        ("cookie", cookie.as_str()),
        ("origin", ORIGIN),
        ("host", "localhost:8000"),
    ];

    let own = local_user(&db, "own", clock.now()).await;
    add_link(&db, own, "own-link", clock.now()).await;
    let login = call(
        &app,
        Method::POST,
        "/api/auth/login",
        &post_headers(ORIGIN),
        Some(json!({"username": "own", "password": PASSWORD})),
    )
    .await;
    assert_eq!(login.status, StatusCode::OK, "{}", login.text());
    let session = cookie_pair(
        &set_cookies(&login)
            .into_iter()
            .find(|value| value.starts_with("flakeradar_session="))
            .expect("the session cookie"),
    );
    let changed = call(
        &app,
        Method::POST,
        "/api/account/password",
        &[
            ("cookie", session.as_str()),
            ("origin", ORIGIN),
            ("host", "localhost:8000"),
        ],
        Some(json!({"current_password": PASSWORD, "new_password": "battery-staple-2!"})),
    )
    .await;
    assert_eq!(changed.status, StatusCode::NO_CONTENT, "{}", changed.text());
    assert!(!link_is_live(&app, "own-link").await);
    assert_eq!(link_cancel_reasons(&db, own).await, ["password.change"]);

    let disabled = local_user(&db, "disabled", clock.now()).await;
    add_link(&db, disabled, "disabled-link", clock.now()).await;
    let reply = call(
        &app,
        Method::POST,
        &format!("/api/admin/users/{disabled}/disable"),
        &admin_headers,
        None,
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    assert!(!link_is_live(&app, "disabled-link").await);
    assert_eq!(link_cancel_reasons(&db, disabled).await, ["user.disable"]);
    let created = call(
        &app,
        Method::POST,
        &format!("/api/admin/users/{disabled}/link"),
        &admin_headers,
        None,
    )
    .await;
    assert_eq!(created.status, StatusCode::OK, "{}", created.text());
    let created_url =
        Url::parse(created.json()["url"].as_str().expect("a URL")).expect("the URL parses");
    let hidden = created_url
        .fragment()
        .and_then(|fragment| fragment.strip_prefix("link="))
        .expect("a link secret")
        .to_owned();
    assert!(link_is_live(&app, &hidden).await);
    let reply = call(
        &app,
        Method::POST,
        &format!("/api/admin/users/{disabled}/enable"),
        &admin_headers,
        None,
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    assert!(!link_is_live(&app, "disabled-link").await);
    assert!(!link_is_live(&app, &hidden).await);
    assert_eq!(
        link_cancel_reasons(&db, disabled).await,
        ["user.disable", "user.enable"]
    );

    let cleared = local_user(&db, "cleared", clock.now()).await;
    add_link(&db, cleared, "cleared-link", clock.now()).await;
    let reply = call(
        &app,
        Method::POST,
        &format!("/api/admin/users/{cleared}/totp/reset"),
        &admin_headers,
        None,
    )
    .await;
    assert_eq!(reply.status, StatusCode::NO_CONTENT, "{}", reply.text());
    assert!(!link_is_live(&app, "cleared-link").await);
    assert_eq!(link_cancel_reasons(&db, cleared).await, ["totp.reset"]);
}

#[tokio::test]
async fn access_or_scope_changes_cancel_a_live_link_but_an_identical_patch_does_not() {
    let provider = MockProvider::start().await;
    let (db, clock, app) = site(Some(provider.issuer()), ORIGIN).await;
    let cookie = admin_cookie(&db, "root", clock.now()).await;
    let admin_headers = vec![
        ("cookie", cookie.as_str()),
        ("origin", ORIGIN),
        ("host", "localhost:8000"),
    ];
    let promoted = local_user(&db, "promoted", clock.now()).await;
    add_link(&db, promoted, "promoted-link", clock.now()).await;
    let reply = call(
        &app,
        Method::PATCH,
        &format!("/api/admin/users/{promoted}"),
        &admin_headers,
        Some(json!({"access_level": "write", "all_repos": true, "repos": []})),
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    assert!(!link_is_live(&app, "promoted-link").await);
    assert_eq!(link_cancel_reasons(&db, promoted).await, ["user.update"]);

    let demoted = local_user(&db, "demoted", clock.now()).await;
    let reply = call(
        &app,
        Method::PATCH,
        &format!("/api/admin/users/{demoted}"),
        &admin_headers,
        Some(json!({"access_level": "admin", "all_repos": true, "repos": []})),
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    add_link(&db, demoted, "demoted-link", clock.now()).await;
    let reply = call(
        &app,
        Method::PATCH,
        &format!("/api/admin/users/{demoted}"),
        &admin_headers,
        Some(json!({"access_level": "write", "all_repos": true, "repos": []})),
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    assert!(!link_is_live(&app, "demoted-link").await);
    assert_eq!(link_cancel_reasons(&db, demoted).await, ["user.update"]);

    let unchanged = local_user(&db, "unchanged", clock.now()).await;
    add_link(&db, unchanged, "unchanged-link", clock.now()).await;
    let reply = call(
        &app,
        Method::PATCH,
        &format!("/api/admin/users/{unchanged}"),
        &admin_headers,
        Some(json!({"access_level": "read", "all_repos": true, "repos": []})),
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    assert!(link_is_live(&app, "unchanged-link").await);
    assert_eq!(
        link_cancel_reasons(&db, unchanged).await,
        Vec::<String>::new()
    );
}

#[tokio::test]
async fn creating_a_link_is_refused_when_provider_login_is_off() {
    let (db, clock, app) = site(None, ORIGIN).await;
    let cookie = admin_cookie(&db, "root", clock.now()).await;
    let user = pending_user(&db, "fed", clock.now()).await;
    let reply = call(
        &app,
        Method::POST,
        &format!("/api/admin/users/{user}/link"),
        &[
            ("cookie", cookie.as_str()),
            ("origin", ORIGIN),
            ("host", "localhost:8000"),
        ],
        None,
    )
    .await;
    assert_eq!(reply.status, StatusCode::CONFLICT, "{}", reply.text());
}

#[tokio::test]
async fn a_federated_session_ends_at_the_provider_login_age_and_only_provider_login_opens_it() {
    let provider = MockProvider::start().await;
    let (db, clock, app) = site(Some(provider.issuer()), ORIGIN).await;
    let user = pending_user(&db, "ada", clock.now()).await;
    add_link(&db, user, "link-secret", clock.now()).await;
    let root = local_user(&db, "root", clock.now()).await;
    assert!(root > 0);

    // A federated User has no password, so password login opens no session.
    let password_attempt = call(
        &app,
        Method::POST,
        "/api/auth/login",
        &post_headers(ORIGIN),
        Some(json!({"username": "ada", "password": PASSWORD})),
    )
    .await;
    assert_eq!(password_attempt.status, StatusCode::UNAUTHORIZED);

    let root_login = call(
        &app,
        Method::POST,
        "/api/auth/login",
        &post_headers(ORIGIN),
        Some(json!({"username": "root", "password": PASSWORD})),
    )
    .await;
    assert_eq!(root_login.status, StatusCode::OK, "{}", root_login.text());
    let root_cookie = cookie_pair(
        &set_cookies(&root_login)
            .into_iter()
            .find(|value| value.starts_with("flakeradar_session="))
            .expect("the local session cookie"),
    );

    // The provider callback is the only way this User gets a session.
    let started = start(
        &app,
        &provider,
        ORIGIN,
        json!({"next": "/account", "link": "link-secret"}),
        None,
    )
    .await;
    let reply = callback(
        &app,
        Some(&provider),
        &started.state,
        Some(&started.code),
        Some(&started.binding),
        None,
    )
    .await;
    assert_eq!(reply.status, StatusCode::SEE_OTHER, "{}", reply.text());
    let federated_cookie = cookie_pair(
        &set_cookies(&reply)
            .into_iter()
            .find(|value| value.starts_with("flakeradar_session="))
            .expect("the federated session cookie"),
    );
    let state = call(
        &app,
        Method::GET,
        "/api/auth/state",
        &[("cookie", federated_cookie.as_str())],
        None,
    )
    .await
    .json();
    assert_eq!(state["user"]["username"], json!("ada"));
    assert_eq!(state["user"]["login_method"], json!("federated"));
    assert_eq!(
        state["provider"]["button_label"],
        json!("Sign in with your organization")
    );

    // After the provider-login age the federated session ends; the local one stays.
    clock.advance(Duration::hours(25));
    let expired = call(
        &app,
        Method::GET,
        "/api/auth/state",
        &[("cookie", federated_cookie.as_str())],
        None,
    )
    .await
    .json();
    assert_eq!(expired["user"], Value::Null);
    let local = call(
        &app,
        Method::GET,
        "/api/auth/state",
        &[("cookie", root_cookie.as_str())],
        None,
    )
    .await
    .json();
    assert_eq!(local["user"]["username"], json!("root"));
    assert_eq!(local["user"]["login_method"], json!("local"));
}

#[tokio::test]
async fn an_admin_sees_the_no_local_admin_banner_until_a_local_admin_exists() {
    let provider = MockProvider::start().await;
    let (db, clock, app) = site(Some(provider.issuer()), ORIGIN).await;
    let federated = db_auth::create_federated_user(
        db.connection(),
        &db_auth::NewFederatedUser {
            username: "fed-admin".to_owned(),
            access_level: AccessLevel::Admin,
            all_repos: true,
            repos: Vec::new(),
            created_by: "test".to_owned(),
        },
        &Caller::cli(),
        None,
        clock.now(),
    )
    .await
    .expect("a federated admin");
    let (_id, secret) =
        db_auth::create_session(db.connection(), federated.id, clock.now(), None, None)
            .await
            .expect("a session");
    let cookie = format!("flakeradar_session={secret}");
    let state = call(
        &app,
        Method::GET,
        "/api/auth/state",
        &[("cookie", cookie.as_str())],
        None,
    )
    .await
    .json();
    let warnings = state["warnings"].as_array().expect("admin warnings");
    assert!(
        warnings
            .iter()
            .any(|warning| warning["code"] == json!("no_local_admin")),
        "{warnings:?}"
    );

    let _local = admin_cookie(&db, "local-root", clock.now()).await;
    let state = call(
        &app,
        Method::GET,
        "/api/auth/state",
        &[("cookie", cookie.as_str())],
        None,
    )
    .await
    .json();
    let warnings = state["warnings"].as_array().expect("admin warnings");
    assert!(
        warnings
            .iter()
            .all(|warning| warning["code"] != json!("no_local_admin")),
        "{warnings:?}"
    );
}

#[tokio::test]
async fn a_callback_without_a_bound_browser_or_with_bad_cookies_answers_login_expired() {
    let provider = MockProvider::start().await;
    let (_db, _clock, app) = site(Some(provider.issuer()), ORIGIN).await;
    let reply = callback(&app, Some(&provider), "state", Some("code"), None, None).await;
    assert_eq!(reply.status, StatusCode::SEE_OTHER);
    assert_eq!(
        reply.header("location").as_deref(),
        Some("/login?provider_error=login_expired")
    );

    let malformed = call(
        &app,
        Method::GET,
        "/api/auth/oidc/callback?code=code&state=state",
        &[("host", "localhost:8000"), ("cookie", "foo; =bar; other=x")],
        None,
    )
    .await;
    assert_eq!(
        malformed.header("location").as_deref(),
        Some("/login?provider_error=login_expired")
    );

    let mut request = Request::builder()
        .method(Method::GET)
        .uri("/api/auth/oidc/callback?code=code&state=state")
        .header("host", "localhost:8000")
        .body(Body::empty())
        .expect("the request builds");
    request.headers_mut().insert(
        "cookie",
        HeaderValue::from_bytes(b"flakeradar_oidc=\xff").expect("an opaque cookie"),
    );
    let reply = send(&app, request).await;
    assert_eq!(
        reply.header("location").as_deref(),
        Some("/login?provider_error=login_expired")
    );

    let missing = call(
        &app,
        Method::GET,
        "/api/auth/oidc/callback",
        &[("host", "localhost:8000")],
        None,
    )
    .await;
    assert_eq!(
        missing.header("location").as_deref(),
        Some("/login?provider_error=invalid_request")
    );
}

#[tokio::test]
async fn a_provider_start_failure_answers_502() {
    let provider = MockProvider::start().await;
    provider.update(|config| {
        config.redirect_discovery = true;
    });
    let (_db, _clock, app) = site(Some(provider.issuer()), ORIGIN).await;
    let reply = call(
        &app,
        Method::POST,
        "/api/auth/oidc/start",
        &post_headers(ORIGIN),
        Some(json!({"next": "/"})),
    )
    .await;
    assert_eq!(reply.status, StatusCode::BAD_GATEWAY, "{}", reply.text());
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one test covers four callback refusal redirects"
)]
async fn callback_refusals_for_expired_used_identity_in_use_and_last_local_admin_redirect() {
    let provider = MockProvider::start().await;

    let (db, clock, app) = site(Some(provider.issuer()), ORIGIN).await;
    let user = pending_user(&db, "ada", clock.now()).await;
    add_link(&db, user, "link-expired", clock.now()).await;
    let started = start(
        &app,
        &provider,
        ORIGIN,
        json!({"link": "link-expired"}),
        None,
    )
    .await;
    db.connection()
        .execute_unprepared("UPDATE user_login_links SET expires_at = '2020-01-01T00:00:00Z'")
        .await
        .expect("the link expires");
    let reply = callback(
        &app,
        Some(&provider),
        &started.state,
        Some(&started.code),
        Some(&started.binding),
        None,
    )
    .await;
    assert_eq!(
        reply.header("location").as_deref(),
        Some("/login?provider_error=link_expired")
    );

    let (db, clock, app) = site(Some(provider.issuer()), ORIGIN).await;
    let user = pending_user(&db, "ada", clock.now()).await;
    add_link(&db, user, "link-used", clock.now()).await;
    let started = start(&app, &provider, ORIGIN, json!({"link": "link-used"}), None).await;
    db.connection()
        .execute_unprepared("UPDATE user_login_links SET used_at = now()")
        .await
        .expect("the link is spent");
    let reply = callback(
        &app,
        Some(&provider),
        &started.state,
        Some(&started.code),
        Some(&started.binding),
        None,
    )
    .await;
    assert_eq!(
        reply.header("location").as_deref(),
        Some("/login?provider_error=link_used")
    );

    let (db, clock, app) = site(Some(provider.issuer()), ORIGIN).await;
    let first = pending_user(&db, "first", clock.now()).await;
    let second = pending_user(&db, "second", clock.now()).await;
    add_link(&db, first, "link-first", clock.now()).await;
    add_link(&db, second, "link-second", clock.now()).await;
    let started = start(&app, &provider, ORIGIN, json!({"link": "link-first"}), None).await;
    let reply = callback(
        &app,
        Some(&provider),
        &started.state,
        Some(&started.code),
        Some(&started.binding),
        None,
    )
    .await;
    assert_eq!(reply.status, StatusCode::SEE_OTHER);
    let started = start(
        &app,
        &provider,
        ORIGIN,
        json!({"link": "link-second"}),
        None,
    )
    .await;
    let reply = callback(
        &app,
        Some(&provider),
        &started.state,
        Some(&started.code),
        Some(&started.binding),
        None,
    )
    .await;
    assert_eq!(
        reply.header("location").as_deref(),
        Some("/login?provider_error=identity_in_use")
    );

    let (db, clock, app) = site(Some(provider.issuer()), ORIGIN).await;
    let admin = db_auth::create_user(
        db.connection(),
        &db_auth::NewUser {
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
        clock.now(),
    )
    .await
    .expect("a local admin")
    .id;
    add_link(&db, admin, "link-admin", clock.now()).await;
    let started = start(&app, &provider, ORIGIN, json!({"link": "link-admin"}), None).await;
    let reply = callback(
        &app,
        Some(&provider),
        &started.state,
        Some(&started.code),
        Some(&started.binding),
        None,
    )
    .await;
    assert_eq!(
        reply.header("location").as_deref(),
        Some("/login?provider_error=last_local_admin")
    );
}

#[tokio::test]
async fn an_invalid_provider_client_setting_fails_state_build_with_a_named_error() {
    let db = TestDb::new().await.expect("a test database");
    let mut configured = settings(&[]);
    configured.public_url = flakeradar::settings::PublicUrl::parse("https://flake.example.com");
    configured.oidc = Some(flakeradar::settings::OidcSettings {
        issuer: "http://id.example.com".to_owned(),
        client_id: "client".to_owned(),
        client_secret: flakeradar::settings::Secret::new("secret"),
        button_label: "Sign in".to_owned(),
        scopes: Vec::new(),
        username_claim: "preferred_username".to_owned(),
        groups_claim: "groups".to_owned(),
        login_max_age_hours: 24,
    });
    let error = AppState::new(db.connection().clone(), Arc::new(configured))
        .expect_err("an invalid provider client is refused");
    assert!(
        error
            .to_string()
            .contains("identity provider client cannot be built"),
        "{error}"
    );
}

async fn add_group_rule(db: &TestDb, group: &str, level: &str, all_repos: bool, repos: &[&str]) {
    let row = db
        .connection()
        .query_one_raw(sea_orm::Statement::from_string(
            sea_orm::DbBackend::Postgres,
            format!(
                "INSERT INTO group_mappings \
                 (group_name, access_level, all_repos, created_at, updated_at) \
                 VALUES ('{group}', '{level}', {all_repos}, now(), now()) RETURNING id"
            ),
        ))
        .await
        .expect("the rule inserts")
        .expect("one id");
    let id: i64 = row.try_get("", "id").expect("id");
    for repo in repos {
        db.connection()
            .execute_unprepared(&format!(
                "INSERT INTO group_mapping_repos (mapping_id, repo_name) \
                 VALUES ({id}, '{repo}')"
            ))
            .await
            .expect("a rule Repo");
    }
}

async fn audit_count(db: &TestDb, action: &str, outcome: &str, reason: Option<&str>) -> i64 {
    let reason_clause =
        reason.map_or_default(|reason| format!(" AND detail ->> 'reason' = '{reason}'"));
    let row = db
        .connection()
        .query_one_raw(sea_orm::Statement::from_string(
            sea_orm::DbBackend::Postgres,
            format!(
                "SELECT count(*)::bigint AS value FROM audit_events \
                  WHERE action = '{action}' AND outcome = '{outcome}'{reason_clause}"
            ),
        ))
        .await
        .expect("audit read")
        .expect("one row");
    row.try_get("", "value").expect("count")
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one test walks the first login and each Group mapping refusal over HTTP"
)]
async fn provider_refusals_from_the_group_mapping_redirect_with_their_codes() {
    let provider = MockProvider::start().await;
    let (db, clock, app) = site(Some(provider.issuer()), ORIGIN).await;
    add_group_rule(&db, "team-a", "write", false, &["acme/x"]).await;
    let _ = clock;

    let started = start(&app, &provider, ORIGIN, json!({"next": "/account"}), None).await;
    let signed = callback(
        &app,
        Some(&provider),
        &started.state,
        Some(&started.code),
        Some(&started.binding),
        None,
    )
    .await;
    assert_eq!(signed.header("location").as_deref(), Some("/account"));
    assert!(
        set_cookies(&signed)
            .iter()
            .any(|value| value.starts_with("flakeradar_session="))
    );
    let user_row = db
        .connection()
        .query_one_raw(sea_orm::Statement::from_string(
            sea_orm::DbBackend::Postgres,
            "SELECT id, access_level, all_repos, created_by_name \
               FROM users WHERE username_key = 'alice'"
                .to_owned(),
        ))
        .await
        .expect("the User is readable")
        .expect("the first login created the User");
    let user_id: i64 = user_row.try_get("", "id").expect("id");
    assert_eq!(
        user_row
            .try_get::<String>("", "access_level")
            .expect("level"),
        "write"
    );
    assert!(
        !user_row
            .try_get::<bool>("", "all_repos")
            .expect("all_repos")
    );
    assert_eq!(
        user_row
            .try_get::<String>("", "created_by_name")
            .expect("created by"),
        "identity provider"
    );
    let repo_count: i64 = db
        .connection()
        .query_one_raw(sea_orm::Statement::from_string(
            sea_orm::DbBackend::Postgres,
            format!("SELECT count(*)::bigint AS value FROM user_repos WHERE user_id = {user_id}"),
        ))
        .await
        .expect("repos read")
        .expect("one row")
        .try_get("", "value")
        .expect("count");
    assert_eq!(repo_count, 1);
    assert_eq!(audit_count(&db, "user.create", "ok", None).await, 1);
    assert_eq!(
        audit_count(&db, "login", "ok", Some("provider")).await,
        0,
        "the login detail holds method, not reason"
    );

    // Rules exist, the provider sends no groups -> unknown_groups.
    provider.update(|config| {
        config.groups = None;
        config.groups_in_id_token = false;
        config.userinfo_groups = None;
    });
    let started = start(&app, &provider, ORIGIN, json!({"next": "/account"}), None).await;
    let refused = callback(
        &app,
        Some(&provider),
        &started.state,
        Some(&started.code),
        Some(&started.binding),
        None,
    )
    .await;
    assert_eq!(
        refused.header("location").as_deref(),
        Some("/login?provider_error=unknown_groups")
    );
    assert_eq!(
        audit_count(&db, "login", "failed", Some("unknown_groups")).await,
        1
    );

    // Known groups, no rule matches -> no_group_match.
    provider.update(|config| {
        config.sub = "subject-2".to_owned();
        config.groups = Some(vec!["other".to_owned()]);
        config.groups_in_id_token = true;
        config.username = Some("bob".to_owned());
    });
    let started = start(&app, &provider, ORIGIN, json!({"next": "/account"}), None).await;
    let refused = callback(
        &app,
        Some(&provider),
        &started.state,
        Some(&started.code),
        Some(&started.binding),
        None,
    )
    .await;
    assert_eq!(
        refused.header("location").as_deref(),
        Some("/login?provider_error=no_group_match")
    );
    assert_eq!(
        audit_count(&db, "login", "denied", Some("no_group_match")).await,
        1
    );
    let bob = db
        .connection()
        .query_one_raw(sea_orm::Statement::from_string(
            sea_orm::DbBackend::Postgres,
            "SELECT count(*)::bigint AS value FROM users WHERE username_key = 'bob'".to_owned(),
        ))
        .await
        .expect("read")
        .expect("row")
        .try_get::<i64>("", "value")
        .expect("count");
    assert_eq!(bob, 0, "a no-match login creates no User");

    // Known groups match, but the provider sends no usable username.
    provider.update(|config| {
        config.sub = "subject-3".to_owned();
        config.groups = Some(vec!["team-a".to_owned()]);
        config.username = None;
        config.username_in_id_token = false;
        config.userinfo_username = None;
        config.userinfo_groups = None;
    });
    let started = start(&app, &provider, ORIGIN, json!({"next": "/account"}), None).await;
    let refused = callback(
        &app,
        Some(&provider),
        &started.state,
        Some(&started.code),
        Some(&started.binding),
        None,
    )
    .await;
    assert_eq!(
        refused.header("location").as_deref(),
        Some("/login?provider_error=username_missing")
    );
    assert_eq!(
        audit_count(&db, "login", "failed", Some("username_missing")).await,
        1
    );
}

#[tokio::test]
async fn a_busy_mapping_lock_redirects_with_provider_busy_and_spends_the_state() {
    let provider = MockProvider::start().await;
    let (db, _clock, app) = site(Some(provider.issuer()), ORIGIN).await;
    let started = start(&app, &provider, ORIGIN, json!({"next": "/account"}), None).await;
    let holder = db.connection().begin().await.expect("a transaction");
    holder
        .execute_unprepared("SELECT pg_advisory_xact_lock(726300004)")
        .await
        .expect("a save holds the exclusive mapping lock");

    let refused = callback(
        &app,
        Some(&provider),
        &started.state,
        Some(&started.code),
        Some(&started.binding),
        None,
    )
    .await;
    holder.rollback().await.expect("the save releases the lock");
    assert_eq!(refused.status, StatusCode::SEE_OTHER);
    assert_eq!(
        refused.header("location").as_deref(),
        Some("/login?provider_error=provider_busy")
    );
    assert!(
        !set_cookies(&refused)
            .iter()
            .any(|value| value.starts_with("flakeradar_session=")),
        "no session cookie"
    );
    assert_eq!(audit_count(&db, "login", "ok", None).await, 0);
    assert_eq!(audit_count(&db, "login", "failed", None).await, 0);
    assert_eq!(audit_count(&db, "login", "denied", None).await, 0);
    let sessions: i64 = db
        .connection()
        .query_one_raw(sea_orm::Statement::from_string(
            sea_orm::DbBackend::Postgres,
            "SELECT count(*)::bigint AS value FROM sessions".to_owned(),
        ))
        .await
        .expect("count")
        .expect("row")
        .try_get("", "value")
        .expect("a value");
    assert_eq!(sessions, 0);

    let again = callback(
        &app,
        Some(&provider),
        &started.state,
        Some(&started.code),
        Some(&started.binding),
        None,
    )
    .await;
    assert_eq!(
        again.header("location").as_deref(),
        Some("/login?provider_error=login_expired")
    );
    assert_eq!(
        audit_count(&db, "login", "failed", Some("login_expired")).await,
        1
    );
}
