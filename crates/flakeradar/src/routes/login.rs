//! Signing in and out: the open routes under `/api/auth`.
//!
//! An unknown username, a wrong password and a disabled User get one answer at
//! one Argon2 cost. A session is only made after every step the User has turned
//! on, whatever the server's configuration.

// Rust guideline compliant 2026-07-21

use std::net::SocketAddr;

use axum::extract::{ConnectInfo, DefaultBodyLimit, FromRequest, FromRequestParts, Request, State};
use axum::http::StatusCode;
use axum::http::header::{
    CACHE_CONTROL, CONTENT_TYPE, ORIGIN, RETRY_AFTER, SET_COOKIE, USER_AGENT,
};
use axum::http::request::Parts;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use flakeradar_core::account::{
    AuthStateOut, AuthWarningOut, LoginOut, LoginRefusedOut, MeOut, ProviderLoginOut,
};
use flakeradar_core::auth::{
    AccessLevel, AuditOutcome, Caller, CallerKind, PASSWORD_MAX_BYTES, Scope,
};
use flakeradar_db::audit::{self, AuditRecord};
use flakeradar_db::auth::{self, SESSION_TOTAL_DAYS, username_key, validate_username};
use flakeradar_db::login::{self, Credentials, SignIn, Ticket};
use flakeradar_db::{DbError, totp as totp_store, trackers};
use sea_orm::TransactionTrait as _;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::app::AppState;
use crate::caller::{client_ip, is_https, origin_matches, session_cookie, session_cookie_name};
use crate::error::{ApiError, RouteError, RouteResult};
use crate::login_guard::{Key, Limit, Route, Throttled};
use crate::refusals::{self, AUTH_REFUSED};
use crate::totp;

/// The largest body a sign-in or account request needs; a captcha payload is
/// about 1 KiB.
pub(crate) const BODY_LIMIT: usize = 16 * 1024;

/// The one answer to a sign-in that names no usable User.
const BAD_LOGIN: &str = "Invalid username or password";

/// What a failed second step is told.
const BAD_CODE: &str = "Invalid code";

/// What a code is told once the User's budget of wrong codes is used up.
const CODES_BLOCKED: &str = "Too many wrong codes. Use a recovery code.";

/// What a dead ticket is told.
const BAD_TICKET: &str = "Sign in again";

/// What a code is told when the server cannot check codes.
const CODES_UNREADABLE: &str =
    "Authenticator codes cannot be checked on this server. Use a recovery code.";

/// The most characters of an unknown username the Audit log keeps.
const NAME_MAX_CHARS: usize = 100;

/// The open sign-in routes.
pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/auth/state", get(auth_state))
        .route("/api/auth/login", post(sign_in))
        .route("/api/auth/login/totp", post(second_step))
        .route("/api/auth/captcha", get(captcha))
        .route("/api/auth/logout", post(logout))
        .layer(DefaultBodyLimit::max(BODY_LIMIT))
}

/// The facts of a request that sessions and Audit entries carry.
#[derive(Clone)]
pub(crate) struct Client {
    /// The client's address.
    pub ip: Option<String>,
    /// Its `User-Agent`.
    pub user_agent: Option<String>,
    /// The session cookie it sent.
    pub cookie: Option<String>,
    /// Whether it sent an `Origin` that is not this instance's.
    pub foreign_origin: bool,
    /// Whether it sent this instance's `Origin`.
    pub same_origin: bool,
}

impl FromRequestParts<AppState> for Client {
    type Rejection = std::convert::Infallible;

    fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> impl Future<Output = Result<Self, Self::Rejection>> + Send {
        let peer = parts
            .extensions
            .get::<ConnectInfo<SocketAddr>>()
            .map(|info| info.0.ip());
        let same_origin = origin_matches(&parts.headers, state);
        std::future::ready(Ok(Self {
            ip: client_ip(peer, &parts.headers, state.settings().trusted_proxy_nets()),
            user_agent: parts
                .headers
                .get(USER_AGENT)
                .and_then(|value| value.to_str().ok())
                .map(str::to_owned),
            cookie: session_cookie(&parts.headers, state.settings()),
            foreign_origin: parts.headers.contains_key(ORIGIN) && !same_origin,
            same_origin,
        }))
    }
}

