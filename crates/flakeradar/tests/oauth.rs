//! MCP sign-in over HTTP: the whole flow for both kinds of client, and each
//! attack on it.

// Rust guideline compliant 2026-07-21

#![expect(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    reason = "a test fails loudly when a fixture or an answer is not what it should be"
)]

use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Method, Request, StatusCode};
use chrono::{DateTime, Duration, FixedOffset};
use flakeradar::BoxFuture;
use flakeradar::app::{AppState, build_app};
use flakeradar::oauth::metadata::{
    FETCHES, Fetched, MetadataClient, MetadataError, Resolve, Transport,
};
use flakeradar_core::auth::{AccessLevel, Caller};
use flakeradar_db::auth::{self as db_auth, NewUser};
use flakeradar_db::clock::Clock;
use flakeradar_test_support::{
    CapturedLog, MCP_CHALLENGE, MCP_PASSWORD, MCP_PUBLIC_URL, MCP_REDIRECT_URI, MCP_VERIFIER,
    Reply, TestDb, ensure_test_default_tracker, make_project, make_test_case, mcp_call, send,
    settings, wait_until,
};
use reqwest::Url;
use sea_orm::{ConnectionTrait as _, TransactionTrait as _};
use serde_json::{Value, json};

const CIMD_ID: &str = "https://client.example/oauth/client.json";
const CIMD_REDIRECT: &str = "cursor://anysphere.cursor-mcp/oauth/callback";
const RESOURCE: &str = "http://localhost:8000/mcp/";
const FORM: &str = "application/x-www-form-urlencoded";

/// A clock a test moves.
#[derive(Debug, Clone)]
struct StepClock(Arc<Mutex<DateTime<FixedOffset>>>);

impl StepClock {
    fn new() -> Self {
        let at = DateTime::parse_from_rfc3339("2026-07-21T12:00:00+00:00").expect("an instant");
        Self(Arc::new(Mutex::new(at)))
    }

    fn advance(&self, by: Duration) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) += by;
    }
}

impl Clock for StepClock {
    fn now(&self) -> DateTime<FixedOffset> {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// A resolver that answers one public address.
#[derive(Debug)]
struct PublicHost;

impl Resolve for PublicHost {
    fn resolve<'a>(&'a self, _host: &'a str, _port: u16) -> BoxFuture<'a, io::Result<Vec<IpAddr>>> {
        Box::pin(async { Ok(vec![IpAddr::from([93, 184, 216, 34])]) })
    }
}

/// A resolver that never answers for `slow*` hosts and answers `93.184.216.34`
/// for every other host.
#[derive(Debug)]
struct HangingResolver {
    started: Arc<AtomicUsize>,
    wake: Arc<tokio::sync::Notify>,
}

impl Resolve for HangingResolver {
    fn resolve<'a>(&'a self, host: &'a str, _port: u16) -> BoxFuture<'a, io::Result<Vec<IpAddr>>> {
        if host.starts_with("slow") {
            let started = Arc::clone(&self.started);
            let wake = Arc::clone(&self.wake);
            Box::pin(async move {
                let _ = started.fetch_add(1, Ordering::SeqCst);
                wake.notify_one();
                std::future::pending().await
            })
        } else {
            Box::pin(async { Ok(vec![IpAddr::from([93, 184, 216, 34])]) })
        }
    }
}

/// A transport that answers one document and counts the fetches.
#[derive(Debug, Default)]
struct Document(Arc<AtomicUsize>);

impl Transport for Document {
    fn get<'a>(
        &'a self,
        url: &'a Url,
        _address: SocketAddr,
    ) -> BoxFuture<'a, Result<Fetched, MetadataError>> {
        let _ = self.0.fetch_add(1, Ordering::SeqCst);
        let body = json!({
            "client_id": url.as_str(),
            "client_name": "Cursor",
            "client_uri": "https://client.example",
            "redirect_uris": [CIMD_REDIRECT, MCP_REDIRECT_URI],
            "token_endpoint_auth_method": "none",
        });
        Box::pin(async move {
            Ok(Fetched {
                status: 200,
                cache_control: None,
                body: body.to_string().into_bytes(),
            })
        })
    }
}

/// One instance over one database.
struct Site {
    db: TestDb,
    clock: StepClock,
    app: Router,
    fetches: Arc<AtomicUsize>,
}

fn app_with_resolver(
    db: &TestDb,
    clock: &StepClock,
    pairs: &[(&str, &str)],
    resolver: Arc<dyn Resolve>,
) -> (Router, Arc<AtomicUsize>) {
    let document = Document::default();
    let fetches = Arc::clone(&document.0);
    let state = AppState::new(db.connection().clone(), Arc::new(settings(pairs)))
        .expect("the app state builds")
        .with_clock(Arc::new(clock.clone()))
        .with_metadata_client(MetadataClient::new(resolver, Arc::new(document)));
    (build_app(state), fetches)
}

fn app_over(db: &TestDb, clock: &StepClock, pairs: &[(&str, &str)]) -> (Router, Arc<AtomicUsize>) {
    app_with_resolver(db, clock, pairs, Arc::new(PublicHost))
}

async fn site_with(pairs: &[(&str, &str)]) -> Site {
    let db = TestDb::new().await.expect("a test database");
    ensure_test_default_tracker(db.connection())
        .await
        .expect("the default Tracker exists");
    let clock = StepClock::new();
    let (app, fetches) = app_over(&db, &clock, pairs);
    Site {
        db,
        clock,
        app,
        fetches,
    }
}

async fn site_with_resolver(pairs: &[(&str, &str)], resolver: Arc<dyn Resolve>) -> Site {
    let db = TestDb::new().await.expect("a test database");
    ensure_test_default_tracker(db.connection())
        .await
        .expect("the default Tracker exists");
    let clock = StepClock::new();
    let (app, fetches) = app_with_resolver(&db, &clock, pairs, resolver);
    Site {
        db,
        clock,
        app,
        fetches,
    }
}

async fn site() -> Site {
    site_with(&[("FLAKERADAR_PUBLIC_URL", MCP_PUBLIC_URL)]).await
}

/// The text field `name` of a JSON answer.
fn field(reply: &Reply, name: &str) -> String {
    reply
        .json()
        .get(name)
        .and_then(Value::as_str)
        .unwrap_or_else(|| panic!("no {name} in {}: {}", reply.status, reply.text()))
        .to_owned()
}

/// A query parameter of a redirect.
fn parameter(uri: &str, name: &str) -> Option<String> {
    let (_, query) = uri.split_once('?')?;
    form_urlencoded::parse(query.as_bytes())
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.into_owned())
}

/// An authorization query with `changes` applied; an empty value removes one.
fn query(client_id: &str, redirect: &str, changes: &[(&str, &str)]) -> String {
    let mut pairs = vec![
        ("response_type", "code"),
        ("client_id", client_id),
        ("redirect_uri", redirect),
        ("code_challenge", MCP_CHALLENGE),
        ("code_challenge_method", "S256"),
        ("state", "xyz 1&2"),
        ("scope", "mcp:read mcp:write"),
        ("resource", RESOURCE),
    ];
    for &(name, value) in changes {
        pairs.retain(|(key, _)| *key != name);
        if !value.is_empty() {
            pairs.push((name, value));
        }
    }
    let mut encoded = form_urlencoded::Serializer::new(String::new());
    let _ = encoded.extend_pairs(pairs);
    format!("/api/oauth/authorize?{}", encoded.finish())
}

fn form(pairs: &[(&str, &str)]) -> String {
    let mut encoded = form_urlencoded::Serializer::new(String::new());
    let _ = encoded.extend_pairs(pairs);
    encoded.finish()
}

/// The tokens one authorization ended with.
#[derive(Debug, Clone)]
struct Tokens {
    access: String,
    refresh: String,
    client_id: String,
}

fn tokens(reply: &Reply, client_id: &str) -> Tokens {
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    Tokens {
        access: field(reply, "access_token"),
        refresh: field(reply, "refresh_token"),
        client_id: client_id.to_owned(),
    }
}

impl Site {
    async fn request(
        &self,
        method: Method,
        uri: &str,
        headers: &[(&str, &str)],
        body: impl Into<Body>,
    ) -> Reply {
        let mut builder = Request::builder().method(method).uri(uri);
        for (name, value) in headers {
            builder = builder.header(*name, *value);
        }
        send(
            &self.app,
            builder.body(body.into()).expect("the request builds"),
        )
        .await
    }

    async fn get(&self, uri: &str, cookie: &str) -> Reply {
        self.request(Method::GET, uri, &[("cookie", cookie)], Body::empty())
            .await
    }

    /// A JSON write as the web UI sends it.
    async fn write(&self, method: Method, uri: &str, cookie: &str, body: Value) -> Reply {
        let headers = [
            ("cookie", cookie),
            ("origin", MCP_PUBLIC_URL),
            ("content-type", "application/json"),
        ];
        self.request(method, uri, &headers, body.to_string()).await
    }

    async fn form(&self, uri: &str, pairs: &[(&str, &str)]) -> Reply {
        self.request(Method::POST, uri, &[("content-type", FORM)], form(pairs))
            .await
    }

    /// Creates a User and answers their id and session cookie.
    async fn user(&self, name: &str, access: AccessLevel, repos: &[&str]) -> (i64, String) {
        let new = NewUser {
            username: name.to_owned(),
            password: MCP_PASSWORD.to_owned(),
            access_level: access,
            all_repos: repos.is_empty(),
            repos: repos.iter().map(|repo| (*repo).to_owned()).collect(),
            must_change_password: false,
            created_by: "test".to_owned(),
        };
        let user = db_auth::create_user(
            self.db.connection(),
            &new,
            &Caller::cli(),
            None,
            self.clock.now(),
        )
        .await
        .expect("the User is created");
        (user.id, self.login(name).await)
    }

    async fn login(&self, name: &str) -> String {
        self.login_with(name, MCP_PASSWORD).await
    }

    async fn login_with(&self, name: &str, password: &str) -> String {
        let body = json!({"username": name, "password": password}).to_string();
        let headers = [("content-type", "application/json")];
        let reply = self
            .request(Method::POST, "/api/auth/login", &headers, body)
            .await;
        reply
            .header("set-cookie")
            .and_then(|value| value.split(';').next().map(str::to_owned))
            .unwrap_or_else(|| panic!("no session: {}", reply.text()))
    }

    async fn register(&self, body: Value) -> Reply {
        let headers = [("content-type", "application/json")];
        self.request(Method::POST, "/oauth/register", &headers, body.to_string())
            .await
    }

    async fn register_from_with(
        &self,
        address: &str,
        content_type: Option<&str>,
        origin: Option<&str>,
    ) -> Reply {
        let mut builder = Request::builder()
            .method(Method::POST)
            .uri("/oauth/register")
            .header("x-forwarded-for", address);
        if let Some(content_type) = content_type {
            builder = builder.header("content-type", content_type);
        }
        if let Some(origin) = origin {
            builder = builder.header("origin", origin);
        }
        let mut request = builder
            .body(Body::from(
                json!({"redirect_uris": [MCP_REDIRECT_URI]}).to_string(),
            ))
            .expect("the request builds");
        let proxy = SocketAddr::from(([127, 0, 0, 1], 1));
        let _ = request.extensions_mut().insert(ConnectInfo(proxy));
        send(&self.app, request).await
    }

