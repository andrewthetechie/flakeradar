//! Signing in, 2FA, sessions and the account routes, driven over HTTP.

// Rust guideline compliant 2026-07-21

#![expect(
    clippy::expect_used,
    reason = "a test fails loudly when a fixture or an answer is not what it should be"
)]

use std::alloc::{GlobalAlloc, Layout, System};
use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use altcha::{Challenge, Payload, SolveChallengeOptions, solve_challenge};
use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Method, Request, StatusCode};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use chrono::{DateTime, Duration, FixedOffset};
use flakeradar::app::{AppState, build_app};
use flakeradar::login_guard::Key;
use flakeradar::routes::account::{CodeBody, CurrentPasswordBody, PasswordBody};
use flakeradar::routes::login::{LoginBody, SecondStepBody};
use flakeradar::server::Server;
use flakeradar::settings::Settings;
use flakeradar_core::account::{LoginOut, MeOut};
use flakeradar_core::auth::{AccessLevel, Caller, UserOut};
use flakeradar_db::auth::{self as db_auth, NewUser};
use flakeradar_db::clock::Clock;
use flakeradar_test_support::{CapturedLog, FIXTURE_INSTANT, Reply, TestDb, send, settings};
use sea_orm::{ConnectionTrait as _, TransactionTrait as _};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use totp_rs::{Builder, Secret};

const PASSWORD: &str = "correct-horse-1!";
const NEW_PASSWORD: &str = "battery-staple-2!";
const ORIGIN: &str = "http://localhost:5173";
const HOST: &str = "localhost:5173";
const SECURE_ORIGIN: &str = "https://flake.example.com";
const KEY_A: &str = "QUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUE=";
const KEY_B: &str = "QkJCQkJCQkJCQkJCQkJCQkJCQkJCQkJCQkJCQkJCQkI=";

/// When set, an allocation larger than [`FAIL_LARGE_ALLOCATIONS_AT`] fails.
static FAIL_LARGE_ALLOCATIONS: AtomicBool = AtomicBool::new(false);

/// The allocation size the out-of-memory test refuses while its guard is held.
const FAIL_LARGE_ALLOCATIONS_AT: usize = 1024 * 1024 * 1024;

/// The system allocator with a switch that fails an oversized allocation.
struct TestAllocator;

// SAFETY: every call forwards to the system allocator with the layout it was
// given, after the test's size check.
unsafe impl GlobalAlloc for TestAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if FAIL_LARGE_ALLOCATIONS.load(Ordering::SeqCst)
            && layout.size() > FAIL_LARGE_ALLOCATIONS_AT
        {
            return std::ptr::null_mut();
        }
        // SAFETY: the caller upholds `GlobalAlloc`'s contract for `layout`.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: `ptr` came from `System.alloc` or `System.alloc_zeroed` with
        // this `layout`.
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: TestAllocator = TestAllocator;

/// Makes the test allocator refuse a 4 TiB allocation until dropped.
struct FailLargeAllocations;

impl FailLargeAllocations {
    fn start() -> Self {
        FAIL_LARGE_ALLOCATIONS.store(true, Ordering::SeqCst);
        Self
    }
}

impl Drop for FailLargeAllocations {
    fn drop(&mut self) {
        FAIL_LARGE_ALLOCATIONS.store(false, Ordering::SeqCst);
    }
}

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

/// One instance over one database.
struct Site {
    db: TestDb,
    clock: StepClock,
    app: Router,
    /// The `Origin` a browser on this instance sends.
    origin: &'static str,
}

fn app_over(db: &TestDb, clock: &StepClock, pairs: &[(&str, &str)]) -> Router {
    let state = AppState::new(db.connection().clone(), Arc::new(settings(pairs)))
        .expect("the app state builds")
        .with_clock(Arc::new(clock.clone()))
        .with_captcha_work(10, 30);
    build_app(state)
}

async fn site(pairs: &[(&str, &str)]) -> Site {
    let db = TestDb::new().await.expect("a test database");
    let clock = StepClock::new();
    let app = app_over(&db, &clock, pairs);
    let public = pairs
        .iter()
        .any(|(name, _)| *name == "FLAKERADAR_PUBLIC_URL");
    let origin = if public { SECURE_ORIGIN } else { ORIGIN };
    Site {
        db,
        clock,
        app,
        origin,
    }
}

impl Site {
    async fn user(&self, name: &str, access: AccessLevel, must_change: bool) -> UserOut {
        let new = NewUser {
            username: name.to_owned(),
            password: PASSWORD.to_owned(),
            access_level: access,
            all_repos: true,
            repos: Vec::new(),
            must_change_password: must_change,
            created_by: "test".to_owned(),
        };
        db_auth::create_user(
            self.db.connection(),
            &new,
            &Caller::cli(),
            None,
            self.clock.now(),
        )
        .await
        .expect("the User is created")
    }

    async fn count(&self, sql: &str) -> i64 {
        let row = self
            .db
            .connection()
            .query_one_raw(sea_orm::Statement::from_string(
                sea_orm::DbBackend::Postgres,
                format!("SELECT count(*) AS total FROM {sql}"),
            ))
            .await
            .expect("the count runs")
            .expect("one row");
        row.try_get("", "total").expect("a total")
    }

    async fn send(
        &self,
        method: Method,
        uri: &str,
        cookie: Option<&str>,
        body: Option<Value>,
    ) -> Reply {
        call_at(&self.app, self.origin, method, uri, cookie, body).await
    }

    async fn post(&self, uri: &str, cookie: Option<&str>, body: Value) -> Reply {
        self.send(Method::POST, uri, cookie, Some(body)).await
    }

    async fn get(&self, uri: &str, cookie: Option<&str>) -> Reply {
        self.send(Method::GET, uri, cookie, None).await
    }

    async fn login(&self, name: &str, password: &str) -> Reply {
        self.post(
            "/api/auth/login",
            None,
            json!({"username": name, "password": password}),
        )
        .await
    }

    /// Signs in a User without 2FA and answers the Cookie header.
    async fn signed_in(&self, name: &str) -> String {
        let reply = self.login(name, PASSWORD).await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
        cookie_of(&reply)
    }

    /// The code an authenticator shows now for `secret`.
    fn code(&self, secret: &str) -> String {
        let secret = Secret::try_from_base32(secret).expect("base32");
        let totp = Builder::new()
            .with_secret(secret)
            .build()
            .expect("a generator");
        let seconds = u64::try_from(self.clock.now().timestamp()).expect("after 1970");
        totp.generate(seconds).to_string()
    }

    /// Turns 2FA on for the User behind `cookie`; answers secret and codes.
    ///
    /// The clock moves past the confirming code's step, so the next code works.
    async fn enroll(&self, cookie: &str) -> (String, Vec<String>) {
        let reply = self
            .post(
                "/api/account/totp/start",
                Some(cookie),
                json!({"current_password": PASSWORD}),
            )
            .await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
        let body = reply.json();
        let secret = text_of(&body, "secret");
        assert!(
            text_of(&body, "otpauth_uri").starts_with("otpauth://totp/"),
            "an otpauth URI"
        );
        assert!(text_of(&body, "qr_svg").starts_with("<svg "), "an SVG");
        let reply = self
            .post(
                "/api/account/totp/confirm",
                Some(cookie),
                json!({"code": self.code(&secret)}),
            )
            .await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
        let codes = reply
            .json()
            .get("recovery_codes")
            .and_then(Value::as_array)
            .expect("codes")
            .iter()
            .map(|code| code.as_str().expect("a code").to_owned())
            .collect();
        self.clock.advance(Duration::seconds(90));
        (secret, codes)
    }

    async fn ticket(&self, name: &str) -> String {
        let reply = self.login(name, PASSWORD).await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
        assert_eq!(
            text_of(&reply.json(), "status"),
            "totp_required",
            "a code is needed"
        );
        assert!(reply.header("set-cookie").is_none(), "no session yet");
        text_of(&reply.json(), "ticket")
    }

    async fn second(&self, body: Value) -> Reply {
        self.post("/api/auth/login/totp", None, body).await
    }
}

/// One string field of a JSON answer.
fn text_of(body: &Value, field: &str) -> String {
    body.get(field)
        .and_then(Value::as_str)
        .expect("a string field")
        .to_owned()
}

/// A JSON request as the client at `peer` would send it.
async fn from(app: &Router, peer: &str, method: Method, uri: &str, body: Value) -> Reply {
    let peer: SocketAddr = format!("{peer}:40000").parse().expect("an address");
    let request = Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", "application/json")
        .extension(ConnectInfo(peer))
        .body(Body::from(body.to_string()))
        .expect("the request builds");
    send(app, request).await
}

async fn call(
    app: &Router,
    method: Method,
    uri: &str,
    cookie: Option<&str>,
    body: Option<Value>,
) -> Reply {
    call_at(app, ORIGIN, method, uri, cookie, body).await
}