/// A JSON body that holds secrets.
///
/// The app's usual extractor quotes a refused value back to the client; this one
/// never repeats any of the body.
pub(crate) struct SecretJson<T>(pub T);

impl<T: DeserializeOwned, S: Send + Sync> FromRequest<S> for SecretJson<T> {
    type Rejection = ApiError;

    async fn from_request(req: Request, state: &S) -> Result<Self, Self::Rejection> {
        // A cross-site form cannot send JSON without a preflight.
        let json = req
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.split(';').next())
            .is_some_and(|value| value.trim().eq_ignore_ascii_case("application/json"));
        if !json {
            return Err(ApiError::new(
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "Content-Type must be application/json",
            ));
        }
        let bytes = axum::body::Bytes::from_request(req, state)
            .await
            .map_err(|refusal| {
                ApiError::new(refusal.status(), "The request body cannot be read")
            })?;
        serde_json::from_slice(&bytes).map(Self).map_err(|_error| {
            ApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "The request body must be a JSON object with the documented fields",
            )
        })
    }
}

/// Refuses a password too long to hash.
pub(crate) fn bounded(password: &str) -> Result<(), ApiError> {
    if password.len() <= PASSWORD_MAX_BYTES {
        return Ok(());
    }
    Err(ApiError::new(
        StatusCode::UNPROCESSABLE_ENTITY,
        format!("A password holds at most {PASSWORD_MAX_BYTES} bytes"),
    ))
}

/// The 429 an attempt over the limit gets.
pub(crate) fn too_many(throttled: Throttled) -> Response {
    (
        StatusCode::TOO_MANY_REQUESTS,
        [(RETRY_AFTER, throttled.retry_after.to_string())],
        Json(json!({ "detail": "Too many attempts; try again later." })),
    )
        .into_response()
}

/// A 500 that says nothing, with the cause in the log.
pub(crate) fn internal(error: &dyn std::fmt::Display) -> RouteError {
    tracing::error!(name: "auth.route.failed", error = %error, "an auth route failed");
    ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error").into()
}

/// The Caller a User's own sign-in entries are recorded under.
pub(crate) fn user_caller(user_id: i64, username: &str) -> Caller {
    Caller::user(user_id, username, AccessLevel::Read, Scope::all())
}

/// The Caller of an attempt that names no User.
pub(crate) fn anonymous(name: &str) -> Caller {
    Caller {
        kind: CallerKind::Anonymous,
        id: None,
        name: name
            .chars()
            .filter(|c| !c.is_control())
            .take(NAME_MAX_CHARS)
            .collect(),
        access: AccessLevel::Read,
        scope: Scope::Repos(std::collections::BTreeSet::new()),
        client_name: None,
        secret_id: None,
    }
}

/// Records one refused or failed attempt.
pub(crate) async fn record(
    state: &AppState,
    actor: &Caller,
    ip: Option<&str>,
    action: &str,
    outcome: AuditOutcome,
    detail: Value,
) -> Result<(), DbError> {
    audit::record(
        state.pool(),
        AuditRecord {
            caller: actor,
            ip,
            action,
            repo: None,
            target: None,
            outcome,
            detail: Some(detail),
            at: state.clock().now(),
        },
    )
    .await
}

/// Spends one attempt on `route` from `limit`, recording the first refusal of a run.
///
/// Later refusals are not recorded, so a flood cannot fill the Audit log.
pub(crate) async fn throttle(
    state: &AppState,
    route: Route,
    limit: Limit<'_>,
    actor: &Caller,
    ip: Option<&str>,
    action: &str,
) -> RouteResult<Option<Response>> {
    let Err(throttled) = state
        .signin()
        .guard
        .check(route, limit, state.clock().now())
    else {
        return Ok(None);
    };
    if throttled.first {
        let detail = json!({ "reason": "throttled" });
        record(state, actor, ip, action, AuditOutcome::Denied, detail).await?;
    }
    Ok(Some(too_many(throttled)))
}