    async fn client(&self) -> String {
        let reply = self
            .register(json!({"client_name": "Claude Code", "redirect_uris": [MCP_REDIRECT_URI]}))
            .await;
        assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.text());
        field(&reply, "client_id")
    }

    async fn decide(&self, cookie: &str, request_id: &str, decision: &str, ro: bool) -> Reply {
        let body = json!({"request_id": request_id, "decision": decision, "read_only": ro});
        self.write(Method::POST, "/api/oauth/authorize", cookie, body)
            .await
    }

    /// Approves a new request and answers the redirect.
    async fn approve(&self, cookie: &str, client_id: &str, redirect: &str, ro: bool) -> String {
        let shown = self.get(&query(client_id, redirect, &[]), cookie).await;
        let reply = self
            .decide(cookie, &field(&shown, "request_id"), "approve", ro)
            .await;
        field(&reply, "redirect_to")
    }

    async fn code(&self, cookie: &str, client_id: &str) -> String {
        let redirect = self
            .approve(cookie, client_id, MCP_REDIRECT_URI, false)
            .await;
        parameter(&redirect, "code").expect("a code")
    }

    async fn exchange(&self, client_id: &str, code: &str, changes: &[(&str, &str)]) -> Reply {
        let mut pairs = vec![
            ("grant_type", "authorization_code"),
            ("client_id", client_id),
            ("code", code),
            ("redirect_uri", MCP_REDIRECT_URI),
            ("code_verifier", MCP_VERIFIER),
            ("resource", RESOURCE),
        ];
        for &(name, value) in changes {
            pairs.retain(|(key, _)| *key != name);
            pairs.push((name, value));
        }
        self.form("/oauth/token", &pairs).await
    }

    async fn refresh(&self, held: &Tokens, extra: &[(&str, &str)]) -> Reply {
        let mut pairs = vec![
            ("grant_type", "refresh_token"),
            ("client_id", held.client_id.as_str()),
            ("refresh_token", held.refresh.as_str()),
        ];
        pairs.extend_from_slice(extra);
        self.form("/oauth/token", &pairs).await
    }

    /// Registers a client and signs it in for the User behind `cookie`.
    async fn connected(&self, cookie: &str) -> Tokens {
        let client_id = self.client().await;
        let code = self.code(cookie, &client_id).await;
        tokens(&self.exchange(&client_id, &code, &[]).await, &client_id)
    }

    /// Whether `/mcp/` accepts the access token.
    async fn mcp_status(&self, access: &str) -> StatusCode {
        mcp_call(&self.app, access, "tools/list", None, json!({}))
            .await
            .status
    }

    async fn tool(&self, access: &str, name: &str, arguments: Value) -> String {
        let params = json!({"name": name, "arguments": arguments});
        let reply = mcp_call(&self.app, access, "tools/call", Some(name), params).await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
        reply.text()
    }

    async fn connected_clients(&self, cookie: &str) -> Vec<Value> {
        let reply = self.get("/api/account/mcp-clients", cookie).await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
        reply.json()["items"].as_array().expect("items").clone()
    }

    async fn count(&self, from: &str) -> i64 {
        let row = self
            .db
            .connection()
            .query_one_raw(sea_orm::Statement::from_string(
                sea_orm::DbBackend::Postgres,
                format!("SELECT count(*) AS total FROM {from}"),
            ))
            .await
            .expect("the count runs")
            .expect("one row");
        row.try_get("", "total").expect("a total")
    }

    async fn run(&self, sql: &str) {
        let _ = self
            .db
            .connection()
            .execute_unprepared(sql)
            .await
            .expect("the statement runs");
    }

    async fn prune(&self) {
        let settings = settings(&[]);
        let _ = flakeradar_db::retention::prune(
            self.db.connection(),
            self.clock.now(),
            &settings.retention(),
            &settings.processing(Arc::new(self.clock.clone())),
        )
        .await
        .expect("maintenance runs");
    }

    async fn test_case(&self, repo: &str) -> i64 {
        let project = make_project().repo(repo).create(&self.db).await;
        make_test_case(&project).create(&self.db).await.id.into()
    }
}

fn assert_refused(reply: &Reply, error: &str) {
    assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{}", reply.text());
    assert_eq!(field(reply, "error"), error, "{}", reply.text());
    assert_eq!(
        reply.header("cache-control").as_deref(),
        Some("no-store"),
        "a refusal is not cached"
    );
}

#[tokio::test]
async fn the_discovery_documents_name_every_endpoint() {
    let site = site().await;
    for path in [
        "/.well-known/oauth-protected-resource",
        "/.well-known/oauth-protected-resource/mcp",
    ] {
        let resource = site.get(path, "").await.json();
        assert_eq!(resource["resource"], RESOURCE);
        assert_eq!(resource["authorization_servers"], json!([MCP_PUBLIC_URL]));
    }
    let server = site
        .get("/.well-known/oauth-authorization-server", "")
        .await
        .json();
    assert_eq!(server["issuer"], MCP_PUBLIC_URL);
    for (name, path) in [
        ("authorization_endpoint", "/oauth/authorize"),
        ("token_endpoint", "/oauth/token"),
        ("registration_endpoint", "/oauth/register"),
        ("revocation_endpoint", "/oauth/revoke"),
    ] {
        assert_eq!(server[name], format!("{MCP_PUBLIC_URL}{path}"));
    }
    assert_eq!(server["code_challenge_methods_supported"], json!(["S256"]));
    assert_eq!(server["client_id_metadata_document_supported"], true);
    assert_eq!(
        server["authorization_response_iss_parameter_supported"],
        true
    );
}

#[tokio::test]
async fn without_a_usable_public_url_every_sign_in_endpoint_is_404() {
    for url in [
        "",
        "http://flake.example.com",
        "https://flake.example.com/radar",
        "https://flake.example.com/?a=1",
        "https://flake.example.com/#a",
        "https://ada@flake.example.com",
    ] {
        let site = site_with(&[("FLAKERADAR_PUBLIC_URL", url)]).await;
        let (_, cookie) = site.user("ada", AccessLevel::Write, &[]).await;
        let origin = if url.is_empty() {
            "http://localhost:5173".to_owned()
        } else {
            Url::parse(url).map_or_default(|parsed| parsed.origin().ascii_serialization())
        };
        for (method, path) in [
            (Method::GET, "/.well-known/oauth-protected-resource"),
            (Method::GET, "/.well-known/oauth-protected-resource/mcp"),
            (Method::GET, "/.well-known/oauth-authorization-server"),
            (Method::POST, "/oauth/register"),
            (Method::POST, "/oauth/token"),
            (Method::POST, "/oauth/revoke"),
        ] {
            let reply = site.request(method.clone(), path, &[], Body::empty()).await;
            assert_eq!(reply.status, StatusCode::NOT_FOUND, "{url} {method} {path}");
        }
        // The approval and connected-client routes are closed by default, so an
        // anonymous request is 401; a signed-in User reaches the handler's 404.
        for (method, path) in [
            (Method::GET, "/api/oauth/authorize"),
            (Method::POST, "/api/oauth/authorize"),
            (Method::GET, "/api/account/mcp-clients"),
            (Method::DELETE, "/api/account/mcp-clients/1"),
        ] {
            let reply = site.request(method.clone(), path, &[], Body::empty()).await;
            assert_eq!(
                reply.status,
                StatusCode::UNAUTHORIZED,
                "{url} {method} {path}"
            );
            let headers = [
                ("cookie", cookie.as_str()),
                ("origin", origin.as_str()),
                ("host", "localhost:5173"),
            ];
            let reply = site
                .request(method.clone(), path, &headers, Body::empty())
                .await;
            assert_eq!(reply.status, StatusCode::NOT_FOUND, "{url} {method} {path}");
        }
        let reply = site
            .request(Method::POST, "/mcp/", &[], Body::from("{}"))
            .await;
        assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
        assert_eq!(reply.header("www-authenticate").as_deref(), Some("Bearer"));
    }
}

#[tokio::test]
async fn a_registered_client_signs_in_calls_renews_and_revokes() {
    let site = site().await;
    let test_id = site.test_case("acme/app").await;
    let (_, cookie) = site.user("ada", AccessLevel::Write, &[]).await;

    let registered = site
        .register(json!({"client_name": "Claude Code", "redirect_uris": [MCP_REDIRECT_URI]}))
        .await;
    assert_eq!(registered.status, StatusCode::CREATED);
    assert_eq!(
        registered.header("cache-control").as_deref(),
        Some("no-store")
    );
    assert_eq!(registered.json()["token_endpoint_auth_method"], "none");
    let client_id = field(&registered, "client_id");

    let shown = site
        .get(&query(&client_id, MCP_REDIRECT_URI, &[]), &cookie)
        .await;
    assert_eq!(shown.status, StatusCode::OK, "{}", shown.text());
    let shown_json = shown.json();
    assert_eq!(shown_json["client"]["name"], "Claude Code");
    assert_eq!(shown_json["client"]["redirect_host"], "127.0.0.1");
    assert_eq!(shown_json["client"]["verified_by_metadata"], false);
    assert_eq!(shown_json["requested"], "write");
    assert_eq!(shown_json["can_write"], true);

    let request_id = field(&shown, "request_id");
    let decided = site.decide(&cookie, &request_id, "approve", false).await;
    assert_eq!(decided.header("cache-control").as_deref(), Some("no-store"));
    let redirect = field(&decided, "redirect_to");
    assert!(redirect.starts_with(MCP_REDIRECT_URI), "{redirect}");
    assert_eq!(parameter(&redirect, "iss").as_deref(), Some(MCP_PUBLIC_URL));
    assert_eq!(parameter(&redirect, "state").as_deref(), Some("xyz 1&2"));

    let code = parameter(&redirect, "code").expect("a code");
    let issued = site.exchange(&client_id, &code, &[]).await;
    assert_eq!(issued.header("cache-control").as_deref(), Some("no-store"));
    assert_eq!(issued.json()["token_type"], "Bearer");
    assert_eq!(issued.json()["expires_in"], 3600);
    assert_eq!(issued.json()["scope"], "mcp:read mcp:write");
    let held = tokens(&issued, &client_id);

    let linked = site
        .tool(
            &held.access,
            "link_issue",
            json!({"test_id": test_id, "number": 7}),
        )
        .await;
    assert!(
        linked.contains("\"key\":\"7\"") && linked.contains("\"tracker\":\"GitHub\""),
        "{linked}"
    );
    let _ = site.tool(&held.access, "list_repos", json!({})).await;
    for entry in [
        "audit_events WHERE action = 'mcp.approve' AND outcome = 'ok'",
        "audit_events WHERE action = 'issue.link' AND outcome = 'ok'",
        "audit_read_counts WHERE action = 'read.mcp'",
    ] {
        let named = format!("{entry} AND caller_name = 'ada' AND client_name = 'Claude Code'");
        assert_eq!(site.count(&named).await, 1, "{entry}");
    }
    let secrets = format!(
        "audit_events WHERE concat_ws(' ', target, detail::text) ~ '({code}|{}|{}|{request_id})'",
        held.access, held.refresh
    );
    assert_eq!(site.count(&secrets).await, 0);
    let stored = format!(
        "oauth_tokens WHERE secret_hash IN ('{}', '{}')",
        held.access, held.refresh
    );
    assert_eq!(site.count(&stored).await, 0, "only digests are stored");

    let renewed = tokens(&site.refresh(&held, &[]).await, &client_id);
    assert_ne!(renewed.refresh, held.refresh);
    assert_eq!(site.mcp_status(&renewed.access).await, StatusCode::OK);

    let clients = site.connected_clients(&cookie).await;
    assert_eq!(clients.len(), 1);
    assert_eq!(clients[0]["client_name"], "Claude Code");
    assert_eq!(clients[0]["read_only"], false);
    assert!(clients[0]["last_used_at"].is_string());

    let revoked = site
        .form(
            "/oauth/revoke",
            &[("token", &renewed.refresh), ("client_id", &client_id)],
        )
        .await;
    assert_eq!(revoked.status, StatusCode::OK);
    assert_eq!(revoked.header("cache-control").as_deref(), Some("no-store"));
    assert_eq!(
        site.mcp_status(&renewed.access).await,
        StatusCode::UNAUTHORIZED
    );
    assert_refused(&site.refresh(&renewed, &[]).await, "invalid_grant");
    assert_eq!(site.connected_clients(&cookie).await, [] as [Value; 0]);
    assert_eq!(
        site.count("audit_events WHERE action = 'mcp.disconnect' AND client_name = 'Claude Code'")
            .await,
        1
    );
}

#[tokio::test]
async fn a_metadata_document_client_signs_in_with_one_fetch() {
    let site = site().await;
    let (_, cookie) = site.user("ada", AccessLevel::Read, &[]).await;

    let shown = site.get(&query(CIMD_ID, CIMD_REDIRECT, &[]), &cookie).await;
    assert_eq!(shown.status, StatusCode::OK, "{}", shown.text());
    let client = shown.json()["client"].clone();
    assert_eq!(client["name"], "Cursor");
    assert_eq!(client["id"], CIMD_ID);
    assert_eq!(client["uri"], "https://client.example");
    assert_eq!(client["redirect_host"], "cursor://anysphere.cursor-mcp");
    assert_eq!(client["verified_by_metadata"], true);
    assert_eq!(shown.json()["can_write"], false);

    let reply = site
        .decide(&cookie, &field(&shown, "request_id"), "approve", false)
        .await;
    let code = parameter(&field(&reply, "redirect_to"), "code").expect("a code");
    let issued = site
        .exchange(CIMD_ID, &code, &[("redirect_uri", CIMD_REDIRECT)])
        .await;
    assert_eq!(issued.json()["scope"], "mcp:read", "{}", issued.text());
    let held = tokens(&issued, CIMD_ID);
    assert_eq!(site.mcp_status(&held.access).await, StatusCode::OK);
    assert_eq!(site.fetches.load(Ordering::SeqCst), 1, "cached");
    let again = site.get(&query(CIMD_ID, CIMD_REDIRECT, &[]), &cookie).await;
    assert_eq!(
        again.status,
        StatusCode::OK,
        "a remembered client spends no lookup"
    );

    site.clock.advance(Duration::minutes(6));
    let _ = site.get(&query(CIMD_ID, CIMD_REDIRECT, &[]), &cookie).await;
    assert_eq!(site.fetches.load(Ordering::SeqCst), 2, "the cache is short");
}