async fn call_at(
    app: &Router,
    origin: &str,
    method: Method,
    uri: &str,
    cookie: Option<&str>,
    body: Option<Value>,
) -> Reply {
    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .header("host", HOST)
        .header("origin", origin)
        .header("user-agent", "auth-login-test");
    if let Some(cookie) = cookie {
        builder = builder.header("cookie", cookie);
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

fn cookie_of(reply: &Reply) -> String {
    let header = reply.header("set-cookie").expect("a cookie is set");
    header.split(';').next().expect("a pair").to_owned()
}

#[tokio::test]
async fn state_names_setup_the_user_and_what_the_instance_offers() {
    let site = site(&[]).await;
    let reply = site.get("/api/auth/state", None).await;
    assert_eq!(
        reply.json(),
        json!({"setup_required": true, "user": null, "totp_available": false,
               "captcha_available": false, "provider": null, "telemetry": false})
    );
    site.user("Root", AccessLevel::Admin, false).await;
    site.user("reader", AccessLevel::Read, false).await;
    let admin = site.signed_in("root").await;
    let state = site.get("/api/auth/state", Some(&admin)).await.json();
    assert_eq!(state["setup_required"], false);
    assert_eq!(state["user"]["username"], "Root");
    assert_eq!(state["warnings"], json!([]));
    let reader = site.signed_in("reader").await;
    let state = site.get("/api/auth/state", Some(&reader)).await.json();
    assert_eq!(state.get("warnings"), None, "warnings are for admins");
    let state = site
        .get("/api/auth/state", Some("flakeradar_session=stale"))
        .await;
    assert_eq!(state.status, StatusCode::OK);
    assert_eq!(state.json()["user"], Value::Null);
}

#[tokio::test]
async fn a_login_sets_a_fresh_session_cookie_and_logout_ends_it() {
    let site = site(&[]).await;
    site.user("Ada", AccessLevel::Write, false).await;
    let reply = site.login("ADA", PASSWORD).await;
    assert_eq!(reply.json()["status"], "ok");
    assert_eq!(reply.json()["user"]["username"], "Ada");
    let header = reply.header("set-cookie").expect("a cookie");
    assert!(header.starts_with("flakeradar_session="), "{header}");
    assert!(
        header.ends_with("; HttpOnly; SameSite=Lax; Path=/; Max-Age=2592000"),
        "{header}"
    );
    let first = cookie_of(&reply);
    assert_eq!(site.count("users WHERE last_login_at IS NOT NULL").await, 1);

    let reply = site
        .post(
            "/api/auth/login",
            Some(&first),
            json!({"username": "ada", "password": PASSWORD}),
        )
        .await;
    let second = cookie_of(&reply);
    assert_ne!(first, second, "a new session id at every login");
    assert_eq!(site.count("sessions").await, 1, "the old one ended");

    let reply = site
        .send(Method::POST, "/api/auth/logout", Some(&second), None)
        .await;
    assert_eq!(reply.status, StatusCode::NO_CONTENT);
    assert!(
        reply
            .header("set-cookie")
            .is_some_and(|c| c.contains("Max-Age=0")),
        "the cookie is cleared"
    );
    assert_eq!(site.count("sessions").await, 0);
    assert_eq!(site.count("audit_events WHERE action = 'logout'").await, 1);
    let reply = site
        .send(Method::POST, "/api/auth/logout", None, None)
        .await;
    assert_eq!(reply.status, StatusCode::NO_CONTENT);

    let third = site.signed_in("ada").await;
    let request = Request::builder()
        .method(Method::POST)
        .uri("/api/auth/logout")
        .header("cookie", &third)
        .body(Body::empty())
        .expect("the request builds");
    assert_eq!(send(&site.app, request).await.status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn an_https_instance_sets_a_secure_host_cookie() {
    let site = site(&[("FLAKERADAR_PUBLIC_URL", SECURE_ORIGIN)]).await;
    site.user("ada", AccessLevel::Read, false).await;
    let header = site
        .login("ada", PASSWORD)
        .await
        .header("set-cookie")
        .expect("a cookie");
    assert!(header.starts_with("__Host-flakeradar_session="), "{header}");
    assert!(header.ends_with("; Secure"), "{header}");
}

#[tokio::test]
async fn a_mixed_case_or_default_port_public_url_is_https_everywhere() {
    for url in [
        "HTTPS://Flake.Example.com",
        "https://flake.example.com:443",
        "HTTPS://Flake.Example.com:443",
    ] {
        let site = site(&[("FLAKERADAR_PUBLIC_URL", url)]).await;
        site.user("ada", AccessLevel::Read, false).await;
        let reply = site.login("ada", PASSWORD).await;
        assert_eq!(reply.status, StatusCode::OK, "{url}: {}", reply.text());
        let header = reply.header("set-cookie").expect("a cookie");
        assert!(
            header.starts_with("__Host-flakeradar_session="),
            "{url}: {header}"
        );
        assert!(header.ends_with("; Secure"), "{url}: {header}");
        let state = site.get("/api/auth/state", None).await.json();
        assert_eq!(state["captcha_available"], true, "{url}");
        for attempt in 1..=3 {
            let refused = site.login("ada", "wrong-password-1!").await;
            assert_eq!(refused.status, StatusCode::UNAUTHORIZED, "{url}");
            assert_eq!(refused.json()["captcha_required"], attempt == 3, "{url}");
        }
        let challenged = site.login("ada", PASSWORD).await;
        assert_eq!(challenged.status, StatusCode::UNAUTHORIZED, "{url}");
        assert_eq!(challenged.json()["captcha_required"], true, "{url}");
    }
}

#[tokio::test]
async fn unknown_wrong_and_disabled_answer_alike_and_are_audited_without_secrets() {
    let site = site(&[]).await;
    site.user("ada", AccessLevel::Read, false).await;
    let gone = site.user("gone", AccessLevel::Read, false).await;
    db_auth::disable_user(
        site.db.connection(),
        gone.id,
        &Caller::cli(),
        None,
        site.clock.now(),
    )
    .await
    .expect("disabled");
    let long_name = "n".repeat(300);
    let attempts = [
        ("nobody", PASSWORD),
        ("ada", "not-the-password-9!"),
        ("gone", PASSWORD),
        (long_name.as_str(), PASSWORD),
        ("nul\u{0}name", PASSWORD),
    ];
    for (name, password) in attempts {
        let reply = site.login(name, password).await;
        assert_eq!(reply.status, StatusCode::UNAUTHORIZED, "{name}");
        assert_eq!(
            reply.json(),
            json!({"detail": "Invalid username or password", "captcha_required": false})
        );
    }
    assert_eq!(site.count("audit_events WHERE action = 'login'").await, 5);
    assert_eq!(
        site.count("audit_events WHERE caller_kind = 'anonymous' AND length(caller_name) <= 100")
            .await,
        3
    );
    assert_eq!(
        site.count("audit_events WHERE outcome = 'denied' AND caller_name = 'gone'")
            .await,
        1
    );
    assert_eq!(
        site.count("audit_events a WHERE a::text LIKE '%horse%' OR a::text LIKE '%password-9%'")
            .await,
        0
    );
}

#[tokio::test]
async fn refused_bodies_never_echo_and_long_passwords_are_not_hashed() {
    let site = site(&[]).await;
    site.user("ada", AccessLevel::Read, false).await;
    let reply = site.login("ada", &"p".repeat(1025)).await;
    assert_eq!(reply.status, StatusCode::UNPROCESSABLE_ENTITY);
    let reply = site
        .post(
            "/api/auth/login",
            None,
            json!({"username": "ada", "password": 12345}),
        )
        .await;
    assert_eq!(reply.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(!reply.text().contains("12345"), "{}", reply.text());
    let request = Request::builder()
        .method(Method::POST)
        .uri("/api/auth/login")
        .header("content-type", "text/plain")
        .body(Body::from("password=hunter2"))
        .expect("the request builds");
    let reply = send(&site.app, request).await;
    assert_eq!(reply.status, StatusCode::UNSUPPORTED_MEDIA_TYPE);
    assert!(!reply.text().contains("hunter2"));
    let request = Request::builder()
        .method(Method::POST)
        .uri("/api/auth/login")
        .header("content-type", "application/json")
        .header("origin", "https://elsewhere.example")
        .body(Body::from(
            json!({"username": "ada", "password": PASSWORD}).to_string(),
        ))
        .expect("the request builds");
    assert_eq!(send(&site.app, request).await.status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn repeated_attempts_are_slowed_and_the_first_refusal_is_audited() {
    let site = site(&[]).await;
    site.user("ada", AccessLevel::Read, false).await;
    for _ in 0..10 {
        let reply = site.login("ada", "wrong-password-1!").await;
        assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
    }
    for _ in 0..2 {
        let reply = site.login("Ada", PASSWORD).await;
        assert_eq!(reply.status, StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(reply.header("retry-after").as_deref(), Some("30"));
    }
    assert_eq!(
        site.count("audit_events WHERE detail->>'reason' = 'throttled'")
            .await,
        1
    );
    site.clock.advance(Duration::seconds(30));
    assert_eq!(site.login("ada", PASSWORD).await.status, StatusCode::OK);
}

#[tokio::test]
async fn one_address_is_limited_across_usernames() {
    let site = site(&[]).await;
    for index in 0..30 {
        let reply = site.login(&format!("name{index}"), PASSWORD).await;
        assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
    }
    let reply = site.login("another", PASSWORD).await;
    assert_eq!(reply.status, StatusCode::TOO_MANY_REQUESTS);
}

const ATTACKER: &str = "198.51.100.66";
const OWNER: &str = "203.0.113.5";

#[tokio::test]
async fn one_address_cannot_stop_a_login_from_another_over_http() {
    let site = site(&[]).await;
    site.user("ada", AccessLevel::Read, false).await;
    let attempt = |peer, password: &str| {
        let body = json!({"username": "ada", "password": password});
        from(&site.app, peer, Method::POST, "/api/auth/login", body)
    };
    let mut last = StatusCode::OK;
    for _ in 0..12 {
        last = attempt(ATTACKER, "wrong-password-1!").await.status;
    }
    assert_eq!(last, StatusCode::TOO_MANY_REQUESTS, "the attacker is held");
    let reply = attempt(OWNER, PASSWORD).await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
}

#[tokio::test]
async fn one_address_cannot_stop_a_login_from_another_over_https() {
    let site = site(&[("FLAKERADAR_PUBLIC_URL", SECURE_ORIGIN)]).await;
    site.user("ada", AccessLevel::Read, false).await;
    let attempt = |peer, body| from(&site.app, peer, Method::POST, "/api/auth/login", body);
    let wrong = json!({"username": "ada", "password": "wrong-password-1!"});
    for _ in 0..12 {
        let _ = attempt(ATTACKER, wrong.clone()).await;
    }
    assert_eq!(
        attempt(ATTACKER, wrong).await.status,
        StatusCode::TOO_MANY_REQUESTS
    );
    let plain = json!({"username": "ada", "password": PASSWORD});
    let reply = attempt(OWNER, plain).await;
    assert_eq!(reply.json()["captcha_required"], true, "{}", reply.text());
    let body = json!({"username": "ada", "password": PASSWORD, "captcha": solved(&site).await});
    let reply = attempt(OWNER, body).await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
}

#[tokio::test]
async fn the_second_step_and_account_routes_have_their_own_limits() {
    let site = site(&[("FLAKERADAR_ENCRYPTION_KEY", KEY_A)]).await;
    site.user("ada", AccessLevel::Read, false).await;
    let cookie = site.signed_in("ada").await;
    let (_, codes) = site.enroll(&cookie).await;
    let ticket = site.ticket("ada").await;
    for _ in 0..12 {
        let _ = site.login("ada", "wrong-password-1!").await;
    }
    let reply = site.login("ada", PASSWORD).await;
    assert_eq!(reply.status, StatusCode::TOO_MANY_REQUESTS);
    let reply = site
        .second(json!({"ticket": ticket, "recovery_code": codes.first()}))
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    let reply = site
        .post(
            "/api/account/password",
            Some(&cookie),
            json!({"current_password": PASSWORD, "new_password": NEW_PASSWORD}),
        )
        .await;
    assert_eq!(reply.status, StatusCode::NO_CONTENT, "{}", reply.text());
    let reply = site.login("ada", NEW_PASSWORD).await;
    assert_eq!(reply.status, StatusCode::TOO_MANY_REQUESTS);
}

#[tokio::test]
async fn twenty_wrong_codes_block_codes_but_not_recovery_codes() {
    let site = site(&[("FLAKERADAR_ENCRYPTION_KEY", KEY_A)]).await;
    site.user("Root", AccessLevel::Admin, false).await;
    let ada = site.user("ada", AccessLevel::Read, false).await;
    let cookie = site.signed_in("ada").await;
    let (secret, codes) = site.enroll(&cookie).await;
    let admin = site.signed_in("root").await;
    let item = format!("/api/admin/users/{}", ada.id);
    let blocked =
        async || site.get(&item, Some(&admin)).await.json()["second_factor_blocked"] == true;

    // Spread over time, so only the stored budget can stop them.
    for wrong in 0..20 {
        assert!(!blocked().await, "after {wrong}");
        site.clock.advance(Duration::minutes(5));
        let ticket = site.ticket("ada").await;
        let reply = site.second(json!({"ticket": ticket, "code": "x"})).await;
        assert_eq!(reply.json()["detail"], "Invalid code", "{wrong}");
    }
    assert!(blocked().await);
    let list = site.get("/api/admin/users", Some(&admin)).await.json();
    let flags: Vec<_> = list["items"]
        .as_array()
        .expect("items")
        .iter()
        .map(|user| user["second_factor_blocked"] == true)
        .collect();
    assert_eq!(flags.iter().filter(|flag| **flag).count(), 1);

    for _ in 0..2 {
        site.clock.advance(Duration::minutes(5));
        let ticket = site.ticket("ada").await;
        let right = json!({"ticket": ticket, "code": site.code(&secret)});
        let reply = site.second(right).await;
        assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
        assert!(reply.text().contains("recovery code"), "{}", reply.text());
    }
    assert_eq!(
        site.count("audit_events WHERE action = 'totp.blocked'")
            .await,
        1
    );
    assert_eq!(
        site.get("/api/account/sessions", Some(&cookie))
            .await
            .status,
        StatusCode::OK,
        "open sessions keep working"
    );
    let ticket = site.ticket("ada").await;
    let recovery = json!({"ticket": ticket, "recovery_code": codes.first()});
    assert_eq!(site.second(recovery).await.status, StatusCode::OK);

    site.clock.advance(Duration::hours(24));
    let admin = site.signed_in("root").await;
    let reply = site.get(&item, Some(&admin)).await.json();
    assert_eq!(reply["second_factor_blocked"], false, "the window passed");
    let ticket = site.ticket("ada").await;
    let right = json!({"ticket": ticket, "code": site.code(&secret)});
    assert_eq!(site.second(right).await.status, StatusCode::OK);
}

#[tokio::test]
async fn an_admin_reset_lifts_a_block() {
    let site = site(&[("FLAKERADAR_ENCRYPTION_KEY", KEY_A)]).await;
    site.user("Root", AccessLevel::Admin, false).await;
    let ada = site.user("ada", AccessLevel::Read, false).await;
    let cookie = site.signed_in("ada").await;
    let _ = site.enroll(&cookie).await;
    let admin = site.signed_in("root").await;
    for _ in 0..19 {
        site.clock.advance(Duration::minutes(5));
        let ticket = site.ticket("ada").await;
        let _ = site.second(json!({"ticket": ticket, "code": "x"})).await;
    }
    // Two requests race for the last guess; only one is checked.
    site.clock.advance(Duration::minutes(5));
    let (first, second) = (site.ticket("ada").await, site.ticket("ada").await);
    let _ = tokio::join!(
        site.second(json!({"ticket": first, "code": "x"})),
        site.second(json!({"ticket": second, "code": "x"})),
    );
    assert_eq!(site.count("totp_failures").await, 20);
    let reset = format!("/api/admin/users/{}/totp/reset", ada.id);
    let reply = site.send(Method::POST, &reset, Some(&admin), None).await;
    assert_eq!(reply.status, StatusCode::NO_CONTENT);
    assert_eq!(site.count("totp_failures").await, 0);
}

#[tokio::test]
async fn captcha_challenges_are_limited_by_address() {
    let site = site(&[]).await;
    let challenge = |peer| {
        from(
            &site.app,
            peer,
            Method::GET,
            "/api/auth/captcha",
            Value::Null,
        )
    };
    for _ in 0..30 {
        assert_eq!(challenge(ATTACKER).await.status, StatusCode::OK);
    }
    let reply = challenge(ATTACKER).await;
    assert_eq!(reply.status, StatusCode::TOO_MANY_REQUESTS);
    assert!(reply.header("retry-after").is_some());
    assert_eq!(challenge(OWNER).await.status, StatusCode::OK);
}

#[tokio::test]
async fn a_full_work_queue_answers_503_with_retry_after() {
    let db = TestDb::new().await.expect("a test database");
    let state = AppState::new(db.connection().clone(), Arc::new(settings(&[])))
        .expect("the app state builds")
        .with_sign_in_capacity(0);
    let app = build_app(state);
    let login = json!({"username": "ada", "password": PASSWORD});
    for (method, uri, body) in [
        (Method::POST, "/api/auth/login", login),
        (Method::GET, "/api/auth/captcha", Value::Null),
    ] {
        let reply = from(&app, OWNER, method, uri, body).await;
        assert_eq!(reply.status, StatusCode::SERVICE_UNAVAILABLE, "{uri}");
        assert_eq!(reply.header("retry-after").as_deref(), Some("1"), "{uri}");
    }
}

/// A sign-in request with exactly these headers.
fn sign_in_request(peer: &str, headers: &[(&str, &str)], body: &Value) -> Request<Body> {
    let peer: SocketAddr = format!("{peer}:40000").parse().expect("an address");
    let mut builder = Request::builder()
        .method(Method::POST)
        .uri("/api/auth/login")
        .header("content-type", "application/json")
        .extension(ConnectInfo(peer));
    for (name, value) in headers {
        builder = builder.header(*name, *value);
    }
    builder
        .body(Body::from(body.to_string()))
        .expect("the request builds")
}

#[tokio::test]
async fn each_mode_reads_only_its_own_cookie_name() {
    for (pairs, own, other) in [
        (
            &[("FLAKERADAR_PUBLIC_URL", SECURE_ORIGIN)][..],
            "__Host-flakeradar_session",
            "flakeradar_session",
        ),
        (&[], "flakeradar_session", "__Host-flakeradar_session"),
    ] {
        let site = site(pairs).await;
        site.user("ada", AccessLevel::Read, false).await;
        let cookie = site.signed_in("ada").await;
        let (name, secret) = cookie.split_once('=').expect("a pair");
        assert_eq!(name, own);
        let wrong = format!("{other}={secret}");
        let state = site.get("/api/auth/state", Some(&wrong)).await.json();
        assert_eq!(state["user"], Value::Null, "{other} under {own}");
        let reply = site.get("/api/account/sessions", Some(&wrong)).await;
        assert_eq!(reply.status, StatusCode::UNAUTHORIZED, "{other}");
        // The other name sent first does not shadow the real cookie.
        let both = format!("{other}=planted; {cookie}");
        let reply = site.get("/api/account/sessions", Some(&both)).await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    }
}

#[tokio::test]
async fn an_https_instance_refuses_a_plain_http_origin_at_sign_in() {
    let site = site(&[("FLAKERADAR_PUBLIC_URL", SECURE_ORIGIN)]).await;
    site.user("ada", AccessLevel::Read, false).await;
    let body = json!({"username": "ada", "password": PASSWORD});
    let status = |origin: &'static str| {
        let headers = [("host", "flake.example.com"), ("origin", origin)];
        send(&site.app, sign_in_request(OWNER, &headers, &body))
    };
    assert_eq!(
        status("http://flake.example.com").await.status,
        StatusCode::FORBIDDEN
    );
    assert_eq!(status(SECURE_ORIGIN).await.status, StatusCode::OK);
}

#[tokio::test]
async fn a_forwarded_address_with_a_port_is_the_client() {
    let site = site(&[("FLAKERADAR_TRUSTED_PROXIES", "10.0.0.1")]).await;
    site.user("ada", AccessLevel::Read, false).await;
    let body = json!({"username": "ada", "password": "wrong-password-1!"});
    for (forwarded, seen) in [
        ("192.0.2.1, 198.51.100.66:5000", "198.51.100.66"),
        ("192.0.2.2, [2001:db8::7]:5000", "2001:db8::7"),
        // Nothing left of an unreadable entry is believed.
        ("192.0.2.3, unknown", "10.0.0.1"),
    ] {
        let headers = [("x-forwarded-for", forwarded)];
        let reply = send(&site.app, sign_in_request("10.0.0.1", &headers, &body)).await;
        assert_eq!(reply.status, StatusCode::UNAUTHORIZED, "{forwarded}");
        let found = format!("audit_events WHERE action = 'login' AND ip = '{seen}'");
        assert_eq!(site.count(&found).await, 1, "{forwarded}");
    }
}

/// A real server on a loopback socket, stopped when dropped.
struct RawServer {
    address: SocketAddr,
    stop: Option<tokio::sync::oneshot::Sender<()>>,
    serving: tokio::task::JoinHandle<anyhow::Result<()>>,
}

impl RawServer {
    async fn start(db: &TestDb) -> Self {
        let server = Server::start(settings(&[
            ("FLAKERADAR_DATABASE_URL", db.url()),
            ("FLAKERADAR_HOST", "127.0.0.1"),
            ("FLAKERADAR_PORT", "0"),
            ("FLAKERADAR_TRUSTED_PROXIES", "127.0.0.1"),
        ]))
        .await
        .expect("the real server starts on the loopback port");
        let address = server.local_addr();
        let (stop, stopped) = tokio::sync::oneshot::channel();
        let serving = tokio::spawn(server.serve(async move {
            let _ = stopped.await;
        }));
        Self {
            address,
            stop: Some(stop),
            serving,
        }
    }

    async fn login_with_forwarded(&self, lines: &[&[u8]]) -> (u16, String) {
        let body = r#"{"username":"ada","password":"wrong-password-1!"}"#;
        let mut request = Vec::new();
        request.extend_from_slice(b"POST /api/auth/login HTTP/1.1\r\n");
        request.extend_from_slice(format!("Host: {}\r\n", self.address).as_bytes());
        request.extend_from_slice(b"Content-Type: application/json\r\n");
        request.extend_from_slice(format!("Content-Length: {}\r\n", body.len()).as_bytes());
        request.extend_from_slice(b"Connection: close\r\n");
        for line in lines {
            request.extend_from_slice(b"X-Forwarded-For: ");
            request.extend_from_slice(line);
            request.extend_from_slice(b"\r\n");
        }
        request.extend_from_slice(b"\r\n");
        request.extend_from_slice(body.as_bytes());

        let mut stream = tokio::net::TcpStream::connect(self.address)
            .await
            .expect("the loopback socket connects");
        stream
            .write_all(&request)
            .await
            .expect("the raw request writes");
        let mut response = Vec::new();
        stream
            .read_to_end(&mut response)
            .await
            .expect("the response reads");
        let text = String::from_utf8_lossy(&response).into_owned();
        let status = text
            .lines()
            .next()
            .and_then(|line| line.split_whitespace().nth(1))
            .and_then(|code| code.parse::<u16>().ok())
            .unwrap_or(0);
        (status, text)
    }

    async fn stop(mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        self.serving
            .await
            .expect("the serving task ends")
            .expect("the server stops cleanly");
    }
}

async fn newest_login_ip(db: &TestDb, after_id: i64) -> Option<String> {
    let row = db
        .connection()
        .query_one_raw(sea_orm::Statement::from_sql_and_values(
            sea_orm::DbBackend::Postgres,
            "SELECT ip FROM audit_events \
              WHERE id > $1 AND action = 'login' \
              ORDER BY id DESC LIMIT 1",
            [sea_orm::Value::from(after_id)],
        ))
        .await
        .expect("the newest login Audit entry reads");
    row.and_then(|row| row.try_get::<Option<String>>("", "ip").expect("an ip"))
}

async fn newest_audit_id(db: &TestDb) -> i64 {
    let row = db
        .connection()
        .query_one_raw(sea_orm::Statement::from_string(
            sea_orm::DbBackend::Postgres,
            "SELECT COALESCE(MAX(id), 0)::bigint AS id FROM audit_events".to_owned(),
        ))
        .await
        .expect("the Audit log's largest id reads")
        .expect("one aggregate row");
    row.try_get::<i64>("", "id").expect("an id")
}

/// A non-UTF-8 forwarded header does not let an earlier line become the client
/// address. An unreadable line stops the scan and the peer address remains.
#[tokio::test]
async fn a_non_utf8_forwarded_value_keeps_the_peer_address() {
    let db = TestDb::new().await.expect("a test database");
    db_auth::create_user(
        db.connection(),
        &NewUser {
            username: "ada".to_owned(),
            password: PASSWORD.to_owned(),
            access_level: AccessLevel::Read,
            all_repos: true,
            repos: Vec::new(),
            must_change_password: false,
            created_by: "test".to_owned(),
        },
        &Caller::cli(),
        None,
        FIXTURE_INSTANT.fixed_offset(),
    )
    .await
    .expect("the test User is created");
    let server = RawServer::start(&db).await;

    let fake = b"198.51.100.7" as &[u8];
    let real = b"203.0.113.9" as &[u8];
    let cases: [(&str, Vec<&[u8]>, &str); 3] = [
        ("case 1", vec![fake, b"\xFF, 203.0.113.9"], "127.0.0.1"),
        (
            "case 2",
            vec![b"198.51.100.7, \xFF, 203.0.113.9"],
            "127.0.0.1",
        ),
        ("case 3", vec![fake, b"\xFF", real], "203.0.113.9"),
    ];
    let mut observed = Vec::new();
    for (name, lines, expected) in cases {
        let before = newest_audit_id(&db).await;
        let (status, response) = server.login_with_forwarded(&lines).await;
        let ip = newest_login_ip(&db, before).await;
        assert_eq!(status, 401, "{name}: {response}");
        assert_eq!(
            ip.as_deref(),
            Some(expected),
            "{name}: the Audit login ip must be {expected}"
        );
        observed.push((name, ip));
    }
    server.stop().await;
    assert_eq!(observed.len(), 3);
}

#[tokio::test]
async fn admin_hashing_and_captcha_checks_wait_in_the_same_bounded_queues() {
    let site = site(&[("FLAKERADAR_PUBLIC_URL", SECURE_ORIGIN)]).await;
    let ada = site.user("ada", AccessLevel::Read, false).await;
    site.user("Root", AccessLevel::Admin, false).await;
    let admin = site.signed_in("root").await;
    let state = AppState::new(
        site.db.connection().clone(),
        Arc::new(settings(&[("FLAKERADAR_PUBLIC_URL", SECURE_ORIGIN)])),
    )
    .expect("the app state builds")
    .with_clock(Arc::new(site.clock.clone()))
    .with_sign_in_capacity(0);
    for _ in 0..3 {
        state
            .signin()
            .guard
            .fail(Key::Username("ada"), site.clock.now());
    }
    let full = build_app(state);
    let user = json!({"username": "bob", "password": PASSWORD, "access_level": "read",
                      "all_repos": true, "repos": []});
    let password = format!("/api/admin/users/{}/password", ada.id);
    let login = json!({"username": "ada", "password": PASSWORD, "captcha": "payload"});
    for (uri, body) in [
        ("/api/admin/users", user),
        (password.as_str(), json!({"new_password": NEW_PASSWORD})),
        ("/api/auth/login", login),
    ] {
        let reply = call_at(
            &full,
            SECURE_ORIGIN,
            Method::POST,
            uri,
            Some(&admin),
            Some(body),
        )
        .await;
        assert_eq!(reply.status, StatusCode::SERVICE_UNAVAILABLE, "{uri}");
        assert_eq!(reply.header("retry-after").as_deref(), Some("1"), "{uri}");
    }
}

/// Fetches a challenge and answers it as the widget would.
async fn solved(site: &Site) -> String {
    let reply = site.get("/api/auth/captcha", None).await;
    assert_eq!(reply.status, StatusCode::OK, "a challenge is served");
    let challenge: Challenge = serde_json::from_slice(&reply.body).expect("a challenge");
    let solution = solve_challenge(SolveChallengeOptions::new(&challenge))
        .expect("solvable")
        .expect("solved in time");
    let payload = Payload {
        challenge,
        solution,
    };
    STANDARD.encode(serde_json::to_vec(&payload).expect("it serializes"))
}

#[tokio::test]
async fn three_failures_need_a_captcha_that_works_once_and_expires() {
    let site = site(&[("FLAKERADAR_PUBLIC_URL", SECURE_ORIGIN)]).await;
    site.user("ada", AccessLevel::Read, false).await;
    for attempt in 1..=3 {
        let reply = site.login("ada", "wrong-password-1!").await;
        assert_eq!(reply.json()["captcha_required"], attempt == 3);
    }
    let reply = site.login("ada", PASSWORD).await;
    assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
    assert_eq!(reply.json()["captcha_required"], true);
    assert_eq!(
        site.count("audit_events WHERE action = 'login.challenge_failed'")
            .await,
        1
    );

    let with = |captcha: &str, password: &str| json!({"username": "ada", "password": password, "captcha": captcha});
    let stale = solved(&site).await;
    site.clock.advance(Duration::minutes(5));
    let reply = site
        .post("/api/auth/login", None, with(&stale, PASSWORD))
        .await;
    assert_eq!(reply.status, StatusCode::UNAUTHORIZED, "expired");

    let once = solved(&site).await;
    let reply = site
        .post("/api/auth/login", None, with(&once, "wrong-password-1!"))
        .await;
    assert_eq!(reply.json()["detail"], "Invalid username or password");
    let reply = site
        .post("/api/auth/login", None, with(&once, PASSWORD))
        .await;
    assert_eq!(reply.status, StatusCode::UNAUTHORIZED, "replayed");
    let reply = site
        .post("/api/auth/login", None, with("bm90IGpzb24=", PASSWORD))
        .await;
    assert_eq!(reply.status, StatusCode::UNAUTHORIZED, "garbage");
    let reply = site
        .post(
            "/api/auth/login",
            None,
            with(&solved(&site).await, PASSWORD),
        )
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
}

#[tokio::test]
async fn totp_needs_a_key_and_the_password() {
    let site = site(&[]).await;
    site.user("ada", AccessLevel::Read, false).await;
    let cookie = site.signed_in("ada").await;
    let reply = site
        .post(
            "/api/account/totp/start",
            Some(&cookie),
            json!({"current_password": PASSWORD}),
        )
        .await;
    assert_eq!(reply.status, StatusCode::CONFLICT);
    let app = app_over(
        &site.db,
        &site.clock,
        &[("FLAKERADAR_ENCRYPTION_KEY", KEY_A)],
    );
    let reply = call(
        &app,
        Method::POST,
        "/api/account/totp/start",
        Some(&cookie),
        Some(json!({"current_password": "wrong-password-1!"})),
    )
    .await;
    assert_eq!(reply.status, StatusCode::FORBIDDEN);
    let reply = call(
        &app,
        Method::POST,
        "/api/account/totp/confirm",
        Some(&cookie),
        Some(json!({"code": "000000"})),
    )
    .await;
    assert_eq!(reply.status, StatusCode::CONFLICT, "nothing started");
    let reply = site.get("/api/account/sessions", None).await;
    assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn a_code_and_a_ticket_work_once_and_a_ticket_has_limits() {
    let site = site(&[("FLAKERADAR_ENCRYPTION_KEY", KEY_A)]).await;
    site.user("ada", AccessLevel::Read, false).await;
    let cookie = site.signed_in("ada").await;
    let (secret, codes) = site.enroll(&cookie).await;
    assert_eq!(codes.len(), 10);
    assert_eq!(
        site.get("/api/auth/state", Some(&cookie)).await.json()["user"]["totp_enabled"],
        true
    );
    let reply = site
        .post(
            "/api/account/totp/start",
            Some(&cookie),
            json!({"current_password": PASSWORD}),
        )
        .await;
    assert_eq!(reply.status, StatusCode::CONFLICT, "already on");

    let ticket = site.ticket("ada").await;
    let code = site.code(&secret);
    let reply = site.second(json!({"ticket": ticket, "code": code})).await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    assert_eq!(reply.json()["user"]["username"], "ada");
    let _ = cookie_of(&reply);
    let reply = site.second(json!({"ticket": ticket, "code": code})).await;
    assert_eq!(reply.json()["detail"], "Sign in again", "ticket used");
    let again = site.ticket("ada").await;
    let reply = site.second(json!({"ticket": again, "code": code})).await;
    assert_eq!(reply.json()["detail"], "Invalid code", "code used");

    for _ in 0..4 {
        let reply = site
            .second(json!({"ticket": again, "code": "000000"}))
            .await;
        assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
    }
    site.clock.advance(Duration::seconds(60));
    let reply = site
        .second(json!({"ticket": again, "code": site.code(&secret)}))
        .await;
    assert_eq!(reply.json()["detail"], "Sign in again", "five attempts");

    site.clock.advance(Duration::minutes(5));
    let late = site.ticket("ada").await;
    site.clock.advance(Duration::minutes(5));
    let reply = site
        .second(json!({"ticket": late, "code": site.code(&secret)}))
        .await;
    assert_eq!(reply.json()["detail"], "Sign in again", "expired");

    let both = json!({"ticket": late, "code": "1", "recovery_code": "2"});
    assert_eq!(
        site.second(both).await.status,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    assert!(
        site.count("audit_events WHERE action = 'login.challenge_failed'")
            .await
            >= 6
    );
    assert_eq!(
        site.count("audit_events WHERE action = 'totp.enable' AND outcome = 'ok'")
            .await,
        1
    );
}

#[tokio::test]
async fn racing_requests_spend_each_single_use_item_once() {
    let site = site(&[("FLAKERADAR_ENCRYPTION_KEY", KEY_A)]).await;
    site.user("ada", AccessLevel::Read, false).await;
    let cookie = site.signed_in("ada").await;
    let (secret, codes) = site.enroll(&cookie).await;

    let winners = |replies: [&Reply; 2]| {
        replies
            .iter()
            .filter(|r| r.status == StatusCode::OK)
            .count()
    };
    let sessions = site.count("sessions").await;

    // One ticket, two different valid proofs.
    let ticket = site.ticket("ada").await;
    let (a, b) = tokio::join!(
        site.second(json!({"ticket": ticket, "recovery_code": codes.first()})),
        site.second(json!({"ticket": ticket, "recovery_code": codes.get(1)})),
    );
    assert_eq!(winners([&a, &b]), 1, "one ticket");
    assert_eq!(
        site.count("recovery_codes WHERE used_at IS NOT NULL").await,
        1,
        "the loser spent nothing"
    );

    // Two tickets, one code.
    let (first, second) = (site.ticket("ada").await, site.ticket("ada").await);
    let code = site.code(&secret);
    let (a, b) = tokio::join!(
        site.second(json!({"ticket": first, "code": code})),
        site.second(json!({"ticket": second, "code": code})),
    );
    assert_eq!(winners([&a, &b]), 1, "one code");

    // Two tickets, one recovery code, typed loosely.
    let (first, second) = (site.ticket("ada").await, site.ticket("ada").await);
    let loose = codes
        .get(2)
        .expect("a code")
        .replace('-', " ")
        .to_uppercase();
    let (a, b) = tokio::join!(
        site.second(json!({"ticket": first, "recovery_code": loose})),
        site.second(json!({"ticket": second, "recovery_code": codes.get(2)})),
    );
    assert_eq!(winners([&a, &b]), 1, "one recovery code");
    assert_eq!(site.count("sessions").await, sessions + 3);
    assert_eq!(
        site.count("audit_events WHERE action = 'totp.recovery_used'")
            .await,
        2
    );
}

#[tokio::test]
async fn an_unreadable_key_never_skips_the_second_step() {
    let site = site(&[("FLAKERADAR_ENCRYPTION_KEY", KEY_A)]).await;
    site.user("Root", AccessLevel::Admin, false).await;
    site.user("ada", AccessLevel::Read, false).await;
    let admin = site.signed_in("root").await;
    let cookie = site.signed_in("ada").await;
    let (secret, codes) = site.enroll(&cookie).await;

    for pairs in [&[("FLAKERADAR_ENCRYPTION_KEY", KEY_B)][..], &[]] {
        let app = app_over(&site.db, &site.clock, pairs);
        let reply = call(
            &app,
            Method::POST,
            "/api/auth/login",
            None,
            Some(json!({"username": "ada", "password": PASSWORD})),
        )
        .await;
        assert_eq!(reply.json()["status"], "totp_required");
        let ticket = reply.json()["ticket"].clone();
        let reply = call(
            &app,
            Method::POST,
            "/api/auth/login/totp",
            None,
            Some(json!({"ticket": ticket, "code": site.code(&secret)})),
        )
        .await;
        assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
        assert!(reply.text().contains("recovery code"), "{}", reply.text());
        let state = call(&app, Method::GET, "/api/auth/state", Some(&admin), None).await;
        assert_eq!(
            state.json()["warnings"],
            json!([{"code": "totp_key_unreadable", "affected": 1}])
        );
        let metrics = call(&app, Method::GET, "/metrics", Some(&admin), None).await;
        assert!(
            metrics
                .text()
                .contains("\nflakeradar_totp_unreadable_secrets 1\n"),
            "{}",
            metrics.text()
        );
        // Start-up with the wrong key, or none, only reports.
        let keys = settings(pairs).totp_keys;
        flakeradar::totp::prepare(site.db.connection(), &keys)
            .await
            .expect("the server still starts");
        let reply = call(
            &app,
            Method::POST,
            "/api/auth/login/totp",
            None,
            Some(json!({"ticket": ticket, "recovery_code": codes.get(pairs.len())})),
        )
        .await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    }

    let rotated = [
        ("FLAKERADAR_ENCRYPTION_KEY", KEY_B),
        ("FLAKERADAR_ENCRYPTION_KEY_PREVIOUS", KEY_A),
    ];
    let keys = settings(&rotated).totp_keys;
    flakeradar::totp::prepare(site.db.connection(), &keys)
        .await
        .expect("re-encrypted");
    let only_new = settings(&[("FLAKERADAR_ENCRYPTION_KEY", KEY_B)]).totp_keys;
    let unreadable = flakeradar::totp::unreadable(site.db.connection(), &only_new)
        .await
        .expect("counted");
    assert_eq!(unreadable, 0, "nobody enrolls again");
}

#[tokio::test]
async fn disable_and_both_resets_remove_the_second_factor() {
    let site = site(&[("FLAKERADAR_ENCRYPTION_KEY", KEY_A)]).await;
    site.user("Root", AccessLevel::Admin, false).await;
    let ada = site.user("ada", AccessLevel::Read, false).await;
    let admin = site.signed_in("root").await;

    let cookie = site.signed_in("ada").await;
    let _ = site.enroll(&cookie).await;
    let reply = site
        .post(
            "/api/account/totp/disable",
            Some(&cookie),
            json!({"current_password": PASSWORD}),
        )
        .await;
    assert_eq!(reply.status, StatusCode::NO_CONTENT);
    assert_eq!(
        site.count("user_totp").await + site.count("recovery_codes").await,
        0
    );

    let _ = site.enroll(&cookie).await;
    let reply = site
        .send(
            Method::POST,
            &format!("/api/admin/users/{}/totp/reset", ada.id),
            Some(&admin),
            None,
        )
        .await;
    assert_eq!(reply.status, StatusCode::NO_CONTENT);
    assert_eq!(site.count("user_totp").await, 0);
    let reply = site.get("/api/account/sessions", Some(&cookie)).await;
    assert_eq!(reply.status, StatusCode::UNAUTHORIZED, "sessions ended");

    let cookie = site.signed_in("ada").await;
    let _ = site.enroll(&cookie).await;
    let cli = Settings::from_map(&BTreeMap::from([(
        "FLAKERADAR_DATABASE_URL".to_owned(),
        site.db.url().to_owned(),
    )]))
    .expect("settings");
    flakeradar::cli::admin_reset_password(&cli, "ada", NEW_PASSWORD, true)
        .await
        .expect("reset");
    assert_eq!(site.count("user_totp").await, 0);
    let reply = site.login("ada", NEW_PASSWORD).await;
    assert_eq!(reply.json()["status"], "ok");
    assert_eq!(
        site.count("audit_events WHERE action = 'totp.disable' AND outcome = 'ok'")
            .await,
        3
    );
}

#[tokio::test]
async fn an_admin_set_password_must_be_changed_before_anything_else() {
    let site = site(&[]).await;
    site.user("ada", AccessLevel::Admin, true).await;
    let cookie = site.signed_in("ada").await;
    let other = site.signed_in("ada").await;
    for uri in [
        "/api/tests",
        "/api/admin/users",
        "/api/account/sessions",
        "/metrics",
    ] {
        let reply = site.get(uri, Some(&cookie)).await;
        assert_eq!(reply.status, StatusCode::FORBIDDEN, "{uri}");
        assert_eq!(reply.json()["code"], "password_change_required", "{uri}");
    }
    let state = site.get("/api/auth/state", Some(&cookie)).await.json();
    assert_eq!(state["user"]["must_change_password"], true);

    let change =
        |current: &str, new: &str| json!({"current_password": current, "new_password": new});
    let reply = site
        .post(
            "/api/account/password",
            Some(&cookie),
            change(PASSWORD, "short"),
        )
        .await;
    assert_eq!(reply.status, StatusCode::UNPROCESSABLE_ENTITY);
    let reply = site
        .post(
            "/api/account/password",
            Some(&cookie),
            change("wrong-password-1!", NEW_PASSWORD),
        )
        .await;
    assert_eq!(reply.status, StatusCode::FORBIDDEN);
    let reply = site
        .post(
            "/api/account/password",
            Some(&cookie),
            change(PASSWORD, PASSWORD),
        )
        .await;
    assert_eq!(reply.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(
        reply.json()["detail"]
            .as_str()
            .is_some_and(|detail| detail.contains("differ from the current password")),
        "{}",
        reply.text()
    );
    assert_eq!(
        site.get("/api/tests", Some(&cookie)).await.status,
        StatusCode::FORBIDDEN,
        "the forced-change gate stays closed after the same password"
    );
    let reply = site
        .post(
            "/api/account/password",
            Some(&cookie),
            change(PASSWORD, NEW_PASSWORD),
        )
        .await;
    assert_eq!(reply.status, StatusCode::NO_CONTENT, "{}", reply.text());
    assert_eq!(
        site.get("/api/tests", Some(&cookie)).await.status,
        StatusCode::OK
    );
    assert_eq!(
        site.get("/api/account/sessions", Some(&other)).await.status,
        StatusCode::UNAUTHORIZED,
        "other sessions ended"
    );
    assert_eq!(site.login("ada", NEW_PASSWORD).await.status, StatusCode::OK);
    assert_eq!(
        site.count("audit_events WHERE action = 'password.change'")
            .await,
        2
    );
}

#[tokio::test]
async fn a_user_sees_and_ends_their_own_sessions_and_reads_their_activity() {
    let site = site(&[]).await;
    site.user("ada", AccessLevel::Read, false).await;
    site.user("bob", AccessLevel::Read, false).await;
    let cookie = site.signed_in("ada").await;
    let other = site.signed_in("ada").await;
    let bob = site.signed_in("bob").await;
    let _ = site.login("ada", "wrong-password-1!").await;

    let list = site
        .get("/api/account/sessions", Some(&cookie))
        .await
        .json();
    let items = list["items"].as_array().expect("items");
    assert_eq!(items.len(), 2);
    assert_eq!(items[0]["user_agent"], "auth-login-test");
    let id_of = |current: bool| {
        items
            .iter()
            .find(|item| item["current"] == current)
            .and_then(|item| item["id"].as_i64())
            .expect("an id")
    };
    let end = |id: i64| format!("/api/account/sessions/{id}");
    let reply = site
        .send(Method::DELETE, &end(id_of(false)), Some(&bob), None)
        .await;
    assert_eq!(reply.status, StatusCode::NOT_FOUND, "not Bob's");
    let reply = site
        .send(Method::DELETE, &end(id_of(false)), Some(&cookie), None)
        .await;
    assert_eq!(reply.status, StatusCode::NO_CONTENT);
    assert_eq!(
        site.get("/api/account/sessions", Some(&other)).await.status,
        StatusCode::UNAUTHORIZED
    );

    let activity = site
        .get("/api/account/activity?limit=2&offset=0", Some(&cookie))
        .await
        .json();
    assert_eq!(
        activity["total"], 3,
        "two logins and one failure, not Bob's"
    );
    assert_eq!(activity["items"].as_array().map(Vec::len), Some(2));
    let reply = site
        .get("/api/account/activity?limit=0", Some(&cookie))
        .await;
    assert_eq!(reply.status, StatusCode::UNPROCESSABLE_ENTITY);

    site.clock.advance(Duration::days(8));
    assert_eq!(
        site.get("/api/account/sessions", Some(&cookie))
            .await
            .status,
        StatusCode::UNAUTHORIZED,
        "idle for over 7 days"
    );
}

#[test]
fn totp_keys_come_from_a_variable_or_a_file_and_never_print() {
    let file =
        std::env::temp_dir().join(format!("flakeradar-encryption-key-{}", std::process::id()));
    std::fs::write(&file, format!("{KEY_A}\n")).expect("written");
    let path = file.to_string_lossy().into_owned();
    let from_file = settings(&[("FLAKERADAR_ENCRYPTION_KEY_FILE", &path)]);
    let from_value = settings(&[("FLAKERADAR_ENCRYPTION_KEY", KEY_A)]);
    assert_eq!(from_file.totp_keys, from_value.totp_keys);
    let printed = format!("{from_value:?}");
    assert!(
        !printed.contains(KEY_A) && !printed.contains("65, 65"),
        "{printed}"
    );

    let refusal = |pairs: &[(&str, &str)]| {
        let values = pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        Settings::from_map(&values)
            .expect_err("refused")
            .to_string()
    };
    let both = refusal(&[
        ("FLAKERADAR_ENCRYPTION_KEY", KEY_A),
        ("FLAKERADAR_ENCRYPTION_KEY_FILE", &path),
    ]);
    assert!(both.contains("not both"), "{both}");
    let short = refusal(&[("FLAKERADAR_ENCRYPTION_KEY_PREVIOUS", "c2hvcnQ=")]);
    assert!(
        short.contains("32 bytes") && !short.contains("c2hvcnQ="),
        "{short}"
    );
    std::fs::remove_file(&file).expect("removed");
    let missing = refusal(&[("FLAKERADAR_ENCRYPTION_KEY_FILE", &path)]);
    assert!(missing.contains("ENCRYPTION_KEY_FILE"), "{missing}");
}

#[test]
fn types_holding_secrets_redact_them_in_debug() {
    use flakeradar_core::account::{LoginOut, RecoveryCodesOut, TotpStartOut};

    let marker = "s3cr3t-marker";
    let secret = vec![b'k'; 20];
    let enrollment = flakeradar::totp::enrollment(&secret, "a:b").expect("an enrollment");
    let stored = flakeradar_db::totp::StoredTotp {
        user_id: 1,
        key_id: "id".to_owned(),
        nonce: vec![7; 12],
        ciphertext: vec![9; 36],
        confirmed: true,
    };
    let credentials = flakeradar_db::login::Credentials {
        user_id: 1,
        username: "ada".to_owned(),
        password_hash: Some(marker.to_owned()),
        disabled: false,
        must_change_password: false,
        totp_enabled: false,
    };
    let printed = [
        format!(
            "{:?}",
            LoginOut::TotpRequired {
                ticket: marker.to_owned()
            }
        ),
        format!(
            "{:?}",
            TotpStartOut {
                secret: marker.to_owned(),
                otpauth_uri: marker.to_owned(),
                qr_svg: marker.to_owned()
            }
        ),
        format!(
            "{:?}",
            RecoveryCodesOut {
                recovery_codes: vec![marker.to_owned()]
            }
        ),
        format!("{enrollment:?} {stored:?} {credentials:?}"),
    ]
    .join(" ");
    assert!(!printed.contains(marker), "{printed}");
    assert!(!printed.contains(&enrollment.secret), "{printed}");
    assert!(!printed.contains("9, 9"), "{printed}");
}

/// Keeps a subscriber on this test's thread, so the fields of the log lines a
/// failure writes are evaluated as they are in a running server.
fn logged() -> tracing::subscriber::DefaultGuard {
    tracing::subscriber::set_default(tracing_subscriber::fmt().with_test_writer().finish())
}

#[tokio::test]
async fn request_bodies_and_the_ticket_answer_never_print_their_secrets() {
    fn shown<T: serde::de::DeserializeOwned + std::fmt::Debug>(body: Value) -> String {
        format!("{:?}", serde_json::from_value::<T>(body).expect("a body"))
    }
    let secret = "s3cr3t-value";
    let printed = [
        shown::<LoginBody>(json!({"username": secret, "password": secret})),
        shown::<SecondStepBody>(json!({"ticket": secret, "code": secret})),
        shown::<PasswordBody>(json!({"current_password": secret, "new_password": secret})),
        shown::<CurrentPasswordBody>(json!({"current_password": secret})),
        shown::<CodeBody>(json!({"code": secret})),
        format!(
            "{:?}",
            LoginOut::TotpRequired {
                ticket: secret.to_owned()
            }
        ),
    ];
    for text in printed {
        assert!(!text.contains(secret), "{text}");
    }
}

#[tokio::test]
async fn account_routes_refuse_a_token_and_each_wrong_step() {
    let site = site(&[("FLAKERADAR_ENCRYPTION_KEY", KEY_A)]).await;
    site.user("ada", AccessLevel::Read, false).await;

    let token = flakeradar_test_support::sign_in(&site.db, AccessLevel::Read, None).token;
    let request = Request::builder()
        .uri("/api/account/sessions")
        .header("x-api-key", token)
        .body(Body::empty())
        .expect("the request builds");
    assert_eq!(send(&site.app, request).await.status, StatusCode::FORBIDDEN);

    let cookie = site.signed_in("ada").await;
    let cookie = Some(cookie.as_str());
    let long = "x".repeat(70_000);
    let reply = site.login("ada", &long).await;
    assert_eq!(reply.status, StatusCode::PAYLOAD_TOO_LARGE);
    let weak = json!({"current_password": PASSWORD, "new_password": "short"});
    let reply = site.post("/api/account/password", cookie, weak).await;
    assert_eq!(reply.status, StatusCode::UNPROCESSABLE_ENTITY);
    let reply = site.get("/api/account/activity?offset=-1", cookie).await;
    assert_eq!(reply.status, StatusCode::UNPROCESSABLE_ENTITY);
    let reply = site
        .send(Method::DELETE, "/api/account/sessions/999999", cookie, None)
        .await;
    assert_eq!(reply.status, StatusCode::NOT_FOUND);
    let wrong = json!({"current_password": "wrong-password-1!"});
    let reply = site.post("/api/account/totp/disable", cookie, wrong).await;
    assert_eq!(reply.status, StatusCode::FORBIDDEN);

    let start = json!({"current_password": PASSWORD});
    let reply = site.post("/api/account/totp/start", cookie, start).await;
    let secret = text_of(&reply.json(), "secret");
    let wrong = json!({"code": "x"});
    let reply = site.post("/api/account/totp/confirm", cookie, wrong).await;
    assert_eq!(reply.status, StatusCode::FORBIDDEN, "wrong code");
    // Another key cannot open the enrollment the first one sealed.
    let other = app_over(
        &site.db,
        &site.clock,
        &[("FLAKERADAR_ENCRYPTION_KEY", KEY_B)],
    );
    let code = json!({"code": site.code(&secret)});
    let reply = call(
        &other,
        Method::POST,
        "/api/account/totp/confirm",
        cookie,
        Some(code.clone()),
    )
    .await;
    assert_eq!(reply.status, StatusCode::CONFLICT);

    // Two confirmations race; 2FA turns on once.
    let (first, second) = tokio::join!(
        site.post("/api/account/totp/confirm", cookie, code.clone()),
        site.post("/api/account/totp/confirm", cookie, code.clone()),
    );
    let mut statuses = [first.status, second.status];
    statuses.sort_unstable();
    assert_eq!(statuses, [StatusCode::OK, StatusCode::CONFLICT]);
    let reply = site.post("/api/account/totp/confirm", cookie, code).await;
    assert_eq!(reply.status, StatusCode::CONFLICT, "already on");

    // Wrong codes run into the account limit.
    let mut last = StatusCode::OK;
    for _ in 0..20 {
        let wrong = json!({"code": "x"});
        last = site
            .post("/api/account/totp/confirm", cookie, wrong)
            .await
            .status;
    }
    assert_eq!(last, StatusCode::TOO_MANY_REQUESTS);
    let wrong = json!({"current_password": "wrong-password-1!"});
    let reply = site.post("/api/account/totp/disable", cookie, wrong).await;
    assert_eq!(reply.status, StatusCode::TOO_MANY_REQUESTS);
}

#[tokio::test]
async fn a_new_password_must_differ_from_the_current_one() {
    let site = site(&[]).await;
    site.user("ada", AccessLevel::Read, false).await;
    let cookie = site.signed_in("ada").await;
    let same = json!({"current_password": PASSWORD, "new_password": PASSWORD});
    let reply = site
        .post("/api/account/password", Some(&cookie), same.clone())
        .await;
    assert_eq!(reply.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(
        reply.json()["detail"]
            .as_str()
            .is_some_and(|detail| detail.contains("differ from the current password")),
        "{}",
        reply.text()
    );
    assert_eq!(site.login("ada", PASSWORD).await.status, StatusCode::OK);

    site.user("bob", AccessLevel::Read, true).await;
    let forced = site.signed_in("bob").await;
    let reply = site
        .post("/api/account/password", Some(&forced), same)
        .await;
    assert_eq!(reply.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(
        reply.json()["detail"]
            .as_str()
            .is_some_and(|detail| detail.contains("differ from the current password")),
        "{}",
        reply.text()
    );
    let state = site.get("/api/auth/state", Some(&forced)).await.json();
    assert_eq!(state["user"]["must_change_password"], true);
    assert_eq!(
        site.get("/api/tests", Some(&forced)).await.status,
        StatusCode::FORBIDDEN,
        "the forced-change gate stays closed"
    );
    let reply = site
        .post(
            "/api/account/password",
            Some(&forced),
            json!({"current_password": PASSWORD, "new_password": NEW_PASSWORD}),
        )
        .await;
    assert_eq!(reply.status, StatusCode::NO_CONTENT, "{}", reply.text());
}

#[tokio::test]
async fn enabling_2fa_ends_other_sessions_and_mcp_grants() {
    let public = flakeradar_test_support::MCP_PUBLIC_URL;
    let site = site(&[
        ("FLAKERADAR_ENCRYPTION_KEY", KEY_A),
        ("FLAKERADAR_PUBLIC_URL", public),
    ])
    .await;
    let signed =
        flakeradar_test_support::mcp_sign_in(&site.app, &site.db, "ada", AccessLevel::Write, &[])
            .await;
    let login = call_at(
        &site.app,
        public,
        Method::POST,
        "/api/auth/login",
        None,
        Some(json!({"username": "ada", "password": PASSWORD})),
    )
    .await;
    assert_eq!(login.status, StatusCode::OK, "{}", login.text());
    let other = cookie_of(&login);
    assert_ne!(other, signed.cookie);

    let start = call_at(
        &site.app,
        public,
        Method::POST,
        "/api/account/totp/start",
        Some(&signed.cookie),
        Some(json!({"current_password": PASSWORD})),
    )
    .await;
    assert_eq!(start.status, StatusCode::OK, "{}", start.text());
    let secret = text_of(&start.json(), "secret");
    let confirm = call_at(
        &site.app,
        public,
        Method::POST,
        "/api/account/totp/confirm",
        Some(&signed.cookie),
        Some(json!({"code": site.code(&secret)})),
    )
    .await;
    assert_eq!(confirm.status, StatusCode::OK, "{}", confirm.text());

    assert_eq!(
        site.get("/api/account/sessions", Some(&signed.cookie))
            .await
            .status,
        StatusCode::OK,
        "the session that enabled 2FA stays"
    );
    assert_eq!(
        site.get("/api/account/sessions", Some(&other)).await.status,
        StatusCode::UNAUTHORIZED,
        "the User's other sessions end"
    );
    let mcp = flakeradar_test_support::mcp_call(
        &site.app,
        &signed.access_token,
        "tools/list",
        None,
        json!({}),
    )
    .await;
    assert_eq!(
        mcp.status,
        StatusCode::UNAUTHORIZED,
        "the MCP grant ends: {}",
        mcp.text()
    );
    assert_eq!(
        site.count(
            "audit_events WHERE action = 'totp.enable' \
             AND detail->>'mcp_grants_ended' = '1'"
        )
        .await,
        1
    );
}

#[tokio::test]
async fn two_password_changes_at_once_change_it_once() {
    let site = site(&[]).await;
    site.user("ada", AccessLevel::Read, false).await;
    let cookie = site.signed_in("ada").await;
    let change = json!({"current_password": PASSWORD, "new_password": NEW_PASSWORD});
    let (first, second) = tokio::join!(
        site.post("/api/account/password", Some(&cookie), change.clone()),
        site.post("/api/account/password", Some(&cookie), change.clone()),
    );
    let changed = [&first, &second]
        .iter()
        .filter(|reply| reply.status == StatusCode::NO_CONTENT)
        .count();
    assert_eq!(changed, 1, "{} / {}", first.text(), second.text());
}

#[tokio::test]
async fn a_ticket_stops_working_when_the_user_changes_under_it() {
    let site = site(&[("FLAKERADAR_ENCRYPTION_KEY", KEY_A)]).await;
    site.user("ada", AccessLevel::Read, false).await;
    let cookie = site.signed_in("ada").await;
    let (secret, _) = site.enroll(&cookie).await;

    let ticket = site.ticket("ada").await;
    let db = site.db.connection();
    db.execute_unprepared("UPDATE users SET disabled_at = now()")
        .await
        .expect("disabled");
    let reply = site
        .second(json!({"ticket": ticket, "code": site.code(&secret)}))
        .await;
    assert_eq!(reply.json()["detail"], "Sign in again");
    db.execute_unprepared("UPDATE users SET disabled_at = NULL")
        .await
        .expect("enabled");

    let ticket = site.ticket("ada").await;
    db.execute_unprepared("DELETE FROM user_totp")
        .await
        .expect("2FA removed");
    let reply = site
        .second(json!({"ticket": ticket, "code": site.code(&secret)}))
        .await;
    assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn the_second_step_is_limited_by_address_and_by_user() {
    let site = site(&[("FLAKERADAR_ENCRYPTION_KEY", KEY_A)]).await;
    site.user("ada", AccessLevel::Read, false).await;
    let cookie = site.signed_in("ada").await;
    let _ = site.enroll(&cookie).await;
    let mut tickets = Vec::new();
    for _ in 0..4 {
        tickets.push(site.ticket("ada").await);
    }
    let mut limited = 0;
    for ticket in tickets.iter().cycle().take(20) {
        let wrong = json!({"ticket": ticket, "recovery_code": "aaaa-aaaa"});
        if site.second(wrong).await.status == StatusCode::TOO_MANY_REQUESTS {
            limited += 1;
        }
    }
    assert!(limited > 0, "one User is limited");
    for _ in 0..40 {
        let wrong = json!({"ticket": "no-such-ticket", "code": "x"});
        let _ = site.second(wrong).await;
    }
    let wrong = json!({"ticket": "no-such-ticket", "code": "x"});
    assert_eq!(
        site.second(wrong).await.status,
        StatusCode::TOO_MANY_REQUESTS
    );
}

#[tokio::test]
async fn a_failing_database_answers_without_details() {
    let _log = logged();
    let site = site(&[("FLAKERADAR_ENCRYPTION_KEY", KEY_A)]).await;
    site.user("Root", AccessLevel::Admin, false).await;
    let admin = site.signed_in("root").await;
    let db = site.db.connection();

    // A scrape still answers when only the 2FA count fails.
    db.execute_unprepared("ALTER TABLE user_totp RENAME COLUMN nonce TO gone")
        .await
        .expect("renamed");
    let metrics = site.get("/metrics", Some(&admin)).await;
    assert_eq!(metrics.status, StatusCode::OK);
    assert!(!metrics.text().contains("totp_unreadable"));

    db.execute_unprepared("DROP TABLE reports CASCADE")
        .await
        .expect("dropped");
    let metrics = site.get("/metrics", Some(&admin)).await;
    assert_eq!(metrics.status, StatusCode::SERVICE_UNAVAILABLE);

    db.execute_unprepared("DROP TABLE sessions CASCADE")
        .await
        .expect("dropped");
    let reply = site.get("/api/account/sessions", Some(&admin)).await;
    assert_eq!(reply.status, StatusCode::INTERNAL_SERVER_ERROR);
    assert!(!reply.text().contains("sessions"), "{}", reply.text());
}

/// Runs `request` while another transaction holds the row `change` writes, and
/// commits that change once the request is waiting on it.
///
/// The request has then read the row as it was and acts on it as it became,
/// which is the race the server has to refuse, on every run.
async fn overtaken(site: &Site, change: &str, request: impl Future<Output = Reply>) -> Reply {
    let held = site.db.connection().begin().await.expect("a transaction");
    held.execute_unprepared(change).await.expect("the change");
    let commit = async {
        let waiting = "pg_stat_activity WHERE datname = current_database() \
                       AND wait_event_type = 'Lock'";
        for _ in 0..1_000 {
            if site.count(waiting).await > 0 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        held.commit().await.expect("the change commits");
    };
    tokio::join!(request, commit).0
}

const DISABLE: &str = "UPDATE users SET disabled_at = now()";
const ENABLE: &str = "UPDATE users SET disabled_at = NULL";

#[tokio::test]
async fn a_change_that_overtakes_a_sign_in_refuses_it() {
    let site = site(&[("FLAKERADAR_ENCRYPTION_KEY", KEY_A)]).await;
    site.user("ada", AccessLevel::Read, false).await;

    let reply = overtaken(&site, DISABLE, site.login("ada", PASSWORD)).await;
    assert_eq!(reply.status, StatusCode::UNAUTHORIZED, "disabled");
    site.db
        .connection()
        .execute_unprepared(ENABLE)
        .await
        .expect("enabled");

    let cookie = site.signed_in("ada").await;
    let (secret, _) = site.enroll(&cookie).await;
    let ticket = site.ticket("ada").await;
    let second = site.second(json!({"ticket": ticket, "code": site.code(&secret)}));
    let reply = overtaken(&site, DISABLE, second).await;
    assert_eq!(reply.status, StatusCode::UNAUTHORIZED, "second step");
    site.db
        .connection()
        .execute_unprepared(ENABLE)
        .await
        .expect("enabled");

    assert_eq!(site.count("sessions").await, 1, "only the first one");

    site.user("bea", AccessLevel::Read, false).await;
    let password = "UPDATE users SET password_hash = 'replaced' WHERE username = 'bea'";
    let reply = overtaken(&site, password, site.login("bea", PASSWORD)).await;
    assert_eq!(reply.status, StatusCode::UNAUTHORIZED, "new password");
    assert_eq!(site.count("sessions").await, 1, "none for bea");
}

#[tokio::test]
async fn a_2fa_confirmation_that_overtakes_a_password_sign_in_asks_for_the_second_step() {
    let site = site(&[("FLAKERADAR_ENCRYPTION_KEY", KEY_A)]).await;
    site.user("ada", AccessLevel::Read, false).await;
    let cookie = site.signed_in("ada").await;
    let start = site
        .post(
            "/api/account/totp/start",
            Some(&cookie),
            json!({"current_password": PASSWORD}),
        )
        .await;
    assert_eq!(start.status, StatusCode::OK, "{}", start.text());
    let secret = text_of(&start.json(), "secret");

    // The held transaction takes the users row lock and confirms the pending
    // secret, as another request can while this sign-in waits for the lock.
    let confirm = "WITH locked AS (SELECT id FROM users WHERE username_key = 'ada' FOR UPDATE) \
         UPDATE user_totp SET confirmed_at = now() FROM locked \
         WHERE user_totp.user_id = locked.id";
    let reply = overtaken(&site, confirm, site.login("ada", PASSWORD)).await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    assert_eq!(reply.json()["status"], "totp_required");
    assert!(reply.header("set-cookie").is_none(), "no session yet");
    assert_eq!(
        site.count("sessions").await,
        1,
        "the password step made no session"
    );
    assert_eq!(
        site.count("audit_events WHERE action = 'login' AND outcome = 'failed'")
            .await,
        0,
        "no failed password was counted"
    );
    assert_eq!(
        site.count(
            "audit_events WHERE action = 'login.second_factor_required' \
             AND outcome = 'ok' AND caller_name = 'ada'"
        )
        .await,
        1
    );

    let ticket = text_of(&reply.json(), "ticket");
    let second = site
        .second(json!({"ticket": ticket, "code": site.code(&secret)}))
        .await;
    assert_eq!(second.status, StatusCode::OK, "{}", second.text());
    assert_eq!(site.count("sessions").await, 2, "the second step made one");
}

#[tokio::test]
async fn a_code_checked_against_a_replaced_secret_makes_no_session() {
    let site = site(&[("FLAKERADAR_ENCRYPTION_KEY", KEY_A)]).await;
    site.user("ada", AccessLevel::Read, false).await;
    let cookie = site.signed_in("ada").await;
    let (secret, _) = site.enroll(&cookie).await;
    let ticket = site.ticket("ada").await;

    // The code is checked against the old secret, then the held transaction
    // replaces the secret before the second step can take the users row lock.
    let change = "WITH locked AS (SELECT id FROM users WHERE username_key = 'ada' FOR UPDATE) \
         UPDATE user_totp SET ciphertext = '\\x00'::bytea FROM locked \
         WHERE user_totp.user_id = locked.id";
    let second = site.second(json!({"ticket": ticket, "code": site.code(&secret)}));
    let reply = overtaken(&site, change, second).await;
    assert_eq!(reply.status, StatusCode::UNAUTHORIZED, "{}", reply.text());
    assert_eq!(reply.json()["detail"], "Invalid code");
    assert_eq!(
        site.count("sessions").await,
        1,
        "only the session that enrolled"
    );
}

#[tokio::test]
async fn a_confirmation_that_overtakes_another_leaves_2fa_on_once() {
    let site = site(&[("FLAKERADAR_ENCRYPTION_KEY", KEY_A)]).await;
    site.user("ada", AccessLevel::Read, false).await;
    let cookie = site.signed_in("ada").await;
    let start = json!({"current_password": PASSWORD});
    let reply = site
        .post("/api/account/totp/start", Some(&cookie), start)
        .await;
    let code = json!({"code": site.code(&text_of(&reply.json(), "secret"))});
    let confirm = site.post("/api/account/totp/confirm", Some(&cookie), code);
    let elsewhere = "UPDATE user_totp SET confirmed_at = now()";
    let reply = overtaken(&site, elsewhere, confirm).await;
    assert_eq!(reply.status, StatusCode::CONFLICT, "{}", reply.text());
    assert_eq!(site.count("recovery_codes").await, 0);
}

#[tokio::test]
async fn an_api_token_from_the_table_has_no_account() {
    let site = site(&[]).await;
    site.user("Root", AccessLevel::Admin, false).await;
    let admin = site.signed_in("root").await;
    let new = json!({"name": "ci", "access_level": "write", "all_repos": true, "repos": []});
    let reply = site.post("/api/admin/tokens", Some(&admin), new).await;
    let secret = text_of(&reply.json(), "secret");
    let request = Request::builder()
        .uri("/api/account/sessions")
        .header("x-api-key", secret)
        .body(Body::empty())
        .expect("the request builds");
    assert_eq!(send(&site.app, request).await.status, StatusCode::FORBIDDEN);

    let user = site.user("ada", AccessLevel::Read, false).await;
    let user = MeOut {
        id: user.id,
        username: user.username,
        access_level: user.access_level,
        all_repos: user.all_repos,
        repos: user.repos,
        must_change_password: false,
        totp_enabled: false,
        login_method: flakeradar_core::federated::LoginMethod::Local,
    };
    let answer = format!("{:?}", LoginOut::Ok { user });
    assert!(answer.contains("ada"), "{answer}");

    // A session that cannot be looked up is a 500 that says nothing.
    let _log = logged();
    site.db
        .connection()
        .execute_unprepared("DROP TABLE sessions CASCADE")
        .await
        .expect("dropped");
    let change = json!({"current_password": PASSWORD, "new_password": NEW_PASSWORD});
    let reply = site
        .post("/api/account/password", Some(&admin), change)
        .await;
    assert_eq!(reply.status, StatusCode::INTERNAL_SERVER_ERROR);
    assert!(!reply.text().contains("sessions"), "{}", reply.text());
}

#[tokio::test]
async fn start_up_reseals_nothing_current_and_reports_only_confirmed_secrets() {
    let _log = logged();
    let site = site(&[("FLAKERADAR_ENCRYPTION_KEY", KEY_A)]).await;
    site.user("ada", AccessLevel::Read, false).await;
    site.user("bea", AccessLevel::Read, false).await;
    let ada = site.signed_in("ada").await;
    let _ = site.enroll(&ada).await;
    let bea = site.signed_in("bea").await;
    let start = json!({"current_password": PASSWORD});
    let _ = site
        .post("/api/account/totp/start", Some(&bea), start)
        .await;
    let db = site.db.connection();
    let current = settings(&[("FLAKERADAR_ENCRYPTION_KEY", KEY_A)]).totp_keys;
    flakeradar::totp::prepare(db, &current)
        .await
        .expect("nothing to do");
    let other = settings(&[("FLAKERADAR_ENCRYPTION_KEY", KEY_B)]).totp_keys;
    flakeradar::totp::prepare(db, &other)
        .await
        .expect("only reported");
    let unreadable = flakeradar::totp::unreadable(db, &other)
        .await
        .expect("counted");
    assert_eq!(unreadable, 1, "an unfinished enrollment is not counted");
}

#[tokio::test]
async fn the_wrong_code_budget_is_reported_as_used_up_only_once() {
    let site = site(&[]).await;
    let ada = site.user("ada", AccessLevel::Read, false).await;
    let db = site.db.connection();
    let now = site.clock.now();
    for _ in 0..22 {
        flakeradar_db::totp::count_wrong_code(db, ada.id, &Caller::cli(), None, now)
            .await
            .expect("counted");
    }
    let blocked = site
        .count("audit_events WHERE action = 'totp.blocked'")
        .await;
    assert_eq!(blocked, 1);
}

#[tokio::test]
async fn a_state_already_shared_keeps_its_queues() {
    let db = TestDb::new().await.expect("a test database");
    let state = AppState::new(db.connection().clone(), Arc::new(settings(&[])))
        .expect("the app state builds");
    // Emptying the queues would pull them from under the requests of the other
    // copy, so nothing changes.
    let app = build_app(state.clone().with_sign_in_capacity(0));
    let reply = from(&app, OWNER, Method::GET, "/api/auth/captcha", Value::Null).await;
    assert_eq!(reply.status, StatusCode::OK);
}

/// Makes the database do what a competing request would, at one exact point:
/// `event` names the write of the request under test that `body` follows.
async fn competing(site: &Site, event: &str, body: &str) {
    let db = site.db.connection();
    db.execute_unprepared(&format!(
        "CREATE OR REPLACE FUNCTION competing() RETURNS trigger LANGUAGE plpgsql AS \
         $$ BEGIN {body}; RETURN NULL; END $$"
    ))
    .await
    .expect("the function");
    db.execute_unprepared(&format!(
        "CREATE TRIGGER competing AFTER {event} FOR EACH ROW EXECUTE FUNCTION competing()"
    ))
    .await
    .expect("the trigger");
}

#[tokio::test]
async fn a_second_step_overtaken_after_its_checks_makes_no_session() {
    let site = site(&[("FLAKERADAR_ENCRYPTION_KEY", KEY_A)]).await;
    site.user("ada", AccessLevel::Read, false).await;
    let cookie = site.signed_in("ada").await;
    let (secret, _) = site.enroll(&cookie).await;
    let db = site.db.connection();

    // The ticket is spent between being read and being consumed.
    let ticket = site.ticket("ada").await;
    let spend = "UPDATE login_tickets SET used_at = now() WHERE id = NEW.id";
    competing(&site, "UPDATE OF attempts ON login_tickets", spend).await;
    let reply = site
        .second(json!({"ticket": ticket, "code": site.code(&secret)}))
        .await;
    assert_eq!(reply.status, StatusCode::UNAUTHORIZED, "spent ticket");
    db.execute_unprepared("DROP TRIGGER competing ON login_tickets")
        .await
        .expect("dropped");

    // The password changes after the code is claimed: the code was right, so it
    // does not count against the budget.
    let ticket = site.ticket("ada").await;
    let replace = "UPDATE users SET password_hash = 'replaced' WHERE id = NEW.user_id";
    competing(&site, "UPDATE OF last_step ON user_totp", replace).await;
    let reply = site
        .second(json!({"ticket": ticket, "code": site.code(&secret)}))
        .await;
    assert_eq!(reply.status, StatusCode::UNAUTHORIZED, "new password");
    assert_eq!(site.count("totp_failures").await, 0);
    assert_eq!(site.count("sessions").await, 1, "only the first one");
}

#[tokio::test]
async fn a_user_deleted_as_they_sign_in_gets_no_cookie() {
    let site = site(&[]).await;
    site.user("ada", AccessLevel::Read, false).await;
    let delete = "DELETE FROM users WHERE id = NEW.id";
    competing(&site, "UPDATE OF last_login_at ON users", delete).await;
    let reply = site.login("ada", PASSWORD).await;
    assert_eq!(reply.status, StatusCode::UNAUTHORIZED, "{}", reply.text());
    assert!(reply.header("set-cookie").is_none());
}

#[tokio::test]
async fn a_right_password_that_stops_at_the_second_factor_is_recorded() {
    let site = site(&[("FLAKERADAR_ENCRYPTION_KEY", KEY_A)]).await;
    site.user("ada", AccessLevel::Read, false).await;
    let cookie = site.signed_in("ada").await;
    let _ = site.enroll(&cookie).await;

    let _ = site.ticket("ada").await;

    let entry = "audit_events WHERE action = 'login.second_factor_required' \
                 AND outcome = 'ok' AND caller_name = 'ada'";
    assert_eq!(site.count(entry).await, 1);
}

// The test allocator refuses the 4 TiB hash, so the test does not depend on
// the host's memory size or overcommit policy.
#[tokio::test]
async fn a_password_check_that_runs_out_of_memory_is_a_500_and_counts_against_nobody() {
    // HTTPS, where a counted failure shows as a captcha demand.
    let site = site(&[("FLAKERADAR_PUBLIC_URL", SECURE_ORIGIN)]).await;
    site.user("ada", AccessLevel::Read, false).await;
    let cookie = site.signed_in("ada").await;
    let sessions = site.count("sessions").await;
    let audited = site.count("audit_events").await;
    let run = |sql: &'static str| async {
        site.db
            .connection()
            .execute_unprepared(sql)
            .await
            .expect("the hash is rewritten");
    };
    // The stored hash now asks for 4 TiB.
    run("UPDATE users SET password_hash = replace(password_hash, 'm=19456', 'm=4294967295')").await;

    let large = FailLargeAllocations::start();
    let log = CapturedLog::install();
    // More attempts than it takes to be asked for a captcha.
    for password in [PASSWORD, "not-the-password-9!", PASSWORD, PASSWORD] {
        let reply = site.login("ada", password).await;
        assert_eq!(reply.status, StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(reply.json(), json!({"detail": "Internal Server Error"}));
    }
    let change = json!({"current_password": PASSWORD, "new_password": NEW_PASSWORD});
    let reply = site
        .post("/api/account/password", Some(&cookie), change)
        .await;
    assert_eq!(reply.status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(site.count("sessions").await, sessions);
    assert_eq!(site.count("audit_events").await, audited);
    // The client is told nothing; the operator is told the cause.
    let causes = log.lines_holding("a password could not be hashed or checked");
    assert_eq!(causes.len(), 5, "{causes:?}");
    assert!(
        causes.iter().all(|line| line.contains("out of memory")),
        "{causes:?}"
    );
    drop(log);
    drop(large);

    run("UPDATE users SET password_hash = replace(password_hash, 'm=4294967295', 'm=19456')").await;
    let reply = site.login("ada", "not-the-password-9!").await;
    assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
    assert_eq!(
        reply.json(),
        json!({"detail": "Invalid username or password", "captcha_required": false})
    );

    // A hash that is unusable for itself stays a plain refusal.
    run("UPDATE users SET password_hash = replace(password_hash, 'v=19', 'v=18')").await;
    let reply = site.login("ada", PASSWORD).await;
    assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn a_federated_password_attempt_audits_federated_user() {
    let site = site(&[]).await;
    db_auth::create_federated_user(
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
        site.clock.now(),
    )
    .await
    .expect("a federated User");
    let reply = site.login("fed", PASSWORD).await;
    assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
    assert_eq!(
        reply.json(),
        json!({"detail": "Invalid username or password", "captcha_required": false})
    );
    assert_eq!(
        site.count(
            "audit_events WHERE action = 'login' \
             AND detail->>'reason' = 'federated_user'"
        )
        .await,
        1
    );
}

#[tokio::test]
async fn a_federated_user_cannot_change_a_password_or_turn_off_2fa() {
    let site = site(&[("FLAKERADAR_ENCRYPTION_KEY", KEY_A)]).await;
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
        site.clock.now(),
    )
    .await
    .expect("a federated User");
    let (_id, secret) =
        db_auth::create_session(site.db.connection(), user.id, site.clock.now(), None, None)
            .await
            .expect("a session");
    let cookie = format!("flakeradar_session={secret}");
    for (uri, body) in [
        (
            "/api/account/password",
            json!({"current_password": PASSWORD, "new_password": NEW_PASSWORD}),
        ),
        (
            "/api/account/totp/start",
            json!({"current_password": PASSWORD}),
        ),
        (
            "/api/account/totp/disable",
            json!({"current_password": PASSWORD}),
        ),
    ] {
        let reply = site.post(uri, Some(&cookie), body).await;
        assert_eq!(
            reply.status,
            StatusCode::CONFLICT,
            "{uri}: {}",
            reply.text()
        );
        assert_eq!(
            reply.json()["detail"],
            json!("This User signs in through the identity provider"),
            "{uri}"
        );
    }
}