/// The `Set-Cookie` value that stores `secret`, or clears it with `max_age` 0.
pub(crate) fn cookie(state: &AppState, secret: &str, max_age: i64) -> String {
    let name = session_cookie_name(state.settings());
    let flag = if is_https(state.settings()) {
        "; Secure"
    } else {
        ""
    };
    format!("{name}={secret}; HttpOnly; SameSite=Lax; Path=/; Max-Age={max_age}{flag}")
}

/// The signed-in answer with its session cookie.
async fn signed_in(state: &AppState, user_id: i64, secret: &str) -> RouteResult<Response> {
    let Some(user) = auth::get_user(state.pool(), user_id, state.clock().now()).await? else {
        return Err(ApiError::new(StatusCode::UNAUTHORIZED, BAD_TICKET).into());
    };
    let max_age = SESSION_TOTAL_DAYS * 24 * 60 * 60;
    Ok((
        [
            (SET_COOKIE, cookie(state, secret, max_age)),
            (CACHE_CONTROL, "no-store".to_owned()),
        ],
        Json(LoginOut::Ok {
            user: MeOut::from(user),
        }),
    )
        .into_response())
}

/// The 401 a sign-in step answers.
fn refused(detail: &str, captcha_required: bool) -> Response {
    (
        StatusCode::UNAUTHORIZED,
        Json(LoginRefusedOut {
            detail: detail.to_owned(),
            captcha_required,
        }),
    )
        .into_response()
}

/// Audits a request refused for its `Origin`.
async fn foreign_origin(state: &AppState, client: &Client) {
    let ip = client.ip.as_deref();
    refusals::record(state, AUTH_REFUSED, "foreign_origin", None, ip).await;
}

/// Refuses a browser request made by another site.
pub(crate) async fn same_site(state: &AppState, client: &Client) -> Result<(), ApiError> {
    if client.foreign_origin {
        foreign_origin(state, client).await;
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "The Origin does not match this instance",
        ));
    }
    Ok(())
}

/// Says who is signed in and what this instance offers.
///
/// # Errors
///
/// Answers 500 when the database does not.
#[utoipa::path(get, path = "/api/auth/state", tag = "auth", responses((status = 200, body = AuthStateOut)),
    security(())
)]
pub(crate) async fn auth_state(
    State(state): State<AppState>,
    client: Client,
) -> RouteResult<Json<AuthStateOut>> {
    let session = match &client.cookie {
        Some(secret) => {
            auth::resolve_session(
                state.pool(),
                secret,
                state.clock().now(),
                state.settings().provider_login_max_age(),
            )
            .await?
        }
        None => None,
    };
    let keys = &state.settings().totp_keys;
    let warnings = match &session {
        Some(session) if session.access.is_admin() => {
            let affected = totp::unreadable(state.pool(), keys).await?;
            let failing: Vec<String> = trackers::tracker_health(state.pool())
                .await?
                .into_iter()
                .filter(|health| health.failing)
                .map(|health| health.name)
                .collect();
            let mut warnings = Vec::new();
            if affected != 0 {
                warnings.push(AuthWarningOut {
                    code: "totp_key_unreadable".to_owned(),
                    affected: Some(affected),
                    trackers: Vec::new(),
                });
            }
            if !failing.is_empty() {
                warnings.push(AuthWarningOut {
                    code: "tracker_failing".to_owned(),
                    affected: None,
                    trackers: failing,
                });
            }
            if state.settings().provider_configured()
                && !auth::has_active_local_admin(state.pool()).await?
            {
                warnings.push(AuthWarningOut {
                    code: "no_local_admin".to_owned(),
                    affected: Some(0),
                    trackers: Vec::new(),
                });
            }
            Some(warnings)
        }
        _ => None,
    };
    let provider = state.settings().oidc.as_ref().map(|oidc| ProviderLoginOut {
        button_label: oidc.button_label.clone(),
    });
    Ok(Json(AuthStateOut {
        setup_required: login::setup_required(state.pool()).await?,
        user: session.map(|session| MeOut::from(session.user)),
        totp_available: keys.current.is_some(),
        captcha_available: is_https(state.settings()),
        provider,
        warnings,
    }))
}