#[tokio::test]
async fn turning_metadata_documents_off_refuses_url_clients_without_a_fetch() {
    let site = site_with(&[
        ("FLAKERADAR_PUBLIC_URL", MCP_PUBLIC_URL),
        ("FLAKERADAR_OAUTH_CLIENT_METADATA", "false"),
    ])
    .await;
    let (_, cookie) = site.user("ada", AccessLevel::Write, &[]).await;
    let server = site
        .get("/.well-known/oauth-authorization-server", "")
        .await;
    assert_eq!(
        server.json()["client_id_metadata_document_supported"],
        false
    );
    let shown = site.get(&query(CIMD_ID, CIMD_REDIRECT, &[]), &cookie).await;
    assert_eq!(shown.status, StatusCode::BAD_REQUEST, "{}", shown.text());
    assert_eq!(site.fetches.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn an_unacceptable_authorization_request_is_shown_and_never_redirected() {
    let site = site().await;
    let (_, cookie) = site.user("ada", AccessLevel::Write, &[]).await;
    let client_id = site.client().await;
    let changes: [&[(&str, &str)]; 14] = [
        &[("response_type", "token")],
        &[("code_challenge", "")],
        &[("code_challenge", "short")],
        &[("code_challenge_method", "plain")],
        &[("code_challenge_method", "")],
        &[("client_id", "mcpc_unknown")],
        &[("client_id", "")],
        &[("redirect_uri", "")],
        &[("redirect_uri", "http://127.0.0.1:33418/other")],
        &[("redirect_uri", "http://localhost:33418/callback")],
        &[("redirect_uri", "https://attacker.example/callback")],
        &[("redirect_uri", "javascript:alert(1)")],
        &[("resource", "https://other.example/mcp/")],
        &[("scope", "admin")],
    ];
    for change in changes {
        let reply = site
            .get(&query(&client_id, MCP_REDIRECT_URI, change), &cookie)
            .await;
        assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{change:?}");
        assert!(reply.json()["detail"].is_string(), "{change:?}");
        assert!(reply.json().get("redirect_to").is_none(), "{change:?}");
    }
    let repeated = format!(
        "{}&redirect_uri=https%3A%2F%2Fattacker.example",
        query(&client_id, MCP_REDIRECT_URI, &[])
    );
    assert_eq!(
        site.get(&repeated, &cookie).await.status,
        StatusCode::BAD_REQUEST
    );
    // Any loopback port is the registered one, and the resource may drop its slash.
    let other_port = [("resource", "http://localhost:8000/mcp")];
    let reply = site
        .get(
            &query(&client_id, "http://127.0.0.1:9/callback", &other_port),
            &cookie,
        )
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    assert_eq!(site.count("oauth_grants").await, 0);
}

#[tokio::test]
async fn a_request_id_is_single_use_short_lived_and_bound_to_its_session() {
    let site = site().await;
    let (_, cookie) = site.user("ada", AccessLevel::Write, &[]).await;
    let (_, other) = site.user("eve", AccessLevel::Write, &[]).await;
    let again = site.login("ada").await;
    let client_id = site.client().await;
    let asked = query(&client_id, MCP_REDIRECT_URI, &[]);

    assert_eq!(
        site.get(&asked, "").await.status,
        StatusCode::UNAUTHORIZED,
        "no session"
    );
    let request_id = field(&site.get(&asked, &cookie).await, "request_id");
    for stranger in [&other, &again] {
        let reply = site.decide(stranger, &request_id, "approve", false).await;
        assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{}", reply.text());
    }
    let body = json!({"request_id": request_id, "decision": "approve", "read_only": false});
    let headers = [
        ("cookie", cookie.as_str()),
        ("origin", "https://attacker.example"),
        ("content-type", "application/json"),
    ];
    let forged = site
        .request(
            Method::POST,
            "/api/oauth/authorize",
            &headers,
            body.to_string(),
        )
        .await;
    assert_eq!(forged.status, StatusCode::FORBIDDEN);

    let denied = site.decide(&cookie, &request_id, "deny", false).await;
    let redirect = field(&denied, "redirect_to");
    assert_eq!(
        parameter(&redirect, "error").as_deref(),
        Some("access_denied")
    );
    assert_eq!(parameter(&redirect, "iss").as_deref(), Some(MCP_PUBLIC_URL));
    assert_eq!(parameter(&redirect, "code"), None);
    let spent = site.decide(&cookie, &request_id, "approve", false).await;
    assert_eq!(spent.status, StatusCode::BAD_REQUEST);

    let late = field(&site.get(&asked, &cookie).await, "request_id");
    site.clock.advance(Duration::minutes(10));
    let reply = site.decide(&cookie, &late, "approve", false).await;
    assert_eq!(reply.status, StatusCode::BAD_REQUEST);
    assert_eq!(site.count("oauth_grants").await, 0);
    assert_eq!(
        site.count("audit_events WHERE action = 'mcp.approve' AND outcome = 'denied'")
            .await,
        1
    );
}

#[tokio::test]
async fn a_code_is_refused_for_anyone_but_the_client_that_asked_for_it() {
    let site = site().await;
    let (_, cookie) = site.user("ada", AccessLevel::Write, &[]).await;
    let client_id = site.client().await;
    let other = site.client().await;
    let wrong_verifier = "another-verifier-0123456789-0123456789-0123456789";
    let changes = [
        ("code_verifier", wrong_verifier),
        ("redirect_uri", "http://127.0.0.1:9/callback"),
        ("client_id", other.as_str()),
    ];
    for change in changes {
        let code = site.code(&cookie, &client_id).await;
        let reply = site.exchange(&client_id, &code, &[change]).await;
        assert_refused(&reply, "invalid_grant");
        // The attempt spent the code: the right request no longer works.
        let retried = site.exchange(&client_id, &code, &[]).await;
        assert_refused(&retried, "invalid_grant");
    }
    assert_eq!(site.count("oauth_grants").await, 0);

    let code = site.code(&cookie, &client_id).await;
    let elsewhere = [("resource", "https://other.example/mcp/")];
    let reply = site.exchange(&client_id, &code, &elsewhere).await;
    assert_refused(&reply, "invalid_target");
    let without = form(&[
        ("grant_type", "authorization_code"),
        ("client_id", &client_id),
        ("code", &code),
        ("redirect_uri", MCP_REDIRECT_URI),
    ]);
    let headers = [("content-type", FORM)];
    let reply = site
        .request(Method::POST, "/oauth/token", &headers, without)
        .await;
    assert_refused(&reply, "invalid_request");
    let json_body = [("content-type", "application/json")];
    let reply = site
        .request(Method::POST, "/oauth/token", &json_body, "{}")
        .await;
    assert_refused(&reply, "invalid_request");
    let reply = site
        .form("/oauth/token", &[("grant_type", "client_credentials")])
        .await;
    assert_refused(&reply, "unsupported_grant_type");

    site.clock.advance(Duration::seconds(61));
    assert_refused(
        &site.exchange(&client_id, &code, &[]).await,
        "invalid_grant",
    );
}

#[tokio::test]
async fn a_reused_code_revokes_the_grant() {
    let site = site().await;
    let (_, cookie) = site.user("ada", AccessLevel::Write, &[]).await;
    let client_id = site.client().await;
    let code = site.code(&cookie, &client_id).await;
    let held = tokens(&site.exchange(&client_id, &code, &[]).await, &client_id);
    // Long after the code expired, a replay still ends what it made.
    site.clock.advance(Duration::minutes(30));
    site.prune().await;

    assert_refused(
        &site.exchange(&client_id, &code, &[]).await,
        "invalid_grant",
    );
    assert_eq!(
        site.mcp_status(&held.access).await,
        StatusCode::UNAUTHORIZED
    );
    assert_refused(&site.refresh(&held, &[]).await, "invalid_grant");
    assert_eq!(
        site.count("audit_events WHERE action = 'mcp.disconnect' AND outcome = 'denied' AND detail->>'reason' = 'code_reuse'")
            .await,
        1
    );
}

#[tokio::test]
async fn a_reused_refresh_token_revokes_the_grant() {
    let site = site().await;
    let (_, cookie) = site.user("ada", AccessLevel::Write, &[]).await;
    let first = site.connected(&cookie).await;
    let second = tokens(&site.refresh(&first, &[]).await, &first.client_id);

    // Another client that has the spent token changes nothing.
    let stranger = Tokens {
        client_id: site.client().await,
        ..first.clone()
    };
    assert_refused(&site.refresh(&stranger, &[]).await, "invalid_grant");
    assert_eq!(site.mcp_status(&second.access).await, StatusCode::OK);

    site.clock.advance(Duration::seconds(10));
    assert_refused(&site.refresh(&first, &[]).await, "invalid_grant");
    for access in [&first.access, &second.access] {
        assert_eq!(site.mcp_status(access).await, StatusCode::UNAUTHORIZED);
    }
    assert_refused(&site.refresh(&second, &[]).await, "invalid_grant");
    assert_eq!(site.connected_clients(&cookie).await, [] as [Value; 0]);
}

#[tokio::test]
async fn tokens_expire_on_the_clock() {
    let site = site().await;
    let (_, cookie) = site.user("ada", AccessLevel::Write, &[]).await;
    let held = site.connected(&cookie).await;

    site.clock.advance(Duration::seconds(3599));
    assert_eq!(site.mcp_status(&held.access).await, StatusCode::OK);
    site.clock.advance(Duration::seconds(1));
    let expired = mcp_call(&site.app, &held.access, "tools/list", None, json!({})).await;
    assert_eq!(expired.status, StatusCode::UNAUTHORIZED);
    let challenge = expired.header("www-authenticate").expect("a challenge");
    assert!(challenge.contains("error=\"invalid_token\""), "{challenge}");

    site.clock.advance(Duration::days(29));
    let renewed = tokens(&site.refresh(&held, &[]).await, &held.client_id);
    // Each rotation starts the 30 idle days again.
    site.clock.advance(Duration::days(30));
    assert_refused(&site.refresh(&renewed, &[]).await, "invalid_grant");
    let cookie = site.login("ada").await;
    assert_eq!(site.connected_clients(&cookie).await, [] as [Value; 0]);
    site.prune().await;
    assert_eq!(site.count("oauth_grants").await, 0);
    assert_eq!(site.count("oauth_codes").await, 0);
    assert_eq!(site.count("oauth_tokens").await, 0);
}

#[tokio::test]
async fn a_read_only_grant_cannot_link_and_cannot_be_widened() {
    let site = site().await;
    let test_id = site.test_case("acme/app").await;
    let (_, cookie) = site.user("ada", AccessLevel::Admin, &[]).await;
    let client_id = site.client().await;
    let redirect = site
        .approve(&cookie, &client_id, MCP_REDIRECT_URI, true)
        .await;
    let code = parameter(&redirect, "code").expect("a code");
    let held = tokens(&site.exchange(&client_id, &code, &[]).await, &client_id);

    let link = json!({"test_id": test_id, "number": 7});
    let refused = site.tool(&held.access, "link_issue", link).await;
    assert!(refused.contains("cannot write"), "{refused}");
    let refused = site
        .tool(&held.access, "unlink_issue", json!({"test_id": test_id}))
        .await;
    assert!(refused.contains("cannot write"), "{refused}");
    assert_eq!(
        site.count("audit_events WHERE action IN ('issue.link', 'issue.unlink') AND outcome = 'denied' AND client_name = 'Claude Code'")
            .await,
        2
    );
    let wider = site.refresh(&held, &[("scope", "mcp:write")]).await;
    assert_refused(&wider, "invalid_scope");
    assert_eq!(site.connected_clients(&cookie).await[0]["read_only"], true);
}

#[tokio::test]
async fn a_refresh_may_narrow_the_scope_of_one_access_token() {
    let site = site().await;
    let test_id = site.test_case("acme/app").await;
    let (_, cookie) = site.user("ada", AccessLevel::Write, &[]).await;
    let held = site.connected(&cookie).await;
    let narrow = site.refresh(&held, &[("scope", "mcp:read")]).await;
    assert_eq!(narrow.json()["scope"], "mcp:read", "{}", narrow.text());
    let narrow = tokens(&narrow, &held.client_id);
    let link = json!({"test_id": test_id, "number": 7});
    let refused = site.tool(&narrow.access, "link_issue", link).await;
    assert!(refused.contains("cannot write"), "{refused}");
    let whole = site.refresh(&narrow, &[]).await;
    assert_eq!(whole.json()["scope"], "mcp:read mcp:write");
}

#[tokio::test]
async fn every_request_reads_the_users_access_and_scope_again() {
    let site = site().await;
    let mine = site.test_case("acme/app").await;
    let theirs = site.test_case("acme/other").await;
    let (user_id, cookie) = site.user("ada", AccessLevel::Write, &["acme/app"]).await;
    let held = site.connected(&cookie).await;

    let listed = site.tool(&held.access, "list_repos", json!({})).await;
    assert!(listed.contains("acme/app"), "{listed}");
    assert!(!listed.contains("acme/other"), "{listed}");
    let link = json!({"test_id": theirs, "number": 7});
    let refused = site.tool(&held.access, "link_issue", link).await;
    assert!(refused.contains("\"isError\":true"), "{refused}");
    let entry = format!(
        "audit_events WHERE action = 'issue.link' AND outcome = 'denied' \
         AND client_name = 'Claude Code' AND repo = 'acme/other' AND target = 'test:{theirs}'"
    );
    let site_ref = &site;
    wait_until("the outside-Scope link denial is audited", || {
        let entry = entry.clone();
        async move { site_ref.count(&entry).await == 1 }
    })
    .await;

    site.run(&format!(
        "UPDATE users SET access_level = 'read' WHERE id = {user_id}"
    ))
    .await;
    let link = json!({"test_id": mine, "number": 7});
    let refused = site.tool(&held.access, "link_issue", link).await;
    assert!(refused.contains("cannot write"), "{refused}");

    site.run(&format!(
        "UPDATE user_repos SET repo_name = 'acme/other' WHERE user_id = {user_id}"
    ))
    .await;
    let listed = site.tool(&held.access, "list_repos", json!({})).await;
    assert!(!listed.contains("acme/app"), "{listed}");
    assert!(listed.contains("acme/other"), "{listed}");
}

#[tokio::test]
async fn a_forced_password_change_blocks_the_client() {
    let site = site().await;
    let (user_id, cookie) = site.user("ada", AccessLevel::Write, &[]).await;
    let held = site.connected(&cookie).await;
    let client_id = held.client_id.clone();
    let code = site.code(&cookie, &client_id).await;
    let pending = field(
        &site
            .get(&query(&client_id, MCP_REDIRECT_URI, &[]), &cookie)
            .await,
        "request_id",
    );
    site.run(&format!(
        "UPDATE users SET must_change_password = TRUE WHERE id = {user_id}"
    ))
    .await;

    let blocked = mcp_call(&site.app, &held.access, "tools/list", None, json!({})).await;
    assert_eq!(blocked.status, StatusCode::FORBIDDEN);
    assert_eq!(blocked.json()["code"], "password_change_required");
    assert_refused(&site.refresh(&held, &[]).await, "invalid_grant");
    assert_refused(
        &site.exchange(&client_id, &code, &[]).await,
        "invalid_grant",
    );
    let approval = site.decide(&cookie, &pending, "approve", false).await;
    assert_eq!(approval.status, StatusCode::FORBIDDEN);
    assert_eq!(
        site.count("audit_events WHERE action = 'read.mcp' AND outcome = 'denied' AND client_name = 'Claude Code'")
            .await,
        1
    );
}

#[tokio::test]
async fn disconnect_password_change_disable_and_delete_end_grants() {
    let site = site().await;
    let (_, admin) = site.user("root", AccessLevel::Admin, &[]).await;
    let (user_id, cookie) = site.user("ada", AccessLevel::Write, &[]).await;

    // Disconnect: only one's own, and only the named one.
    let kept = site.connected(&cookie).await;
    let dropped = site.connected(&cookie).await;
    let id = site.connected_clients(&cookie).await[0]["id"].clone();
    let path = format!("/api/account/mcp-clients/{id}");
    let reply = site.write(Method::DELETE, &path, &admin, json!(null)).await;
    assert_eq!(reply.status, StatusCode::NOT_FOUND, "another User's");
    let reply = site
        .write(Method::DELETE, &path, &cookie, json!(null))
        .await;
    assert_eq!(reply.status, StatusCode::NO_CONTENT, "{}", reply.text());
    assert_eq!(
        site.mcp_status(&dropped.access).await,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(site.mcp_status(&kept.access).await, StatusCode::OK);
    assert_eq!(
        site.count("audit_events WHERE action = 'mcp.disconnect' AND caller_name = 'ada' AND client_name = 'Claude Code'")
            .await,
        1
    );

    // The User's own password change, with a code still unexchanged.
    let code = site.code(&cookie, &kept.client_id).await;
    let changed = site
        .write(
            Method::POST,
            "/api/account/password",
            &cookie,
            json!({"current_password": MCP_PASSWORD, "new_password": "battery-staple-2!"}),
        )
        .await;
    assert_eq!(changed.status, StatusCode::NO_CONTENT, "{}", changed.text());
    assert_eq!(
        site.mcp_status(&kept.access).await,
        StatusCode::UNAUTHORIZED
    );
    assert_refused(&site.refresh(&kept, &[]).await, "invalid_grant");
    let reply = site.exchange(&kept.client_id, &code, &[]).await;
    assert_refused(&reply, "invalid_grant");

    // An admin's reset.
    let reset = |body: Value| {
        let path = format!("/api/admin/users/{user_id}/password");
        let site = &site;
        let admin = admin.clone();
        async move { site.write(Method::POST, &path, &admin, body).await }
    };
    let held = {
        assert!(
            reset(json!({"new_password": MCP_PASSWORD}))
                .await
                .status
                .is_success()
        );
        site.run("UPDATE users SET must_change_password = FALSE")
            .await;
        site.connected(&site.login("ada").await).await
    };
    assert!(
        reset(json!({"new_password": MCP_PASSWORD}))
            .await
            .status
            .is_success()
    );
    assert_eq!(
        site.mcp_status(&held.access).await,
        StatusCode::UNAUTHORIZED
    );

    // Disable: enabling again does not bring the grant back.
    site.run("UPDATE users SET must_change_password = FALSE")
        .await;
    let held = site.connected(&site.login("ada").await).await;
    for action in ["disable", "enable"] {
        let path = format!("/api/admin/users/{user_id}/{action}");
        let reply = site.write(Method::POST, &path, &admin, json!({})).await;
        assert!(reply.status.is_success(), "{}", reply.text());
    }
    assert_eq!(
        site.mcp_status(&held.access).await,
        StatusCode::UNAUTHORIZED
    );
    assert_refused(&site.refresh(&held, &[]).await, "invalid_grant");

    // Delete.
    let held = site.connected(&site.login("ada").await).await;
    let path = format!("/api/admin/users/{user_id}");
    let reply = site.write(Method::DELETE, &path, &admin, json!(null)).await;
    assert!(reply.status.is_success(), "{}", reply.text());
    assert_eq!(
        site.mcp_status(&held.access).await,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(site.count("oauth_grants").await, 0);
}

#[tokio::test]
async fn an_access_token_works_on_mcp_and_nothing_else_does() {
    let site = site_with(&[
        ("FLAKERADAR_PUBLIC_URL", MCP_PUBLIC_URL),
        ("FLAKERADAR_API_TOKEN", "shared-token"),
    ])
    .await;
    let (_, admin) = site.user("root", AccessLevel::Admin, &[]).await;
    let created = site
        .write(
            Method::POST,
            "/api/admin/tokens",
            &admin,
            json!({"name": "ci", "access_level": "write", "all_repos": true, "repos": [], "expires_at": null}),
        )
        .await;
    let api_token = field(&created, "secret");
    let held = site.connected(&admin).await;

    for secret in ["shared-token", &api_token, &held.refresh] {
        assert_eq!(site.mcp_status(secret).await, StatusCode::UNAUTHORIZED);
    }
    let body = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {}}).to_string();
    for header in [
        ("x-api-key", api_token.as_str()),
        ("x-api-key", held.access.as_str()),
        ("cookie", admin.as_str()),
    ] {
        let reply = site
            .request(Method::POST, "/mcp/", &[header], body.clone())
            .await;
        assert_eq!(reply.status, StatusCode::UNAUTHORIZED, "{}", header.0);
    }
    let bearer = format!("Bearer {}", held.access);
    let headers = [("authorization", bearer.as_str())];
    let reply = site
        .request(Method::GET, "/api/repos", &headers, Body::empty())
        .await;
    assert_eq!(reply.status, StatusCode::UNAUTHORIZED, "{}", reply.text());

    // A token is bound to the public URL it was issued under.
    let (moved, _) = app_over(
        &site.db,
        &site.clock,
        &[("FLAKERADAR_PUBLIC_URL", "https://flake.example.com")],
    );
    let reply = mcp_call(&moved, &held.access, "tools/list", None, json!({})).await;
    assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn over_https_approval_reads_only_the_host_session_cookie() {
    const ISSUER: &str = "https://flake.example.com";
    let site = site_with(&[("FLAKERADAR_PUBLIC_URL", ISSUER)]).await;
    let (_, ada) = site.user("ada", AccessLevel::Write, &[]).await;
    let (_, eve) = site.user("eve", AccessLevel::Write, &[]).await;
    assert!(
        ada.starts_with("__Host-flakeradar_session="),
        "a host cookie"
    );
    // A browser may also hold a cookie from before the instance had HTTPS, or
    // one a neighbouring host planted under the plain name.
    let planted = eve.replace("__Host-", "");
    let both = format!("{planted}; {ada}");
    let client_id = site.client().await;
    let resource = format!("{ISSUER}/mcp/");
    let asked = query(&client_id, MCP_REDIRECT_URI, &[("resource", &resource)]);
    assert_eq!(
        site.get(&asked, &planted).await.status,
        StatusCode::UNAUTHORIZED,
        "the plain name signs nobody in"
    );

    let shown = site.get(&asked, &both).await;
    let body = json!({
        "request_id": field(&shown, "request_id"),
        "decision": "approve",
        "read_only": false,
    });
    let headers = [
        ("cookie", both.as_str()),
        ("origin", ISSUER),
        ("content-type", "application/json"),
    ];
    let approved = site
        .request(
            Method::POST,
            "/api/oauth/authorize",
            &headers,
            body.to_string(),
        )
        .await;

    assert_eq!(approved.status, StatusCode::OK, "{}", approved.text());
    assert_eq!(
        site.count("oauth_grants g JOIN users u ON u.id = g.user_id WHERE u.username = 'ada'")
            .await,
        1
    );
}

#[tokio::test]
async fn an_access_token_is_revoked_alone_and_only_by_its_client() {
    let site = site().await;
    let (_, cookie) = site.user("ada", AccessLevel::Write, &[]).await;
    let held = site.connected(&cookie).await;
    let revoke = |token: String, client_id: String| {
        let site = &site;
        async move {
            let pairs = [("token", token.as_str()), ("client_id", client_id.as_str())];
            site.form("/oauth/revoke", &pairs).await.status
        }
    };
    let stranger = site.client().await;
    for token in [&held.access, &held.refresh] {
        assert_eq!(
            revoke(token.clone(), stranger.clone()).await,
            StatusCode::OK
        );
    }
    assert_eq!(site.mcp_status(&held.access).await, StatusCode::OK);
    let done = revoke(held.access.clone(), held.client_id.clone()).await;
    assert_eq!(done, StatusCode::OK);
    assert_eq!(
        site.mcp_status(&held.access).await,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(site.refresh(&held, &[]).await.status, StatusCode::OK);
    let unknown = revoke("nothing".to_owned(), held.client_id.clone()).await;
    assert_eq!(unknown, StatusCode::OK);
}

#[tokio::test]
async fn registration_needs_json_content_type_without_spending_an_allowance() {
    let site = site_with(&[
        ("FLAKERADAR_PUBLIC_URL", MCP_PUBLIC_URL),
        ("FLAKERADAR_TRUSTED_PROXIES", "127.0.0.1"),
    ])
    .await;
    for (content_type, origin) in [
        (None, Some("https://evil.example")),
        (Some("text/plain"), Some("https://evil.example")),
        (Some("application/x-www-form-urlencoded"), None),
    ] {
        let reply = site
            .register_from_with("192.0.2.1", content_type, origin)
            .await;
        assert_eq!(
            reply.status,
            StatusCode::BAD_REQUEST,
            "{content_type:?} {origin:?}"
        );
        assert_eq!(
            field(&reply, "error"),
            "invalid_request",
            "{content_type:?} {origin:?}"
        );
    }
    for n in 1..=100_u32 {
        let address = Ipv4Addr::from(0x0a00_0000 + n).to_string();
        let reply = site
            .register_from_with(&address, Some("text/plain"), Some("https://evil.example"))
            .await;
        assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{n}");
    }
    assert_eq!(site.count("oauth_clients").await, 0);
    let allowed = site
        .register_from_with(
            "192.0.2.101",
            Some("application/json; charset=utf-8"),
            Some("https://claude.ai"),
        )
        .await;
    assert_eq!(allowed.status, StatusCode::CREATED, "{}", allowed.text());
}

#[tokio::test]
async fn registration_accepts_public_clients_within_limits() {
    let site = site().await;
    let many: Vec<String> = (0..11).map(|i| format!("https://a.example/{i}")).collect();
    let refused = [
        json!({"redirect_uris": []}),
        json!({"redirect_uris": many}),
        json!({"redirect_uris": ["http://attacker.example/cb"]}),
        json!({"redirect_uris": ["data:text/html,x"]}),
        json!({"redirect_uris": [format!("https://a.example/{}", "a".repeat(2048))]}),
        json!({"redirect_uris": [MCP_REDIRECT_URI], "client_name": "n".repeat(101)}),
        json!({"redirect_uris": [MCP_REDIRECT_URI], "token_endpoint_auth_method": "client_secret_basic"}),
        json!({"redirect_uris": [MCP_REDIRECT_URI], "grant_types": ["client_credentials"]}),
        json!({"client_name": "no redirects"}),
    ];
    for body in refused {
        let reply = site.register(body.clone()).await;
        assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{body}");
    }
    let huge = json!({"redirect_uris": [MCP_REDIRECT_URI], "x": "a".repeat(20 * 1024)});
    assert_eq!(
        site.register(huge).await.status,
        StatusCode::PAYLOAD_TOO_LARGE
    );
    assert_eq!(site.count("oauth_clients").await, 0);

    let good = json!({"redirect_uris": [MCP_REDIRECT_URI]});
    let throttled = loop {
        let reply = site.register(good.clone()).await;
        if reply.status != StatusCode::CREATED {
            break reply;
        }
    };
    assert_eq!(throttled.status, StatusCode::TOO_MANY_REQUESTS);
    let wait: i64 = throttled
        .header("retry-after")
        .and_then(|value| value.parse().ok())
        .expect("a wait");
    site.clock.advance(Duration::seconds(wait));
    assert_eq!(site.register(good).await.status, StatusCode::CREATED);
}

#[tokio::test]
async fn an_unused_registration_is_pruned_after_a_day() {
    let site = site().await;
    let (_, cookie) = site.user("ada", AccessLevel::Write, &[]).await;
    let used = site.client().await;
    let _ = site.code(&cookie, &used).await;
    let unused = site.client().await;

    site.clock.advance(Duration::hours(23));
    site.prune().await;
    assert_eq!(site.count("oauth_clients").await, 2);
    site.clock.advance(Duration::hours(1));
    let cookie = site.login("ada").await;
    let gone = site
        .get(&query(&unused, MCP_REDIRECT_URI, &[]), &cookie)
        .await;
    assert_eq!(gone.status, StatusCode::BAD_REQUEST, "before the prune too");
    site.prune().await;
    assert_eq!(site.count("oauth_clients").await, 1);
    let kept = site
        .get(&query(&used, MCP_REDIRECT_URI, &[]), &cookie)
        .await;
    assert_eq!(kept.status, StatusCode::OK);
}

/// Adds `count` unused registrations made at the clock's `at`.
async fn flood(site: &Site, count: u32, at: DateTime<FixedOffset>) {
    site.run(&format!(
        "INSERT INTO oauth_clients (client_id, client_name, redirect_uris, created_at) \
         SELECT 'mcpc_flood' || n || '-{}', 'flood', '[]', TIMESTAMPTZ '{}' \
           FROM generate_series(1, {count}) AS n",
        at.timestamp(),
        at.to_rfc3339()
    ))
    .await;
}

#[tokio::test]
async fn a_full_table_refuses_rather_than_evicting_a_young_registration() {
    let site = site().await;
    let (_, cookie) = site.user("ada", AccessLevel::Write, &[]).await;
    let first = site.client().await;
    flood(&site, 999, site.clock.now() + Duration::seconds(1)).await;
    site.clock.advance(Duration::minutes(59));

    let body = json!({"redirect_uris": [MCP_REDIRECT_URI]});
    let full = site.register(body.clone()).await;
    assert_eq!(
        full.status,
        StatusCode::SERVICE_UNAVAILABLE,
        "{}",
        full.text()
    );
    assert_eq!(full.header("retry-after").as_deref(), Some("60"));
    assert_eq!(site.count("oauth_clients").await, 1000);
    let kept = site
        .get(&query(&first, MCP_REDIRECT_URI, &[]), &cookie)
        .await;
    assert_eq!(kept.status, StatusCode::OK, "{}", kept.text());
    let metadata = site.get(&query(CIMD_ID, CIMD_REDIRECT, &[]), &cookie).await;
    assert_eq!(metadata.status, StatusCode::OK, "{}", metadata.text());

    // Past an hour the oldest goes, but not one a User is deciding about.
    site.clock.advance(Duration::minutes(2));
    let pending = site
        .get(&query(&first, MCP_REDIRECT_URI, &[]), &cookie)
        .await;
    assert_eq!(pending.status, StatusCode::OK);
    assert_eq!(site.register(body).await.status, StatusCode::CREATED);
    assert_eq!(site.count("oauth_clients").await, 1000);
    let survived = format!("oauth_clients WHERE client_id = '{first}'");
    assert_eq!(site.count(&survived).await, 1);
}

impl Site {
    /// Registers from `address`, seen through a trusted proxy.
    async fn register_from(&self, address: u32) -> Reply {
        self.register_as(&Ipv4Addr::from(address).to_string()).await
    }

    async fn register_as(&self, address: &str) -> Reply {
        let mut request = Request::builder()
            .method(Method::POST)
            .uri("/oauth/register")
            .header("content-type", "application/json")
            .header("x-forwarded-for", address)
            .body(Body::from(
                json!({"redirect_uris": [MCP_REDIRECT_URI]}).to_string(),
            ))
            .expect("the request builds");
        let proxy = SocketAddr::from(([127, 0, 0, 1], 1));
        let _ = request.extensions_mut().insert(ConnectInfo(proxy));
        send(&self.app, request).await
    }
}

#[tokio::test]
async fn registrations_are_limited_across_all_addresses() {
    let site = site_with(&[
        ("FLAKERADAR_PUBLIC_URL", MCP_PUBLIC_URL),
        ("FLAKERADAR_TRUSTED_PROXIES", "127.0.0.1"),
    ])
    .await;
    let (_, cookie) = site.user("ada", AccessLevel::Write, &[]).await;
    for address in 1..=100 {
        let reply = site.register_from(address).await;
        assert_eq!(reply.status, StatusCode::CREATED, "{address}");
    }
    let refused = site.register_from(101).await;
    assert_eq!(refused.status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(refused.header("retry-after").as_deref(), Some("6"));
    let metadata = site.get(&query(CIMD_ID, CIMD_REDIRECT, &[]), &cookie).await;
    assert_eq!(metadata.status, StatusCode::OK, "{}", metadata.text());
    site.clock.advance(Duration::seconds(6));
    assert_eq!(site.register_from(101).await.status, StatusCode::CREATED);
}

#[tokio::test]
async fn one_network_at_its_limit_never_uses_up_everybodys_registrations() {
    let site = site_with(&[
        ("FLAKERADAR_PUBLIC_URL", MCP_PUBLIC_URL),
        ("FLAKERADAR_TRUSTED_PROXIES", "127.0.0.1"),
    ])
    .await;
    let honest = |n: u32| Ipv4Addr::from(0x0a00_0001 + n).to_string();
    // At once, from as many subnets of one /48.
    for n in 0..150 {
        let _ = site.register_as(&format!("2001:db8:2:{n:x}::1")).await;
    }
    let status = site.register_as(&honest(9999)).await.status;
    assert_eq!(status, StatusCode::CREATED, "after the burst");
    // Then for four hours one address and one /48 ask every five seconds, and
    // an honest client once in five minutes.
    let mut accepted = 0;
    for tick in 0..4 * 60 * 12 {
        for address in ["192.0.2.1".to_owned(), format!("2001:db8:1:{tick:x}::1")] {
            let status = site.register_as(&address).await.status;
            accepted += u32::from(status == StatusCode::CREATED);
        }
        if tick % 60 == 59 {
            let status = site.register_as(&honest(tick)).await.status;
            assert_eq!(status, StatusCode::CREATED, "after {tick} steps");
            // Unused registrations would otherwise fill the table.
            site.run("DELETE FROM oauth_clients").await;
        }
        site.clock.advance(Duration::seconds(5));
    }
    assert!(accepted > 0, "the limited network is slowed, not shut out");
}

#[tokio::test]
async fn a_resolver_that_never_answers_does_not_hold_the_fetch_permits() {
    let resolver = Arc::new(HangingResolver {
        started: Arc::default(),
        wake: Arc::default(),
    });
    let started = Arc::clone(&resolver.started);
    let wake = Arc::clone(&resolver.wake);
    let site = site_with_resolver(&[("FLAKERADAR_PUBLIC_URL", MCP_PUBLIC_URL)], resolver).await;
    let (_, first) = site.user("ada", AccessLevel::Read, &[]).await;
    let (_, second) = site.user("bob", AccessLevel::Read, &[]).await;
    let (_, healthy) = site.user("cam", AccessLevel::Read, &[]).await;
    let mut tasks = tokio::task::JoinSet::new();
    for (cookie, prefix) in [(&first, "slow-a"), (&second, "slow-b")] {
        for n in 0..4 {
            let app = site.app.clone();
            let cookie = cookie.clone();
            let client_id = format!("https://{prefix}-{n}.example/client.json");
            let _ = tasks.spawn(async move {
                let request = Request::builder()
                    .method(Method::GET)
                    .uri(query(&client_id, CIMD_REDIRECT, &[]))
                    .header("cookie", cookie)
                    .body(Body::empty())
                    .expect("the request builds");
                send(&app, request).await
            });
        }
    }
    while started.load(Ordering::SeqCst) < FETCHES {
        wake.notified().await;
    }
    tokio::time::pause();
    tokio::time::advance(std::time::Duration::from_secs(5)).await;
    while let Some(reply) = tasks.join_next().await {
        let reply = reply.expect("the request runs");
        assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{}", reply.text());
    }
    tokio::time::resume();
    let healthy_id = "https://healthy.example/client.json";
    let shown = site
        .get(&query(healthy_id, CIMD_REDIRECT, &[]), &healthy)
        .await;
    assert_eq!(shown.status, StatusCode::OK, "{}", shown.text());
}

#[tokio::test]
async fn one_user_can_start_only_a_few_metadata_fetches() {
    let site = site().await;
    let (_, cookie) = site.user("ada", AccessLevel::Read, &[]).await;
    for n in 0..30 {
        let id = format!("https://client.example/{n}");
        let _ = site.get(&query(&id, CIMD_REDIRECT, &[]), &cookie).await;
    }
    assert_eq!(site.fetches.load(Ordering::SeqCst), 5);
}

/// The statuses of requests sent at once.
fn successes(replies: &[Reply]) -> usize {
    replies
        .iter()
        .filter(|reply| reply.status == StatusCode::OK)
        .count()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn racing_exchanges_of_one_code_leave_no_grant() {
    let site = site().await;
    let (_, cookie) = site.user("ada", AccessLevel::Write, &[]).await;
    let client_id = site.client().await;
    for _ in 0..5 {
        let code = site.code(&cookie, &client_id).await;
        let replies: [Reply; 2] = tokio::join!(
            site.exchange(&client_id, &code, &[]),
            site.exchange(&client_id, &code, &[]),
        )
        .into();
        assert_eq!(successes(&replies), 1);
        assert_eq!(site.count("oauth_grants").await, 0, "reuse revokes");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn racing_refreshes_of_one_token_issue_once_and_keep_the_grant() {
    let site = site().await;
    let (_, cookie) = site.user("ada", AccessLevel::Write, &[]).await;
    let mut held = site.connected(&cookie).await;
    for _ in 0..5 {
        let replies: [Reply; 2] =
            tokio::join!(site.refresh(&held, &[]), site.refresh(&held, &[])).into();
        assert_eq!(successes(&replies), 1);
        let (won, lost): (Vec<_>, Vec<_>) = replies
            .iter()
            .partition(|reply| reply.status == StatusCode::OK);
        assert_refused(lost[0], "invalid_grant");
        assert!(lost[0].json().get("access_token").is_none());
        held = tokens(won[0], &held.client_id);
        assert_eq!(site.mcp_status(&held.access).await, StatusCode::OK);
    }
    assert_eq!(site.count("oauth_grants").await, 1);
}

#[tokio::test]
async fn a_spent_refresh_token_is_tolerated_only_briefly_and_only_the_previous_one() {
    let site = site().await;
    let (_, cookie) = site.user("ada", AccessLevel::Write, &[]).await;
    let first = site.connected(&cookie).await;
    let second = tokens(&site.refresh(&first, &[]).await, &first.client_id);
    site.clock.advance(Duration::seconds(9));
    assert_refused(&site.refresh(&first, &[]).await, "invalid_grant");
    assert_eq!(site.mcp_status(&second.access).await, StatusCode::OK);
    site.clock.advance(Duration::seconds(1));
    assert_refused(&site.refresh(&first, &[]).await, "invalid_grant");
    assert_eq!(
        site.mcp_status(&second.access).await,
        StatusCode::UNAUTHORIZED
    );

    // A token two rotations old ends the grant at once.
    let first = site.connected(&cookie).await;
    let second = tokens(&site.refresh(&first, &[]).await, &first.client_id);
    let third = tokens(&site.refresh(&second, &[]).await, &first.client_id);
    assert_refused(&site.refresh(&first, &[]).await, "invalid_grant");
    assert_eq!(
        site.mcp_status(&third.access).await,
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn racing_approvals_of_one_request_make_one_grant() {
    let site = site().await;
    let (_, cookie) = site.user("ada", AccessLevel::Write, &[]).await;
    let client_id = site.client().await;
    let shown = site
        .get(&query(&client_id, MCP_REDIRECT_URI, &[]), &cookie)
        .await;
    let request_id = field(&shown, "request_id");
    let replies: [Reply; 2] = tokio::join!(
        site.decide(&cookie, &request_id, "approve", false),
        site.decide(&cookie, &request_id, "approve", false),
    )
    .into();
    assert_eq!(successes(&replies), 1);
    assert_eq!(site.count("oauth_grants").await, 1);
}

/// An approval that starts while a password change is uncommitted waits for it,
/// and then makes nothing that outlives it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_approval_racing_a_password_change_leaves_no_grant() {
    let site = site().await;
    let (user_id, cookie) = site.user("ada", AccessLevel::Write, &[]).await;
    let client_id = site.client().await;
    let shown = site
        .get(&query(&client_id, MCP_REDIRECT_URI, &[]), &cookie)
        .await;
    let request_id = field(&shown, "request_id");

    let change = site.db.connection().begin().await.expect("a transaction");
    let _ = change
        .execute_unprepared(&format!(
            "UPDATE users SET password_hash = 'changed' WHERE id = {user_id}"
        ))
        .await
        .expect("the change is made");
    let approval = site.decide(&cookie, &request_id, "approve", false);
    let commit = async {
        wait_until("the approval to wait for the User row", || async {
            site.count(
                "pg_stat_activity WHERE datname = current_database() AND wait_event_type = 'Lock'",
            )
            .await
                > 0
        })
        .await;
        change.commit().await.expect("the change commits");
    };
    let (approval, ()) = tokio::join!(approval, commit);
    assert_eq!(
        approval.status,
        StatusCode::BAD_REQUEST,
        "{}",
        approval.text()
    );
    assert_eq!(site.count("oauth_grants").await, 0);
}

#[tokio::test]
async fn the_entry_that_ends_grants_says_how_many() {
    let site = site().await;
    let _ = site.user("root", AccessLevel::Admin, &[]).await;
    let (user_id, cookie) = site.user("ada", AccessLevel::Write, &[]).await;
    let ended = |action: &str, count: u8| {
        format!(
            "audit_events WHERE action = '{action}' AND target = '{user_id}' \
             AND detail->>'mcp_grants_ended' = '{count}'"
        )
    };
    // A grant that idled out is no longer a connection, so it is not counted.
    let _ = site.connected(&cookie).await;
    site.clock.advance(Duration::days(31));
    let cookie = site.login("ada").await;
    let admin = site.login("root").await;

    let _ = site.connected(&cookie).await;
    let client_id = site.client().await;
    // An approval whose code is not exchanged yet counts.
    let _ = site.code(&cookie, &client_id).await;
    let changed_password = "battery-staple-2!";
    let body = json!({"current_password": MCP_PASSWORD, "new_password": changed_password});
    let changed = site
        .write(Method::POST, "/api/account/password", &cookie, body)
        .await;
    assert_eq!(changed.status, StatusCode::NO_CONTENT, "{}", changed.text());
    assert_eq!(site.count(&ended("password.change", 2)).await, 1);

    let user = format!("/api/admin/users/{user_id}");
    let _ = site
        .connected(&site.login_with("ada", changed_password).await)
        .await;
    let body = json!({"new_password": MCP_PASSWORD});
    let path = format!("{user}/password");
    let reply = site.write(Method::POST, &path, &admin, body).await;
    assert!(reply.status.is_success(), "{}", reply.text());
    assert_eq!(site.count(&ended("password.reset", 1)).await, 1);
    site.run("UPDATE users SET must_change_password = FALSE")
        .await;

    let _ = site.connected(&site.login("ada").await).await;
    let path = format!("{user}/disable");
    let reply = site.write(Method::POST, &path, &admin, json!({})).await;
    assert!(reply.status.is_success(), "{}", reply.text());
    assert_eq!(site.count(&ended("user.disable", 1)).await, 1);

    let reply = site.write(Method::DELETE, &user, &admin, json!(null)).await;
    assert!(reply.status.is_success(), "{}", reply.text());
    assert_eq!(site.count(&ended("user.delete", 0)).await, 1);
    assert_eq!(
        site.count("audit_events WHERE action = 'mcp.disconnect'")
            .await,
        0,
        "no entry for each grant"
    );
}

#[tokio::test]
async fn refreshes_of_one_grant_are_limited_without_ending_it() {
    let site = site().await;
    let (_, cookie) = site.user("ada", AccessLevel::Write, &[]).await;
    let mut held = site.connected(&cookie).await;
    for _ in 0..30 {
        held = tokens(&site.refresh(&held, &[]).await, &held.client_id);
    }
    let refused = site.refresh(&held, &[]).await;
    assert_eq!(
        refused.status,
        StatusCode::TOO_MANY_REQUESTS,
        "{}",
        refused.text()
    );
    assert_eq!(refused.header("retry-after").as_deref(), Some("3600"));
    assert_eq!(site.mcp_status(&held.access).await, StatusCode::OK);
    site.clock.advance(Duration::hours(1));
    held = tokens(&site.refresh(&held, &[]).await, &held.client_id);

    // And 200 a day, however they are spread.
    site.run(
        "INSERT INTO oauth_tokens (secret_hash, grant_id, kind, read_only, expires_at, used_at) \
         SELECT 'spent' || n, id, 'refresh', FALSE, TIMESTAMPTZ '2026-09-01 00:00+00', \
                TIMESTAMPTZ '2026-07-21 11:00+00' FROM oauth_grants, generate_series(1, 169) AS n",
    )
    .await;
    site.clock.advance(Duration::hours(2));
    let refused = site.refresh(&held, &[]).await;
    assert_eq!(
        refused.status,
        StatusCode::TOO_MANY_REQUESTS,
        "{}",
        refused.text()
    );
    site.clock.advance(Duration::hours(24));
    let _ = tokens(&site.refresh(&held, &[]).await, &held.client_id);
}

#[tokio::test]
async fn maintenance_drains_more_oauth_rows_than_one_batch() {
    let site = site().await;
    let (_, cookie) = site.user("ada", AccessLevel::Write, &[]).await;
    let _ = site.connected(&cookie).await;
    site.run(
        "INSERT INTO oauth_tokens (secret_hash, grant_id, kind, read_only, expires_at) \
         SELECT 'old' || n, id, 'access', FALSE, TIMESTAMPTZ '2026-06-01 00:00+00' \
           FROM oauth_grants, generate_series(1, 25) AS n",
    )
    .await;
    let settings = settings(&[("FLAKERADAR_PRUNE_BATCH", "10")]);
    let monotonic = flakeradar_db::clock::SystemMonotonic::default();
    let totals = flakeradar_db::retention::run_prune(
        site.db.connection(),
        &settings.retention(),
        &settings.processing(Arc::new(site.clock.clone())),
        &monotonic,
    )
    .await
    .expect("maintenance runs");
    assert_eq!(totals.oauth_tokens, 25);
    assert_eq!(site.count("oauth_tokens").await, 2);
}

#[tokio::test]
async fn an_approved_client_is_deleted_a_month_after_its_last_grant_and_request() {
    let site = site().await;
    let (_, cookie) = site.user("ada", AccessLevel::Write, &[]).await;
    let kept = site.connected(&cookie).await;
    let gone = site.connected(&cookie).await;
    let revoked = site
        .form(
            "/oauth/revoke",
            &[("token", &gone.refresh), ("client_id", &gone.client_id)],
        )
        .await;
    assert_eq!(revoked.status, StatusCode::OK);
    site.clock.advance(Duration::days(29));
    let _ = tokens(&site.refresh(&kept, &[]).await, &kept.client_id);
    site.prune().await;
    assert_eq!(site.count("oauth_clients").await, 2);
    site.clock.advance(Duration::days(1));
    site.prune().await;
    let left = format!("oauth_clients WHERE client_id = '{}'", kept.client_id);
    assert_eq!(site.count("oauth_clients").await, 1);
    assert_eq!(site.count(&left).await, 1);
}

#[tokio::test]
async fn a_second_factor_reset_ends_the_users_grants() {
    let site = site().await;
    let (_, admin) = site.user("root", AccessLevel::Admin, &[]).await;
    let (user_id, cookie) = site.user("ada", AccessLevel::Write, &[]).await;
    let held = site.connected(&cookie).await;
    let path = format!("/api/admin/users/{user_id}/totp/reset");
    let reply = site.write(Method::POST, &path, &admin, json!({})).await;
    assert_eq!(reply.status, StatusCode::NO_CONTENT, "{}", reply.text());
    assert_eq!(
        site.mcp_status(&held.access).await,
        StatusCode::UNAUTHORIZED
    );
    assert_refused(&site.refresh(&held, &[]).await, "invalid_grant");
    let entry = format!(
        "audit_events WHERE action = 'totp.disable' AND target = '{user_id}' \
         AND detail->>'mcp_grants_ended' = '1'"
    );
    assert_eq!(site.count(&entry).await, 1);
}

#[tokio::test]
async fn refusals_are_audited_once_a_minute_per_address_and_reason() {
    let site = site().await;
    let (_, cookie) = site.user("ada", AccessLevel::Write, &[]).await;
    let client_id = site.client().await;
    let code = site.code(&cookie, &client_id).await;
    let held = tokens(&site.exchange(&client_id, &code, &[]).await, &client_id);
    let rows = |action: &str, reason: &str, suppressed: u8| {
        format!(
            "audit_events WHERE action = '{action}' AND outcome = 'denied' \
             AND caller_kind = 'anonymous' AND detail->>'reason' = '{reason}' \
             AND detail->>'suppressed' = '{suppressed}'"
        )
    };

    // No credential at all is how discovery starts, not a refusal.
    let _ = site.request(Method::POST, "/mcp/", &[], "{}").await;
    assert_eq!(site.count("audit_events WHERE outcome = 'denied'").await, 0);

    for _ in 0..3 {
        assert_eq!(
            site.mcp_status("not-a-token").await,
            StatusCode::UNAUTHORIZED
        );
    }
    let (_, admin) = site.user("root", AccessLevel::Admin, &[]).await;
    let _ = site.get("/api/admin/audit", &admin).await;
    assert_eq!(site.count(&rows("read.mcp", "invalid_token", 2)).await, 1);
    site.clock.advance(Duration::minutes(1));
    let _ = site.mcp_status("not-a-token").await;
    assert_eq!(site.count(&rows("read.mcp", "invalid_token", 0)).await, 1);

    // A replayed code, a garbage refresh token and a malformed request.
    assert_refused(
        &site.exchange(&client_id, &code, &[]).await,
        "invalid_grant",
    );
    let garbage = Tokens {
        refresh: "not-a-token".to_owned(),
        ..held.clone()
    };
    assert_refused(&site.refresh(&garbage, &[]).await, "invalid_grant");
    let _ = site.get("/api/admin/audit", &admin).await;
    assert_eq!(site.count(&rows("mcp.token", "invalid_grant", 1)).await, 1);
    let _ = site
        .form("/oauth/token", &[("grant_type", "password")])
        .await;
    assert_eq!(
        site.count(&rows("mcp.token", "unsupported_grant_type", 0))
            .await,
        1
    );
    let leaked = format!(
        "audit_events WHERE concat_ws(' ', target, caller_name, detail::text) \
         ~ '(not-a-token|{code}|{}|{})'",
        held.access, held.refresh
    );
    assert_eq!(site.count(&leaked).await, 0);
}

#[tokio::test]
async fn control_characters_are_refused_and_never_a_server_error() {
    let site = site().await;
    let (_, cookie) = site.user("ada", AccessLevel::Write, &[]).await;
    let client_id = site.client().await;
    for change in [
        ("state", "a\0b"),
        ("state", "a\nb"),
        ("client_id", "mcpc_\0"),
        ("redirect_uri", "http://127.0.0.1:1/callback\0"),
        ("scope", "mcp:read\0"),
    ] {
        let reply = site
            .get(&query(&client_id, MCP_REDIRECT_URI, &[change]), &cookie)
            .await;
        assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{change:?}");
    }
    let held = site.connected(&cookie).await;
    let odd = Tokens {
        client_id: "mcpc_\0".to_owned(),
        ..held.clone()
    };
    assert_refused(&site.refresh(&odd, &[]).await, "invalid_request");
    let reply = site
        .form("/oauth/revoke", &[("token", "t"), ("client_id", "a\0")])
        .await;
    assert_refused(&reply, "invalid_request");
    for body in [
        json!({"redirect_uris": ["https://a.example/cb\0"]}),
        json!({"redirect_uris": [MCP_REDIRECT_URI], "client_uri": "https://a.example/\0"}),
    ] {
        let reply = site.register(body.clone()).await;
        assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{body}");
    }
}

#[tokio::test]
async fn an_expired_access_token_is_refused_without_an_entry() {
    let site = site().await;
    let (_, cookie) = site.user("ada", AccessLevel::Write, &[]).await;
    let held = site.connected(&cookie).await;
    let denied = "audit_events WHERE action = 'read.mcp' AND outcome = 'denied'";

    site.clock.advance(Duration::hours(1));
    assert_eq!(
        site.mcp_status(&held.access).await,
        StatusCode::UNAUTHORIZED
    );
    // Also when the client comes back days later, after maintenance ran.
    site.clock.advance(Duration::days(20));
    site.prune().await;
    assert_eq!(
        site.mcp_status(&held.access).await,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(site.count(denied).await, 0);

    // Revoked, unknown and malformed bearers are still recorded.
    let renewed = tokens(&site.refresh(&held, &[]).await, &held.client_id);
    let pairs = [
        ("token", renewed.access.as_str()),
        ("client_id", renewed.client_id.as_str()),
    ];
    assert_eq!(
        site.form("/oauth/revoke", &pairs).await.status,
        StatusCode::OK
    );
    for (bearer, entries) in [
        (renewed.access.as_str(), 1),
        ("unknown", 2),
        ("not a token ~", 3),
    ] {
        assert_eq!(site.mcp_status(bearer).await, StatusCode::UNAUTHORIZED);
        assert_eq!(site.count(denied).await, entries, "{bearer}");
        site.clock.advance(Duration::minutes(1));
    }
}

#[tokio::test]
async fn a_refused_token_request_names_a_known_client() {
    let site = site().await;
    let (_, cookie) = site.user("ada", AccessLevel::Write, &[]).await;
    let registered = site.client().await;
    let _ = site.get(&query(CIMD_ID, CIMD_REDIRECT, &[]), &cookie).await;
    for (client_id, name) in [
        (registered.as_str(), "'Claude Code'"),
        (CIMD_ID, "'Cursor'"),
        ("mcpc_unknown", "NULL"),
    ] {
        assert_refused(
            &site.exchange(client_id, "no-such-code", &[]).await,
            "invalid_grant",
        );
        let entry = format!(
            "audit_events WHERE action = 'mcp.token' AND client_name IS NOT DISTINCT FROM {name} \
             AND at = TIMESTAMPTZ '{}'",
            site.clock.now().to_rfc3339()
        );
        assert_eq!(site.count(&entry).await, 1, "{client_id}");
        site.clock.advance(Duration::minutes(1));
    }
}

#[test]
fn the_secret_bearing_values_print_nothing() {
    use flakeradar_db::oauth::{CodeExchange, Decided, Issued, Refresh};
    let secret = "s3cr3t-value";
    let text = || secret.to_owned();
    let printed = [
        format!(
            "{:?}",
            Decided {
                redirect_uri: text(),
                state: Some(text()),
                code: Some(text()),
            }
        ),
        format!(
            "{:?}",
            Issued {
                access_token: text(),
                refresh_token: text(),
                read_only: false,
            }
        ),
        format!(
            "{:?}",
            CodeExchange {
                code: secret,
                client_id: secret,
                redirect_uri: secret,
                challenge: secret,
                resource: secret,
                ip: None,
            }
        ),
        format!(
            "{:?}",
            Refresh {
                token: secret,
                client_id: secret,
                write: None,
                resource: secret,
                ip: None,
            }
        ),
    ];
    for value in printed {
        assert!(!value.contains(secret), "{value}");
    }
}

#[tokio::test]
async fn a_grant_made_under_another_public_url_is_neither_exchanged_nor_refreshed() {
    let mut site = site().await;
    let (_, cookie) = site.user("ada", AccessLevel::Write, &[]).await;
    let client_id = site.client().await;
    let code = site.code(&cookie, &client_id).await;
    let held = site.connected(&cookie).await;
    let (moved, _) = app_over(
        &site.db,
        &site.clock,
        &[("FLAKERADAR_PUBLIC_URL", "https://flake.example.com")],
    );
    site.app = moved;

    assert_refused(
        &site.exchange(&client_id, &code, &[]).await,
        "invalid_target",
    );
    assert_refused(&site.refresh(&held, &[]).await, "invalid_target");
}

#[tokio::test]
async fn a_token_request_that_asks_for_the_wrong_thing_says_which() {
    let site = site().await;
    let (_, cookie) = site.user("ada", AccessLevel::Write, &[]).await;
    let client_id = site.client().await;
    let code = site.code(&cookie, &client_id).await;
    assert_refused(
        &site
            .exchange(&client_id, &code, &[("code_verifier", "short")])
            .await,
        "invalid_request",
    );
    assert_refused(
        &site
            .exchange(&client_id, &code, &[("resource", "https://other/mcp/")])
            .await,
        "invalid_target",
    );
    let shown = site
        .get(&query(&client_id, MCP_REDIRECT_URI, &[]), &cookie)
        .await;
    let request_id = field(&shown, "request_id");
    let approved = site.decide(&cookie, &request_id, "approve", true).await;
    let code = parameter(&field(&approved, "redirect_to"), "code").expect("a code");
    let held = tokens(&site.exchange(&client_id, &code, &[]).await, &client_id);
    assert_refused(
        &site.refresh(&held, &[("scope", "admin")]).await,
        "invalid_scope",
    );
    assert_refused(
        &site.refresh(&held, &[("scope", "mcp:write")]).await,
        "invalid_scope",
    );

    for (uri, pairs) in [
        ("/oauth/token", &[("grant_type", "refresh_token")][..]),
        ("/oauth/revoke", &[("token", "t")]),
        ("/oauth/revoke", &[("client_id", "c")]),
        ("/oauth/revoke", &[("token", "t\n"), ("client_id", "c")]),
        (
            "/oauth/revoke",
            &[("token", "t"), ("client_id", "c"), ("token", "u")],
        ),
    ] {
        assert_refused(&site.form(uri, pairs).await, "invalid_request");
    }
    let implicit = json!({"redirect_uris": [MCP_REDIRECT_URI], "response_types": ["token"]});
    let reply = site.register(implicit).await;
    assert_eq!(field(&reply, "error"), "invalid_client_metadata");
}

#[tokio::test]
async fn a_metadata_document_that_cannot_be_used_is_logged_with_its_reason() {
    let site = site().await;
    let (_, cookie) = site.user("ada", AccessLevel::Write, &[]).await;
    let (reply, logged) = CapturedLog::during_call(site.get(
        &query(
            "https://client.example/",
            MCP_REDIRECT_URI,
            &[("scope", "mcp:read")],
        ),
        &cookie,
    ))
    .await;
    assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{}", reply.text());
    assert!(reply.text().contains("metadata document could not be used"));
    let line = logged
        .lines()
        .find(|line| line.contains("a client metadata document was not accepted"))
        .expect("the refused metadata lookup is logged");
    assert!(line.contains("reason="), "{line}");
}

#[tokio::test]
async fn an_authorization_request_out_of_bounds_is_shown() {
    let site = site().await;
    let (_, cookie) = site.user("ada", AccessLevel::Write, &[]).await;
    let client_id = site.client().await;
    let long_id = format!("mcpc_{}", "a".repeat(600));
    let long_state = "s".repeat(2049);
    for (client, change, detail) in [
        (
            long_id.as_str(),
            ("scope", "mcp:read"),
            "client_id is too long",
        ),
        (
            &client_id,
            ("state", long_state.as_str()),
            "state is too long",
        ),
        ("plain-name", ("scope", "mcp:read"), "Unknown client"),
        (
            "https://client.example/",
            ("scope", "mcp:read"),
            "metadata document could not be used",
        ),
    ] {
        let reply = site
            .get(&query(client, MCP_REDIRECT_URI, &[change]), &cookie)
            .await;
        assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{}", reply.text());
        assert!(reply.text().contains(detail), "{}", reply.text());
    }
    // A client_id too long to be one is refused without being looked up.
    assert_refused(
        &site.exchange(&long_id, "no-such-code", &[]).await,
        "invalid_grant",
    );
    assert_eq!(
        site.count("audit_events WHERE action = 'mcp.token' AND client_name IS NULL")
            .await,
        1
    );
}

#[tokio::test]
async fn an_answer_keeps_the_redirect_uris_query_and_invents_no_state() {
    let site = site().await;
    let (_, cookie) = site.user("ada", AccessLevel::Write, &[]).await;
    let redirect = "https://app.example/cb?tenant=1";
    let reply = site.register(json!({"redirect_uris": [redirect]})).await;
    let client_id = field(&reply, "client_id");
    let asked = query(
        &client_id,
        redirect,
        &[("state", ""), ("scope", "mcp:read")],
    );
    let shown = site.get(&asked, &cookie).await;
    assert_eq!(shown.json()["requested"], "read", "{}", shown.text());

    let approved = site
        .decide(&cookie, &field(&shown, "request_id"), "approve", false)
        .await;

    let answer = field(&approved, "redirect_to");
    assert!(
        answer.starts_with("https://app.example/cb?tenant=1&code="),
        "{answer}"
    );
    assert_eq!(parameter(&answer, "state"), None);
}

#[tokio::test]
async fn a_table_full_of_requests_being_decided_asks_to_wait_for_one() {
    let site = site().await;
    let (user_id, _) = site.user("ada", AccessLevel::Write, &[]).await;
    flood(&site, 1000, site.clock.now() - Duration::hours(2)).await;
    site.run(&format!(
        "INSERT INTO oauth_requests (secret_hash, session_id, user_id, client_id, client_name, \
           redirect_uri, code_challenge, resource, write_requested, expires_at) \
         SELECT client_id, 1, {user_id}, client_id, 'flood', 'http://127.0.0.1/', 'c', 'r', FALSE, \
           TIMESTAMPTZ '{}' FROM oauth_clients",
        (site.clock.now() + Duration::minutes(5)).to_rfc3339()
    ))
    .await;

    let full = site
        .register(json!({"redirect_uris": [MCP_REDIRECT_URI]}))
        .await;

    assert_eq!(full.status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(full.header("retry-after").as_deref(), Some("600"));
}

#[tokio::test]
async fn refusals_from_one_ipv6_subnet_share_one_entry() {
    let site = site_with(&[
        ("FLAKERADAR_PUBLIC_URL", MCP_PUBLIC_URL),
        ("FLAKERADAR_TRUSTED_PROXIES", "127.0.0.1"),
    ])
    .await;
    for address in ["2001:db8:1:2::1", "2001:db8:1:2:ffff::9"] {
        let mut request = Request::builder()
            .method(Method::POST)
            .uri("/mcp/")
            .header("authorization", "Bearer unknown")
            .header("x-forwarded-for", address)
            .body(Body::from("{}"))
            .expect("the request builds");
        let proxy = SocketAddr::from(([127, 0, 0, 1], 1));
        let _ = request.extensions_mut().insert(ConnectInfo(proxy));
        let reply = send(&site.app, request).await;
        assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
    }
    let (_, admin) = site.user("root", AccessLevel::Admin, &[]).await;
    let _ = site.get("/api/admin/audit", &admin).await;
    assert_eq!(
        site.count(
            "audit_events WHERE detail->>'source' = '2001:db8:1:2::/64' \
             AND detail->>'suppressed' = '1'"
        )
        .await,
        1
    );
}

#[tokio::test]
async fn a_refusal_stands_when_the_audit_log_cannot_be_written() {
    let site = site().await;
    let (_, cookie) = site.user("ada", AccessLevel::Write, &[]).await;
    let client_id = site.client().await;
    let shown = site
        .get(&query(&client_id, MCP_REDIRECT_URI, &[]), &cookie)
        .await;
    let approved = site
        .decide(&cookie, &field(&shown, "request_id"), "approve", true)
        .await;
    let code = parameter(&field(&approved, "redirect_to"), "code").expect("a code");
    let held = tokens(&site.exchange(&client_id, &code, &[]).await, &client_id);
    site.run("ALTER TABLE audit_events RENAME TO audit_events_gone")
        .await;

    assert_eq!(site.mcp_status("unknown").await, StatusCode::UNAUTHORIZED);
    let written = site
        .tool(
            &held.access,
            "link_issue",
            json!({"test_id": 1, "number": 2}),
        )
        .await;
    assert!(written.contains("cannot write"), "{written}");
}

#[tokio::test]
async fn a_broken_store_is_a_server_error_and_never_a_sign_in() {
    let site = site().await;
    let (_, cookie) = site.user("ada", AccessLevel::Write, &[]).await;
    let held = site.connected(&cookie).await;
    let asked = query(&held.client_id, MCP_REDIRECT_URI, &[]);

    // Values no release writes: the request fails, and nothing is guessed.
    site.run("INSERT INTO user_repos (user_id, repo_name) SELECT id, '' FROM users")
        .await;
    site.run("UPDATE users SET all_repos = FALSE").await;
    assert_eq!(
        site.mcp_status(&held.access).await,
        StatusCode::INTERNAL_SERVER_ERROR
    );
    site.run("ALTER TABLE users DROP CONSTRAINT ck_users_access_level")
        .await;
    site.run("UPDATE users SET access_level = 'root'").await;
    assert_eq!(
        site.mcp_status(&held.access).await,
        StatusCode::INTERNAL_SERVER_ERROR
    );
    site.run("UPDATE users SET access_level = 'write', all_repos = TRUE")
        .await;
    site.run("UPDATE oauth_clients SET redirect_uris = '{}'")
        .await;
    assert_eq!(
        site.get(&asked, &cookie).await.status,
        StatusCode::INTERNAL_SERVER_ERROR
    );
    site.run("ALTER TABLE oauth_tokens RENAME TO oauth_tokens_gone")
        .await;
    assert_eq!(
        site.mcp_status(&held.access).await,
        StatusCode::INTERNAL_SERVER_ERROR
    );
}

#[tokio::test]
async fn a_read_only_grant_renews_as_read_only_and_a_writer_may_ask_for_write() {
    let site = site().await;
    let (_, cookie) = site.user("ada", AccessLevel::Write, &[]).await;
    let held = site.connected(&cookie).await;
    let wide = site.refresh(&held, &[("scope", "mcp:write")]).await;
    assert_eq!(field(&wide, "scope"), "mcp:read mcp:write");
    let client_id = site.client().await;
    let shown = site
        .get(&query(&client_id, MCP_REDIRECT_URI, &[]), &cookie)
        .await;
    let approved = site
        .decide(&cookie, &field(&shown, "request_id"), "approve", true)
        .await;
    let code = parameter(&field(&approved, "redirect_to"), "code").expect("a code");
    let reading = tokens(&site.exchange(&client_id, &code, &[]).await, &client_id);

    let renewed = site.refresh(&reading, &[]).await;

    assert_eq!(field(&renewed, "scope"), "mcp:read");
}

#[tokio::test]
async fn a_parameter_may_repeat_only_as_the_same_resource() {
    let site = site().await;
    let (_, cookie) = site.user("ada", AccessLevel::Write, &[]).await;
    let client_id = site.client().await;
    let asked = query(&client_id, MCP_REDIRECT_URI, &[]);
    for (extra, status) in [
        (format!("resource={RESOURCE}"), StatusCode::OK),
        (
            "resource=https://other/mcp/".to_owned(),
            StatusCode::BAD_REQUEST,
        ),
        ("a%0Ab=1".to_owned(), StatusCode::BAD_REQUEST),
    ] {
        let reply = site.get(&format!("{asked}&{extra}"), &cookie).await;
        assert_eq!(reply.status, status, "{extra}: {}", reply.text());
    }
}

#[tokio::test]
async fn a_session_that_ended_meanwhile_decides_nothing() {
    let site = site().await;
    let (user_id, cookie) = site.user("ada", AccessLevel::Write, &[]).await;
    let client_id = site.client().await;
    let shown = site
        .get(&query(&client_id, MCP_REDIRECT_URI, &[]), &cookie)
        .await;
    let request_id = field(&shown, "request_id");

    // The route checks the session first; this is the session ending just after.
    let decided = flakeradar_db::oauth::decide(
        site.db.connection(),
        flakeradar_db::oauth::Decision {
            request_id: &request_id,
            session_id: i64::MAX,
            user_id,
            approve: true,
            read_only: false,
            ip: None,
        },
        site.clock.now(),
    )
    .await
    .expect("the statements run");

    assert!(decided.is_none(), "{decided:?}");
    assert_eq!(site.count("oauth_grants").await, 0);
}

#[tokio::test]
async fn a_code_for_another_resource_is_refused_and_a_refused_write_survives_a_dead_audit_log() {
    let site = site().await;
    let (_, cookie) = site.user("ada", AccessLevel::Write, &[]).await;
    let client_id = site.client().await;
    let code = site.code(&cookie, &client_id).await;
    // The grant names the resource of an earlier public URL.
    site.run("UPDATE oauth_grants SET resource = 'https://old.example/mcp/'")
        .await;
    let refused = site.exchange(&client_id, &code, &[]).await;
    assert_eq!(
        refused.status,
        StatusCode::BAD_REQUEST,
        "{}",
        refused.text()
    );
    assert_eq!(refused.json()["error"], "invalid_target");

    let held = site.connected(&cookie).await;
    site.run("ALTER TABLE audit_events RENAME TO audit_events_gone")
        .await;
    // Neither a Test nor a Job named: the tool refuses it, and that refusal
    // is the entry that cannot be written.
    let answer = site
        .tool(&held.access, "link_issue", json!({"number": 7}))
        .await;
    assert!(answer.contains("\"isError\":true"), "{answer}");
}

/// Holds the grant rows, waits until `request` queues behind them, removes what
/// it came to spend, and lets it go on.
async fn withdrawn_while_waiting(
    site: &Site,
    request: impl Future<Output = Reply>,
    withdraw: &str,
) -> Reply {
    let holder = site.db.connection().begin().await.expect("a transaction");
    let _ = holder
        .execute_unprepared("SELECT id FROM oauth_grants FOR UPDATE")
        .await
        .expect("the grants are held");
    let change = async {
        wait_until("the token request waits for its grant", || async {
            site.count(
                "pg_stat_activity WHERE datname = current_database() AND wait_event_type = 'Lock'",
            )
            .await
                > 0
        })
        .await;
        let _ = holder
            .execute_unprepared(withdraw)
            .await
            .expect("the row is removed");
        holder.commit().await.expect("the removal commits");
    };
    let (reply, ()) = tokio::join!(request, change);
    reply
}

#[tokio::test]
async fn a_code_or_refresh_token_removed_while_its_request_waits_issues_nothing() {
    let site = site().await;
    let (_, cookie) = site.user("ada", AccessLevel::Write, &[]).await;
    let client_id = site.client().await;
    let code = site.code(&cookie, &client_id).await;
    let exchange = site.exchange(&client_id, &code, &[]);
    let refused = withdrawn_while_waiting(&site, exchange, "DELETE FROM oauth_codes").await;
    assert_eq!(
        refused.status,
        StatusCode::BAD_REQUEST,
        "{}",
        refused.text()
    );
    assert_eq!(refused.json()["error"], "invalid_grant");
    assert_eq!(site.count("oauth_tokens").await, 0);

    let held = site.connected(&cookie).await;
    let refresh = site.refresh(&held, &[]);
    let withdraw = "DELETE FROM oauth_tokens WHERE kind = 'refresh'";
    let refused = withdrawn_while_waiting(&site, refresh, withdraw).await;
    assert_eq!(
        refused.status,
        StatusCode::BAD_REQUEST,
        "{}",
        refused.text()
    );
    assert_eq!(refused.json()["error"], "invalid_grant");
    assert_eq!(site.count("oauth_tokens WHERE kind = 'refresh'").await, 0);
}

#[tokio::test]
async fn a_federated_mcp_connection_stops_at_the_provider_login_age_and_works_after_login() {
    let site = site_with(&[
        ("FLAKERADAR_PUBLIC_URL", MCP_PUBLIC_URL),
        ("FLAKERADAR_OIDC_ISSUER", "https://id.example.com"),
        ("FLAKERADAR_OIDC_CLIENT_ID", "flakeradar"),
        ("FLAKERADAR_OIDC_CLIENT_SECRET", "client-secret"),
        ("FLAKERADAR_OIDC_LOGIN_MAX_AGE_HOURS", "1"),
    ])
    .await;
    let now = site.clock.now();
    let user = db_auth::create_federated_user(
        site.db.connection(),
        &db_auth::NewFederatedUser {
            username: "fed".to_owned(),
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
    .expect("a federated User");
    site.run(&format!(
        "UPDATE users SET last_provider_login_at = '{}' WHERE id = {}",
        now.to_rfc3339(),
        user.id
    ))
    .await;
    let (_id, secret) = db_auth::create_session(site.db.connection(), user.id, now, None, None)
        .await
        .expect("a session");
    let cookie = format!("flakeradar_session={secret}");
    let held = site.connected(&cookie).await;
    assert_eq!(site.mcp_status(&held.access).await, StatusCode::OK);

    // Age the provider login past the configured hour without expiring the token.
    let old = now - Duration::hours(2);
    site.run(&format!(
        "UPDATE users SET last_provider_login_at = '{}' WHERE id = {}",
        old.to_rfc3339(),
        user.id
    ))
    .await;
    let stale = mcp_call(&site.app, &held.access, "tools/list", None, json!({})).await;
    assert_eq!(stale.status, StatusCode::UNAUTHORIZED);
    assert!(stale.header("www-authenticate").is_some());
    assert_eq!(
        site.count(
            "audit_events WHERE action = 'read.mcp' \
             AND detail->>'reason' = 'provider_login_required'"
        )
        .await,
        1
    );
    assert_eq!(
        site.count("audit_events WHERE detail->>'reason' = 'invalid_token'")
            .await,
        0
    );
    assert_eq!(site.count("oauth_grants").await, 1);

    let refused = site.refresh(&held, &[]).await;
    assert_eq!(refused.status, StatusCode::BAD_REQUEST);
    assert_eq!(field(&refused, "error"), "invalid_grant");
    assert!(
        refused
            .text()
            .contains("Sign in through the identity provider again"),
        "{}",
        refused.text()
    );
    assert_eq!(site.count("oauth_grants").await, 1);
    assert_eq!(
        site.count("oauth_tokens WHERE used_at IS NOT NULL").await,
        0,
        "a stale refresh consumes nothing"
    );
    assert_eq!(
        site.count("audit_events WHERE detail->>'reason' = 'refresh_reuse'")
            .await,
        0
    );

    // A fresh provider login restores the same connection and refresh token.
    site.run(&format!(
        "UPDATE users SET last_provider_login_at = '{}' WHERE id = {}",
        now.to_rfc3339(),
        user.id
    ))
    .await;
    assert_eq!(site.mcp_status(&held.access).await, StatusCode::OK);
    let renewed = site.refresh(&held, &[]).await;
    assert_eq!(renewed.status, StatusCode::OK, "{}", renewed.text());
}