/// A new proof-of-work challenge.
///
/// # Errors
///
/// Answers 500 when no challenge can be made.
/// An address over its limit gets 429 and a full work queue 503.
#[utoipa::path(get, path = "/api/auth/captcha", tag = "auth", responses((status = 200, description = "An ALTCHA challenge", body = Object), (status = 429, description = "Too many attempts"), (status = 503, description = "The server is busy")),
    security(())
)]
pub(crate) async fn captcha(
    State(state): State<AppState>,
    client: Client,
) -> RouteResult<Response> {
    let now = state.clock().now();
    let limit = Limit::Address(client.ip.as_deref());
    if let Err(throttled) = state.signin().guard.check(Route::Captcha, limit, now) {
        return Ok(too_many(throttled));
    }
    let signin = state.shared_signin();
    let challenge = state
        .signin()
        .captcha_gate
        .run(move || signin.captcha.challenge(now))
        .await?
        .ok_or_else(|| internal(&"no captcha challenge could be made"))?;
    Ok(([(CACHE_CONTROL, "no-store")], Json(challenge)).into_response())
}

/// The body of `POST /api/auth/login`.
#[derive(Deserialize)]
pub struct LoginBody {
    username: String,
    password: String,
    #[serde(default)]
    captcha: Option<String>,
}

impl std::fmt::Debug for LoginBody {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LoginBody").finish_non_exhaustive()
    }
}

/// Checks a username and password.
///
/// # Errors
///
/// Answers a foreign Origin, an over-long password or a database failure.
#[utoipa::path(post, path = "/api/auth/login", tag = "auth", responses((status = 200, body = LoginOut), (status = 401, body = LoginRefusedOut), (status = 429, description = "Too many attempts")),
    security(())
)]
pub(crate) async fn sign_in(
    State(state): State<AppState>,
    client: Client,
    SecretJson(body): SecretJson<LoginBody>,
) -> RouteResult<Response> {
    same_site(&state, &client).await?;
    bounded(&body.password)?;
    let ip = client.ip.as_deref();
    let name = username_key(&body.username);
    let address = Key::Address(ip);
    let username = Key::Username(&name);
    let unknown = anonymous(body.username.trim());
    for limit in [Limit::Address(ip), Limit::Pair(&name, ip)] {
        if let Some(response) = throttle(&state, Route::Login, limit, &unknown, ip, "login").await?
        {
            return Ok(response);
        }
    }
    // A name no User can have is not looked up; it may hold what the database
    // cannot take.
    let found = match validate_username(&body.username) {
        Ok(_) => login::by_username_key(state.pool(), &name).await?,
        Err(_) => None,
    };
    let actor = found
        .as_ref()
        .map_or(unknown, |user| user_caller(user.user_id, &user.username));
    let needs_captcha = || captcha_needed(&state, [address, username]);
    if needs_captcha() && !solved(&state, body.captcha).await? {
        let detail = json!({ "challenge": "captcha" });
        record(
            &state,
            &actor,
            ip,
            "login.challenge_failed",
            AuditOutcome::Failed,
            detail,
        )
        .await?;
        return Ok(refused("Solve the captcha and try again", true));
    }
    let stored = found.as_ref().and_then(|user| user.password_hash.clone());
    let matches = state
        .signin()
        .passwords
        .verify(body.password, stored)
        .await?;
    let user = match found {
        Some(user) if matches && !user.disabled => user,
        other => {
            count_failure(&state, [address, username]);
            let (reason, outcome) = match &other {
                None => ("unknown_user", AuditOutcome::Failed),
                Some(user) if user.password_hash.is_none() => {
                    ("federated_user", AuditOutcome::Failed)
                }
                Some(_) if matches => ("disabled", AuditOutcome::Denied),
                Some(_) => ("wrong_password", AuditOutcome::Failed),
            };
            record(
                &state,
                &actor,
                ip,
                "login",
                outcome,
                json!({ "reason": reason }),
            )
            .await?;
            return Ok(refused(BAD_LOGIN, needs_captcha()));
        }
    };
    let outcome = login::sign_in(
        state.pool(),
        facts(&user, &client),
        &actor,
        state.clock().now(),
    )
    .await?;
    match outcome {
        login::Started::SignedIn(secret) => {
            state.signin().guard.succeed(username);
            signed_in(&state, user.user_id, &secret).await
        }
        login::Started::SecondStep(ticket) => {
            // The password was right: its owner should know if it was not them.
            record(
                &state,
                &actor,
                ip,
                "login.second_factor_required",
                AuditOutcome::Ok,
                json!({}),
            )
            .await?;
            Ok((
                [(CACHE_CONTROL, "no-store")],
                Json(LoginOut::TotpRequired { ticket }),
            )
                .into_response())
        }
        login::Started::Refused => Ok(refused(BAD_LOGIN, false)),
    }
}

/// Whether a password attempt must come with a solved captcha.
fn captcha_needed(state: &AppState, keys: [Key<'_>; 2]) -> bool {
    let now = state.clock().now();
    is_https(state.settings())
        && keys
            .into_iter()
            .any(|key| state.signin().guard.suspicious(key, now))
}

/// Whether `payload` solves a challenge, checked behind the captcha gate.
async fn solved(state: &AppState, payload: Option<String>) -> RouteResult<bool> {
    let Some(payload) = payload else {
        return Ok(false);
    };
    let now = state.clock().now();
    let signin = state.shared_signin();
    let accepted = state
        .signin()
        .captcha_gate
        .run(move || signin.captcha.accept(&payload, now))
        .await?;
    Ok(accepted)
}

/// Counts one failed proof against every key.
fn count_failure(state: &AppState, keys: [Key<'_>; 2]) {
    let now = state.clock().now();
    for key in keys {
        state.signin().guard.fail(key, now);
    }
}

/// The facts a session for `user` is made from.
fn facts<'a>(user: &'a Credentials, client: &'a Client) -> SignIn<'a> {
    SignIn {
        user_id: user.user_id,
        password_hash: user.password_hash.as_deref().unwrap_or_default(),
        ip: client.ip.as_deref(),
        user_agent: client.user_agent.as_deref(),
        previous_secret: client.cookie.as_deref(),
    }
}

/// The body of `POST /api/auth/login/totp`.
#[derive(Deserialize)]
pub struct SecondStepBody {
    ticket: String,
    #[serde(default)]
    code: Option<String>,
    #[serde(default)]
    recovery_code: Option<String>,
}

impl std::fmt::Debug for SecondStepBody {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SecondStepBody").finish_non_exhaustive()
    }
}

/// What the second step offers as proof.
enum Proof {
    /// A TOTP code: the step and sealed secret it matched, or `None` when it
    /// matched no confirmed secret.
    Step(Option<(i64, Vec<u8>)>),
    /// The hash of a recovery code.
    Recovery(String),
}

/// The ticket's User, unless they were disabled or given a new password since
/// the first step, which starts the sign-in over.
async fn ticket_holder(state: &AppState, ticket: &Ticket) -> RouteResult<Option<Credentials>> {
    Ok(login::by_id(state.pool(), ticket.user_id)
        .await?
        .filter(|user| {
            !user.disabled
                && user
                    .password_hash
                    .as_deref()
                    .is_some_and(|hash| auth::hash_secret(hash) == ticket.password_digest)
        }))
}

/// What checking `code` against a User's confirmed secret found.
enum CodeStep {
    /// No configured key opens the stored secret.
    Unreadable,
    /// No confirmed secret exists, or the code matched none.
    Unmatched,
    /// The code matched this step of the stored secret.
    Matched {
        /// The time step the code matched.
        step: i64,
        /// The sealed secret the code was checked against.
        ciphertext: Vec<u8>,
    },
}

/// The time step a User's `code` matches against their stored secret.
async fn code_step(
    state: &AppState,
    user_id: i64,
    code: &str,
    unix_seconds: i64,
) -> RouteResult<CodeStep> {
    let Some(sealed) = totp_store::find(state.pool(), user_id)
        .await?
        .filter(|sealed| sealed.confirmed)
    else {
        return Ok(CodeStep::Unmatched);
    };
    let Some(secret) = totp::open(&state.settings().totp_keys, &sealed) else {
        return Ok(CodeStep::Unreadable);
    };
    Ok(match totp::matching_step(&secret, code, unix_seconds) {
        Some(step) => CodeStep::Matched {
            step,
            ciphertext: sealed.ciphertext,
        },
        None => CodeStep::Unmatched,
    })
}

/// The proof one second-step body offers, or the response that refuses it.
async fn second_proof(
    state: &AppState,
    actor: &Caller,
    ip: Option<&str>,
    code: Option<String>,
    recovery_code: Option<String>,
    user_id: i64,
    unix_seconds: i64,
) -> RouteResult<Result<(Proof, &'static str), Response>> {
    match (code, recovery_code) {
        (Some(code), _) => match code_step(state, user_id, &code, unix_seconds).await? {
            CodeStep::Unreadable => {
                let detail = json!({ "challenge": "totp", "reason": "key_unreadable" });
                record(
                    state,
                    actor,
                    ip,
                    "login.challenge_failed",
                    AuditOutcome::Failed,
                    detail,
                )
                .await?;
                Ok(Err(refused(CODES_UNREADABLE, false)))
            }
            CodeStep::Matched { step, ciphertext } => {
                Ok(Ok((Proof::Step(Some((step, ciphertext))), "totp")))
            }
            CodeStep::Unmatched => Ok(Ok((Proof::Step(None), "totp"))),
        },
        (None, code) => Ok(Ok((
            Proof::Recovery(totp::recovery_hash(&code.unwrap_or_default())),
            "recovery_code",
        ))),
    }
}

/// Exchanges a login ticket and a code for a session.
///
/// # Errors
///
/// Answers a foreign Origin, a body naming neither or both codes, or a database
/// failure.
#[utoipa::path(post, path = "/api/auth/login/totp", tag = "auth", responses((status = 200, body = LoginOut), (status = 401, body = LoginRefusedOut), (status = 429, description = "Too many attempts")),
    security(())
)]
pub(crate) async fn second_step(
    State(state): State<AppState>,
    client: Client,
    SecretJson(body): SecretJson<SecondStepBody>,
) -> RouteResult<Response> {
    same_site(&state, &client).await?;
    if body.code.is_some() == body.recovery_code.is_some() {
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "Send either code or recovery_code",
        )
        .into());
    }
    let ip = client.ip.as_deref();
    let guard = &state.signin().guard;
    let address = Key::Address(ip);
    let nobody = anonymous("");
    // Recovery codes keep their own limits, so wrong authenticator codes never
    // use them up.
    let route = if body.code.is_some() {
        Route::Totp
    } else {
        Route::Recovery
    };
    let limit = Limit::Address(ip);
    let action = "login.challenge_failed";
    if let Some(response) = throttle(&state, route, limit, &nobody, ip, action).await? {
        return Ok(response);
    }
    let now = state.clock().now();
    let Some(ticket) = login::attempt_ticket(state.pool(), &body.ticket, now).await? else {
        guard.fail(address, now);
        let detail = json!({ "reason": "ticket" });
        record(
            &state,
            &nobody,
            ip,
            "login.challenge_failed",
            AuditOutcome::Failed,
            detail,
        )
        .await?;
        return Ok(refused(BAD_TICKET, false));
    };
    let Some(user) = ticket_holder(&state, &ticket).await? else {
        let detail = json!({ "reason": "user_changed", "user_id": ticket.user_id });
        record(
            &state,
            &nobody,
            ip,
            "login.challenge_failed",
            AuditOutcome::Denied,
            detail,
        )
        .await?;
        return Ok(refused(BAD_TICKET, false));
    };
    let actor = user_caller(user.user_id, &user.username);
    let name = username_key(&user.username);
    let username = Key::Username(&name);
    let limit = Limit::Pair(&name, ip);
    if let Some(response) = throttle(&state, route, limit, &actor, ip, action).await? {
        return Ok(response);
    }
    let (proof, method) = match second_proof(
        &state,
        &actor,
        ip,
        body.code,
        body.recovery_code,
        user.user_id,
        now.timestamp(),
    )
    .await?
    {
        Ok(found) => found,
        Err(response) => return Ok(response),
    };
    let attempt = Exchange {
        ticket_id: ticket.id,
        user: &user,
        proof,
        actor: &actor,
    };
    let secret = match exchange(&state, attempt, &client).await? {
        Exchanged::SignedIn(secret) => secret,
        Exchanged::Blocked => return Ok(refused(CODES_BLOCKED, false)),
        Exchanged::Refused => {
            count_failure(&state, [address, username]);
            let detail = json!({ "challenge": method });
            record(&state, &actor, ip, action, AuditOutcome::Failed, detail).await?;
            return Ok(refused(BAD_CODE, false));
        }
    };
    state.signin().guard.succeed(username);
    signed_in(&state, user.user_id, &secret).await
}

/// One checked second step, ready to be spent.
struct Exchange<'a> {
    ticket_id: i64,
    user: &'a Credentials,
    proof: Proof,
    actor: &'a Caller,
}

/// How a second step ended.
enum Exchanged {
    /// A session with this secret was made.
    SignedIn(String),
    /// The ticket or the code was spent already, or the code is wrong.
    Refused,
    /// No authenticator code of this User is checked for now.
    Blocked,
}

/// Spends the ticket and the code and makes the session, all or nothing.
///
/// A race for either has one winner and a loser spends nothing. A wrong
/// authenticator code is counted against the User's budget.
async fn exchange(
    state: &AppState,
    attempt: Exchange<'_>,
    client: &Client,
) -> RouteResult<Exchanged> {
    let now = state.clock().now();
    let user = attempt.user;
    let outer = state.pool().begin().await?;
    login::lock_user(&outer, user.user_id).await?;
    let by_code = matches!(attempt.proof, Proof::Step(_));
    if by_code && totp_store::codes_blocked(&outer, user.user_id, now).await? {
        outer.rollback().await?;
        return Ok(Exchanged::Blocked);
    }
    // Nested, so a failure undoes what it spent and can still be counted.
    let transaction = outer.begin().await?;
    let mut proven = login::consume_ticket(&transaction, attempt.ticket_id, now).await?;
    let had_ticket = proven;
    if proven {
        proven = match &attempt.proof {
            Proof::Step(Some((step, ciphertext))) => {
                totp_store::claim_step(&transaction, user.user_id, *step, ciphertext).await?
            }
            Proof::Step(None) => false,
            Proof::Recovery(hash) => {
                totp_store::claim_recovery_code(&transaction, user.user_id, hash, now).await?
            }
        };
    }
    if proven && matches!(attempt.proof, Proof::Recovery(_)) {
        audit::record(
            &transaction,
            AuditRecord {
                caller: attempt.actor,
                ip: client.ip.as_deref(),
                action: "totp.recovery_used",
                repo: None,
                target: None,
                outcome: AuditOutcome::Ok,
                detail: None,
                at: now,
            },
        )
        .await?;
    }
    if proven {
        match login::sign_in_on(&transaction, facts(user, client), attempt.actor, now, true).await?
        {
            login::Verified::SignedIn(secret) => {
                transaction.commit().await?;
                outer.commit().await?;
                return Ok(Exchanged::SignedIn(secret));
            }
            login::Verified::SecondStep | login::Verified::Refused => {}
        }
    }
    transaction.rollback().await?;
    if by_code && had_ticket && !proven {
        let ip = client.ip.as_deref();
        totp_store::count_wrong_code(&outer, user.user_id, attempt.actor, ip, now).await?;
    }
    outer.commit().await?;
    Ok(Exchanged::Refused)
}

/// Ends the session the cookie names.
///
/// # Errors
///
/// Answers 403 for a cookie without this instance's Origin, or a database
/// failure.
#[utoipa::path(post, path = "/api/auth/logout", tag = "auth", responses((status = 204, description = "Signed out")),
    security(())
)]
pub(crate) async fn logout(State(state): State<AppState>, client: Client) -> RouteResult<Response> {
    let Some(secret) = &client.cookie else {
        return Ok(StatusCode::NO_CONTENT.into_response());
    };
    if !client.same_origin {
        foreign_origin(&state, &client).await;
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "A cookie-authenticated write needs a matching Origin",
        )
        .into());
    }
    let _ = login::sign_out(
        state.pool(),
        secret,
        client.ip.as_deref(),
        state.clock().now(),
    )
    .await?;
    Ok((
        StatusCode::NO_CONTENT,
        [(SET_COOKIE, cookie(&state, "", 0))],
    )
        .into_response())
}
